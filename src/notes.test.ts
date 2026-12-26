import { describe, expect, it } from "vitest";
import {
  addNote,
  label,
  type Note,
  readNotes,
  refusals,
  type Shown,
  solved,
  unsaid,
  writeNotes,
} from "./notes";
import type { LinkState, LinkView, ProjectView } from "./types";

const no = "lid: a piece of a cut";
const about = (path: string, lines: string[], refused?: string[]): Note => ({
  path,
  project: "box",
  lines,
  refused,
});
// All that stands about a project.
const said = (notes: Note[], path: string) =>
  notes.filter((n) => n.path === path).flatMap((n) => [...n.lines, ...(n.refused ?? [])]);

describe("notes", () => {
  it("are there again after a reload, and never stop the page", () => {
    const saved = new Map<string, string>();
    const store = {
      getItem: (k: string) => saved.get(k) ?? null,
      setItem: (k: string, v: string) => void saved.set(k, v),
    };
    expect(readNotes(store)).toEqual([]);
    const notes = [about("/a/box.3mf", ["lid: a"], [no])];
    writeNotes(store, notes);
    expect(readNotes(store)).toEqual(notes);
    for (const bad of ["{", "{}"]) {
      expect(readNotes({ ...store, getItem: () => bad })).toEqual([]);
    }
    const full = () => {
      throw new Error("full");
    };
    expect(() => writeNotes({ ...store, setItem: full }, notes)).not.toThrow();
  });

  it("are of one project, also when another has the same name", () => {
    const notes = addNote(
      addNote([], about("/a/box.3mf", [], [no])),
      about("/b/box.3mf", [], [no]),
    );
    expect(notes).toHaveLength(2);
    expect(addNote(notes, about("/b/box.3mf", ["pin: moved"]))).toHaveLength(3);
  });

  it("say nothing twice", () => {
    const first = addNote([], about("a", ["pin: moved"], [no]));
    expect(said(first, "a")).toEqual(["pin: moved", no]);
    const again = addNote(first, about("a", [], [no]));
    expect(said(again, "a").sort()).toEqual([no, "pin: moved"]);
    expect(addNote(again, about("a", ["pin: moved"], [no]))).toBe(again);
    expect(said(addNote(again, about("a", ["pin: moved", "new"], [no])), "a")).toHaveLength(3);
  });

  it("show where a cut is once, as the last update made it", () => {
    const cut = (link: string, sig: string) => ({ link, sig, name: link, plane: null });
    const note = (lines: string[], ...pictures: Shown[]) => ({ ...about("a", lines), pictures });
    const shown = (notes: Note[]) => notes.map((n) => n.pictures ?? []);
    const first = addNote([], note(["lid: read off"], cut("l1", "1"), cut("l2", "1")));
    expect(shown(first)).toEqual([[cut("l1", "1"), cut("l2", "1")]]);
    expect(addNote(first, note(["lid: read off"], cut("l1", "1")))).toBe(first);
    // The same words, about a newer mesh.
    const again = addNote(first, note(["lid: read off"], cut("l1", "2")));
    expect(shown(again)).toEqual([[cut("l1", "2"), cut("l2", "1")]]);
    // It stays with its words: the new ones can be about something else.
    const more = addNote(again, note(["lid: read off", "paint"], cut("l1", "3"), cut("l3", "3")));
    expect(shown(more)).toEqual([[cut("l1", "3"), cut("l2", "1")], [cut("l3", "3")]]);
    // Another project can have links of the same name.
    const other = { ...note(["lid: overlaps"], cut("l2", "9")), path: "b" };
    expect(shown(addNote(more, other)).slice(0, 2)).toEqual(shown(more));
  });

  it("show what was refused as long as they say so", () => {
    const refusedPictures = [{ link: "l1", sig: "1", name: "lid", plane: null }];
    const refused = (...reasons: string[]) => ({ ...about("a", [], reasons), refusedPictures });
    const shown = (notes: Note[]) => notes.flatMap((n) => n.refusedPictures ?? []);
    const first = addNote([about("a", ["pin: moved"])], refused(no));
    expect(shown(first)).toEqual(refusedPictures);
    expect(addNote(first, refused(no))).toBe(first);
    expect(shown(addNote(first, { ...refused(no), lines: ["pin: new"] }))).toEqual(refusedPictures);
    expect(shown(addNote(first, refused(no, "x")))).toEqual(refusedPictures);
    expect(shown(addNote(first, about("a", ["pin: new"])))).toEqual(refusedPictures);
    expect(shown(addNote(first, about("a", [], [])))).toEqual([]);
    const links = [{ state: "current" }];
    expect(shown(solved(first, [{ path: "a", links } as ProjectView]))).toEqual([]);
  });

  it("lose a refusal when an update of that project ends without it", () => {
    const notes = [about("a", ["pin: moved"], [no]), about("a", [], ["x"]), about("b", [], [no])];
    const after = addNote(notes, about("a", [], []));
    expect(said(after, "a")).toEqual(["pin: moved"]);
    expect(said(after, "b")).toEqual([no]);
    expect(after).toHaveLength(2);
    expect(said(addNote(notes, about("a", [], ["y"])), "a")).toEqual(["pin: moved", "y"]);
  });

  it("keep a refusal when an update did not come to its end", () => {
    const notes = [about("a", [], [no])];
    expect(addNote(notes, about("a", []))).toBe(notes);
    expect(said(addNote(notes, about("a", ["pin: moved"])), "a")).toEqual([no, "pin: moved"]);
  });

  it("lose the refusals of a project whose parts are all up to date", () => {
    const project = (path: string, states: LinkState[], error: string | null = null) =>
      ({ path, error, links: states.map((state) => ({ state }) as LinkView) }) as ProjectView;
    const notes = [about("a", ["pin: moved"], [no]), about("b", [], [no])];
    expect(said(solved(notes, [project("a", ["current", "inOpenProject"])]), "a")).toEqual([
      "pin: moved",
    ]);
    for (const states of [["current", "updateAvailable"], ["tabChanged"], ["noPart"], []]) {
      const same = solved(notes, [
        project("a", states as LinkState[]),
        project("b", ["tabChanged"]),
      ]);
      expect(same).toBe(notes);
    }
    expect(solved(notes, [])).toBe(notes);
  });
});

it("tells what was refused, and only when the update came to its end", () => {
  const rest = { updated: 1, skipped: 0, warnings: [], problems: [], projectState: null };
  const of = (outcome: object, refused: string[] = []) =>
    refusals({ ...rest, refused, outcome } as Parameters<typeof refusals>[0]);
  expect(of({ kind: "refused", reasons: [no] })).toEqual([no]);
  expect(of({ kind: "done", warnings: [no] }, [no])).toEqual([no]);
  expect(of({ kind: "done", warnings: [] })).toEqual([]);
  for (const kind of ["changed", "open", "failed", "moved"]) expect(of({ kind })).toBeUndefined();
});

it("leaves out of a text what a note says", () => {
  expect(unsaid(`1 part updated\n${no}\nnot kept`, [no])).toBe("1 part updated\nnot kept");
  expect(unsaid("a\nb\nc", ["a\nb"])).toBe("c");
});

it("names the folder only when two projects have one name", () => {
  const p = (name: string, folder: string) =>
    ({ name, folder, path: `/${folder}/${name}` }) as ProjectView;
  const all = [p("box", "a"), p("box", ""), p("pin", "pin")];
  expect(all.map((one) => label(one, all))).toEqual(["box (a)", "box", "pin"]);
});
