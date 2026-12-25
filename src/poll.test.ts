import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FocusPoller, quietFactor } from "./poll";

const MIN = 60_000;

describe("FocusPoller", () => {
  let calls: number[];
  let check: () => Promise<boolean>;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(0);
    calls = [];
    check = () => {
      calls.push(Date.now());
      return Promise.resolve(false);
    };
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("checks at start and then every interval while focused", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(2 * MIN);
    expect(calls).toEqual([0, MIN, 2 * MIN]);
  });

  it("waits for focus when started unfocused, then checks at once", async () => {
    const p = new FocusPoller(check, MIN, false);
    p.start();
    await vi.advanceTimersByTimeAsync(5 * MIN);
    expect(calls).toEqual([]);
    p.setFocused(true);
    await vi.advanceTimersByTimeAsync(MIN);
    expect(calls).toEqual([5 * MIN, 6 * MIN]);
  });

  it("keeps the original slot when refocused before it came due", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(30_000);
    p.setFocused(false);
    await vi.advanceTimersByTimeAsync(20_000);
    p.setFocused(true);
    await vi.advanceTimersByTimeAsync(MIN);
    expect(calls).toEqual([0, MIN]);
  });

  it("checks on focus after a missed slot and restarts the interval from there", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(30_000);
    p.setFocused(false);
    await vi.advanceTimersByTimeAsync(170_000); // t = 200s, two slots missed
    expect(calls).toEqual([0]);
    p.setFocused(true);
    await vi.advanceTimersByTimeAsync(MIN);
    expect(calls).toEqual([0, 200_000, 260_000]);
  });

  it("does not check while unfocused", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    p.setFocused(false);
    await vi.advanceTimersByTimeAsync(10 * MIN);
    expect(calls).toEqual([0]);
  });

  it("ignores repeated focus events and focus before start", async () => {
    const p = new FocusPoller(check, MIN, false);
    p.setFocused(true);
    p.setFocused(true);
    await vi.advanceTimersByTimeAsync(MIN);
    expect(calls).toEqual([]);
    p.start();
    p.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual([MIN]);
  });

  it("never runs two checks at once and keeps going after a failure", async () => {
    let release: () => void = () => {};
    let n = 0;
    const slow = () => {
      n++;
      if (n === 1) return new Promise<boolean>((r) => (release = () => r(false)));
      return Promise.reject(new Error("offline"));
    };
    const p = new FocusPoller(slow, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(MIN); // first still running: skipped
    expect(n).toBe(1);
    release();
    await vi.advanceTimersByTimeAsync(MIN); // runs, rejects
    await vi.advanceTimersByTimeAsync(MIN); // still scheduled after the failure
    expect(n).toBe(3);
  });

  it("slows down while nothing changes, down to every third interval", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(24 * 60 * MIN);
    const gaps = calls.slice(1).map((t, i) => (t - calls[i]) / MIN);
    expect(gaps.slice(0, 14)).toEqual(Array(14).fill(1));
    expect(gaps.slice(14, 29)).toEqual(Array(15).fill(2));
    expect(new Set(gaps.slice(29))).toEqual(new Set([3]));
    expect(calls.length).toBeLessThan(550);
  });

  it("goes back to every interval once something changed", async () => {
    let news = false;
    const p = new FocusPoller(() => check().then(() => news), MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(200 * MIN);
    news = true;
    await vi.advanceTimersByTimeAsync(3 * MIN); // the slow check that finds it
    news = false;
    const from = calls.length;
    await vi.advanceTimersByTimeAsync(5 * MIN);
    expect(calls.length - from).toBeGreaterThanOrEqual(4);
  });

  it("checks at once when woken after a quiet stretch, but not twice a minute", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(200 * MIN);
    const last = calls[calls.length - 1];
    vi.setSystemTime(last + 2 * MIN);
    p.wake();
    expect(calls[calls.length - 1]).toBe(last + 2 * MIN);
    const n = calls.length;
    p.wake();
    expect(calls.length).toBe(n);
  });

  it("counts a new interval from the last check", async () => {
    const p = new FocusPoller(check, MIN, true);
    p.start();
    await vi.advanceTimersByTimeAsync(MIN);
    p.setInterval(30 * MIN);
    await vi.advanceTimersByTimeAsync(35 * MIN);
    expect(calls).toEqual([0, MIN, 31 * MIN]);
    p.setInterval(MIN); // already overdue at the new pace
    expect(calls).toEqual([0, MIN, 31 * MIN, 36 * MIN]);
  });

  it("takes a new interval before the start without checking", async () => {
    const p = new FocusPoller(check, 60 * MIN, true);
    p.setInterval(MIN);
    await vi.advanceTimersByTimeAsync(5 * MIN);
    expect(calls).toEqual([]);
    p.start();
    await vi.advanceTimersByTimeAsync(MIN);
    expect(calls).toEqual([5 * MIN, 6 * MIN]);
  });

  it("stretches the interval by the length of the quiet run", () => {
    expect([0, 14, 15, 29, 30, 1000].map(quietFactor)).toEqual([1, 1, 2, 2, 3, 3]);
  });
});
