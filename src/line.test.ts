import { describe, expect, it } from "vitest";
import { Line, type Place, whileOpen } from "./line";
import { memo } from "./memo";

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
    const { names, ask, end } = asked(new Line(() => 2));
    const all = ["a", "b", "c", "d"].map((name) => ask(name, back));
    await settled();
    expect(names).toEqual(["a", "b"]);
    await end();
    expect(names).toEqual(["a", "b", "c"]);
    for (let i = 0; i < 3; i++) await end();
    expect(await Promise.all(all)).toEqual(["a", "b", "c", "d"]);
  });

  it("goes on when more may go out again", async () => {
    let most = 0;
    const line = new Line(() => most);
    const { names, ask } = asked(line);
    for (const name of ["a", "b", "c"]) void ask(name, back);
    await settled();
    expect(names).toEqual([]);
    most = 2;
    line.next();
    await settled();
    expect(names).toEqual(["a", "b"]);
  });

  it("puts those that wait behind the ones of a window in front of theirs", async () => {
    const { names, ask, end } = asked(new Line(() => 1));
    for (const name of ["a", "b", "c"]) void ask(name, back);
    for (const name of ["x", "y"]) void ask(name, front);
    for (let i = 0; i < 5; i++) await end();
    expect(names).toEqual(["a", "x", "y", "b", "c"]);
  });

  it("does not put one first for a window that was closed", async () => {
    const line = new Line(() => 1);
    const { names, ask, end } = asked(line);
    let open = true;
    void ask("a", back);
    void line.ask(back, async () => void names.push("b"), "b");
    line.join("b", { front: 2, isOpen: () => open });
    void ask("x", front);
    open = false;
    for (let i = 0; i < 3; i++) await end();
    expect(names).toEqual(["a", "x", "b"]);
  });

  it("gives up those that wait for a window that was closed", async () => {
    const { names, ask, end } = asked(new Line(() => 1));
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
    const line = new Line(() => 1);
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

// What two windows want is asked for once, but not in the place of the one behind.
describe("a shared request", () => {
  const load = async () => new ArrayBuffer(1);
  // As in `api.ts`.
  const pictures = () => {
    const line = new Line(() => 1);
    const urls = memo(
      () => "url",
      () => {},
    );
    const names: string[] = [];
    const get = (name: string, place: Place) => {
      line.join(name, place);
      return urls.get(name, "1", () =>
        line.ask(
          place,
          () => {
            names.push(name);
            return load();
          },
          name,
        ),
      );
    };
    return { names, get };
  };

  it("goes as early as one of the window in front", async () => {
    const { names, get } = pictures();
    const behind = ["a", "b", "c", "d"].map((name) => get(name, back));
    const before = [get("d", front), get("x", front)];
    expect(await Promise.all([...behind, ...before])).toEqual(Array(6).fill("url"));
    expect(names).toEqual(["a", "d", "x", "b", "c"]);
  });

  it("is given up only when both windows are closed", async () => {
    const { names, get } = pictures();
    const open = [true, true, true];
    const window = (n: number): Place => ({ front: n, isOpen: () => open[n] });
    void get("a", back);
    const [kept, dropped] = [get("b", window(1)), get("c", window(1))];
    const same = [get("b", window(2)), get("c", window(2))];
    const given = Promise.all([dropped, same[1]].map((p) => expect(p).rejects.toThrow("closed")));
    open[1] = false;
    void get("b", back);
    open[2] = false;
    await given;
    expect(await kept).toBe("url");
    expect(await same[0]).toBe("url");
    expect(names).toEqual(["a", "b"]);
  });
});

describe("whileOpen", () => {
  const closed: Place = { front: 1, isOpen: () => false };
  // Given up with the window of whoever asked first, `times` times.
  const shared = (times: number) => {
    const line = new Line(() => 1);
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
