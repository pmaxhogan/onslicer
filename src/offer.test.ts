import { describe, expect, it, vi } from "vitest";
import { firstOf, Offer } from "./offer";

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
  const offer = (missing: number[], inView: number[]) => {
    const o = new Offer<number>();
    missing.forEach((row) => o.missing(row));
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

  it("are asked for one after another, and no more once Onshape refuses", async () => {
    const o = offer([1, 2, 3, 4, 5], [1, 2, 3, 4, 5]);
    const asked: number[] = [];
    const ask = (row: number) =>
      o.inTurn(async () => {
        asked.push(row);
        if (row === 2) throw "the limit is used up (402). Sign in without keys";
        return `picture ${row}`;
      });
    o.taken([1, 2, 3]);
    const got = await Promise.allSettled([1, 2, 3].map(ask));
    expect(asked).toEqual([1, 2]);
    expect(got.map((g) => (g.status === "fulfilled" ? g.value : "failed"))).toEqual([
      "picture 1",
      "failed",
      null,
    ]);
    expect(o.refusal).toBe("No pictures: the limit is used up (402). Sign in without keys");
    // Nothing is offered nor asked for any more, also not by a click from before.
    expect(o.now()).toBeNull();
    expect(await ask(4)).toBeNull();
    expect(asked).toEqual([1, 2]);
  });

  it("go on after one that failed for another reason", async () => {
    const o = offer([1, 2], [1, 2]);
    const failed = o.inTurn(() => Promise.reject(new Error("timed out")));
    const next = o.inTurn(async () => "picture");
    await expect(failed).rejects.toThrow("timed out");
    expect(await next).toBe("picture");
    expect(o.refusal).toBe("");
    expect(o.now()?.rows).toEqual([1, 2]);
  });

  it("without keys are asked for at once, until Onshape refuses", async () => {
    const o = offer([], []);
    const slow = o.unlessRefused(async () => "picture");
    const refused = o.unlessRefused(() => Promise.reject(new Error("used up (402)")));
    await expect(refused).rejects.toThrow("402");
    expect(await slow).toBe("picture");
    const ask = vi.fn(async () => "picture");
    expect(await o.unlessRefused(ask)).toBeNull();
    expect(ask).not.toHaveBeenCalled();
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
