import { relaunch } from "@tauri-apps/plugin-process";
import { check } from "@tauri-apps/plugin-updater";
import * as api from "./api";
import { configFormHtml, picksFrom } from "./config";
import { Host, type ApplyResult } from "./host";
import { isLink, pickTarget } from "./pick";
import { FocusPoller } from "./poll";
import { problem, sendRows, sendTargets, sentText, type SendRow } from "./send";
import {
  countState,
  emptyText,
  filterProjects,
  projectHtml,
  updatable,
  usesDocument,
} from "./projects";
import { KeyedPool } from "./pool";
import {
  appliedText,
  followsChanges,
  Taken,
  updatedText,
  updateKeys,
  question,
  type Question,
} from "./updates";
import type {
  Answers,
  AddParts,
  AuthMode,
  AuthSettings,
  CheckPace,
  ConfigInputs,
  Configuration,
  Doc,
  DocsResult,
  Element,
  Part,
  Pending,
  Pick,
  Picks,
  LibraryView,
  ProjectSettings,
  ProjectTool,
  ProjectView,
  Refresh,
  ReloadLinked,
  SaveResult,
  SendTo,
  Sent,
  SlicerState,
} from "./types";
import {
  authConfigured,
  autoSavedSummary,
  autoSaveFailedSummary,
  buildAuthInput,
  checksRun,
  countTabs,
  elementTypeLabel,
  esc,
  exportKey,
  fileName,
  filterDocs,
  fmtDate,
  fmtWhen,
  keyUsageSummary,
  listWord,
  parseCallLimit,
  plural,
  refreshSummary,
  secretPlaceholder,
  selectedSlicer,
  slicerName,
  slicerOptionLabel,
  tabLayout,
  type TabLayout,
} from "./ui";

function $<T extends HTMLElement = HTMLElement>(selector: string): T {
  const el = document.querySelector<T>(selector);
  if (!el) throw new Error(`missing element ${selector}`);
  return el;
}

