import { relaunch } from "@tauri-apps/plugin-process";
import { check } from "@tauri-apps/plugin-updater";
import * as api from "./api";
import { configFormHtml, picksFrom } from "./config";
import { NOT_RUNNING } from "./engine";
import { Host, type ApplyResult } from "./host";
import { Line, type Place } from "./line";
import { firstOf, noPictures, Offer } from "./offer";
import { ifFree, isLink, pickTarget, readsAtOnce } from "./pick";
import { problem, sendRows, sendTargets, sentText, type SendRow } from "./send";
import {
  addNote,
  label,
  type Note,
  partName,
  readNotes,
  refusals,
  type Shown,
  solved,
  unsaid,
  writeNotes,
} from "./notes";
import {
  besidePictures,
  comparePicture,
  type Comparison,
  cutPictures,
  firstPictures,
  isTooLarge,
  readStl,
  TooSlow,
} from "./picture";
import { Press } from "./press";
import { emptyText, filterProjects, projectHtml, updatable, usesDocument } from "./projects";
import {
  addAnswers,
  appliedText,
  mayBeThere,
  toKeep,
  closedText,
  CUT_LEGEND,
  REFUSED_LEGEND,
  notPictured,
  besideLegend,
  compareLegend,
  nextAnswers,
  notKept,
  partHtml,
  toSend,
  skippedYes,
  type Picked,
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
  CheckStatus,
  ConfigInputs,
  Configuration,
  Doc,
  DocsResult,
  Element,
  Part,
  PartShown,
  Pending,
  Pick,
  Picks,
  LibraryView,
  ProjectSettings,
  ProjectTool,
  ProjectUpdate,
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
  buildAuthInput,
  checksText,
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
  neverSignedIn,
  parseCallLimit,
  plural,
  refreshSummary,
  secretPlaceholder,
  selectedSlicer,
  noticeTime,
  setText,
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
          const open = { path: now.path, dirty: now.dirty };
          void api
            .setOpenProject(open)
            // As the library names it, which can be another path to the file.
            .then((path) => {
              if (hostProject === now && path) hostProject = { ...now, path };
            })
            .catch(() => {})
            .then(loadProjects);
        },
      },
    )
  : null;

let hostProject: { path: string | null; dirty: boolean } = { path: null, dirty: false };

const openInHost = (path: string): boolean => Boolean(host) && hostProject.path === path;

const SAVE_AND_CLOSE = "Save and close the project to update it.";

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
  const tell = (id: string, problem: string | null) => {
    $(id).hidden = !problem;
    $(id).textContent = problem ?? "";
  };
  tell("#menu-problem", p.menuProblem);
  tell("#tool-problem", p.toolProblem);
  if (p.picked) void takePicked(p.picked);
}

async function takePicked(pick: Pick): Promise<void> {
  const taken = api.takePicked().catch(() => {});
  const timer = setInterval(() => void api.pickOpen().catch(() => {}), 20_000);
  const seen = await showPicked(pick).catch(() => false);
  clearInterval(timer);
  // One that is not taken yet cannot be closed.
  await taken;
  api.pickClosed(!seen).catch(() => {});
}

const closed = (dlg: HTMLDialogElement): Promise<void> =>
  new Promise((r) => {
    if (dlg.open) dlg.addEventListener("close", () => r(), { once: true });
    else r();
  });

// What a pick must not get in the way of. Its own dialogs are among them: ask
// before each one opens.
const OTHERS = "#settings[open], #question[open], #send[open], #picked[open]";
const somethingOpen = () => document.querySelector(`${OTHERS}, #dlg[open]`) !== null;

function notOpened(): false {
  toast("Not opened: something else was open here. Close it, then send it again.", true, 8000);
  return false;
}

// Until the user is done with it. Any web page can cause a pick, so it closes
// and changes nothing that is open here. False if there was nothing to decide.
async function showPicked(pick: Pick): Promise<boolean> {
  const send = $<HTMLDialogElement>("#send");
  const auth = await ifFree(
    somethingOpen,
    async () => authSettings ?? (await api.getAuthSettings().catch(() => null)),
  );
  if (auth === undefined) return notOpened();
  if (asksToSignIn(auth)) return false;
  if (!readsAtOnce(auth) && !(await confirmPicked(pick))) return true;
  const opened = await openPick(pick);
  // Then the send screen comes later, from the same dialog, or not at all.
  if (opened === "choose")
    await Promise.race([
      closed($<HTMLDialogElement>("#dlg")),
      new Promise((r) => send.addEventListener("close", r, { once: true })),
    ]);
  if (opened) await closed(send);
  return Boolean(opened);
}

// Says what came, from its address alone. True if it may be read from Onshape.
async function confirmPicked(pick: Pick): Promise<boolean> {
  const dlg = $<HTMLDialogElement>("#picked");
  const name = docs.find((d) => d.id === pick.documentId)?.name;
  const rows = [
    ["Document", name ?? pick.documentId],
    ["Tab", pick.instance?.elementId ?? pick.elementId],
    ["Part", pick.partId],
  ];
  $("#picked-what").innerHTML = rows
    .filter(([, value]) => value)
    .map(([what, value]) => `<dt>${what}</dt><dd>${esc(value)}</dd>`)
    .join("");
  let load = false;
  $("#picked-load").onclick = () => {
    load = true;
    dlg.close();
  };
  dlg.showModal();
  await closed(dlg);
  return load;
}

async function openLink(text: string): Promise<void> {
  if (asksToSignIn(authSettings)) return;
  try {
    await openPick(await api.readLink(text));
  } catch (e) {
    toast(errMsg(e), true, 6000);
  }
}

