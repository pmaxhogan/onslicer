import { describe, expect, it } from "vitest";
import type { AuthSettings, Doc, Element, SlicerState, CheckStatus, RequestLog } from "./types";
import {
  listWord,
  parseCallLimit,
  authConfigured,
  buildAuthInput,
  checksText,
  countTabs,
  elementTypeLabel,
  esc,
  exportKey,
  fileName,
  folderName,
  filterDocs,
  fmtDate,
  fmtWhen,
  keyUsageSummary,
  neverSignedIn,
  plural,
  refreshSummary,
  secretPlaceholder,
  selectedSlicer,
  noticeTime,
  setText,
  slicerName,
  slicerOptionLabel,
  tabLayout,
  type AuthForm,
} from "./ui";

const doc = (name: string): Doc => ({
  id: name,
  name,
  modifiedAt: null,
  workspaceId: null,
  thumbHref: null,
});

const auth = (over: Partial<AuthSettings> = {}): AuthSettings => ({
  mode: "apiKey",
  hasApiKeys: false,
  username: "",
  hasPassword: false,
  hasSession: false,
  ...over,
});

const form = (over: Partial<AuthForm> = {}): AuthForm => ({
  mode: "apiKey",
  accessKey: "",
  secretKey: "",
  username: "",
  password: "",
  session: "",
  ...over,
});

describe("formatting", () => {
  it("escapes HTML special characters", () => {
    expect(esc('<a href="x">&</a>')).toBe("&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;");
    expect(esc(null)).toBe("");
  });

  it("formats dates and tolerates missing ones", () => {
    expect(fmtDate(null)).toBe("");
    expect(fmtDate("2026-03-04T12:00:00Z")).toMatch(/2026/);
  });

  it("shows the time of a fetch, and the day unless it was today", () => {
    const now = new Date(2026, 2, 4, 18, 0);
    const at = (d: number) => fmtWhen(new Date(2026, 2, d, 9, 5).toISOString(), now);
    expect(fmtWhen(null)).toBe("");
    expect(at(4)).toMatch(/9.05/);
    expect(at(4)).not.toMatch(/2026/);
    expect(at(3)).toMatch(/2026.*9.05/);
  });

  it("pluralizes", () => {
    expect(plural(1, "doc")).toBe("1 doc");
    expect(plural(0, "doc")).toBe("0 docs");
    expect(plural(3, "API call")).toBe("3 API calls");
  });

  it("summarizes a refresh", () => {
    expect(refreshSummary(0, 1)).toBe("No changes \u00b7 1 API call");
    expect(refreshSummary(undefined, 0)).toBe("No changes \u00b7 0 API calls");
    expect(refreshSummary(2, 3)).toBe("2 new/changed docs \u00b7 3 API calls");
  });

  it("takes the file name of Windows and POSIX paths", () => {
    expect(fileName("C:\\Users\\me\\exports\\a\\b.stl")).toBe("b.stl");
    expect(fileName("/home/me/b.stl")).toBe("b.stl");
    expect(fileName("b.stl")).toBe("b.stl");
    expect(folderName("C:\\Users\\me\\a b\\b.3mf")).toBe("C:\\Users\\me\\a b");
    expect(folderName("/home/me/b.3mf")).toBe("/home/me");
  });
});

describe("listWord", () => {
  it("lists parts of part studios and instances of assemblies", () => {
    expect(listWord("PARTSTUDIO")).toBe("parts");
    expect(listWord("ASSEMBLY")).toBe("instances");
    expect(listWord("BLOB")).toBeNull();
  });
});

describe("filterDocs", () => {
  const docs = [doc("Bracket"), doc("button holders"), doc("Lid")];

  it("matches case-insensitively on a trimmed query", () => {
    expect(filterDocs(docs, "  BUT ").map((d) => d.name)).toEqual(["button holders"]);
  });

  it("returns everything for an empty query", () => {
    expect(filterDocs(docs, "  ")).toHaveLength(3);
  });
});

describe("elementTypeLabel", () => {
  it("labels part studios, blobs by extension, and other types", () => {
    expect(elementTypeLabel({ elementType: "PARTSTUDIO", name: "Part Studio 1" })).toBe(
      "part studio",
    );
    expect(elementTypeLabel({ elementType: "BLOB", name: "Bracket.stl" })).toBe("stl");
    expect(elementTypeLabel({ elementType: "BLOB", name: "README" })).toBe("file");
    expect(elementTypeLabel({ elementType: "ASSEMBLY", name: "Asm" })).toBe("assembly");
  });
});