// Tauri rejects invoke() with the command's error string.
function errMsg(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

let docs: Doc[] = [];
let currentDoc: Doc | null = null;
let appVersion = "";
api
  .version()
  .then((v) => (appVersion = v))
  .catch(() => {});

// ---------- the program around the page ----------

declare global {
  interface Window {
    wx?: { postMessage(message: string): void };
    onslicerHost?: Host;
  }
}

const host = api.embedded
  ? new Host(
      (message) => {
        if (!window.wx) throw new Error("no host");
        window.wx.postMessage(message);
      },
      {
        "host.projectChanged": (now) => {
          hostProject = now;
          taken.keepOnly(now);
          void loadProjects();
        },
      },
    )
  : null;

// What the host has open, and which updates it took without having saved them.
let hostProject: { path: string | null; dirty: boolean } = { path: null, dirty: false };
const taken = new Taken();

const openInHost = (path: string): boolean => Boolean(host) && hostProject.path === path;

const SAVE_AND_CLOSE = "Save and close the project to update it.";

let updatesTold = "";

// The host shows the number where it is seen without this page.
function tellUpdates(projects: ProjectView[]): void {
  if (!host) return;
  const waiting = projects
    .map((p) => ({ path: p.path, count: countState(p, "updateAvailable") }))
    .filter((p) => p.count > 0);
  const count = waiting.reduce((n, p) => n + p.count, 0);
  const news = JSON.stringify(waiting);
  if (news === updatesTold) return;
  updatesTold = news;
  host.send("host.updatesAvailable", { count, projects: waiting }).catch(() => {});
}

// Onshape sometimes wants to see a browser before it exports. The host opens
// its page; our own window is for a host that cannot.
function showWebCheck(check: Pending["webCheck"]): void {
  $("#check-banner").hidden = !check;
  if (!check) return;
  const status = $("#check-text");
  status.textContent = "Onshape wants to check your browser before it exports.";
  const here = $<HTMLButtonElement>("#check-here");
  // A plain browser cannot pass the answer on: only a window of our own can.
  here.hidden = Boolean(window.wx);
  $("#check-start").hidden = !window.wx;
  $("#check-start").onclick = () => {
    if (!host) return;
    status.textContent = "Waiting for Onshape's check...";
    host.send("host.webCheck", check).catch((e: unknown) => {
      status.textContent = `The check was not finished: ${errMsg(e)}`;
      here.hidden = false;
    });
  };
  here.onclick = () =>
    void api.webCheckHere().catch((e: unknown) => (status.textContent = errMsg(e)));
  $("#check-cancel").onclick = () => void api.cancelWebCheck().catch(() => {});
}

// ---------- what the user points at in Onshape ----------

let webCheckShown = "";

function onPending(p: Pending): void {
  // Anything else that is news must not reset a check that is under way.
  const check = JSON.stringify(p.webCheck);
  if (check !== webCheckShown) showWebCheck(p.webCheck);
  webCheckShown = check;
  if (!p.picked) return;
  api.takePicked().catch(() => {});
  host?.send("host.focus", {}).catch(() => {});
  void openPick(p.picked);
}

async function openLink(text: string): Promise<void> {
  try {
    await openPick(await api.readLink(text));
  } catch (e) {
    toast(errMsg(e), true, 6000);
  }
}

// Opens the send screen for a pick, or as much of the way as Onshape tells.
async function openPick(pick: Pick): Promise<void> {
  // Any web page can cause a pick: it must not throw away what is typed here.
  const busy = ["#settings", "#question"]
    .map((id) => $<HTMLDialogElement>(id))
    .find((dlg) => dlg.open);
  if (busy) {
    busy.addEventListener("close", () => void openPick(pick), { once: true });
    toast("Close this first, then what you sent from Onshape opens.", false, 6000);
    return;
  }
  $<HTMLDialogElement>("#send").close();
  try {
    // As it is now, unless that uses up one of the limited calls.
    const listed = authSettings?.mode === "apiKey" && docs.find((d) => d.id === pick.documentId);
    const doc = listed || (await api.findDoc(pick.documentId));
    if (doc.workspaceId !== pick.workspaceId)
      throw new Error("That is a branch of the document. Only its main workspace can be used.");
    await openDoc(doc);
    if (currentDoc !== doc) return;
    const gen = dlgGen;
    const target = pickTarget(
      pick,
      dlgEntries.map((e) => e.el.id),
    );
    const entry = dlgEntries.find((e) => e.el.id === target.tab);
    if (!entry?.box) throw new Error("There is nothing to print in that tab.");
    entry.row.scrollIntoView({ block: "center" });
    if (!(await usePickedConfig(doc, entry, target.configuration)) || gen !== dlgGen) return;
    if (!entry.parts && !(await loadParts(entry))) return;
    const part = entry.parts?.find((p) => p.partId === target.item) ?? null;
    await openSend(entry, part);
    if (target.item && !part) toast("Onshape no longer lists that part. Choose here.", true, 6000);
  } catch (e) {
    toast(errMsg(e), true, 6000);
  }
}

// False when the user has to choose the configuration first.
async function usePickedConfig(
  doc: Doc,
  entry: Entry,
  configuration: string | null,
): Promise<boolean> {
  const { config } = entry;
  if (!config || configuration === "") return true;
  const inputs = await api.getInputs(doc, entry.el);
  if (!inputs.items.length) return true;
  if (configuration === null) {
    if (!config.open) await toggleConfig(entry, config);
    toast('Onshape does not say which configuration it is. Choose it, then "To project".');
    return false;
  }
  config.inputs = inputs;
  const picks = await api.readPicks(doc, entry.el, configuration);
  await applyConfig(entry, config, picks);
  renderConfigForm(entry, config, inputs);
  return true;
}

// ---------- sending parts to a project ----------

interface Sending {
  doc: Doc;
  el: Element;
  configuration: Configuration | null;
  rows: SendRow[];
}

let sending: Sending | null = null;
let projectTool: ProjectTool | null = null;

const OTHER_FILE = "";

function sendError(text: string | null): void {
  const box = $("#send-error");
  box.hidden = !text;
  box.textContent = text ?? "";
}

function option(value: string, text: string): HTMLOptionElement {
  return new Option(text, value);
}

function sendChecks(): HTMLInputElement[] {
  return [...document.querySelectorAll<HTMLInputElement>("#send-parts input")];
}

// Which fields apply, and what the buttons do.
function updateSendForm(): void {
  const isNew = $<HTMLSelectElement>("#send-target").value === "";
  const otherFile = $<HTMLSelectElement>("#send-template").value === OTHER_FILE;
  $("#send-name-row").hidden = !isNew;
  $("#send-template-row").hidden = !isNew;
  $("#send-file-row").hidden = !isNew || !otherFile;
  const checks = sendChecks();
  const on = checks.filter((c) => c.checked).length;
  const all = $<HTMLInputElement>("#send-all");
  all.checked = on === checks.length;
  all.indeterminate = on > 0 && on < checks.length;
  const open = $<HTMLButtonElement>("#send-open");
  const only = $<HTMLButtonElement>("#send-only");
  const verb = isNew ? "Create" : "Add";
  open.textContent = `${verb} and open`;
  only.textContent = verb;
  const blocked = on === 0 || Boolean(projectTool?.missing);
  open.disabled = only.disabled = blocked;
}

async function openSend(entry: Entry, part: Part | null): Promise<void> {
  const doc = currentDoc;
  if (!doc) return;
  const gen = dlgGen;
  // The whole list, so that a single part can still become more.
  if (!entry.parts && !(await loadParts(entry))) {
    if (gen === dlgGen) toast("Cannot list the parts of this tab", true, 6000);
    return;
  }
  try {
    [projectTool] = await Promise.all([api.getProjectTool(), loadProjects()]);
  } catch (e) {
    toast(errMsg(e), true, 6000);
    return;
  }
  if (gen !== dlgGen) return;
  const rows = sendRows(entry.parts ?? []);
  if (!rows.length) {
    toast("Nothing in this tab can be printed", true, 5000);
    return;
  }
  sending = { doc, el: entry.el, configuration: entry.config?.chosen ?? null, rows };
  const label = sending.configuration?.label;
  $("#send-title").textContent = `Send ${entry.el.name}${label ? ` (${label})` : ""} to a project`;
  $("#send-all-row").hidden = rows.length < 2;
  $("#send-parts").innerHTML = rows
    .map((r, i) => {
      const on = !part || r.parts.some((p) => p.partId === part.partId);
      const count = r.parts.length > 1 ? `${r.parts.length}x ` : "";
      const note = r.note ? ` <span class="hint">${esc(r.note)}</span>` : "";
      return `<label><input type="checkbox" value="${i}"${on ? " checked" : ""} /><span>${esc(count + r.name)}${note}</span></label>`;
    })
    .join("");
  fillSendTargets(doc);
  sendError(projectTool.missing);
  updateSendForm();
  $<HTMLDialogElement>("#send").showModal();
}

function fillSendTargets(doc: Doc): void {
  const targets = sendTargets(library?.projects ?? [], doc.id);
  const target = $<HTMLSelectElement>("#send-target");
  target.replaceChildren(option("", "New project"));
  // The open one first: that is most likely the one being worked on.
  const open = targets.filter((p) => openInHost(p.path));
  if (host?.can("host.addParts"))
    target.append(...open.map((p) => option(p.path, `Add to ${p.name} (open now)`)));
  else if (projectTool?.canAdd)
    for (const p of open) {
      const o = option(p.path, `Add to ${p.name} (save and close it first)`);
      o.disabled = true;
      target.append(o);
    }
  if (projectTool?.canAdd)
    target.append(
      ...targets.filter((p) => !openInHost(p.path)).map((p) => option(p.path, `Add to ${p.name}`)),
    );
  target.value = "";
  $<HTMLInputElement>("#send-name").value = doc.name;
  const template = $<HTMLSelectElement>("#send-template");
  template.replaceChildren();
  if (host && projectTool)
    template.append(option(projectTool.template, "What the slicer has selected now"));
  // The library lists the newest first.
  const newest = (library?.projects ?? []).filter((p) => !p.error).slice(0, 20);
  template.append(...newest.map((p) => option(p.path, `Same as ${p.name}`)));
  template.append(option(OTHER_FILE, "Another project file..."));
  template.selectedIndex = 0;
}

// The project to take the settings from, freshly written if it is the host's.
async function chosenTemplate(): Promise<string> {
  const select = $<HTMLSelectElement>("#send-template");
  if (select.value === OTHER_FILE) {
    const file = $<HTMLInputElement>("#send-file").value.trim();
    if (!file) throw new Error("Choose a project saved by the slicer to take the settings from.");
    return file;
  }
  if (host && select.value === projectTool?.template) {
    try {
      await host.send("host.saveTemplate", { path: select.value });
    } catch (e) {
      select.options[0].remove();
      updateSendForm();
      throw new Error(
        `The slicer did not hand over its settings (${errMsg(e)}). Choose another source.`,
        { cause: e },
      );
    }
  }
  return select.value;
}

// The host answered for some links, or for none at all: files of the ones it
// did not take go away again.
async function applyToOpen(
  type: "host.addParts" | "host.reloadLinked",
  payload: AddParts | ReloadLinked,
  ids: string[],
): Promise<ApplyResult[]> {
  if (!host) throw new Error("no host");
  const path = payload.projectPath;
  try {
    const results = await host.apply(type, payload as AddParts & ReloadLinked);
    const of = (ok: boolean) => results.filter((r) => r.ok === ok).map((r) => r.linkId);
    await api.finishStaged(path, of(true), of(false));
    return results;
  } catch (e) {
    await api.finishStaged(path, [], ids);
    throw e;
  }
}

async function addToOpen(sent: Sent, staged: AddParts): Promise<void> {
  const names = new Map(
    staged.parts.map((p) => [String(p.link.id), fileName(p.file).replace(/\.stl$/i, "")]),
  );
  const results = await applyToOpen("host.addParts", staged, [...names.keys()]);
  const { text, bad } = appliedText(results, names, "added");
  const rest = [
    ...sent.present.map((p) => `${p}: already there`),
    ...sent.failed.map((f) => `Not exported: ${f}`),
  ];
  toast([text, ...rest].join("\n"), bad || sent.failed.length > 0, 8000);
}

const openProject = (path: string): Promise<void> =>
  host ? host.send("host.openProject", { path }) : api.openProject(path);

async function send(thenOpen: boolean): Promise<void> {
  const s = sending;
  if (!s) return;
  const picked = sendChecks()
    .filter((c) => c.checked)
    .flatMap((c) => s.rows[Number(c.value)].parts);
  const existing = $<HTMLSelectElement>("#send-target").value;
  const buttons = [$<HTMLButtonElement>("#send-open"), $<HTMLButtonElement>("#send-only")];
  const button = buttons[thenOpen ? 0 : 1];
  sendError(null);
  buttons.forEach((b) => (b.disabled = true));
  button.innerHTML = '<span class="spin"></span>';
  try {
    const to: SendTo = existing
      ? { kind: openInHost(existing) ? "open" : "existing", path: existing }
      : {
          kind: "new",
          name: $<HTMLInputElement>("#send-name").value.trim() || s.doc.name,
          template: await chosenTemplate(),
        };
    const configuration = s.configuration ?? { value: "", label: "" };
    const sent = await api.sendToProject(s.doc, s.el, configuration, picked, to);
    const why = problem(sent.outcome);
    if (why || !sent.path) {
      sendError(why ?? "Nothing was written.");
      return;
    }
    if (sending === s) $<HTMLDialogElement>("#send").close();
    if (to.kind === "open") {
      if (sent.staged) await addToOpen(sent, sent.staged);
      else toast(sentText(sent, "the open project"), sent.failed.length > 0, 6000);
      return;
    }
    const name = fileName(sent.path).replace(/\.3mf$/i, "");
    const text = sentText(sent, name);
    toast(text, sent.failed.length > 0, text.includes("\n") ? 12000 : 5000);
    await loadProjects();
    if (thenOpen) await openProject(sent.path);
  } catch (e) {
    if ($<HTMLDialogElement>("#send").open) sendError(errMsg(e));
    else toast(errMsg(e), true, 6000);
  } finally {
    updateSendForm();
    updateMeta().catch(() => {});
  }
}

$("#send-form").onchange = updateSendForm;
$("#send-all").onchange = (e) => {
  for (const c of sendChecks()) c.checked = (e.target as HTMLInputElement).checked;
};
$("#send-form").onsubmit = (e) => {
  e.preventDefault();
  void send(true);
};
$("#send-only").onclick = () => void send(false);
$("#send-close").onclick = () => $<HTMLDialogElement>("#send").close();
$("#send").addEventListener("close", () => (sending = null));
$("#send-pick").hidden = api.embedded;
$("#send-pick").onclick = () =>
  void api
    .pickTemplate()
    .then((file) => {
      if (file) $<HTMLInputElement>("#send-file").value = file;
    })
    .catch((e: unknown) => sendError(errMsg(e)));

let toastTimer: ReturnType<typeof setTimeout> | undefined;
function toast(msg: string, isErr = false, ms = 3500): void {
  const t = $("#toast");
  t.textContent = msg;
  t.className = "show" + (isErr ? " err" : "");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.className = ""), ms);
}