// Opens the send screen for a pick, or as much of the way as Onshape tells:
// "choose" if the user has to choose a configuration first. Each step can take
// a while, and what the user opened meanwhile stays as it is.
async function openPick(pick: Pick): Promise<"send" | "choose" | false> {
  try {
    // As it is now, unless that uses up one of the limited calls.
    const listed = authSettings?.mode === "apiKey" && docs.find((d) => d.id === pick.documentId);
    const doc = await ifFree(
      somethingOpen,
      async () => listed || (await api.findDoc(pick.documentId)),
    );
    if (!doc) return notOpened();
    if (doc.workspaceId !== pick.workspaceId)
      throw new Error("That is a branch of the document. Only its main workspace can be used.");
    await openDoc(doc);
    if (currentDoc !== doc) return false;
    const gen = dlgGen;
    const target = pickTarget(
      pick,
      dlgEntries.map((e) => e.el.id),
    );
    const entry = dlgEntries.find((e) => e.el.id === target.tab);
    if (!entry?.box) throw new Error("There is nothing to print in that tab.");
    entry.row.scrollIntoView({ block: "center" });
    const known = await usePickedConfig(doc, entry, target.configuration);
    if (gen !== dlgGen) return false;
    if (!known) return "choose";
    if (!entry.parts && !(await loadParts(entry))) return false;
    const part = entry.parts?.find((p) => p.partId === target.item) ?? null;
    if (!(await openSend(entry, part))) return false;
    if (target.item && !part) toast("Onshape no longer lists that part. Choose here.", true, 6000);
    return "send";
  } catch (e) {
    toast(errMsg(e), true, 6000);
    return false;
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
let sendView: IntersectionObserver | null = null;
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
  setText(open, `${verb} and open`);
  setText(only, verb);
  const blocked = on === 0 || Boolean(projectTool?.missing);
  open.disabled = only.disabled = blocked;
}

// False if it did not open. Never changes one that is open.
async function openSend(entry: Entry, part: Part | null): Promise<boolean> {
  const doc = currentDoc;
  if (!doc) return false;
  const gen = dlgGen;
  // The whole list, so that a single part can still become more.
  if (!entry.parts && !(await loadParts(entry))) {
    const why = entry.unlisted ? `: ${entry.unlisted}` : "";
    if (gen === dlgGen) toast(`Cannot list the parts of this tab${why}`, true, 6000);
    return false;
  }
  let pictures: boolean;
  try {
    [projectTool, pictures] = await Promise.all([
      api.getProjectTool(),
      api.getSendPictures().catch(() => false),
      loadProjects(),
    ]);
  } catch (e) {
    toast(errMsg(e), true, 6000);
    return false;
  }
  if (gen !== dlgGen || document.querySelector(OTHERS)) return false;
  const rows = sendRows(entry.parts ?? []);
  if (!rows.length) {
    toast("Nothing in this tab can be printed", true, 5000);
    return false;
  }
  sending = { doc, el: entry.el, configuration: entry.config?.chosen ?? null, rows };
  const label = sending.configuration?.label;
  $("#send-title").textContent = `Send ${entry.el.name}${label ? ` (${label})` : ""} to a project`;
  $("#send-all-row").hidden = rows.length < 2;
  const pictured = pictures && rows.some(({ parts: [p] }) => p.thumbHref || p.source);
  $("#send-parts").innerHTML = rows
    .map((r, i) => {
      const on = !part || r.parts.some((p) => p.partId === part.partId);
      const count = r.parts.length > 1 ? `${r.parts.length}x ` : "";
      const note = r.note ? ` <span class="hint">${esc(r.note)}</span>` : "";
      return `<label><input type="checkbox" value="${i}"${on ? " checked" : ""} />${pictured ? '<span class="noimg"></span>' : ""}<span>${esc(count + r.name)}${note}</span></label>`;
    })
    .join("");
  sendView?.disconnect();
  $("#send-pictures").hidden = true;
  $("#send-pictures-note").hidden = true;
  $("#send .send-top").classList.toggle("pictured", pictured);
  if (pictured) showSendPictures(sending);
  updateMeta().catch(() => {});
  fillSendTargets(doc);
  sendError(projectTool.missing);
  updateSendForm();
  $<HTMLDialogElement>("#send").showModal();
  // It would stay where the list before it was left.
  $("#send-parts").scrollTop = 0;
  return true;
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

// What the host says became of each link. Null: a question was left open, and nothing
// changed. Then, and when there is no answer, all files go away again.
async function applyToOpen(
  type: "host.addParts" | "host.reloadLinked",
  payload: AddParts | ReloadLinked,
  ids: string[],
  name: string,
): Promise<ApplyResult[] | null> {
  if (!host) throw new Error("no host");
  const path = payload.projectPath;
  try {
    let answers: Answers | undefined;
    let results: ApplyResult[];
    for (;;) {
      const message = answers ? { ...payload, answers } : payload;
      const applied = await host.apply(type, message as AddParts & ReloadLinked);
      results = applied.results;
      const asked = applied.question && question(applied.question, true);
      if (!asked) break;
      const answer = await askQuestion(name, asked);
      if (!answer) {
        await api.finishStaged(path, [], ids);
        return null;
      }
      answers = { ...answers, ...toSend(answer) };
    }
    return results;
  } catch (e) {
    await api.finishStaged(path, [], ids);
    throw e;
  }
}

// The files of links that the host did not take go away again, but not of those that may
// be in the project. What it said is shown in any case, so an error is only one more line.
async function finishOpen(path: string, results: ApplyResult[]): Promise<string[]> {
  const of = (there: boolean) =>
    results.filter((r) => mayBeThere(r) === there).map((r) => r.linkId);
  const tell = () => api.finishStaged(path, of(true), of(false));
  try {
    // The same again does no harm: what the engine has done is off its list.
    await tell().catch((e: unknown) => (e === NOT_RUNNING ? tell() : Promise.reject(e)));
    return [];
  } catch (e) {
    return [errMsg(e)];
  }
}

// Only its file says which parts were deleted.
const SAVE_IF_DELETED = "If you deleted it, save the project and send it again.";

async function addToOpen(sent: Sent, staged: AddParts): Promise<void> {
  const names = new Map(
    staged.parts.map((p) => [String(p.link.id), fileName(p.file).replace(/\.stl$/i, "")]),
  );
  const to = fileName(staged.projectPath).replace(/\.3mf$/i, "");
  const answer = await applyToOpen("host.addParts", staged, [...names.keys()], to);
  const results = answer ?? [];
  const lines = toKeep(results, names, "added");
  // Before anything else that can fail.
  keepWarnings({ path: staged.projectPath, project: to, lines });
  const problems = answer ? await finishOpen(staged.projectPath, answer) : [];
  const { text, bad } = appliedText(results, names, "added");
  const rest = [
    ...sent.present.map((p) => `${p}: already there. ${SAVE_IF_DELETED}`),
    ...sent.failed.map((f) => `Not exported: ${f}`),
    ...problems,
  ];
  toast([text, ...rest].join("\n"), bad || sent.failed.length + problems.length > 0, 8000);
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
      else {
        const text = sentText(sent, "the open project");
        toast(
          `${text}\n${sent.present.length ? SAVE_IF_DELETED : ""}`.trim(),
          sent.failed.length > 0,
          8000,
        );
      }
      return;
    }
    const name = fileName(sent.path).replace(/\.3mf$/i, "");
    if (sent.outcome.kind === "done")
      keepWarnings({ path: sent.path, project: name, lines: sent.outcome.warnings });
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
// `toRead`: the part of it that stands nowhere else, for which it stays longer.
function toast(msg: string, isErr = false, ms = 3500, toRead = msg): void {
  const t = $("#toast");
  t.textContent = msg;
  t.className = "show" + (isErr ? " err" : "");
  // Above an open window, too: what is shown last is on top.
  if ("showPopover" in t) {
    if (t.matches(":popover-open")) t.hidePopover();
    t.showPopover();
  }
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.className = ""), noticeTime(toRead, ms));
}

