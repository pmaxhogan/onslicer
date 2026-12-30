// The pure half of bringing projects up to date: what is new, what the open
// project already has, and what is said about a result.
import type { ApplyResult } from "./host";
import type { PartName } from "./notes";
import type { Cut } from "./picture";
import type {
  Answers,
  LinkView,
  MovedPart,
  Outcome,
  ProjectUpdate,
  ProjectView,
  UnsurePart,
} from "./types";
import { problem } from "./send";
import { esc, plural } from "./ui";

// One state of one part in one project.
function updateKey(p: ProjectView, l: LinkView): string {
  return [p.path, l.id, l.newest ?? ""].join("\n");
}

export function updateKeys(projects: ProjectView[]): string[] {
  return projects.flatMap((p) =>
    p.links.filter((l) => l.state === "updateAvailable").map((l) => updateKey(p, l)),
  );
}

// What the user picked in one dialog. `leaveCut`: links of which only the pieces
// stay as they are, while other parts from the same file have their own answers.
// `leaveSplit`: those of them that are bodies of a split part.
export interface Picked extends Answers {
  leaveCut?: string[];
  leaveSplit?: string[];
}

interface Option {
  label: string;
  answers: Picked;
  // Chosen until the user takes another one.
  first: boolean;
  // For a picture beside it, on the mesh that the project keeps for the part.
  cut?: Cut;
}

export interface Question {
  text: string;
  // `options`: one of them has to be chosen for the part.
  // `legend`: the colours of the pictures, only for when there are any.
  parts: {
    name: string;
    lines: string[];
    // To be read before anything is chosen: stands above the pictures.
    caution?: string;
    link?: string;
    options?: Option[];
    legend?: string;
    // Whether a picture of it before and after would help. Needs `link`.
    compare?: boolean;
  }[];
  // What the pictures are not. Stands under them.
  pictures?: string;
  // `forAll`: whatever is chosen for the parts.
  choices: { label: string; answers: Picked; forAll?: boolean }[];
}

const partName = (file: string) => file.replace(/\.stl$/i, "");
const size = (mm: number[]) =>
  mm.length ? `${mm.map((x) => Number(x.toFixed(2))).join(" x ")} mm` : "not known";

const leaveCut = ({ link, sameName }: UnsurePart): Picked =>
  sameName?.length ? { leaveCut: [link] } : { leave: [link] };

// The place of each reading as a picture. Not some of them: the user compares.
function readingCuts({ readings }: UnsurePart): Cut[] | null {
  const cuts = readings.map(({ pieces, planes = [] }) => ({
    planes,
    sides: planes.length === 1 && new Set(pieces).size > 1,
  }));
  return cuts.length && cuts.every((c) => c.planes.length) ? cuts : null;
}

export const NO_PREVIEW =
  "The pictures show where the cut would have been, not what the update will make.";
const NOT_PROJECT =
  "The pictures show the part in Onshape before and after, not your project with its cuts.";
// A little more than what the pictures leave out (`SAME` there).
const LESS = "differs by less than 0.1 mm";
const NOTHING_SEEN = "No difference of 0.1 mm or more shows in these pictures.";
const TWO_SIDES = "Two sides of the part.";
// Below the pictures of a question (`comparePicture`). `changed`: see `Comparison`.
export function compareLegend(changed: boolean): string {
  if (!changed) return NOTHING_SEEN;
  const lines = "A line in blue or orange is the edge of what is hidden.";
  return `Blue is new, orange is gone, grey is as before or ${LESS}. ${lines} ${TWO_SIDES}`;
}
// Beside those in the list of projects (`besidePictures`).
export function besideLegend(changed: boolean, pictures: number, marked = true): string {
  if (marked && !changed) return NOTHING_SEEN;
  const colours = marked
    ? `Orange goes, blue is new, grey stays or ${LESS}.`
    : "The changes are not marked: this part's mesh cannot be compared reliably.";
  return `${colours}${pictures > 2 ? ` ${TWO_SIDES}` : ""}`;
}

