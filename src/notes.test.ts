import { describe, expect, it } from "vitest";
import {
  addNote,
  label,
  partName,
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

  describe("about cuts", () => {
    const [A, B, C] = ["lid: read off", "lid: near the edge", "pin: read off"];
    const plane: Shown["plane"] = { normal: [0, 0, 1], offset: 4 };
    const cut = (link: string, sig: string, ...lines: string[]): Shown => ({
      ...{ link, sig, name: link, plane, lines },
    });
    const note = (...pictures: Shown[]) => ({
      ...about("a", [...new Set(pictures.flatMap((p) => p.lines))]),
      pictures,
    });
    // Each note: its words, and the parts beside them.
    const seen = (notes: Note[]) =>
      notes.map((n) => [n.lines, (n.pictures ?? []).map((p) => `${p.link} ${p.sig}`)]);
    const first = addNote([], note(cut("l1", "1", A), cut("l2", "1", C)));

    it("have the picture of each beside its words", () => {
      expect(seen(first)).toEqual([
        [
          [A, C],
          ["l1 1", "l2 1"],
        ],
      ]);
      // The usual order: other words about the next cut.
      const second = addNote(first, note(cut("l1", "2", B)));
      expect(seen(second)).toEqual([...seen(first), [[B], ["l1 2"]]]);
      expect(second[0]).toBe(first[0]);
    });

    it("have the last cut when the same is said again", () => {
      expect(addNote(first, note(cut("l1", "1", A)))).toBe(first);
      const again = addNote(first, note(cut("l1", "2", A)));
      expect(seen(again)).toEqual([
        [[C], ["l2 1"]],
        [[A], ["l1 2"]],
      ]);
      const both = addNote([], note(cut("l1", "1", A, B)));
      expect(seen(addNote(both, note(cut("l1", "2", B))))).toEqual([
        [[A], ["l1 1"]],
        [[B], ["l1 2"]],
      ]);
      // Nothing is left of the old one.
      expect(seen(addNote(both, note(cut("l1", "2", A, B))))).toEqual([[[A, B], ["l1 2"]]]);
    });

    it("get a picture later when the first cut had none", () => {
      const without = addNote([], note({ ...cut("l1", "1", A), plane: null }));
      const later = addNote(without, note(cut("l1", "2", A)));
      expect(later.flatMap((n) => n.pictures)).toEqual([cut("l1", "2", A)]);
      const never = addNote([], about("a", [A]));
      expect(seen(addNote(never, note(cut("l1", "1", A))))).toEqual([[[A], ["l1 1"]]]);
    });

    it("keep the other part that the same words are about", () => {
      const two = addNote([], note(cut("l1", "1", A), cut("l2", "1", A)));
      const [last, ...none] = addNote(two, note(cut("l1", "2", A)));
      expect(none).toEqual([]);
      expect(seen([last])).toEqual([[[A], ["l1 2", "l2 1"]]]);
    });

    it("leave refusals and other projects as they are", () => {
      const refused = [{ ...first[0], refused: [no] }, ...addNote([], { ...first[0], path: "b" })];
      const next = addNote(refused, note(cut("l1", "2", A), cut("l2", "2", C)));
      expect(said(next, "a").sort()).toEqual([A, C, no].sort());
      expect(next[0]).toMatchObject({ lines: [], refused: [no] });
      expect(next[1]).toBe(refused[1]);
    });
  });

  it("show what was refused as long as they say so", () => {
    const refusedPictures = [{ link: "l1", sig: "1", name: "lid", plane: null, lines: [] }];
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

  it("show what was refused in the version that the project has by now", () => {
    const part = (sig: string) => ({ link: "l1", sig, name: "lid", plane: null, lines: [] });
    const refused = (sig: string) => ({ ...about("a", [], [no]), refusedPictures: [part(sig)] });
    const shown = (notes: Note[]) => notes.map((n) => n.refusedPictures);
    const other = { ...refused("1"), path: "b" };
    const first = addNote([about("a", ["pin: moved"]), other], refused("1"));
    // The same words again, but the project was updated in the slicer meanwhile.
    expect(shown(addNote(first, refused("2")))).toEqual([undefined, [part("1")], [part("2")]]);
    expect(said(addNote(first, refused("2")), "a")).toEqual(["pin: moved", no]);

    // Without another refusal, the list says it.
    const list = (links: object[], error: string | null = null) =>
      [{ path: "a", error, links }] as ProjectView[];
    const link = (sig: string | null) => ({ id: "l1", state: "updateAvailable", sig });
    expect(shown(solved(first, list([link("2")])))).toEqual([undefined, [part("1")], [part("2")]]);
    for (const same of [list([link("1")]), list([link(null)]), list([], "unreadable"), []]) {
      expect(solved(first, same)).toBe(first);
    }
    // The part is not in the project any more.
    const gone = [{ ...link("1"), id: "l2" }];
    expect(shown(solved(first, list(gone)))).toEqual([undefined, [part("1")], []]);
  });

  it("name a part so that it cannot be taken for another one", () => {
    const names = (...parts: [name: string, file: string][]) => {
      const links = parts.map(([part_name, meshFile], i) => ({
        ...{ id: `l${i}`, source: { part_name }, meshFile },
      }));
      return links.map(({ id }) => partName(links as LinkView[], id));
    };
    const [lid, file] = ["lid", "lid.stl"];
    expect(names([lid, file], ["pin", "pin.stl"])).toEqual([{ name: lid }, { name: "pin" }]);
    expect(names([lid, file], [lid, "lid_2.stl"])).toEqual([{ name: file }, { name: "lid_2.stl" }]);
    // Nothing tells them apart but their place.
    const same = (i: number, n: number) => ({ name: `lid, ${i} of ${n}`, sharedName: lid });
    expect(names([lid, file], [lid, file], ["pin", ""], [lid, file])).toEqual([
      ...[same(1, 3), same(2, 3)],
      ...[{ name: "pin" }, same(3, 3)],
    ]);
    expect(names([lid, ""], [lid, ""])).toEqual([same(1, 2), same(2, 2)]);
    expect(partName([], "l1")).toEqual({ name: "" });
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
