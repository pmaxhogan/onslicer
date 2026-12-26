import { createHash } from "node:crypto";
import { describe, expect, it } from "vitest";
import {
  besidePictures,
  BLUE,
  comparePicture,
  cutPictures,
  drawPart,
  firstPictures,
  goodView,
  GREY,
  isTooLarge,
  LINE,
  ORANGE,
  paint,
  readStl,
  TooSlow,
  VIOLET,
  within,
  type Work,
  YELLOW,
  type Cut,
  type Drawn,
} from "./picture";
import type { Plane } from "./types";

// A binary STL file.
function stl(triangles: number[][][]): ArrayBuffer {
  const file = new ArrayBuffer(84 + 50 * triangles.length);
  const data = new DataView(file);
  data.setUint32(80, triangles.length, true);
  triangles.forEach((corners, i) =>
    corners.flat().forEach((x, k) => data.setFloat32(84 + 50 * i + 12 + 4 * k, x, true)),
  );
  return file;
}

// A box from `a` to `b`.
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
  return stl(triangles);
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

describe("the pictures of the first page", () => {
  it("are a part, the same on a plate, and with something new", () => {
    const pictures = firstPictures(160, 110) ?? [];
    const counts = pictures.map((pixels) => {
      const count: Record<string, number> = {};
      for (let at = 0; at < 160 * 110; at++) {
        if (!pixels[4 * at + 3]) continue;
        const name = colourAt(pixels, at);
        count[name] = (count[name] ?? 0) + 1;
      }
      return count;
    });
    expect(counts).toHaveLength(3);
    const all = counts.map((c) => Object.values(c).reduce((a, b) => a + b, 0));
    expect(all[0]).toBeGreaterThan(1000);
    expect(all[1]).toBeGreaterThan(all[0] + 1000);
    expect(counts.map((c) => (c.BLUE ?? 0) > 200)).toEqual([false, false, true]);
    // The plate stays where it is.
    expect(pictures[1].slice(-4 * 160 * 30)).toEqual(pictures[2].slice(-4 * 160 * 30));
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
  // How many pixels have each colour. `full`: as a question shows it.
  function compare(before: ArrayBuffer, after: ArrayBuffer, full = false) {
    const seen = full
      ? comparePicture(before, after, 160, 110)
      : besidePictures(before, after, 160, 110);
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
    if (full) return { changed: seen.changed, count: counts[0], other: counts[1] };
    // Of the old and the new part together.
    const sum = (i: number) => {
      if (!counts[i]) return undefined;
      const [a, b] = [counts[i], counts[i + 1]];
      const names = new Set([...Object.keys(a), ...Object.keys(b)]);
      return Object.fromEntries([...names].map((n) => [n, (a[n] ?? 0) + (b[n] ?? 0)]));
    };
    return { changed: seen.changed, count: sum(0) ?? {}, other: sum(2) };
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

  it("shows both bodies when a larger one is in the place of the old one", () => {
    const plate = box([-30, -20, 0], [30, 20, 4]);
    const small = boxes(plate, box([-6, -6, 4], [6, 6, 14]));
    const large = boxes(plate, box([-12, -12, 4], [12, 12, 22]));
    for (const [before, after, seen, hidden] of [
      [small, large, "BLUE", "ORANGE"],
      [large, small, "ORANGE", "BLUE"],
    ] as const) {
      const { count: first } = compare(before, after, true);
      expect(first[seen]).toBeGreaterThan(500);
      expect(first[hidden]).toBeGreaterThan(30);
      // An outline, not a second body over the first.
      expect(first[hidden]).toBeLessThan(first[seen] / 2);
    }
  });

  it("has no outline where nothing is hidden", () => {
    const same = compare(bar, bar, true);
    expect([same.changed, Object.keys(same.count), Object.keys(same.other ?? {})]).toEqual([
      false,
      ["GREY"],
      ["GREY"],
    ]);
    // A longer bar: only its end is new.
    const longer = compare(bar, box([-30, 0, 0], [40, 20, 12]), true).count;
    expect(longer.BLUE).toBeGreaterThan(100);
    expect(longer.ORANGE ?? 0).toBeLessThan(longer.BLUE / 4);
  });

  it("has two different sides in a question, whether or not one would do", () => {
    const seen = comparePicture(bar, box([-30, 0, 0], [40, 20, 12]), 160, 110);
    expect(seen?.pictures).toHaveLength(2);
    expect(seen?.pictures[0]).not.toEqual(seen?.pictures[1]);
  });

  // A round bar of `n` strips along its whole length.
  const round = (n: number, r: number) =>
    stl(
      Array.from({ length: 2 * n }, (_, i) => {
        const p = (k: number, y: number) => {
          const a = (2 * Math.PI * k) / n;
          return [r * Math.cos(a), y, r * Math.sin(a)];
        };
        const k = i >> 1;
        const far = p(k + 1, 200);
        return i % 2 ? [p(k, 0), far, p(k, 200)] : [p(k, 0), p(k + 1, 0), far];
      }),
    );

  const ball = (n: number, r: number) => {
    const p = (i: number, j: number) => {
      const [a, b] = [(Math.PI * i) / n, (2 * Math.PI * j) / n];
      return [r * Math.sin(a) * Math.cos(b), r * Math.sin(a) * Math.sin(b), r * Math.cos(a)];
    };
    return stl(
      Array.from({ length: 2 * n * n }, (_, t) => {
        const [i, j] = [Math.floor(t / 2 / n), (t >> 1) % n];
        const far = p(i + 1, j + 1);
        return t % 2 ? [p(i, j), far, p(i, j + 1)] : [p(i, j), p(i + 1, j), far];
      }),
    );
  };

  it("is grey when only the triangles of a round part are others", () => {
    // With both ends, as a part from Onshape has.
    const closed = (n: number) =>
      boxes(
        round(n, 5),
        ...[0, 200].map((y) =>
          stl(
            Array.from({ length: n }, (_, k) => {
              const p = (i: number) => {
                const a = (2 * Math.PI * i) / n;
                return [5 * Math.cos(a), y, 5 * Math.sin(a)];
              };
              return y ? [[0, y, 0], p(k + 1), p(k)] : [[0, y, 0], p(k), p(k + 1)];
            }),
          ),
        ),
      );
    for (const [one, other] of [
      [ball(60, 10), ball(61, 10)],
      [closed(200), closed(201)],
    ]) {
      const { count, other: second } = compare(one, other);
      const marked = (c: Record<string, number>) => (c.BLUE ?? 0) + (c.ORANGE ?? 0);
      // Single pixels at the rim.
      expect(marked(count)).toBeLessThan(0.01 * count.GREY);
      expect(marked(second ?? {})).toBeLessThan(0.01 * count.GREY);
    }
  });

  // Written down before the drawing was made faster. When it is meant to look different,
  // look at the pictures, and write down the new ones.
  it("is the same byte for byte as before", () => {
    const drawn = (before: ArrayBuffer, after: ArrayBuffer) => {
      const hash = createHash("sha256");
      comparePicture(before, after, 320, 192)?.pictures.forEach((p) => hash.update(p));
      return hash.digest("hex").slice(0, 16);
    };
    expect([
      drawn(bar, box([-30, 2, 0], [40, 20, 9])),
      drawn(round(500, 5), round(500, 6)),
      drawn(ball(40, 20), ball(40, 21)),
      drawn(ball(30, 20), round(200, 12)),
    ]).toEqual(["0e42c78f044b38c3", "faa8edcea8ec3b07", "e1b4d3fbff696fdc", "01ba316cced8a6bd"]);
  });

  it("costs little for long thin triangles, and is given up when it costs too much", () => {
    const mesh = readStl(round(500, 5));
    if (!mesh) throw new Error("no mesh");
    const draw = (pixels: number) =>
      within(pixels, (work) => drawPart(mesh, goodView(mesh, []), 400, 208, undefined, work));
    // The room around its 1000 triangles is tens of millions of pixels.
    const whole = draw(3_000_000);
    expect(whole?.triangle.filter((t) => t >= 0).length).toBeGreaterThan(2000);
    expect(draw(100_000)).toBeNull();
    expect(compare(round(100, 5), round(100, 6), true).changed).toBe(true);
  });

  it("is given up when it takes too long, however little work it is", () => {
    let ms = 0;
    const draw = (each: number) => {
      ms = 0;
      const steps = (work: Work) => {
        for (let i = 0; i < 50; i++) {
          ms += each;
          work.take(1_000_000);
        }
        return "drawn";
      };
      return within(1_000_000_000, steps, () => ms);
    };
    expect(draw(50)).toBe("drawn");
    // Not "there is none", which is kept.
    expect(() => draw(100)).toThrow(TooSlow);
    // Soon, not at the end.
    expect(ms).toBeLessThan(4000);
  });

  it("does not take another error for too much work", () => {
    const broken = () => {
      throw new Error("broken");
    };
    expect(() => within(1, broken)).toThrow("broken");
  });

  it("is none without both meshes", () => {
    for (const pictures of [comparePicture, besidePictures]) {
      expect(pictures(bar, new ArrayBuffer(0), 80, 60)).toBeNull();
      expect(pictures(new ArrayBuffer(0), bar, 80, 60)).toBeNull();
    }
  });
});

describe("the old and the new part beside each other", () => {
  const [width, height] = [160, 110];
  function beside(before: ArrayBuffer, after: ArrayBuffer): Uint8ClampedArray[] {
    const seen = besidePictures(before, after, width, height);
    if (!seen) throw new Error("no picture");
    expect(seen.changed).toBe(true);
    return seen.pictures;
  }
  // Where the part is in a picture, of one colour or of any: columns, rows, pixels.
  function extent(pixels: Uint8ClampedArray, colour?: string) {
    const found = { left: width, right: -1, top: height, bottom: -1, count: 0 };
    for (let at = 0; at < width * height; at++) {
      if (!pixels[4 * at + 3] || (colour && colourAt(pixels, at) !== colour)) continue;
      const [x, y] = [at % width, Math.floor(at / width)];
      found.left = Math.min(found.left, x);
      found.right = Math.max(found.right, x);
      found.top = Math.min(found.top, y);
      found.bottom = Math.max(found.bottom, y);
      found.count++;
    }
    return found;
  }

  it("have one scale and one side, also when the part grew at one end", () => {
    const [was, is] = beside(bar, box([-30, 0, 0], [60, 20, 12]));
    const [old, all, added] = [extent(was), extent(is), extent(is, "BLUE")];
    // What stayed is in the same place in both: one end, and all of its rows there.
    const near = (a: number, b: number) => expect(Math.abs(a - b)).toBeLessThanOrEqual(1);
    near(old.left, all.left);
    expect(all.right).toBeGreaterThan(old.right + 20);
    expect(extent(was, "ORANGE").count).toBe(0);
    expect(added.count).toBeGreaterThan(200);
    // Only the new end is marked.
    expect(added.left).toBeGreaterThan(old.left + 40);
    // The old part does not fill its picture, as it would alone.
    expect(old.right - old.left).toBeLessThan(0.8 * (all.right - all.left));
  });

  it("show a part that only moved in two places, as large as it was", () => {
    const [was, is] = beside(bar, box([10, 0, 0], [70, 20, 12]));
    const [from, to] = [extent(was), extent(is)];
    for (const [a, b] of [
      [from.right - from.left, to.right - to.left],
      [from.bottom - from.top, to.bottom - to.top],
    ])
      expect(Math.abs(a - b)).toBeLessThanOrEqual(1);
    expect(Math.abs(from.left - to.left)).toBeGreaterThan(20);
    expect(extent(was, "ORANGE").count).toBeGreaterThan(100);
    expect(extent(is, "BLUE").count).toBeGreaterThan(100);
  });

  it("have what goes only in the old one, and what is new only in the new one", () => {
    const [was, is] = beside(
      boxes(bar, box([-25, 5, 12], [-15, 15, 20])),
      boxes(bar, box([15, 5, 12], [25, 15, 20])),
    );
    expect(extent(was, "ORANGE").count).toBeGreaterThan(50);
    expect(extent(was, "BLUE").count).toBe(0);
    expect(extent(is, "BLUE").count).toBeGreaterThan(50);
    expect(extent(is, "ORANGE").count).toBe(0);
  });

  const plate = box([-30, -30, 0], [30, 30, 4]);

  it("mark all of what moved, also where the old one was in front of it", () => {
    const rib = (y: number) => boxes(plate, box([-20, y, 4], [20, y + 4, 20]));
    for (const [from, to] of [
      [-10, -2],
      [-2, -10],
      [-20, 16],
    ]) {
      const [was, is] = beside(rib(from), rib(to));
      const [gone, added] = [extent(was, "ORANGE").count, extent(is, "BLUE").count];
      // One is as large as the other, and nothing is in front of either.
      expect(added).toBeGreaterThan(1000);
      expect(Math.min(gone, added) / Math.max(gone, added)).toBeGreaterThan(0.85);
    }
  });

  it("are grey only where the part was before and is still", () => {
    const [was, is] = beside(bar, box([-40, 17, -10], [20, 37, 2]));
    for (const [pixels, colour] of [
      [was, "ORANGE"],
      [is, "BLUE"],
    ] as const)
      expect(extent(pixels, colour).count / extent(pixels).count).toBeGreaterThan(0.8);
  });

  it("do not mark what was inside before as new", () => {
    // A step cut out of a block: its floor and wall were there, only not to be seen.
    const step = boxes(box([-30, -30, 4], [30, 0, 20]), plate);
    const block = boxes(box([-30, -30, 4], [30, 30, 20]), plate);
    const [was, is] = beside(block, step);
    expect(extent(was, "ORANGE").count).toBeGreaterThan(1000);
    expect(extent(is, "BLUE").count).toBe(0);
    // And the other way round.
    const [low, full] = beside(step, block);
    expect(extent(low, "ORANGE").count).toBe(0);
    expect(extent(full, "BLUE").count).toBeGreaterThan(1000);
  });

  it("mark a body that touches the back of one that goes", () => {
    const at = (y: number) => boxes(plate, box([-20, y, 4], [20, y + 6, 20]));
    const [was, is] = beside(at(-6), at(0));
    expect(extent(was, "ORANGE").count).toBeGreaterThan(1000);
    expect(extent(is, "BLUE").count).toBeGreaterThan(1000);
  });

  // Without its last `n` triangles.
  const without = (file: ArrayBuffer, n: number) => {
    const out = file.slice(0, file.byteLength - 50 * n);
    new DataView(out).setUint32(80, (out.byteLength - 84) / 50, true);
    return out;
  };
  // The walls alone, without the two ends.
  const tube = (y: number) => {
    const p = (k: number, z: number) => {
      const a = (Math.PI * (k % 24)) / 12;
      return [10 * Math.cos(a), y + 10 * Math.sin(a), z];
    };
    return stl(
      Array.from({ length: 48 }, (_, i) => {
        const k = i >> 1;
        return i % 2 ? [p(k, 0), p(k + 1, 30), p(k, 30)] : [p(k, 0), p(k + 1, 0), p(k + 1, 30)];
      }),
    );
  };

  // With each triangle that `turns` names the other way round.
  const turned = (file: ArrayBuffer, turns: (t: number) => boolean) => {
    const out = new Uint8Array(file.slice(0));
    for (let t = 0; 84 + 50 * t < out.length; t++) {
      const at = 84 + 50 * t + 24;
      if (turns(t)) out.set([...out.slice(at + 12, at + 24), ...out.slice(at, at + 12)], at);
    }
    return out.buffer;
  };

  it("have no colours when nothing says what is inside", () => {
    const long = box([-30, 0, 0], [60, 20, 12]);
    // It faces the way the bar's faces do, and is seen from there, so only its open edges tell.
    const sheet = (z: number) => {
      const [p, q, r, t] = [
        [-20, 5, z],
        [20, 5, z],
        [20, 15, z],
        [-20, 15, z],
      ];
      return stl([
        [p, r, q],
        [p, t, r],
      ]);
    };
    const peg = (y: number) => box([-5, y, 12], [5, y + 6, 40]);
    const insideOut = (y: number) =>
      boxes(
        bar,
        turned(peg(y), () => true),
      );
    for (const [before, after] of [
      [tube(0), tube(8)],
      [without(bar, 2), long],
      [bar, without(long, 1)],
      [bar, turned(long, (t) => t % 3 === 0)],
      [turned(bar, (t) => t % 3 === 0), turned(bar, (t) => t % 3 === 1)],
      [boxes(bar, sheet(20)), bar],
      [bar, boxes(bar, sheet(20))],
      // One of two bodies, each of them closed.
      [boxes(bar, peg(2)), insideOut(2)],
      [insideOut(2), boxes(bar, peg(2))],
      [insideOut(2), insideOut(10)],
    ]) {
      const seen = besidePictures(before, after, width, height);
      expect(seen?.marked).toBe(false);
      for (const pixels of seen?.pictures ?? []) {
        expect(extent(pixels).count).toBeGreaterThan(300);
        expect(extent(pixels, "GREY").count).toBe(extent(pixels).count);
      }
    }
  });

  it("have no colours when one of two sides shows a body inside out", () => {
    // Something is gone on one side of the bar, and something is new on the other.
    const at = (x: number, back: boolean) =>
      back ? box([x, 20, 3], [x + 6, 23, 6]) : box([x, -3, 3], [x + 6, 0, 6]);
    const drawn = (extra: ArrayBuffer) =>
      besidePictures(
        boxes(bar, at(-3, true), extra),
        boxes(bar, at(-3, false), extra),
        width,
        height,
      );
    for (const back of [true, false]) {
      expect(drawn(at(10, back))).toMatchObject({ marked: true, changed: true });
      const seen = drawn(turned(at(10, back), () => true));
      expect(seen?.pictures).toHaveLength(4);
      expect(seen?.marked).toBe(false);
      for (const pixels of seen?.pictures ?? [])
        expect(extent(pixels, "GREY").count).toBe(extent(pixels).count);
    }
  });

  it("have no colours when a body inside out is hidden, but in what is compared", () => {
    const base = box([-30, -20, 0], [30, 20, 12]);
    const small = box([3, 4, 8], [10, 14, 17]);
    const before = boxes(base, box([0, -15, 12], [5, 15, 27]), small);
    // The new rib is in front of it.
    const rib = box([7, -15, 12], [12, 15, 22]);
    expect(besidePictures(before, boxes(base, rib, small), width, height)?.marked).toBe(true);
    const insideOut = turned(small, () => true);
    const seen = besidePictures(before, boxes(base, rib, insideOut), width, height);
    expect(seen?.marked).toBe(false);
    for (const pixels of seen?.pictures ?? [])
      expect(extent(pixels, "GREY").count).toBe(extent(pixels).count);
  });

  it("are told from those of a file that is no mesh when they need too much work", () => {
    expect(isTooLarge(bar)).toBe(false);
    expect(besidePictures(bar, bar, width, height, 1000)).toBeNull();
    // Of the engine, for one that is over its limit.
    const head = bar.slice(0, 84);
    expect(besidePictures(bar, head, width, height)).toBeNull();
    expect(isTooLarge(head)).toBe(true);
    for (const none of [0, 9, 83]) expect(isTooLarge(bar.slice(0, none))).toBe(false);
    // As it says itself: no triangles.
    const empty = new Uint8Array(84).buffer;
    expect(isTooLarge(empty)).toBe(false);
  });

  it("have their colours with a hollow in the part, or all of it inside out", () => {
    // The faces of a hollow look the other way than those outside.
    const hollow = turned(box([-5, 5, 3], [5, 15, 8]), () => true);
    const long = box([-30, 0, 0], [60, 20, 12]);
    for (const [before, after] of [
      [boxes(bar, hollow), boxes(long, hollow)],
      [bar, turned(long, () => true)],
    ]) {
      const seen = besidePictures(before, after, width, height);
      expect(seen).toMatchObject({ marked: true, changed: true });
      expect(seen && extent(seen.pictures[0], "ORANGE").count).toBe(0);
      expect(seen && extent(seen.pictures[1], "BLUE").count).toBeGreaterThan(200);
    }
  });

  it("have their colours also when bodies touch in an edge, or a zero has a sign", () => {
    // Four triangles have that edge.
    const two = (high: number) =>
      boxes(box([-20, -20, -0], [-0, 0, 10]), box([0, 0, 0], [20, 20, high]));
    const seen = besidePictures(two(10), two(15), width, height);
    expect(seen).toMatchObject({ marked: true, changed: true });
    expect(seen && extent(seen.pictures[1], "BLUE").count).toBeGreaterThan(100);
  });

  // The lines beside the pictures say 0.1 mm.
  it("show a change of 0.1 mm, and none that the triangles of a curve can make", () => {
    const thicker = (by: number) =>
      besidePictures(bar, box([-30, 0, 0], [30, 20, 12 + by]), width, height);
    const blue = (by: number) =>
      extent(thicker(by)?.pictures[1] ?? new Uint8ClampedArray(), "BLUE");
    expect(blue(0.1).count).toBeGreaterThan(1000);
    expect(blue(0.05).count).toBeLessThan(100);
  });

  // Written down before open parts were told from others.
  it("are the same byte for byte for closed parts", () => {
    const rib = (y: number) => boxes(plate, box([-20, y, 4], [20, y + 4, 20]));
    const drawn = (before: ArrayBuffer, after: ArrayBuffer) => {
      const hash = createHash("sha256");
      besidePictures(before, after, 320, 192)?.pictures.forEach((p) => hash.update(p));
      return hash.digest("hex").slice(0, 16);
    };
    expect([
      drawn(bar, box([-30, 2, 0], [40, 20, 9])),
      drawn(rib(-10), rib(-2)),
      drawn(bar, box([-40, 17, -10], [20, 37, 2])),
    ]).toEqual(["f7c9c6f1241b29c2", "1ad1cdb16328927b", "328c18e6d383be8b"]);
  });

  // That one compares only what is seen, so it does not matter what is inside.
  it("need no closed part when they are laid over each other", () => {
    const [same, moved] = [0, 40].map((y) => comparePicture(tube(0), tube(y), width, height));
    expect(same?.changed).toBe(false);
    for (const pixels of same?.pictures ?? [])
      expect(extent(pixels, "GREY").count).toBe(extent(pixels).count);
    for (const pixels of moved?.pictures ?? []) {
      expect(extent(pixels, "GREY").count).toBe(0);
      for (const colour of ["BLUE", "ORANGE"])
        expect(extent(pixels, colour).count).toBeGreaterThan(300);
    }
  });

  it("come as two pairs when one side does not show all that changed", () => {
    const [front, back] = [box([-3, -3, 3], [3, 0, 6]), box([-3, 20, 3], [3, 23, 6])];
    expect(beside(boxes(bar, back), boxes(bar, front))).toHaveLength(4);
    expect(beside(bar, boxes(bar, front))).toHaveLength(2);
  });

  it("are drawn within the work that is allowed, or not at all", () => {
    const many = boxes(...Array.from({ length: 200 }, (_, i) => box([0, 0, i], [90, 90, i + 1])));
    const draw = (most: number) => besidePictures(bar, many, width, height, most);
    expect(draw(200_000_000)?.pictures).toHaveLength(2);
    expect(draw(1_000_000)).toBeNull();
  });
});