// Behind all windows, and not drawn again when they are closed.
const START_PAGE: Place = { front: 0, isOpen: () => true };

// Whether the documents were asked for, or cannot be yet. Before, nothing is said about them.
let answered = false;
let signInUnread = false;

function showEmpty(): void {
  const line = $("#empty");
  line.textContent = signInUnread
    ? "The saved sign-in could not be read, so your documents are not shown. " +
      "Hit \u27F3 Refresh to try again, or sign in again in Settings."
    : "No documents. Hit \u27F3 Refresh to fetch from Onshape.";
  const hasSome = $("#grid").childElementCount > 0;
  line.hidden = view !== "docs" || hasSome || !answered || isFirst();
}

function render(): void {
  const shown = filterDocs(docs, $<HTMLInputElement>("#search").value);
  const grid = $("#grid");
  grid.innerHTML = "";
  for (const d of shown) {
    const card = document.createElement("div");
    card.className = "card";
    card.innerHTML = `
      <div class="noimg">\u2026</div>
      <div class="info"><div class="name">${esc(d.name)}</div><div class="date">${fmtDate(d.modifiedAt)}</div></div>`;
    fillThumb(card, () => api.getThumb(d, START_PAGE));
    card.onclick = () => void openDoc(d);
    const btn = projectsButton(d);
    if (btn) card.querySelector(".info")?.appendChild(btn);
    grid.appendChild(card);
  }
  showEmpty();
}

// Swaps the card's `.noimg` placeholder for the loaded image, or says there
// is none.
function fillThumb(
  card: HTMLElement,
  load: () => Promise<string | null>,
  none = "no preview",
): void {
  const placeholder = card.querySelector<HTMLElement>(".noimg");
  if (!placeholder) return;
  const noPreview = () => (placeholder.textContent = none);
  load()
    .then((url) => {
      if (!url) return noPreview();
      const img = document.createElement("img");
      img.src = url;
      img.alt = "";
      placeholder.replaceWith(img);
    })
    .catch(() => {
      noPreview();
      metaSoon();
    });
}

let docsMeta = "";
let metaTimer: ReturnType<typeof setTimeout> | undefined;
// Many pictures can fail together.
function metaSoon(): void {
  clearTimeout(metaTimer);
  metaTimer = setTimeout(() => void updateMeta().catch(() => {}), 200);
}

// The line about a pause must not outlast it.
let pauseTimer: ReturnType<typeof setTimeout> | undefined;

async function updateMeta(): Promise<void> {
  const c = await api.getCallStats();
  const since = c.since ? ` since ${fmtDate(c.since)}` : "";
  const meta = $("#meta");
  meta.textContent = `${docsMeta} \u00b7 API calls: ${c.session} this session, ${c.total} total`;
  meta.title =
    `${c.total} API calls counted by onslicer${since}. ` +
    "Authoritative count: cad.onshape.com/user/developer";
  clearTimeout(pauseTimer);
  if (c.pausedSecs)
    pauseTimer = setTimeout(() => void updateMeta().catch(() => {}), 1000 * c.pausedSecs + 100);
  // Once for all pictures of a page, for as long as Onshape is asked for none. It covers
  // what is at the lower edge.
  press.whenReleased("no pictures", () => {
    const refusal = noPictures(c);
    for (const line of document.querySelectorAll<HTMLElement>(".no-pictures")) {
      line.hidden = !refusal;
      setText(line, refusal?.text ?? "");
    }
  });
}

function showDocs(data: DocsResult): void {
  docs = data.items;
  // Keep the open dialog's doc current, so its next refresh compares against
  // the latest modifiedAt.
  const open = currentDoc;
  if (open) currentDoc = docs.find((d) => d.id === open.id) ?? open;
  const v = appVersion ? `v${appVersion} \u00b7 ` : "";
  docsMeta = `${v}${plural(docs.length, "doc")} \u00b7 ${data.fromCache ? "cached" : "fresh"} ${fmtWhen(data.fetchedAt)}`;
  press.whenReleased("list", renderView);
}