function render(): void {
  const shown = filterDocs(docs, $<HTMLInputElement>("#search").value);
  const grid = $("#grid");
  grid.innerHTML = "";
  $("#empty").hidden = shown.length > 0;
  for (const d of shown) {
    const card = document.createElement("div");
    card.className = "card";
    card.innerHTML = `
      <div class="noimg">\u2026</div>
      <div class="info"><div class="name">${esc(d.name)}</div><div class="date">${fmtDate(d.modifiedAt)}</div></div>`;
    fillThumb(card, () => api.getThumb(d));
    card.onclick = () => void openDoc(d);
    const btn = projectsButton(d);
    if (btn) card.querySelector(".info")?.appendChild(btn);
    grid.appendChild(card);
  }
}

// Swaps the card's `.noimg` placeholder for the loaded image, or says there
// is none.
function fillThumb(card: HTMLElement, load: () => Promise<string | null>): void {
  const placeholder = card.querySelector<HTMLElement>(".noimg");
  if (!placeholder) return;
  const noPreview = () => (placeholder.textContent = "no preview");
  load()
    .then((url) => {
      if (!url) return noPreview();
      const img = document.createElement("img");
      img.src = url;
      img.alt = "";
      placeholder.replaceWith(img);
    })
    .catch(noPreview);
}

let docsMeta = "";

async function updateMeta(): Promise<void> {
  const c = await api.getCallStats();
  const since = c.since ? ` since ${fmtDate(c.since)}` : "";
  const meta = $("#meta");
  meta.textContent = `${docsMeta} \u00b7 API calls: ${c.session} this session, ${c.total} total`;
  meta.title =
    `${c.total} API calls counted by onslicer${since}. ` +
    "Authoritative count: cad.onshape.com/user/developer";
}

function showDocs(data: DocsResult): void {
  docs = data.items;
  // Keep the open dialog's doc current, so its next refresh compares against
  // the latest modifiedAt.
  const open = currentDoc;
  if (open) currentDoc = docs.find((d) => d.id === open.id) ?? open;
  const v = appVersion ? `v${appVersion} \u00b7 ` : "";
  docsMeta = `${v}${plural(docs.length, "doc")} \u00b7 ${data.fromCache ? "cached" : "fresh"} ${fmtWhen(data.fetchedAt)}`;
  renderView();
}

async function refreshProjects(): Promise<void> {
  const btn = $<HTMLButtonElement>("#refresh");
  btn.disabled = true;
  try {
    await checkProjects(null, false);
    // Those were just put in, and it was said.
    if (projectSettings?.updates === "automatic" && triedUpdates.size) return;
    const count = updateKeys(library?.projects ?? []).length;
    toast(count ? `${plural(count, "update")} available` : "Everything is up to date");
  } catch (e) {
    toast("Cannot check the projects: " + errMsg(e), true, 6000);
  } finally {
    btn.disabled = false;
    updateMeta().catch(() => {});
  }
}

async function loadDocs(refresh: Refresh = "none"): Promise<void> {
  const btn = $<HTMLButtonElement>("#refresh");
  btn.disabled = true;
  try {
    const data = await api.getDocs(refresh);
    showDocs(data);
    if (refresh !== "none") toast(refreshSummary(data.changed, data.newCalls));
  } catch (e) {
    toast("Failed to load documents: " + errMsg(e), true, 6000);
  } finally {
    btn.disabled = false;
    updateMeta().catch(() => {});
  }
}

// ---------- projects ----------

let library: LibraryView | null = null;
let view: "docs" | "projects" = "docs";
// Show only the projects made from this document.
let projectsOf: Doc | null = null;

const REVEAL = navigator.userAgent.includes("Mac") ? "Show in Finder" : "Show in Explorer";

function projectsUsing(d: Doc): number {
  return library?.projects.filter((p) => usesDocument(p, d.id)).length ?? 0;
}

// "in 2 projects" on a document, null when it is in none.
function projectsButton(d: Doc): HTMLButtonElement | null {
  const n = projectsUsing(d);
  if (!n) return null;
  const btn = document.createElement("button");
  btn.className = "in-projects";
  btn.textContent = `in ${plural(n, "project")}`;
  btn.onclick = (ev) => {
    ev.stopPropagation();
    showProjectsOf(d);
  };
  return btn;
}

function showProjectsOf(d: Doc | null): void {
  projectsOf = d;
  $<HTMLDialogElement>("#dlg").close();
  $<HTMLInputElement>("#search").value = "";
  showView("projects");
}

function showView(next: "docs" | "projects"): void {
  view = next;
  const projects = view === "projects";
  $("#view-docs").classList.toggle("on", !projects);
  $("#view-projects").classList.toggle("on", projects);
  $("#grid").hidden = projects;
  showNote();
  $("#projects").hidden = !projects;
  $<HTMLInputElement>("#search").placeholder = projects
    ? "Search projects and sources..."
    : "Filter, or paste a link...";
  renderView();
  if (projects) void loadProjects();
}

function renderView(): void {
  if (view === "docs") return render();
  $("#empty").hidden = true;
  renderProjects();
}

// Reads the library folder; free, so also after anything that may change it.
async function loadProjects(): Promise<void> {
  try {
    showLibrary(await api.listProjects());
  } catch (e) {
    toast("Cannot read the project library: " + errMsg(e), true, 6000);
  }
}

function showLibrary(next: LibraryView): void {
  library = { ...next, projects: taken.shown(next.projects) };
  const count = updatable(library.projects);
  const badge = $("#update-count");
  badge.hidden = count === 0;
  badge.textContent = String(count);
  badge.title = `${plural(count, "project")} with updates`;
  tellUpdates(library.projects);
  syncPoller();
  renderView();
}

// ---------- updating projects ----------

// Updates the user was told about, or that were there at the start.
let seenUpdates: Set<string> | null = null;
// Updates the "automatic" setting tried: a refusal is not tried again until
// the part changes once more.
const triedUpdates = new Set<string>();
const updating = new Set<string>();

// Asks Onshape what changed. True if there is anything new.
async function checkProjects(fresh: Doc[] | null, background: boolean): Promise<boolean> {
  seenUpdates ??= new Set(updateKeys(library?.projects ?? []));
  const res = await api.checkProjects(fresh, background);
  showLibrary(res.library);
  const box = $("#project-problems");
  box.hidden = !res.problems.length;
  box.textContent = res.problems.join("\n");
  const seen = seenUpdates;
  const news = updateKeys(library?.projects ?? []).filter((k) => !seen.has(k));
  news.forEach((k) => seen.add(k));
  if (projectSettings?.updates === "automatic") await updateClosed();
  else if (news.length && background) tellNews(news.length);
  return news.length > 0;
}

function tellNews(count: number): void {
  const text = `${plural(count, "part")} in your projects changed in Onshape`;
  if (host)
    host
      .send("host.notify", { level: "info", title: "Update available", text })
      .catch(() => toast(text, false, 6000));
  else toast(text, false, 6000);
}

// The "automatic" setting. Not for the open project: it would change under the
// user's hands.
async function updateClosed(): Promise<void> {
  for (const p of library?.projects ?? []) {
    const keys = updateKeys([p]);
    if (openInHost(p.path) || !keys.some((k) => !triedUpdates.has(k))) continue;
    keys.forEach((k) => triedUpdates.add(k));
    await updateProject(p, {}, true).catch((e) => toast(`${p.name}: ${errMsg(e)}`, true, 8000));
  }
}

// `quiet`: nobody asked, so no question either; the update stays available.
async function updateProject(p: ProjectView, answers: Answers = {}, quiet = false): Promise<void> {
  if (updating.has(p.path)) return;
  updating.add(p.path);
  renderView();
  try {
    if (openInHost(p.path)) return await updateOpen(p);
    const done = await api.updateProject(p.path, answers);
    const asked = question(done.outcome);
    if (asked) {
      if (!quiet) askQuestion(p, asked, answers);
      else toast(`${p.name}: an update needs a decision. Click Update there.`, false, 8000);
      return;
    }
    const { text, bad } = updatedText(done, p.name);
    toast(text, bad, text.includes("\n") ? 12000 : 5000);
  } finally {
    updating.delete(p.path);
    await loadProjects();
  }
}

// The host reloads the parts itself, and asks its own questions.
async function updateOpen(p: ProjectView): Promise<void> {
  if (!host?.can("host.reloadLinked")) throw new Error(SAVE_AND_CLOSE);
  const staged = await api.stageUpdate(p.path);
  const ids = staged.updates.map((u) => u.linkId);
  const results = await applyToOpen("host.reloadLinked", staged, ids);
  taken.add(
    p,
    results.filter((r) => r.ok).map((r) => r.linkId),
  );
  const names = new Map(p.links.map((l) => [l.id, l.source.part_name]));
  const { text, bad } = appliedText(results, names, "updated");
  toast(text, bad, 8000);
}

