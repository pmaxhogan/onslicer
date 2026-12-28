import { describe, expect, it } from "vitest";
import {
  countState,
  emptyText,
  filterProjects,
  projectHtml,
  updatable,
  usesDocument,
} from "./projects";
import type { LinkSource, LinkState, LinkView, ProjectView } from "./types";

function link(source: Partial<LinkSource>, state: LinkState = "current", pieces = 0): LinkView {
  return {
    id: "l_1",
    meshFile: "x.stl",
    pieces,
    left: [],
    state,
    newest: null,
    source: {
      kind: "part",
      document_id: "d1",
      document_name: "sample",
      element_id: "e1",
      element_name: "body",
      part_id: "JHD",
      part_name: "shell",
      configuration_label: "",
      assembly: null,
      ...source,
    },
  } as unknown as LinkView;
}

function project(name: string, links: LinkView[], extra: Partial<ProjectView> = {}): ProjectView {
  return {
    path: `/lib/${name}/${name}.3mf`,
    name,
    folder: name,
    modifiedMs: Date.UTC(2026, 11, 1),
    links,
    unreadable: 0,
    known: true,
    pictureOld: false,
    error: null,
    ...extra,
  };
}

const assembly = {
  document_id: "d2",
  element_id: "a1",
  element_name: "full set",
  count_seen: 4,
};
const box = project("box", [link({}), link({ part_name: "lid" }, "updateAvailable", 2)]);
const lamp = project("lamp", [link({ part_name: "pin", assembly } as Partial<LinkSource>)]);
const all = [box, lamp];

describe("filterProjects", () => {
  const names = (query: string, doc: string | null = null) =>
    filterProjects(all, query, doc).map((p) => p.name);

  it("searches names and sources, every word", () => {
    expect(names("")).toEqual(["box", "lamp"]);
    expect(names("BOX")).toEqual(["box"]);
    expect(names("sample lid")).toEqual(["box"]);
    expect(names("full set")).toEqual(["lamp"]);
    expect(names("box pin")).toEqual([]);
  });

  it("selects the projects made from a document or its assembly", () => {
    expect(names("", "d1")).toEqual(["box", "lamp"]);
    expect(names("", "d2")).toEqual(["lamp"]);
    expect(usesDocument(box, "d2")).toBe(false);
  });
});

// Waits for contract 7 of the project tool: until then nothing says that a part stayed old
// only because it has nothing but the shape of the linked one (`by`).
describe("parts that stayed old and can be updated, too", () => {
  const left = (n: number, more: object = {}) => ({
    guid: `g${n}`,
    name: "shell.stl",
    object: `box <${n}>`,
    reason: "unanswered",
    by: "shape",
    ...more,
  });
  const shown = (...parts: object[]) =>
    projectHtml(project("x", [{ ...link({}), left: parts as LinkView["left"] }]), "x");
  const count = (html: string, text: string) => html.split(text).length - 1;
  const ONE = "Update this one, too";
  const ALL = /Update these (\d+), too/g;

  it("have one button for all that only have the shape, and keep their own", () => {
    const html = shown(
      ...[1, 2, 3].map((n) => left(n)),
      // Another part can have this name, and a yes is for this one alone.
      left(4, { by: undefined }),
      left(5, { by: "something new" }),
      // A yes cannot work for these.
      left(6, { reason: "not-clear" }),
      left(7, { reason: undefined, by: undefined }),
    );
    expect([...html.matchAll(ALL)].map((m) => m[1])).toEqual(["3"]);
    expect(count(html, ONE)).toBe(5);
  });

  it("have their names before the button, as another part can have that shape", () => {
    const html = shown(left(1), left(2), left(3));
    const button = html.search(ALL);
    expect(button).toBeGreaterThan(-1);
    for (const n of [1, 2, 3]) {
      const at = html.indexOf(`shell in box &lt;${n}&gt;`);
      expect(at).toBeGreaterThan(-1);
      expect(at).toBeLessThan(button);
    }
  });

  it("have no button for all when there is one", () => {
    const html = shown(left(1), left(2, { by: undefined }));
    expect(html).not.toMatch(ALL);
    expect(count(html, ONE)).toBe(2);
  });

  const no = { reason: "answered-no" };

  it("keep their own button after a no, but are not taken along with the others", () => {
    const html = shown(left(1), left(2), left(3, no));
    expect([...html.matchAll(ALL)].map((m) => m[1])).toEqual(["2"]);
    expect(count(html, ONE)).toBe(3);
    expect(count(html, "you said that it does not belong to")).toBe(1);
    expect(shown(left(1, no), left(2, no))).not.toMatch(ALL);
  });

  it("can be taken after all when a no has left the link without a part", () => {
    const row = { ...link({}, "noPart"), left: [left(1, no)] as LinkView["left"] };
    const html = projectHtml(project("x", [row]), "x");
    expect(count(html, ONE)).toBe(1);
    expect(html).not.toContain("update available");
    // That would add the part a second time, beside this one.
    expect(html).not.toContain("send the part again");
  });
});

