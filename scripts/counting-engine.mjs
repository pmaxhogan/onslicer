#!/usr/bin/env node
// The real engine on a made-up Onshape server on this computer, to see what it
// asks for and how often. Start it wherever the engine is started; it takes the
// same token and stdin, and prints the same line:
//
//   ONSLICER_REAL_ENGINE=<engine> ONSLICER_CLI=<onslicer-cli> scripts/counting-engine.mjs serve --port 0
//
// The engine has to be a debug build (npx tauri build --debug --no-bundle): a
// release build only ever asks Onshape itself. Nothing goes to Onshape here.
//
// Each request is a line in <folder>/requests.log, with the UTC time. <folder>
// is ONSLICER_COUNTING (default: "onslicer-counting" for temporary files). Its
// projects are in "library". A --data-dir is ignored.
//
// Two documents, "sample box" and "other box", each with a tab "parts" with
// the part "lid"; all of them have a picture. To change one, write a higher
// number, up to 59, into <folder>/version-doc1 or <folder>/version-doc2: the lid
// gets 0.5 mm taller with each. Settings, all optional:
//   ONSLICER_COUNTING_PARTS=50    a tab has 49 more parts, each with a picture
//   ONSLICER_COUNTING_DOCS=40     that many documents
//   ONSLICER_COUNTING_DELAY=1000  each picture takes that many ms
//   ONSLICER_COUNTING_KEYS=1      made-up API keys, else a made-up session
// The made-up sign-in is only in memory. While there is a file <folder>/used-up,
// each address with its text in it ("/thumbnails/", or "/" for all) is answered with 402,
// as when the plan's calls are used up.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { box } from "./box.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const dir = process.env.ONSLICER_COUNTING ?? join(tmpdir(), "onslicer-counting");
const data = join(dir, "data");
const library = join(dir, "library");
mkdirSync(library, { recursive: true });
mkdirSync(data, { recursive: true });
if (!existsSync(join(data, "settings.json")))
  writeFileSync(join(data, "settings.json"), JSON.stringify({ projects: { library } }));

// ---------- Onshape ----------

const names = { doc1: "sample box", doc2: "other box" };
for (let i = 3; i <= Number(process.env.ONSLICER_COUNTING_DOCS); i++) names[`doc${i}`] = `box ${i}`;
const version = (id) => {
  const file = join(dir, `version-${id}`);
  return existsSync(file) ? Number(readFileSync(file, "utf8")) || 1 : 1;
};
const document = (id) => ({
  id,
  name: names[id],
  modifiedAt: `2026-12-01T00:00:${String(version(id)).padStart(2, "0")}.000+00:00`,
  defaultWorkspace: { id: "ws1" },
  thumbnail: thumbnail(id, "document"),
});

// The smallest PNG there is: one pixel. The page makes it larger.
const picture = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
  "base64",
);
// As at Onshape, a full address that changes with the picture.
const thumbnail = (id, part) => {
  const hash = createHash("sha256")
    .update(`${id} ${part} ${version(id)}`)
    .digest("hex");
  const base = `http://127.0.0.1:${onshape.address().port}`;
  return { sizes: [{ size: "300x170", href: `${base}/api/thumbnails/${hash}/s/300x170` }] };
};
const count = Number(process.env.ONSLICER_COUNTING_PARTS) || 1;
const parts = (id) =>
  Array.from({ length: count }, (_, i) => {
    const [partId, name] = i ? [`P${i + 1}`, `part ${i + 1}`] : ["JHD", "lid"];
    return {
      partId,
      name,
      bodyType: "solid",
      configurationId: "",
      thumbnailInfo: thumbnail(id, partId),
    };
  });

const usedUp = (path) => {
  const file = join(dir, "used-up");
  return existsSync(file) && path.includes(readFileSync(file, "utf8").trim());
};

