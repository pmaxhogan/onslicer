// Pure UI helpers (no DOM, no Tauri), unit-tested in ui.test.ts.
import type {
  AuthInput,
  AuthMode,
  AuthSettings,
  CheckPace,
  Doc,
  Element,
  KeyUsage,
  Slicer,
  SlicerState,
  TabNode,
} from "./types";

export function fmtDate(iso: string | null | undefined): string {
  return iso
    ? new Date(iso).toLocaleDateString(undefined, {
        year: "numeric",
        month: "short",
        day: "numeric",
      })
    : "";
}

// When something was fetched: the time if that was today, else also the day.
export function fmtWhen(iso: string | null | undefined, now = new Date()): string {
  if (!iso) return "";
  const at = new Date(iso);
  const time = at.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return at.toDateString() === now.toDateString() ? time : `${fmtDate(iso)}, ${time}`;
}

const ESCAPES: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" };

export function esc(s: string | null | undefined): string {
  return (s ?? "").replace(/[&<>"]/g, (c) => ESCAPES[c] ?? c);
}

// What the expand button of a tab card lists, or null when it lists nothing.
export function listWord(elementType: string): string | null {
  if (elementType === "PARTSTUDIO") return "parts";
  if (elementType === "ASSEMBLY") return "instances";
  return null;
}

// Toast after an auto-save pass, from the saved files' names.
export function autoSavedSummary(files: string[]): string {
  if (files.length === 1) return `Auto-saved ${files[0]} \u2713`;
  return `Auto-saved ${files.length} files \u2713`;
}

// Toast for the exports that newly failed in an auto-save pass, from their errors.
export function autoSaveFailedSummary(errors: string[]): string {
  if (errors.length === 1) return `Auto-save failed: ${errors[0]}`;
  return `Auto-save failed for ${errors.length} files, the first: ${errors[0]}`;
}

// "1 doc", "2 docs"
export function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

export function filterDocs(docs: Doc[], query: string): Doc[] {
  const q = query.trim().toLowerCase();
  return q ? docs.filter((d) => d.name.toLowerCase().includes(q)) : docs;
}

// The small type badge in front of an element row.
export function elementTypeLabel(el: Pick<Element, "elementType" | "name">): string {
  if (el.elementType === "PARTSTUDIO") return "part studio";
  if (el.elementType === "BLOB") return /\.\w+$/.exec(el.name)?.[0].slice(1) || "file";
  return el.elementType.toLowerCase();
}

// Toast after a refresh of the document list.
export function refreshSummary(changed: number | undefined, newCalls: number): string {
  const n = changed ?? 0;
  const what = n ? `${plural(n, "new/changed doc")}` : "No changes";
  return `${what} \u00b7 ${plural(newCalls, "API call")}`;
}

// Identifies one Save button's target; matches model.rs export_key.
export function exportKey(
  docId: string,
  elementId: string,
  partId: string | null,
  configuration = "",
): string {
  const key = `${docId}/${elementId}/${partId ?? ""}`;
  return configuration ? `${key}?${configuration}` : key;
}

// The last segment of a Windows or POSIX path.
export function fileName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

// Whether the selected sign-in mode has what it needs to make API calls.
export function authConfigured(s: AuthSettings): boolean {
  switch (s.mode) {
    case "apiKey":
      return s.hasApiKeys;
    case "password":
      return Boolean(s.username) && s.hasPassword;
    case "session":
      return s.hasSession;
  }
}

export interface AuthForm {
  mode: AuthMode;
  accessKey: string;
  secretKey: string;
  username: string;
  password: string;
  session: string;
}

// A save from the settings dialog sends only what the user filled in, so empty
// secret fields keep the stored values. The username is not secret and is
// prefilled, so it is sent only when it changed.
export function buildAuthInput(form: AuthForm, current: AuthSettings | null): AuthInput {
  const input: AuthInput = { mode: form.mode };
  const put = (key: "accessKey" | "secretKey" | "password" | "session", value: string) => {
    const v = value.trim();
    if (v) input[key] = v;
  };
  if (form.mode === "apiKey") {
    put("accessKey", form.accessKey);
    put("secretKey", form.secretKey);
  } else if (form.mode === "password") {
    const username = form.username.trim();
    if (username !== (current?.username ?? "")) input.username = username;
    put("password", form.password);
  } else {
    put("session", form.session);
  }
  return input;
}

// Where the metered calls stand, for the settings dialog.
export function keyUsageSummary(u: KeyUsage): string {
  const n = (x: number) => x.toLocaleString("en-US");
  return (
    `${n(u.year)} of ${n(u.limit)} API calls used in the last 365 days, ${n(u.today)} today. ` +
    (u.refused
      ? "Onshape says the limit is used up (402): change checks and auto-save are paused for today."
      : `Change checks and auto-save stop for the day at ${n(u.dayBudget)}.`)
  );
}

// The yearly call limit as typed; null unless it is a whole number the
// backend takes (u32, above 0).
export function parseCallLimit(text: string): number | null {
  const t = text.trim();
  if (!/^\d{1,9}$/.test(t)) return null;
  return Number(t) || null;
}

// Whether the change checks may run now: always while focused; unfocused only
// if something waits for changes (auto-save, or projects to keep up to date),
// and only where calls are not metered.
export function checksRun(focused: boolean, waiting: boolean, pace: CheckPace | null): boolean {
  return focused || (waiting && Boolean(pace?.unfocused));
}

// Placeholder of a secret input: blank when nothing is stored.
export function secretPlaceholder(stored: boolean, fallback: string): string {
  return stored ? "stored - leave blank to keep" : fallback;
}

export function selectedSlicer(state: SlicerState | null): Slicer | null {
  if (!state?.selected) return null;
  return state.slicers.find((s) => s.path === state.selected) ?? null;
}

// The name to show for the slicer that Print opens.
export function slicerName(state: SlicerState | null): string {
  return selectedSlicer(state)?.name ?? "your slicer";
}

export function slicerOptionLabel(s: Slicer): string {
  return s.manual ? `${s.name} (added manually)` : s.name;
}

export type TabLayout =
  | { kind: "folder"; id: string; name: string; children: TabLayout[] }
  | { kind: "tab"; el: Element };

// The dialog's tab layout: the folder tree with its tab ids resolved to the
// listed elements. Ids not listed (hidden tabs) are skipped, folders left
// without a tab are dropped, and listed tabs the tree misses go last. Without
// a tree, the tabs are listed flat.
export function tabLayout(items: Element[], tree: TabNode[] | null | undefined): TabLayout[] {
  const byId = new Map(items.map((el) => [el.id, el]));
  const placed = new Set<string>();
  const walk = (nodes: TabNode[]): TabLayout[] =>
    nodes.flatMap((n): TabLayout[] => {
      if (n.kind === "tab") {
        const el = byId.get(n.id);
        if (!el || placed.has(n.id)) return [];
        placed.add(n.id);
        return [{ kind: "tab", el }];
      }
      const children = walk(n.children);
      return children.length ? [{ kind: "folder", id: n.id, name: n.name, children }] : [];
    });
  const out = walk(tree ?? []);
  for (const el of items) if (!placed.has(el.id)) out.push({ kind: "tab", el });
  return out;
}

// Number of tabs inside a folder, nested folders included.
export function countTabs(nodes: TabLayout[]): number {
  return nodes.reduce((n, c) => n + (c.kind === "tab" ? 1 : countTabs(c.children)), 0);
}
