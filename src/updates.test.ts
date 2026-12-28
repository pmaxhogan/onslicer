import { describe, expect, it } from "vitest";
import type { LinkState, LinkView, ProjectView, UnsurePart } from "./types";
import {
  addAnswers,
  appliedText,
  closedText,
  leftInPart,
  linkWarnings,
  mayBeThere,
  besideLegend,
  compareLegend,
  NO_PREVIEW,
  nextAnswers,
  notKept,
  partHtml,
  question,
  skippedYes,
  toKeep,
  toSend,
  updatedText,
  updateKeys,
} from "./updates";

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

const unsure = (name: string): UnsurePart => ({
  link: `l_${name}`,
  meshFile: `${name}.stl`,
  unclear: false,
  readings: [],
  stuck: null,
  sizeBefore: [],
  sizeAfter: [1, 2, 3],
  stayed: null,
});

describe("an old cut that can be read in several ways", () => {
  const reading = (n: number, likely = false, pieces = ["bar_A", "bar_B"]) => ({
    n,
    text: `cut at x = ${n}`,
    likely,
    pieces,
  });
  const bar = { ...unsure("bar"), unclear: true, readings: [reading(1, true), reading(3)] };
  const ask = (...parts: UnsurePart[]) => question({ kind: "unsure", parts });

  it("is asked about before anything can be updated anyway", () => {
    const asked = ask(unsure("lid"), bar);
    expect(asked?.parts.map((p) => p.name)).toEqual(["bar"]);
    expect(asked?.choices.map((c) => c.answers)).toEqual([{}]);
  });

  it("proposes the likely one, and else nothing", () => {
    const options = ask(bar)?.parts[0].options;
    expect(options?.map((o) => o.first)).toEqual([true, false, false]);
    expect(options?.map((o) => o.label)).toEqual([
      "cut at x = 1 - the likely one",
      "cut at x = 3",
      "Leave this part as it is",
    ]);
    expect(options?.map((o) => o.answers)).toEqual([
      { readings: [{ link: "l_bar", n: 1 }] },
      { readings: [{ link: "l_bar", n: 3 }] },
      { leave: ["l_bar"] },
    ]);
    const open = ask({ ...bar, readings: [reading(1), reading(2, false, ["bar_C"])] });
    expect(open?.parts[0].options?.map((o) => o.first)).toEqual([false, false, true]);
    expect(open?.parts[0].options?.[1].label).toBe("cut at x = 2 (bar_C)");
  });

  it("says that all places can be wrong when none fits both halves", () => {
    const about = (...of: string[][]) => {
      const readings = of.map((pieces, i) => reading(i + 1, false, pieces));
      return ask({ ...bar, readings })?.parts[0];
    };
    const apart = about(["bar_A"], ["bar_B"], ["bar_A"], ["bar_B"]);
    expect(apart?.lines).toEqual([]);
    expect(apart?.caution).toContain("none of these places is right: leave the part as it is, or");
    expect(apart?.caution).toContain("delete the pieces in the slicer, save, and update again.");
    expect(apart?.caution).toContain("send the part again instead.");
    // What is offered stays the same.
    expect(apart?.options).toHaveLength(5);
    expect(apart?.options?.map((o) => o.first)).toEqual([false, false, false, false, true]);
    // One place for both, or only one half that fits in more than one.
    expect(about(["bar_A", "bar_B"], ["bar_A"], ["bar_B"])?.caution).toBeUndefined();
    expect(about(["bar_B"], ["bar_B"])?.caution).toBeUndefined();
    // With two cuts, every piece has places of its own.
    expect(about(["bar_A"], ["bar_B"], ["bar_C"])?.caution).toBeUndefined();
  });

  it("proposes no likely place when none fits both halves", () => {
    const readings = [reading(1, true, ["bar_A"]), reading(2, true, ["bar_B"]), reading(3)];
    const first = (n: number) => {
      const part = ask({ ...bar, readings: readings.slice(0, n) })?.parts[0];
      return part?.options?.map((o) => o.first);
    };
    expect(first(2)).toEqual([false, false, true]);
    // The third one fits both.
    expect(first(3)).toEqual([true, false, false, false]);
  });

  it("comes with a picture of each place, and one without a cut", () => {
    const plane = (offset: number) => ({ normal: [1, 0, 0] as [number, number, number], offset });
    const at = (n: number, pieces: string[], planes = [plane(n)]) => ({
      ...reading(n, false, pieces),
      planes,
    });
    const about = (...readings: UnsurePart["readings"]) => ask({ ...bar, readings })?.parts[0];
    const cuts = (part: ReturnType<typeof about>) => part?.options?.map((o) => o.cut);
    const none = { planes: [], sides: false };

    const both = about(at(1, ["bar_A", "bar_B"]), at(3, ["bar_A", "bar_B"]));
    expect(cuts(both)).toEqual([
      { planes: [plane(1)], sides: true },
      { planes: [plane(3)], sides: true },
      none,
    ]);
    expect(both?.legend).toMatch(/^Yellow and violet are the two sides of the cut\.$/);
    expect(NO_PREVIEW).toContain("not what the update will make");

    const apart = about(at(1, ["bar_A"]), at(3, ["bar_B"]));
    expect(cuts(apart)?.map((c) => c?.sides)).toEqual([false, false, false]);
    expect(apart?.legend).toMatch(
      /^Yellow is the piece that the choice names, grey is the rest\.$/,
    );
    // Its name is not in the choices then.
    expect(about(at(1, ["bar_B"]), at(3, ["bar_B"]))?.legend).toMatch(/^Yellow is bar_B, grey is/);
    const mixed = about(at(1, ["bar_A", "bar_B"]), at(3, ["bar_B"]));
    expect(mixed?.legend).toMatch(/sides of the cut\. If a choice names one piece, yellow is that/);
    // Between two cuts there is one piece, however many have that place.
    const middle = about(at(1, ["bar_A", "bar_B"], [plane(1), plane(3)]));
    expect(cuts(middle)?.[0]?.sides).toBe(false);
  });

  it("has no pictures when a place is not known, and is the same without them", () => {
    const planes = [{ normal: [1, 0, 0] as [number, number, number], offset: 1 }];
    const drawn = ask({ ...bar, readings: bar.readings.map((r) => ({ ...r, planes })) });
    for (const readings of [
      bar.readings,
      [
        { ...bar.readings[0], planes },
        { ...bar.readings[1], planes: [] },
      ],
    ]) {
      const part = ask({ ...bar, readings })?.parts[0];
      expect(part?.legend).toBeUndefined();
      expect(part?.options?.some((o) => o.cut)).toBe(false);
      const plain = drawn?.parts[0].options?.map(({ label, answers, first }) => ({
        label,
        answers,
        first,
      }));
      expect(part?.options).toEqual(plain);
      expect(part?.lines).toEqual(drawn?.parts[0].lines);
    }
  });

  it("compares a part that changed a lot, unless the slicer asks or it was not found", () => {
    const changed = { ...bar, unclear: false, readings: [], sizeBefore: [1], sizeAfter: [2] };
    const asked = ask(changed);
    expect(asked?.parts.map((p) => [p.link, p.compare])).toEqual([["l_bar", true]]);
    expect(asked?.pictures).toContain("not your project");
    expect(ask({ ...changed, sizeAfter: [] })?.parts[0].compare).toBe(false);
    expect(ask({ ...changed, code: "cut-body-added" })?.parts[0].compare).toBeUndefined();
    expect(ask(bar)?.pictures).toBe(NO_PREVIEW);
  });

  it("cannot be answered when nobody can tell", () => {
    const [part] = ask({ ...bar, readings: [], stuck: "too old" })?.parts ?? [];
    expect(part.options).toHaveLength(1);
    expect(part.lines).toEqual(["too old"]);
  });

  it("keeps the answers in the order of the questions", () => {
    const one = addAnswers({ whenMoved: "stay" }, { readings: [{ link: "l_bar", n: 3 }] });
    const two = addAnswers(one, { readings: [{ link: "l_bar", n: 1 }], leave: ["l_lid"] });
    expect(two).toEqual({
      whenMoved: "stay",
      readings: [
        { link: "l_bar", n: 3 },
        { link: "l_bar", n: 1 },
      ],
      samePart: {},
      sameName: [],
      leave: ["l_lid"],
    });
  });
});

