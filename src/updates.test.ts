import { describe, expect, it } from "vitest";
import type { LinkState, LinkView, ProjectView } from "./types";
import { appliedText, followsChanges, question, Taken, updatedText, updateKeys } from "./updates";

function project(name: string, states: LinkState[], newest = "s1"): ProjectView {
  const links = states.map((state, i) => ({ id: `l_${i}`, state, newest }) as LinkView);
  return { path: `/lib/${name}.3mf`, name, links } as unknown as ProjectView;
}

describe("updateKeys", () => {
  it("tells one update of a part from the next", () => {
    const keys = updateKeys([project("a", ["updateAvailable", "current"])]);
    expect(keys).toHaveLength(1);
    expect(updateKeys([project("a", ["updateAvailable"])])).toEqual(keys);
    expect(updateKeys([project("a", ["updateAvailable"], "s2")])).not.toEqual(keys);
    expect(updateKeys([project("b", ["updateAvailable"])])).not.toEqual(keys);
  });
});

describe("Taken", () => {
  const p = project("a", ["updateAvailable", "updateAvailable"]);
  const states = (t: Taken, of = p) => t.shown([of])[0].links.map((l) => l.state);

  it("shows what the open project has until it is saved", () => {
    const t = new Taken();
    t.add(p, ["l_0"]);
    expect(states(t)).toEqual(["inOpenProject", "updateAvailable"]);
    t.keepOnly({ path: p.path, dirty: true });
    expect(states(t)).toEqual(["inOpenProject", "updateAvailable"]);
    // The part changed once more.
    expect(states(t, project("a", ["updateAvailable"], "s2"))).toEqual(["updateAvailable"]);
    t.keepOnly({ path: p.path, dirty: false });
    expect(states(t)).toEqual(["updateAvailable", "updateAvailable"]);
  });

  it("forgets it when the project is closed", () => {
    const t = new Taken();
    t.add(p, ["l_0"]);
    t.keepOnly({ path: null, dirty: false });
    expect(states(t)[0]).toBe("updateAvailable");
  });
});

describe("followsChanges", () => {
  const linked = [project("a", ["current"])];

  it("looks for changes unasked, unless the user wants none of it", () => {
    expect(followsChanges(linked, "onClick")).toBe(true);
    expect(followsChanges(linked, "automatic")).toBe(true);
    expect(followsChanges(linked, "manual")).toBe(false);
    expect(followsChanges(linked, undefined)).toBe(false);
  });

  it("needs a part to follow", () => {
    expect(followsChanges([], "onClick")).toBe(false);
    expect(followsChanges([project("a", ["detached"])], "onClick")).toBe(false);
  });
});

describe("question", () => {
  it("asks where a moved part belongs", () => {
    const parts = [{ meshFile: "lid.stl", cut: false, stay: "s", follow: "f" }];
    const asked = question({ kind: "moved", parts });
    expect(asked?.parts).toEqual([{ name: "lid", lines: ["Keep: s", "Move: f"] }]);
    expect(asked?.choices.map((c) => c.answers.whenMoved)).toEqual(["stay", "follow"]);
  });

  it("shows how much a cut part changed", () => {
    const part = { meshFile: "a.stl", sizeBefore: [30, 20, 5.001], sizeAfter: [30, 20, 9] };
    const parts = [{ ...part, stayed: 0.412 }];
    const asked = question({ kind: "unsure", parts });
    expect(asked?.parts[0].lines).toEqual([
      "Before: 30 x 20 x 5 mm",
      "After: 30 x 20 x 9 mm",
      "41% of the old surface is still there",
    ]);
    expect(asked?.choices.map((c) => c.label)).toEqual(["Skip this part", "Update anyway"]);
    const lost = question({ kind: "unsure", parts: [{ ...part, sizeAfter: [], stayed: null }] });
    expect(lost?.parts[0].lines[1]).toBe("After: not known");
    expect(lost?.choices).toHaveLength(1);
    const two = question({ kind: "unsure", parts: [...parts, { ...part, stayed: null }] });
    expect(two?.parts[1].lines).toHaveLength(2);
    expect(two?.choices[0]).toEqual({
      label: "Skip these parts",
      answers: { whenUnsure: "skip" },
    });
  });

  it("has nothing to ask when it is done", () => {
    expect(question({ kind: "done", warnings: [] })).toBeNull();
  });
});

describe("updatedText", () => {
  it("counts the parts the user left out", () => {
    const outcome = { kind: "done" as const, warnings: [] };
    const done = { updated: 1, skipped: 2, outcome, problems: [] };
    expect(updatedText(done, "box").text).toBe("1 part updated in box, 2 left as before");
  });

  it("says what was done and what was not", () => {
    const done = { kind: "done" as const, warnings: ["lid: paint lost"] };
    expect(updatedText({ updated: 2, skipped: 0, outcome: done, problems: [] }, "box")).toEqual({
      text: "2 parts updated in box\nlid: paint lost",
      bad: false,
    });
    const partly = updatedText(
      { updated: 1, skipped: 0, outcome: done, problems: ["pin: offline"] },
      "box",
    );
    expect(partly.bad).toBe(true);
    expect(partly.text).toContain("pin: offline");
    const open = updatedText(
      { updated: 0, skipped: 0, outcome: { kind: "open" }, problems: [] },
      "box",
    );
    expect(open.bad).toBe(true);
    expect(open.text).toContain("open");
  });
});

describe("appliedText", () => {
  const names = new Map([["l_1", "lid"]]);
  it("asks to save, and names what was left out", () => {
    const text = appliedText(
      [
        { linkId: "l_0", ok: true, status: "updated" },
        { linkId: "l_1", ok: false, status: "declined" },
      ],
      names,
      "updated",
    );
    expect(text).toEqual({
      text: "1 part updated. Save the project to keep it.\nlid: left as it was",
      bad: false,
    });
  });
  it("gives the reason of the app, or at least the kind of failure", () => {
    const failed = (error?: string) =>
      appliedText([{ linkId: "x", ok: false, status: "failed", error }], names, "added");
    expect(failed("no cut")).toEqual({ text: "A part: no cut", bad: true });
    expect(failed().text).toBe("A part: failed");
    expect(appliedText([], names, "added").text).toBe("Nothing changed");
  });
});
