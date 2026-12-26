import { describe, expect, it } from "vitest";
import { memo } from "./memo";

const bytes = new ArrayBuffer(4);

function made() {
  const good = new Set<string>();
  let n = 0;
  const pictures = memo(
    () => {
      const url = `blob:${++n}`;
      good.add(url);
      return url;
    },
    (url) => good.delete(url),
  );
  return { pictures, good };
}

// A load that ends when it is told to.
function slow() {
  let end: (bytes: ArrayBuffer) => void = () => undefined;
  const loaded = new Promise<ArrayBuffer>((resolve) => (end = resolve));
  return { load: () => loaded, end: () => end(bytes) };
}

describe("memo", () => {
  it("loads each version of a picture once and drops the one before", async () => {
    const { pictures, good } = made();
    let loads = 0;
    const load = async () => (loads++, bytes);
    const first = await pictures.get("a", "1", load);
    expect(await pictures.get("a", "1", load)).toBe(first);
    expect(loads).toBe(1);
    const next = await pictures.get("a", "2", load);
    expect(next).not.toBe(first);
    expect([...good]).toEqual([next]);
    expect(await pictures.get("b", null, load)).toBeNull();
    expect(await pictures.get("b", "1", async () => new ArrayBuffer(0))).toBeNull();
    expect(loads).toBe(2);
  });

  it("never drops the one that a list drawn in the meantime shows", async () => {
    // The list is made twice after an update, the second time before the picture of
    // the first is there. Whichever comes last, the address in the page must be good.
    for (const order of [
      [0, 1],
      [1, 0],
    ]) {
      const { pictures, good } = made();
      const loads = [slow(), slow()];
      const shown = loads.map((l) => pictures.get("a", "2", l.load));
      for (const i of order) {
        loads[i].end();
        await new Promise((r) => setTimeout(r));
      }
      for (const url of await Promise.all(shown)) expect(good.has(url ?? "")).toBe(true);
    }
  });

  it("does not put an older version back that comes late", async () => {
    const { pictures, good } = made();
    const [old, now] = [slow(), slow()];
    const late = pictures.get("a", "1", old.load);
    const shown = pictures.get("a", "2", now.load);
    now.end();
    const url = await shown;
    old.end();
    await late;
    await new Promise((r) => setTimeout(r));
    expect([...good]).toEqual([url]);
    expect(await pictures.get("a", "2", old.load)).toBe(url);
  });

  it("tries again after a load that failed", async () => {
    const { pictures } = made();
    const failed = pictures.get("a", "1", () => Promise.reject(new Error("no")));
    await expect(failed).rejects.toThrow("no");
    expect(await pictures.get("a", "1", async () => bytes)).toBe("blob:1");
  });
});
