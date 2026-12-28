// @vitest-environment jsdom
// The page as it is, with a made-up engine behind it. There is no layout here: what moves
// and what is in view can only be seen in a browser.
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type Cut, cutPictures } from "./picture";
import type {
  AuthSettings,
  CallStats,
  Doc,
  LibraryView,
  Part,
  Pending,
  ProjectView,
} from "./types";

// Really drawing too much takes seconds, and many more with coverage: picture.test.ts has
// that the drawing is given up. Here only what the page says then.
const drawing = vi.hoisted(() => ({ isTooMuch: false }));
vi.mock(import("./picture"), async (importOriginal) => {
  const real = await importOriginal();
  const cutPictures: typeof real.cutPictures = (...args) =>
    drawing.isTooMuch ? null : real.cutPictures(...args);
  return { ...real, cutPictures };
});

type Args = Record<string, unknown>;
type Answer = (args: Args) => unknown;

const html = readFileSync("src/index.html", "utf8").replace(/<script.*?<\/script>/gs, "");
const forever = () => new Promise(() => {});
// An answer that throws this: the engine never got the call.
const notReached = new TypeError("Failed to fetch");
const settle = async () => {
  for (let i = 0; i < 12; i++) await new Promise((done) => setTimeout(done));
};
// For tests that draw much: with coverage, on a slow computer, 5 seconds are not enough.
const DRAWS_MUCH = { timeout: 60_000 };
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47]).buffer;
const NONE = new ArrayBuffer(0);

const doc = (n: number): Doc => ({
  id: `d${n}`,
  name: `box ${n}`,
  modifiedAt: "2026-12-01T00:00:00Z",
  workspaceId: "w",
  thumbHref: `https://cad.onshape.com/d${n}`,
});
const tab = (n: number) => ({
  id: `e${n}`,
  name: `parts ${n}`,
  elementType: "PARTSTUDIO",
  dataType: null,
  microversionId: "m",
  printable: true,
  thumbHref: null as string | null,
});
const part = (n: number): Part => ({
  partId: `p${n}`,
  name: `lid ${n}`,
  bodyType: "solid",
  isMesh: false,
  thumbHref: `https://cad.onshape.com/p${n}`,
});
const stats: CallStats = {
  session: 0,
  total: 0,
  since: null,
  keys: { today: 0, year: 0, limit: 1, dayBudget: 1, refused: false },
  requests: {},
  usedUp: null,
  pausedSecs: null,
};
const list = (items: unknown[]) => ({ fetchedAt: "2026-12-01T00:00:00Z", items, fromCache: true });

type Corner = number[];

// A binary STL file.
function stl(faces: Corner[][]): ArrayBuffer {
  const file = new ArrayBuffer(84 + 50 * faces.length);
  const data = new DataView(file);
  data.setUint32(80, faces.length, true);
  faces.forEach((face, i) =>
    face.flat().forEach((v, k) => data.setFloat32(96 + 50 * i + 4 * k, v, true)),
  );
  return file;
}

// A tetrahedron, `times` over each other.
function mesh(size: number, times = 1): ArrayBuffer {
  const [o, x, y, z] = [
    [0, 0, 0],
    [size, 0, 0],
    [0, size, 0],
    [0, 0, size],
  ];
  const sides = [
    [o, y, x],
    [o, x, z],
    [o, z, y],
    [x, y, z],
  ];
  return stl(Array.from({ length: times }, () => sides).flat());
}

// From one corner to the one opposite.
type Box = [number, number, number, number, number, number];

function boxes(...all: Box[]): ArrayBuffer {
  const sides = ["0462", "1375", "0154", "2673", "0231", "4576"];
  return stl(
    all.flatMap((b) =>
      sides.flatMap((side) => {
        const at = (c: string) => [0, 1, 2].map((k) => b[(Number(c) >> k) & 1 ? k + 3 : k]);
        const [p, q, r, s] = [...side].map(at);
        return [
          [p, q, r],
          [p, r, s],
        ];
      }),
    ),
  );
}

// Everything that is observed is in view, but for what a test takes out.
let outOfView = "";
class InView {
  constructor(private seen: IntersectionObserverCallback) {}
  observe(target: Element): void {
    const entry = { target, isIntersecting: true } as IntersectionObserverEntry;
    // Not at once: a row is observed before it is put into the page.
    setTimeout(() => {
      if (outOfView && target.closest(outOfView)) return;
      this.seen([entry], this as unknown as IntersectionObserver);
    });
  }
  unobserve(): void {}
  disconnect(): void {}
}

const all = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)];
function one(selector: string): HTMLElement {
  const found = document.querySelector<HTMLElement>(selector);
  if (!found) throw new Error(`no ${selector}`);
  return found;
}
const mouse = (what: "pointerdown" | "pointerup") => dispatchEvent(new PointerEvent(what));

let calls: { command: string; args: Args }[] = [];
const asked = (command: string) => calls.filter((c) => c.command === command);
let answers: Record<string, Answer> = {};
let pen: () => object | null;
// What the engine has for the page from the start.
let pending: Pending | null = null;

async function start(own: Record<string, Answer>, keys = false): Promise<void> {
  answers = {
    get_check_status: ({ after }) =>
      after === null ? { version: 1, stale: [], perProject: [] } : forever(),
    list_slicers: () => ({ slicers: [], selected: null }),
    get_project_settings: () => ({ library: null, updates: "onClick", objects: "perPart" }),
    get_auto_save: () => false,
    get_auth_settings: () => ({
      mode: keys ? "apiKey" : "session",
      hasApiKeys: keys,
      username: "",
      hasPassword: false,
      hasSession: !keys,
    }),
    get_docs: () => ({ ...list([1, 2, 3, 4, 5].map(doc)), newCalls: 0 }),
    get_call_stats: () => stats,
    list_projects: () => ({ library: "/lib", projects: [] }),
    get_thumb: () => PNG,
    get_elements: () => ({ ...list([tab(1), tab(2)]), docModifiedAt: null, withThumbs: true }),
    peek_parts: () => null,
    peek_inputs: () => null,
    get_parts: ({ elementId }) => list([part(elementId === "e1" ? 1 : 2)]),
    get_project_tool: () => ({ template: "t", missing: null, canAdd: true }),
    get_send_pictures: () => true,
    get_item_thumb: () => NONE,
    get_part_mesh: () => NONE,
    ...own,
  };
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url === "/api/pending" && pending) return Response.json(pending);
    if (url.startsWith("/api/pending")) return forever();
    if (url === "/api/health") return Response.json({ version: "1" });
    const command = url.replace("/api/call/", "");
    const args = JSON.parse(String(init.body)) as Args;
    calls.push({ command, args });
    try {
      const answer = await (answers[command]?.(args) ?? null);
      return answer instanceof ArrayBuffer ? new Response(answer) : Response.json(answer);
    } catch (e) {
      if (e === notReached) throw e;
      return Response.json({ error: String(e) }, { status: 422 });
    }
  });
  await import("./main");
  await settle();
}

beforeEach(() => {
  vi.resetModules();
  drawing.isTooMuch = false;
  calls = [];
  pending = null;
  pen = () => ({ putImageData() {}, clearRect() {}, fillText() {} });
  document.documentElement.innerHTML = html.replace(/^[^]*?<html[^>]*>/, "");
  sessionStorage.clear();
  history.replaceState(null, "", "/?embedded=1#token=t");
  vi.stubGlobal("IntersectionObserver", InView);
  outOfView = "";
  vi.stubGlobal("ImageData", class {});
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) {
      this.open = true;
    },
    close(this: HTMLDialogElement) {
      this.open = false;
      this.dispatchEvent(new Event("close"));
    },
  });
  vi.restoreAllMocks();
  HTMLCanvasElement.prototype.getContext = (() => pen()) as never;
  vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:picture");
});

// The page of one test must not go on in the next one.
afterEach(() => {
  const last = Number(window.setTimeout(() => {}));
  for (let id = 1; id <= last; id++) window.clearTimeout(id);
});

// Answers that are given by hand, in the order they were asked for.
function byHand() {
  const waiting: { args: Args; give: (answer: unknown) => void }[] = [];
  const answer: Answer = (args) => new Promise((give) => waiting.push({ args, give }));
  const next = async (what: unknown) => {
    waiting.shift()?.give(what);
    await settle();
  };
  return { waiting, answer, next };
}

