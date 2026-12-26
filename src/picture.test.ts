import { describe, expect, it } from "vitest";
import {
  BLUE,
  comparePicture,
  cutPictures,
  drawPart,
  goodView,
  GREY,
  LINE,
  ORANGE,
  paint,
  readStl,
  VIOLET,
  YELLOW,
  type Cut,
  type Drawn,
} from "./picture";
import type { Plane } from "./types";

// A box from `a` to `b`, as a binary STL file.
function box(a: number[], b: number[]): ArrayBuffer {
  const at = (i: number) => [0, 1, 2].map((k) => ((i >> k) & 1 ? b[k] : a[k]));
  const sides = ["0264", "1573", "0451", "2376", "0132", "4675"];
  const triangles = sides.flatMap((s) => {
    const [p, q, r, t] = [...s].map((c) => at(Number(c)));
    return [
      [p, q, r],
      [p, r, t],
    ];
  });
  const file = new ArrayBuffer(84 + 50 * triangles.length);
  const data = new DataView(file);
  data.setUint32(80, triangles.length, true);
  triangles.forEach((corners, i) =>
    corners.flat().forEach((x, k) => data.setFloat32(84 + 50 * i + 12 + 4 * k, x, true)),
  );
  return file;
}

const bar = box([-30, 0, 0], [30, 20, 12]);
const across = (offset: number, x = 1): Plane => ({ normal: [x, 0, 0], offset });

function draw(planes: Plane[] = []): Drawn {
  const mesh = readStl(bar);
  if (!mesh) throw new Error("no mesh");
  return drawPart(mesh, goodView(mesh, planes), 160, 110);
}

// Which of the colours a pixel is made of, however bright it is.
function colourAt(pixels: Uint8ClampedArray, at: number): string {
  const p = [...pixels.slice(4 * at, 4 * at + 3)];
  if (p.join() === LINE.join()) return "LINE";
  const names = { YELLOW, VIOLET, BLUE, GREY, ORANGE };
  const near = Object.entries(names).map(([name, c]) => {
    const bright = Math.max(...p) / Math.max(...c);
    return { name, off: Math.max(...c.map((x, k) => Math.abs(x * bright - p[k]))) };
  });
  return near.sort((x, y) => x.off - y.off)[0].name;
}

// The places along the part, in mm, by the colour that they got.
function places(cut: Cut): Record<string, { from: number; to: number; count: number }> {
  const drawn = draw(cut.planes);
  const pixels = paint(drawn, cut);
  const found: Record<string, { from: number; to: number; count: number }> = {};
  drawn.triangle.forEach((t, at) => {
    expect(pixels[4 * at + 3]).toBe(t < 0 ? 0 : 255);
    if (t < 0) return;
    const x = drawn.place[3 * at];
    const seen = (found[colourAt(pixels, at)] ??= { from: x, to: x, count: 0 });
    seen.from = Math.min(seen.from, x);
    seen.to = Math.max(seen.to, x);
    seen.count += 1;
  });
  return found;
}

describe("readStl", () => {
  it("takes whole binary files with numbers in them only", () => {
    expect(readStl(bar)).toHaveLength(12 * 9);
    expect(readStl(new ArrayBuffer(0))).toBeNull();
    expect(readStl(new ArrayBuffer(84))).toBeNull();
    expect(readStl(bar.slice(0, -1))).toBeNull();
    const odd = bar.slice(0);
    new DataView(odd).setFloat32(84 + 12, NaN, true);
    expect(readStl(odd)).toBeNull();
  });
});