describe("a body of a split part that may be another one now", () => {
  const body = (part: string) => ({ part, sizeBefore: [10, 15, 10], sizeAfter: [4, 4, 30] });
  const lid = { ...unsure("lid"), replaced: [body("lid.stl_2")], replacedId: "0f", backups: 5 };
  const ask = (...parts: UnsurePart[]) => question({ kind: "unsure", parts });

  it("is never proposed to be the same, and comes before updating anyway", () => {
    const asked = ask(unsure("pin"), lid);
    expect(asked?.parts).toHaveLength(1);
    expect(asked?.parts[0].lines).toEqual(["lid.stl_2: 10 x 15 x 10 mm before, 4 x 4 x 30 mm now"]);
    expect(asked?.text).toContain("kept beside it, in .onslicer/backups, for the next 5 updates.");
    expect(ask({ ...lid, backups: null })?.text).toContain("in .onslicer/backups.");
    expect(asked?.choices.map((c) => c.answers)).toEqual([{}]);
    const options = asked?.parts[0].options;
    expect(options?.map((o) => o.first)).toEqual([false, true]);
    expect(options?.map((o) => o.answers)).toEqual([
      { samePart: { l_lid: "0f" } },
      { leave: ["l_lid"] },
    ]);
  });

  it("is shown as the part before and after, beside pictures of a cut", () => {
    const alone = ask(lid);
    expect(alone?.parts[0]).toMatchObject({ compare: true, link: "l_lid" });
    expect(alone?.pictures).toContain("before and after");
    expect(alone?.pictures).not.toContain(NO_PREVIEW);
    const planes = [{ normal: [1, 0, 0] as [number, number, number], offset: 1 }];
    const readings = [{ n: 1, text: "cut at x = 1", likely: false, pieces: ["pin_A"], planes }];
    const both = ask({ ...unsure("pin"), unclear: true, readings }, lid);
    expect(both?.parts.map((p) => Boolean(p.compare))).toEqual([false, true]);
    expect(both?.pictures).toContain(NO_PREVIEW);
    expect(both?.pictures).toContain("before and after");
  });

  it("is answered anew when it is asked again", () => {
    const again = addAnswers({ samePart: { l_lid: "0f" } }, { samePart: { l_lid: "a1" } });
    expect(again.samePart).toEqual({ l_lid: "a1" });
  });

  it("is one answer for all bodies of a file", () => {
    const two = ask({ ...lid, replaced: [body("lid.stl_2"), body("lid.stl_3")] });
    expect(two?.parts[0].lines).toHaveLength(2);
    expect(two?.parts[0].options?.[0].label).toContain("All");
  });

  it("is asked together with where an old cut was", () => {
    const readings = [{ n: 1, text: "cut at x = 1", likely: false, pieces: [] }];
    const both = ask({ ...lid, unclear: true, readings });
    expect(both?.parts.map((p) => p.options?.length)).toEqual([2, 2]);
    expect(both?.text).toMatch(/Where was it cut.*\n\n.*same part/s);
  });
});