// Beside a warning about a cut (`Shown`).
export const CUT_LEGEND =
  "Yellow and violet are the two sides of the cut, in the part from Onshape. The pictures do not show the pieces in your project.";

// The other cuts, by the names of their parts. Those with a shared name are counted.
export function notPictured(parts: PartName[]): string {
  const names = parts.flatMap((p) => (p.sharedName === undefined ? [p.name] : []));
  const shared = parts.flatMap((p) => p.sharedName ?? []);
  for (const name of new Set(shared)) {
    const count = shared.filter((s) => s === name).length;
    names.push(`${plural(count, "part")} named ${name}`);
  }
  return `No picture for ${names.join(", ")}: only a single flat cut can be shown.`;
}

export const REFUSED_LEGEND =
  "Not updated: shown in the version that the project has, without cuts.";

// A part of a question. `canvas`: where pictures go, or empty without any. The one of a
// choice is in its label, so a click on it is a click on the choice. All the room that they
// can need is there from the start: an answer must not move when they come.
export function partHtml(part: Question["parts"][number], i: number, canvas: string): string {
  const options = (part.options ?? []).map((o, j) => {
    const input = `<input type="radio" name="question-part-${i}" value="${j}"${o.first ? " checked" : ""} />`;
    const picture = o.cut ? canvas : "";
    return `<dd class="choice"><label>${input} <span>${esc(o.label)}</span>${picture}</label></dd>`;
  });
  return (
    `<dl${canvas ? ' class="pictured"' : ""}><dt>${esc(part.name)}</dt>` +
    part.lines.map((l) => `<dd class="line">${esc(l)}</dd>`).join("") +
    (part.caution ? `<dd class="caution">${esc(part.caution)}</dd>` : "") +
    (canvas ? `<dd class="legend">${esc(part.legend ?? compareLegend(true))}</dd>` : "") +
    (canvas && part.compare ? `<dd class="choice">${canvas}</dd>`.repeat(2) : "") +
    options.join("") +
    "</dl>"
  );
}

function legend(part: UnsurePart): string | undefined {
  const cuts = readingCuts(part);
  if (!cuts) return undefined;
  const pieces = [...new Set(part.readings.flatMap((r) => r.pieces))];
  const sides = cuts.filter((c) => c.sides).length;
  return [
    ...(sides ? ["Yellow and violet are the two sides of the cut."] : []),
    ...(sides === cuts.length
      ? []
      : sides
        ? ["If a choice names one piece, yellow is that piece and grey is the rest."]
        : pieces.length === 1
          ? [`Yellow is ${pieces[0]}, grey is the rest.`]
          : ["Yellow is the piece that the choice names, grey is the rest."]),
  ].join(" ");
}

// Where the old cut of a part was. Nobody knows, so what is not certain is only
// proposed, and without a proposal the part stays as it is.
function readingOptions(part: UnsurePart): Option[] {
  const { link, readings } = part;
  const likely = readings.find((r) => r.likely);
  // With more questions about the same file all of it waits until the user picks.
  const waits =
    !likely || fitsNoneTogether(part) || Boolean(part.sameName?.length || part.replaced?.length);
  const pieces = new Set(readings.map((r) => r.pieces.join(", ")));
  const cuts = readingCuts(part);
  return [
    ...readings.map((r, i) => ({
      label:
        r.text +
        (pieces.size > 1 ? ` (${r.pieces.join(", ")})` : "") +
        (r === likely ? " - the likely one" : ""),
      answers: { readings: [{ link, n: r.n }] },
      first: r === likely && !waits,
      ...(cuts ? { cut: cuts[i] } : {}),
    })),
    {
      label: "Leave all parts from this file as they are",
      answers: leaveCut(part),
      first: waits,
      ...(cuts ? { cut: { planes: [], sides: false } } : {}),
    },
  ];
}

