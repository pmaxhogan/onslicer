import { describe, expect, it } from "vitest";
import { problem, sendRows, sendTargets, sentText } from "./send";
import type { ItemSource, Part, ProjectView, Sent } from "./types";

const part = (partId: string, name: string, more: Partial<Part> = {}): Part => ({
  partId,
  name,
  bodyType: "solid",
  isMesh: false,
  thumbHref: null,
  ...more,
});

const source = (partId: string, configuration = "", configLabel = ""): ItemSource => ({
  documentId: "d1",
  wvm: "w",
  wvmId: "w1",
  elementId: "e1",
  partId,
  configuration,
  configLabel,
  designator: "",
});

describe("sendRows", () => {
  it("lists what can be printed", () => {
    const rows = sendRows([
      part("A", "lid"),
      part("B", "lid"),
      part("C", "skin", { bodyType: "sheet" }),
      part("D", "set", { bodyType: "composite" }),
    ]);
    expect(rows.map((r) => r.name)).toEqual(["lid", "lid", "set"]);
  });

  it("has one row for all instances of a part in one configuration", () => {
    const rows = sendRows([
      part("i1", "pin <1>", { source: source("P") }),
      part("i2", "group <1> / pin <2>", { source: source("P") }),
      part("i3", "pin <3>", { source: source("P", "Size=L", "Size L") }),
    ]);
    expect(rows.map((r) => [r.name, r.note, r.parts.length])).toEqual([
      ["pin", "", 2],
      ["pin", "Size L", 1],
    ]);
  });
});

const project = (name: string, docId: string, error: string | null = null) =>
  ({
    name,
    path: `/${name}.3mf`,
    error,
    links: [{ source: { document_id: docId, assembly: null } }],
  }) as unknown as ProjectView;

it("sendTargets puts the document's own projects first", () => {
  const all = [project("a", "d2"), project("b", "d1"), project("c", "d1", "broken")];
  expect(sendTargets(all, "d1").map((p) => p.name)).toEqual(["b", "a"]);
});

describe("results", () => {
  it("say why nothing was written", () => {
    expect(problem({ kind: "done", warnings: [] })).toBeNull();
    expect(problem({ kind: "open" })).toContain("Close it");
    expect(problem({ kind: "changed" })).toContain("Try again");
    expect(problem({ kind: "refused", reasons: ["a", "b"] })).toBe("a\nb");
    expect(problem({ kind: "refused", reasons: [] })).toContain("refused");
    expect(problem({ kind: "failed", error: "x" })).toBe("x");
    const moved = { meshFile: "lid.stl", cut: false, stay: "", follow: "" };
    expect(problem({ kind: "moved", parts: [moved] })).toContain("lid.stl");
  });

  it("say what was left out", () => {
    const sent: Sent = {
      path: "/a.3mf",
      added: 2,
      present: ["pin"],
      failed: ["skin: no mesh"],
      outcome: { kind: "done", warnings: ["overlaps"] },
    };
    expect(sentText(sent, "box").split("\n")).toEqual([
      "2 parts added to box",
      "Already there: pin",
      "Not exported: skin: no mesh",
      "overlaps",
    ]);
    const none = { ...sent, added: 0, present: [], failed: [], outcome: { kind: "open" } as const };
    expect(sentText(none, "box")).toBe("Nothing new for box");
  });

  // `present`: the linked part or a piece of it is in the project. `onlyName`: only
  // another part from a file of that name is, and it is in the way.
  it("say which case of already there it is", () => {
    const sent = {
      path: "/a.3mf",
      added: 0,
      present: ["pin"],
      onlyName: ["lid"],
      failed: [],
      outcome: { kind: "done" as const, warnings: [] },
    };
    const lines = sentText(sent, "box").split("\n");
    expect(lines).toContain("Already there: pin");
    const other = lines.filter((l) => l.includes("lid"));
    expect(other).toHaveLength(1);
    expect(other[0]).toContain("another part");
    expect(other[0]).not.toContain("Already there");
  });
});