describe("a picture of a cut", () => {
  it("has the piece in yellow up to the plane, and the rest in grey", () => {
    const seen = places({ planes: [across(15)], sides: false });
    expect(Object.keys(seen).sort()).toEqual(["GREY", "LINE", "YELLOW"]);
    expect(seen.YELLOW.from).toBeCloseTo(-30, 0);
    expect(seen.YELLOW.to).toBeLessThanOrEqual(15);
    expect(seen.GREY.from).toBeGreaterThan(15);
    expect(seen.GREY.to).toBeCloseTo(30, 0);
    // The cut is a line where the colours meet.
    expect(seen.LINE.from).toBeGreaterThan(13);
    expect(seen.LINE.to).toBeLessThan(17);
    // The other side of the same plane.
    const other = places({ planes: [across(-15, -1)], sides: false });
    expect(other.YELLOW.from).toBeGreaterThanOrEqual(15);
    expect(other.GREY.to).toBeLessThan(15);
  });

  it("has a colour for each side when both pieces are asked about", () => {
    const seen = places({ planes: [across(15)], sides: true });
    expect(Object.keys(seen).sort()).toEqual(["LINE", "VIOLET", "YELLOW"]);
    expect(seen.YELLOW.count).toBeGreaterThan(2 * seen.VIOLET.count);
  });

  it("has a piece between two cuts", () => {
    const seen = places({ planes: [across(15), across(10, -1)], sides: false });
    expect([seen.YELLOW.from, seen.YELLOW.to].map((x) => Math.round(x / 5) * 5)).toEqual([-10, 15]);
  });

  it("has a part without a cut in grey", () => {
    expect(Object.keys(places({ planes: [], sides: false }))).toEqual(["GREY"]);
  });

  it("shows all of the part, and none of what is behind it", () => {
    const drawn = draw();
    const on = [...drawn.triangle.keys()].filter((at) => drawn.triangle[at] >= 0);
    const columns = on.map((at) => at % drawn.width);
    const rows = on.map((at) => Math.floor(at / drawn.width));
    const free = [
      Math.min(...columns),
      drawn.width - 1 - Math.max(...columns),
      Math.min(...rows),
      drawn.height - 1 - Math.max(...rows),
    ];
    expect(Math.min(...free)).toBeGreaterThan(3);
    expect(Math.min(...free)).toBeLessThan(15);
    // Of a box from above, three sides are seen, and never the one below.
    const seen = new Set(on.map((at) => Math.floor(drawn.triangle[at] / 2)));
    expect(seen.size).toBe(3);
    expect(seen.has(4)).toBe(false);
  });

  it("is seen from where the cut shows, whatever way it goes", () => {
    const mesh = readStl(bar);
    for (const normal of [
      [1, 0, 0],
      [0, 1, 0],
      [0, 0, 1],
      [0.976, 0.098, 0.195],
      [0, 0, -2],
    ] as Plane["normal"][]) {
      const { to } = goodView(mesh ?? new Float32Array(), [{ normal, offset: 0 }]);
      const facing = Math.abs(normal.reduce((sum, x, k) => sum + x * to[k], 0));
      expect(facing / Math.hypot(...normal)).toBeGreaterThan(0.1);
      expect(facing / Math.hypot(...normal)).toBeLessThan(0.75);
      expect(to[2]).toBeGreaterThan(0);
    }
  });

  it("comes for all choices at once, from the same side, or not at all", () => {
    const cuts = [across(15), across(-15)].map((p) => ({ planes: [p], sides: false }));
    const [a, b, whole] = cutPictures(bar, [...cuts, { planes: [], sides: false }], 80, 60) ?? [];
    expect(a).toHaveLength(80 * 60 * 4);
    const shape = (pixels: Uint8ClampedArray) => pixels.filter((_, i) => i % 4 === 3).join();
    expect(shape(b)).toBe(shape(a));
    expect(shape(whole)).toBe(shape(a));
    expect(b.join()).not.toBe(a.join());
    expect(cutPictures(new ArrayBuffer(0), cuts, 80, 60)).toBeNull();
  });
});

// Several boxes in one file.
function boxes(...files: ArrayBuffer[]): ArrayBuffer {
  const records = files.flatMap((f) => [...new Uint8Array(f, 84)]);
  const out = new Uint8Array(84 + records.length);
  out.set(records, 84);
  new DataView(out.buffer).setUint32(80, records.length / 50, true);
  return out.buffer;
}

