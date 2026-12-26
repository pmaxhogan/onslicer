import { describe, expect, it } from "vitest";
import {
  BLUE,
  cutPictures,
  drawPart,
  goodView,
  GREEN,
  GREY,
  paint,
  readStl,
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
  const names = { GREEN, BLUE, GREY, CUT: [255, 140, 30] };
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
  it("has the piece in green up to the plane, and the rest in grey", () => {
    const seen = places({ planes: [across(15)], sides: false });
    expect(Object.keys(seen).sort()).toEqual(["CUT", "GREEN", "GREY"]);
    expect(seen.GREEN.from).toBeCloseTo(-30, 0);
    expect(seen.GREEN.to).toBeLessThanOrEqual(15);
    expect(seen.GREY.from).toBeGreaterThan(15);
    expect(seen.GREY.to).toBeCloseTo(30, 0);
    // The cut is a line where the colours meet.
    expect(seen.CUT.from).toBeGreaterThan(13);
    expect(seen.CUT.to).toBeLessThan(17);
    // The other side of the same plane.
    const other = places({ planes: [across(-15, -1)], sides: false });
    expect(other.GREEN.from).toBeGreaterThanOrEqual(15);
    expect(other.GREY.to).toBeLessThan(15);
  });

  it("has a colour for each side when both pieces are asked about", () => {
    const seen = places({ planes: [across(15)], sides: true });
    expect(Object.keys(seen).sort()).toEqual(["BLUE", "CUT", "GREEN"]);
    expect(seen.GREEN.count).toBeGreaterThan(2 * seen.BLUE.count);
  });

  it("has a piece between two cuts", () => {
    const seen = places({ planes: [across(15), across(10, -1)], sides: false });
    expect([seen.GREEN.from, seen.GREEN.to].map((x) => Math.round(x / 5) * 5)).toEqual([-10, 15]);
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