// Whether each place fits only one of the two pieces. A cut has the same place for
// both sides, so the mesh that the project keeps may not be the one that was cut. A
// hint and no proof. Not for more pieces: after two cuts each has places of its own.
function fitsNoneTogether({ readings }: UnsurePart): boolean {
  const all = new Set(readings.flatMap((r) => r.pieces));
  return all.size === 2 && readings.every((r) => new Set(r.pieces).size < 2);
}

// Never proposes that it is the same: only the user can know.
function sameOptions(part: UnsurePart): Option[] {
  const { link, replaced, replacedId, sameName } = part;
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
      answers: { ...leaveCut(part), ...(sameName?.length ? { leaveSplit: [link] } : {}) },
      first: true,
    },
  ];
}

// One question for each part that only has the name of the linked one. Until
// the user knows, everything from that file waits: the tool updates nothing of a link
// while one of them is in doubt, also not the linked part itself. It takes no "no", but
// the program that has the project open does.
function namedParts(part: UnsurePart): Question["parts"] {
  const { link, meshFile, sameName = [] } = part;
  const cut = part.unclear || Boolean(part.replaced?.length);
  return sameName.map(({ id, object, sizeHere, sizeLinked, bound }) => {
    const all =
      cut || bound || sameName.length > 1 ? "all parts from this file as they are" : "it as it is";
    return {
      link,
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
        {
          label: `Decide later: leave ${all} for now`,
          answers: { leave: [link] },
          first: true,
        },
        {
          label: "Yes: update it and link it again",
          answers: { sameName: [{ link, id }] },
          first: false,
        },
      ],
    };
  });
}

// Files of which a split part stays as it is although the user said yes to a part
// with its name. With that part the next update would no longer ask about the
// split ones, so such a yes cannot be kept. One beside a cut can.
function yesBesideSplit(all: Answers, more: Picked): string[] {
  const yes = new Set(all.sameName?.map((s) => s.link));
  const split = new Set([...(more.leaveSplit ?? []), ...Object.keys(all.samePart ?? {})]);
  return (more.leaveCut ?? []).filter((link) => yes.has(link) && split.has(link));
}

// Why the answers cannot be taken like that, if so.
export function notKept(asked: Question, picked: Picked): string | null {
  const names = (parts: Question["parts"]) => [...new Set(parts.map((p) => p.name))].join(", ");
  const of = (links: string[] = []) =>
    asked.parts.filter((p) => p.link !== undefined && links.includes(p.link));
  // The tool wants the answers about one file together, so one part that waits
  // would drop the others.
  const answered = new Set([
    ...(picked.sameName ?? []).map((s) => s.link),
    ...(picked.readings ?? []).map((r) => r.link),
    ...Object.keys(picked.samePart ?? {}),
  ]);
  const waiting = of(picked.leave?.filter((link) => answered.has(link)));
  if (waiting.length) {
    return (
      `${names(waiting)}: an answer is only kept when nothing from the same file waits. ` +
      "If one of them is another part, or you are not sure, leave all of them as they are " +
      "for now. Otherwise answer for all of them."
    );
  }
  const mixed = of(yesBesideSplit(picked, picked));
  if (!mixed.length) return null;
  const named = mixed.filter((p) => p.options?.some((o) => o.answers.sameName));
  return (
    `${names(named)}: "Yes" cannot be taken while a split part from the same file stays as it ` +
    'is. Choose "Decide later" for all from this file. If you do not need the old pieces, ' +
    "delete them in the slicer, save, and update again."
  );
}