function askQuestion(p: ProjectView, asked: Question, answers: Answers): void {
  const dlg = $<HTMLDialogElement>("#question");
  $("#question-title").textContent = `Update ${p.name}`;
  $("#question-text").textContent = asked.text;
  $("#question-parts").innerHTML = `<dl>${asked.parts
    .map(
      (part) => `<dt>${esc(part.name)}</dt>${part.lines.map((l) => `<dd>${esc(l)}</dd>`).join("")}`,
    )
    .join("")}</dl>`;
  $("#question-1").hidden = asked.choices.length < 2;
  asked.choices.forEach((choice, i) => {
    const button = $(`#question-${i}`);
    button.textContent = choice.label;
    button.onclick = () => {
      dlg.close();
      // There can be a second question; the tool wants all answers together.
      updateProject(p, { ...answers, ...choice.answers }).catch((e) =>
        toast(errMsg(e), true, 8000),
      );
    };
  });
  dlg.showModal();
}

function renderProjects(): void {
  const list = $("#project-list");
  list.innerHTML = "";
  $("#doc-filter").hidden = !projectsOf;
  $("#doc-filter span").textContent = projectsOf ? `Projects made from ${projectsOf.name}` : "";
  if (!library) return;
  const query = $<HTMLInputElement>("#search").value;
  const shown = filterProjects(library.projects, query, projectsOf?.id ?? null);
  const none = $("#no-projects");
  none.hidden = shown.length > 0;
  none.textContent = emptyText(library, library.projects.length > 0);
  for (const p of shown) {
    const row = document.createElement("div");
    row.className = "project";
    row.innerHTML = projectHtml(p, REVEAL, updating.has(p.path));
    fillThumb(row, () => api.getProjectThumb(p.path, p.modifiedMs));
    const act = (selector: string, run: () => Promise<void>) => {
      const btn = row.querySelector<HTMLButtonElement>(selector);
      if (btn) btn.onclick = () => void run().catch((e) => toast(errMsg(e), true, 6000));
    };
    act(".update", () => updateProject(p));
    act(".open", () => openProject(p.path));
    act(".reveal", () => api.revealProject(p.path));
    for (const btn of row.querySelectorAll<HTMLButtonElement>("[data-doc]")) {
      btn.onclick = () => {
        const doc = docs.find((d) => d.id === btn.dataset.doc);
        if (doc) void openDoc(doc);
        else toast("That document is not in the list of recent documents", true, 5000);
      };
    }
    list.appendChild(row);
  }
}

let projectSettings: ProjectSettings | null = null;

function showProjectSettings(s: ProjectSettings): void {
  projectSettings = s;
  syncPoller();
  $<HTMLInputElement>("#set-library").value = s.library ?? library?.library ?? "";
  $<HTMLSelectElement>("#set-updates").value = s.updates;
  $<HTMLSelectElement>("#set-objects").value = s.objects;
}

async function changeProjectSettings(change: () => Promise<ProjectSettings>): Promise<void> {
  const errBox = $("#projects-error");
  errBox.hidden = true;
  try {
    showProjectSettings(await change());
    await loadProjects();
  } catch (e) {
    errBox.textContent = errMsg(e);
    errBox.hidden = false;
  }
}

async function saveProjectSettings(changed: Partial<ProjectSettings>): Promise<void> {
  const current = projectSettings;
  if (!current) return;
  await changeProjectSettings(async () => {
    const next = { ...current, ...changed };
    await api.setProjectSettings(next);
    return next;
  });
}

// ---------- slicer state ----------

// null until the first list_slicers answer; Print stays disabled until then.
let slicerState: SlicerState | null = null;

function canPrint(): boolean {
  return Boolean(selectedSlicer(slicerState));
}

function printTitle(): string {
  return canPrint()
    ? `Export and open in ${slicerName(slicerState)}`
    : "No slicer selected - open Settings";
}

function saveTitle(stale = false): string {
  const what = `Re-export and overwrite the file in place (then use "Reload from disk" in ${slicerName(slicerState)})`;
  return stale ? `Changed in Onshape since you last saved or printed this. ${what}` : what;
}

// ---------- change checks ----------

// Save buttons (keyed by exportKey) whose tab changed in Onshape since their
// last save or print. Filled by the change check, which runs while the window
// is focused. While auto-save is on it runs all the time, except with API
// keys, whose calls are metered.
let staleKeys = new Set<string>();

function applyStale(): void {
  for (const btn of document.querySelectorAll<HTMLButtonElement>("button.save")) {
    const stale = staleKeys.has(btn.dataset.key ?? "");
    btn.classList.toggle("stale", stale);
    btn.title = saveTitle(stale);
  }
}

function markSaved(key: string): void {
  if (staleKeys.delete(key)) applyStale();
}

// Failures (offline, signed out, calls to be saved) toast once per streak, not
// on every check.
let checkFailing = false;

// Resolves to whether Onshape had news. Auto-saves are started but not waited
// for: a slow export must not hold up the next check.
async function checkExports(): Promise<boolean> {
  try {
    const res = await api.checkExports();
    checkFailing = false;
    staleKeys = new Set(res.stale);
    applyStale();
    if (res.docs?.changed) showDocs(res.docs);
    if (autoSave) void autoSaveStale(res.due);
    const news = await checkProjects(res.docs?.items ?? null, true);
    return news || Boolean(res.docs?.changed);
  } catch (e) {
    if (!checkFailing) toast("Not checking for changes: " + errMsg(e), true, 6000);
    checkFailing = true;
    return false;
  } finally {
    updateMeta().catch(() => {});
  }
}

// One check at a time, whether from the poller or the auto-save toggle. The
// backend bounds every request, so a check always ends.
let checking: Promise<boolean> | null = null;
function checkNow(): Promise<boolean> {
  checking ??= checkExports().finally(() => (checking = null));
  return checking;
}

let windowFocused = document.hasFocus();
// How often to check comes with the sign-in settings, always before start().
const poller = new FocusPoller(checkNow, 3_600_000, windowFocused);
let pace: CheckPace | null = null;

function applyPace(p: CheckPace): void {
  pace = p;
  poller.setInterval(p.intervalSecs * 1000);
  syncPoller();
}

// ---------- auto-save ----------

// While on, stale targets are re-exported.
let autoSave = false;

function syncPoller(): void {
  const waiting = autoSave || followsChanges(library?.projects ?? [], projectSettings?.updates);
  poller.setFocused(checksRun(windowFocused, waiting, pace));
}

function onFocusChange(focused: boolean): void {
  windowFocused = focused;
  syncPoller();
  if (focused) poller.wake();
  // The slicer may have saved a project meanwhile.
  if (focused) void loadProjects();
}

// Keys whose auto-save failed; each failure streak toasts once.
const autoSaveFailed = new Set<string>();

// Side by side, so one slow assembly does not hold up the rest.
const autoSaves = new KeyedPool(3);

async function autoSaveStale(keys: string[]): Promise<void> {
  const saved: string[] = [];
  const failed: string[] = [];
  await autoSaves.run(keys, async (key) => {
    if (!autoSave) return;
    const btns = document.querySelectorAll<HTMLButtonElement>(
      `button.save[data-key="${CSS.escape(key)}"]`,
    );
    for (const b of btns) b.disabled = true;
    try {
      const r = await api.resaveExport(key);
      markSaved(key);
      autoSaveFailed.delete(key);
      saved.push(fileName(r.file));
    } catch (e) {
      if (!autoSaveFailed.has(key)) failed.push(errMsg(e));
      autoSaveFailed.add(key);
    } finally {
      for (const b of btns) if (!b.dataset.busy) b.disabled = false;
    }
  });
  if (failed.length) toast(autoSaveFailedSummary(failed), true, 6000);
  else if (saved.length) toast(autoSavedSummary(saved));
  if (saved.length || failed.length) updateMeta().catch(() => {});
}

async function setAutoSave(on: boolean): Promise<void> {
  const box = $<HTMLInputElement>("#autosave-toggle");
  try {
    await api.setAutoSave(on);
  } catch (e) {
    box.checked = autoSave;
    toast("Cannot save the auto-save setting: " + errMsg(e), true, 6000);
    return;
  }
  autoSave = on;
  autoSaveFailed.clear();
  syncPoller();
  // Catch up at once on whatever changed while it was off.
  if (on) void checkNow();
}

// Native window focus; without it, the webview's own focus events.
api.onFocus(onFocusChange);

