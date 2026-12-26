// Typed wrappers around the commands of the Rust backend, which makes all
// Onshape calls and keeps all caches, exports and projects. The one place that
// knows how the backend is reached: through Tauri in our own window, over HTTP
// inside another program (see server.rs).
import { getVersion } from "@tauri-apps/api/app";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { embeddedToken, httpEngine, watch } from "./engine";
import { Line, type Place, whileOpen } from "./line";
import { memo } from "./memo";
import type {
  Answers,
  AuthInput,
  AuthSettings,
  CallStats,
  ConfigInputs,
  Configuration,
  Doc,
  DocsResult,
  Element,
  ElementsResult,
  ExportTarget,
  LibraryView,
  Part,
  PartsCache,
  PartsResult,
  Pending,
  Pick,
  Picks,
  CheckStatus,
  ProjectSettings,
  ProjectTool,
  ProjectUpdate,
  Refresh,
  ReloadLinked,
  SaveResult,
  SendTo,
  Sent,
  SlicerState,
  Tracked,
} from "./types";

const token = embeddedToken(window);
// The host started the engine again on the same port: only the token differs, so
// the browser does not load the page again by itself.
if (token !== null)
  window.addEventListener("hashchange", () => {
    if (embeddedToken(window) !== token) window.location.reload();
  });
const engine = token === null ? null : httpEngine(token, (url, init) => fetch(url, init));

export const embedded = engine !== null;

const request = <T>(command: string, args?: Record<string, unknown>): Promise<T> =>
  engine ? engine.invoke<T>(command, args) : tauriInvoke<T>(command, args);

// How many requests are out that are neither for a picture from Onshape nor held all the
// time.
let others = 0;
// With API keys the engine asks Onshape for one picture after another: more only wait.
let mostPictures = 2;
// A web view has six connections to the engine. News and the state of the checks each hold
// one all the time, and one stays free for what the user does next.
const fromOnshape = new Line(() => Math.min(mostPictures, 3 - others));

async function invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  others++;
  try {
    return await request<T>(command, args);
  } finally {
    others--;
    fromOnshape.next();
  }
}

export function setSignedIn(signedIn: boolean): void {
  mostPictures = signedIn ? 3 : 2;
  fromOnshape.next();
}

export const version = () => (engine ? engine.version() : getVersion());

// Tells about the window's focus, and once how it is now.
export function onFocus(changed: (focused: boolean) => void): void {
  const fromPage = () => {
    window.addEventListener("focus", () => changed(true));
    window.addEventListener("blur", () => changed(false));
  };
  if (engine) return fromPage();
  const own = getCurrentWindow();
  own.onFocusChanged(({ payload }) => changed(payload)).catch(fromPage);
  own
    .isFocused()
    .then(changed)
    .catch(() => {});
}

// Only inside another program; our own window shows Onshape's check itself.
export function onPending(show: (p: Pending) => void): void {
  if (engine) void watch((after) => engine.pending(after), show, sleep);
}

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

// How the checks for changes stand, now and whenever that changes.
export function onChecks(show: (s: CheckStatus) => void): void {
  const read = (after?: number) =>
    request<CheckStatus>("get_check_status", { after: after ?? null });
  void watch(read, show, sleep);
}

export const cancelWebCheck = () => invoke<void>("cancel_web_check");

export const webCheckHere = () => invoke<void>("web_check_here");

// The page shows the pick now; only inside another program.
export const takePicked = () => invoke<void>("take_picked");

// Still on the screen: the next one has to wait.
export const pickOpen = () => invoke<void>("pick_open");

// Nothing the page took is open any more: the next one may come, later if this
// one came to nothing.
export const pickClosed = (failed: boolean) => invoke<void>("pick_closed", { failed });

export const readLink = (text: string) => invoke<Pick>("read_link", { text });

// Always 1 call: the document as it is now.
export const findDoc = (id: string) => invoke<Doc>("find_doc", { id });

// The choices an encoded configuration stands for.
export const readPicks = (doc: Doc, el: Element, configuration: string) =>
  invoke<Picks>("read_picks", { doc, el, configuration });

export const getDocs = (refresh: Refresh) => invoke<DocsResult>("get_docs", { refresh });

export const getElements = (doc: Doc, refresh: Refresh) =>
  invoke<ElementsResult>("get_elements", { doc, refresh });

