// JSON shapes of the document-browser Tauri commands, matching
// src-tauri/src/model.rs. The auth and slicer shapes live in contract-types.ts.

export type { AuthInput, AuthMode, AuthSettings, Slicer, SlicerState } from "./contract-types";

// "none": use the cache when usable; "normal": refetch, keeping what provably
// did not change; "full": refetch everything and drop dependent caches.
export type Refresh = "none" | "normal" | "full";

export interface Doc {
  id: string;
  name: string;
  modifiedAt: string | null;
  workspaceId: string | null;
  thumbHref: string | null;
}

export interface Element {
  id: string;
  name: string;
  elementType: string;
  dataType: string | null;
  microversionId: string | null;
  printable: boolean;
  thumbHref: string | null;
}

export interface Part {
  // For an assembly instance: the instance's id (see `source`).
  partId: string;
  name: string;
  bodyType: string;
  isMesh: boolean;
  thumbHref: string | null;
  // Set on the instances listed under an assembly.
  source?: ItemSource;
}

// The part an assembly instance shows, in the configuration it shows it in.
export interface ItemSource {
  documentId: string;
  wvm: "w" | "v" | "m";
  wvmId: string;
  elementId: string;
  partId: string;
  configuration: string;
  // The configuration values that tell this instance apart from the other
  // instances of the same part, e.g. "motor_depth 60 mm"; often "".
  configLabel: string;
  // The instance's "Reference designator" property, with those of the
  // sub-assemblies it sits in ("M1 / smol"); often "".
  designator: string;
}

// invoke("get_docs", { refresh })
export interface DocsResult {
  fetchedAt: string;
  items: Doc[];
  fromCache: boolean;
  newCalls: number;
  changed?: number;
}

// A document's tab folders as Onshape's tab manager shows them, in sidebar order.
export type TabNode =
  { kind: "folder"; id: string; name: string; children: TabNode[] } | { kind: "tab"; id: string };

// invoke("get_elements", { doc, refresh })
export interface ElementsResult {
  fetchedAt: string;
  docModifiedAt: string | null;
  withThumbs: boolean;
  items: Element[];
  // Null when the folder fetch failed: show the tabs flat.
  tree?: TabNode[] | null;
  fromCache: boolean;
  staleError?: string;
}

// invoke("peek_parts", { docId, elementId }) returns PartsCache | null
export interface PartsCache {
  fetchedAt: string;
  withThumbs: boolean;
  items: Part[];
}

// invoke("get_parts", { doc, elementId, refresh })
export interface PartsResult extends PartsCache {
  fromCache: boolean;
}

// invoke("save_export" | "print_export", { target })
export interface ExportTarget {
  doc: Doc;
  el: Element;
  part: Part | null;
  // Null: whatever configuration is selected in the browser.
  configuration: Configuration | null;
}

// One input of a tab's configuration. Defaults and limits are in `unit`.
export type ConfigInput = { id: string; name: string } & (
  | { kind: "list"; default: string; options: { value: string; name: string }[] }
  | { kind: "boolean"; default: boolean }
  | {
      kind: "quantity";
      default: number;
      min: number | null;
      max: number | null;
      unit: string;
      integer: boolean;
    }
  | { kind: "text"; default: string }
);

// invoke("peek_inputs" | "get_inputs", { doc, el })
export interface ConfigInputs {
  items: ConfigInput[];
  // Names of inputs of a type onslicer does not know.
  unknown: string[];
}

// By input id, what the user picked; an input left out is at its default.
export type Picks = Record<string, string>;

// invoke("encode_configuration", { doc, el, picks })
export interface Configuration {
  // As the API takes it; "" for a tab without inputs.
  value: string;
  // The inputs that are not at their defaults, "" for none.
  label: string;
}

export interface SaveResult {
  file: string;
  bytes: number;
}

// invoke("list_tracked"): an export that change checks and auto-save follow.
export interface Tracked {
  key: string;
  name: string;
  // No longer in Onshape, so it does not update any more.
  gone: boolean;
  exportedAt: string;
}

// invoke("get_call_stats")
export interface CallStats {
  session: number;
  total: number;
  since: string | null;
  keys: KeyUsage;
  requests: RequestLog;
  // Why Onshape refuses every request (402), as long as it does.
  usedUp: string | null;
  // For how long it wants no more requests (429).
  pausedSecs: number | null;
}