// Waits for contract 7 of the project tool ("cut-found-by-shape").
describe("parts that only have the shape of pieces of a linked one", () => {
  const half = (name: string) => ({ name, object: "box", piece: "", sizeHere: [60, 20, 5] });
  const lid = {
    ...unsure("lid"),
    sameShape: [half("lid.stl_A"), half("lid.stl_B")],
    sameShapeId: "5c",
    backups: 5,
  } as UnsurePart;
  const ask = (...parts: UnsurePart[]) => question({ kind: "unsure", parts });
  const all = (q: ReturnType<typeof ask>) =>
    [
      q?.text,
      ...(q?.parts ?? []).flatMap((p) => [...p.lines, ...(p.options ?? []).map((o) => o.label)]),
    ].join("\n");

  it("are asked about once for the whole file, and nothing is chosen for the user", () => {
    const asked = ask(lid);
    expect(asked?.parts).toHaveLength(1);
    const said = all(asked);
    expect(said).toContain("lid.stl_A");
    expect(said).toContain("lid.stl_B");
    expect(said).toContain(
      "have the shape of pieces of lid.stl, but nobody has confirmed that they are. Are they?",
    );
    const options = asked?.parts[0].options ?? [];
    expect(options.map((o) => o.answers)).toEqual([
      { leave: ["l_lid"] },
      { sameShape: { l_lid: { yes: true, id: "5c" } } },
      { sameShape: { l_lid: { yes: false, id: "5c" } } },
    ]);
    expect(options.map((o) => o.first)).toEqual([true, false, false]);
  });

  // "later" is true as long as the list keeps the button after a no, and the engine sends
  // the yes: "keep their own button after a no, but are not taken along with the others" in
  // projects.test.ts, a_part_that_was_answered_with_no_can_be_taken_after_all in project.rs.
  it("say at the no what becomes of them and of the other half", () => {
    expect(all(ask(lid))).toContain(
      "They stay as they are, are not linked to Onshape, and are not asked about again. " +
        "You can still link each of them later, in the list of projects. " +
        "The other parts of lid.stl are updated: if these are the other half of a cut, " +
        "the halves no longer fit.",
    );
  });

  // Also a project that has all its ids can bring this question.
  it("are never explained by ids that the project has lost", () => {
    const said = all(ask(lid));
    expect(said).toContain("have the shape of");
    expect(said).not.toMatch(/\bids?\b/i);
  });

  it("come before updating anyway, which is no answer to this", () => {
    const pin = { ...unsure("pin"), sizeBefore: [1, 2, 3], sizeAfter: [4, 5, 6] };
    const asked = ask(pin, lid);
    expect(asked?.parts.map((p) => p.link)).toEqual(["l_lid"]);
    expect(asked?.choices.map((c) => c.answers)).toEqual([{}]);
  });

  it("keep their answer beside those to the questions after it", () => {
    const options = ask(lid)?.parts[0].options ?? [];
    expect(options).toHaveLength(3);
    const [, yes, no] = options;
    const pin = { sameShape: { l_pin: { yes: true, id: "9f" } } } as (typeof no)["answers"];
    const both = addAnswers(addAnswers(pin, no.answers), { whenUnsure: "apply" });
    expect(toSend(both)).toMatchObject({
      whenUnsure: "apply",
      sameShape: { l_pin: { yes: true, id: "9f" }, l_lid: { yes: false, id: "5c" } },
    });
    // The parts changed since: it is another question.
    const again = { sameShape: { l_lid: { yes: true, id: "77" } } } as (typeof no)["answers"];
    expect(addAnswers(yes.answers, again)).toMatchObject(again);
  });
});

