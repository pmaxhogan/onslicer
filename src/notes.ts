// Warnings about a project stay until the user dismisses them: most matter before a
// print, and they are said only once. What was refused stays too, as only that says
// what to do, but no longer than it holds: the same advice can be wrong later on.
import type { LinkView, PartShown, ProjectUpdate, ProjectView } from "./types";

// `sharedName`: that of the part, when its place is all that tells it from others.
export interface PartName {
  name: string;
  sharedName?: string;
}
export type Shown = PartShown & PartName;

// The name of a part of a project, or that of its mesh file when others have it, too.
export function partName(links: LinkView[], id: string): PartName {
  const link = links.find((l) => l.id === id);
  if (!link) return { name: "" };
  const { part_name: name } = link.source;
  const same = links.filter((l) => l.source.part_name === name);
  if (same.length < 2) return { name };
  if (link.meshFile && same.filter((l) => l.meshFile === link.meshFile).length < 2)
    return { name: link.meshFile };
  return { name: `${name}, ${same.indexOf(link) + 1} of ${same.length}`, sharedName: name };
}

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

const isSame = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const isOfCut = (a: Shown) => (b: Shown) =>
  a.link === b.link && a.sig === b.sig && isSame(a.plane, b.plane);
const isBeside = (lines: string[]) => (p: Shown) => p.lines.some((l) => lines.includes(l));

// What is said again about a newer cut goes out of the old notes, so that it is said once,
// beside the last one. `other`: parts that the same words are about, too. The same array
// when nothing changes.
function withoutSaidAgain(notes: Note[], { path, pictures = [] }: Note) {
  const other: Shown[] = [];
  const left = notes.map((n) => {
    const newer = pictures.filter((p) => !n.pictures?.some(isOfCut(p)));
    const lines = n.lines.filter((l) => !newer.some(isBeside([l])));
    if (n.path !== path || lines.length === n.lines.length) return n;
    const kept = n.pictures?.filter(isBeside(lines));
    const gone = n.pictures?.filter((p) => !kept?.includes(p)) ?? [];
    other.push(...gone.filter((p) => !pictures.some((o) => o.link === p.link)));
    return { ...n, lines, pictures: kept };
  });
  if (left.every((n, i) => n === notes[i])) return { left: notes, other };
  return { left: left.filter((n) => n.lines.length || n.refused?.length), other };
}

// The same refusals, of the parts as the project has them now.
function withRefused(notes: Note[], { path, refusedPictures }: Note): Note[] {
  const isOld = (n: Note) =>
    n.path === path && n.refused?.length && !isSame(n.refusedPictures, refusedPictures);
  if (!refusedPictures || !notes.some(isOld)) return notes;
  return notes.map((n) => (isOld(n) ? { ...n, refusedPictures } : n));
}

// The refused parts in the version that the project has by now: the slicer can have
// updated them. The same array when nothing changes.
function asInProject(notes: Note[], { path, links, error }: ProjectView): Note[] {
  if (error !== null) return notes;
  return notes.reduce((all, { path: of, refusedPictures: old }) => {
    if (of !== path || !old) return all;
    const now = old.flatMap((part) => {
      const link = links.find((l) => l.id === part.link);
      return link ? [{ ...part, sig: link.sig ?? part.sig }] : [];
    });
    return withRefused(all, { path, project: "", lines: [], refusedPictures: now });
  }, notes);
}

// The notes with `said`, and nothing twice. Its refusals take the place of earlier
// ones of that project; without a list of them those stay. The same array when
// nothing is new.
export function addNote(notes: Note[], said: Note): Note[] {
  const { left, other } = withoutSaidAgain(notes, said);
  const mine = left.filter((n) => n.path === said.path);
  const there = mine.flatMap((n) => n.lines);
  const before = mine.flatMap((n) => n.refused ?? []);
  const refused = said.refused ?? before;
  const lines = said.lines.filter((l) => !there.includes(l));
  const pictures = [...(said.pictures ?? []), ...other].filter(isBeside(lines));
  const own = { ...said, lines, pictures };
  if (isSame(refused, before)) {
    const same = withRefused(left, said);
    return lines.length ? [...same, { ...own, ...NO_REFUSAL }] : same;
  }
  const rest = withoutRefusals(left, said.path);
  return lines.length || refused.length ? [...rest, own] : rest;
}

// What the list of projects says of the notes: without the refusals of those that have
// nothing left to update (that can happen without a click, or in the slicer), and the
// others as they are now.
export function solved(notes: Note[], projects: ProjectView[]): Note[] {
  const isCurrent = ({ links }: ProjectView) =>
    links.length > 0 && links.every((l) => l.state === "current" || l.state === "inOpenProject");
  const done = projects.filter(
    (p) => isCurrent(p) && notes.some((n) => n.path === p.path && n.refused?.length),
  );
  const left = done.reduce((all, p) => withoutRefusals(all, p.path), notes);
  return projects.reduce(asInProject, left);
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
