#!/usr/bin/env node
// The real engine with a made-up Onshape document, without a sign-in or any
// call to Onshape. Start it wherever the engine is started; it takes the same
// arguments, token and stdin, and prints the same line:
//
//   ONSLICER_REAL_ENGINE=<engine> ONSLICER_CLI=<onslicer-cli> scripts/stand-in-engine.mjs serve --port 0
//
// The document "sample box" has one tab, "parts", with the parts "lid" and
// "pin". Everything is kept in ONSLICER_STAND_IN (default: a folder
// "onslicer-stand-in" for temporary files), projects in its "library". A
// --data-dir is ignored, so the real one is never touched.
//
// To change the part in "Onshape", write a number from 1 to 59 into <that
// folder>/version, higher every time, as Onshape never goes back either:
//   1, 4, 7, ...  the lid as it is at the start, 5 mm tall
//   2, 5, 8, ...  0.5 mm taller
//   3, 6, 9, ...  as at the start, but moved 12 mm as a whole
// The engine's next check finds it: within a minute, or with Refresh in the
// Projects view. GET /api/host/status is what the engine says of its checks.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const dir = process.env.ONSLICER_STAND_IN ?? join(tmpdir(), "onslicer-stand-in");
const data = join(dir, "data");
const versionFile = join(dir, "version");
mkdirSync(join(dir, "library"), { recursive: true });
mkdirSync(data, { recursive: true });
if (!existsSync(join(data, "settings.json")))
  writeFileSync(
    join(data, "settings.json"),
    JSON.stringify({ projects: { library: join(dir, "library") } }),
  );

// ---------- the document, as the engine caches it ----------

const sha256 = (what) => createHash("sha256").update(what).digest("hex");

// Has to be what source.rs makes of an export, or the engine asks Onshape.
const PARAMS =
  '{"angleTolerance":0.0872665,"chordTolerance":0.00006,"grouping":true,"minFacetWidth":0.0000254,' +
  '"mode":"binary","scale":1,"units":"millimeter"}';
const ROUTE = "partstudio-stl/2";
const requestKey = (part) => {
  const geometry = JSON.stringify(["doc1", "w", "", "e1", part, ""]);
  return `rk_${sha256(`[${geometry},"${ROUTE}","single_part",${PARAMS}]`).slice(0, 32)}`;
};

// A box as a binary STL, and the fingerprint mesh.rs gives it.
function box([x, y, z], dx) {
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
    cad: sha256(Buffer.concat(turned.sort(Buffer.compare))).slice(0, 32),
  };
}

function put(name, content) {
  const file = join(data, "cache", name);
  mkdirSync(dirname(file), { recursive: true });
  // The engine may be reading it.
  writeFileSync(`${file}.new`, Buffer.isBuffer(content) ? content : JSON.stringify(content));
  renameSync(`${file}.new`, file);
}

let shown = 0;
let doc;

function seed() {
  const version = existsSync(versionFile) ? Number(readFileSync(versionFile, "utf8")) || 1 : 1;
  if (version === shown) return;
  shown = version;
  const shape = version % 3;
  const second = String(version).padStart(2, "0");
  const modifiedAt = `2026-12-01T00:00:${second}Z`;
  const fetchedAt = `2026-12-01T00:01:${second}.000Z`;
  const tab = `t${version}`;
  const sig = `e:${tab}`;
  const sig16 = sha256(sig).slice(0, 16);
  const parts = [
    { id: "JHD", name: "lid", size: [30, 20, shape === 2 ? 5.5 : 5], dx: shape === 0 ? 12 : 0 },
    { id: "JFD", name: "pin", size: [5, 5, 12], dx: 0 },
  ];
  const listed = {
    fetchedAt,
    withThumbs: true,
    items: parts.map((p) => ({ partId: p.id, name: p.name, bodyType: "solid" })),
  };
  doc = { id: "doc1", name: "sample box", modifiedAt, workspaceId: "ws1", thumbHref: null };
  put("elements/doc1.json", {
    fetchedAt,
    docModifiedAt: modifiedAt,
    withThumbs: true,
    withFolders: true,
    items: [
      {
        id: "e1",
        name: "parts",
        elementType: "PARTSTUDIO",
        microversionId: tab,
        printable: true,
      },
    ],
    tree: [{ kind: "tab", id: "e1" }],
  });
  put("parts/doc1-e1.json", listed);
  put("configs/doc1-e1.json", { microversion: tab, inputs: { items: [], unknown: [] } });
  put("pinned/state/doc1.json", {
    modifiedAt,
    workspaceId: "ws1",
    readAt: fetchedAt,
    mid: `mid${version}`,
    tabs: { e1: tab },
  });
  for (const { id, name, size, dx } of parts) {
    const { stl, cad } = box(size, dx);
    const key = requestKey(id);
    put(`pinned/${key}/${sig16}.stl`, stl);
    put(`pinned/${key}/${sig16}.json`, {
      request_key: key,
      source: {
        kind: "part",
        document_id: "doc1",
        document_name: "sample box",
        wvm: "w",
        wvm_id: "ws1",
        element_id: "e1",
        element_name: "parts",
        element_type: "PARTSTUDIO",
        part_id: id,
        part_name: name,
      },
      route: { id: ROUTE, scope: "single_part", pin: "m", params: JSON.parse(PARAMS) },
      sig,
      sig16,
      mid: `mid${version}`,
      exported_at: fetchedAt,
      bytes: stl.length,
      stl_header: "",
      fp: {
        algo: "tri-set/1",
        cad,
        tris: 12,
        volume: size[0] * size[1] * size[2],
        area: 1,
        bbox_min: [dx, 0, 0],
        bbox_max: [size[0] + dx, size[1], size[2]],
      },
    });
  }
  // Last: it is what makes the engine look at the rest.
  put("docs.json", { fetchedAt, items: [doc] });
}
seed();
setInterval(seed, 500);