describe("a picture of before and after", () => {
  // How many pixels have each colour.
  function compare(before: ArrayBuffer, after: ArrayBuffer) {
    const seen = comparePicture(before, after, 160, 110);
    if (!seen) throw new Error("no picture");
    const counts = seen.pictures.map((pixels) => {
      const count: Record<string, number> = {};
      for (let at = 0; at < 160 * 110; at++) {
        if (!pixels[4 * at + 3]) continue;
        const name = colourAt(pixels, at);
        count[name] = (count[name] ?? 0) + 1;
      }
      return count;
    });
    return { changed: seen.changed, count: counts[0], other: counts[1] };
  }

  it("is grey when nothing changed, however it is made of triangles", () => {
    expect(compare(bar, bar)).toMatchObject({ changed: false });
    expect(Object.keys(compare(bar, bar).count)).toEqual(["GREY"]);
    const halves = boxes(box([-30, 0, 0], [5, 20, 12]), box([5, 0, 0], [30, 20, 12]));
    expect(Object.keys(compare(bar, halves).count)).toEqual(["GREY"]);
  });

  it("marks what is new and what is gone", () => {
    const longer = box([-30, 0, 0], [40, 20, 12]);
    const grown = compare(bar, longer);
    expect(grown.changed).toBe(true);
    expect(grown.count.BLUE).toBeGreaterThan(200);
    expect(grown.count.ORANGE).toBeUndefined();
    expect(grown.count.GREY).toBeGreaterThan(grown.count.BLUE);
    // The other way round it is the same place, gone.
    const shorter = compare(longer, bar);
    expect(shorter.count.ORANGE).toBeGreaterThan(200);
    expect(shorter.count.BLUE).toBeUndefined();
  });

  it("looks from where the change is", () => {
    const foot = boxes(bar, box([-5, 5, -4], [5, 15, 0]));
    const below = compare(bar, foot);
    expect(below.changed).toBe(true);
    expect(below.count.BLUE).toBeGreaterThan(100);
    const back = boxes(bar, box([-3, 20, 3], [3, 23, 6]));
    expect(compare(bar, back).count.BLUE).toBeGreaterThan(50);
  });

  const front = box([-3, -3, 3], [3, 0, 6]);
  const back = box([-3, 20, 3], [3, 23, 6]);

  it("has a second side when what is gone is behind the part", () => {
    const [a, b] = [boxes(bar, back), boxes(bar, front)];
    for (const seen of [compare(a, b), compare(b, a)]) {
      const [one, other] = [seen.count, seen.other];
      const most = (name: string) => Math.max(one[name] ?? 0, other?.[name] ?? 0);
      expect(most("ORANGE")).toBeGreaterThan(50);
      expect(most("BLUE")).toBeGreaterThan(50);
    }
    // Also when both are gone: one of them says nothing of the other.
    expect(compare(boxes(bar, front, back), bar).other?.ORANGE).toBeGreaterThan(50);
  });

  it("has one side when that shows each place that changed", () => {
    const longer = box([-30, 0, 0], [40, 20, 12]);
    const along = box([-18, 0, 0], [42, 20, 12]);
    for (const after of [bar, longer, along, boxes(bar, back), box([-31, -1, -1], [31, 21, 13])])
      expect(compare(bar, after).other).toBeUndefined();
    expect(compare(longer, bar).other).toBeUndefined();
  });

  it("says when no change can be seen from outside", () => {
    const hollow = boxes(bar, box([-5, 5, 3], [5, 15, 8]));
    expect(compare(bar, hollow)).toMatchObject({ changed: false });
  });

  it("shows a part that moved in both places", () => {
    const moved = compare(bar, box([60, 0, 0], [120, 20, 12]));
    expect(moved.count.BLUE).toBeGreaterThan(200);
    expect(moved.count.ORANGE).toBeGreaterThan(200);
    expect(moved.count.GREY).toBeUndefined();
  });

  it("is none without both meshes", () => {
    expect(comparePicture(bar, new ArrayBuffer(0), 80, 60)).toBeNull();
    expect(comparePicture(new ArrayBuffer(0), bar, 80, 60)).toBeNull();
  });
});