it("says when the picture is from before an update", () => {
  expect(projectHtml(box, "x")).not.toContain("picture");
  expect(projectHtml({ ...box, pictureOld: true }, "x")).toContain(
    "The picture is from before the last update.",
  );
});

it("counts states and projects with updates", () => {
  expect(countState(box, "updateAvailable")).toBe(1);
  expect(updatable(all)).toBe(1);
});

describe("projectHtml", () => {
  it("shows each part with its source, state and pieces", () => {
    const html = projectHtml(box, "Show in Finder");
    expect(html).toContain("1 update available");
    expect(html).toContain("sample / body");
    expect(html).toContain("2 pieces");
    expect(html).toContain("Show in Finder");
  });

  it("tells of each part that was left as it was", () => {
    const left = [{ name: "<shell>_2" }, { name: "shell_3" }, { name: "" }];
    const html = projectHtml(project("x", [{ ...link({}), left }]), "x");
    expect(html.match(/was not updated/g)).toHaveLength(3);
    expect(html).toContain("&lt;shell&gt;_2 was not updated: nothing says which body");
    expect(html).toContain("A part was not updated");
    expect(projectHtml(box, "x")).not.toContain("was not updated");
  });

  it("has a line for each of two parts of one name that were left", () => {
    const left = [{ name: "shell.stl" }, { name: "shell.stl" }];
    const html = projectHtml(project("x", [{ ...link({}), left }]), "x");
    expect(html.match(/shell\.stl was not updated/g)).toHaveLength(2);
  });

  // Pieces of it can still be there, and would stay beside a part that is sent again.
  it("does not advise to send a part again before a look at the plate", () => {
    const html = projectHtml(project("x", [link({}, "noPart")]), "x");
    const title = /class="chip noPart" title="([^"]*)"/.exec(html)?.[1] ?? "";
    expect(title).not.toContain("send the part again to add it");
    expect(title).toMatch(/open the project/i);
    expect(title).toContain("pieces");
  });

  it("shows how many an assembly has and opens the assembly's document", () => {
    const html = projectHtml(lamp, "x");
    expect(html).toContain("4x pin");
    expect(html).toContain("sample / full set");
    expect(html).toContain('data-doc="d2"');
  });

  it("escapes names, and tells about configurations and folders", () => {
    const l = link({ part_name: "<b>", configuration_label: "Wall 3 mm" }, "sourceMissing");
    const html = projectHtml(project("x", [l], { path: "/lib/<my>/x/x.3mf" }), "x");
    expect(html).toContain("&lt;b&gt; (Wall 3 mm)");
    expect(html).toContain("1 source missing");
    expect(html).toContain("/lib/&lt;my&gt;/x<");
  });

  // Where a project was saved is asked more often than anything else about it.
  it("says in which folder a project is, and when it was changed", () => {
    const html = projectHtml(box, "x");
    const [name, date, folder] = [">box</span>", 'class="date"', 'class="folder"'].map((s) =>
      html.indexOf(s),
    );
    expect(name).toBeGreaterThan(-1);
    expect(date).toBeGreaterThan(name);
    expect(folder).toBeGreaterThan(name);
    expect(html).toContain(">/lib/box</div>");
    const path = "C:\\Users\\me\\projects\\lamp\\lamp 2.3mf";
    expect(projectHtml({ ...lamp, path }, "x")).toContain(">C:\\Users\\me\\projects\\lamp</div>");
    const unreadable = project("x", [], { error: "bad file" });
    expect(projectHtml(unreadable, "x")).toContain(">/lib/x</div>");
  });

  it("says what it cannot read", () => {
    expect(projectHtml(project("x", [], { error: "bad file" }), "x")).toContain("bad file");
    expect(projectHtml(project("x", [link({})], { known: false }), "x")).toContain("not opened");
    expect(projectHtml(project("x", [link({})]), "x")).not.toContain("not opened");
    const newer = projectHtml(project("x", [link({}, "tabChanged")], { unreadable: 1 }), "x");
    expect(newer).toContain("1 link made by a newer version");
    expect(newer).toContain("1 part may have changed");
  });
});

it("tells an empty library from an empty search", () => {
  const view = { library: "/lib", projects: [] };
  expect(emptyText(view, true)).toBe("No project matches.");
  expect(emptyText(view, false)).toContain("/lib");
});
