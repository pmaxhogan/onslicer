// Pictures of parts, drawn here and not with WebGL: the same in every web view, any
// number of them, and without a browser in the tests. A part is drawn once, which
// keeps for each pixel where on the part it is; each picture then only colours that.
import type { Plane } from "./types";

type Vec = readonly [number, number, number];

const dot = (a: Vec, b: Vec) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const cross = (a: Vec, b: Vec): Vec => [
  a[1] * b[2] - a[2] * b[1],
  a[2] * b[0] - a[0] * b[2],
  a[0] * b[1] - a[1] * b[0],
];
const unit = (a: Vec): Vec => {
  const length = Math.hypot(...a) || 1;
  return [a[0] / length, a[1] / length, a[2] / length];
};

const HEADER = 84;
const RECORD = 50;

// The corners of a binary STL file, 9 numbers for each triangle; null for anything
// else.
export function readStl(file: ArrayBuffer): Float32Array | null {
  if (file.byteLength <= HEADER) return null;
  const data = new DataView(file);
  const count = data.getUint32(80, true);
  if (!count || file.byteLength !== HEADER + count * RECORD) return null;
  const out = new Float32Array(count * 9);
  for (let t = 0; t < count; t++)
    for (let k = 0; k < 9; k++) {
      const x = data.getFloat32(HEADER + t * RECORD + 12 + 4 * k, true);
      if (!Number.isFinite(x)) return null;
      out[9 * t + k] = x;
    }
  return out;
}

interface View {
  // From the part to who looks at it, and the axes of the picture.
  to: Vec;
  right: Vec;
  up: Vec;
}

function viewFrom(turn: number, height: number): View {
  const [a, h] = [(turn * Math.PI) / 180, (height * Math.PI) / 180];
  const to: Vec = [Math.cos(a) * Math.cos(h), Math.sin(a) * Math.cos(h), Math.sin(h)];
  const right = unit(cross([0, 0, 1], to));
  return { to, right, up: cross(to, right) };
}

// Left, right, bottom and top of the part as seen from there.
function frame(mesh: Float32Array, { right, up }: View): [number, number, number, number] {
  const box: [number, number, number, number] = [Infinity, -Infinity, Infinity, -Infinity];
  for (let i = 0; i < mesh.length; i += 3) {
    const p: Vec = [mesh[i], mesh[i + 1], mesh[i + 2]];
    const [x, y] = [dot(p, right), dot(p, up)];
    box[0] = Math.min(box[0], x);
    box[1] = Math.max(box[1], x);
    box[2] = Math.min(box[2], y);
    box[3] = Math.max(box[3], y);
  }
  return box;
}

// A side from above from which a cut along each of `planes` shows well: neither as a
// line that hides behind the part, nor flat from the front. One for all pictures of a
// question, or they could not be compared.
export function goodView(mesh: Float32Array, planes: Plane[]): View {
  let best = viewFrom(-60, 30);
  let least = Infinity;
  const views = [25, 45].flatMap((height) =>
    Array.from({ length: 12 }, (_, i) => viewFrom(-60 + 30 * i, height)),
  );
  const areas = views.map((view) => {
    const [x0, x1, y0, y1] = frame(mesh, view);
    return (x1 - x0) * (y1 - y0);
  });
  const most = Math.max(...areas);
  views.forEach((view, i) => {
    const facing = planes.map((p) => Math.abs(dot(unit(p.normal), view.to)));
    const worst = Math.max(0, ...facing.map((f) => Math.abs(f - 0.35)));
    const cost = worst + 0.3 * (1 - areas[i] / most);
    if (cost < least - 1e-9) [best, least] = [view, cost];
  });
  return best;
}

export interface Drawn {
  width: number;
  height: number;
  // For each pixel: the triangle there, or -1; how bright it is; and its place.
  triangle: Int32Array;
  light: Float32Array;
  depth: Float32Array;
  place: Float32Array;
  // The size of a pixel in mm.
  scale: number;
}

const MARGIN = 0.06;
const LIGHT = unit([-0.35, 0.55, 0.75]);