// Banner, Print buttons and the settings dropdown all follow the state.
function applySlicerState(state: SlicerState): void {
  slicerState = state;
  $("#slicer-banner").hidden = canPrint();
  for (const btn of document.querySelectorAll<HTMLButtonElement>("button.print")) {
    if (btn.dataset.busy) continue;
    btn.disabled = !canPrint();
    btn.title = printTitle();
  }
  applyStale();
  renderSlicerSelect();
}

async function refreshSlicers(fn: () => Promise<SlicerState> = api.listSlicers): Promise<void> {
  if (api.embedded) return;
  const errBox = $("#slicer-error");
  try {
    applySlicerState(await fn());
    errBox.hidden = true;
  } catch (e) {
    errBox.textContent = errMsg(e);
    errBox.hidden = false;
    // Re-render so the dropdown snaps back to the real selection.
    if (slicerState) renderSlicerSelect();
  }
}

// Option values for the non-slicer entries; never an absolute path.
const OTHER = ":other";
const NONE = ":none";

function renderSlicerSelect(): void {
  const select = $<HTMLSelectElement>("#set-slicer");
  select.innerHTML = "";
  const add = (value: string, label: string, title = "") => {
    const opt = document.createElement("option");
    opt.value = value;
    opt.textContent = label;
    opt.title = title;
    select.appendChild(opt);
    return opt;
  };
  const state = slicerState;
  const selected = selectedSlicer(state);
  if (!selected) {
    const none = add(NONE, state?.slicers.length ? "Select a slicer" : "No slicer detected");
    none.disabled = true;
  }
  for (const s of state?.slicers ?? []) add(s.path, slicerOptionLabel(s), s.path);
  add(OTHER, "Other...", "Pick a slicer executable");
  select.value = selected?.path ?? NONE;
  $("#slicer-path").textContent = selected?.path ?? "";
}

async function onSlicerChange(): Promise<void> {
  const value = $<HTMLSelectElement>("#set-slicer").value;
  if (value === NONE) return;
  // Cancelling the picker returns the unchanged state, which re-renders the
  // dropdown back to the previous selection.
  await refreshSlicers(value === OTHER ? api.pickManualSlicer : () => api.selectSlicer(value));
}

async function rescanSlicers(): Promise<void> {
  const btn = $<HTMLButtonElement>("#slicer-rescan");
  btn.disabled = true;
  try {
    await refreshSlicers(api.rescanSlicers);
  } finally {
    btn.disabled = false;
  }
}

// ---------- document dialog ----------

// One entry per tab card. Part studios and assemblies also carry a box (a
// full-width grid row under the card) listing their parts or instances;
// `parts` is null until the list is loaded (from disk cache or an explicit
// fetch). `expanded` is the user's toggle; `autoExpanded` is set by the filter
// when a part name matches, and is cleared by the user's next toggle or
// filter edit.
interface Entry {
  el: Element;
  row: HTMLElement;
  box: HTMLElement | null;
  expandBtn: HTMLButtonElement | null;
  parts: Part[] | null;
  partRows: { p: Part; row: HTMLElement }[];
  expanded: boolean;
  autoExpanded: boolean;
  // The tab folders this tab is in, outermost first.
  folders: Folder[];
  // The whole tab's Save and Print buttons, redrawn when `config` changes.
  tabActions: HTMLElement | null;
  config: EntryConfig | null;
}

// The configuration side of a tab card. `chosen` stays null until the user
// opens the form: listing a tab's inputs costs a call.
interface EntryConfig {
  btn: HTMLButtonElement;
  box: HTMLElement;
  open: boolean;
  inputs: ConfigInputs | null;
  picks: Picks;
  chosen: Configuration | null;
}

// A tab folder in the dialog, collapsible like in Onshape's tab manager.
interface Folder {
  name: string;
  row: HTMLElement;
  head: HTMLButtonElement;
  body: HTMLElement;
  // Every tab inside, nested folders included.
  entries: Entry[];
  open: boolean;
}

let dlgEntries: Entry[] = [];
let dlgFolders: Folder[] = [];
let dlgNote: HTMLElement | null = null;
let dlgGen = 0;

// Thumbnails in the dialog load when their card scrolls into view (or is
// unhidden by the filter or an expand), so a big part studio costs API calls
// only for the parts actually looked at. Each image is 1 call, then cached.
const thumbLoads = new WeakMap<globalThis.Element, () => void>();
let thumbObserver: IntersectionObserver | null = null;

function lazyThumb(card: HTMLElement, load: () => Promise<string | null>): void {
  thumbLoads.set(card, () => fillThumb(card, load));
  thumbObserver?.observe(card);
}

function resetThumbObserver(): void {
  thumbObserver?.disconnect();
  thumbObserver = new IntersectionObserver(
    (seen, obs) => {
      for (const s of seen) {
        if (!s.isIntersecting) continue;
        obs.unobserve(s.target);
        thumbLoads.get(s.target)?.();
        thumbLoads.delete(s.target);
      }
    },
    { root: $("#dlg-body"), rootMargin: "200px" },
  );
}

// A gallery card: image placeholder with a type badge, the name (then an
// optional reference designator and a muted line under it), and an actions
// row the caller fills.
function itemCard(
  name: string,
  badge: string,
  sub = "",
  designator = "",
): { card: HTMLElement; actions: HTMLElement } {
  const card = document.createElement("div");
  card.className = "card item";
  const desigLine = designator
    ? `<div class="desig" title="Reference designator">${esc(designator)}</div>`
    : "";
  const subLine = sub ? `<div class="sub" title="${esc(sub)}">${esc(sub)}</div>` : "";
  card.innerHTML = `
    <div class="thumb"><div class="noimg">\u2026</div><span class="badge">${esc(badge)}</span></div>
    <div class="info"><div class="name" title="${esc(name)}">${esc(name)}</div>${desigLine}${subLine}</div>
    <div class="actions"></div>`;
  const actions = card.querySelector<HTMLElement>(".actions");
  if (!actions) throw new Error("card without actions");
  return { card, actions };
}

async function openDoc(d: Doc, refresh: Refresh = "none"): Promise<void> {
  const gen = ++dlgGen;
  currentDoc = d;
  dlgEntries = [];
  dlgFolders = [];
  dlgNote = null;
  $("#dlg-title").textContent = d.name;
  const inProjects = $("#dlg-projects");
  const using = projectsUsing(d);
  inProjects.hidden = using === 0;
  inProjects.textContent = `In ${plural(using, "project")}`;
  resetThumbObserver();
  $("#dlg-body").innerHTML =
    '<div style="padding:20px;text-align:center"><span class="spin"></span></div>';
  const dlg = $<HTMLDialogElement>("#dlg");
  if (!dlg.open) {
    $<HTMLInputElement>("#dlg-filter").value = "";
    dlg.showModal();
  }
  try {
    const data = await api.getElements(d, refresh);
    if (gen !== dlgGen) return;
    if (data.staleError)
      toast(`Showing cached tabs (doc changed, refetch failed): ${data.staleError}`, true, 6000);
    const body = $("#dlg-body");
    body.innerHTML = "";
    if (!data.items.length) {
      body.innerHTML = '<div style="padding:20px;color:var(--muted)">Empty document</div>';
      return;
    }
    const grid = document.createElement("div");
    grid.className = "dgrid";
    body.appendChild(grid);
    renderTabs(d, grid, tabLayout(data.items, data.tree), []);
    dlgNote = document.createElement("div");
    dlgNote.className = "dlg-note";
    dlgNote.hidden = true;
    body.appendChild(dlgNote);
    // Part lists already on disk are free to read and make part names filterable.
    await Promise.all(
      dlgEntries
        .filter((e) => e.box)
        .map(async (e) => {
          const cached = await api.peekParts(d, e.el.id);
          if (cached && gen === dlgGen) renderParts(e, cached.items);
        }),
    );
    if (gen !== dlgGen) return;
    applyDlgFilter(true);
  } catch (e) {
    if (gen !== dlgGen) return;
    const msg = errMsg(e);
    // Incremental doc refreshes can't see deletions, so a doc that vanished
    // from Onshape still has a card until the next full re-list.
    const gone = /^elements (403|404)\b/.test(msg)
      ? "<br><br>If this document was deleted, Shift+click the main refresh button for a full re-list."
      : "";
    $("#dlg-body").innerHTML = `<div style="padding:20px;color:#e74c3c">${esc(msg)}${gone}</div>`;
  } finally {
    if (gen === dlgGen) updateMeta().catch(() => {});
  }
}

const FOLDER_ICON =
  '<svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true"><path fill="currentColor" d="M1.5 3A1.5 1.5 0 0 1 3 1.5h3.4l1.6 1.8H13A1.5 1.5 0 0 1 14.5 4.8v7.7A1.5 1.5 0 0 1 13 14H3a1.5 1.5 0 0 1-1.5-1.5z"/></svg>';

