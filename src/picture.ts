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

// Whether it is only the head of a mesh: the engine sends no more of one that is too large.
export const isTooLarge = (file: ArrayBuffer): boolean =>
  file.byteLength === HEADER && new DataView(file).getUint32(80, true) > 0;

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

type Box = [number, number, number, number];

// Left, right, bottom and top of the part as seen from there.
function frame(mesh: Float32Array, { right, up }: View): Box {
  const box: Box = [Infinity, -Infinity, Infinity, -Infinity];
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
  // How much it faces whoever looks, 1 for all.
  facing: Float32Array;
  depth: Float32Array;
  place: Float32Array;
  // The size of a pixel in mm.
  scale: number;
  // Where the part has a surface at the place that another one shows there, seen or not.
  shares: Uint8Array;
  // Whether the part is also there, just below what the other one shows: a surface at the same
  // place that faces the same way, or else how many bodies begin before that place and do not end.
  sameFace: Uint8Array;
  bodies: Int16Array;
}

const isThereToo = ({ sameFace, bodies }: Drawn, at: number) =>
  sameFace[at] > 0 || bodies[at] !== 0;

// How much drawing is worth it, in pixels looked at: one to two seconds. A usual part with
// half a million triangles needs a tenth of it.
const ENOUGH = 500_000_000;

class TooMuch extends Error {}
// Other than too much work, this can be the moment.
export class TooSlow extends Error {}

// The page stands still meanwhile, and one browser needs many times as long as another for the
// same work, or a busy computer. In ms.
const LONGEST = 3000;
// How often to look at the clock, in pixels.
const LOOK = 5_000_000;

export class Work {
  private nextLook: number;
  private end: number;

  constructor(
    private left: number,
    private now: () => number = () => performance.now(),
  ) {
    this.nextLook = left - LOOK;
    this.end = now() + LONGEST;
  }

  take(pixels: number): void {
    this.left -= pixels;
    if (this.left < 0) throw new TooMuch();
    if (this.left > this.nextLook) return;
    this.nextLook = this.left - LOOK;
    if (this.now() > this.end) throw new TooSlow("the drawing took too long");
  }
}

// What `draw` makes, or null when that is too much work. Fails when it takes too long.
export function within<T>(pixels: number, draw: (work: Work) => T, now?: () => number): T | null {
  try {
    return draw(new Work(pixels, now));
  } catch (e) {
    if (e instanceof TooMuch) return null;
    throw e;
  }
}
// What starting on a row or a triangle costs, in pixels.
const ROW = 8;

const MARGIN = 0.06;
const LIGHT = unit([-0.35, 0.55, 0.75]);

// How far the point at `i` is along `axis`.
const along = (mesh: Float32Array, i: number, axis: Vec) =>
  mesh[i] * axis[0] + mesh[i + 1] * axis[1] + mesh[i + 2] * axis[2];

// Puts into `out` which way the triangle at `p` faces.
function setNormal(out: [number, number, number], mesh: Float32Array, p: number): void {
  const [ax, ay, az] = [
    mesh[p + 3] - mesh[p],
    mesh[p + 4] - mesh[p + 1],
    mesh[p + 5] - mesh[p + 2],
  ];
  const [bx, by, bz] = [
    mesh[p + 6] - mesh[p],
    mesh[p + 7] - mesh[p + 1],
    mesh[p + 8] - mesh[p + 2],
  ];
  out[0] = ay * bz - az * by;
  out[1] = az * bx - ax * bz;
  out[2] = ax * by - ay * bx;
  const length = Math.hypot(out[0], out[1], out[2]) || 1;
  for (let k = 0; k < 3; k++) out[k] /= length;
}