// Disk-cached part list or null; never hits the API.
export const peekParts = (doc: Doc, elementId: string) =>
  invoke<PartsCache | null>("peek_parts", { docId: doc.id, elementId });

export const getParts = (doc: Doc, elementId: string, refresh = false) =>
  invoke<PartsResult>("get_parts", { doc, elementId, refresh });

// The part instances of an assembly, shaped like a part list (cached the same way).
export const getAsmItems = (doc: Doc, elementId: string, refresh = false) =>
  invoke<PartsResult>("get_asm_items", { doc, elementId, refresh });

// The tab's configuration inputs if cached, else null; never hits the API.
export const peekInputs = (doc: Doc, el: Element) =>
  invoke<ConfigInputs | null>("peek_inputs", { doc, el });

export const getInputs = (doc: Doc, el: Element) => invoke<ConfigInputs>("get_inputs", { doc, el });

export const encodeConfiguration = (doc: Doc, el: Element, picks: Picks) =>
  invoke<Configuration>("encode_configuration", { doc, el, picks });

// Parts of a part studio, or instances of an assembly, in one configuration.
export const getConfiguredParts = (doc: Doc, el: Element, configuration: string) =>
  invoke<PartsResult>("get_configured_parts", { doc, el, configuration });

// The projects in the library; never hits the API.
export const listProjects = () => invoke<LibraryView>("list_projects");

// Asks Onshape what changed in all projects and fetches it, now.
export const checkProjects = () => invoke<LibraryView>("check_projects");

// The same soon, if it is worth it: the user looks at the projects.
export const lookAtProjects = () => invoke<void>("look_at_projects");

// For the checks: what the program around the page has open.
export const setOpenProject = (open: { path: string | null; dirty: boolean }) =>
  invoke<string | null>("set_open_project", { open });

// Puts what was fetched into a closed project; `answers` has
// those to the questions it asked before.
export const updateProject = (path: string, answers: Answers) =>
  invoke<ProjectUpdate>("update_project", { path, answers });

// The same for the project open in the host. Its answer goes to finishStaged.
export const stageUpdate = (path: string) => invoke<ReloadLinked>("stage_update", { path });

export const finishStaged = (path: string, taken: string[], refused: string[]) =>
  invoke<void>("finish_staged", { path, taken, refused });

// Costs calls only for a document or part that changed since the last send.
export const sendToProject = (
  doc: Doc,
  el: Element,
  configuration: Configuration,
  picked: Part[],
  to: SendTo,
) => invoke<Sent>("send_to_project", { doc, el, configuration, picked, to });

export const getProjectTool = () => invoke<ProjectTool>("get_project_tool");

export const pickTemplate = () => invoke<string | null>("pick_template");

export const openProject = (path: string) => invoke<void>("open_project", { path });

export const revealProject = (path: string) => invoke<void>("reveal_project", { path });

export const getProjectSettings = () => invoke<ProjectSettings>("get_project_settings");

export const setProjectSettings = (settings: ProjectSettings) =>
  invoke<void>("set_project_settings", { settings });

// Asks for a folder; the settings are unchanged when cancelled.
export const pickLibrary = () => invoke<ProjectSettings>("pick_library");

export const saveExport = (target: ExportTarget) => invoke<SaveResult>("save_export", { target });

export const printExport = (target: ExportTarget) => invoke<SaveResult>("print_export", { target });

export const getCallStats = () => invoke<CallStats>("get_call_stats");

// Calls a year the Onshape plan allows with API keys.
export const setCallLimit = (limit: number) => invoke<void>("set_call_limit", { limit });

export const listTracked = () => invoke<Tracked[]>("list_tracked");
export const untrackExport = (key: string) => invoke<void>("untrack_export", { key });
export const openExports = () => invoke<void>("open_exports");

// Whether the parts have pictures when a project is made.
export const getSendPictures = () => invoke<boolean>("get_send_pictures");
export const setSendPictures = (on: boolean) => invoke<void>("set_send_pictures", { on });

export const getAutoSave = () => invoke<boolean>("get_auto_save");
export const setAutoSave = (on: boolean) => invoke<void>("set_auto_save", { on });

export const getAuthSettings = () => invoke<AuthSettings>("get_auth_settings");

export const saveAuthSettings = (input: AuthInput) =>
  invoke<AuthSettings>("save_auth_settings", { input });