describe("neverSignedIn", () => {
  it("is only when nothing at all is stored", () => {
    for (const mode of ["password", "session", "apiKey"] as const) {
      expect(neverSignedIn(auth({ mode }))).toBe(true);
      // Part of a sign-in, or one of another kind: somebody was here before.
      for (const some of [
        { username: "a@b.c" },
        { hasPassword: true },
        { hasSession: true },
        { hasApiKeys: true },
      ])
        expect(neverSignedIn(auth({ mode, ...some }))).toBe(false);
    }
  });
});

describe("authConfigured", () => {
  it("checks what the selected mode needs", () => {
    expect(authConfigured(auth({ hasApiKeys: true }))).toBe(true);
    expect(authConfigured(auth())).toBe(false);
    expect(authConfigured(auth({ mode: "password", hasPassword: true }))).toBe(false);
    expect(authConfigured(auth({ mode: "password", username: "a@b.c", hasPassword: true }))).toBe(
      true,
    );
    expect(authConfigured(auth({ mode: "session", hasApiKeys: true }))).toBe(false);
    expect(authConfigured(auth({ mode: "session", hasSession: true }))).toBe(true);
  });
});

describe("buildAuthInput", () => {
  it("omits blank secrets so the stored ones are kept", () => {
    expect(buildAuthInput(form(), auth({ hasApiKeys: true }))).toEqual({ mode: "apiKey" });
  });

  it("sends filled API keys trimmed, and only the current mode's fields", () => {
    expect(
      buildAuthInput(form({ accessKey: " on_a ", secretKey: "s", password: "p" }), null),
    ).toEqual({ mode: "apiKey", accessKey: "on_a", secretKey: "s" });
  });

  it("sends the username also when it looks unchanged", () => {
    const current = auth({ mode: "password", username: "a@b.c", hasPassword: true });
    // The save before this one, with a typo, failed but was stored.
    expect(buildAuthInput(form({ mode: "password", username: "a@b.c" }), current)).toEqual({
      mode: "password",
      username: "a@b.c",
    });
    expect(buildAuthInput(form({ mode: "password" }), current)).toEqual({
      mode: "password",
      username: "",
    });
    expect(buildAuthInput(form({ mode: "password" }), null)).toEqual({ mode: "password" });
    expect(
      buildAuthInput(form({ mode: "password", username: "x@y.z", password: "pw" }), current),
    ).toEqual({ mode: "password", username: "x@y.z", password: "pw" });
  });

  it("sends a pasted session", () => {
    expect(buildAuthInput(form({ mode: "session", session: " c=1 " }), null)).toEqual({
      mode: "session",
      session: "c=1",
    });
  });

  it("marks stored secrets in the placeholder", () => {
    expect(secretPlaceholder(true, "secret")).toBe("stored - leave blank to keep");
    expect(secretPlaceholder(false, "secret")).toBe("secret");
  });
});

describe("slicer helpers", () => {
  const bambu = { name: "Bambu Studio", path: "C:\\bambu.exe", manual: false };
  const mine = { name: "my-slicer", path: "D:\\my-slicer.exe", manual: true };

  it("finds the selected slicer and its name", () => {
    const state: SlicerState = { slicers: [bambu, mine], selected: mine.path };
    expect(selectedSlicer(state)).toBe(mine);
    expect(slicerName(state)).toBe("my-slicer");
  });

  it("falls back when nothing is selected", () => {
    expect(selectedSlicer(null)).toBeNull();
    expect(selectedSlicer({ slicers: [bambu], selected: null })).toBeNull();
    expect(selectedSlicer({ slicers: [], selected: "gone.exe" })).toBeNull();
    expect(slicerName(null)).toBe("your slicer");
  });

  it("marks manual entries in the dropdown", () => {
    expect(slicerOptionLabel(bambu)).toBe("Bambu Studio");
    expect(slicerOptionLabel(mine)).toBe("my-slicer (added manually)");
  });
});

describe("exportKey", () => {
  it("matches the Rust export_key format", () => {
    expect(exportKey("d", "e", null)).toBe("d/e/");
    expect(exportKey("d", "e", "JHD")).toBe("d/e/JHD");
    expect(exportKey("d", "e", "JHD", "")).toBe("d/e/JHD");
    expect(exportKey("d", "e", "JHD", "a=1")).toBe("d/e/JHD?a=1");
  });
});

const tab = (id: string): Element => ({
  id,
  name: id,
  elementType: "PARTSTUDIO",
  dataType: null,
  microversionId: null,
  printable: true,
  thumbHref: null,
});