// Spreads the bits of a whole number of 32 bits.
function mixed(n: number): number {
  let h = Math.imul(n ^ (n >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return h ^ (h >>> 16);
}

// Whether the surface has no open edge: then triangles run along each edge as often one way
// as the other. Not "two triangles at each edge", as bodies that touch can share one. No table
// of the edges: each adds a number for its way, and takes off the one for the other way.
export function isClosed(mesh: Float32Array): boolean {
  const bits = new Uint32Array(mesh.buffer, mesh.byteOffset, mesh.length);
  // Two sums: that both are 0 by chance does not happen.
  let one = 0;
  let two = 0;
  // There are two zeros.
  const add = (sum: number, bit: number) =>
    mixed((Math.imul(sum, 31) + (bit === 0x80000000 ? 0 : bit)) | 0);
  const corner = (i: number) => add(add(add(1, bits[i]), bits[i + 1]), bits[i + 2]);
  const addEdge = (a: number, b: number) => {
    const there = mixed((Math.imul(a, 3) + b) | 0);
    const back = mixed((Math.imul(b, 3) + a) | 0);
    one = (one + there - back) | 0;
    two = (two + mixed(there ^ 0x5bd1e995) - mixed(back ^ 0x5bd1e995)) | 0;
  };
  // As in `drawPart`: a call for each triangle, and no small arrays.
  const addTriangle = (p: number) => {
    const a = corner(p);
    const b = corner(p + 3);
    const c = corner(p + 6);
    addEdge(a, b);
    addEdge(b, c);
    addEdge(c, a);
  };
  for (let p = 0; p < bits.length; p += 9) addTriangle(p);
  return one === 0 && two === 0;
}

// Whether a body in it is inside out: then its inner side is seen, or where it is hidden, more
// bodies end than begin. That its faces look the other way says nothing: those of a hollow do, too.
// A few pixels are the edge of a part.
function isInsideOut(mesh: Float32Array, { triangle, bodies }: Drawn, { to }: View): boolean {
  const outside = outwards(mesh);
  const normal: [number, number, number] = [0, 0, 0];
  let inner = 0;
  for (const t of triangle) {
    if (t < 0) continue;
    setNormal(normal, mesh, 9 * t);
    if (outside * dot(normal, to) < 0) inner++;
  }
  let ended = 0;
  for (const count of bodies) if (count < 0) ended++;
  return Math.max(inner, ended) > 3;
}

// 1 when its triangles face outwards, as they should, -1 when all face inwards.
function outwards(mesh: Float32Array): number {
  let volume = 0;
  // From a corner of the part: far from the origin, the sum would lose its last digits.
  const [x, y, z] = mesh;
  for (let p = 0; p < mesh.length; p += 9) {
    const [ax, ay, az] = [mesh[p] - x, mesh[p + 1] - y, mesh[p + 2] - z];
    const [bx, by, bz] = [mesh[p + 3] - x, mesh[p + 4] - y, mesh[p + 5] - z];
    const [cx, cy, cz] = [mesh[p + 6] - x, mesh[p + 7] - y, mesh[p + 8] - z];
    volume += ax * (by * cz - bz * cy) + ay * (bz * cx - bx * cz) + az * (bx * cy - by * cx);
  }
  return volume < 0 ? -1 : 1;
}

export function drawPart(
  mesh: Float32Array,
  view: View,
  width: number,
  height: number,
  // What has to fit in, when that is more than the part.
  box: Box = frame(mesh, view),
  work = new Work(ENOUGH),
  // For `shares` and what follows it: the other part, seen from the same side.
  other?: Drawn,
): Drawn {
  const size = width * height;
  const out: Drawn = {
    width,
    height,
    triangle: new Int32Array(size).fill(-1),
    light: new Float32Array(size),
    facing: new Float32Array(size),
    depth: new Float32Array(size).fill(-Infinity),
    place: new Float32Array(3 * size),
    scale: 1,
    shares: new Uint8Array(other ? size : 0),
    sameFace: new Uint8Array(other ? size : 0),
    bodies: new Int16Array(other ? size : 0),
  };
  const [x0, x1, y0, y1] = box;
  const room = 1 - 2 * MARGIN;
  out.scale = Math.max((x1 - x0) / (room * width), (y1 - y0) / (room * height)) || 1;
  const { to, right, up } = view;
  const [left, top] = [
    (x0 + x1) / 2 - (width * out.scale) / 2,
    (y0 + y1) / 2 + (height * out.scale) / 2,
  ];
  // WebKit is slow in a long loop of a function that is seldom called, and with small arrays
  // that are made for each triangle: ten times as long as this for a round part with 20,000
  // triangles. So each triangle is a call, and these are made once.
  // Of the three corners: where they are in the picture, and how near.
  const [x, y, z] = [0, 1, 2].map(() => new Float64Array(3));
  const flat: [number, number, number] = [0, 0, 0];
  const outside = other ? outwards(mesh) : 1;
  const drawTriangle = (t: number) => {
    work.take(ROW);
    const p = 9 * t;
    for (let k = 0; k < 3; k++) {
      x[k] = (along(mesh, p + 3 * k, right) - left) / out.scale;
      y[k] = (top - along(mesh, p + 3 * k, up)) / out.scale;
      z[k] = along(mesh, p + 3 * k, to);
    }
    const area = (x[1] - x[0]) * (y[2] - y[0]) - (x[2] - x[0]) * (y[1] - y[0]);
    if (Math.abs(area) < 1e-9) return;
    setNormal(flat, mesh, p);
    // The light comes from beside whoever looks, on whichever side is seen.
    const side = dot(flat, to) < 0 ? -1 : 1;
    const facing = side * dot(flat, to);
    const lit =
      side * dot(flat, right) * LIGHT[0] + side * dot(flat, up) * LIGHT[1] + facing * LIGHT[2];
    const light = 0.45 + 0.55 * Math.max(0, lit);
    const fromX = Math.max(0, Math.floor(Math.min(x[0], x[1], x[2])));
    const toX = Math.min(width - 1, Math.ceil(Math.max(x[0], x[1], x[2])));
    const fromY = Math.max(0, Math.floor(Math.min(y[0], y[1], y[2])));
    const toY = Math.min(height - 1, Math.ceil(Math.max(y[0], y[1], y[2])));
    const stepB = (y[2] - y[0]) / area;
    const stepC = (y[0] - y[1]) / area;
    let looked = 0;
    for (let j = fromY; j <= toY; j++) {
      const py = j + 0.5;
      const startB = (-x[0] * (y[2] - y[0]) - (x[2] - x[0]) * (py - y[0])) / area;
      const startC = ((x[1] - x[0]) * (py - y[0]) + x[0] * (y[1] - y[0])) / area;
      // Where all three are at least 0, one pixel more on both sides for rounding: a long
      // thin triangle fills little of the room around it.
      let first = fromX;
      let last = toX;
      for (let k = 0; k < 3; k++) {
        const start = k === 0 ? startB : k === 1 ? startC : 1 - startB - startC;
        const step = k === 0 ? stepB : k === 1 ? stepC : -stepB - stepC;
        const end = -start / step - 0.5;
        if (step > 0) first = Math.max(first, Math.floor(end) - 1);
        else if (step < 0) last = Math.min(last, Math.ceil(end) + 1);
        else if (start < 0) last = -1;
      }
      looked += ROW + Math.max(0, last - first);
      for (let i = first; i <= last; i++) {
        const px = i + 0.5;
        const b = ((px - x[0]) * (y[2] - y[0]) - (x[2] - x[0]) * (py - y[0])) / area;
        const c = ((x[1] - x[0]) * (py - y[0]) - (px - x[0]) * (y[1] - y[0])) / area;
        const a = 1 - b - c;
        if (a < 0 || b < 0 || c < 0) continue;
        const at = j * width + i;
        const depth = a * z[0] + b * z[1] + c * z[2];
        if (other && other.triangle[at] >= 0) {
          const nearer = depth - other.depth[at];
          const isFront = side === outside;
          if (isSame(nearer, facing, other.facing[at])) {
            out.shares[at] = 1;
            if (isFront) out.sameFace[at] = 1;
          }
          // A body that ends just there ends before it only when the two faces touch: near an
          // edge of the part, it is another face.
          const touches = nearer > -ROUNDED && Math.abs(facing - other.facing[at]) < 1e-4;
          if (nearer > 0 && (isFront || nearer > ROUNDED)) out.bodies[at] += isFront ? 1 : -1;
          else if (!isFront && touches) out.bodies[at] -= 1;
        }
        if (depth <= out.depth[at]) continue;
        out.depth[at] = depth;
        out.triangle[at] = t;
        out.light[at] = light;
        out.facing[at] = facing;
        for (let k = 0; k < 3; k++)
          out.place[3 * at + k] = a * mesh[p + k] + b * mesh[p + 3 + k] + c * mesh[p + 6 + k];
      }
    }
    work.take(looked);
  };
  for (let t = 0; 9 * t < mesh.length; t++) drawTriangle(t);
  return out;
}

// Curves are made of triangles, and not of the same ones each time. In mm.
const SAME = 0.08;
// Between two flat faces that touch. In mm.
const ROUNDED = 0.002;

// From one surface to the other, not along the way one looks.
const isSame = (nearer: number, facing: number, other: number) =>
  Math.abs(nearer * Math.min(facing, other)) < SAME;

type Colour = readonly [number, number, number];

// Told from each other, and from grey in any light, also by people who cannot tell
// green from red; and none is the colour of buttons.
export const YELLOW: Colour = [245, 220, 80];
export const VIOLET: Colour = [185, 120, 235];
export const GREY: Colour = [165, 172, 180];
// Only for before and after.
export const BLUE: Colour = [90, 150, 240];
export const ORANGE: Colour = [255, 140, 30];
export const LINE: Colour = [22, 24, 29];

// Where a cut is. `sides`: both of its sides are asked about, so both get a colour.
// Without a plane the part is whole.
export interface Cut {
  planes: Plane[];
  sides: boolean;
}

// The pixels right of and below `at`.
function neighbours({ width, triangle }: Drawn, at: number): number[] {
  const all = [(at + 1) % width ? at + 1 : -1, at + width < triangle.length ? at + width : -1];
  return all.filter((n) => n >= 0 && triangle[n] >= 0);
}

const isApart = ({ depth, scale }: Drawn, at: number, n: number) =>
  Math.abs(depth[n] - depth[at]) > 6 * scale;

// How bright a pixel is, darker on an edge of the part: another face, or something
// behind it.
function brightness(drawn: Drawn, at: number): number {
  const { light } = drawn;
  const edge = neighbours(drawn, at).some(
    (n) => isApart(drawn, at, n) || Math.abs(light[n] - light[at]) > 0.04,
  );
  return edge ? light[at] * 0.55 : light[at];
}

// The pixels of the part, four numbers each. Yellow is the piece, and where it ends the
// cut is marked.
export function paint(drawn: Drawn, { planes, sides }: Cut): Uint8ClampedArray<ArrayBuffer> {
  const { width, height, triangle, place } = drawn;
  const out = new Uint8ClampedArray(4 * width * height);
  const inside = (at: number) => {
    const p: Vec = [place[3 * at], place[3 * at + 1], place[3 * at + 2]];
    return planes.every(({ normal, offset }) => dot(normal, p) <= offset);
  };
  const isIn = new Uint8Array(width * height);
  for (let at = 0; at < triangle.length; at++) isIn[at] = triangle[at] >= 0 && inside(at) ? 1 : 0;
  for (let at = 0; at < triangle.length; at++) {
    if (triangle[at] < 0) continue;
    let colour = !planes.length ? GREY : isIn[at] ? YELLOW : sides ? VIOLET : GREY;
    let bright = brightness(drawn, at);
    const cut = (n: number) => isIn[n] !== isIn[at] && !isApart(drawn, at, n);
    if (neighbours(drawn, at).some(cut)) [colour, bright] = [LINE, 1];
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
  return within(ENOUGH, (work) => {
    const drawn = drawPart(mesh, view, width, height, undefined, work);
    return cuts.map((cut) => paint(drawn, cut));
  });
}

// Two meshes of one part, seen from the same side.
interface Pair {
  before: Drawn;
  after: Drawn;
}

function pairFrame(before: Float32Array, after: Float32Array, view: View): Box {
  const [a, b] = [frame(before, view), frame(after, view)];
  return [Math.min(a[0], b[0]), Math.max(a[1], b[1]), Math.min(a[2], b[2]), Math.max(a[3], b[3])];
}

function drawPair(
  before: Float32Array,
  after: Float32Array,
  view: View,
  width: number,
  height: number,
  work: Work,
): Pair {
  const box = pairFrame(before, after, view);
  const first = drawPart(before, view, width, height, box, work);
  return { before: first, after: drawPart(after, view, width, height, box, work, first) };
}

// The edges of what only `one` of the two has and the other one hides: without them, of a
// body with a larger one in its place nothing would be seen.
function hiddenEdges(one: Drawn, other: Drawn, shares: Uint8Array): number[] {
  const { width, triangle, depth, light } = one;
  const isHidden = (at: number) =>
    triangle[at] >= 0 && !shares[at] && other.triangle[at] >= 0 && other.depth[at] > depth[at];
  const edges = [];
  for (let at = 0; at < triangle.length; at++) {
    if (!isHidden(at)) continue;
    const beside = [at - 1, at + 1, at - width, at + width];
    const ends = (n: number) =>
      !isHidden(n) || isApart(one, at, n) || Math.abs(light[n] - light[at]) > 0.15;
    // Two wide, as the page shows the picture smaller than it is.
    if (beside.some(ends)) edges.push(at, at + 1, at + width);
  }
  return edges;
}

// What is seen first there: 1 what only the new part has, -1 what only the old one
// had, 0 what both have.
function change({ before, after }: Pair, at: number): number {
  const [was, is] = [before.triangle[at] >= 0, after.triangle[at] >= 0];
  if (!was || !is) return Number(is) - Number(was);
  const nearer = after.depth[at] - before.depth[at];
  return isSame(nearer, before.facing[at], after.facing[at]) ? 0 : Math.sign(nearer);
}

// A place that changed, as a number: which cell of a grid it is in, and whether it is
// new or gone there.
const CELLS = 24;
const CELL_SIDE = CELLS + 4;

function cellOf(place: Float32Array, at: number, size: number, from: Vec, isNew: boolean): number {
  const [x, y, z] = [0, 1, 2].map((k) => 1 + Math.floor((place[3 * at + k] - from[k]) / size));
  return 2 * (x + CELL_SIDE * (y + CELL_SIDE * z)) + Number(isNew);
}

// How many pixels are seen of each cell that changed.
type Seen = Map<number, number>;

interface Side {
  view: View;
  seen: Seen;
  count: number;
}

// The least corner and the size of what holds both parts.
function room(...meshes: Float32Array[]): [Vec, number] {
  const least: [number, number, number] = [Infinity, Infinity, Infinity];
  const most = [-Infinity, -Infinity, -Infinity];
  for (const mesh of meshes)
    for (let i = 0; i < mesh.length; i++) {
      least[i % 3] = Math.min(least[i % 3], mesh[i]);
      most[i % 3] = Math.max(most[i % 3], mesh[i]);
    }
  return [least, Math.max(...most.map((x, k) => x - least[k]))];
}

// Cells that touch are one place, by the number of its first cell.
function changedPlaces(sides: Side[]): Map<number, number> {
  const cells = new Set(sides.flatMap((s) => [...s.seen.keys()]));
  const steps = [-1, 0, 1].flatMap((x) =>
    [-1, 0, 1].flatMap((y) => [-1, 0, 1].map((z) => 2 * (x + CELL_SIDE * (y + CELL_SIDE * z)))),
  );
  const places = new Map<number, number>();
  for (const first of cells) {
    if (places.has(first)) continue;
    places.set(first, first);
    const open = [first];
    for (let cell; (cell = open.pop()) !== undefined;)
      for (const step of steps) {
        const next = cell + step;
        if (!cells.has(next) || places.has(next)) continue;
        places.set(next, first);
        open.push(next);
      }
  }
  return places;
}

// The side from which most of the change is seen, also from below, and another one
// when a place that changed is hidden there: nobody would know that something is gone.
// Large parts are looked at from only two sides, one opposite the other, so that the
// page does not stand still.
// `both`: always two, the second one from the opposite side when one would do.
function changeViews(before: Float32Array, after: Float32Array, both: boolean, work: Work): View[] {
  const views = [
    [-60, 30],
    [120, -30],
    [120, 30],
    [-60, -30],
    [30, 30],
    [210, -30],
    [210, 30],
    [30, -30],
    [-60, 50],
    [30, 50],
    [120, 50],
    [210, 50],
  ].map(([turn, height]) => viewFrom(turn, height));
  const triangles = (before.length + after.length) / 9;
  const [from, size] = room(before, after);
  const sides = views.slice(0, Math.max(2, Math.floor(1_000_000 / triangles))).map((view) => {
    const pair = drawPair(before, after, view, 80, 48, work);
    const side: Side = { view, seen: new Map(), count: 0 };
    for (let at = 0; at < pair.after.triangle.length; at++) {
      const what = change(pair, at);
      if (!what) continue;
      const { place } = what > 0 ? pair.after : pair.before;
      const cell = cellOf(place, at, size / CELLS, from, what > 0);
      side.seen.set(cell, (side.seen.get(cell) ?? 0) + 1);
      side.count += 1;
    }
    return side;
  });
  // The usual side, unless another one shows clearly more.
  const [usual, ...others] = sides;
  let best = usual;
  for (const side of others) {
    const least = best === usual ? 1.2 * usual.count : best.count;
    if (side.count > least) best = side;
  }
  const places = changedPlaces(sides);
  const byPlace = sides.map((side) => {
    const sum: Seen = new Map();
    for (const [cell, count] of side.seen) {
      const place = places.get(cell) ?? cell;
      sum.set(place, (sum.get(place) ?? 0) + count);
    }
    return sum;
  });
  const shown = byPlace[sides.indexOf(best)];
  const hidden = [...new Set(places.values())].filter((place) => {
    const most = Math.max(...byPlace.map((s) => s.get(place) ?? 0));
    return most >= 6 && (shown.get(place) ?? 0) < most / 4;
  });
  const missing = byPlace.map((s) => hidden.reduce((sum, p) => sum + (s.get(p) ?? 0), 0));
  const most = Math.max(...missing);
  if (most) return [best.view, sides[missing.indexOf(most)].view];
  const at = sides.indexOf(best);
  // As they are listed above.
  const opposite = sides[at < 8 ? at ^ 1 : at ^ 2];
  return both ? [best.view, opposite.view] : [best.view];
}

export interface Comparison {
  pictures: Uint8ClampedArray<ArrayBuffer>[];
  // Whether any of the change can be seen.
  changed: boolean;
  // Whether it has colours. Without them `changed` says nothing.
  marked: boolean;
}

function compare(
  files: [ArrayBuffer, ArrayBuffer],
  most: number,
  draw: (before: Float32Array, after: Float32Array, work: Work) => Comparison,
): Comparison | null {
  const [before, after] = files.map(readStl);
  return before && after && within(most, (work) => draw(before, after, work));
}

// The pixels of one part, each in the colour that `colour` has for it.
function paintPart(drawn: Drawn, colour: (at: number) => Colour): Uint8ClampedArray<ArrayBuffer> {
  const pixels = new Uint8ClampedArray(4 * drawn.triangle.length);
  for (let at = 0; at < drawn.triangle.length; at++) {
    if (drawn.triangle[at] < 0) continue;
    const [paint, bright] = [colour(at), brightness(drawn, at)];
    for (let k = 0; k < 3; k++) pixels[4 * at + k] = paint[k] * bright;
    pixels[4 * at + 3] = 255;
  }
  return pixels;
}

// The old part and the new one beside each other, from the same side and in the same scale and
// place: orange is where the new one has nothing, blue is where the old one had nothing. Two more,
// from another side, when one side does not show all that changed. Without colours when a part is
// open somewhere, or inside out: then nothing says where it has material. Null when one of the
// files is no mesh that can be drawn, or more than `most` of work.
export function besidePictures(
  beforeFile: ArrayBuffer,
  afterFile: ArrayBuffer,
  width: number,
  height: number,
  most = ENOUGH,
): Comparison | null {
  return compare([beforeFile, afterFile], most, (before, after, work) => {
    let changed = false;
    const closed = isClosed(before) && isClosed(after);
    const pairs = changeViews(before, after, false, work).map((view) => {
      const pair = drawPair(before, after, view, width, height, work);
      if (!closed) return { pair, again: pair.before, sound: false };
      const box = pairFrame(before, after, view);
      const again = drawPart(before, view, width, height, box, work, pair.after);
      const sound = !isInsideOut(before, again, view) && !isInsideOut(after, pair.after, view);
      return { pair, again, sound };
    });
    const marked = pairs.every(({ sound }) => sound);
    const pictures = pairs.flatMap(({ pair, again }) => {
      if (!marked) return [pair.before, pair.after].map((drawn) => paintPart(drawn, () => GREY));
      const mark = (other: Drawn, colour: Colour) => (at: number) => {
        if (isThereToo(other, at)) return GREY;
        changed = true;
        return colour;
      };
      // Each is alone in its picture, so what counts is not which of the two is in front.
      return [
        paintPart(pair.before, mark(pair.after, ORANGE)),
        paintPart(pair.after, mark(again, BLUE)),
      ];
    });
    return { pictures, changed, marked };
  });
}

// The part before and after, laid over each other: blue is new, orange is gone. From two
// sides, and with the edges of what is hidden. It compares only what is seen, so a part may be
// open. Null as above.
export function comparePicture(
  beforeFile: ArrayBuffer,
  afterFile: ArrayBuffer,
  width: number,
  height: number,
): Comparison | null {
  return compare([beforeFile, afterFile], ENOUGH, (before, after, work) => {
    let changed = false;
    const pictures = changeViews(before, after, true, work).map((view) => {
      const pair = drawPair(before, after, view, width, height, work);
      const pixels = new Uint8ClampedArray(4 * width * height);
      for (let at = 0; at < width * height; at++) {
        if (pair.before.triangle[at] < 0 && pair.after.triangle[at] < 0) continue;
        const what = change(pair, at);
        changed ||= what !== 0;
        const colour = what > 0 ? BLUE : what < 0 ? ORANGE : GREY;
        const bright = brightness(what < 0 ? pair.before : pair.after, at);
        for (let k = 0; k < 3; k++) pixels[4 * at + k] = colour[k] * bright;
        pixels[4 * at + 3] = 255;
      }
      const [box, { before: was, after: is }] = [pairFrame(before, after, view), pair];
      const again = drawPart(before, view, width, height, box, work, is);
      for (const [colour, edges] of [
        [ORANGE, hiddenEdges(was, is, is.shares)],
        [BLUE, hiddenEdges(is, was, again.shares)],
      ] as const) {
        changed ||= edges.length > 0;
        for (const at of edges) pixels.set(colour, 4 * at);
      }
      return pixels;
    });
    return { pictures, changed, marked: true };
  });
}

// The triangles of a box between two corners.
function boxOf(a: Vec, b: Vec): number[] {
  const corner = (i: number) => [0, 1, 2].map((k) => ((i >> k) & 1 ? b[k] : a[k]));
  const sides = ["0462", "1375", "0154", "2673", "0231", "4576"];
  return sides.flatMap((side) => {
    const [p, q, r, s] = [...side].map((c) => corner(Number(c)));
    return [p, q, r, p, r, s].flat();
  });
}

const PLATE: Colour = [84, 92, 110];

// For somebody who has no part here yet: a made-up part, the same part on a plate, and there
// with something new on it. All from one side and in one scale.
export function firstPictures(
  width: number,
  height: number,
): Uint8ClampedArray<ArrayBuffer>[] | null {
  const plate = boxOf([-42, -34, -2], [42, 34, 0]);
  const part = [
    ...boxOf([-24, -14, 0], [24, 14, 6]),
    ...boxOf([-24, -14, 6], [-18, 14, 26]),
    ...boxOf([-18, -3, 6], [-8, 3, 16]),
  ];
  const added = boxOf([12, -14, 6], [18, 14, 20]);
  const view = viewFrom(-60, 30);
  const box = frame(new Float32Array([...plate, ...part]), view);
  return within(ENOUGH, (work) =>
    [
      [[], part, []],
      [plate, part, []],
      [plate, part, added],
    ].map((bodies) => {
      const drawn = drawPart(new Float32Array(bodies.flat()), view, width, height, box, work);
      const [first, second] = [bodies[0].length / 9, (bodies[0].length + part.length) / 9];
      return paintPart(drawn, (at) => {
        const t = drawn.triangle[at];
        return t < first ? PLATE : t < second ? GREY : BLUE;
      });
    }),
  );
}
