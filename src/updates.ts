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

// Never proposes that it is the same: only the user can know.
function sameOptions({ link, replaced, replacedId }: UnsurePart): Option[] {
  const many = (replaced?.length ?? 0) > 1;
  return [
    {
      label: many
        ? "All are the same parts: take the new shapes"
        : "The same part: take its new shape",
      answers: { samePart: { [link]: replacedId ?? "" } },
      first: false,
    },
    {
      label: "Not the same: leave all parts from this file as they are",
      answers: { leave: [link] },
      first: true,
    },
  ];
}

// One question for each part that only has the name of the linked one. Until
// the user knows, everything from that file waits.
function namedParts({ link, meshFile, sameName = [] }: UnsurePart): Question["parts"] {
  return sameName.map(({ id, object, sizeHere, sizeLinked, bound }) => {
    const all =
      bound || sameName.length > 1 ? "all parts from this file as they are" : "it as it is";
    const say = (same: boolean): Answers => ({ sameName: [{ link, id, same }] });
    return {
      name: partName(meshFile) + (object ? ` in ${object}` : ""),
      lines: [
        sizeLinked.length
          ? `${size(sizeHere)} here, ${size(sizeLinked)} when it was linked`
          : `${size(sizeHere)} here; its size when it was linked is not known`,
        bound
          ? "The linked part is in the project, too."
          : "No other part in the project is linked to this one in Onshape.",
      ],
      options: [
        { label: `Decide later: leave ${all} for now`, answers: { leave: [link] }, first: true },
        { label: "Yes: update it and link it again", answers: say(true), first: false },
        { label: "No: it is another part, do not ask again", answers: say(false), first: false },
      ],
    };
  });
}

export function addAnswers(all: Answers, more: Answers): Answers {
  return {
    ...all,
    ...more,
    readings: [...(all.readings ?? []), ...(more.readings ?? [])],
    samePart: { ...all.samePart, ...more.samePart },
    sameName: [...(all.sameName ?? []), ...(more.sameName ?? [])],
    leave: [...(all.leave ?? []), ...(more.leave ?? [])],
  };
}

// The same with the answers to the next question: when it is about the same
// names again, the ones from before were for something that has changed.
export function nextAnswers(all: Answers, more: Answers): Answers {
  const again = new Set(more.sameName?.map((s) => s.link));
  return addAnswers({ ...all, sameName: all.sameName?.filter((s) => !again.has(s.link)) }, more);
}

// What the user has to decide before the update can go on, if anything. The
// first choice is the careful one.
export function question(outcome: Outcome): Question | null {
  if (outcome.kind === "moved") {
    // A cut part that only grew at one end looks the same to the tool.
    const cut = outcome.parts.some((p) => p.cut);
    return {
      text:
        "The part seems to have moved as a whole inside its Onshape tab. " +
        (cut
          ? "Should it, or its cut, move here as well? If it only grew at one end, keep the place."
          : "Should it move on the plate as well?"),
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
  const parts = outcome.kind === "unsure" ? outcome.parts : [];
  const unclear = parts.filter((p) => p.unclear);
  const replaced = parts.filter((p) => p.replaced?.length);
  const named = parts.flatMap(namedParts);
  if (unclear.length || replaced.length || named.length) {
    const where =
      "This was cut in the slicer without a record of the cut, and the pieces fit more than " +
      "one. Where was it cut? Positions are those in the Onshape part.";
    const kept = replaced[0]?.backups;
    const same =
      "One body of a split part is gone in Onshape, and another one is new. Is it the same part " +
      "after a large change? If not, delete the old one in the slicer and update again. " +
      "A yes cannot be undone here, but the project from before is kept beside it, in " +
      `.onslicer/backups${kept ? `, for the next ${plural(kept, "update")}` : ""}.`;
    const name =
      "A part here has the name of a linked part, but another shape than the linked one had. " +
      "Is it the linked part?";
    return {
      text: [
        ...(unclear.length ? [where] : []),
        ...(replaced.length ? [same] : []),
        ...(named.length ? [name] : []),
      ].join("\n\n"),
      parts: [
        ...unclear.map((p) => ({
          name: partName(p.meshFile),
          lines: p.stuck ? [p.stuck] : [],
          options: readingOptions(p),
        })),
        ...replaced.map((p) => ({
          name: partName(p.meshFile),
          lines: (p.replaced ?? []).map(
            (r) => `${r.part}: ${size(r.sizeBefore)} before, ${size(r.sizeAfter)} now`,
          ),
          options: sameOptions(p),
        })),
        ...named,
      ],
      choices: [{ label: "Continue", answers: {} }],
    };
  }
  if (outcome.kind === "unsure") {
    const many = outcome.parts.length > 1;
    // With a code the program around the page asks the rest itself, after "apply".
    const asks = (p: UnsurePart) => Boolean(p.code);
    const skip = {
      label: many ? "Skip these parts" : "Skip this part",
      answers: { whenUnsure: "skip" as const },
    };
    const apply = (label: string) => ({ label, answers: { whenUnsure: "apply" as const } });
    if (outcome.parts.every(asks)) {
      return {
        text: "The slicer cannot tell how to update this. If you continue, it asks you about it.",
        parts: outcome.parts.map((p) => ({
          name: partName(p.meshFile),
          lines: p.message ? [p.message] : [],
        })),
        choices: [skip, apply("Continue")],
      };
    }
    return {
      text:
        "You cut this in the slicer, and it changed a lot in Onshape since. " +
        "The cuts may end up in the wrong place.",
      parts: outcome.parts.map((p) => ({
        name: partName(p.meshFile),
        lines: asks(p)
          ? [p.message ?? "", "The slicer asks you about this one."].filter(Boolean)
          : [
              `Before: ${size(p.sizeBefore)}`,
              `After: ${size(p.sizeAfter)}`,
              ...(p.stayed === null
                ? []
                : [`${Math.round(p.stayed * 100)}% of the old surface is still there`]),
            ],
      })),
      choices: [
        skip,
        // Without a size the tool did not find the part in the new mesh at all.
        ...(outcome.parts.some((p) => p.sizeAfter.length || asks(p))
          ? [apply("Update anyway")]
          : []),
      ],
    };
  }
  return null;
}

// What came of an update of a closed project; not for a question.
// What was updated although the rest was not.
export const closedText = (updated: number, name: string): string =>
  `${plural(updated, "part")} updated in ${name}, the rest is as before`;

export function updatedText(done: ProjectUpdate, name: string): { text: string; bad: boolean } {
  const why = problem(done.outcome);
  const left = done.skipped ? `${done.skipped} left as before` : "";
  const lines = why
    ? [why, ...(done.updated ? [closedText(done.updated, name)] : [])]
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

// The host advises to import the new file, but that has no link to Onshape. A link
// is only in the way of adding the part again while something of it is left.
const EQUAL_BODIES =
  "it is one of several equal bodies of its mesh, and nothing says which one. " +
  "Delete all its parts and pieces, save, and add the part again here.";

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

// Warnings about a project stay until the user dismisses them: most matter
// before a print, and they are said only once.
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