// One dialog grid: tab cards in sidebar order, each folder a collapsible
// full-width row holding a grid of its own.
function renderTabs(d: Doc, grid: HTMLElement, nodes: TabLayout[], folders: Folder[]): void {
  for (const node of nodes) {
    if (node.kind === "folder") {
      const row = document.createElement("div");
      row.className = "folder";
      const head = document.createElement("button");
      head.className = "folder-head";
      const inner = document.createElement("div");
      inner.className = "dgrid";
      const f: Folder = { name: node.name, row, head, body: inner, entries: [], open: true };
      head.innerHTML = `<span class="caret"></span>${FOLDER_ICON}<span class="fname">${esc(node.name)}</span><span class="count">${plural(countTabs(node.children), "tab")}</span>`;
      head.onclick = () => {
        f.open = !f.open;
        applyDlgFilter();
      };
      row.append(head, inner);
      grid.appendChild(row);
      dlgFolders.push(f);
      renderTabs(d, inner, node.children, [...folders, f]);
      continue;
    }
    const el = node.el;
    const { card, actions } = itemCard(el.name, elementTypeLabel(el));
    if (!el.printable) card.classList.add("dim");
    const entry: Entry = {
      el,
      row: card,
      box: null,
      expandBtn: null,
      parts: null,
      partRows: [],
      expanded: false,
      autoExpanded: false,
      folders,
      tabActions: null,
      config: null,
    };
    const word = listWord(el.elementType);
    if (word) {
      const expand = document.createElement("button");
      expand.className = "expand";
      expand.textContent = `\u25b8 ${word}`;
      expand.title =
        word === "parts"
          ? "Show individual parts (1 API call to list them, then cached)"
          : "Show the assembly's instances, each exportable in its own configuration (about 1 API call to list them, then cached)";
      expand.onclick = () => void togglePartList(entry);
      actions.appendChild(expand);
      entry.expandBtn = expand;
      entry.box = document.createElement("div");
      entry.box.className = "parts";
      entry.box.hidden = true;
      // The whole card toggles the parts, except clicks on its buttons.
      card.classList.add("clickable");
      card.onclick = (ev) => {
        if (!(ev.target as HTMLElement).closest("button")) void togglePartList(entry);
      };
    }
    const spacer = document.createElement("span");
    spacer.className = "grow";
    actions.appendChild(spacer);
    if (el.printable) {
      entry.tabActions = document.createElement("span");
      entry.tabActions.className = "pair";
      actions.appendChild(entry.tabActions);
      renderTabActions(entry);
    }
    lazyThumb(card, () => api.getItemThumb(d, el, null));
    grid.appendChild(card);
    if (word) addConfig(entry, grid);
    if (entry.box) grid.appendChild(entry.box);
    dlgEntries.push(entry);
    for (const f of folders) f.entries.push(entry);
  }
}

function renderParts(entry: Entry, items: Part[]): void {
  const box = entry.box;
  if (!box) return;
  const doc = currentDoc;
  entry.parts = items;
  entry.partRows = [];
  box.innerHTML = "";
  if (!items.length || !doc) {
    box.innerHTML = '<div style="padding:8px 12px;color:var(--muted)">No parts</div>';
    return;
  }
  const grid = document.createElement("div");
  grid.className = "pgrid";
  box.appendChild(grid);
  for (const p of items) {
    const { card, actions } = itemCard(
      p.name,
      p.bodyType || "part",
      p.source?.configLabel ?? "",
      p.source?.designator ?? "",
    );
    const spacer = document.createElement("span");
    spacer.className = "grow";
    actions.appendChild(spacer);
    addActions(actions, entry, p, "Print");
    lazyThumb(card, () => api.getItemThumb(doc, entry.el, p));
    grid.appendChild(card);
    entry.partRows.push({ p, row: card });
  }
}

async function loadParts(entry: Entry): Promise<boolean> {
  const gen = dlgGen;
  const box = entry.box;
  if (!box || !currentDoc) return false;
  box.innerHTML = '<div style="padding:8px 12px"><span class="spin"></span></div>';
  try {
    const chosen = entry.config?.chosen ?? null;
    const data = chosen?.value
      ? await api.getConfiguredParts(currentDoc, entry.el, chosen.value)
      : entry.el.elementType === "ASSEMBLY"
        ? await api.getAsmItems(currentDoc, entry.el.id)
        : await api.getParts(currentDoc, entry.el.id);
    // Another configuration may have been applied meanwhile.
    if (gen !== dlgGen || (entry.config?.chosen ?? null) !== chosen) return false;
    renderParts(entry, data.items);
    return true;
  } catch (e) {
    if (gen !== dlgGen) return false;
    box.innerHTML = `<div style="padding:8px 12px;color:#e74c3c">${esc(errMsg(e))}</div>`;
    return false;
  }
}

async function togglePartList(entry: Entry): Promise<void> {
  const opening = Boolean(entry.box?.hidden);
  entry.expanded = opening;
  entry.autoExpanded = false;
  applyDlgFilter();
  if (opening && !entry.parts) {
    await loadParts(entry);
    applyDlgFilter();
  }
}

// ---------- configurations ----------

function renderTabActions(entry: Entry): void {
  if (!entry.tabActions) return;
  entry.tabActions.innerHTML = "";
  const label = listWord(entry.el.elementType) ? "Print all" : "Print";
  addActions(entry.tabActions, entry, null, label);
}

// The Configure button of a tab card and the form row under the card.
function addConfig(entry: Entry, grid: HTMLElement): void {
  const doc = currentDoc;
  if (!doc) return;
  const btn = document.createElement("button");
  btn.className = "configure";
  btn.textContent = "Configure";
  btn.title = "Choose the configuration to print (1 API call to list its inputs, then cached)";
  const box = document.createElement("div");
  box.className = "config";
  box.hidden = true;
  const config: EntryConfig = { btn, box, open: false, inputs: null, picks: {}, chosen: null };
  entry.config = config;
  btn.onclick = () => void toggleConfig(entry, config);
  entry.row.querySelector(".info")?.appendChild(btn);
  grid.appendChild(box);
  // Known already to have no inputs: nothing to configure.
  api
    .peekInputs(doc, entry.el)
    .then((inputs) => {
      if (inputs && !inputs.items.length) btn.hidden = true;
    })
    .catch(() => {});
}

async function toggleConfig(entry: Entry, config: EntryConfig): Promise<void> {
  const doc = currentDoc;
  const gen = dlgGen;
  if (!doc) return;
  if (!config.inputs) {
    config.btn.disabled = true;
    try {
      const inputs = await api.getInputs(doc, entry.el);
      if (gen !== dlgGen) return;
      if (!inputs.items.length) {
        config.btn.hidden = true;
        toast(`${entry.el.name} has no configuration`);
        return;
      }
      config.inputs = inputs;
      renderConfigForm(entry, config, inputs);
      await applyConfig(entry, config, {});
    } catch (e) {
      toast("Cannot list the configuration: " + errMsg(e), true, 6000);
      return;
    } finally {
      config.btn.disabled = false;
      updateMeta().catch(() => {});
    }
  }
  config.open = !config.open;
  applyDlgFilter();
}

function renderConfigForm(entry: Entry, config: EntryConfig, inputs: ConfigInputs): void {
  config.box.innerHTML = `<form class="config-form">${configFormHtml(inputs, config.picks)}
    <div class="config-actions"><button type="submit" class="primary">Use this configuration</button>
    <button type="button" class="reset">Defaults</button><span class="config-now"></span></div>
    <div class="error" hidden></div></form>`;
  const form = config.box.querySelector("form");
  if (!form) return;
  form.onsubmit = (ev) => {
    ev.preventDefault();
    void submitConfig(entry, config, picksFrom(inputs, formValues(form)));
  };
  const reset = form.querySelector<HTMLButtonElement>(".reset");
  if (reset) {
    reset.onclick = () => {
      config.picks = {};
      renderConfigForm(entry, config, inputs);
      void submitConfig(entry, config, {});
    };
  }
  showChosen(config);
}

function formValues(form: HTMLFormElement): Record<string, string> {
  const values: Record<string, string> = {};
  for (const el of form.querySelectorAll<HTMLInputElement | HTMLSelectElement>("[data-input]")) {
    const checkbox = el instanceof HTMLInputElement && el.type === "checkbox";
    values[el.dataset.input ?? ""] = checkbox ? String(el.checked) : el.value;
  }
  return values;
}

function showChosen(config: EntryConfig): void {
  const label = config.chosen?.label;
  const now = config.box.querySelector(".config-now");
  if (now) now.textContent = config.chosen ? `In use: ${label || "defaults"}` : "";
  config.btn.classList.toggle("on", Boolean(label));
  config.btn.textContent = label || "Configure";
}