describe("a part that only has the name of the linked one", () => {
  const part = (id: string, bound = false) => ({
    id,
    name: "lid.stl",
    object: "box",
    sizeHere: [60, 40, 5],
    sizeLinked: [60, 40, 8],
    bound,
  });
  const lid = { ...unsure("lid"), sameName: [part("7a")] };
  const ask = (...parts: UnsurePart[]) => question({ kind: "unsure", parts });

  it("is left alone until the user says what it is", () => {
    const asked = ask(unsure("pin"), lid);
    expect(asked?.text).toContain("has the name of a linked part");
    expect(asked?.choices.map((c) => c.answers)).toEqual([{}]);
    expect(asked?.parts).toHaveLength(1);
    expect(asked?.parts[0].name).toBe("lid in box");
    expect(asked?.parts[0].lines).toEqual([
      "60 x 40 x 5 mm here, 60 x 40 x 8 mm when it was linked",
      "No other part in the project is linked to this one in Onshape.",
    ]);
    const options = asked?.parts[0].options;
    expect(options?.map((o) => o.first)).toEqual([true, false]);
    expect(options?.map((o) => o.answers)).toEqual([
      { leave: ["l_lid"] },
      { sameName: [{ link: "l_lid", id: "7a" }] },
    ]);
    expect(options?.[0].label).toBe("Decide later: leave it as it is for now");
  });

  it("says where the project from before is, once however much is asked", () => {
    const kept = "kept beside it, in .onslicer/backups";
    const count = (text = "") => text.split(kept).length - 1;
    const text = ask({ ...lid, backups: 5 })?.text;
    expect(text).toContain(`A yes cannot be undone here, but the project from before is ${kept}`);
    expect(text).toContain(", for the next 5 updates.");
    expect(ask(lid)?.text).toContain(`${kept}.`);
    const body = { part: "pin.stl_2", sizeBefore: [1, 1, 1], sizeAfter: [2, 2, 2] };
    const pin = { ...unsure("pin"), replaced: [body], replacedId: "0f", backups: 5 };
    const both = ask(pin, { ...lid, backups: 5 })?.text;
    expect(count(both)).toBe(1);
    // After both questions that it is about.
    expect(both?.indexOf(kept)).toBeGreaterThan(both?.indexOf("has the name of a linked") ?? 0);
    // Where an old cut was is no yes.
    const where = { ...unsure("rod"), unclear: true, backups: 5 };
    expect(count(ask(where)?.text)).toBe(0);
  });

  it("is asked about one by one, and says what else is left", () => {
    const two = ask({ ...lid, sameName: [part("7a"), part("7b")] });
    expect(two?.parts).toHaveLength(2);
    const all = "Decide later: leave all parts from this file as they are for now";
    expect(two?.parts[1].options?.[0].label).toBe(all);
    const linked = ask({ ...lid, sameName: [{ ...part("7a", true), sizeLinked: [], object: "" }] });
    expect(linked?.parts[0].name).toBe("lid");
    expect(linked?.parts[0].options?.[0].label).toBe(all);
    expect(linked?.parts[0].lines).toEqual([
      "60 x 40 x 5 mm here; its size when it was linked is not known",
      "The linked part is in the project, too.",
    ]);
  });

  describe("beside the linked part, with nothing else in doubt", () => {
    const [here, gone] = [part("7a", true), part("9c")];
    const asked = ask(
      { ...lid, sameName: [here, { ...here, id: "7b", object: "plate" }], notNow: true },
      { ...unsure("pin"), sameName: [gone], notNow: false },
    )!;
    const pick = (...chosen: RegExp[]) =>
      chosen
        .map((want, i) => asked.parts[i].options?.find((o) => want.test(o.label))?.answers ?? {})
        .reduce(addAnswers, {});

    it("can wait while the rest is updated, and does unless the user says yes", () => {
      expect(asked.parts.map((p) => p.options?.map((o) => o.label))).toEqual([
        ...[1, 2].map(() => [
          "Not now: leave this one as it is and update the rest",
          "Yes: update it and link it again",
        ]),
        ["Decide later: leave it as it is for now", "Yes: update it and link it again"],
      ]);
      expect(asked.parts.map((p) => p.options?.map((o) => o.first))).toEqual(
        asked.parts.map(() => [true, false]),
      );
      const first = pick(/^Not now/, /^Not now/, /^Decide later/);
      expect(notKept(asked, first)).toBeNull();
      const sent = toSend(first);
      expect(sent.whenUnsure).toBe("skip");
      expect(sent.sameName).toEqual([]);
      expect(sent.leave).toEqual(["l_pin"]);
      expect(sent).not.toHaveProperty("notNow");
      // It holds for the questions after it, too.
      expect(nextAnswers(sent, { moves: { l_lid: "stay" } }).whenUnsure).toBe("skip");
    });
    it("is not left alone beside a yes about the same file", () => {
      const both = pick(/^Yes/, /^Not now/, /^Yes/);
      expect(notKept(asked, both)).toMatch(
        /^lid in box, lid in plate: .*another part.*"Not now" for all of them/,
      );
      // Should it get there all the same, nothing of that file is sent.
      const sent = toSend(both);
      expect(sent.leave).toEqual(["l_lid"]);
      expect(sent.sameName).toEqual([{ link: "l_pin", id: "9c" }]);
      expect(sent).not.toHaveProperty("whenUnsure");
      expect(notKept(asked, pick(/^Not now/, /^Not now/, /^Yes/))).toBeNull();
      const yes = pick(/^Yes/, /^Yes/, /^Yes/);
      expect(notKept(asked, yes)).toBeNull();
      expect(toSend(yes)).not.toHaveProperty("whenUnsure");
    });
    it("updates the rest also when a yes was given to an earlier question", () => {
      const before = {
        sameName: [
          { link: "l_lid", id: "5e" },
          { link: "l_pin", id: "9c" },
        ],
      };
      const next = nextAnswers(before, { notNow: ["l_lid"] });
      expect(next.sameName).toEqual([{ link: "l_pin", id: "9c" }]);
      expect(next.whenUnsure).toBe("skip");
      expect(next.leave ?? []).toEqual([]);
    });
  });

  it("is answered anew when it is asked again", () => {
    const told = (id: string) => ({ link: "l_lid", id });
    const pin = { link: "l_pin", id: "1" };
    const both = addAnswers({ sameName: [told("7a")] }, { sameName: [told("7b")] });
    expect(both.sameName).toEqual([told("7a"), told("7b")]);
    const again = nextAnswers({ sameName: [pin, told("7a")] }, { sameName: [told("9c")] });
    expect(again.sameName).toEqual([pin, told("9c")]);
    expect(nextAnswers({ sameName: [pin] }, { whenMoved: "stay" }).sameName).toEqual([pin]);
  });
});

