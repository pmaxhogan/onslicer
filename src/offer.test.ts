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

  it("follow what is in view, but what was offered stays what a click gets", () => {
    const o = offer([1, 2, 3], [1, 2]);
    const before = o.now();
    o.view(1, false);
    o.view(3, true);
    expect(before?.rows).toEqual([1, 2]);
    expect(o.now()?.rows).toEqual([2, 3]);
  });
});
