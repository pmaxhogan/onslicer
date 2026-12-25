import { describe, expect, it } from "vitest";
import { KeyedPool } from "./pool";

const flush = () => new Promise((r) => setTimeout(r, 0));

// Jobs that finish only when told to.
function gate() {
  const started: string[] = [];
  const open = new Map<string, () => void>();
  const job = (key: string) => {
    started.push(key);
    return new Promise<void>((r) => open.set(key, r));
  };
  return { started, job, finish: (key: string) => open.get(key)?.() };
}

describe("KeyedPool", () => {
  it("lets other jobs pass a slow one, within the limit", async () => {
    const g = gate();
    const done = new KeyedPool(2).run(["slow", "a", "b"], g.job);
    await flush();
    expect(g.started).toEqual(["slow", "a"]);
    g.finish("a");
    await flush();
    expect(g.started).toEqual(["slow", "a", "b"]);
    g.finish("b");
    g.finish("slow");
    await done;
  });

  it("skips a key that is still running and shares the limit between calls", async () => {
    const g = gate();
    const pool = new KeyedPool(2);
    const first = pool.run(["a"], g.job);
    await pool.run(["a"], g.job); // nothing to do: resolves at once
    const second = pool.run(["a", "b", "c"], g.job);
    await flush();
    expect(g.started).toEqual(["a", "b"]);
    g.finish("a");
    await first;
    await flush();
    expect(g.started).toEqual(["a", "b", "c"]);
    g.finish("b");
    g.finish("c");
    await second;
    const again = pool.run(["a"], g.job);
    await flush();
    expect(g.started).toEqual(["a", "b", "c", "a"]);
    g.finish("a");
    await again;
  });

  it("keeps going after a job fails", async () => {
    const ran: string[] = [];
    await new KeyedPool(1).run(["bad", "good"], async (k) => {
      ran.push(k);
      if (k === "bad") throw new Error("no");
    });
    expect(ran).toEqual(["bad", "good"]);
  });
});
