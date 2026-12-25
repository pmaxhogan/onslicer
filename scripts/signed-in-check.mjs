// What only a real sign-in can show, in one sitting: starts the built engine on
// an empty data folder, asks the person at the keyboard for a few clicks in
// Onshape, and checks what the engine makes of them. Writes nothing to Onshape.
//
//   ONSLICER_CLI=<onslicer-cli> ONSLICER_TEMPLATE=<any .3mf saved by the slicer> \
//   ONSLICER_SCRATCH=<json with documentId, workspaceId> node scripts/signed-in-check.mjs
//
// The scratch document needs the tabs Box (one part, a list input "Size" with
// the options Small, the default, and Large), Bodies (several parts) and Asm
// (an assembly of parts of both, some in a subassembly), and maybe Derived (one
// part, derived from the small one in Box). The record holds real ids: keep it
// out of the repo.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, request } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline/promises";
import { setTimeout as sleep } from "node:timers/promises";

const need = (name) => {
  const value = process.env[name];
  if (!value) throw new Error(`set ${name}`);
  return value;
};
const template = need("ONSLICER_TEMPLATE");
const scratch = JSON.parse(readFileSync(need("ONSLICER_SCRATCH"), "utf8"));
need("ONSLICER_CLI");

const dir = mkdtempSync(join(tmpdir(), "onslicer-signed-in-"));
const library = join(dir, "library");
const recordFile = process.env.ONSLICER_RECORD ?? join(dir, "record.json");
mkdirSync(join(dir, "data"));
mkdirSync(library);
writeFileSync(join(dir, "data/settings.json"), JSON.stringify({ projects: { library } }));

// The menu item's address: notes how the browser asks, for the record only, and
// passes it on to the engine.
const MENU_PORT = 47631;
const ENGINE_MENU_PORT = 47632;
const asked = [];
const wanted = ["referer", "origin", "sec-fetch-site", "sec-fetch-dest", "sec-fetch-user"];
const relay = (req, res) => {
  asked.push(Object.fromEntries(wanted.map((h) => [h, req.headers[h] ?? null])));
  const headers = { ...req.headers, host: `localhost:${ENGINE_MENU_PORT}` };
  const options = { host: "127.0.0.1", port: ENGINE_MENU_PORT, path: req.url, headers };
  const on = request(options, (answer) => {
    res.writeHead(answer.statusCode, answer.headers);
    answer.pipe(res);
  });
  on.on("error", () => res.writeHead(502).end("The engine does not answer."));
  on.end();
};
const relays = ["127.0.0.1", "::1"].map((ip) => {
  const server = createServer(relay).listen(MENU_PORT, ip);
  server.on("error", (e) => console.log(`The menu item cannot reach this script: ${e.message}`));
  return server;
});

const token = randomBytes(32).toString("hex");
const engine = spawn(
  process.env.ONSLICER_BIN ?? "src-tauri/target/debug/onslicer",
  ["serve", "--port", "0", "--data-dir", join(dir, "data")],
  {
    stdio: ["pipe", "pipe", "inherit"],
    env: { ...process.env, ONSLICER_SEND_PORT: String(ENGINE_MENU_PORT) },
  },
);
engine.stdin.write(`${token}\n`);
const { port } = await new Promise((resolve, reject) => {
  let out = "";
  engine.stdout.on("data", (chunk) => {
    out += chunk;
    if (out.includes("\n")) resolve(JSON.parse(out));
  });
  engine.on("error", reject);
  engine.on("exit", (code) => reject(new Error(`the engine ended with code ${code}`)));
});
const base = `http://127.0.0.1:${port}`;