// The answers in the tool's words. A yes is kept also when the tool skips
// the cut of the same file. "skip" holds for the whole update: another cut that
// changed a lot is then left as it is, too, and asked about at the next one.
export function toSend({ leaveCut = [], leaveSplit, ...answers }: Picked): Answers {
  const wait = yesBesideSplit(answers, { leaveCut, leaveSplit });
  const leave = [...(answers.leave ?? []), ...wait];
  const skips = leaveCut.some((link) => !leave.includes(link));
  return {
    ...answers,
    ...(wait.length
      ? { leave, sameName: answers.sameName?.filter((s) => !wait.includes(s.link)) }
      : {}),
    ...(skips ? { whenUnsure: "skip" } : {}),
  };
}

// What to say when a yes about the same file is dropped with a cut that the user
// skips.
export function skippedYes(all: Answers, more: Picked): string | null {
  return yesBesideSplit(all, more).length
    ? "All parts from the same file as the cut that you skipped were left as they are. " +
        "What you said about the part with its name is asked again."
    : null;
}

export function addAnswers(all: Picked, more: Picked): Picked {
  const leaveCut = [...(all.leaveCut ?? []), ...(more.leaveCut ?? [])];
  const leaveSplit = [...(all.leaveSplit ?? []), ...(more.leaveSplit ?? [])];
  return {
    ...all,
    ...more,
    readings: [...(all.readings ?? []), ...(more.readings ?? [])],
    samePart: { ...all.samePart, ...more.samePart },
    sameName: [...(all.sameName ?? []), ...(more.sameName ?? [])],
    leave: [...(all.leave ?? []), ...(more.leave ?? [])],
    ...(all.moves || more.moves ? { moves: { ...all.moves, ...more.moves } } : {}),
    ...(leaveCut.length ? { leaveCut } : {}),
    ...(leaveSplit.length ? { leaveSplit } : {}),
  };
}

// The same with the answers to the next question: when it is about the same
// names again, the ones from before were for something that has changed.
export function nextAnswers(all: Answers, more: Picked): Answers {
  const again = new Set((more.sameName ?? []).map((s) => s.link));
  const before = all.sameName?.filter((s) => !again.has(s.link));
  return toSend(addAnswers({ ...all, sameName: before }, more));
}

const along = (by: number[] = []) =>
  by
    .map((mm, axis) => [Number(mm.toFixed(2)), "XYZ"[axis]] as const)
    .filter(([mm]) => mm)
    .map(([mm, axis]) => `${mm} mm along ${axis}`)
    .join(", ");

function movedQuestion(moved: MovedPart[], oneAnswer: boolean): Question {
  const many = moved.length > 1;
  const cut = moved.some((p) => p.cut);
  const text =
    (many
      ? "These parts seem to have moved as a whole inside their Onshape tabs. "
      : "The part seems to have moved as a whole inside its Onshape tab. ") +
    // A cut part that only grew can look the same to the tool.
    (cut
      ? `Should ${many ? "they, or their cuts," : "it, or its cut,"} move here as well? ` +
        `If ${many ? "one" : "it"} only grew, keep the place.`
      : `Should ${many ? "they" : "it"} move on the plate as well?`) +
    (oneAnswer && many ? " Your answer goes for all of them." : "");
  const links = [...new Set(moved.map((p) => p.link ?? ""))];
  if (oneAnswer || links.length < 2 || links.includes("")) {
    return {
      text,
      pictures: NOT_PROJECT,
      parts: moved.map((p, i) => ({
        name: partName(p.meshFile),
        // One picture for a cut and a whole part of one link.
        ...(p.link
          ? { link: p.link, compare: moved.findIndex((q) => q.link === p.link) === i }
          : {}),
        lines: [along(p.by), `Keep: ${p.stay}`, `Move: ${p.follow}`].filter(Boolean),
      })),
      choices: [
        { label: many ? "Keep their places" : "Keep its place", answers: { whenMoved: "stay" } },
        { label: many ? "Move them along" : "Move it along", answers: { whenMoved: "follow" } },
      ],
    };
  }
  const answer = (link: string, move: "stay" | "follow") => ({ moves: { [link]: move } });
  return {
    text,
    pictures: NOT_PROJECT,
    // A cut and a whole part can be of one link.
    parts: links.map((link) => {
      const parts = moved.filter((p) => p.link === link);
      const say = (key: "stay" | "follow") => [...new Set(parts.map((p) => p[key]))].join(" ");
      return {
        link,
        compare: true,
        name: partName(parts[0].meshFile),
        lines: [...new Set(parts.map((p) => along(p.by)))].filter(Boolean),
        options: [
          { label: `Keep: ${say("stay")}`, answers: answer(link, "stay"), first: true },
          { label: `Move: ${say("follow")}`, answers: answer(link, "follow"), first: false },
        ],
      };
    }),
    choices: [
      { label: "Continue", answers: {} },
      {
        label: "Move all along",
        answers: links.map((link) => answer(link, "follow")).reduce(addAnswers, {}),
        forAll: true,
      },
    ],
  };
}