function answer(path) {
  if (path === "/api/v6/documents") {
    const items = Object.keys(names).map(document);
    return { items: items.sort((a, b) => b.modifiedAt.localeCompare(a.modifiedAt)) };
  }
  if (path.includes("/thumbnails/")) return picture;
  const id = Object.keys(names).find((n) => path.split("/").includes(n));
  if (!id) return null;
  if (path.endsWith(`/documents/${id}`)) return document(id);
  if (path.includes("/parts/")) return parts(id);
  switch (path.split("/").at(-1)) {
    case "currentmicroversion":
      return { microversion: `mid${version(id)}` };
    case "elements": {
      const tab = { id: "e1", name: "parts", elementType: "PARTSTUDIO", type: "Part Studio" };
      return [{ ...tab, microversionId: `t${version(id)}`, thumbnailInfo: thumbnail(id, "tab") }];
    }
    case "contents":
      return { folders: { groups: [] } };
    case "configuration":
      return { configurationParameters: [], currentConfiguration: [] };
    case "stl":
      return box([30, 20, 4.5 + version(id) / 2], 0).stl;
  }
  return null;
}

const slow = Number(process.env.ONSLICER_COUNTING_DELAY) || 0;
const onshape = createServer(async (request, response) => {
  const path = new URL(request.url, "http://localhost").pathname;
  const refused = usedUp(path);
  const body = refused ? null : answer(path);
  const status = refused ? 402 : body === null ? 404 : 200;
  const line = `${new Date().toISOString()} ${request.method} ${path} ${status}\n`;
  appendFileSync(join(dir, "requests.log"), line);
  if (path.includes("/thumbnails/")) await new Promise((done) => setTimeout(done, slow));
  const raw = Buffer.isBuffer(body);
  const type = raw ? "application/octet-stream" : "application/json";
  response.writeHead(status, { "content-type": type });
  response.end(raw ? body : JSON.stringify(body ?? { message: "not made up" }));
});
await new Promise((ready) => onshape.listen(0, "127.0.0.1", ready));

// ---------- the engine ----------

const engine = spawn(
  process.env.ONSLICER_REAL_ENGINE ?? join(root, "src-tauri/target/debug/onslicer"),
  ["serve", "--port", "0", "--data-dir", data],
  {
    stdio: ["pipe", "pipe", "inherit"],
    env: { ...process.env, ONSLICER_FAKE_ONSHAPE: `http://127.0.0.1:${onshape.address().port}` },
  },
);
engine.on("exit", (code) => process.exit(code ?? 1));
engine.on("error", (e) => {
  console.error(`cannot start the engine: ${e.message}`);
  process.exit(1);
});

let port = 0;
const keys = Boolean(process.env.ONSLICER_COUNTING_KEYS);
async function signIn(secret) {
  const [key, session] = keys ? [secret, ""] : ["", secret];
  const mode = keys ? "apiKey" : "session";
  const input = { mode, username: "", password: "", accessKey: key, secretKey: key, session };
  const answer = await fetch(`http://127.0.0.1:${port}/api/call/save_auth_settings`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${typed.split("\n")[0].trim()}`,
      "content-type": "application/json",
    },
    body: JSON.stringify({ input }),
  });
  if (!answer.ok) throw new Error(await answer.text());
}

let typed = "";
process.stdin.on("data", (chunk) => {
  typed += chunk;
  engine.stdin.write(chunk);
});
process.stdin.on("end", () => {
  signIn("")
    .catch((e) => console.error(`the made-up sign-in is still stored: ${e.message}`))
    .finally(() => engine.stdin.end());
});

let started = "";
engine.stdout.on("data", (chunk) => {
  if (port) return;
  started += chunk;
  if (!started.includes("\n")) return;
  port = JSON.parse(started).port;
  signIn("on=made-up").then(
    () => {
      console.error(`counting: requests are in ${join(dir, "requests.log")}`);
      console.log(started.trim());
    },
    (e) => {
      console.error(`cannot sign in to the made-up server: ${e.message}`);
      process.exit(1);
    },
  );
});