// Requests to Onshape by UTC hour ("2026-12-24T17"): all, and those that looked
// for changes.
export type RequestLog = Record<string, [number, number]>;

// Calls made with API keys, which count toward the plan's yearly limit.
export interface KeyUsage {
  today: number;
  // The last 365 days.
  year: number;
  limit: number;
  // Change checks and auto-save stop for the day at this many calls.
  dayBudget: number;
  // Onshape said today that the limit is used up (402), whatever our count.
  refused: boolean;
}

// ---------- projects ----------

// Where a linked part comes from, in the names of the link data in the
// project file (snake case).
export interface LinkSource {
  kind: "part" | "instance";
  document_id: string;
  document_name: string;
  wvm: string;
  wvm_id: string;
  element_id: string;
  element_name: string;
  part_id: string;
  part_name: string;
  configuration: string;
  configuration_label: string;
  // The assembly an instance was picked from.
  assembly: {
    document_id: string;
    element_id: string;
    element_name: string;
    count_seen: number;
  } | null;
}

export type LinkState =
  | "current"
  | "tabChanged"
  | "updateAvailable"
  | "sourceMissing"
  | "notChecked"
  | "detached"
  // Nothing in the project belongs to the link any more.
  | "noPart"
  // Only in this page: the open project has it and is not saved yet.
  | "inOpenProject";

export interface LinkView {
  id: string;
  source: LinkSource;
  meshFile: string;
  // Cut or split-off bodies made from this part in the slicer.
  pieces: number;
  // Parts that stayed old when the rest was updated.
  left: { name: string }[];
  state: LinkState;
  // The revision that the project has, or the open one when that is ahead of its file.
  sig?: string | null;
  // The newest state known of the source, to tell one update from the next.
  newest: string | null;
}

export interface ProjectView {
  path: string;
  name: string;
  // Relative to the library.
  folder: string;
  modifiedMs: number;
  links: LinkView[];
  // Links this version cannot read.
  unreadable: number;
  error: string | null;
  // Made or opened on this computer; the others wait for that (library.rs).
  known: boolean;
  // It was updated after the slicer made its picture.
  pictureOld: boolean;
}

// invoke("list_projects")
export interface LibraryView {
  library: string;
  // Newest first.
  projects: ProjectView[];
}

// invoke("get_project_settings" | "pick_library")
export interface ProjectSettings {
  // Null: Documents/Onslicer.
  library: string | null;
  updates: "onClick" | "automatic" | "manual";
  objects: "perPart" | "oneObject";
}

// ---------- inside another program ----------

// GET /api/pending: what waits for the user.
export interface Pending {
  version: number;
  // Onshape wants to see a browser, and maybe a person.
  webCheck: { url: string; cookie: string } | null;
  // The user used the menu item in Onshape.
  picked: Pick | null;
  // Why the menu item does not reach this app.
  menuProblem: string | null;
  // Why not everything here can be done with projects.
  toolProblem: string | null;
}

// invoke("read_link"): what the user points at in Onshape.
export interface Pick {
  documentId: string;
  workspaceId: string;
  elementId: string;
  partId: string | null;
  // Encoded, "" for a tab without inputs; null when Onshape does not say it.
  configuration: string | null;
  // Picked in an assembly: the open tab, and the id in its instance list.
  instance: { elementId: string; itemId: string } | null;
}

// ---------- sending parts to a project ----------

export type SendTo =
  | { kind: "new"; name: string; template: string }
  | { kind: "existing"; path: string }
  // It is open around this page, which passes on what the backend prepares.
  | { kind: "open"; path: string };

// What came of a write to a project; only "done" has written anything.
// The user has to decide before anything changes.
export type Undecided =
  | { kind: "moved"; parts: MovedPart[] }
  | {
      kind: "unsure";
      parts: UnsurePart[];
    };

// A part that was moved as a whole in Onshape. `stay` and `follow`: what each
// answer does.
export interface MovedPart {
  // Not from the program around the page. Empty: not known.
  link?: string;
  meshFile: string;
  cut: boolean;
  // In mm; not from the program around the page. Empty: not known.
  by?: number[];
  stay: string;
  follow: string;
}

// All points p with normal * p = offset, in mm where the part has it in Onshape.
// The normal points out of the piece.
export interface Plane {
  normal: [number, number, number];
  offset: number;
}