const ONLY_SHAPE = "cut-found-by-shape";
const LARGE = "cut-large-change";
// Those of which only the tool can say what is in doubt (`said`).
const SAID = ["cut-older-place", ONLY_SHAPE];

// The tool leaves all of a link when anything of it is left.
const leaveFiles = (files: number): string =>
  files > 1 ? "Leave these files as they are" : "Leave this file as it is";

// Doubts that only the tool can put into words (`said`), also beside a cut that changed a
// lot. One answer goes for all: "apply" or "skip". Neither updates a part that only has the
// shape of a piece.
function saidQuestion(parts: UnsurePart[], skip: Question["choices"][number]): Question {
  const has = (p: UnsurePart, code: string) => Boolean(p.reasons?.includes(code));
  const shape = parts.filter((p) => has(p, ONLY_SHAPE));
  const others = parts.filter((p) => !has(p, ONLY_SHAPE));
  const large = others.some((p) => has(p, LARGE));
  const text = [
    ...(others.length
      ? [
          (large
            ? "You cut a part in the slicer, and it changed a lot in Onshape since. The cuts may " +
              "end up in the wrong place. "
            : "") + "Look at what is in doubt before you update.",
        ]
      : []),
    ...(shape.length
      ? [
          "Some parts only have the shape of a piece of a linked part. No answer here updates " +
            "them, nor anything else from the same file. Open the project in the slicer and " +
            "update it there: it asks you whether they are pieces. Or delete them, save, and " +
            "send the part again.",
        ]
      : []),
  ];
  return {
    text: text.join("\n\n"),
    pictures: NOT_PROJECT,
    parts: parts.map((p) => {
      const sizes = has(p, LARGE) && !has(p, ONLY_SHAPE);
      return {
        name: partName(p.meshFile),
        ...(p.link ? { link: p.link, compare: sizes && p.sizeAfter.length > 0 } : {}),
        lines: [
          ...(p.said ?? []),
          ...(sizes ? [`Before: ${size(p.sizeBefore)}`, `After: ${size(p.sizeAfter)}`] : []),
        ],
      };
    }),
    choices: others.length
      ? [
          skip,
          ...(others.some((p) => !has(p, LARGE) || p.sizeAfter.length)
            ? [{ label: "Update anyway", answers: { whenUnsure: "apply" as const } }]
            : []),
        ]
      : [
          {
            label: leaveFiles(parts.length),
            answers: { leave: parts.map((p) => p.link) },
          },
        ],
  };
}

