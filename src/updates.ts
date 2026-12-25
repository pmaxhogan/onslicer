// The pure half of bringing projects up to date: what is new, what the open
// project already has, and what is said about a result.
import type { ApplyResult } from "./host";
import type { Answers, LinkView, Outcome, ProjectUpdate, ProjectView, UnsurePart } from "./types";
import { problem } from "./send";
import { plural } from "./ui";

// One state of one part in one project.
function updateKey(p: ProjectView, l: LinkView): string {
  return [p.path, l.id, l.newest ?? ""].join("\n");
}

export function updateKeys(projects: ProjectView[]): string[] {
  return projects.flatMap((p) =>
    p.links.filter((l) => l.state === "updateAvailable").map((l) => updateKey(p, l)),
  );
}

interface Option {
  label: string;
  answers: Answers;
  // Chosen until the user takes another one.
  first: boolean;
}

export interface Question {
  text: string;
  // `options`: one of them has to be chosen for the part.
  parts: { name: string; lines: string[]; options?: Option[] }[];
  choices: { label: string; answers: Answers }[];
}

const partName = (file: string) => file.replace(/\.stl$/i, "");
const size = (mm: number[]) =>
  mm.length ? `${mm.map((x) => Number(x.toFixed(2))).join(" x ")} mm` : "not known";

// Where the old cut of a part was. Nobody knows, so what is not certain is only
// proposed, and without a proposal the part stays as it is.
function readingOptions(part: UnsurePart): Option[] {
  const { link, readings } = part;
  const likely = readings.find((r) => r.likely);
  const pieces = new Set(readings.map((r) => r.pieces.join(", ")));
  return [
    ...readings.map((r) => ({
      label:
        r.text +
        (pieces.size > 1 ? ` (${r.pieces.join(", ")})` : "") +
        (r === likely ? " - the likely one" : ""),
      answers: { readings: [{ link, n: r.n }] },
      first: r === likely,
    })),
    { label: "Leave this part as it is", answers: { leave: [link] }, first: !likely },
  ];
}

export function addAnswers(all: Answers, more: Answers): Answers {
  return {
    ...all,
    ...more,
    readings: [...(all.readings ?? []), ...(more.readings ?? [])],
    leave: [...(all.leave ?? []), ...(more.leave ?? [])],
  };
}

// What the user has to decide before the update can go on, if anything. The
// first choice is the careful one.
export function question(outcome: Outcome): Question | null {
  if (outcome.kind === "moved") {
    return {
      text: "The whole part was moved inside its Onshape tab. Should it move on the plate as well?",
      parts: outcome.parts.map((p) => ({
        name: partName(p.meshFile),
        lines: [`Keep: ${p.stay}`, `Move: ${p.follow}`],
      })),
      choices: [
        { label: "Keep its place", answers: { whenMoved: "stay" } },
        { label: "Move it along", answers: { whenMoved: "follow" } },
      ],
    };
  }
  // Before anything else about cuts: "Update anyway" would take the likely one.
  const unclear = outcome.kind === "unsure" ? outcome.parts.filter((p) => p.unclear) : [];
  if (unclear.length) {
    return {
      text:
        "This was cut in the slicer without a record of the cut, and the pieces fit more than " +
        "one. Where was it cut? Positions are those in the Onshape part.",
      parts: unclear.map((p) => ({
        name: partName(p.meshFile),
        lines: p.stuck ? [p.stuck] : [],
        options: readingOptions(p),
      })),
      choices: [{ label: "Continue", answers: {} }],
    };
  }
  if (outcome.kind === "unsure") {
    const many = outcome.parts.length > 1;
    return {
      text:
        "You cut this in the slicer, and it changed a lot in Onshape since. " +
        "The cuts may end up in the wrong place.",
      parts: outcome.parts.map((p) => ({
        name: partName(p.meshFile),
        lines: [
          `Before: ${size(p.sizeBefore)}`,
          `After: ${size(p.sizeAfter)}`,
          ...(p.stayed === null
            ? []
            : [`${Math.round(p.stayed * 100)}% of the old surface is still there`]),
        ],
      })),
      choices: [
        { label: many ? "Skip these parts" : "Skip this part", answers: { whenUnsure: "skip" } },
        // Without a size the tool did not find the part in the new mesh at all.
        ...(outcome.parts.some((p) => p.sizeAfter.length)
          ? [{ label: "Update anyway", answers: { whenUnsure: "apply" as const } }]
          : []),
      ],
    };
  }
  return null;
}

// What came of an update of a closed project; not for a question.
export function updatedText(done: ProjectUpdate, name: string): { text: string; bad: boolean } {
  const why = problem(done.outcome);
  const left = done.skipped ? `${done.skipped} left as before` : "";
  const lines = why
    ? [why]
    : left && !done.updated
      ? [`Nothing updated in ${name}, ${left}`]
      : [`${plural(done.updated, "part")} updated in ${name}${left && `, ${left}`}`];
  if (done.outcome.kind === "done") lines.push(...done.outcome.warnings);
  lines.push(...done.problems);
  return { text: lines.join("\n"), bad: why !== null || done.problems.length > 0 };
}

const NOT_TAKEN: Partial<Record<ApplyResult["status"], string>> = {
  declined: "left as it was",
  notFound: "not found in the open project",
};

// The host advises to import the new file, but that has no link to Onshape.
const EQUAL_BODIES =
  "it is one of several equal bodies of its mesh, and nothing says which one. " +
  "Delete it, save, and add the part again here.";

function notTaken(r: ApplyResult): string {
  if (r.code === "split-equal-bodies") return EQUAL_BODIES;
  return r.error || (NOT_TAKEN[r.status] ?? r.status);
}

// What the host says about links it changed.
export function linkWarnings(results: ApplyResult[], names: Map<string, string>): string[] {
  return results.flatMap((r) =>
    (r.warnings ?? []).map((w) => `${names.get(r.linkId) ?? "A part"}: ${w}`),
  );
}

// The same for the project that is open around this page.
export function appliedText(
  results: ApplyResult[],
  names: Map<string, string>,
  verb: "updated" | "added",
): { text: string; bad: boolean } {
  const ok = results.filter((r) => r.ok).length;
  const lines = ok ? [`${plural(ok, "part")} ${verb}. Save the project to keep it.`] : [];
  let bad = false;
  for (const r of results.filter((r) => !r.ok)) {
    lines.push(`${names.get(r.linkId) ?? "A part"}: ${notTaken(r)}`);
    // The user's own answer is not an error.
    bad ||= r.status !== "declined";
  }
  lines.push(...linkWarnings(results, names));
  return { text: lines.join("\n") || "Nothing changed", bad };
}

// Warnings about an open project, which stay until the user dismisses them:
// some ask for something to be done on the plate, and are said only once.
export interface Note {
  project: string;
  lines: string[];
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