async function refreshProjects(): Promise<void> {
  const btn = $<HTMLButtonElement>("#refresh");
  btn.disabled = true;
  try {
    const checked = await api.checkProjects();
    tryGivenUpAgain();
    showLibrary(checked);
    const count = updateKeys(library?.projects ?? []).length;
    // Those go in now, and that is said when it is done.
    if (count && projectSettings?.updates === "automatic") return;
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
    [answered, signInUnread] = [true, false];
    showDocs(data);
    if (refresh !== "none") toast(refreshSummary(data.changed, data.newCalls));
  } catch (e) {
    toast("Failed to load documents: " + errMsg(e), true, 6000);
    answered = true;
    showEmpty();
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
  $("#projects").hidden = !projects;
  $<HTMLInputElement>("#search").placeholder = projects
    ? "Search projects and sources..."
    : "Filter, or paste a link...";
  renderView();
  if (!projects) return;
  void loadProjects();
  api.lookAtProjects().catch(() => {});
}

// Nobody has signed in here yet, so there is nothing to show of Onshape.
const isFirst = (): boolean =>
  view === "docs" && !docs.length && authSettings !== null && neverSignedIn(authSettings);

function showWelcome(): void {
  const box = $("#welcome");
  const wasHidden = box.hidden;
  box.hidden = !isFirst();
  showNote();
  showEmpty();
  if (box.hidden || !wasHidden) return;
  const canvases = [...box.querySelectorAll("canvas")];
  try {
    const { width, height } = canvases[0] ?? { width: 0, height: 0 };
    firstPictures(width, height)?.forEach((p, i) => putPicture(canvases[i], p));
  } catch {
    // The lines below them say the same.
    canvases.forEach((c) => c.remove());
  }
}

// True when it asked for a sign-in, as nothing can be read from Onshape without one.
function asksToSignIn(auth: AuthSettings | null): boolean {
  if (!auth || !neverSignedIn(auth)) return false;
  toast("Sign in to Onshape first, then try again.", true, 8000);
  void openSettings();
  return true;
}

function renderView(): void {
  showWelcome();
  if (view === "docs") return render();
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
  library = next;
  const count = updatable(library.projects);
  const badge = $("#update-count");
  badge.hidden = count === 0;
  badge.textContent = String(count);
  badge.title = `${plural(count, "project")} with updates`;
  press.whenReleased("list", renderView);
  showInProjects();
  const left = solved(notes, library.projects);
  if (left !== notes) showNotes(left);
  tryNotesAgain();
}

// In the window of a document: how many projects were made from it.
function showInProjects(): void {
  const using = currentDoc ? projectsUsing(currentDoc) : 0;
  const button = $("#dlg-projects");
  setText(button, `In ${plural(using, "project")}`);
  button.hidden = using === 0;
}

// ---------- updating projects ----------

// Updates the user was told about, or that were there at the start.
let seenUpdates: Set<string> | null = null;
const updating = new Set<string>();

function tellNews(): void {
  const now = updateKeys(library?.projects ?? []);
  const seen = (seenUpdates ??= new Set(now));
  const news = now.filter((k) => !seen.has(k));
  news.forEach((k) => seen.add(k));
  // The program around the page says so itself, also when this is hidden.
  if (host || !news.length || projectSettings?.updates === "automatic") return;
  toast(`${plural(news.length, "part")} in your projects changed in Onshape`, false, 6000);
}

let notes: Note[] = [];

function showNotes(next: Note[]): void {
  notes = next;
  writeNotes(sessionStorage, notes);
  press.whenReleased("notes", drawNotes);
}

function drawNotes(): void {
  const box = $("#notes");
  box.hidden = !notes.length;
  box.replaceChildren(
    ...notes.map((note) => {
      const row = document.createElement("div");
      const said = document.createElement("div");
      const text = document.createElement("span");
      text.textContent = [`${note.project}:`, ...note.lines, ...(note.refused ?? [])].join("\n");
      said.append(text);
      const shown = document.createElement("div");
      shown.className = "shown";
      const { pictures: cuts = [], refusedPictures: refused } = note;
      const flat = cuts.filter((c) => c.plane);
      if (flat.length) shown.append(shownParts(note.path, flat, CUT_LEGEND));
      if (flat.length < cuts.length) {
        const why = document.createElement("div");
        why.textContent = notPictured(cuts.filter((c) => !c.plane));
        shown.append(why);
      }
      if (refused?.length) shown.append(shownParts(note.path, refused, REFUSED_LEGEND));
      if (shown.hasChildNodes()) said.append(shown);
      const close = document.createElement("button");
      close.textContent = "Dismiss";
      close.onclick = () => showNotes(notes.filter((n) => n !== note));
      row.append(said, close);
      return row;
    }),
  );
}

// What was drawn for the notes, or the words in its place: they are made again whenever
// one is added or dismissed.
const partsDrawn = new Map<string, Promise<Uint8ClampedArray<ArrayBuffer> | string>>();

function drawShown(path: string, { link, sig, plane }: Shown) {
  const key = [path, link, sig, JSON.stringify(plane)].join("\n");
  const draw = async () => {
    const mesh = await api.getKeptMesh(path, link, sig);
    // An open project can have it before its file does.
    if (!mesh.byteLength) throw new Error("not the version in the file");
    const cut = { planes: plane ? [plane] : [], sides: true };
    if (isTooLarge(mesh)) return TOO_LONG;
    const pictures = await timed(key, () => cutPictures(mesh, [cut], CHANGE.width, CHANGE.height));
    // The page moves before the next one.
    await new Promise((r) => setTimeout(r));
    return pictures?.[0] ?? (readStl(mesh) ? TOO_LONG : NO_PREVIEW);
  };
  const failed = (e: unknown) => {
    // It may work the next time.
    partsDrawn.delete(key);
    return e instanceof TooSlow ? TOO_LONG : NO_PREVIEW;
  };
  if (givenUp(key)) return Promise.resolve(TOO_LONG);
  // Remembered when the note is gone, too.
  const place: Place = { front: 1, isOpen: () => true };
  const drawn = partsDrawn.get(key) ?? changes.ask(place, draw).catch(failed);
  partsDrawn.set(key, drawn);
  for (const old of partsDrawn.keys()) if (partsDrawn.size > 60) partsDrawn.delete(old);
  return drawn;
}

// Places in the notes without a picture, to be looked at again with the next list.
const unpictured = new Set<() => void>();

function tryNotesAgain(): void {
  const again = [...unpictured];
  unpictured.clear();
  again.forEach((draw) => draw());
}

// The parts of a note, above `text`. Their places are there at once and stay, also when
// nothing can be drawn: the buttons of the list below must not move.
function shownParts(path: string, parts: Shown[], text: string): HTMLElement {
  const box = document.createElement("div");
  const legend = document.createElement("span");
  legend.textContent = text;
  const without = new Set<Shown>();
  for (const part of parts) {
    const figure = document.createElement("figure");
    figure.innerHTML = `${canvasHtml(CHANGE)}<figcaption>${esc(part.name)}</figcaption>`;
    box.append(figure);
    const canvas = figure.querySelector("canvas") as HTMLCanvasElement;
    const draw = async () => {
      const picture = await drawShown(path, part);
      if (typeof picture !== "string") {
        putPicture(canvas, picture);
        without.delete(part);
      } else {
        sayNoPreview(canvas, picture);
        without.add(part);
        unpictured.add(() => canvas.isConnected && void draw());
      }
      // It speaks of pictures, and keeps its place without any.
      legend.style.visibility = without.size === parts.length ? "hidden" : "";
    };
    void draw();
  }
  box.append(legend);
  return box;
}

function keepWarnings(note: Note): void {
  const next = addNote(notes, note);
  if (next !== notes) showNotes(next);
}

async function updateProject(p: ProjectView): Promise<void> {
  if (updating.has(p.path)) return;
  updating.add(p.path);
  renderView();
  // What is refused is said again after each answer.
  const warnings = new Set<string>();
  let refused: string[] | undefined;
  let refusedPictures: Shown[] | undefined;
  const cuts = new Map<string, Shown>();
  const named = (part: PartShown): Shown => ({ ...part, ...partName(p.links, part.link) });
  const look = ({ warnings: said, cuts: made = [] }: ProjectUpdate) => {
    said.forEach((w) => warnings.add(w));
    for (const cut of made) {
      const key = JSON.stringify([cut.link, cut.sig, cut.plane]);
      const lines = [...(cuts.get(key)?.lines ?? []), ...cut.lines];
      cuts.set(key, { ...named(cut), lines });
    }
  };
  try {
    if (openInHost(p.path)) return await updateOpen(p);
    let answers: Answers = {};
    let done = await api.updateProject(p.path, answers);
    // There can be more questions; the tool wants all answers together.
    look(done);
    let { updated } = done;
    for (let asked; (asked = question(done.outcome));) {
      const answer = await askQuestion(p.name, asked, meshesOf(p.path));
      if (!answer) {
        const text = closedText(updated, p.name, answers);
        if (text) toast(text, false, 8000);
        return;
      }
      const again = skippedYes(answers, answer);
      if (again) warnings.add(again);
      answers = { ...nextAnswers(answers, answer), projectState: done.projectState };
      done = await api.updateProject(p.path, answers);
      look(done);
      updated += done.updated;
    }
    refused = refusals(done);
    refusedPictures = done.refusedParts?.map(named);
    refused?.forEach((w) => warnings.delete(w));
    const { text, bad } = updatedText({ ...done, updated }, p.name);
    const rest = unsaid(text, [...warnings, ...(refused ?? [])]);
    toast(text, bad, text.includes("\n") ? 12000 : 5000, rest);
  } finally {
    const project = label(p, library?.projects ?? []);
    const pictures = cuts.size ? [...cuts.values()] : undefined;
    const lines = [...warnings];
    keepWarnings({ path: p.path, project, lines, refused, pictures, refusedPictures });
    updating.delete(p.path);
    await loadProjects();
  }
}

// The host reloads the parts itself.
async function updateOpen(p: ProjectView): Promise<void> {
  if (!host?.can("host.reloadLinked")) throw new Error(SAVE_AND_CLOSE);
  const staged = await api.stageUpdate(p.path);
  const ids = staged.updates.map((u) => u.linkId);
  const results = await applyToOpen("host.reloadLinked", staged, ids, p.name);
  if (!results) return;
  const names = new Map(p.links.map((l) => [l.id, l.source.part_name]));
  const isDone = results.every((r) => r.ok);
  const name = label(p, library?.projects ?? []);
  const refused = isDone ? [] : undefined;
  const lines = toKeep(results, names, "updated");
  // Before anything else that can fail.
  keepWarnings({ path: p.path, project: name, lines, refused });
  const problems = await finishOpen(p.path, results);
  const { text, bad } = appliedText(results, names, "updated");
  toast([text, ...problems].join("\n"), bad || problems.length > 0, 8000);
}

// In view as long as any picture is there, also when the list is scrolled.
function showAbout(asked: Question): void {
  const line = $("#question-pictures");
  line.textContent = asked.pictures ?? "";
  line.hidden = !asked.pictures || !document.querySelector("#question-parts canvas");
  // It keeps its place, as the buttons are below it.
  const none = !document.querySelector("#question-parts dl.pictured:not(.unpictured)");
  line.style.visibility = none ? "hidden" : "";
}

const PICTURE = { width: 400, height: 208 };

const canvasHtml = ({ width, height }: { width: number; height: number }) =>
  `<canvas width="${width}" height="${height}" aria-hidden="true"></canvas>`;

function putPicture(canvas: HTMLCanvasElement, pixels: Uint8ClampedArray<ArrayBuffer>): void {
  const pen = canvas.getContext("2d");
  if (!pen) throw new Error("nothing to draw with");
  pen.putImageData(new ImageData(pixels, canvas.width, canvas.height), 0, 0);
}

const NO_PREVIEW = "no preview";
const TOO_LONG = "too long to draw";

function sayNoPreview(canvas: HTMLCanvasElement, why = NO_PREVIEW): void {
  const pen = canvas.getContext("2d");
  if (!pen) return;
  pen.clearRect(0, 0, canvas.width, canvas.height);
  const { color, fontFamily } = getComputedStyle(canvas);
  Object.assign(pen, { fillStyle: color, font: `22px ${fontFamily}`, textAlign: "center" });
  pen.fillText(why, canvas.width / 2, canvas.height / 2);
}

// The meshes of the links of one project: as it has them, and as they would be.
interface Meshes {
  kept: (link: string) => Promise<ArrayBuffer>;
  next: (link: string) => Promise<ArrayBuffer>;
}

const meshesOf = (path: string): Meshes => ({
  kept: (link) => api.getKeptMesh(path, link),
  next: (link) => api.getNewMesh(path, link),
});

// Puts the pictures of a question into the places that are kept for them. Without
// the meshes these stay empty: nothing in the question moves under the pointer.
async function drawPart(
  box: HTMLElement,
  part: Question["parts"][number],
  meshes: Meshes,
): Promise<void> {
  const canvases = [...box.querySelectorAll("canvas")];
  const { width, height } = PICTURE;
  const link = part.link ?? "";
  try {
    if (part.compare) {
      const [kept, next] = await Promise.all([meshes.kept(link), meshes.next(link)]);
      const seen = comparePicture(kept, next, width, height);
      if (!seen) throw new Error("nothing to draw");
      seen.pictures.forEach((p, i) => putPicture(canvases[i], p));
      const legend = box.querySelector<HTMLElement>(".legend");
      if (!legend) return;
      legend.style.minHeight = `${legend.getBoundingClientRect().height}px`;
      legend.textContent = compareLegend(seen.changed);
      return;
    }
    const cuts = (part.options ?? []).flatMap((o) => (o.cut ? [o.cut] : []));
    const pictures = cutPictures(await meshes.kept(link), cuts, width, height);
    if (!pictures) throw new Error("nothing to draw");
    pictures.forEach((p, i) => putPicture(canvases[i], p));
  } catch {
    box.classList.add("unpictured");
    canvases.forEach((c) => sayNoPreview(c));
  }
}

// Null when the user closes it without an answer. `meshes`: for pictures.
async function askQuestion(name: string, asked: Question, meshes?: Meshes): Promise<Picked | null> {
  const dlg = $<HTMLDialogElement>("#question");
  $("#question-title").textContent = `Update ${name}`;
  $("#question-text").textContent = asked.text;
  const drawn = (part: Question["parts"][number]) =>
    Boolean(meshes && (part.legend || part.compare));
  // The label says the same as the picture.
  const canvas = canvasHtml(PICTURE);
  $("#question-parts").innerHTML = asked.parts
    .map((part, n) => partHtml(part, n, drawn(part) ? canvas : ""))
    .join("");
  showAbout(asked);
  let answer: Picked | null = null;
  const problem = $("#question-problem");
  problem.hidden = true;
  $("#question-1").hidden = asked.choices.length < 2;
  asked.choices.forEach((choice, i) => {
    const button = $(`#question-${i}`);
    button.textContent = choice.label;
    button.onclick = () => {
      const picked = [...dlg.querySelectorAll<HTMLInputElement>("#question-parts input:checked")];
      const options = asked.parts.filter((part) => part.options && !choice.forAll);
      const given = options
        .map((part, at) => part.options?.[Number(picked[at].value)].answers ?? {})
        .reduce(addAnswers, choice.answers);
      const why = notKept(asked, given);
      problem.hidden = !why;
      problem.textContent = why;
      if (why) return;
      answer = given;
      dlg.close();
    };
  });
  // Something else may have been opened during a slow update.
  await closed($<HTMLDialogElement>("#settings"));
  dlg.showModal();
  // Only now: the question does not wait for them.
  const boxes = [...dlg.querySelectorAll<HTMLElement>("#question-parts dl")];
  asked.parts.forEach((part, i) => {
    if (meshes && drawn(part))
      void drawPart(boxes[i], part, meshes).then(() => boxes[i].isConnected && showAbout(asked));
  });
  await closed(dlg);
  return answer;
}

let openings = 0;
// How often the page goes on by itself after a pause that Onshape wanted: with a sign-in it
// would ask again after each one for as long as it is open.
const GOES_ON = 2;

// The pictures of the parts that can be sent, for the rows in view: what is on this
// computer, else from Onshape. Where its calls are limited, only after a click. `wentOn`:
// how often it was called again for the same opening.
function showSendPictures(opened: Sending, wentOn = 0): void {
  const { doc, el, configuration, rows } = opened;
  const list = $("#send-parts");
  const button = $<HTMLButtonElement>("#send-pictures");
  const note = $("#send-pictures-note");
  const parts = new Map(
    [...list.querySelectorAll<HTMLElement>("label")].map((row, i) => [row, rows[i].parts[0]]),
  );
  const atOnce = readsAtOnce(authSettings);
  const offer = new Offer<HTMLElement>(async () => noPictures(await api.getCallStats()));
  const checked = offer.check();
  const looked = new Set<HTMLElement>();
  let asking = 0;
  const page: Place = {
    front: 2,
    isOpen: () => sending === opened && $<HTMLDialogElement>("#send").open,
  };
  const askNow = async (part: Part) => {
    // Nobody sees it any more.
    if (!page.isOpen()) return null;
    asking++;
    try {
      return await api.getItemThumb(doc, el, part, page);
    } finally {
      if (!--asking) updateMeta().catch(() => {});
    }
  };
  const ask = async (part: Part) => {
    try {
      return await offer.unlessRefused(() => askNow(part));
    } finally {
      if (offer.refusal) showOffer();
    }
  };
  // By opening: the last change of one must not take the place of the next one's while a
  // button of the mouse is held.
  const opening = ++openings;
  const change = `send pictures ${opening}`;
  let pause: ReturnType<typeof setTimeout> | undefined;
  // The pause is over, and the user has to say that it goes on.
  let waits = false;
  // As if the page was opened again; rows with a picture keep it.
  const again = () => {
    if (sending !== opened || opening !== openings) return;
    sendView?.disconnect();
    showSendPictures(opened, wentOn + 1);
  };
  const pauseOver = () => {
    // With keys nothing is asked for without a click anyway.
    if (!atOnce || wentOn < GOES_ON) return again();
    waits = true;
    showOffer();
  };
  // Label and click are changed together: a click costs what the button says.
  const showOffer = () =>
    press.whenReleased(change, () => {
      // A slow look for a picture can end after the page was opened for something else.
      if (sending !== opened || opening !== openings) return;
      const now = offer.now();
      button.hidden = !now && !waits;
      note.hidden = !offer.refusal || waits;
      setText(note, offer.refusal?.short ?? "");
      note.title = offer.refusal?.text ?? "";
      if (offer.refusal?.overIn) pause ??= setTimeout(pauseOver, offer.refusal.overIn);
      if (waits) {
        setText(button, "Show pictures (Onshape had too many requests)");
        button.onclick = again;
      }
      if (!now) return;
      setText(button, now.label);
      button.onclick = () => {
        offer.taken(now.rows);
        for (const row of now.rows) {
          const part = parts.get(row);
          if (part) fillThumb(row, () => ask(part), "");
        }
        showOffer();
      };
    });
  const look = (row: HTMLElement, part: Part) =>
    fillThumb(
      row,
      async () => {
        const chosen = configuration ?? { value: "", label: "" };
        const here = await firstOf([
          () => api.getThumbHere(doc, el, part),
          () => api.getDrawnPart(doc, el, chosen, part, drawMesh),
        ]);
        if (here) return here;
        await checked;
        if (atOnce) return ask(part);
        if (!part.thumbHref) return null;
        offer.missing(row, api.partPicture(doc, el, part));
        showOffer();
        return null;
      },
      "",
    );
  sendView = new IntersectionObserver(
    (seen) => {
      for (const { target, isIntersecting } of seen) {
        const row = target as HTMLElement;
        const part = parts.get(row);
        offer.view(row, isIntersecting);
        if (!part || !isIntersecting || looked.has(row)) continue;
        looked.add(row);
        look(row, part);
      }
      showOffer();
    },
    // One row more on both sides; not where the user has to be told what is in view.
    { root: list, rootMargin: atOnce ? "40px 0px" : "0px" },
  );
  for (const row of parts.keys()) sendView.observe(row);
}

// A picture of a mesh as a file; empty when it cannot be drawn.
async function drawMesh(mesh: ArrayBuffer): Promise<ArrayBuffer> {
  const { width, height } = PICTURE;
  const pictures = cutPictures(mesh, [{ planes: [], sides: false }], width, height);
  if (!pictures) return new ArrayBuffer(0);
  const canvas = document.createElement("canvas");
  Object.assign(canvas, { width, height });
  putPicture(canvas, pictures[0]);
  const png = await new Promise<Blob | null>((done) => canvas.toBlob(done));
  return png ? png.arrayBuffer() : new ArrayBuffer(0);
}

// How often a drawing took too long. That can have been the moment, so it is tried again,
// but only once, as the page stands still meanwhile, and once more after each Refresh.
const slow = new Map<string, number>();
const givenUp = (key: string) => (slow.get(key) ?? 0) > 1;

function tryGivenUpAgain(): void {
  for (const key of slow.keys()) if (givenUp(key)) slow.set(key, 1);
}

async function timed<T>(key: string, draw: () => T | Promise<T>): Promise<T> {
  try {
    return await draw();
  } catch (e) {
    if (e instanceof TooSlow) slow.set(key, (slow.get(key) ?? 0) + 1);
    throw e;
  }
}

// Parts that cannot be drawn at all, by the key of `drawFirst`. A new try would end the same.
const undrawable = new Set<string>();

// A project that the slicer has not saved yet has no picture of its own: its first
// part then. Empty when there is none that can be drawn; fails when the next try may
// end another way.
async function drawFirst(p: ProjectView): Promise<ArrayBuffer> {
  let failed: unknown = null;
  for (const link of p.links.slice(0, 3)) {
    const key = ["first", p.path, p.modifiedMs, link.id].join("\n");
    if (undrawable.has(key)) continue;
    if (givenUp(key)) {
      failed ??= new TooSlow();
      continue;
    }
    const mesh = await api.getKeptMesh(p.path, link.id).catch((e: unknown) => {
      failed = e;
      return null;
    });
    if (!mesh) continue;
    const picture = await timed(key, () => drawMesh(mesh)).catch((e: unknown) => {
      failed = e;
      return null;
    });
    if (picture?.byteLength) return picture;
    if (picture) undrawable.add(key);
  }
  if (failed) throw failed;
  return new ArrayBuffer(0);
}

const CHANGE = { width: 320, height: 192 };
// Null without both meshes. That is no reason to say anything: they were never here.
type Seen = Comparison | "tooLong" | null;
// What was drawn already, as the list is made again often; the newest last.
const changesDrawn = new Map<string, Seen>();
// One after the other, and none for a list that is gone by then.
const changes = new Line(() => 1);
// A large part takes a moment to draw, so the project list only draws what is in view.
const comesIntoView = new WeakMap<globalThis.Element, () => void>();
const projectsInView = new IntersectionObserver((seen, observer) => {
  for (const { target, isIntersecting } of seen) {
    if (!isIntersecting) continue;
    observer.unobserve(target);
    comesIntoView.get(target)?.();
  }
});

const inView = (e: HTMLElement): Promise<void> =>
  new Promise((come) => {
    comesIntoView.set(e, come);
    projectsInView.observe(e);
  });

// What an update of a part would change, below its line in the list: the part as the project
// has it, and the version that waits.
function showChange(box: HTMLElement, p: ProjectView): void {
  const link = p.links.find((l) => l.id === box.dataset.change);
  if (!link) return;
  const key = [p.path, p.modifiedMs, link.id, link.sig, link.newest].join("\n");
  const show = (seen: Seen) => {
    if (!seen) return press.whenReleased(`change ${key}`, () => box.remove());
    if (seen === "tooLong") {
      return press.whenReleased(`change ${key}`, () => {
        box.classList.add("unpictured");
        box.textContent = "No pictures: drawing this part would take too long.";
      });
    }
    const legend = besideLegend(seen.changed, seen.pictures.length, seen.marked);
    const figure = (_: unknown, i: number) =>
      `<figure>${canvasHtml(CHANGE)}<figcaption>${i % 2 ? "New" : "Old"}</figcaption></figure>`;
    box.innerHTML = `${seen.pictures.map(figure).join("")}<span>${esc(legend)}</span>`;
    box.querySelectorAll("canvas").forEach((c, i) => putPicture(c, seen.pictures[i]));
  };
  const drawn = changesDrawn.get(key);
  if (drawn !== undefined) return show(drawn);
  const draw = async () => {
    const meanwhile = changesDrawn.get(key);
    if (meanwhile !== undefined) return show(meanwhile);
    if (givenUp(key)) return show("tooLong");
    const { kept, next } = meshesOf(p.path);
    const meshes = await Promise.all([kept(link.id), next(link.id)]).catch(() => null);
    // Read again when the list is made the next time.
    if (!meshes) return show(null);
    const none = () => (meshes.every((m) => isTooLarge(m) || readStl(m)) ? "tooLong" : null);
    const pictures = () => besidePictures(...meshes, CHANGE.width, CHANGE.height);
    let seen: Seen;
    try {
      seen = (await timed(key, pictures)) ?? none();
      changesDrawn.set(key, seen);
    } catch (e) {
      // Not remembered, as it can have been the moment.
      seen = e instanceof TooSlow ? "tooLong" : null;
    }
    for (const old of changesDrawn.keys()) if (changesDrawn.size > 60) changesDrawn.delete(old);
    show(seen);
    await new Promise((r) => setTimeout(r));
  };
  const list: Place = { front: 0, isOpen: () => box.isConnected };
  void inView(box)
    .then(() => changes.ask(list, draw))
    .catch(() => {});
}

function renderProjects(): void {
  const list = $("#project-list");
  list.innerHTML = "";
  projectsInView.disconnect();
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
    fillThumb(row, async () => {
      const saved = await api.getProjectThumb(p.path, p.modifiedMs);
      if (saved) return saved;
      await inView(row);
      const url = await api.getDrawnThumb(p.path, p.modifiedMs, () => drawFirst(p));
      if (url) row.title = "The project has no picture that can be shown: this is one of its parts";
      return url;
    });
    row.querySelectorAll<HTMLElement>("[data-change]").forEach((e) => showChange(e, p));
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
  $<HTMLInputElement>("#set-library").value = s.library ?? library?.library ?? "";
  $<HTMLSelectElement>("#set-updates").value = s.updates;
  $<HTMLSelectElement>("#set-objects").value = s.objects;
}

async function changeProjectSettings(change: () => Promise<ProjectSettings>): Promise<void> {
  // The press that leaves a field also starts this, so nothing moves under it.
  const show = (error: string) =>
    press.whenReleased("settings", () => {
      const box = $("#projects-error");
      box.textContent = error;
      box.hidden = !error;
    });
  try {
    showProjectSettings(await change());
    show("");
    await loadProjects();
  } catch (e) {
    show(errMsg(e));
  }
}

async function changeSendPictures(on: boolean): Promise<void> {
  try {
    await api.setSendPictures(on);
  } catch (e) {
    toast("Cannot save the setting: " + errMsg(e), true, 6000);
    await showPictureSetting();
  }
}

async function showPictureSetting(): Promise<void> {
  const on = await api.getSendPictures();
  $<HTMLSelectElement>("#set-send-pictures").value = on ? "on" : "off";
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
// last save or print.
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

// ---------- what the program finds in Onshape by itself ----------

let checks: CheckStatus | null = null;

function showChecks(now: CheckStatus): void {
  const before = checks;
  checks = now;
  staleKeys = new Set(now.stale);
  applyStale();
  press.whenReleased("problems", () => {
    const box = $("#project-problems");
    box.hidden = !now.error;
    box.textContent = now.error ?? "";
  });
  // What was there when the page came is no news.
  if (before && now.done && now.done !== before.done) toast(now.done, false, 6000);
  void loadProjects().then(tellNews);
  if (now.lastCheck !== before?.lastCheck) void readDocsAgain();
  updateMeta().catch(() => {});
  if ($<HTMLDialogElement>("#settings").open) void renderChecks();
}

// The list the check just read; not from Onshape.
async function readDocsAgain(): Promise<void> {
  if (!docs.length) return;
  const now = await api.getDocs("none").catch(() => null);
  const state = (all: Doc[]) => all.map((d) => `${d.id} ${d.modifiedAt}`).join();
  if (now && state(now.items) !== state(docs)) showDocs(now);
}

async function renderChecks(): Promise<void> {
  const { requests } = await api.getCallStats();
  $("#checks").textContent = checksText(checks, requests);
}

// ---------- auto-save ----------

async function setAutoSave(on: boolean): Promise<void> {
  try {
    await api.setAutoSave(on);
  } catch (e) {
    $<HTMLInputElement>("#autosave-toggle").checked = !on;
    toast("Cannot save the auto-save setting: " + errMsg(e), true, 6000);
  }
}

const press = new Press();
addEventListener("pointerdown", () => press.down(), true);
for (const over of ["pointerup", "pointercancel"] as const)
  addEventListener(over, () => press.up(), true);
// Released outside of the page. Not `true`: a field that is left is no reason.
addEventListener("blur", () => press.up());
addEventListener("pointermove", (e) => e.buttons || press.up(), true);

// Native window focus; without it, the webview's own focus events.
api.onFocus((focused) => {
  // The slicer may have saved a project meanwhile.
  if (focused) void loadProjects();
});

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
  // Why its parts could not be listed the last time.
  unlisted?: string;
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

const dlgPlace = (d: Doc): Place => ({
  front: 1,
  isOpen: () => $<HTMLDialogElement>("#dlg").open && currentDoc?.id === d.id,
});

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
  showInProjects();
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
    lazyThumb(card, () => api.getItemThumb(d, el, null, dlgPlace(d)));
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
    lazyThumb(card, () => api.getItemThumb(doc, entry.el, p, dlgPlace(doc)));
    grid.appendChild(card);
    entry.partRows.push({ p, row: card });
  }
}