// What the user has to decide before the update can go on, if anything. The
// first choice is the careful one. The program around the page takes only one
// answer for all moved parts (`oneAnswer`).
export function question(outcome: Outcome, oneAnswer = false): Question | null {
  if (outcome.kind === "moved") return movedQuestion(outcome.parts, oneAnswer);
  // Before anything else about cuts: "Update anyway" would take the likely one.
  const parts = outcome.kind === "unsure" ? outcome.parts : [];
  const unclear = parts.filter((p) => p.unclear);
  const replaced = parts.filter((p) => p.replaced?.length);
  const named = parts.flatMap(namedParts);
  if (unclear.length || replaced.length || named.length) {
    const where =
      "This was cut in the slicer without a record of the cut, and the pieces fit more than " +
      "one. Where was it cut? Positions are those in the Onshape part.";
    const same =
      "One body of a split part is gone in Onshape, and another one is new. Is it the same part " +
      "after a large change? If not, delete the old one in the slicer and update again.";
    const name =
      "A part here has the name of a linked part, but nothing else says that it is that part. " +
      "Is it? If it is another part, open the project in the slicer and update it there: " +
      "there you can answer No.";
    const kept = parts.find((p) => p.backups)?.backups;
    const wayBack =
      " A yes cannot be undone here, but the project from before is kept beside it, in " +
      `.onslicer/backups${kept ? `, for the next ${plural(kept, "update")}` : ""}.`;
    return {
      text: [
        ...(unclear.length ? [where] : []),
        ...(replaced.length ? [named.length ? same : same + wayBack] : []),
        ...(named.length ? [name + wayBack] : []),
      ].join("\n\n"),
      parts: [
        ...unclear.map((p) => ({
          link: p.link,
          name: partName(p.meshFile),
          lines: p.stuck ? [p.stuck] : [],
          caution: fitsNoneTogether(p)
            ? "No place fits more than one piece, so the part in the project may be newer " +
              "than the pieces. Then none of these places is right: leave the part as it " +
              "is, or delete the pieces in the slicer, save, and update again. The update " +
              "does not bring them back. If nothing from that file is left in the project " +
              "then, send the part again instead."
            : undefined,
          options: readingOptions(p),
          legend: legend(p),
        })),
        ...replaced.map((p) => ({
          link: p.link,
          name: partName(p.meshFile),
          lines: (p.replaced ?? []).map(
            (r) => `${r.part}: ${size(r.sizeBefore)} before, ${size(r.sizeAfter)} now`,
          ),
          options: sameOptions(p),
          compare: true,
        })),
        ...named,
      ],
      choices: [{ label: "Continue", answers: {} }],
      pictures: [
        ...(unclear.length || !replaced.length ? [NO_PREVIEW] : []),
        ...(replaced.length ? [NOT_PROJECT] : []),
      ].join(" "),
    };
  }
  if (outcome.kind === "unsure") {
    const many = outcome.parts.length > 1;
    // With a code the program around the page asks the rest itself, after "apply".
    const asks = (p: UnsurePart) => Boolean(p.code);
    // The program around the page asks about single parts, and says itself what it left.
    const fromHost = outcome.parts.some((p) => p.message || asks(p));
    const files = new Set(outcome.parts.map((p) => p.link)).size;
    const skip = {
      label: fromHost ? (many ? "Skip these parts" : "Skip this part") : leaveFiles(files),
      answers: { whenUnsure: "skip" as const, leaveCut: outcome.parts.map((p) => p.link) },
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
    if (outcome.parts.some((p) => p.reasons?.some((r) => SAID.includes(r))))
      return saidQuestion(outcome.parts, skip);
    // The program around the page asks once for all parts of a file, and its numbers
    // can be those of another one than its text is about. So never both, and no
    // picture either.
    const said = outcome.parts.some((p) => p.message && !asks(p));
    return {
      text: said
        ? "You cut this in the slicer, and it changed in Onshape since. The cuts may end up in " +
          "the wrong place. Your answer can hold for several parts that came from a file of " +
          "the same name."
        : "You cut this in the slicer, and it changed a lot in Onshape since. " +
          "The cuts may end up in the wrong place.",
      pictures: NOT_PROJECT,
      parts: outcome.parts.map((p) => ({
        name: partName(p.meshFile),
        link: p.link,
        // Without a size the tool did not find the part in the new mesh.
        compare: p.message || asks(p) ? undefined : p.sizeAfter.length > 0,
        lines: asks(p)
          ? [p.message ?? "", "The slicer asks you about this one."].filter(Boolean)
          : p.message
            ? [p.message]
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

// What was updated although the rest was not.
const partly = (updated: number, name: string): string =>
  `${plural(updated, "part")} updated in ${name}, the rest is as before`;

// What is said when the user closes a question, after `answers` to the ones
// before it. Those were promised to be kept, and are only with the last one.
export function closedText(updated: number, name: string, answers: Answers): string | null {
  const lost = answers.sameName?.length
    ? ". The update was not finished, so what you said about parts with the name of a linked " +
      "one may be asked again"
    : "";
  if (updated) return partly(updated, name) + lost;
  return lost ? `Nothing updated in ${name}${lost}` : null;
}

// What came of an update of a closed project; not for a question.
export function updatedText(done: ProjectUpdate, name: string): { text: string; bad: boolean } {
  const why = problem(done.outcome);
  const left = done.skipped ? `${done.skipped} left as before` : "";
  const lines = why
    ? [why, ...(done.updated ? [partly(done.updated, name)] : []), done.lastStep ?? ""].filter(
        Boolean,
      )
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

const UNCLEAR = {
  added:
    "the app answered something this version does not know. " +
    "Check whether the part is in the project before you save it.",
  updated:
    "the app answered something this version does not know. " +
    "Check the part in the project before you save it.",
};

function notTaken(r: ApplyResult, verb: "updated" | "added"): string {
  if (r.unclear) return [UNCLEAR[verb], r.error].filter(Boolean).join(" ");
  if (r.code === "split-equal-bodies") return EQUAL_BODIES;
  return r.error || (NOT_TAKEN[r.status] ?? r.status);
}

const LEFT_IN_PART = "The project may be changed in part. Check it before you save it.";

const isLeftInPart = (r: ApplyResult): boolean => !r.ok && r.status === "left-in-part";

// Whether the project has the part, or may have it: then its mesh file has to stay.
export const mayBeThere = (r: ApplyResult): boolean =>
  r.ok || isLeftInPart(r) || Boolean(r.unclear);

const named = (names: Map<string, string>, r: ApplyResult): string =>
  names.get(r.linkId) ?? "A part";

// What the host says when it left the project halfway. That is about all parts together,
// so it is said once, whichever part it stands at.
export const leftInPart = (results: ApplyResult[]): string[] => [
  ...new Set(results.filter(isLeftInPart).map((r) => r.error || LEFT_IN_PART)),
];

// What the host says about links it changed.
export function linkWarnings(results: ApplyResult[], names: Map<string, string>): string[] {
  return results.flatMap((r) => (r.warnings ?? []).map((w) => `${named(names, r)}: ${w}`));
}

// What is to be read also when the notice is gone.
export function toKeep(
  results: ApplyResult[],
  names: Map<string, string>,
  verb: "updated" | "added",
): string[] {
  const unclear = results.filter((r) => r.unclear);
  return [
    ...leftInPart(results),
    ...unclear.map((r) => `${named(names, r)}: ${notTaken(r, verb)}`),
    ...linkWarnings(results, names),
  ];
}

// The same for the project that is open around this page.
export function appliedText(
  results: ApplyResult[],
  names: Map<string, string>,
  verb: "updated" | "added",
): { text: string; bad: boolean } {
  const ok = results.filter((r) => r.ok).length;
  const halfway = leftInPart(results);
  const lines = ok ? [`${plural(ok, "part")} ${verb}. Save the project to keep it.`] : [];
  lines.push(...halfway);
  let bad = halfway.length > 0;
  for (const r of results.filter((r) => !r.ok && !isLeftInPart(r))) {
    lines.push(`${named(names, r)}: ${notTaken(r, verb)}`);
    // The user's own answer is not an error.
    bad ||= r.status !== "declined";
  }
  lines.push(...linkWarnings(results, names));
  return { text: lines.join("\n") || "Nothing changed", bad };
}