describe("pictures from Onshape", () => {
  it("do not hold up a click, and those of an opened document go first", async () => {
    const pictures = byHand();
    const ofTabs = byHand();
    await start({
      get_thumb: pictures.answer,
      get_item_thumb: ofTabs.answer,
      get_elements: () => list([{ ...tab(1), thumbHref: "https://cad.onshape.com/e1" }]),
    });
    expect(all("#grid .card")).toHaveLength(5);
    expect(pictures.waiting).toHaveLength(3);

    all("#grid .card")[4].click();
    await settle();
    expect(all("#dlg-body .card.item")).toHaveLength(1);
    expect(ofTabs.waiting).toHaveLength(0);
    await pictures.next(PNG);
    expect(ofTabs.waiting).toHaveLength(1);
    expect(asked("get_thumb")).toHaveLength(3);

    await ofTabs.next(PNG);
    expect(all("#dlg-body .card.item img")).toHaveLength(1);
    for (let i = 0; i < 4; i++) await pictures.next(PNG);
    expect(all("#grid img")).toHaveLength(5);
  });

  // The browser has six connections, and two are taken for good.
  for (const keys of [true, false])
    it(`leave a connection free for a click, with ${keys ? "keys" : "a sign-in"}`, async () => {
      const pictures = byHand();
      const slow = byHand();
      const most = keys ? 2 : 3;
      await start(
        {
          get_docs: () => ({ ...list([1, 2, 3, 4, 5, 6, 7, 8, 9].map(doc)), newCalls: 0 }),
          get_thumb: pictures.answer,
          get_elements: (args) =>
            (args.doc as Doc).id === "d1"
              ? slow.answer(args)
              : { ...list([tab(1)]), withThumbs: true },
        },
        keys,
      );
      expect(pictures.waiting).toHaveLength(most);
      // A list of tabs takes long, and nobody waits for it any more.
      all("#grid .card")[0].click();
      await settle();
      one("#dlg-close").click();
      expect(slow.waiting).toHaveLength(1);
      // Those that are out are not called back.
      expect(pictures.waiting).toHaveLength(most);
      await pictures.next(PNG);
      expect(pictures.waiting).toHaveLength(2);
      await pictures.next(PNG);
      expect(pictures.waiting).toHaveLength(2);
      // Another document has its tabs at once.
      all("#grid .card")[1].click();
      await settle();
      expect(all("#dlg-body .card.item")).toHaveLength(1);
      expect(pictures.waiting).toHaveLength(2);
      await slow.next(list([]));
      expect(pictures.waiting).toHaveLength(most);
    });

  it("are one more at a time once the user signs in without keys", async () => {
    const pictures = byHand();
    await start(
      {
        get_docs: () => ({ ...list([1, 2, 3, 4, 5, 6].map(doc)), newCalls: 0 }),
        get_thumb: pictures.answer,
        save_auth_settings: () => ({
          mode: "session",
          hasApiKeys: true,
          username: "",
          hasPassword: false,
          hasSession: true,
        }),
      },
      true,
    );
    expect(pictures.waiting).toHaveLength(2);
    one("#settings-save").click();
    await settle();
    expect(asked("save_auth_settings")).toHaveLength(1);
    expect(pictures.waiting).toHaveLength(3);
  });

  it("go on as before after a request that failed", async () => {
    const pictures = byHand();
    await start({
      get_docs: () => ({ ...list([1, 2, 3, 4, 5, 6, 7, 8, 9].map(doc)), newCalls: 0 }),
      get_thumb: pictures.answer,
      get_elements: () => Promise.reject("no answer from Onshape"),
    });
    for (const n of [0, 1, 2]) {
      all("#grid .card")[n].click();
      await settle();
      one("#dlg-close").click();
    }
    expect(asked("get_elements")).toHaveLength(3);
    await pictures.next(PNG);
    expect(pictures.waiting).toHaveLength(3);
  });

  it("are not asked for any more for a document that was closed", async () => {
    const pictures = byHand();
    await start({
      get_thumb: pictures.answer,
      get_elements: () => list([{ ...tab(1), thumbHref: "https://cad.onshape.com/e1" }]),
    });
    all("#grid .card")[0].click();
    await settle();
    one("#dlg-close").click();
    for (let i = 0; i < 5; i++) await pictures.next(PNG);
    expect(asked("get_item_thumb")).toHaveLength(0);
    // Opened again, it has its picture.
    all("#grid .card")[0].click();
    await settle();
    expect(asked("get_item_thumb")).toHaveLength(1);
  });

  it("are missed in a line that comes when no button of the mouse is held", async () => {
    const refused = { ...stats, usedUp: "none left (402)" };
    let now: CallStats = refused;
    await start({
      get_call_stats: () => now,
      get_thumb: ({ doc }) => {
        if ((doc as Doc).id === "d1") return PNG;
        throw "none left (402)";
      },
    });
    const line = one("#grid + .no-pictures");
    // The page waits a moment, as many can fail together.
    await vi.waitFor(() => expect(line.hidden).toBe(false));
    expect(line.textContent).toBe("No new pictures: none left (402). Refresh tries again.");

    mouse("pointerdown");
    now = stats;
    one("#refresh").click();
    await settle();
    expect(line.hidden).toBe(false);
    mouse("pointerup");
    await settle();
    expect(line.hidden).toBe(true);
  });
});

describe("the line about missing pictures", () => {
  it("goes when the pause that Onshape wanted is over", async () => {
    let now: CallStats = { ...stats, pausedSecs: 0.1 };
    await start({ get_call_stats: () => now });
    const line = one("#grid + .no-pictures");
    expect(line.hidden).toBe(false);
    expect(line.textContent).toContain("too many requests (429)");
    // Whatever the start of the page still asks for.
    await new Promise((done) => setTimeout(done, 250));
    now = stats;
    await vi.waitFor(() => expect(line.hidden).toBe(true));
  });
});