describe("question", () => {
  it("asks where a moved part belongs", () => {
    const parts = [{ meshFile: "lid.stl", cut: false, stay: "s", follow: "f" }];
    const asked = question({ kind: "moved", parts });
    expect(asked?.parts).toEqual([{ name: "lid", lines: ["Keep: s", "Move: f"] }]);
    expect(asked?.choices.map((c) => c.answers.whenMoved)).toEqual(["stay", "follow"]);
    expect(asked?.text).toContain("seems to have moved");
    expect(asked?.text).not.toContain("grew");
    const cut = question({ kind: "moved", parts: [{ ...parts[0], cut: true }] });
    expect(cut?.text).toContain("If it only grew, keep the place.");
    // The program around the page takes one answer for all, and names no links.
    const two = question(
      {
        kind: "moved",
        parts: ["a", "b"].map((link) => ({ ...parts[0], link })),
      },
      true,
    );
    expect(two?.parts.map((p) => p.options)).toEqual([undefined, undefined]);
    expect(two?.choices.map((c) => c.answers.whenMoved)).toEqual(["stay", "follow"]);
    expect(two?.text).toContain("Your answer goes for all of them.");
    expect(asked?.text).not.toContain("for all");
  });

  it("takes an answer for each of several moved parts, or one for all", () => {
    const moved = (link: string, cut: boolean, by: number[]) => ({
      link,
      meshFile: `${link}.stl`,
      cut,
      by,
      stay: cut ? "cut stays." : "part stays.",
      follow: cut ? "cut moves." : "part moves.",
    });
    const parts = [
      moved("lid", false, [0, 0, 5]),
      moved("pin", true, [-1.25, 0, 0.0001]),
      moved("pin", false, [-1.25, 0, 0]),
    ];
    const asked = question({ kind: "moved", parts })!;
    expect(asked.parts.map((p) => [p.name, p.lines])).toEqual([
      ["lid", ["5 mm along Z"]],
      ["pin", ["-1.25 mm along X"]],
    ]);
    expect(asked.parts.map((p) => [p.link, p.compare])).toEqual([
      ["lid", true],
      ["pin", true],
    ]);
    expect(asked.pictures).toContain("before and after");
    expect(asked.parts[1].options?.map((o) => [o.label, o.first])).toEqual([
      ["Keep: cut stays. part stays.", true],
      ["Move: cut moves. part moves.", false],
    ]);
    const picks = [asked.parts[0].options![1], asked.parts[1].options![0]];
    const picked = picks.map((o) => o.answers).reduce(addAnswers, asked.choices[0].answers);
    expect(toSend(picked).moves).toEqual({ lid: "follow", pin: "stay" });
    expect(picked).not.toHaveProperty("whenMoved");
    expect(notKept(asked, picked)).toBeNull();
    expect(asked.choices[1]).toEqual({
      label: "Move all along",
      answers: expect.objectContaining({ moves: { lid: "follow", pin: "follow" } }),
      forAll: true,
    });
    // It holds on when there is another question.
    expect(nextAnswers(picked, { whenUnsure: "apply" }).moves).toEqual(picked.moves);
    expect(question({ kind: "moved", parts: [parts[0]] })?.parts[0].options).toBeUndefined();
    const one = question({ kind: "moved", parts: [parts[1], parts[2]] });
    expect(one?.parts.map((p) => p.compare)).toEqual([true, false]);
  });

  it("shows how much a cut part changed", () => {
    const part = { ...unsure("a"), sizeBefore: [30, 20, 5.001], sizeAfter: [30, 20, 9] };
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
    // The slicer asks about it itself.
    const other = { ...part, sizeAfter: [], code: "cut-body-replaced", message: "Another body." };
    const gone = question({ kind: "unsure", parts: [other] });
    expect(gone?.text).toContain("asks you");
    expect(gone?.parts[0].lines).toEqual(["Another body."]);
    expect(gone?.choices.map((c) => [c.label, c.answers.whenUnsure])).toEqual([
      ["Skip this part", "skip"],
      ["Continue", "apply"],
    ]);
    const mixed = question({ kind: "unsure", parts: [{ ...part, code: "" }, other] });
    expect(mixed?.text).toContain("wrong place");
    expect(mixed?.parts[1].lines).toEqual(["Another body.", "The slicer asks you about this one."]);
    expect(mixed?.choices.map((c) => c.label)).toEqual(["Skip these parts", "Update anyway"]);
    const two = question({ kind: "unsure", parts: [...parts, { ...part, stayed: null }] });
    expect(two?.parts[1].lines).toHaveLength(2);
    expect(two?.choices[0]).toEqual({
      label: "Skip these parts",
      answers: { whenUnsure: "skip", leaveCut: ["l_a", "l_a"] },
    });
  });

  // Its numbers can be those of another part of the same file.
  it("shows what the program around the page says, and no numbers beside it", () => {
    const message = "The part changed a lot: only 66% of its surface is near where it was.";
    const said = { ...unsure("a"), sizeBefore: [10, 10, 10], sizeAfter: [9, 9, 9], stayed: 0.82 };
    const asked = question({ kind: "unsure", parts: [{ ...said, message, code: "" }] });
    expect(asked?.parts[0].lines).toEqual([message]);
    expect(asked?.parts[0].compare).toBeUndefined();
    expect(asked?.text).toContain("wrong place");
    expect(asked?.text).toContain("several parts");
    expect(asked?.choices.map((c) => c.label)).toEqual(["Skip this part", "Update anyway"]);
    // One that says nothing.
    const silent = question({ kind: "unsure", parts: [{ ...said, message: "" }] });
    expect(silent?.parts[0].lines).toHaveLength(3);
    expect(silent?.text).not.toContain("several parts");
  });

  it("has nothing to ask when it is done", () => {
    expect(question({ kind: "done", warnings: [] })).toBeNull();
  });
});