describe("tabLayout", () => {
  const a = tab("a");
  const b = tab("b");
  const c = tab("c");

  it("lists tabs flat without a tree", () => {
    expect(tabLayout([a, b], null)).toEqual([
      { kind: "tab", el: a },
      { kind: "tab", el: b },
    ]);
  });

  it("follows the tree's order and nesting", () => {
    const layout = tabLayout(
      [a, b, c],
      [
        { kind: "tab", id: "c" },
        {
          kind: "folder",
          id: "f",
          name: "Brackets",
          children: [
            { kind: "tab", id: "a" },
            { kind: "folder", id: "g", name: "Inner", children: [{ kind: "tab", id: "b" }] },
          ],
        },
      ],
    );
    expect(layout).toEqual([
      { kind: "tab", el: c },
      {
        kind: "folder",
        id: "f",
        name: "Brackets",
        children: [
          { kind: "tab", el: a },
          { kind: "folder", id: "g", name: "Inner", children: [{ kind: "tab", el: b }] },
        ],
      },
    ]);
    expect(countTabs(layout)).toBe(3);
  });

  it("skips hidden tabs, drops empty folders and appends tabs the tree misses", () => {
    expect(
      tabLayout(
        [a, b],
        [
          { kind: "folder", id: "f", name: "Plates", children: [{ kind: "tab", id: "hidden" }] },
          { kind: "tab", id: "b" },
        ],
      ),
    ).toEqual([
      { kind: "tab", el: b },
      { kind: "tab", el: a },
    ]);
  });
});

describe("metered API calls", () => {
  it("sums up the calls against the plan's limit", () => {
    const usage = { today: 12, year: 1340, limit: 5000, dayBudget: 13, refused: false };
    expect(keyUsageSummary(usage)).toBe(
      "1,340 of 5,000 API calls used in the last 365 days, 12 today. " +
        "Auto-save stops for the day at 13.",
    );
    expect(keyUsageSummary({ ...usage, refused: true })).toMatch(
      /^1,340 of .* used up \(402\).*paused/,
    );
  });

  it("reads a typed limit, and only a usable one", () => {
    expect(parseCallLimit(" 2500 ")).toBe(2500);
    for (const bad of ["", "0", "-5", "1.5", "1e3", "5,000", "99999999999"]) {
      expect(parseCallLimit(bad)).toBeNull();
    }
  });

  it("adds up the requests of the user's own day", () => {
    const now = new Date(2026, 11, 24, 18, 30);
    const at = (d: Date) => d.toISOString();
    const hour = (h: number) => at(new Date(2026, 11, 24, h)).slice(0, 13);
    const log = { [hour(-1)]: [9, 9], [hour(0)]: [3, 2], [hour(18)]: [4, 1] } as RequestLog;
    const status = {
      lastCheck: at(new Date(2026, 11, 24, 18, 29)),
      nextCheck: at(new Date(2026, 11, 24, 18, 31)),
      idle: null,
    } as CheckStatus;
    const text = checksText(status, log, now);
    expect(text).toMatch(/^Last checked 6:29.PM, next 6:31.PM\. /);
    expect(text).toContain("today: 7, of them 3 to look");
    const idle = { ...status, lastCheck: null, nextCheck: null, idle: "Not signed in." };
    expect(checksText(idle, {}, now)).toMatch(/^Not checked yet\. Not signed in\. .*today: 0,/);
    expect(checksText(null, {})).toContain("Not checked yet.");
  });
});

describe("noticeTime", () => {
  it("leaves the time to read a long text, and a short one as it was", () => {
    expect(noticeTime("Settings saved", 3500)).toBe(3500);
    expect(noticeTime("Two lines\nof text", 12000)).toBe(12000);
    // Why a part cannot be updated and what to do then: some 75 words.
    const seconds = noticeTime("x".repeat(400), 5000) / 1000;
    expect(seconds).toBeGreaterThan(20);
    expect(seconds).toBeLessThan(40);
    // It cannot be closed, so it must go at some time.
    expect(noticeTime("x".repeat(5000), 5000)).toBe(30000);
  });
});

describe("setText", () => {
  it("leaves a text alone that is there already", () => {
    let set = 0;
    const button = {
      text: "Create",
      get textContent() {
        return this.text;
      },
      set textContent(text: string) {
        this.text = text;
        set += 1;
      },
    };
    setText(button, "Create");
    expect(set).toBe(0);
    setText(button, "Add");
    expect([button.text, set]).toEqual(["Add", 1]);
  });
});
