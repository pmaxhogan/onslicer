// Typed wrappers around the Tauri commands. All Onshape calls, caches,
// exports and slicer launches happen in the Rust backend.
import { invoke } from "@tauri-apps/api/core";
import type {
  AuthInput,
  AuthSettings,
  CallStats,
  ConfigInputs,
  Configuration,
  Doc,
  DocsResult,
  Element,
  ElementsResult,
  ExportCheck,
  ExportTarget,
  LibraryView,
  Part,
  PartsCache,
  PartsResult,
  Picks,
  ProjectSettings,
  Refresh,
  SaveResult,
  SlicerState,
  Tracked,
} from "./types";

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

export const checkExports = () => invoke<ExportCheck>("check_exports");

// Re-export a tracked target by its exportKey (auto-save).
export const resaveExport = (key: string) => invoke<SaveResult>("resave_export", { key });

export const listTracked = () => invoke<Tracked[]>("list_tracked");
export const untrackExport = (key: string) => invoke<void>("untrack_export", { key });
export const openExports = () => invoke<void>("open_exports");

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
const thumbUrls = new Map<string, { href: string; url: string | null }>();

async function memoThumb(
  key: string,
  href: string | null | undefined,
  load: () => Promise<ArrayBuffer>,
): Promise<string | null> {
  if (!href) return null;
  const mem = thumbUrls.get(key);
  if (mem?.href === href) return mem.url;
  const bytes = await load();
  const url = bytes.byteLength
    ? URL.createObjectURL(new Blob([bytes], { type: "image/png" }))
    : null;
  const prev = thumbUrls.get(key);
  if (prev?.url && prev.url !== url) URL.revokeObjectURL(prev.url);
  thumbUrls.set(key, { href, url });
  return url;
}

export const getThumb = (doc: Doc) =>
  memoThumb(`doc:${doc.id}`, doc.thumbHref, () => invoke<ArrayBuffer>("get_thumb", { doc }));

// The picture the slicer saved in a project.
export const getProjectThumb = (path: string, modifiedMs: number) =>
  memoThumb(`project:${path}`, String(modifiedMs), () =>
    invoke<ArrayBuffer>("get_project_thumb", { path }),
  );

// A tab's thumbnail (part null) or one part's.
export const getItemThumb = (doc: Doc, el: Element, part: Part | null) =>
  memoThumb(
    part ? `part:${doc.id}:${el.id}:${part.partId}` : `el:${doc.id}:${el.id}`,
    part ? part.thumbHref : el.thumbHref,
    () => invoke<ArrayBuffer>("get_item_thumb", { doc, el, part }),
  );