// A cut part that changed a lot. Sizes in mm; `stayed` 0 to 1.
export interface UnsurePart {
  link: string;
  meshFile: string;
  // First of all it has to be said where the old cut was: one of `readings`.
  // Only for closed projects; the program around the page does not send these.
  unclear: boolean;
  readings: { n: number; text: string; likely: boolean; pieces: string[]; planes?: Plane[] }[];
  // Why there are none.
  stuck: string | null;
  // Or whether these are the same parts after a large change. Also only for
  // closed projects.
  replaced?: { part: string; sizeBefore: number[]; sizeAfter: number[] }[];
  replacedId?: string;
  // Or whether each of these is the linked part, of which it only has the
  // name. `bound`: the linked part is there as well. Only for closed projects.
  sameName?: {
    id: string;
    name: string;
    object: string;
    sizeHere: number[];
    sizeLinked: number[];
    bound: boolean;
  }[];
  // All that is in doubt, in the tool's codes, and what it says about those that
  // nothing else here describes. Only for closed projects.
  reasons?: string[];
  said?: string[];
  // How many of the projects from before an update are kept.
  backups?: number | null;
  sizeBefore: number[];
  sizeAfter: number[];
  stayed: number | null;
  // Only from the program around the page: what is unsure. With a code it asks
  // the user itself after the answer "apply".
  message?: string;
  code?: string;
}

export type Outcome =
  | Undecided
  | { kind: "done"; warnings: string[] }
  | { kind: "refused"; reasons: string[] }
  | { kind: "open" }
  | { kind: "changed" }
  | { kind: "failed"; error: string };

export interface Sent {
  path: string | null;
  added: number;
  // Parts the project already has.
  present: string[];
  outcome: Outcome;
  // Parts Onshape did not export, and why.
  failed: string[];
  // To "open" only: for the host.
  staged?: AddParts;
}

export interface AddParts {
  projectPath: string;
  parts: { file: string; copies: number; link: Record<string, unknown> }[];
  oneObject: string | null;
}

// invoke("stage_update")
export interface ReloadLinked {
  projectPath: string;
  updates: {
    linkId: string;
    oldFile: string | null;
    newFile: string;
    link: Record<string, unknown>;
  }[];
  // To the questions so far, for all of them.
  answers?: Answers;
}

// invoke("get_check_status"): the program looks for changes by itself.
export interface CheckStatus {
  version: number;
  updatesAvailable: number;
  // Parts whose document changed; whether they did is not known yet.
  changed: number;
  perProject: { path: string; count: number; changed: number }[];
  lastCheck: string | null;
  // Null when none is planned, for the reason in `idle`.
  nextCheck: string | null;
  idle: string | null;
  error: string | null;
  // What was last done without a click.
  done: string | null;
  // Exports whose tab changed, by exportKey.
  stale: string[];
  // For the program around the page.
  toFront: number;
}

// invoke("update_project")
// A part to draw beside what is said about it, in the revision `sig` of its mesh.
export interface PartShown {
  link: string;
  sig: string;
  plane: Plane | null;
  // Those of the warnings that are about this cut.
  lines: string[];
}

export interface ProjectUpdate {
  updated: number;
  // Left as they were, as the user answered.
  skipped: number;
  outcome: Outcome;
  // Also of what was written before a question.
  warnings: string[];
  // Why parts were not updated. After a question it is said again.
  refused: string[];
  // Those parts, as the project has them.
  refusedParts?: PartShown[];
  // Where the cuts are that `warnings` are about; null when that cannot be shown.
  cuts?: PartShown[];
  // Which parts are new and which are not, when it was stopped halfway.
  lastStep?: string | null;
  problems: string[];
  // To give back with the answers.
  projectState: string | null;
}

// To the outcomes "moved" and "unsure".
export interface Answers {
  whenMoved?: "stay" | "follow";
  // By link, only for closed projects.
  moves?: Record<string, "stay" | "follow">;
  whenUnsure?: "apply" | "skip";
  // In the order of the questions; a part can be asked about twice.
  readings?: { link: string; n: number }[];
  // Links of which all of `replaced` are the same parts, with `replacedId`.
  // Only when the user said so.
  samePart?: Record<string, string>;
  // Parts of `sameName` that are the linked one.
  sameName?: { link: string; id: string }[];
  // Links of parts that stay as they are.
  leave?: string[];
  projectState?: string | null;
}

export interface ProjectTool {
  missing: string | null;
  canAdd: boolean;
  canGroup: boolean;
  // Where the program around the page may write its current settings.
  template: string;
}
