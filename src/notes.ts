// Warnings about a project stay until the user dismisses them: most matter before a
// print, and they are said only once. What was refused stays too, as only that says
// what to do, but no longer than it holds: the same advice can be wrong later on.
import type { PartShown, ProjectUpdate, ProjectView } from "./types";

// `name`: of the part.
export type Shown = PartShown & { name: string };

export interface Note {
  // Two projects can have one name.
  path: string;
  project: string;
  lines: string[];
  // The parts of which `lines` say something about a cut.
  pictures?: Shown[];
  // Why parts were not updated, and those parts.
  refused?: string[];
  refusedPictures?: Shown[];
}

// What an update refused, or undefined when it did not come to its end and says
// nothing about that.
export function refusals({ outcome, refused }: ProjectUpdate): string[] | undefined {
  if (outcome.kind === "refused") return outcome.reasons;
  return outcome.kind === "done" ? refused : undefined;
}

const NO_REFUSAL = { refused: undefined, refusedPictures: undefined };

function withoutRefusals(notes: Note[], path: string): Note[] {
  return notes
    .map((n) => (n.path === path && n.refused ? { ...n, ...NO_REFUSAL } : n))
    .filter((n) => n.lines.length || n.refused?.length);
}

// With `pictures` in place of older ones of the same parts: only the last cut holds. When
// they get a note of their own (`isNew`), the older ones only go. The same array when
// nothing changes.
function withPictures(notes: Note[], { path, pictures = [] }: Note, isNew: boolean): Note[] {
  const next = notes.map((n) => {
    if (n.path !== path || !n.pictures) return n;
    const now = n.pictures.flatMap((old) => {
      const last = pictures.find((p) => p.link === old.link);
      if (last && isNew) return [];
      return [last && last.sig !== old.sig ? last : old];
    });
    return now.length === n.pictures.length && now.every((p, i) => p === n.pictures?.[i])
      ? n
      : { ...n, pictures: now };
  });
  return next.every((n, i) => n === notes[i]) ? notes : next;
}

// The notes with `said`, and nothing twice. Its refusals take the place of earlier
// ones of that project; without a list of them those stay. The same array when
// nothing is new.
export function addNote(notes: Note[], said: Note): Note[] {
  const mine = notes.filter((n) => n.path === said.path);
  const there = mine.flatMap((n) => n.lines);
  const before = mine.flatMap((n) => n.refused ?? []);
  const refused = said.refused ?? before;
  const lines = said.lines.filter((l) => !there.includes(l));
  const isNew = lines.length > 0;
  const old = withPictures(notes, said, isNew);
  const own = { ...said, lines, pictures: isNew ? said.pictures : undefined };
  if (refused.join("\n") === before.join("\n"))
    return isNew ? [...old, { ...own, ...NO_REFUSAL }] : old;
  const rest = withoutRefusals(old, said.path);
  return isNew || refused.length ? [...rest, own] : rest;
}

// Without the refusals of projects that have nothing left to update: they can be
// updated without a click, or in the slicer.
export function solved(notes: Note[], projects: ProjectView[]): Note[] {
  const isCurrent = ({ links }: ProjectView) =>
    links.length > 0 && links.every((l) => l.state === "current" || l.state === "inOpenProject");
  const done = projects.filter(
    (p) => isCurrent(p) && notes.some((n) => n.path === p.path && n.refused?.length),
  );
  return done.reduce((left, p) => withoutRefusals(left, p.path), notes);
}

// The lines of `text` that are not in `noted`.
export function unsaid(text: string, noted: string[]): string {
  const known = new Set(noted.flatMap((l) => l.split("\n")));
  const lines = text.split("\n").filter((l) => !known.has(l));
  return lines.join("\n");
}

// The name of a project, with its folder when another one has that name too.
export function label(p: ProjectView, all: ProjectView[]): string {
  const isShared = all.some((o) => o.name === p.name && o.path !== p.path);
  return isShared && p.folder ? `${p.name} (${p.folder})` : p.name;
}

const NOTES = "onslicer-notes";
type Store = Pick<Storage, "getItem" | "setItem">;

// Kept for a reload of the page.
export function readNotes(store: Store): Note[] {
  try {
    const notes: unknown = JSON.parse(store.getItem(NOTES) ?? "[]");
    return Array.isArray(notes) ? (notes as Note[]) : [];
  } catch {
    return [];
  }
}

export function writeNotes(store: Store, notes: Note[]): void {
  try {
    store.setItem(NOTES, JSON.stringify(notes));
  } catch {
    // They are still on the page.
  }
}
