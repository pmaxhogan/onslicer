// The pure half of bringing projects up to date: what is new, what the open
// project already has, and what is said about a result.
import type { ApplyResult } from "./host";
import type {
  Answers,
  LinkView,
  Outcome,
  ProjectSettings,
  ProjectUpdate,
  ProjectView,
} from "./types";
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

// Updates that the project open in the slicer took and has not saved yet.
export class Taken {
  private readonly keys = new Map<string, Set<string>>();

  add(p: ProjectView, linkIds: string[]): void {
    const keys = this.keys.get(p.path) ?? new Set();
    for (const l of p.links) if (linkIds.includes(l.id)) keys.add(updateKey(p, l));
    this.keys.set(p.path, keys);
  }

  // The project was saved (its file says it now) or closed (it is lost): all
  // but an unsaved open one.
  keepOnly(open: { path: string | null; dirty: boolean }): void {
    for (const path of this.keys.keys()) {
      if (path !== open.path || !open.dirty) this.keys.delete(path);
    }
  }

  // The projects as the user sees them.
  shown(projects: ProjectView[]): ProjectView[] {
    return projects.map((p) => {
      const keys = this.keys.get(p.path);
      if (!keys) return p;
      const links = p.links.map((l) =>
        l.state === "updateAvailable" && keys.has(updateKey(p, l))
          ? { ...l, state: "inOpenProject" as const }
          : l,
      );
      return { ...p, links };
    });
  }
}

// Whether there is a reason to look for changes while the user is elsewhere:
// projects with parts to follow, unless they asked for none of it.
export function followsChanges(
  projects: ProjectView[],
  updates: ProjectSettings["updates"] | undefined,
): boolean {
  if (updates === undefined || updates === "manual") return false;
  return projects.some((p) => p.links.some((l) => l.state !== "detached"));
}

export interface Question {
  text: string;
  parts: { name: string; lines: string[] }[];
  choices: { label: string; answers: Answers }[];
}

const partName = (file: string) => file.replace(/\.stl$/i, "");
const size = (mm: number[]) =>
  mm.length ? `${mm.map((x) => Number(x.toFixed(2))).join(" x ")} mm` : "not known";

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
  const lines = why ? [why] : [`${plural(done.updated, "part")} updated in ${name}`];
  if (!why && done.skipped) lines[0] += `, ${done.skipped} left as before`;
  if (done.outcome.kind === "done") lines.push(...done.outcome.warnings);
  lines.push(...done.problems);
  return { text: lines.join("\n"), bad: why !== null || done.problems.length > 0 };
}

const NOT_TAKEN: Partial<Record<ApplyResult["status"], string>> = {
  declined: "left as it was",
  notFound: "not found in the open project",
};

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
    lines.push(
      `${names.get(r.linkId) ?? "A part"}: ${r.error || (NOT_TAKEN[r.status] ?? r.status)}`,
    );
    // The user's own answer is not an error.
    bad ||= r.status !== "declined";
  }
  return { text: lines.join("\n") || "Nothing changed", bad };
}