describe("the page to send parts", () => {
  const open = async (n: number) => {
    if (!all("#dlg-body .send").length) {
      all("#grid .card")[0].click();
      await settle();
    }
    all("#dlg-body .dgrid > .card .send")[n].click();
    await settle();
  };

  it("opens its list at the top", async () => {
    await start({});
    await open(0);
    one("#send-parts").scrollTop = 120;
    one("#send-close").click();
    await open(1);
    expect(one("#send-parts").textContent).toContain("lid 2");
    expect(one("#send-parts").scrollTop).toBe(0);
  });

  it("has its pictures also when it was closed while they waited, and opened again", async () => {
    const pictures = byHand();
    // Its cards ask for the same pictures.
    outOfView = "#dlg";
    await start({
      get_thumb: pictures.answer,
      get_item_thumb: ({ mayAsk }) => (mayAsk ? PNG : NONE),
    });
    await open(0);
    one("#send-close").click();
    await open(0);
    expect(all("#send-parts img")).toHaveLength(0);
    await pictures.next(PNG);
    expect(all("#send-parts img")).toHaveLength(1);
    expect(asked("get_item_thumb").filter((c) => c.args.mayAsk)).toHaveLength(1);
  });

  it("has its pictures before those of the window behind, also one that both want", async () => {
    const pictures = byHand();
    const parts = [1, 2, 3, 4, 5, 6].map(part);
    await start({
      get_docs: () => ({ ...list([doc(1)]), newCalls: 0 }),
      get_elements: () => list([{ ...tab(1), printable: true }]),
      get_parts: () => list(parts),
      get_item_thumb: (args) => (args.mayAsk ? pictures.answer(args) : NONE),
    });
    all("#grid .card")[0].click();
    await settle();
    one("#dlg-body .expand").click();
    await settle();
    expect(pictures.waiting.map((w) => (w.args.part as Part).partId)).toEqual(["p1", "p2", "p3"]);
    // Scrolled to the last row.
    outOfView = "#send-parts label:not(:last-child)";
    all("#dlg-body .pgrid .send").at(-1)!.click();
    await settle();
    expect(all("#send-parts label")).toHaveLength(6);
    await pictures.next(PNG);
    expect((pictures.waiting.at(-1)?.args.part as Part).partId).toBe("p6");
    expect(asked("get_item_thumb").filter((c) => c.args.mayAsk)).toHaveLength(4);
  });

  it("has all its pictures before those of the window behind, also with keys", async () => {
    const pictures = byHand();
    const parts = [1, 2, 3, 4, 5, 6].map(part);
    await start(
      {
        get_docs: () => ({ ...list([doc(1)]), newCalls: 0 }),
        get_elements: () => list([tab(1)]),
        get_parts: () => list(parts),
        get_item_thumb: (args) => (args.mayAsk ? pictures.answer(args) : NONE),
      },
      true,
    );
    all("#grid .card")[0].click();
    await settle();
    one("#dlg-body .expand").click();
    await settle();
    outOfView = "#send-parts label:nth-child(-n + 3)";
    all("#dlg-body .pgrid .send").at(-1)!.click();
    await settle();
    one("#send-pictures").click();
    await settle();
    for (let i = 0; i < 4; i++) await pictures.next(PNG);
    const order = asked("get_item_thumb").filter((c) => c.args.mayAsk);
    expect(order.map((c) => (c.args.part as Part).partId)).toEqual([
      ...["p1", "p2"],
      ...["p4", "p5", "p6"],
      "p3",
    ]);
  });

  it("offers its pictures, also when the one before was slow and a button is held", async () => {
    const first = byHand();
    await start(
      {
        get_part_mesh: (args) => ((args.part as Part).partId === "p1" ? first.answer(args) : NONE),
      },
      true,
    );
    await open(0);
    one("#send-close").click();
    mouse("pointerdown");
    await open(1);
    await first.next(NONE);
    mouse("pointerup");
    await settle();
    expect(one("#send-pictures").hidden).toBe(false);
    expect(one("#send-pictures").textContent).toContain("up to 1 API call");
  });

  it("says in the place of the button that Onshape refuses", async () => {
    let now = stats;
    const picture = byHand();
    await start(
      {
        get_call_stats: () => now,
        get_item_thumb: (args) => (args.mayAsk ? picture.answer(args) : NONE),
      },
      true,
    );
    await open(0);
    const note = one("#send-pictures + #send-pictures-note");
    expect(note.hidden).toBe(true);
    one("#send-pictures").click();
    now = { ...stats, usedUp: "none left (402)" };
    await picture.next(Promise.reject("none left (402)"));
    expect(note.hidden).toBe(false);
    expect(note.textContent).toBe("No new pictures: no API calls left (402)");
    expect(note.title).toContain("Refresh tries again");
    expect(one("#send-pictures").hidden).toBe(true);
  });

  for (const keys of [true, false])
    it(`goes on when a pause is over, with ${keys ? "keys" : "a sign-in"}`, async () => {
      let now = stats;
      await start(
        {
          get_call_stats: () => now,
          get_item_thumb: ({ mayAsk }) => {
            if (!mayAsk) return NONE;
            if (now.pausedSecs || !asked("get_item_thumb").some((c) => c.args.again)) {
              asked("get_item_thumb").at(-1)!.args.again = true;
              now = { ...stats, pausedSecs: 0.3 };
              throw "too many (429)";
            }
            return PNG;
          },
        },
        keys,
      );
      outOfView = "#dlg";
      await open(0);
      const note = one("#send-pictures-note");
      if (keys) {
        one("#send-pictures").click();
        await settle();
      }
      expect(note.hidden).toBe(false);
      expect(note.textContent).toContain("(429)");
      now = stats;
      await vi.waitFor(() => expect(note.hidden).toBe(true));
      await settle();
      // What was refused is offered or asked for again.
      expect(one("#send-pictures").hidden).toBe(!keys);
      expect(all("#send-parts img")).toHaveLength(keys ? 0 : 1);
    });

  it("offers them again after each pause with keys, as it asks for none by itself", async () => {
    let pausedUntil = 0;
    outOfView = "#dlg";
    const left = () => (pausedUntil - Date.now()) / 1000;
    await start(
      {
        get_call_stats: () => ({ ...stats, pausedSecs: left() > 0 ? left() : null }),
        get_item_thumb: ({ mayAsk }) => {
          if (!mayAsk) return NONE;
          pausedUntil = Date.now() + 100;
          throw "too many (429)";
        },
      },
      true,
    );
    const button = one("#send-pictures");
    await open(0);
    for (let n = 1; n <= 4; n++) {
      await vi.waitFor(() => expect(button.hidden).toBe(false));
      expect(button.textContent).toBe("Show pictures (uses up to 1 API call)");
      button.click();
      await settle();
      expect(button.hidden).toBe(true);
      expect(asked("get_item_thumb").filter((c) => c.args.mayAsk)).toHaveLength(n);
    }
    await vi.waitFor(() => expect(button.hidden).toBe(false));
  });

  it("goes on by itself only twice while Onshape wants one pause after another", async () => {
    let pausedUntil = 0;
    let takesAll = false;
    outOfView = "#dlg";
    const left = () => (pausedUntil - Date.now()) / 1000;
    await start({
      get_call_stats: () => ({ ...stats, pausedSecs: left() > 0 ? left() : null }),
      get_item_thumb: ({ mayAsk }) => {
        if (!mayAsk) return NONE;
        if (takesAll) return PNG;
        pausedUntil = Date.now() + 100;
        throw "too many (429)";
      },
    });
    const pictures = () => asked("get_item_thumb").filter((c) => c.args.mayAsk).length;
    const [button, note] = [one("#send-pictures"), one("#send-pictures-note")];
    await open(0);
    expect(note.textContent).toContain("(429)");
    await vi.waitFor(() => expect(button.hidden).toBe(false));
    expect(pictures()).toBe(3);
    expect(note.hidden).toBe(true);
    expect(button.textContent).toBe("Show pictures (Onshape had too many requests)");
    await new Promise((done) => setTimeout(done, 400));
    expect(pictures()).toBe(3);

    // A click is one more try.
    button.click();
    await settle();
    expect([button.hidden, note.hidden]).toEqual([true, false]);
    await vi.waitFor(() => expect(button.hidden).toBe(false));
    await new Promise((done) => setTimeout(done, 400));
    expect(pictures()).toBe(4);
    takesAll = true;
    button.click();
    await settle();
    expect([button.hidden, note.hidden]).toEqual([true, true]);
    expect(all("#send-parts img")).toHaveLength(1);
  });

  describe("to the project that is open around the page", () => {
    afterEach(() => void Reflect.deleteProperty(window, "wx"));

    const path = "/lib/box/box.3mf";
    const project = { path, name: "box", folder: "box", modifiedMs: 1, links: [] };
    const rest = { unreadable: 0, error: null, known: true, pictureOld: false };
    // `results`: what the app says became of the two parts.
    const add = async (results: object[], more: Record<string, Answer> = {}) => {
      window.wx = {
        postMessage: (text) => {
          const { id, type } = JSON.parse(text) as { id: string; type: string };
          const say = (message: object) => window.onslicerHost?.receive(message);
          say({ type: "host.result", id, ok: true, methods: ["host.addParts"] });
          if (type !== "host.addParts") return;
          say({ type: "host.applyResult", payload: { projectPath: path, results } });
        },
      };
      const parts = [1, 2].map((n) => {
        return { file: `/lib/box/lid ${n}.stl`, copies: 1, link: { id: `l${n}` } };
      });
      await start({
        list_projects: () => ({ library: "/lib", projects: [{ ...project, ...rest }] }),
        send_to_project: () => ({
          ...{ path, added: 2, present: [], failed: [] },
          outcome: { kind: "done", warnings: [] },
          staged: { projectPath: path, parts, oneObject: null },
        }),
        ...more,
      });
      const now = { path, dirty: false };
      window.onslicerHost?.receive({ type: "host.projectChanged", payload: now });
      await settle();
      await open(0);
      const target = one("#send-target") as HTMLSelectElement;
      target.value = path;
      expect(target.value).toBe(path);
      one("#send-only").click();
      await settle();
      return asked("finish_staged").map((c) => c.args);
    };

    it("keeps the mesh files when the app could not put the project back", async () => {
      const error = "The app could not put your project back. Check it before you save it.";
      const half = { ok: false, status: "left-in-part", error };
      const told = await add([
        { linkId: "l1", ...half },
        { linkId: "l2", ...half },
      ]);
      expect(told).toEqual([{ path, taken: ["l1", "l2"], refused: [] }]);
      expect(one("#toast").textContent).toBe(error);
      // It is still to be read when the notice is gone.
      expect(one("#notes span").textContent).toBe(`box:\n${error}`);
    });

    it("keeps the mesh file of a part that may be there after an unknown answer", async () => {
      const told = await add([
        { linkId: "l1", ok: true, status: "half-done" },
        { linkId: "l2", ok: false, status: "of a later app" },
      ]);
      expect(told).toEqual([{ path, taken: ["l1"], refused: ["l2"] }]);
      const line =
        "lid 1: the app answered something this version does not know. " +
        "Check whether the part is in the project before you save it.";
      expect(one("#toast").textContent).toBe(`${line}\nlid 2: failed`);
      expect(one("#toast").className).toContain("err");
      expect(one("#notes span").textContent).toBe(`box:\n${line}`);
    });

    // Whether the engine got the call is not known then.
    it("keeps files and words also when the engine fails after the app has answered", async () => {
      const fails = { finish_staged: () => Promise.reject("cannot read the library") };
      const error = "Check your project before you save it.";
      const half = { ok: false, status: "left-in-part", error };
      const both = ["l1", "l2"].map((linkId) => ({ linkId, ...half }));
      expect(await add(both, fails)).toEqual([{ path, taken: ["l1", "l2"], refused: [] }]);
      expect(one("#notes span").textContent).toBe(`box:\n${error}`);
      expect(one("#toast").textContent).toBe(`${error}\ncannot read the library`);
      expect(one("#toast").className).toContain("err");
    });

    it("says the same to the engine once more when that did not get it", async () => {
      const results = [
        { linkId: "l1", ok: true, status: "updated" },
        { linkId: "l2", ok: false, status: "failed", error: "no" },
      ];
      const same = { path, taken: ["l1"], refused: ["l2"] };
      let lost = 1;
      const finish_staged = () => (lost-- > 0 ? Promise.reject(notReached) : null);
      expect(await add(results, { finish_staged })).toEqual([same, same]);
      expect(one("#toast").textContent).toBe(
        "1 part added. Save the project to keep it.\nlid 2: no",
      );
    });

    it("gives up when the engine does not get it the second time either", async () => {
      const finish_staged = () => Promise.reject(notReached);
      const results = [{ linkId: "l1", ok: true, status: "updated" }];
      expect(await add(results, { finish_staged })).toHaveLength(2);
      expect(one("#toast").textContent).toContain("is not running");
    });

    it("takes them back after a failure, also one of a kind that it does not know", async () => {
      const told = await add([
        { linkId: "l1", ok: false, status: "failed", error: "no" },
        { linkId: "l2", ok: false, status: "of a later app", error: "nor this" },
      ]);
      expect(told).toEqual([{ path, taken: [], refused: ["l1", "l2"] }]);
      expect(one("#toast").textContent).toBe("lid 1: no\nlid 2: nor this");
      expect(one("#notes").hidden).toBe(true);
    });
  });
});

