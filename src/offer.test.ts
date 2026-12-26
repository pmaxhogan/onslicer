import { beforeEach, describe, expect, it, vi } from "vitest";
import { firstOf, noPictures, Offer } from "./offer";

describe("a picture that is on this computer", () => {
  it("is the first one that a way finds, and the ways after it are not tried", async () => {
    const last = vi.fn(async () => "last");
    const broken = () => Promise.reject(new Error("damaged"));
    expect(await firstOf([async () => null, broken, async () => "drawn", last])).toBe("drawn");
    expect(last).not.toHaveBeenCalled();
    expect(await firstOf([async () => null, broken])).toBeNull();
  });
});

describe("pictures that cost limited calls", () => {
  const rows = (n: number, from = 1) => Array.from({ length: n }, (_, i) => from + i);
  const USED_UP = "the limit is used up (402). Sign in without keys";
  // What the engine says of Onshape.
  let usedUp: string | null = null;
  beforeEach(() => void (usedUp = null));
  const refused = () => noPictures({ usedUp, pausedSecs: null });
  const offer = (missing: number[], inView: number[], picture = (row: number) => `p${row}`) => {
    const o = new Offer<number>(async () => refused());
    missing.forEach((row) => o.missing(row, picture(row)));
    inView.forEach((row) => o.view(row, true));
    return o;
  };

  it("are offered for the rows in view without one, with what they can cost", () => {
    expect(offer([1, 2, 4, 9], [1, 2, 3, 4]).now()).toEqual({
      rows: [1, 2, 4],
      label: "Show pictures (uses up to 3 API calls)",
    });
    expect(offer([1], [1]).now()?.label).toBe("Show pictures (uses up to 1 API call)");
  });

  it("are not offered when none is missing in view", () => {
    expect(offer([], [1, 2]).now()).toBeNull();
    expect(offer([9], [1, 2]).now()).toBeNull();
  });

  it("are at most 24 for a click, and the label says so", () => {
    const o = offer(rows(60), rows(30));
    const first = o.now();
    expect(first).toEqual({ rows: rows(24), label: expect.stringContaining("24 API calls") });
    o.taken(first?.rows ?? []);
    const second = o.now();
    expect(second).toEqual({ rows: rows(6, 25), label: expect.stringContaining("6 API calls") });
    o.taken(second?.rows ?? []);
    expect(o.now()).toBeNull();
  });

  it("are never offered twice, also when Onshape had none", () => {
    const o = offer([1, 2], [1, 2]);
    o.taken([1, 2]);
    o.view(1, false);
    o.view(1, true);
    expect(o.now()).toBeNull();
  });

  it("are not asked for any more once Onshape refuses", async () => {
    const o = offer([1, 2, 3, 4, 5], [1, 2, 3, 4, 5]);
    const asked: number[] = [];
    const ask = (row: number) =>
      o.unlessRefused(async () => {
        asked.push(row);
        if (row === 2) {
          usedUp = USED_UP;
          throw USED_UP;
        }
        return `picture ${row}`;
      });
    o.taken([1, 2, 3]);
    const got = await Promise.allSettled([1, 2].map(ask));
    got.push(...(await Promise.allSettled([ask(3)])));
    expect(asked).toEqual([1, 2]);
    expect(got.map((g) => (g.status === "fulfilled" ? g.value : "failed"))).toEqual([
      "picture 1",
      "failed",
      null,
    ]);
    expect(o.refusal).toEqual({
      text: "No new pictures: the limit is used up (402). Sign in without keys. Refresh tries again.",
      short: "No new pictures: no API calls left (402)",
      overIn: null,
    });
    // Nothing is offered nor asked for any more, also not by a click from before.
    expect(o.now()).toBeNull();
    expect(await ask(4)).toBeNull();
    expect(asked).toEqual([1, 2]);
  });

  it("go on after one that failed for another reason", async () => {
    const o = offer([1, 2], [1, 2]);
    const failed = o.unlessRefused(() => Promise.reject(new Error("timed out")));
    await expect(failed).rejects.toThrow("timed out");
    expect(await o.unlessRefused(async () => "picture")).toBe("picture");
    expect(o.refusal).toBeNull();
    expect(o.now()?.rows).toEqual([1, 2]);
  });

  it("that are out when Onshape refuses are still shown", async () => {
    const o = offer([], []);
    const slow = o.unlessRefused(async () => "picture");
    usedUp = USED_UP;
    const refused = o.unlessRefused(() => Promise.reject(new Error(USED_UP)));
    await expect(refused).rejects.toThrow("402");
    expect(await slow).toBe("picture");
    const ask = vi.fn(async () => "picture");
    expect(await o.unlessRefused(ask)).toBeNull();
    expect(ask).not.toHaveBeenCalled();
  });

  it("are not offered at all when it is known before that Onshape refuses", async () => {
    usedUp = USED_UP;
    const o = offer([1, 2], [1, 2]);
    await o.check();
    expect(o.now()).toBeNull();
    expect(o.refusal?.text).toContain(USED_UP);
    // The next time the page is opened Onshape may take requests again.
    usedUp = null;
    const later = offer([1, 2], [1, 2]);
    await later.check();
    expect(later.now()?.rows).toEqual([1, 2]);
    expect(later.refusal).toBeNull();
  });

  it("are offered when the engine cannot say whether Onshape refuses", async () => {
    const o = new Offer<number>(() => Promise.reject(new Error("no engine")));
    o.missing(1, "p");
    o.view(1, true);
    await o.check();
    expect(o.now()?.rows).toEqual([1]);
  });

  it("are counted once when several rows show the same one", () => {
    // Rows 1, 2 and 9 are instances of one part.
    const o = offer([1, 2, 3, 9], [1, 2, 3], (row) => (row === 3 ? "other" : "same"));
    expect(o.now()).toEqual({
      rows: [1, 2, 3, 9],
      label: "Show pictures (uses up to 2 API calls)",
    });
    o.taken([1, 2, 3, 9]);
    o.view(9, true);
    expect(o.now()).toBeNull();
  });

  it("follow what is in view, but what was offered stays what a click gets", () => {
    const o = offer([1, 2, 3], [1, 2]);
    const before = o.now();
    o.view(1, false);
    o.view(3, true);
    expect(before?.rows).toEqual([1, 2]);
    expect(o.now()?.rows).toEqual([2, 3]);
  });
});

describe("why there are no pictures", () => {
  const at = new Date(2026, 11, 1, 15, 44, 30);

  it("is nothing as long as Onshape takes requests", () => {
    expect(noPictures({ usedUp: null, pausedSecs: null }, at)).toBeNull();
  });

  it("says when a pause is over, not before it is", () => {
    const time = (minute: number) =>
      new Date(2026, 11, 1, 15, minute).toLocaleTimeString([], {
        hour: "numeric",
        minute: "2-digit",
      });
    const paused = (secs: number) => noPictures({ usedUp: null, pausedSecs: secs }, at);
    expect(paused(20)?.short).toBe(`No new pictures until ${time(45)}: too many requests (429)`);
    expect(paused(40)?.text).toBe(
      `No new pictures until ${time(46)}: Onshape is getting too many requests (429). After that, Refresh gets them.`,
    );
  });

  it("is the 402 when there are both, as that does not end by itself", () => {
    expect(noPictures({ usedUp: "none left (402)", pausedSecs: 40 }, at)?.text).toContain("402");
  });
});
