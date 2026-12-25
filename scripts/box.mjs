import { createHash } from "node:crypto";

// A box as a binary STL, and the fingerprint mesh.rs gives it.
export function box([x, y, z], dx) {
  const corners = [0, x].flatMap((a) => [0, y].flatMap((b) => [0, z].map((c) => [a + dx, b, c])));
  const sides = [
    [0, 1, 3, 2],
    [4, 6, 7, 5],
    [0, 4, 5, 1],
    [2, 3, 7, 6],
    [0, 2, 6, 4],
    [1, 5, 7, 3],
  ];
  const triangles = sides
    .flatMap(([a, b, c, d]) => [
      [a, b, c],
      [a, c, d],
    ])
    .map((t) => Buffer.from(new Float32Array(t.flatMap((i) => corners[i])).buffer));
  const turned = triangles.map(
    (t) =>
      [0, 12, 24]
        .map((at) => Buffer.concat([t.subarray(at), t.subarray(0, at)]))
        .sort(Buffer.compare)[0],
  );
  const count = Buffer.alloc(4);
  count.writeUInt32LE(triangles.length);
  const rows = triangles.flatMap((t) => [Buffer.alloc(12), t, Buffer.alloc(2)]);
  return {
    stl: Buffer.concat([Buffer.alloc(80), count, ...rows]),
    cad: createHash("sha256")
      .update(Buffer.concat(turned.sort(Buffer.compare)))
      .digest("hex")
      .slice(0, 32),
  };
}