async function submitConfig(entry: Entry, config: EntryConfig, picks: Picks): Promise<void> {
  const errBox = config.box.querySelector<HTMLElement>(".error");
  const submit = config.box.querySelector<HTMLButtonElement>('button[type="submit"]');
  if (submit) submit.disabled = true;
  if (errBox) errBox.hidden = true;
  try {
    await applyConfig(entry, config, picks);
  } catch (e) {
    if (errBox) {
      errBox.textContent = errMsg(e);
      errBox.hidden = false;
    }
  } finally {
    if (submit) submit.disabled = false;
    updateMeta().catch(() => {});
  }
}

// From here on this tab's prints, saves and part list use `picks`.
async function applyConfig(entry: Entry, config: EntryConfig, picks: Picks): Promise<void> {
  const doc = currentDoc;
  const gen = dlgGen;
  if (!doc) return;
  const chosen = await api.encodeConfiguration(doc, entry.el, picks);
  if (gen !== dlgGen || chosen.value === config.chosen?.value) return;
  config.picks = picks;
  config.chosen = chosen;
  showChosen(config);
  renderTabActions(entry);
  // Part ids differ between configurations, so a shown list is out of date.
  if (!entry.parts) return;
  entry.parts = null;
  entry.partRows = [];
  if (!entry.box?.hidden) {
    await loadParts(entry);
    applyDlgFilter();
  }
}

// Show/hide rows to match the filter box. Rebuilding the DOM would lose expand
// state, so this only toggles `hidden`. `fromInput` is true when the filter
// text itself changed, which is the only time auto-expansion is recomputed.
function applyDlgFilter(fromInput = false): void {
  const q = $<HTMLInputElement>("#dlg-filter").value.trim().toLowerCase();
  const hit = (s: string | null | undefined) => (s ?? "").toLowerCase().includes(q);
  const partHit = (p: Part) => hit(p.name) || hit(p.source?.designator);
  let shown = 0;
  const unsearched: Entry[] = [];
  for (const e of dlgEntries) {
    // A folder that matches by name shows all its tabs.
    const nameHit = !q || hit(e.el.name) || e.folders.some((f) => hit(f.name));
    // Only match part names when the query misses the studio name; a studio
    // that matches by name shows all its parts.
    const partOnly = Boolean(q) && !nameHit && Boolean(e.parts?.some(partHit));
    e.row.hidden = !(nameHit || partOnly);
    if (!e.row.hidden) shown++;
    if (e.config) e.config.box.hidden = e.row.hidden || !e.config.open;
    if (!e.box || !e.expandBtn) continue;
    if (q && !nameHit && !e.parts) unsearched.push(e);
    if (fromInput) e.autoExpanded = partOnly;
    const open = !e.row.hidden && (e.expanded || e.autoExpanded);
    e.box.hidden = !open;
    e.row.classList.toggle("open", open);
    e.expandBtn.textContent = `${open ? "\u25be" : "\u25b8"} ${listWord(e.el.elementType) ?? ""}`;
    for (const { p, row } of e.partRows) row.hidden = partOnly && !partHit(p);
  }
  // A folder without a matching tab hides; while filtering, the others open
  // so their matches show.
  for (const f of dlgFolders) {
    f.row.hidden = !f.entries.some((e) => !e.row.hidden);
    const open = f.open || Boolean(q);
    f.body.hidden = !open;
    f.row.classList.toggle("open", open);
  }
  const note = dlgNote;
  if (!note) return;
  note.innerHTML = "";
  const say = (text: string) => {
    const span = document.createElement("span");
    span.textContent = text;
    note.appendChild(span);
  };
  if (q && !shown) say("No matches.");
  if (unsearched.length) {
    const n = unsearched.length;
    say(`Part names not searched in ${plural(n, "tab")} (not listed yet).`);
    const btn = document.createElement("button");
    btn.textContent = `List them (about ${plural(n, "API call")})`;
    btn.title =
      "Fetch the part and instance lists of the hidden tabs so their names can be searched";
    btn.onclick = async () => {
      btn.disabled = true;
      btn.innerHTML = '<span class="spin"></span>';
      const ok = await Promise.all(unsearched.map(loadParts));
      if (ok.some((x) => !x)) toast("Some part lists failed to load", true);
      applyDlgFilter(true);
    };
    note.appendChild(btn);
  }
  note.hidden = !note.childNodes.length;
}

const SAVE_ICON =
  '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path fill="currentColor" d="M2 1h9.6L15 4.4V14a1 1 0 0 1-1 1H2a1 1 0 0 1-1-1V2a1 1 0 0 1 1-1zm2 1.5V6h7V2.5zM8 9a2 2 0 1 0 0 4 2 2 0 0 0 0-4z"/></svg>';

// Save (re-export in place, no slicer launch) + Print buttons for one target.
function addActions(row: HTMLElement, entry: Entry, part: Part | null, label: string): void {
  const doc = currentDoc;
  if (!doc) return;
  const el = entry.el;
  const configuration = entry.config?.chosen ?? null;
  const target = { doc, el, part, configuration };
  const key = exportKey(doc.id, el.id, part?.partId ?? null, configuration?.value);
  const saved = (r: SaveResult) => {
    markSaved(key);
    return r;
  };
  const save = document.createElement("button");
  save.className = "save";
  save.dataset.key = key;
  save.classList.toggle("stale", staleKeys.has(key));
  save.title = saveTitle(staleKeys.has(key));
  save.innerHTML = SAVE_ICON;
  save.onclick = () =>
    void runAction(
      save,
      () => api.saveExport(target).then(saved),
      (r) => `Saved ${fileName(r.file)} \u2713`,
      "Save failed",
      SAVE_ICON,
    );
  const print = document.createElement("button");
  print.className = "primary print";
  print.textContent = label;
  print.disabled = !canPrint();
  print.title = printTitle();
  print.onclick = () => {
    const name = slicerName(slicerState);
    void runAction(
      print,
      () => api.printExport(target).then(saved),
      () => `Sent to ${name} \u2713`,
      "Print failed",
      esc(label),
    ).then(() => refreshSlicers());
  };
  // Files uploaded to a document have no part to follow.
  if (listWord(el.elementType)) {
    const send = document.createElement("button");
    send.className = api.embedded ? "primary send" : "send";
    send.textContent = "To project";
    send.title = "Put it in a slicer project that follows the Onshape part";
    send.onclick = () => {
      send.disabled = true;
      void openSend(entry, part).finally(() => (send.disabled = false));
    };
    row.append(send);
  }
  row.append(save);
  // Inside the slicer there is nothing to hand a file to.
  if (!api.embedded) row.append(print);
}

async function runAction(
  btn: HTMLButtonElement,
  fn: () => Promise<SaveResult>,
  okMsg: (r: SaveResult) => string,
  errPrefix: string,
  restoreHtml: string,
): Promise<void> {
  btn.disabled = true;
  btn.dataset.busy = "1";
  btn.innerHTML = '<span class="spin"></span>';
  try {
    toast(okMsg(await fn()));
  } catch (e) {
    toast(`${errPrefix}: ${errMsg(e)}`, true, 6000);
  } finally {
    delete btn.dataset.busy;
    btn.disabled = btn.classList.contains("print") && !canPrint();
    btn.innerHTML = restoreHtml;
    updateMeta().catch(() => {});
  }
}

// ---------- settings ----------

let authSettings: AuthSettings | null = null;

function showModeFields(): void {
  const mode = $<HTMLSelectElement>("#set-mode").value;
  for (const box of document.querySelectorAll<HTMLElement>("#settings .mode-fields")) {
    box.hidden = box.dataset.mode !== mode;
  }
}

function fillAuthForm(s: AuthSettings): void {
  authSettings = s;
  applyPace(s.checkPace);
  $<HTMLSelectElement>("#set-mode").value = s.mode;
  $<HTMLInputElement>("#set-username").value = s.username;
  const secrets: [string, boolean, string][] = [
    ["#set-access", s.hasApiKeys, "on_\u2026"],
    ["#set-secret", s.hasApiKeys, "secret"],
    ["#set-password", s.hasPassword, "password"],
    ["#set-session", s.hasSession, "cookie"],
  ];
  for (const [sel, stored, fallback] of secrets) {
    const input = $<HTMLInputElement | HTMLTextAreaElement>(sel);
    input.value = "";
    input.placeholder = secretPlaceholder(stored, fallback);
  }
  showModeFields();
}

