// The Projects view's pure half: what is shown for a project, and which
// projects a search or a document selects. No DOM, no Tauri.
import type { LibraryView, LinkState, LinkView, ProjectView } from "./types";
import { esc, fmtWhen, plural } from "./ui";

const STATES: Record<LinkState, { text: string; title: string }> = {
  current: { text: "up to date", title: "The project has the part as it is in Onshape" },
  tabChanged: {
    text: "may have changed",
    title: "Its document changed in Onshape; whether this part did shows once it is fetched",
  },
  updateAvailable: { text: "update available", title: "The part changed in Onshape" },
  sourceMissing: {
    text: "source missing",
    title: "The tab it was made from is no longer in the Onshape document",
  },
  notChecked: { text: "not checked yet", title: "Onshape was not asked about this part yet" },
  inOpenProject: {
    text: "updated, not saved",
    title: "The project open in the slicer has the new part; save it there to keep it",
  },
  noPart: {
    text: "no linked part here",
    title: "Nothing in the project belongs to it any more; send the part again to add it",
  },
  detached: { text: "not followed", title: "Kept as it is; changes in Onshape are ignored" },
};

function words(query: string): string[] {
  return query.toLowerCase().split(/\s+/).filter(Boolean);
}

function searchText(p: ProjectView): string {
  const links = p.links.flatMap((l) => [
    l.source.document_name,
    l.source.element_name,
    l.source.assembly?.element_name ?? "",
    l.source.part_name,
    l.source.configuration_label,
  ]);
  return [p.name, p.folder, ...links].join("\n").toLowerCase();
}

export function usesDocument(p: ProjectView, docId: string): boolean {
  return p.links.some(
    (l) => l.source.document_id === docId || l.source.assembly?.document_id === docId,
  );
}

// Projects with every word of `query` in their name, folder or sources, and
// made from `docId` if given.
export function filterProjects(
  projects: ProjectView[],
  query: string,
  docId: string | null,
): ProjectView[] {
  const wanted = words(query);
  return projects.filter((p) => {
    if (docId !== null && !usesDocument(p, docId)) return false;
    const text = searchText(p);
    return wanted.every((w) => text.includes(w));
  });
}

export function countState(p: ProjectView, state: LinkState): number {
  return p.links.filter((l) => l.state === state).length;
}

// Projects with at least one part to update: the number on the Projects tab.
export function updatable(projects: ProjectView[]): number {
  return projects.filter((p) => countState(p, "updateAvailable") > 0).length;
}

function chip(state: LinkState, text = STATES[state].text): string {
  return `<span class="chip ${state}" title="${esc(STATES[state].title)}">${esc(text)}</span>`;
}

// Until the part is gone from the project: the link says the new version.
const leftText = (name: string) =>
  `${name || "A part"} was not updated: nothing says which body of the new version it is. ` +
  "Delete it and split the updated part again, or leave it as it is.";

function linkHtml(l: LinkView): string {
  const s = l.source;
  const label = s.configuration_label ? ` (${s.configuration_label})` : "";
  const from = s.assembly
    ? [s.document_name, s.assembly.element_name]
    : [s.document_name, s.element_name];
  const count = s.assembly && s.assembly.count_seen > 1 ? `${s.assembly.count_seen}x ` : "";
  const pieces = l.pieces ? ` <span class="hint">${plural(l.pieces, "piece")}</span>` : "";
  // Only the document the view can open: an instance's part may be in another.
  const doc = s.assembly?.document_id ?? s.document_id;
  return `<li><span class="part">${esc(count + s.part_name + label)}</span>${pieces}
    <button class="link" data-doc="${esc(doc)}">${esc(from.filter(Boolean).join(" / ") || "Onshape")}</button>
    ${chip(l.state)}${l.left.map((part) => `<div class="left">${esc(leftText(part.name))}</div>`).join("")}${
      l.state === "updateAvailable" ? `<div class="change" data-change="${esc(l.id)}"></div>` : ""
    }</li>`;
}

// What the project needs, worst first; nothing when all is well.
function projectChips(p: ProjectView): string {
  const chips: string[] = [];
  const updates = countState(p, "updateAvailable");
  const missing = countState(p, "sourceMissing");
  const changed = countState(p, "tabChanged");
  if (updates) chips.push(chip("updateAvailable", `${plural(updates, "update")} available`));
  if (missing) chips.push(chip("sourceMissing", `${plural(missing, "source")} missing`));
  if (changed) chips.push(chip("tabChanged", `${plural(changed, "part")} may have changed`));
  if (!p.known && p.links.length)
    chips.push(
      `<span class="chip notChecked" title="Not made or opened on this computer: until you open it, only Refresh checks its parts">not opened yet</span>`,
    );
  return chips.join("");
}

// `busy`: an update of it is running.
export function projectHtml(p: ProjectView, revealLabel: string, busy = false): string {
  const updates = countState(p, "updateAvailable");
  const unreadable = p.unreadable
    ? `<div class="error">${esc(plural(p.unreadable, "link"))} made by a newer version of onslicer</div>`
    : "";
  const body = p.error
    ? `<div class="error">${esc(p.error)}</div>`
    : `<ul class="links">${p.links.map(linkHtml).join("")}</ul>${unreadable}`;
  const folder = p.folder && p.folder !== p.name ? ` &middot; ${esc(p.folder)}` : "";
  const old = p.pictureOld
    ? '<div class="hint">The picture is from before the last update.</div>'
    : "";
  return `<div class="noimg">...</div>
    <div class="project-main">
      <div class="project-head"><span class="name">${esc(p.name)}</span>${projectChips(p)}</div>
      <div class="date">${esc(fmtWhen(new Date(p.modifiedMs).toISOString()))}${folder}</div>${old}
      ${body}
    </div>
    <div class="project-actions">
      ${updates ? `<button class="primary update"${busy ? " disabled" : ""}>${busy ? '<span class="spin"></span>' : "Update"}</button>` : ""}
      <button class="${updates ? "open" : "primary open"}">Open</button>
      <button class="reveal">${esc(revealLabel)}</button>
    </div>`;
}

// Shown instead of a list with nothing in it.
export function emptyText(view: LibraryView, filtered: boolean): string {
  return filtered
    ? "No project matches."
    : `No projects yet. Projects made from Onshape parts are kept in ${view.library}`;
}
