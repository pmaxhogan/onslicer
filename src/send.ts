// The pure half of the send dialog: which rows it shows, where a send can go,
// and what is said about its result.
import type { Outcome, Part, ProjectView, Sent } from "./types";
import { usesDocument } from "./projects";
import { plural } from "./ui";

// One distinct part, with every instance of it in an assembly.
export interface SendRow {
  name: string;
  note: string;
  parts: Part[];
}

// "group <1> / pin <2>" -> "pin", as the backend names it.
function instancePart(name: string): string {
  const last = name.split(" / ").pop() ?? name;
  return last.replace(/ <[^<>]*>$/, "");
}

export function sendRows(items: Part[]): SendRow[] {
  const rows = new Map<string, SendRow>();
  for (const p of items) {
    // They have no volume to print; the backend leaves them out too.
    if (["sheet", "wire", "point"].includes(p.bodyType)) continue;
    const s = p.source;
    const key = s
      ? [s.documentId, s.wvm, s.wvmId, s.elementId, s.partId, s.configuration].join("\n")
      : p.partId;
    const row = rows.get(key);
    if (row) row.parts.push(p);
    else
      rows.set(key, {
        name: s ? instancePart(p.name) : p.name,
        note: s?.configLabel ?? "",
        parts: [p],
      });
  }
  return [...rows.values()];
}

// Projects that can take parts, those made from the document first.
export function sendTargets(projects: ProjectView[], docId: string): ProjectView[] {
  const usable = projects.filter((p) => !p.error);
  return [
    ...usable.filter((p) => usesDocument(p, docId)),
    ...usable.filter((p) => !usesDocument(p, docId)),
  ];
}

// Why nothing was written, or null when it was.
export function problem(outcome: Outcome): string | null {
  switch (outcome.kind) {
    case "done":
      return null;
    case "open":
      return "The project is open in the slicer. Close it there and try again.";
    case "changed":
      return "The project or a part of it changed in the meantime. Try again.";
    case "refused":
      return outcome.reasons.join("\n") || "The project tool refused.";
    case "moved":
      return `Moved in Onshape: ${outcome.parts.map((p) => p.meshFile).join(", ")}`;
    case "unsure":
      return `Changed a lot in Onshape: ${outcome.parts.map((p) => p.meshFile).join(", ")}`;
    case "failed":
      return outcome.error;
  }
}

// What the user should know after a send that worked.
export function sentText(sent: Sent, name: string): string {
  const lines = [
    sent.added ? `${plural(sent.added, "part")} added to ${name}` : `Nothing new for ${name}`,
  ];
  if (sent.present.length) lines.push(`Already there: ${sent.present.join(", ")}`);
  if (sent.failed.length) lines.push(`Not exported: ${sent.failed.join("; ")}`);
  if (sent.outcome.kind === "done") lines.push(...sent.outcome.warnings);
  return lines.join("\n");
}