async function call(command, args = {}) {
  const res = await fetch(`${base}/api/call/${command}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: JSON.stringify(args),
  });
  const body = await res.json();
  if (!res.ok) throw new Error(body.error ?? `code ${res.status}`);
  return body;
}

const keyboard = createInterface({ input: process.stdin, output: process.stdout });
const ask = (text) => keyboard.question(`\n>> ${text}\n   Enter when done: `);
const yes = async (text) => /^y/i.test(await keyboard.question(`\n>> ${text} (y/n): `));

const record = [];
async function step(name, run) {
  const before = (await call("get_call_stats")).session;
  const start = Date.now();
  const entry = { name, ok: true, notes: {} };
  try {
    await run(entry.notes, (what, ok) => {
      if (!ok) throw new Error(what);
    });
  } catch (e) {
    entry.ok = false;
    entry.error = String(e.message ?? e);
  }
  entry.seconds = (Date.now() - start) / 1000;
  entry.calls = (await call("get_call_stats")).session - before;
  record.push(entry);
  writeFileSync(recordFile, JSON.stringify(record, null, 2));
  console.log(
    `${entry.ok ? "ok  " : "FAIL"} ${name} (${entry.calls} calls)${entry.error ? `: ${entry.error}` : ""}`,
  );
  return entry.ok;
}

// The corners of a binary STL.
function box(file) {
  const bytes = readFileSync(file);
  const min = [Infinity, Infinity, Infinity];
  const max = [-Infinity, -Infinity, -Infinity];
  for (let at = 84; at + 50 <= bytes.length; at += 50) {
    for (let i = 0; i < 9; i++) {
      const x = bytes.readFloatLE(at + 12 + 4 * i);
      min[i % 3] = Math.min(min[i % 3], x);
      max[i % 3] = Math.max(max[i % 3], x);
    }
  }
  return { min, max };
}
const near = (a, b) => a.every((x, i) => Math.abs(x - b[i]) < 0.001);

let doc;
let tabs;
const paths = {};

async function send(tabName, picks, name) {
  const el = tabs.find((t) => t.name === tabName);
  if (!el) throw new Error(`no tab ${tabName}`);
  return sendTab(el, picks, name);
}

async function sendTab(el, picks, name) {
  const configuration = picks
    ? await call("encode_configuration", { doc, el, picks })
    : { value: "", label: "" };
  const listed = await call("get_configured_parts", {
    doc,
    el,
    configuration: configuration.value,
  });
  const picked = listed.items;
  const to = paths[name]
    ? { kind: "existing", path: paths[name] }
    : { kind: "new", name, template };
  const sent = await call("send_to_project", { doc, el, configuration, picked, to });
  if (sent.outcome.kind !== "done") throw new Error(JSON.stringify(sent.outcome));
  if (sent.failed.length) throw new Error(sent.failed.join("; "));
  paths[name] = sent.path;
  return { configuration, listed: listed.items, sent };
}

const project = async (name) =>
  (await call("list_projects")).projects.find((p) => p.path === paths[name]);
const meshes = async (name) =>
  (await project(name)).links.map((l) => ({
    part: l.source.part_name,
    configuration: l.source.configuration,
    state: l.state,
    ...box(join(dirname(paths[name]), l.meshFile)),
  }));

// The two boxes, by configuration: the order in the project says nothing.
async function boxes() {
  const all = await meshes("box");
  const of = (size) => all.filter((m) => m.configuration === `Size=${size}`);
  const [small, large] = [of("Small"), of("Large")];
  if (all.length !== 2 || small.length !== 1 || large.length !== 1)
    throw new Error(`not one box of each size: ${all.map((m) => m.configuration)}`);
  return { small: small[0], large: large[0] };
}

async function changed() {
  // Onshape saves an edit within a few seconds.
  await sleep(4000);
  const view = await call("check_projects");
  const { error } = await call("get_check_status");
  const waiting = view.projects.flatMap((p) =>
    p.links
      .filter((l) => l.state === "updateAvailable")
      .map((l) => `${p.name}/${l.source.part_name} ${l.source.configuration}`),
  );
  const states = view.projects.flatMap((p) =>
    p.links.map((l) => `${p.name}/${l.source.part_name}: ${l.state}`),
  );
  return { waiting, states, problems: error ? [error] : [] };
}

try {
  console.log(`\nOpen this in Chrome and leave it open:\n${base}/?embedded=1#token=${token}`);
  console.log("If a banner about a browser check comes up there, follow it.");
  await ask("In its Settings, sign in to Onshape (email + password, or browser session) and save");

  const signedIn = await step("sign-in, and the list of documents", async (notes, check) => {
    const { mode } = await call("get_auth_settings");
    notes.mode = mode;
    check("API keys are in use", mode !== "apiKey");
    const { items } = await call("get_docs", { refresh: "full" });
    const listed = items.find((d) => d.id === scratch.documentId);
    check("the scratch document is not in the list", listed);
    doc = await call("find_doc", { id: scratch.documentId });
    check("one document alone looks different", doc.workspaceId === listed.workspaceId);
    check("another workspace", doc.workspaceId === scratch.workspaceId);
    tabs = (await call("get_elements", { doc, refresh: "normal" })).items;
    notes.tabs = tabs.map((t) => t.name);
  });
  if (!signedIn) throw new Error("nothing else can work without this");

  await step("export: one part, nothing chosen, so the defaults", async (notes, check) => {
    const { sent } = await send("Box", null, "box");
    notes.sent = sent;
    notes.meshes = await meshes("box");
    check("the defaults are not named", /Size=\w+/.test(notes.meshes[0].configuration));
  });
  await step("export: the same part in another configuration", async (notes, check) => {
    const { configuration } = await send("Box", { Size: "Large" }, "box");
    notes.configuration = configuration;
    notes.boxes = await boxes();
    check("both have the same size", !near(notes.boxes.small.max, notes.boxes.large.max));
  });
  await step("export: several parts of one tab", async (notes, check) => {
    const { listed } = await send("Bodies", null, "bodies");
    notes.meshes = await meshes("bodies");
    check("not every part arrived", notes.meshes.length === listed.length);
  });
  await step("export: an assembly", async (notes) => {
    const { listed, sent } = await send("Asm", null, "assembly");
    notes.listed = listed;
    notes.sent = sent;
    notes.meshes = await meshes("assembly");
  });
  await step("nothing changed: no update, and few calls", async (notes, check) => {
    Object.assign(notes, await changed());
    check(`updates: ${notes.waiting}`, notes.waiting.length === 0);
    check(notes.problems.join("; "), notes.problems.length === 0);
  });

  await ask('Scratch document, tab "Box": make the option Small 3 mm taller');
  await step("one edit: exactly the changed part, at the same origin", async (notes, check) => {
    const before = await boxes();
    Object.assign(notes, await changed());
    const inBox = notes.waiting.filter((w) => w.startsWith("box/"));
    check(
      `not only the small box: ${inBox}`,
      inBox.length === 1 && inBox[0].endsWith("Size=Small"),
    );
    check("an update for another tab", !notes.waiting.some((w) => w.startsWith("bodies/")));
    notes.update = await call("update_project", { path: paths.box, answers: {} });
    check(JSON.stringify(notes.update.outcome), notes.update.outcome.kind === "done");
    const after = await boxes();
    notes.before = before;
    notes.after = after;
    check("the origin moved", near(before.small.min, after.small.min));
    check("x or y changed", near(before.small.max.slice(0, 2), after.small.max.slice(0, 2)));
    check("not taller", after.small.max[2] > before.small.max[2]);
    check("the large box changed", near(before.large.max, after.large.max));
  });
  await ask('Tab "Bodies": rename one part (right-click it in the list of parts)');
  await step("a new name is no update", async (notes, check) => {
    Object.assign(notes, await changed());
    check(`updates: ${notes.waiting}`, !notes.waiting.some((w) => w.startsWith("bodies/")));
    check(notes.problems.join("; "), notes.problems.length === 0);
  });
  await ask('Tab "Bodies": delete the last part in the list (right-click it, Delete part)');
  await step("a deleted part is said to be missing", async (notes, check) => {
    Object.assign(notes, await changed());
    const missing = notes.states.filter((s) => /^bodies\/.*: sourceMissing$/.test(s));
    check(`missing in "bodies": ${missing.length}, not 1`, missing.length === 1);
  });
  await ask('Take the last three changes back (Undo in "Bodies" and "Box")');
  await step("taken back: the parts are found again", async (notes, check) => {
    Object.assign(notes, await changed());
    const lost = notes.states.filter((s) => !/current|updateAvailable/.test(s));
    check(lost.join("; "), lost.length === 0);
  });

  // The engine goes by the state of the part's own tab. If Onshape keeps that
  // when only the source changes, such a change would be missed.
  if (tabs.some((t) => t.name === "Derived")) {
    await send("Derived", null, "derived");
    await ask('Tab "Box": make the option Small 2 mm taller. Do not open the tab "Derived"');
    await step("a part derived from another tab follows its source", async (notes, check) => {
      Object.assign(notes, await changed());
      const inDerived = notes.waiting.filter((w) => w.startsWith("derived/"));
      check("the change was missed", inDerived.length === 1);
    });
  }

  const link = await keyboard.question(
    "\n>> Paste the link of a tab with number inputs in a real document. It is only read.\n   Link, or nothing to skip: ",
  );
  if (link.trim()) {
    await step("a real document: other kinds of inputs, and more parts", async (notes, check) => {
      const pick = await call("read_link", { text: link });
      doc = await call("find_doc", { id: pick.documentId });
      tabs = (await call("get_elements", { doc, refresh: "normal" })).items;
      const el = tabs.find((t) => t.id === pick.elementId);
      check("the tab is not in the list", el);
      notes.inputs = await call("get_inputs", { doc, el });
      check(`inputs not understood: ${notes.inputs.unknown}`, !notes.inputs.unknown.length);
      notes.configuration = await call("encode_configuration", { doc, el, picks: {} });
      const start = Date.now();
      const { listed } = await sendTab(el, {}, "real");
      notes.parts = listed.length;
      notes.sendSeconds = (Date.now() - start) / 1000;
      notes.sizes = (await meshes("real")).map(({ min, max }) => ({ min, max }));
    });
  }

  const menu = [
    ['the tab "Box" at the bottom, with Size set to Large', "Box, configuration Large"],
    ['a part in the list of parts of "Bodies"', "Bodies, only that part checked"],
    ['a part instance in the tree of "Asm"', "Asm, only that part checked"],
    ["a part inside the subassembly there", "Asm, only that part checked"],
  ];
  for (const [where, shows] of menu) {
    await ask(`Onshape: right-click ${where} > Send to Onslicer. Then look at the onslicer page`);
    await step(`menu item: ${where}`, async (notes, check) => {
      notes.headers = asked.splice(0);
      check("the page showed something else", await yes(`Is the send screen open for ${shows}?`));
    });
    console.log("   Close the send screen now: the next one opens only after that.");
  }
} catch (e) {
  console.log(`stopped: ${e.message}`);
} finally {
  const failed = record.filter((r) => !r.ok).length;
  console.log(`\n${record.length - failed} ok, ${failed} failed. Record: ${recordFile}`);
  // The engine keeps the sign-in of this folder apart from the installed app's.
  const none = { username: "", password: "", session: "", accessKey: "", secretKey: "" };
  await call("save_auth_settings", { input: { mode: "session", ...none } }).then(
    () => console.log("The sign-in of this run was deleted."),
    (e) => console.log(`The sign-in of this run is still in the credential store: ${e.message}`),
  );
  keyboard.close();
  for (const server of relays) {
    server.close();
    server.closeAllConnections();
  }
  engine.removeAllListeners("exit");
  engine.stdin.end();
}