describe("projects", () => {
  const link = (n: number) => ({
    id: `l${n}`,
    source: { ...source, part_name: `lid ${n}` },
    meshFile: `lid ${n}.stl`,
    pieces: 0,
    left: [],
    state: "updateAvailable" as const,
    newest: "2",
  });
  const source = {
    kind: "part" as const,
    document_id: "d1",
    document_name: "box 1",
    wvm: "w",
    wvm_id: "w",
    element_id: "e1",
    element_name: "parts",
    part_id: "p1",
    part_name: "lid",
    configuration: "",
    configuration_label: "",
    assembly: null,
  };
  const library: LibraryView = {
    library: "/lib",
    projects: [
      {
        path: "/lib/box/box.3mf",
        name: "box",
        folder: "box",
        modifiedMs: 1,
        links: [link(1), link(2)],
        unreadable: 0,
        error: null,
        known: true,
        pictureOld: false,
      },
    ],
  };
  const own = {
    list_projects: () => library,
    get_project_thumb: () => PNG,
    get_kept_mesh: () => mesh(10),
    get_new_mesh: () => mesh(20),
  };

  // What the tool asks when a body of a split part may be another part now.
  const replacedBody = {
    link: "l1",
    meshFile: "lid 1.stl",
    unclear: false,
    readings: [],
    stuck: null,
    replaced: [{ part: "lid.stl_2", sizeBefore: [1, 1, 1], sizeAfter: [2, 2, 2] }],
    replacedId: "a",
    sizeBefore: [1, 1, 1],
    sizeAfter: [2, 2, 2],
    stayed: null,
  };

  const plain = (name: string, modifiedMs = 1): ProjectView => ({
    ...library.projects[0],
    path: `/lib/${name}/${name}.3mf`,
    name,
    modifiedMs,
    links: [],
  });

  it("have a picture, a placeholder without one, and no error", async () => {
    const projects = [plain("box"), plain("made"), plain("gone")];
    await start({
      list_projects: () => ({ library: "/lib", projects }),
      get_project_thumb: ({ path }) => {
        if (String(path).includes("gone")) throw new Error("no project at /lib/gone/gone.3mf");
        return String(path).includes("box") ? PNG : NONE;
      },
    });
    one("#view-projects").click();
    await settle();
    const [box, made, gone] = all(".project");
    expect(box.querySelector("img")?.src).toBe("blob:picture");
    expect(box.querySelector(".noimg")).toBeNull();
    for (const [row, name] of [
      [made, "made"],
      [gone, "gone"],
    ] as const) {
      expect(row.querySelector("img")).toBeNull();
      expect(row.querySelector(".noimg")?.textContent).toBe("no preview");
      expect(row.querySelector(".name")?.textContent).toBe(name);
      expect(row.querySelector(".folder")?.textContent).toBe(`/lib/${name}`);
      expect(row.querySelector(".open")).not.toBeNull();
    }
    expect(one("#toast").className).toBe("");
    expect(one("#toast").textContent).not.toContain("no project");
  });

  it("have their picture read again only when the file changed", async () => {
    let projects = [plain("box"), plain("lamp")];
    await start({
      list_projects: () => ({ library: "/lib", projects }),
      get_project_thumb: () => PNG,
    });
    const read = () => asked("get_project_thumb").map((c) => c.args.path);
    one("#view-projects").click();
    await settle();
    expect(read()).toEqual(["/lib/box/box.3mf", "/lib/lamp/lamp.3mf"]);
    await openAgain();
    expect(read()).toHaveLength(2);
    projects = [plain("box"), plain("lamp", 2)];
    await openAgain();
    expect(read().slice(2)).toEqual(["/lib/lamp/lamp.3mf"]);
  });

  it("say that a drawn part is not the picture of the project", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) =>
      done({ arrayBuffer: async () => PNG } as Blob),
    );
    await start({ ...own, get_project_thumb: () => NONE });
    one("#view-projects").click();
    await settle();
    expect(all(".project img")).toHaveLength(1);
    // The file can have one that is too large to be sent.
    expect(one(".project").title).toContain("no picture that can be shown");
    expect(one(".project").title).toContain("one of its parts");
  });

  it("show the change of a part after one that could not be drawn", async () => {
    await start(own);
    const good = pen;
    let first = true;
    pen = () => {
      if (!first) return good();
      first = false;
      return null;
    };
    one("#view-projects").click();
    await settle();
    expect(first).toBe(false);
    expect(asked("get_new_mesh").map((c) => c.args.link)).toEqual(["l1", "l2"]);
    expect(all(".change")[1].textContent).toContain("blue is new");
  });

  const ofLinks = (...links: object[]) => {
    const view = { ...library, projects: [{ ...library.projects[0], links }] };
    return { ...own, list_projects: () => view };
  };

  it("keep what the app said of an update also when the engine fails after it", async () => {
    const path = library.projects[0].path;
    const error = "Check your project before you save it.";
    window.wx = {
      postMessage: (text) => {
        const { id, type } = JSON.parse(text) as { id: string; type: string };
        const say = (message: object) => window.onslicerHost?.receive(message);
        say({ type: "host.result", id, ok: true, methods: ["host.reloadLinked"] });
        if (type !== "host.reloadLinked") return;
        const results = [{ linkId: "l1", ok: false, status: "left-in-part", error }];
        say({ type: "host.applyResult", payload: { projectPath: path, results } });
      },
    };
    try {
      const update = { linkId: "l1", oldFile: null, newFile: "/lib/box/lid 1.stl", link: {} };
      await start({
        ...ofLinks(link(1)),
        stage_update: () => ({ projectPath: path, updates: [update] }),
        finish_staged: () => Promise.reject("cannot read the library"),
      });
      const now = { path, dirty: false };
      window.onslicerHost?.receive({ type: "host.projectChanged", payload: now });
      one("#view-projects").click();
      await settle();
      one(".project .update").click();
      await settle();
      const told = asked("finish_staged").map((c) => c.args);
      expect(told).toEqual([{ path, taken: ["l1"], refused: [] }]);
      expect(one("#notes span").textContent).toBe(`box:\n${error}`);
      expect(one("#toast").textContent).toBe(`${error}\ncannot read the library`);
    } finally {
      Reflect.deleteProperty(window, "wx");
    }
  });

  it("show the old and the new part beside each other, before anything is updated", async () => {
    await start(ofLinks(link(1)));
    const drawn: number[] = [];
    pen = () => ({ putImageData: () => drawn.push(1), clearRect() {}, fillText() {} });
    one("#view-projects").click();
    await settle();
    expect(all(".change figure").map((f) => f.textContent)).toEqual(["Old", "New"]);
    expect(all(".change figure > canvas")).toHaveLength(2);
    expect(drawn).toHaveLength(2);
    expect(asked("update_project")).toHaveLength(0);
  });

  describe("with their colours", () => {
    // How many pixels are orange and how many blue, on the canvas where they are.
    let drawn: Map<Element | null, [number, number]>;
    beforeEach(() => {
      drawn = new Map();
      vi.stubGlobal(
        "ImageData",
        class {
          constructor(readonly data: Uint8ClampedArray) {}
        },
      );
      HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement) {
        const putImageData = ({ data }: ImageData) => {
          const count: [number, number] = [0, 0];
          for (let at = 0; at < data.length; at += 4) {
            if (!data[at + 3]) continue;
            if (data[at] > 2 * data[at + 2]) count[0]++;
            if (data[at + 2] > 1.6 * data[at]) count[1]++;
          }
          drawn.set(this, count);
        };
        return { putImageData, clearRect() {}, fillText() {} };
      } as never;
    });

    it("show what the project has as the old one, and what waits as the new one", async () => {
      // The larger one has all of the smaller one in it.
      const meshes = { get_kept_mesh: () => mesh(20), get_new_mesh: () => mesh(30) };
      await start({ ...ofLinks(link(1)), ...meshes });
      one("#view-projects").click();
      await settle();
      const [old, now] = all(".change canvas").map((c) => drawn.get(c) ?? [-1, -1]);
      expect(old).toEqual([0, 0]);
      expect(now[0]).toBe(0);
      expect(now[1]).toBeGreaterThan(1000);
    });

    it("have both pairs in that order when there are two sides", async () => {
      // What goes is on the one side, and what comes on the other.
      const bar: Box = [-30, 0, 0, 30, 20, 12];
      await start({
        ...ofLinks(link(1)),
        get_kept_mesh: () => boxes(bar, [-3, 20, 3, 3, 23, 6]),
        get_new_mesh: () => boxes(bar, [-3, -3, 3, 3, 0, 6]),
      });
      one("#view-projects").click();
      await settle();
      const seen = all(".change figure").map((f) => {
        const [orange, blue] = drawn.get(f.querySelector("canvas")) ?? [-1, -1];
        return { name: f.textContent, orange, blue };
      });
      expect(seen.map((s) => s.name)).toEqual(["Old", "New", "Old", "New"]);
      for (const { name, orange, blue } of seen) expect(name === "Old" ? blue : orange).toBe(0);
      // Each is seen from one of the two sides.
      expect(Math.max(seen[0].orange, seen[2].orange)).toBeGreaterThan(100);
      expect(Math.max(seen[1].blue, seen[3].blue)).toBeGreaterThan(100);
    });

    // There the user decides by them.
    it("show in a question what is new in blue and what goes in orange", async () => {
      for (const [kept, next, most] of [
        [20, 30, 1],
        [30, 20, 0],
      ]) {
        vi.resetModules();
        document.documentElement.innerHTML = html.replace(/^[^]*?<html[^>]*>/, "");
        await start({
          ...own,
          get_kept_mesh: () => mesh(kept),
          get_new_mesh: () => mesh(next),
          update_project: () => ({
            updated: 0,
            skipped: 0,
            warnings: [],
            outcome: { kind: "unsure", parts: [replacedBody] },
            projectState: "s",
          }),
        });
        one("#view-projects").click();
        await settle();
        one(".project .update").click();
        await settle();
        const [first] = all("#question-parts canvas").map((c) => drawn.get(c) ?? [-1, -1]);
        expect(first[most]).toBeGreaterThan(5000);
        // Only the edges of what is hidden.
        expect(first[1 - most]).toBeLessThan(first[most] / 4);
      }
    });
  });

  it("keep why nothing could be written, as in a locked folder", async () => {
    const error = "cannot write lid.stl: Permission denied";
    await start({
      ...own,
      update_project: () => ({
        updated: 0,
        skipped: 0,
        warnings: [],
        refused: [],
        problems: [],
        outcome: { kind: "failed", error },
        projectState: null,
      }),
    });
    one("#view-projects").click();
    await settle();
    one(".project .update").click();
    await settle();
    expect(one("#toast").textContent).toContain(error);
    expect(one("#notes").textContent).toContain(error);
  });

  describe("with a note about a cut", () => {
    const plane = { normal: [1, 0, 0], offset: 4 };
    const read = "lid_A: The cut was not recorded. Its plane was read off the pieces.";
    const done = (more: object = {}) => ({
      updated: 1,
      skipped: 0,
      warnings: [read],
      refused: [],
      problems: [],
      outcome: { kind: "done", warnings: [read] },
      projectState: "s1",
      cuts: [{ link: "l1", sig: "e:2", plane, lines: [read] }],
      ...more,
    });
    const update = async (answers: Record<string, Answer>) => {
      await start({ ...own, ...answers });
      one("#view-projects").click();
      await settle();
      one(".project .update").click();
      await settle();
    };
    const withSig = () => asked("get_kept_mesh").filter((c) => c.args.sig);
    // What stands on each canvas of the notes: a picture, or the words in its place.
    let drawn: (Uint8ClampedArray | string)[];
    beforeEach(() => {
      drawn = [];
      vi.stubGlobal(
        "ImageData",
        class {
          constructor(readonly data: Uint8ClampedArray) {}
        },
      );
      HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement) {
        const put = (what: Uint8ClampedArray | string) => {
          if (this.closest("#notes")) drawn.push(what);
        };
        const putImageData = ({ data }: ImageData) => put(data);
        return { putImageData, clearRect() {}, fillText: put };
      } as never;
    });

    it("show where the cut is, in the mesh that the project has since", async () => {
      let come = () => {};
      const slow = new Promise<ArrayBuffer>((r) => (come = () => r(mesh(10))));
      await update({
        update_project: () => done(),
        get_kept_mesh: ({ sig }) => (sig ? slow : mesh(20)),
      });
      // Its place is there with the words, so that nothing moves later on.
      expect(one("#notes").textContent).toContain(read);
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid 1"]);
      const { width, height } = one("#notes canvas") as HTMLCanvasElement;
      expect(drawn).toEqual([]);
      come();
      await settle();
      expect(withSig().map((c) => c.args)).toEqual([
        { path: "/lib/box/box.3mf", link: "l1", sig: "e:2" },
      ]);
      const cut = { planes: [plane], sides: true } as Cut;
      expect(drawn).toEqual(cutPictures(mesh(10), [cut], width, height));
      expect(one("#notes").textContent).toContain("the two sides of the cut");
    });

    it("keep the words when there is nothing to draw", async () => {
      await update({
        update_project: () => done(),
        get_kept_mesh: ({ sig }) => {
          if (sig) throw new Error("This file is only in the cloud");
          return mesh(20);
        },
      });
      expect(one("#notes").textContent).toContain(read);
      expect(drawn).toEqual(["no preview"]);
      expect(one("#toast").textContent).not.toContain("cloud");
      one("#notes button").click();
      expect(one("#notes").hidden).toBe(true);
    });

    it("keep the cut of a call before a question, and draw it once", async () => {
      const parts = [{ link: "l2", meshFile: "lid 2.stl", cut: false, stay: "s", follow: "f" }];
      let calls = 0;
      await update({
        update_project: () => {
          if (!calls++) return done({ outcome: { kind: "moved", parts } });
          const warnings = [`warning ${calls}`];
          return done({ outcome: { kind: "done", warnings }, warnings, cuts: [] });
        },
      });
      one("#question-0").click();
      await settle();
      expect(all("#notes canvas")).toHaveLength(1);
      expect(withSig()).toHaveLength(1);
      // Made again after something else was said.
      one(".project .update").click();
      await settle();
      expect(one("#notes").textContent).toContain("warning 3");
      expect(all("#notes canvas")).toHaveLength(1);
      expect(withSig()).toHaveLength(1);
      expect(drawn).toHaveLength(2);
      expect(drawn.every((d) => typeof d !== "string")).toBe(true);
    });

    it("show the part that was not updated as the project has it", async () => {
      const no = "lid: a piece of a cut";
      const refused = {
        updated: 0,
        warnings: [],
        outcome: { kind: "refused", reasons: [no] },
        cuts: [],
        refusedParts: [{ link: "l1", sig: "e:1", plane: null, lines: [] }],
      };
      await update({ update_project: () => done(refused) });
      expect(one("#notes").textContent).toContain(no);
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid 1"]);
      expect(withSig().map((c) => c.args)).toMatchObject([{ link: "l1", sig: "e:1" }]);
      const { width, height } = one("#notes canvas") as HTMLCanvasElement;
      const whole = { planes: [], sides: false };
      expect(drawn).toEqual(cutPictures(mesh(10), [whole], width, height));
      expect(one("#notes").textContent).toContain("in the version that the project has");
      expect(one("#notes").textContent).not.toContain("Yellow");
    });

    it("stay beside the words that they came with", async () => {
      const next = ["lid_A: near the edge"];
      let calls = 0;
      await update({
        update_project: () =>
          calls++
            ? done({
                warnings: next,
                outcome: { kind: "done", warnings: next },
                cuts: [{ link: "l1", sig: "e:3", plane, lines: next }],
              })
            : done(),
        get_kept_mesh: ({ sig }) => mesh(sig === "e:3" ? 30 : 10),
      });
      one(".project .update").click();
      await settle();
      const [first, second] = [...one("#notes").children];
      expect(first.textContent).toContain(read);
      expect(second.textContent).toContain(next[0]);
      const [a, b] = [first, second].map((n) => n.querySelectorAll("canvas"));
      expect([a.length, b.length]).toEqual([1, 1]);
      expect(withSig().map((c) => c.args.sig)).toEqual(["e:2", "e:3"]);
    });

    const legend = () => one("#notes .shown span").style.visibility;
    it("say that a part is too much work to draw, as the list does", async () => {
      drawing.isTooMuch = true;
      await update({
        update_project: () => done(),
        get_kept_mesh: ({ sig }) => (sig ? mesh(10) : new ArrayBuffer(0)),
      });
      expect(drawn).toEqual(["too long to draw"]);
      expect(legend()).toBe("hidden");
    });

    it("draw later what was slow once", async () => {
      await update({
        check_projects: () => library,
        update_project: () => {
          slowFor(1);
          return done();
        },
        // The list draws nothing here, so that only the note is slow.
        get_kept_mesh: ({ sig }) => (sig ? mesh(10, 400) : new ArrayBuffer(0)),
      });
      expect(drawn.at(0)).toBe("too long to draw");
      one("#refresh").click();
      await settle();
      expect(typeof drawn.at(-1)).toBe("object");
      expect(legend()).toBe("");
      const tries = withSig().length;
      one("#refresh").click();
      await settle();
      expect(withSig()).toHaveLength(tries);
    });

    it("do not try for ever to draw a slow part", async () => {
      await update({
        check_projects: () => library,
        update_project: () => {
          slowFor(1000);
          return done();
        },
        get_kept_mesh: ({ sig }) => (sig ? mesh(10, 400) : new ArrayBuffer(0)),
      });
      await openAgain();
      await openAgain();
      const tries = withSig().length;
      expect(tries).toBe(2);
      await openAgain();
      expect(withSig()).toHaveLength(tries);
      // One more after each Refresh.
      one("#refresh").click();
      await settle();
      expect(withSig()).toHaveLength(tries + 1);
    });

    it("have a legend only beside a picture, and keep its place", async () => {
      const cuts = [1, 2].map((n) => ({ link: `l${n}`, sig: "e:2", plane, lines: [read] }));
      let has: string[] = [];
      await update({
        check_projects: () => library,
        update_project: () => done({ cuts }),
        get_kept_mesh: ({ link, sig }) =>
          sig && has.includes(String(link)) ? mesh(10) : new ArrayBuffer(0),
      });
      expect(all("#notes canvas")).toHaveLength(2);
      expect(drawn.every((d) => d === "no preview")).toBe(true);
      expect(legend()).toBe("hidden");
      // One of the two is enough. The next list looks again.
      has = ["l2"];
      one("#refresh").click();
      await settle();
      expect(drawn.filter((d) => typeof d !== "string")).toHaveLength(1);
      expect(legend()).toBe("");
    });

    it("count the parts that nothing tells apart", async () => {
      const cuts = [1, 2, 3, 4].map((n) => ({
        ...{ link: `l${n}`, sig: "e:2", lines: [read] },
        plane: n === 2 ? plane : null,
      }));
      const same = { source: { ...source, part_name: "lid" }, meshFile: "lid.stl" };
      const links = [1, 2, 3, 4].map((n) => ({ ...link(n), ...(n < 4 && same) }));
      await update({
        list_projects: () => ({ ...library, projects: [{ ...library.projects[0], links }] }),
        update_project: () => done({ cuts }),
        get_kept_mesh: () => mesh(10),
      });
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid, 2 of 3"]);
      expect(one("#notes").textContent).toContain(
        "No picture for lid 4, 2 parts named lid: only a single flat cut can be shown.",
      );
    });

    it("tell parts of one name apart", async () => {
      const cuts = [1, 2, 3].map((n) => ({
        ...{ link: `l${n}`, sig: "e:2", lines: [read] },
        plane: n === 1 ? plane : null,
      }));
      const same = { ...source, part_name: "lid" };
      const links = [1, 2, 3].map((n) => ({ ...link(n), source: same, meshFile: `lid_${n}.stl` }));
      const view = { ...library, projects: [{ ...library.projects[0], links }] };
      await update({
        list_projects: () => view,
        update_project: () => done({ cuts }),
        get_kept_mesh: () => mesh(10),
      });
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid_1.stl"]);
      expect(one("#notes").textContent).toContain("No picture for lid_2.stl, lid_3.stl: only");
    });

    it("say why a cut has no picture", async () => {
      const cuts = [
        { link: "l1", sig: "e:2", plane, lines: [read] },
        { link: "l2", sig: "e:2", plane: null, lines: [read, "other"] },
      ];
      const why = "No picture for lid 2: only a single flat cut can be shown.";
      await update({ update_project: () => done({ cuts }) });
      expect(one("#notes").textContent).toContain(why);
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid 1"]);
      expect(withSig().map((c) => c.args.link)).toEqual(["l1"]);
      one("#notes button").click();

      const last = { cuts: [cuts[1]], warnings: ["other"] };
      answers.update_project = () =>
        done({ ...last, outcome: { kind: "done", warnings: ["other"] } });
      one(".project .update").click();
      await settle();
      expect(one("#notes").textContent).toContain(why);
      expect(one("#notes").textContent).not.toContain("Yellow");
      expect(all("#notes canvas")).toHaveLength(0);
    });

    it("say so when a part is too large for a picture", async () => {
      const head = mesh(10).slice(0, 84);
      await update({
        update_project: () => done(),
        get_kept_mesh: ({ sig }) => (sig ? head : mesh(20)),
      });
      expect(one("#notes").textContent).toContain(read);
      expect(drawn).toEqual(["too long to draw"]);
    });

    it("are as they were after a reload", async () => {
      const shown = { link: "l1", sig: "e:1", name: "lid", plane: null, lines: [read] };
      const note = {
        path: "/lib/box/box.3mf",
        project: "box",
        lines: [read],
        pictures: [{ ...shown, plane }],
        refused: ["lid: no"],
        refusedPictures: [shown],
      };
      sessionStorage.setItem("onslicer-notes", JSON.stringify([note]));
      await start(own);
      one("#view-projects").click();
      await settle();
      expect(one("#notes").textContent).toContain(read);
      expect(all("#notes figure").map((f) => f.textContent)).toEqual(["lid", "lid"]);
      expect(withSig().every((c) => c.args.sig === "e:1")).toBe(true);
      expect(drawn.filter((d) => typeof d !== "string")).toHaveLength(2);
    });

    it("show neither when an update does not come to its end", async () => {
      const parts = [{ link: "l2", meshFile: "lid 2.stl", cut: false, stay: "s", follow: "f" }];
      const refusedParts = [{ link: "l1", sig: "e:1", plane: null, lines: [] }];
      const more = { outcome: { kind: "moved", parts }, refused: ["no"], refusedParts, cuts: [] };
      await update({ update_project: () => done(more) });
      one("#question-close").click();
      await settle();
      expect(one("#notes").textContent).toContain(read);
      expect(all("#notes canvas")).toHaveLength(0);
    });

    it("have no picture without a cut that can be drawn", async () => {
      await update({ update_project: () => done({ cuts: [] }) });
      expect(one("#notes").textContent).toContain(read);
      expect(one("#notes").textContent).not.toContain("sides of the cut");
      expect(all("#notes canvas, #notes figure")).toHaveLength(0);
    });
  });

  it("show no old picture when the open project has another revision by now", async () => {
    let [sig, kept] = ["e:1", mesh(10)];
    const view = () => ({
      ...library,
      projects: [{ ...library.projects[0], links: [{ ...link(1), sig }] }],
    });
    await start({ ...own, list_projects: view, get_kept_mesh: () => kept });
    one("#view-projects").click();
    await settle();
    expect(all(".change canvas")).toHaveLength(2);
    // The same file, and the same version waits.
    const again = async (now: string, mesh: ArrayBuffer) => {
      [sig, kept] = [now, mesh];
      one("#view-docs").click();
      one("#view-projects").click();
      await settle();
      return all(".change canvas").length;
    };
    expect(await again("e:2", NONE)).toBe(0);
    expect(await again("e:1", mesh(10))).toBe(2);
  });

  it("say that the changes of an open part are not marked", async () => {
    const open = mesh(20).slice(0, -50);
    new DataView(open).setUint32(80, 3, true);
    await start({ ...ofLinks(link(1)), get_new_mesh: () => open });
    one("#view-projects").click();
    await settle();
    expect(all(".change canvas").length).toBeGreaterThan(1);
    expect(one(".change span").textContent).toMatch(/not marked/);
    expect(one(".change span").textContent).not.toMatch(/blue|orange/i);
  });

  it("show nothing for a part that is up to date, and read no mesh of it", async () => {
    await start(ofLinks({ ...link(1), state: "current" }));
    one("#view-projects").click();
    await settle();
    expect(all(".links li")).toHaveLength(1);
    expect(all(".change, .links canvas")).toHaveLength(0);
    expect([...asked("get_new_mesh"), ...asked("get_kept_mesh")]).toHaveLength(0);
  });

  for (const none of ["get_new_mesh", "get_kept_mesh"])
    it(`show a part as ever without a picture when ${none} has none`, async () => {
      await start({ ...ofLinks(link(1)), [none]: () => NONE });
      one("#view-projects").click();
      await settle();
      expect(all(".change, .links canvas")).toHaveLength(0);
      expect(one(".links li").textContent).toContain("update available");
      expect(one(".project .update").textContent).toBe("Update");
      expect(one("#toast").className).toBe("");
    });

  // The engine sends only the head of a mesh that is too large.
  const head = mesh(10).slice(0, 84);
  const TOO_LONG = "No pictures: drawing this part would take too long.";
  for (const [name, meshes] of [
    ["the old one is too large", { get_kept_mesh: () => head }],
    ["the new one is too large", { get_new_mesh: () => head }],
    ["both are", { get_kept_mesh: () => head, get_new_mesh: () => head }],
  ] as const)
    it(`say why a part has no pictures when ${name}`, async () => {
      await start({ ...ofLinks(link(1)), ...meshes });
      one("#view-projects").click();
      await settle();
      expect(all(".links canvas")).toHaveLength(0);
      expect(one(".change").textContent).toBe(TOO_LONG);
      expect(one(".project .update").textContent).toBe("Update");
    });

  it("say nothing of pictures when there would be none in any case", async () => {
    await start({ ...ofLinks(link(1)), get_kept_mesh: () => NONE, get_new_mesh: () => head });
    one("#view-projects").click();
    await settle();
    expect(all(".change")).toHaveLength(0);
  });

  // Waits for contract 7 of the project tool, as in projects.test.ts.
  describe("with parts that stayed old", () => {
    const old = (n: number) => ({
      guid: `g${n}`,
      name: "lid.stl",
      object: `box ${n}`,
      reason: "unanswered",
      by: "shape",
    });
    const answer = (outcome: object, more: object = {}) => ({
      updated: 0,
      copies: 0,
      pieces: 0,
      skipped: 0,
      warnings: [],
      refused: [],
      problems: [],
      outcome,
      projectState: null,
      ...more,
    });
    const button = (text: string) => {
      const found = all(".project button").find((b) => b.textContent === text);
      if (!found) throw new Error(`no button "${text}"`);
      return found;
    };
    const open = async (update_left: Answer) => {
      const view = ofLinks({ ...link(1), state: "current", left: [1, 2, 3].map(old) });
      await start({ ...view, update_left });
      one("#view-projects").click();
      await settle();
    };

    it("sends all of them in one call", async () => {
      await open(() => answer({ kind: "done", warnings: [] }, { pieces: 3 }));
      button("Update these 3, too").click();
      await settle();
      expect(asked("update_left").map((c) => c.args)).toMatchObject([
        { path: "/lib/box/box.3mf", link: "l1", guids: ["g1", "g2", "g3"] },
      ]);
      expect(asked("update_project")).toHaveLength(0);
      // Pieces that cannot be put together to parts are not copies.
      expect(one("#toast").textContent).toContain("3 pieces");
      expect(one("#toast").textContent).not.toContain("cop");
    });

    it("sends them again with the answer to a question about another part", async () => {
      const parts = [{ link: "l1", meshFile: "lid 1.stl", cut: false, stay: "s", follow: "f" }];
      let first = true;
      await open(() => {
        const outcome = first ? { kind: "moved", parts } : { kind: "done", warnings: [] };
        first = false;
        return answer(outcome, { projectState: "s1" });
      });
      button("Update these 3, too").click();
      await settle();
      expect(one("#question").matches("[open]")).toBe(true);
      one("#question-0").click();
      await settle();
      const guids = ["g1", "g2", "g3"];
      expect(asked("update_left").map((c) => c.args)).toMatchObject([
        { guids },
        { guids, answers: { whenMoved: "stay", projectState: "s1" } },
      ]);
    });

    it("says that the list is old, and reads it again", async () => {
      await open(() => answer({ kind: "changed" }));
      const lists = asked("list_projects").length;
      button("Update these 3, too").click();
      await settle();
      expect(one("#toast").textContent).toBe("The project has changed. Look at the list again.");
      expect(asked("list_projects").length).toBeGreaterThan(lists);
      expect(asked("update_left")).toHaveLength(1);
    });

    it("names the one that was refused, and lets the others be taken one by one", async () => {
      const no = "lid in box 2: its cut cannot be made in the new version";
      await open(() => answer({ kind: "refused", reasons: [no] }));
      button("Update these 3, too").click();
      await settle();
      expect(one("#notes").textContent).toContain(no);
      button("Update this one, too").click();
      await settle();
      expect(asked("update_left").map((c) => c.args.guids)).toEqual([["g1", "g2", "g3"], ["g1"]]);
    });

    it("takes one after all that was answered with no, also in a link without a part", async () => {
      const left = [{ ...old(1), reason: "answered-no" }];
      const update_left = () => answer({ kind: "done", warnings: [] }, { copies: 1 });
      await start({ ...ofLinks({ ...link(1), state: "noPart", left }), update_left });
      one("#view-projects").click();
      await settle();
      button("Update this one, too").click();
      await settle();
      const calls = asked("update_left").map((c) => c.args);
      expect(calls).toMatchObject([{ link: "l1", guids: ["g1"] }]);
      expect(asked("update_project")).toHaveLength(0);
    });
  });

  // Enough work that the clock is looked at.
  const large = { get_kept_mesh: () => mesh(10, 400), get_new_mesh: () => mesh(20, 400) };
  // A clock that jumps as often as told: each time a drawing takes too long.
  const slowFor = (times: number) => {
    let [ms, left, looks] = [0, 2 * times, 0];
    vi.spyOn(performance, "now").mockImplementation(() => {
      looks++;
      if (left-- > 0) ms += 4000;
      return ms;
    });
    return () => looks;
  };
  const openAgain = async () => {
    one("#view-docs").click();
    await settle();
    one("#view-projects").click();
    await settle();
  };

  it("try once more to draw a change that took too long", DRAWS_MUCH, async () => {
    await start({ ...own, ...large });
    slowFor(1);
    one("#view-projects").click();
    await settle();
    // Of the two, only the first one was slow.
    expect(all(".change canvas")).toHaveLength(2);
    await openAgain();
    expect(all(".change canvas")).toHaveLength(4);
  });

  it("do not try for ever, as the page stands still meanwhile", async () => {
    await start({ ...own, ...large });
    const looks = slowFor(1000);
    for (let i = 0; i < 2; i++) await openAgain();
    const before = looks();
    expect(before).toBeGreaterThan(0);
    await openAgain();
    expect(all(".change canvas")).toHaveLength(0);
    expect(all(".change").map((e) => e.textContent)).toEqual([TOO_LONG, TOO_LONG]);
    expect(looks()).toBe(before);
  });

  it("draw what took too long twice once more after a Refresh", DRAWS_MUCH, async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) =>
      done({ arrayBuffer: async () => PNG } as Blob),
    );
    const one1 = { ...library, projects: [{ ...library.projects[0], links: [link(1)] }] };
    await start({
      ...own,
      ...large,
      list_projects: () => one1,
      check_projects: () => one1,
      get_project_thumb: () => NONE,
    });
    // The project's own picture and the change, each twice, and each once after the first Refresh.
    slowFor(6);
    for (let i = 0; i < 4; i++) await openAgain();
    expect(all(".change canvas, .project img")).toHaveLength(0);
    const before = asked("get_kept_mesh").length;
    one("#refresh").click();
    await settle();
    expect(all(".change canvas, .project img")).toHaveLength(0);
    expect(asked("get_kept_mesh")).toHaveLength(before + 2);
    // Only a Refresh gives another try.
    await openAgain();
    expect(asked("get_kept_mesh")).toHaveLength(before + 2);
    one("#refresh").click();
    await settle();
    expect(all(".change canvas")).toHaveLength(2);
    expect(all(".project img")).toHaveLength(1);
  });

  it("do not draw again after a Refresh what is too much work or has no mesh", async () => {
    await start({ ...own, get_new_mesh: () => NONE, check_projects: () => library });
    for (let i = 0; i < 2; i++) await openAgain();
    const before = asked("get_new_mesh").length;
    one("#refresh").click();
    await settle();
    expect(asked("get_new_mesh")).toHaveLength(before);
  });

  it("try once more to draw the picture of a project that took too long", async () => {
    const plain = { ...library, projects: [{ ...library.projects[0], links: [link(1)] }] };
    plain.projects[0].links[0] = { ...link(1), state: "current" as never };
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) =>
      done({ arrayBuffer: async () => PNG } as Blob),
    );
    await start({
      ...own,
      ...large,
      list_projects: () => plain,
      get_project_thumb: () => NONE,
    });
    slowFor(1);
    one("#view-projects").click();
    await settle();
    expect(all(".project img")).toHaveLength(0);
    await openAgain();
    expect(all(".project img")).toHaveLength(1);
  });

  it("show the next part of a project when drawing the first one takes too long", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) =>
      done({ arrayBuffer: async () => PNG } as Blob),
    );
    outOfView = ".change";
    await start({ ...own, ...large, get_project_thumb: () => NONE });
    slowFor(1);
    one("#view-projects").click();
    await settle();
    expect(all(".project img")).toHaveLength(1);
  });

  it("try a part that cannot be drawn only once, also after one that was too slow", async () => {
    const saved = vi.fn((done: BlobCallback) => done({ arrayBuffer: async () => PNG } as Blob));
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(saved);
    outOfView = ".change";
    await start({
      ...own,
      get_kept_mesh: ({ link }) => (link === "l1" ? large.get_kept_mesh() : new ArrayBuffer(9)),
      get_project_thumb: () => NONE,
    });
    slowFor(2);
    for (let i = 0; i < 3; i++) await openAgain();
    const before = asked("get_kept_mesh").map((c) => c.args.link);
    expect(before).toEqual(["l1", "l2", "l1"]);
    await openAgain();
    expect(asked("get_kept_mesh")).toHaveLength(before.length);
    expect(saved).not.toHaveBeenCalled();
  });

  it("draw the picture of a project later when its mesh could not be read", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) =>
      done({ arrayBuffer: async () => PNG } as Blob),
    );
    outOfView = ".change";
    let there = false;
    await start({
      ...own,
      get_kept_mesh: () => {
        if (!there) throw new Error("no answer");
        return mesh(10);
      },
      get_project_thumb: () => NONE,
    });
    await openAgain();
    expect(asked("get_kept_mesh")).not.toHaveLength(0);
    expect(all(".project img")).toHaveLength(0);
    there = true;
    await openAgain();
    expect(all(".project img")).toHaveLength(1);
  });

  it("keep the room for pictures in a question when there is no mesh", async () => {
    const without = byHand();
    await start({
      ...own,
      get_new_mesh: ({ link }) =>
        one("#question").matches("[open]") ? without.answer({ link }) : NONE,
      update_project: () => ({
        updated: 0,
        skipped: 0,
        warnings: [],
        outcome: { kind: "unsure", parts: [replacedBody] },
        projectState: "s",
      }),
    });
    one("#view-projects").click();
    await settle();
    one(".project .update").click();
    await settle();
    const line = one("#question-pictures");
    const room = () => [
      all("#question-parts canvas").length,
      all("#question-parts .legend").length,
      line.hidden,
    ];
    const before = room();
    expect(before).toEqual([2, 1, false]);
    await without.next(NONE);
    expect(one("#question-parts dl").className).toContain("unpictured");
    expect(room()).toEqual(before);
    expect(line.style.visibility).toBe("hidden");
  });
});