async function loadParts(entry: Entry): Promise<boolean> {
  const gen = dlgGen;
  const box = entry.box;
  if (!box || !currentDoc) return false;
  box.innerHTML = '<div style="padding:8px 12px"><span class="spin"></span></div>';
  entry.unlisted = "";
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
    entry.unlisted = errMsg(e);
    box.innerHTML = `<div style="padding:8px 12px;color:#e74c3c">${esc(entry.unlisted)}</div>`;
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

function signedInWith(s: AuthSettings): void {
  authSettings = s;
  signInUnread = false;
  api.setSignedIn(readsAtOnce(s));
  showWelcome();
}

function fillAuthForm(s: AuthSettings): void {
  signedInWith(s);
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
    renderChecks().catch(() => {}),
    changeProjectSettings(api.getProjectSettings),
    showPictureSetting().catch(() => {}),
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
  const hidden = view !== "docs" || isFirst() || localStorage.getItem(NOTE_HIDDEN) === "1";
  $("#note").hidden = hidden;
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
$("#picked-close").onclick = () => $<HTMLDialogElement>("#picked").close();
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
$("#set-send-pictures").onchange = (e) => {
  const box = e.target as HTMLSelectElement;
  void changeSendPictures(box.value === "on");
};
$("#set-objects").onchange = (e) =>
  void saveProjectSettings({
    objects: (e.target as HTMLSelectElement).value as ProjectSettings["objects"],
  });
$("#welcome button").onclick = () => void openSettings();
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
  // What this page had open before it was loaded again is gone.
  void api
    .pickClosed(false)
    .catch(() => {})
    .then(() => api.onPending(onPending));
}

void (async () => {
  void checkForUpdate();
  void refreshSlicers();
  showNotes(readNotes(sessionStorage));
  api.onChecks(showChecks);
  // For the "automatic" setting; the settings dialog reads them again.
  api
    .getProjectSettings()
    .then((s) => {
      projectSettings = s;
    })
    .catch(() => {});
  api
    .getAutoSave()
    .then((on) => {
      $<HTMLInputElement>("#autosave-toggle").checked = on;
    })
    .catch(() => {});
  let auth: AuthSettings;
  try {
    auth = await api.getAuthSettings();
  } catch (e) {
    toast("Cannot read the sign-in settings: " + errMsg(e), true, 6000);
    [answered, signInUnread] = [true, true];
    showEmpty();
    return;
  }
  signedInWith(auth);
  if (!authConfigured(auth)) {
    answered = true;
    showEmpty();
    // Only the first time does the sign-in wait for a click.
    if (!isFirst()) await openSettings();
    return;
  }
  await loadDocs();
})();