export const listSlicers = () => invoke<SlicerState>("list_slicers");
export const rescanSlicers = () => invoke<SlicerState>("rescan_slicers");
export const pickManualSlicer = () => invoke<SlicerState>("pick_manual_slicer");
export const selectSlicer = (path: string) => invoke<SlicerState>("select_slicer", { path });

// Thumbnails arrive as raw PNG bytes and become object URLs, memoized per
// item until its thumbnail href (and so the image) changes.
const thumbs = memo(
  (bytes) => URL.createObjectURL(new Blob([bytes], { type: "image/png" })),
  (url) => URL.revokeObjectURL(url),
);

// For all pictures that Onshape may be asked for.
const picture = (
  place: Place,
  key: string,
  href: string | null,
  load: () => Promise<ArrayBuffer>,
) => {
  // Another window can wait for the same picture.
  const name = `${key}\n${href}`;
  return whileOpen(place, () => {
    fromOnshape.join(name, place);
    return thumbs.get(key, href, () => fromOnshape.ask(place, load, name));
  });
};

export const getThumb = (doc: Doc, place: Place) =>
  picture(place, `doc:${doc.id}`, doc.thumbHref, () => request<ArrayBuffer>("get_thumb", { doc }));

// The picture the slicer saved in a project.
export const getProjectThumb = (path: string, modifiedMs: number) =>
  thumbs.get(`project:${path}`, String(modifiedMs), () =>
    invoke<ArrayBuffer>("get_project_thumb", { path }),
  );

// The one that the page draws for a project without.
export const getDrawnThumb = (path: string, modifiedMs: number, draw: () => Promise<ArrayBuffer>) =>
  thumbs.get(`drawn:${path}`, String(modifiedMs), draw);

// The mesh that a project keeps for one of its links; empty when it has none, or not the
// one of the revision `sig`.
export const getKeptMesh = (path: string, link: string, sig?: string) =>
  invoke<ArrayBuffer>("get_kept_mesh", { path, link, sig });

// The one that an update would put in; empty when it is not here yet.
export const getNewMesh = (path: string, link: string) =>
  invoke<ArrayBuffer>("get_new_mesh", { path, link });

// The picture of a part: an instance in an assembly shows that of its source, so all
// instances of a part share one.
export const partPicture = (doc: Doc, el: Element, part: Part) =>
  `part:${doc.id}:${part.source?.elementId ?? el.id}:${part.source?.partId ?? part.partId}`;

// The mesh of a part that was exported before; empty when Onshape would have to be asked.
const getPartMesh = (doc: Doc, el: Element, configuration: Configuration, part: Part) =>
  invoke<ArrayBuffer>("get_part_mesh", { doc, el, configuration, part });

// A tab's thumbnail (part null) or one part's.
export const getItemThumb = (doc: Doc, el: Element, part: Part | null, place: Place) =>
  picture(
    place,
    part ? partPicture(doc, el, part) : `el:${doc.id}:${el.id}`,
    part ? part.thumbHref : el.thumbHref,
    () => request<ArrayBuffer>("get_item_thumb", { doc, el, part, mayAsk: true }),
  );

// Fails without a picture, so that "not here yet" is not kept as "there is none".
function here(bytes: ArrayBuffer): ArrayBuffer {
  if (!bytes.byteLength) throw new Error("not on this computer");
  return bytes;
}

// The one of a part if it is on this computer. Onshape is not asked.
export const getThumbHere = (doc: Doc, el: Element, part: Part) =>
  // By a name of its own: another row may be asking Onshape for the same picture.
  thumbs.get(`here ${partPicture(doc, el, part)}`, part.thumbHref, async () =>
    here(await invoke<ArrayBuffer>("get_item_thumb", { doc, el, part, mayAsk: false })),
  );

// One that the page draws of a part whose mesh is on this computer.
export const getDrawnPart = (
  doc: Doc,
  el: Element,
  configuration: Configuration,
  part: Part,
  draw: (mesh: ArrayBuffer) => Promise<ArrayBuffer>,
) =>
  thumbs.get(
    `drawn part:${doc.id}:${el.id}:${part.partId}`,
    `${doc.modifiedAt} ${configuration.value}`,
    async () => here(await draw(here(await getPartMesh(doc, el, configuration, part)))),
  );