describe("the first page", () => {
  const nothing: AuthSettings = {
    mode: "password",
    hasApiKeys: false,
    username: "",
    hasPassword: false,
    hasSession: false,
  };
  const pasted = { ...nothing, mode: "session" as const, hasSession: true };
  const signIn = () => one("#welcome button");
  const isOpen = () => one("#settings").matches("[open]");
  const first = async (own: Record<string, Answer> = {}) =>
    start({ get_auth_settings: () => nothing, ...own });
  const pick = {
    documentId: "d1",
    workspaceId: "w",
    elementId: "e1",
    partId: null,
    configuration: "",
    instance: null,
  };

  it("is there while nobody has signed in, in place of the sign-in and the documents", async () => {
    await first();
    expect(one("#welcome").hidden).toBe(false);
    expect(isOpen()).toBe(false);
    expect(all("#welcome button").map((b) => b.textContent)).toEqual(["Sign in to Onshape"]);
    // Neither how to refresh documents, nor that there are none.
    expect([one("#note").hidden, one("#empty").hidden]).toEqual([true, true]);
    expect(asked("get_docs")).toHaveLength(0);
    signIn().click();
    await settle();
    expect(isOpen()).toBe(true);
    // Not signed in after all.
    one("#settings-close").click();
    expect(one("#welcome").hidden).toBe(false);
  });

  it("has three pictures of a made-up part, each with its line", async () => {
    let drawn = 0;
    pen = () => ({ putImageData: () => drawn++ });
    await first();
    expect(all("#welcome figure canvas")).toHaveLength(3);
    expect(drawn).toBe(3);
    const lines = all("#welcome figcaption").map((f) => f.textContent?.trim());
    expect(lines.filter(Boolean)).toHaveLength(3);
    expect(calls.filter((c) => /mesh|thumb|export/.test(c.command))).toEqual([]);
  });

  it("is as useful where nothing can be drawn", async () => {
    pen = () => null;
    await first();
    expect(one("#welcome").hidden).toBe(false);
    expect(all("#welcome figcaption")).toHaveLength(3);
    expect(all("#welcome canvas")).toHaveLength(0);
    expect(one("#toast").textContent).toBe("");
    signIn().click();
    await settle();
    expect(isOpen()).toBe(true);
  });

  it("is of the documents only: projects are there without a sign-in", async () => {
    await first();
    one("#view-projects").click();
    await settle();
    expect([one("#welcome").hidden, one("#projects").hidden]).toEqual([true, false]);
    one("#view-docs").click();
    await settle();
    expect([one("#welcome").hidden, one("#empty").hidden]).toEqual([false, true]);
  });

  it("goes when the user has signed in", async () => {
    await first({ save_auth_settings: () => pasted });
    signIn().click();
    await settle();
    one("#settings-save").click();
    await settle();
    expect([one("#welcome").hidden, isOpen()]).toEqual([true, false]);
    expect(all("#grid .card")).toHaveLength(5);
    expect(one("#note").hidden).toBe(false);
  });

  it("is not there with a sign-in, also with one that ran out", async () => {
    const expired = "Onshape session expired or invalid - paste a fresh one in Settings";
    for (const get_docs of [
      () => ({ ...list([doc(1)]), newCalls: 0 }),
      () => Promise.reject(expired),
    ]) {
      vi.resetModules();
      document.documentElement.innerHTML = html.replace(/^[^]*?<html[^>]*>/, "");
      await first({ get_auth_settings: () => pasted, get_docs });
      expect([one("#welcome").hidden, isOpen()]).toEqual([true, false]);
    }
    expect(one("#toast").textContent).toContain(expired);
  });

  it("has no word of missing documents below it when the projects are read first", async () => {
    const later = new Promise((done) => setTimeout(() => done(nothing), 60));
    await first({ get_auth_settings: () => later });
    expect(asked("list_projects")).not.toHaveLength(0);
    expect([one("#welcome").hidden, one("#empty").hidden]).toEqual([true, true]);
    await later;
    await settle();
    expect([one("#welcome").hidden, one("#empty").hidden]).toEqual([false, true]);
  });

  it("is not there when the sign-in cannot be read, and that stays to be read", async () => {
    let docs: Doc[] = [];
    await first({
      get_auth_settings: () => Promise.reject("reading session from the credential store: no"),
      get_docs: () => ({ ...list(docs), newCalls: 0 }),
    });
    const line = one("#empty");
    expect([one("#welcome").hidden, line.hidden]).toEqual([true, false]);
    expect(line.textContent).toContain("sign-in could not be read");
    expect(line.textContent).not.toContain("No documents");
    // Neither below the projects.
    one("#view-projects").click();
    expect(line.hidden).toBe(true);
    one("#view-docs").click();
    // It could be read now, and there are none.
    one("#refresh").click();
    await settle();
    expect(line.textContent).toContain("No documents");
    docs = [doc(1)];
    one("#refresh").click();
    await settle();
    expect([line.hidden, all("#grid .card").length]).toEqual([true, 1]);
  });

  it("says nothing more of a sign-in that the settings could read", async () => {
    let read = false;
    await first({ get_auth_settings: () => (read ? pasted : Promise.reject("no")) });
    expect(one("#empty").textContent).toContain("could not be read");
    read = true;
    one("#open-settings").click();
    await settle();
    expect(one("#empty").textContent).toContain("No documents");
  });

  it("says that there are no documents only once they were asked for", async () => {
    let fail = (_: string) => {};
    await start({ get_docs: () => new Promise((_, no) => (fail = no)) });
    expect(one("#empty").hidden).toBe(true);
    fail("no network");
    await settle();
    expect(one("#empty").hidden).toBe(false);
  });

  it("leaves the sign-in to open by itself when a part of it is missing", async () => {
    await first({ get_auth_settings: () => ({ ...nothing, username: "a@b.c" }) });
    expect([one("#welcome").hidden, isOpen()]).toEqual([true, true]);
  });

  it("asks to sign in when a part is sent here from Onshape, and reads nothing", async () => {
    pending = { version: 1, webCheck: null, picked: pick, menuProblem: null, toolProblem: null };
    await first();
    expect(isOpen()).toBe(true);
    expect(one("#toast").textContent).toContain("Sign in to Onshape first");
    expect(asked("find_doc")).toHaveLength(0);
    // The next one can come.
    expect(asked("pick_closed").at(-1)?.args).toEqual({ failed: true });
  });

  it("asks to sign in when a link is pasted, and reads nothing", async () => {
    await first({ read_link: () => pick });
    const search = one("#search") as HTMLInputElement;
    search.value = "https://cad.onshape.com/documents/d1/w/w/e/e1";
    search.dispatchEvent(new Event("input"));
    await settle();
    expect(isOpen()).toBe(true);
    expect(asked("find_doc")).toHaveLength(0);
  });
});