describe("updatedText", () => {
  it("counts the parts the user left out", () => {
    const outcome = { kind: "done" as const, warnings: [] };
    const done = {
      updated: 1,
      skipped: 2,
      outcome,
      warnings: [],
      problems: [],
      projectState: null,
      refused: [],
    };
    expect(updatedText(done, "box").text).toBe("1 part updated in box, 2 left as before");
    const none = updatedText({ ...done, updated: 0 }, "box");
    expect(none.text).toBe("Nothing updated in box, 2 left as before");
    const stopped = { ...done, outcome: { kind: "failed" as const, error: "disk full" } };
    expect(updatedText(stopped, "box").text).toBe(
      "disk full\n1 part updated in box, the rest is as before",
    );
    const lastStep = "In the last step, updated: lid. Not updated: pin.";
    const named = updatedText({ ...stopped, lastStep }, "box").text;
    expect(named.split("\n").at(-1)).toBe(lastStep);
  });

  it("says what was done and what was not", () => {
    const done = { kind: "done" as const, warnings: ["lid: paint lost"] };
    expect(
      updatedText(
        {
          updated: 2,
          skipped: 0,
          outcome: done,
          warnings: [],
          refused: [],
          problems: [],
          projectState: null,
        },
        "box",
      ),
    ).toEqual({
      text: "2 parts updated in box\nlid: paint lost",
      bad: false,
    });
    const partly = updatedText(
      {
        updated: 1,
        skipped: 0,
        outcome: done,
        warnings: [],
        problems: ["pin: offline"],
        projectState: null,
        refused: [],
      },
      "box",
    );
    expect(partly.bad).toBe(true);
    expect(partly.text).toContain("pin: offline");
    const open = updatedText(
      {
        updated: 0,
        skipped: 0,
        outcome: { kind: "open" },
        warnings: [],
        problems: [],
        projectState: null,
        refused: [],
      },
      "box",
    );
    expect(open.bad).toBe(true);
    expect(open.text).toContain("open");
  });
});

// `updated` counts the linked parts, `copies` all parts that got the new shape.
it("tells linked parts from the copies that followed", () => {
  const outcome = { kind: "done" as const, warnings: [] };
  const rest = {
    skipped: 0,
    outcome,
    warnings: [],
    refused: [],
    problems: [],
    projectState: null,
  };
  const said = (updated: number, copies: number) => {
    const done = { ...rest, updated, copies };
    return updatedText(done, "box").text;
  };
  expect(said(1, 1)).toBe("1 part updated in box");
  expect(said(1, 2)).toBe("1 linked part (2 copies) updated in box");
  expect(said(2, 3)).toBe("2 linked parts (3 copies) updated in box");
});

it("says that a yes is kept, and does not count its part as updated", () => {
  const kept = 'lid.stl: your "Yes" is kept. The next update comes back to this file.';
  const done = { kind: "done" as const, warnings: [kept] };
  const said = updatedText(
    {
      updated: 0,
      skipped: 1,
      outcome: done,
      warnings: [kept],
      refused: [],
      problems: [],
      projectState: null,
    },
    "box",
  );
  expect(said).toEqual({ text: `Nothing updated in box, 1 left as before\n${kept}`, bad: false });
});

it("shows a refusal in full, with its way out", () => {
  const reason =
    "lid.stl: Nothing says where it was. Delete it in the slicer, save, and update again.";
  const refused = { kind: "refused" as const, reasons: [reason] };
  const rest = { skipped: 0, warnings: [], refused: [], problems: [], projectState: null };
  const alone = updatedText({ ...rest, updated: 0, outcome: refused }, "box");
  expect(alone.bad).toBe(true);
  expect(alone.text).toContain(reason);
  // Another part was updated: then it is one of the warnings.
  const done = { kind: "done" as const, warnings: [reason] };
  const beside = updatedText({ ...rest, updated: 1, outcome: done }, "box");
  expect(beside.text).toBe(`1 part updated in box\n${reason}`);
});

// It sends only sizes with a question, and knows no answer about a name.
it("never asks about a name in an open project", () => {
  const part = { linkId: "l_lid", meshFile: "lid.stl", sizeBefore: [1], sizeAfter: [2], stayed: 1 };
  const asked = question({ kind: "unsure", parts: [part as unknown as UnsurePart] }, true);
  expect(asked?.parts.every((p) => !p.options)).toBe(true);
  expect(asked?.choices.map((c) => toSend(c.answers))).toEqual([
    { whenUnsure: "skip" },
    { whenUnsure: "apply" },
  ]);
});