export function drawPart(mesh: Float32Array, view: View, width: number, height: number): Drawn {
  const size = width * height;
  const out: Drawn = {
    width,
    height,
    triangle: new Int32Array(size).fill(-1),
    light: new Float32Array(size),
    depth: new Float32Array(size).fill(-Infinity),
    place: new Float32Array(3 * size),
    scale: 1,
  };
  const [x0, x1, y0, y1] = frame(mesh, view);
  const room = 1 - 2 * MARGIN;
  out.scale = Math.max((x1 - x0) / (room * width), (y1 - y0) / (room * height)) || 1;
  const { to, right, up } = view;
  const [left, top] = [
    (x0 + x1) / 2 - (width * out.scale) / 2,
    (y0 + y1) / 2 + (height * out.scale) / 2,
  ];
  const corner = (i: number): Vec => [mesh[i], mesh[i + 1], mesh[i + 2]];
  for (let t = 0; 9 * t < mesh.length; t++) {
    const p = [corner(9 * t), corner(9 * t + 3), corner(9 * t + 6)];
    const x = p.map((q) => (dot(q, right) - left) / out.scale);
    const y = p.map((q) => (top - dot(q, up)) / out.scale);
    const z = p.map((q) => dot(q, to));
    const area = (x[1] - x[0]) * (y[2] - y[0]) - (x[2] - x[0]) * (y[1] - y[0]);
    if (Math.abs(area) < 1e-9) continue;
    const across = (q: Vec, r: Vec): Vec => [r[0] - q[0], r[1] - q[1], r[2] - q[2]];
    const flat = unit(cross(across(p[0], p[1]), across(p[0], p[2])));
    // The light comes from beside whoever looks, on whichever side is seen.
    const side = dot(flat, to) < 0 ? -1 : 1;
    const seen: Vec = [side * dot(flat, right), side * dot(flat, up), side * dot(flat, to)];
    const light = 0.45 + 0.55 * Math.max(0, dot(seen, LIGHT));
    const [fromX, toX] = [
      Math.max(0, Math.floor(Math.min(...x))),
      Math.min(width - 1, Math.ceil(Math.max(...x))),
    ];
    const [fromY, toY] = [
      Math.max(0, Math.floor(Math.min(...y))),
      Math.min(height - 1, Math.ceil(Math.max(...y))),
    ];
    for (let j = fromY; j <= toY; j++)
      for (let i = fromX; i <= toX; i++) {
        const [px, py] = [i + 0.5, j + 0.5];
        const b = ((px - x[0]) * (y[2] - y[0]) - (x[2] - x[0]) * (py - y[0])) / area;
        const c = ((x[1] - x[0]) * (py - y[0]) - (px - x[0]) * (y[1] - y[0])) / area;
        const a = 1 - b - c;
        if (a < 0 || b < 0 || c < 0) continue;
        const at = j * width + i;
        const depth = a * z[0] + b * z[1] + c * z[2];
        if (depth <= out.depth[at]) continue;
        out.depth[at] = depth;
        out.triangle[at] = t;
        out.light[at] = light;
        for (let k = 0; k < 3; k++) out.place[3 * at + k] = a * p[0][k] + b * p[1][k] + c * p[2][k];
      }
  }
  return out;
}

type Colour = readonly [number, number, number];

export const GREEN: Colour = [70, 200, 110];
export const BLUE: Colour = [90, 150, 240];
export const GREY: Colour = [165, 172, 180];
const CUT: Colour = [255, 140, 30];

// Where a cut is. `sides`: both of its sides are asked about, so both get a colour.
// Without a plane the part is whole.
export interface Cut {
  planes: Plane[];
  sides: boolean;
}

// The pixels of the part, four numbers each. Green is the piece, and where it ends the
// cut is marked.
export function paint(drawn: Drawn, { planes, sides }: Cut): Uint8ClampedArray<ArrayBuffer> {
  const { width, height, triangle, light, depth, place, scale } = drawn;
  const out = new Uint8ClampedArray(4 * width * height);
  const inside = (at: number) => {
    const p: Vec = [place[3 * at], place[3 * at + 1], place[3 * at + 2]];
    return planes.every(({ normal, offset }) => dot(normal, p) <= offset);
  };
  const isIn = new Uint8Array(width * height);
  for (let at = 0; at < triangle.length; at++) isIn[at] = triangle[at] >= 0 && inside(at) ? 1 : 0;
  for (let at = 0; at < triangle.length; at++) {
    if (triangle[at] < 0) continue;
    let colour = !planes.length ? GREY : isIn[at] ? GREEN : sides ? BLUE : GREY;
    let bright = light[at];
    const next = [(at + 1) % width ? at + 1 : -1, at + width < triangle.length ? at + width : -1];
    for (const n of next) {
      if (n < 0 || triangle[n] < 0) continue;
      const apart = Math.abs(depth[n] - depth[at]) > 6 * scale;
      // An edge of the part: another face, or something behind it.
      if (apart || Math.abs(light[n] - light[at]) > 0.04)
        bright = Math.min(bright, light[at] * 0.55);
      if (!apart && isIn[n] !== isIn[at]) [colour, bright] = [CUT, 1];
    }
    for (let k = 0; k < 3; k++) out[4 * at + k] = colour[k] * bright;
    out[4 * at + 3] = 255;
  }
  return out;
}

// One picture for each of `cuts`, all from the same side; null when the file is no
// mesh that can be drawn.
export function cutPictures(
  file: ArrayBuffer,
  cuts: Cut[],
  width: number,
  height: number,
): Uint8ClampedArray<ArrayBuffer>[] | null {
  const mesh = readStl(file);
  if (!mesh) return null;
  const view = goodView(
    mesh,
    cuts.flatMap((c) => c.planes),
  );
  const drawn = drawPart(mesh, view, width, height);
  return cuts.map((cut) => paint(drawn, cut));
}