async function openSettings(): Promise<void> {
  $("#set-error").hidden = true;
  const dlg = $<HTMLDialogElement>("#settings");
  try {
    fillAuthForm(await api.getAuthSettings());
  } catch (e) {
    $("#set-error").textContent = errMsg(e);
    $("#set-error").hidden = false;
  }
  if (!dlg.open) dlg.showModal();
  await Promise.all([
    refreshSlicers(),
    renderTracked(),
    renderKeyUsage(),
    changeProjectSettings(api.getProjectSettings),
    api
      .getProjectTool()
      .then((tool) => ($("#set-objects-row").hidden = !tool.canGroup))
      .catch(() => {}),
  ]);
}

// What the API keys used up, next to the plan's limit.
let callLimit = 0;

async function renderKeyUsage(): Promise<void> {
  const box = $("#key-usage");
  try {
    const { keys } = await api.getCallStats();
    callLimit = keys.limit;
    $<HTMLInputElement>("#set-limit").value = String(keys.limit);
    box.textContent = keyUsageSummary(keys);
  } catch (e) {
    box.textContent = errMsg(e);
  }
}

// Stores the yearly call limit if it was changed; blank keeps it.
async function saveCallLimit(): Promise<void> {
  const text = $<HTMLInputElement>("#set-limit").value;
  if (!text.trim()) return;
  const limit = parseCallLimit(text);
  if (limit === null) throw new Error("The API call limit must be a whole number above 0");
  if (limit === callLimit) return;
  await api.setCallLimit(limit);
  callLimit = limit;
}

// The exports being watched, those that vanished from Onshape first.
async function renderTracked(): Promise<void> {
  const errBox = $("#tracked-error");
  errBox.hidden = true;
  try {
    const items = await api.listTracked();
    const gone = items.filter((t) => t.gone).length;
    $("#tracked-summary").textContent =
      plural(items.length, "file") + (gone ? ` (${gone} no longer in Onshape)` : "");
    $("#tracked").hidden = !items.length;
    $("#tracked-list").replaceChildren(
      ...items.map((t) => {
        const row = document.createElement("div");
        row.className = t.gone ? "item gone" : "item";
        const name = document.createElement("span");
        name.textContent = t.name;
        name.title = `Last saved ${fmtWhen(t.exportedAt)}`;
        const remove = document.createElement("button");
        remove.textContent = "Remove";
        remove.title = "Stop watching this export. Its file stays";
        remove.onclick = () => void untrack(t.key, remove);
        row.append(name, remove);
        return row;
      }),
    );
  } catch (e) {
    errBox.textContent = errMsg(e);
    errBox.hidden = false;
  }
}

async function untrack(key: string, btn: HTMLButtonElement): Promise<void> {
  btn.disabled = true;
  try {
    await api.untrackExport(key);
    markSaved(key);
    await renderTracked();
  } catch (e) {
    btn.disabled = false;
    toast("Cannot remove it: " + errMsg(e), true, 6000);
  }
}

// ---------- refresh note ----------

const NOTE_HIDDEN = "noteHidden";

// The note is about the document list.
function showNote(): void {
  $("#note").hidden = view !== "docs" || localStorage.getItem(NOTE_HIDDEN) === "1";
}

function hideNote(): void {
  $("#note").hidden = true;
  localStorage.setItem(NOTE_HIDDEN, "1");
}

async function saveSettings(): Promise<void> {
  const btn = $<HTMLButtonElement>("#settings-save");
  const errBox = $("#set-error");
  const input = buildAuthInput(
    {
      mode: $<HTMLSelectElement>("#set-mode").value as AuthMode,
      accessKey: $<HTMLInputElement>("#set-access").value,
      secretKey: $<HTMLInputElement>("#set-secret").value,
      username: $<HTMLInputElement>("#set-username").value,
      password: $<HTMLInputElement>("#set-password").value,
      session: $<HTMLTextAreaElement>("#set-session").value,
    },
    authSettings,
  );
  btn.disabled = true;
  errBox.hidden = true;
  try {
    if (input.mode === "apiKey") await saveCallLimit();
    fillAuthForm(await api.saveAuthSettings(input));
  } catch (e) {
    errBox.textContent = errMsg(e);
    errBox.hidden = false;
    return;
  } finally {
    btn.disabled = false;
  }
  $<HTMLDialogElement>("#settings").close();
  toast("Settings saved");
  void loadDocs(docs.length === 0 ? "normal" : "none");
  poller.start();
}

// ---------- auto-update ----------

async function checkForUpdate(): Promise<void> {
  // The program around the page updates itself, and us with it.
  if (api.embedded) return;
  // A debug build is always "older" than the latest release (its version is
  // the 0.1.0 placeholder), and installing would replace the user's installed
  // app, so only release builds update themselves.
  if (import.meta.env.TAURI_ENV_DEBUG === "true") return;
  try {
    const update = await check();
    if (update) {
      toast(`Downloading update v${update.version}\u2026`, false, 5000);
      await update.downloadAndInstall();
      $("#update-text").textContent = `Update v${update.version} installed.`;
      $("#update-banner").style.display = "block";
    }
  } catch {
    /* no releases yet / offline - never block the app on updates */
  }
}

// ---------- init ----------

// Click = incremental refresh (cheap); Shift+click = full re-list.
// In the projects view: look for changed parts.
$("#refresh").onclick = (e) =>
  void (view === "projects" ? refreshProjects() : loadDocs(e.shiftKey ? "full" : "normal"));
$("#question-close").onclick = () => $<HTMLDialogElement>("#question").close();
$("#dlg-refresh").onclick = (e) => {
  if (currentDoc) void openDoc(currentDoc, e.shiftKey ? "full" : "normal");
};
$("#dlg-close").onclick = () => $<HTMLDialogElement>("#dlg").close();
$("#dlg-filter").oninput = () => applyDlgFilter(true);
$<HTMLInputElement>("#search").oninput = (e) => {
  const field = e.target as HTMLInputElement;
  if (!isLink(field.value)) return renderView();
  const link = field.value;
  field.value = "";
  renderView();
  void openLink(link);
};
$("#view-docs").onclick = () => showView("docs");
$("#view-projects").onclick = () => showProjectsOf(null);
$("#doc-filter button").onclick = () => showProjectsOf(null);
$("#dlg-projects").onclick = () => showProjectsOf(currentDoc);
$<HTMLInputElement>("#set-library").onchange = (e) =>
  void saveProjectSettings({ library: (e.target as HTMLInputElement).value.trim() || null });
$("#pick-library").onclick = () => void changeProjectSettings(api.pickLibrary);
$("#set-updates").onchange = (e) =>
  void saveProjectSettings({
    updates: (e.target as HTMLSelectElement).value as ProjectSettings["updates"],
  });
$("#set-objects").onchange = (e) =>
  void saveProjectSettings({
    objects: (e.target as HTMLSelectElement).value as ProjectSettings["objects"],
  });
$("#open-settings").onclick = () => void openSettings();
$("#slicer-banner-settings").onclick = () => void openSettings();
$("#settings-close").onclick = () => $<HTMLDialogElement>("#settings").close();
$("#settings-save").onclick = () => void saveSettings();
$("#open-exports").onclick = () =>
  void api
    .openExports()
    .catch((e: unknown) => toast("Cannot open the folder: " + errMsg(e), true, 6000));
showNote();
$("#note-close").onclick = hideNote;
$("#set-mode").onchange = showModeFields;
$("#set-slicer").onchange = () => void onSlicerChange();
$("#slicer-rescan").onclick = () => void rescanSlicers();
$("#update-restart").onclick = () => void relaunch();
$<HTMLInputElement>("#autosave-toggle").onchange = (e) =>
  void setAutoSave((e.target as HTMLInputElement).checked);

if (host) {
  document.documentElement.classList.add("embedded");
  // No folder dialog from a hidden process: the path can be typed.
  $<HTMLInputElement>("#set-library").readOnly = false;
  window.onslicerHost = host;
  host.ready().catch(() => {});
  api.onPending(onPending);
}

void (async () => {
  void checkForUpdate();
  void refreshSlicers();
  void loadProjects();
  // For the "automatic" setting; the settings dialog reads them again.
  api
    .getProjectSettings()
    .then((s) => {
      projectSettings = s;
      syncPoller();
    })
    .catch(() => {});
  api
    .getAutoSave()
    .then((on) => {
      autoSave = on;
      $<HTMLInputElement>("#autosave-toggle").checked = on;
      syncPoller();
    })
    .catch(() => {});
  let auth: AuthSettings;
  try {
    auth = await api.getAuthSettings();
  } catch (e) {
    toast("Cannot read the sign-in settings: " + errMsg(e), true, 6000);
    return;
  }
  authSettings = auth;
  applyPace(auth.checkPace);
  if (!authConfigured(auth)) {
    await openSettings();
    return;
  }
  await loadDocs();
  poller.start();
})();