// ---------- the engine, and what it would ask Onshape for ----------

const engine = spawn(
  process.env.ONSLICER_REAL_ENGINE ?? join(root, "src-tauri/target/debug/onslicer"),
  ["serve", "--port", "0", "--data-dir", data],
  { stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, ONSLICER_MADE_UP: "1" } },
);
engine.on("exit", (code) => process.exit(code ?? 1));
engine.on("error", (e) => {
  console.error(`cannot start the engine: ${e.message}`);
  process.exit(1);
});

let input = "";
process.stdin.on("data", (chunk) => {
  input += chunk;
  engine.stdin.write(chunk);
});
process.stdin.on("end", () => engine.stdin.end());

const json = (body) => ({ status: 200, body: JSON.stringify(body) });

const stoodIn = {
  get_auth_settings: async (ask) => ({
    ...json({ ...JSON.parse((await ask()).body), mode: "session", hasSession: true }),
  }),
  save_auth_settings: () => ({
    status: 422,
    body: JSON.stringify({ error: "There is no sign-in with made-up documents" }),
  }),
  get_elements: (ask, args) => ask("get_elements", { ...args, refresh: "none" }),
  get_parts: (ask, args) => ask("get_parts", { ...args, refresh: false }),
};

let started = "";
engine.stdout.on("data", (chunk) => {
  if (started.includes("\n")) return;
  started += chunk;
  if (!started.includes("\n")) return;
  const hello = JSON.parse(started);
  const real = `http://127.0.0.1:${hello.port}`;

  const server = createServer((request, response) => {
    void (async () => {
      const chunks = [];
      for await (const part of request) chunks.push(part);
      let body = Buffer.concat(chunks);
      const { authorization, "content-type": type } = request.headers;
      const headers = {
        ...(authorization && { authorization }),
        ...(type && { "content-type": type }),
      };
      const pass = async (path, content) => {
        const answer = await fetch(real + path, {
          method: request.method,
          headers,
          body: request.method === "POST" ? content : undefined,
        });
        return {
          status: answer.status,
          headers: Object.fromEntries(
            ["content-type", "content-security-policy", "cache-control"]
              .filter((name) => answer.headers.has(name))
              .map((name) => [name, answer.headers.get(name)]),
          ),
          body: Buffer.from(await answer.arrayBuffer()),
        };
      };
      seed();
      const command = /^\/api\/call\/(\w+)$/.exec(request.url)?.[1];
      const allowed = authorization === `Bearer ${input.split("\n")[0].trim()}`;
      const args = command ? JSON.parse(body.toString() || "{}") : {};
      if (args.doc) {
        // The page may still have the one before; the engine would ask Onshape.
        args.doc = doc;
        body = Buffer.from(JSON.stringify(args));
      }
      const own = allowed && command && stoodIn[command];
      const answer = own
        ? await own(
            (other = command, changed) =>
              pass(`/api/call/${other}`, changed ? JSON.stringify(changed) : body),
            args,
          )
        : await pass(request.url, body);
      if (command) console.error(`stand-in: ${command} -> ${answer.status}`);
      response.writeHead(answer.status, answer.headers ?? { "content-type": "application/json" });
      response.end(answer.body);
    })().catch((e) => {
      response.writeHead(502).end(String(e));
    });
  });
  server.listen(0, "127.0.0.1", () => {
    console.error(`stand-in: files are in ${dir}`);
    console.log(JSON.stringify({ ...hello, port: server.address().port }));
  });
});