describe("answers about parts of one file", () => {
  const entry = (link: string, ids: string[]): UnsurePart => ({
    ...unsure(link),
    sameName: ids.map((id) => ({
      id,
      name: `${link}.stl`,
      object: "box",
      sizeHere: [1, 2, 3],
      sizeLinked: [],
      bound: false,
    })),
  });
  const asked = question({
    kind: "unsure",
    parts: [entry("lid", ["1", "2"]), entry("pin", ["3"])],
  })!;
  const pick = (...chosen: RegExp[]) =>
    chosen
      .map((want, i) => asked.parts[i].options?.find((o) => want.test(o.label))?.answers ?? {})
      .reduce(addAnswers, {});
  it("are only taken when none of its parts waits", () => {
    const why = notKept(asked, pick(/^Yes/, /^Decide later/, /^Yes/));
    expect(why).toMatch(/^lid in box: .*another part.*leave all of them as they are for now/);
    expect(notKept(asked, pick(/^Yes/, /^Yes/, /^Decide later/))).toBeNull();
    expect(notKept(asked, pick(/^Decide later/, /^Decide later/, /^Yes/))).toBeNull();
  });
  describe("beside a cut of the same file", () => {
    const body = { part: "lid.stl_2", sizeBefore: [1, 1, 1], sizeAfter: [2, 2, 2] };
    const lid = entry("lid", ["1"]);
    const readings = [{ n: 1, text: "cut at x = 1", likely: true, pieces: [] }];
    const stuck = { ...lid, unclear: true, stuck: "nobody knows" };
    const known = { ...lid, unclear: true, readings };
    const split = { ...lid, replaced: [body], replacedId: "0f" };
    const ask = (cut: UnsurePart) =>
      question({ kind: "unsure", parts: [cut, entry("pin", ["3"])] })!;
    const say = (cut: UnsurePart, ...chosen: RegExp[]) =>
      chosen
        .map((want, i) => ask(cut).parts[i].options?.find((o) => want.test(o.label))?.answers ?? {})
        .reduce(addAnswers, {});
    const left = /^(Leave this part|Not the same)/;

    it("a yes is taken when the cut is left as it is", () => {
      for (const cut of [stuck, known]) {
        const picked = say(cut, left, /^Yes/, /^Decide later/);
        expect(notKept(ask(cut), picked)).toBeNull();
        const sent = toSend(picked);
        expect(sent.sameName).toEqual([{ link: "l_lid", id: "1" }]);
        expect(sent.leave).toEqual(["l_pin"]);
        expect(sent.whenUnsure).toBe("skip");
        expect(sent).not.toHaveProperty("leaveCut");
        expect(sent).not.toHaveProperty("leaveSplit");
        // Nothing from that file goes to the tool, so the others are asked about as ever.
        const later = say(cut, left, /^Decide later/, /^Yes/);
        expect(notKept(ask(cut), later)).toBeNull();
        expect(toSend(later).leave).toEqual(["l_lid"]);
        expect(toSend(later)).not.toHaveProperty("whenUnsure");
      }
    });
    it("a yes beside split parts is not, and it says what can be done", () => {
      const why = notKept(ask(split), say(split, left, /^Yes/, /^Yes/));
      expect(why).toMatch(/^lid in box: "Yes" .*"Decide later".*delete them in the slicer/s);
      // Should one get there all the same, nothing of that file is sent.
      const sent = toSend(say(split, left, /^Yes/, /^Yes/));
      expect(sent.leave).toEqual(["l_lid"]);
      expect(sent.sameName).toEqual([{ link: "l_pin", id: "3" }]);
      expect(sent).not.toHaveProperty("whenUnsure");
    });
    it("what was said about the cut is not dropped when the name waits", () => {
      for (const [cut, said] of [
        [known, /^cut at/],
        [split, /^The same part/],
      ] as const) {
        expect(notKept(ask(cut), say(cut, said, /^Decide later/))).toMatch(/^lid, lid in box: /);
        expect(notKept(ask(cut), say(cut, said, /^Yes/))).toBeNull();
      }
    });
    it("everything waits until the user picks something, and the label says so", () => {
      for (const cut of [stuck, known, split]) {
        const asked = ask(cut);
        const first = asked.parts.map((p) => p.options!.find((o) => o.first)!);
        expect(first[1].label).toBe(
          "Decide later: leave all parts from this file as they are for now",
        );
        const picked = first.map((o) => o.answers).reduce(addAnswers, {});
        expect(notKept(asked, picked)).toBeNull();
        expect(toSend(picked).leave).toEqual(["l_lid", "l_pin"]);
      }
    });
    it("a yes stays with a cut that is skipped in a later question", () => {
      const large = question({ kind: "unsure", parts: [unsure("lid")] })!;
      const before = say(known, /^cut at/, /^Yes/, /^Yes/);
      const next = nextAnswers(before, large.choices[0].answers);
      expect(next.sameName).toHaveLength(2);
      expect(next.leave).toEqual([]);
      expect(next.whenUnsure).toBe("skip");
      expect(skippedYes(before, large.choices[0].answers)).toBeNull();
    });
    it("but waits with it when a part of the same file was split", () => {
      const large = question({ kind: "unsure", parts: [unsure("lid")] })!;
      const before = say(split, /^The same part/, /^Yes/, /^Yes/);
      const [skip, apply] = large.choices.map((c) => c.answers);
      const next = nextAnswers(before, skip);
      expect(next.leave).toEqual(["l_lid"]);
      expect(next.sameName).toEqual([{ link: "l_pin", id: "3" }]);
      expect(next.whenUnsure).toBe("skip");
      expect(skippedYes(before, skip)).toMatch(/asked again/);
      expect(skippedYes(before, apply)).toBeNull();
      expect(nextAnswers(before, apply).sameName).toHaveLength(2);
    });
  });
  it("are said to be gone when a later question is closed", () => {
    expect(closedText(0, "box", {})).toBeNull();
    expect(closedText(0, "box", { whenMoved: "stay" })).toBeNull();
    const yes = pick(/^Yes/, /^Yes/, /^Yes/);
    expect(closedText(0, "box", yes)).toMatch(/^Nothing updated in box.*may be asked again/);
    expect(closedText(1, "box", {})).toBe("1 part updated in box, the rest is as before");
    expect(closedText(1, "box", yes)).toMatch(/^1 part updated in box.*may be asked again/s);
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
  it("shows warnings of what was done", () => {
    const warnings = ["2 connectors were removed"];
    const done = { linkId: "l_1", ok: true, status: "updated", warnings } as const;
    expect(appliedText([{ ...done, warnings: [...warnings] }], names, "updated")).toEqual({
      text: "1 part updated. Save the project to keep it.\nlid: 2 connectors were removed",
      bad: false,
    });
  });
  it("does not advise to import a file that Onshape is not linked to", () => {
    const refused = (code: string) => {
      const error = "Import the new file.";
      const r = { linkId: "l_1", ok: false, status: "refused", error, code } as const;
      return appliedText([r], names, "updated").text;
    };
    expect(refused("split-equal-bodies")).toMatch(
      /^lid: .*Delete all its parts and pieces.*add the part again here/,
    );
    expect(refused("split-not-recorded")).toBe("lid: Import the new file.");
  });
  it("gives the reason of the app, or at least the kind of failure", () => {
    const failed = (error?: string) =>
      appliedText([{ linkId: "x", ok: false, status: "failed", error }], names, "added");
    expect(failed("no cut")).toEqual({ text: "A part: no cut", bad: true });
    expect(failed().text).toBe("A part: failed");
    expect(appliedText([], names, "added").text).toBe("Nothing changed");
  });
  it("does not count an answer that this page does not know as done", () => {
    const r = { linkId: "l_1", ok: false, status: "failed", unclear: true } as const;
    const { text, bad } = appliedText([r], names, "updated");
    const line =
      "lid: the app answered something this version does not know. " +
      "Check the part in the project before you save it.";
    expect({ text, bad }).toEqual({ text: line, bad: true });
    expect(toKeep([r], names, "updated")).toEqual([line]);
    const said = { ...r, error: "The part is there twice." };
    expect(toKeep([said], names, "updated")).toEqual([`${line} The part is there twice.`]);
    expect(mayBeThere(r)).toBe(true);
  });
  it("says once that the project was left halfway", () => {
    const half = (linkId: string, error?: string) =>
      ({ linkId, ok: false, status: "left-in-part", error }) as const;
    const no = { linkId: "l_1", ok: false, status: "failed", error: "no" } as const;
    const all = [half("l_0", "Check it."), half("x", "Check it."), no];
    expect(appliedText(all, names, "added")).toEqual({ text: "Check it.\nlid: no", bad: true });
    expect(leftInPart(all)).toEqual(["Check it."]);
    expect(all.map(mayBeThere)).toEqual([true, true, false]);
    expect(appliedText([half("x")], names, "added").text).toContain("may be changed in part");
    expect(leftInPart([no, { linkId: "x", ok: true, status: "updated" }])).toEqual([]);
  });
});

describe("warnings about an open project", () => {
  it("name their part, and leave out what went without one", () => {
    const results = [
      { linkId: "l_0", ok: true, status: "updated" as const },
      { linkId: "l_1", ok: true, status: "updated" as const, warnings: ["a", "b"] },
      { linkId: "l_2", ok: true, status: "updated" as const, warnings: ["c"] },
    ];
    const said = linkWarnings(results, new Map([["l_1", "lid"]]));
    expect(said).toEqual(["lid: a", "lid: b", "A part: c"]);
  });
});

describe("a part of a question on the page", () => {
  const cut = { planes: [], sides: false };
  const part = {
    name: "<lid>",
    lines: ["Before: 1 mm"],
    legend: "Yellow is the piece.",
    options: [
      { label: "cut at 1 mm", answers: {}, first: true, cut },
      { label: "Leave it", answers: {}, first: false },
    ],
  };

  it("has the picture of a choice in its label, so a click on it is that choice", () => {
    const html = partHtml(part, 3, "<canvas></canvas>");
    const labels = html.match(/<label>.*?<\/label>/g) ?? [];
    expect(labels).toHaveLength(2);
    expect(labels[0]).toMatch(
      /^<label><input [^>]*value="0" checked \/>.*<canvas><\/canvas><\/label>$/,
    );
    expect(labels[0]).toContain('name="question-part-3"');
    expect(labels[1]).not.toContain("canvas");
    expect(labels[1]).not.toContain("checked");
    expect(html).toContain("&lt;lid&gt;");
    expect(html).toContain("Yellow is the piece.");
  });

  it("says and offers the same without pictures", () => {
    const words = (html: string) => html.replace(/<[^>]*>/g, "|");
    const html = partHtml(part, 0, "");
    expect(html).not.toMatch(/canvas|legend|pictured/);
    for (const said of ["Before: 1 mm", "cut at 1 mm", "Leave it"])
      expect(words(html)).toContain(said);
    expect(html.match(/<input /g)).toHaveLength(2);
    // Only this one stands above the pictures; the page puts the other lines below them.
    const caution = partHtml({ ...part, caution: "none is <right>" }, 0, "<canvas></canvas>");
    expect(caution).toContain('<dd class="caution">none is &lt;right&gt;</dd>');
    expect(caution.indexOf("caution")).toBeLessThan(caution.indexOf("<canvas>"));
    expect(html).not.toContain("caution");
    // The room for both sides and the longest legend is there before anything is drawn.
    const compared = partHtml({ name: "a", lines: [], compare: true }, 0, "<canvas></canvas>");
    expect(compared.match(/<canvas>/g)).toHaveLength(2);
    expect(compared).toContain(compareLegend(true));
  });

  it("says what the colours of a change are, and that it is shown from two sides", () => {
    // Word for word: a colour that says something else would be believed.
    expect(compareLegend(true)).toBe(
      "Blue is new, orange is gone, grey is as before or differs by less than 0.1 mm. " +
        "A line in blue or orange is the edge of what is hidden. Two sides of the part.",
    );
    expect(besideLegend(true, 2)).toBe(
      "Orange goes, blue is new, grey stays or differs by less than 0.1 mm.",
    );
    // For a part of which nobody can say what is inside.
    const unmarked = besideLegend(false, 2, false);
    expect(unmarked).toMatch(/not marked/);
    expect(unmarked).not.toMatch(/orange|blue|grey|no difference/i);
    expect(besideLegend(true, 4, false)).toContain("Two sides of the part.");
    expect(besideLegend(true, 2)).not.toMatch(/hidden|two sides/i);
    expect(besideLegend(true, 4)).toContain("Two sides of the part.");
    for (const none of [compareLegend(false), besideLegend(false, 2)])
      expect(none).toBe("No difference of 0.1 mm or more shows in these pictures.");
  });
});
