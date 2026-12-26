import { describe, expect, it } from "vitest";
import { Line, type Place, whileOpen } from "./line";

const settled = () => new Promise((done) => setTimeout(done));

// What was asked for, in this order, each answered by hand.
function asked(line: Line) {
  const names: string[] = [];
  const ends: (() => void)[] = [];
  const ask = (name: string, place: Place) =>
    line.ask(place, async () => {
      names.push(name);
      await new Promise<void>((done) => ends.push(done));
      return name;
    });
  const end = async () => {
    ends.shift()?.();
    await settled();
  };
  return { names, ask, end };
}

const back: Place = { front: 0, isOpen: () => true };
const front: Place = { front: 1, isOpen: () => true };

describe("Line", () => {
  it("lets only a few go out at a time", async () => {
    const { names, ask, end } = asked(new Line(2));
    const all = ["a", "b", "c", "d"].map((name) => ask(name, back));
    await settled();
    expect(names).toEqual(["a", "b"]);
    await end();
    expect(names).toEqual(["a", "b", "c"]);
    for (let i = 0; i < 3; i++) await end();
    expect(await Promise.all(all)).toEqual(["a", "b", "c", "d"]);
  });

  it("puts those that wait behind the ones of a window in front of theirs", async () => {
    const { names, ask, end } = asked(new Line(1));
    for (const name of ["a", "b", "c"]) void ask(name, back);
    for (const name of ["x", "y"]) void ask(name, front);
    for (let i = 0; i < 5; i++) await end();
    expect(names).toEqual(["a", "x", "y", "b", "c"]);
  });

  it("gives up those that wait for a window that was closed", async () => {
    const { names, ask, end } = asked(new Line(1));
    let open = true;
    const window: Place = { front: 1, isOpen: () => open };
    const out = ask("out", window);
    const waits = ask("waits", window);
    const other = ask("other", back);
    open = false;
    await settled();
    const given = expect(waits).rejects.toThrow("closed");
    await end();
    await given;
    await settled();
    // What is out already has its answer.
    expect(await out).toBe("out");
    await end();
    expect(await other).toBe("other");
    expect(names).toEqual(["out", "other"]);
  });

  it("goes on after one that fails, at once or later", async () => {
    const line = new Line(1);
    const thrown = line.ask(back, () => {
      throw new Error("at once");
    });
    const failed = line.ask(back, () => Promise.reject(new Error("later")));
    const next = line.ask(back, () => Promise.resolve("next"));
    await expect(thrown).rejects.toThrow("at once");
    await expect(failed).rejects.toThrow("later");
    expect(await next).toBe("next");
  });
});

describe("whileOpen", () => {
  const closed: Place = { front: 1, isOpen: () => false };
  // Given up with the window of whoever asked first, `times` times.
  const shared = (times: number) => {
    const line = new Line(1);
    let left = times;
    return () => line.ask(left-- > 0 ? closed : front, () => Promise.resolve("it"));
  };

  it("asks again for what was given up with another window", async () => {
    expect(await whileOpen(front, shared(2))).toBe("it");
  });

  it("does not for a window that is closed too, or after a failure", async () => {
    await expect(whileOpen(closed, shared(1))).rejects.toThrow("closed");
    let calls = 0;
    const fails = () => Promise.reject(new Error(`no ${++calls}`));
    await expect(whileOpen(front, fails)).rejects.toThrow("no 1");
  });
});
