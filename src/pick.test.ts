import { describe, expect, it } from "vitest";
import { ifFree, isLink, pickTarget, readsAtOnce } from "./pick";
import type { AuthMode, AuthSettings, Pick } from "./types";

const part: Pick = {
  documentId: "d1",
  workspaceId: "w1",
  elementId: "e1",
  partId: "JHD",
  configuration: "Size=Small",
  instance: null,
};

describe("pickTarget", () => {
  it("is the part in its tab", () => {
    expect(pickTarget(part, ["e1"])).toEqual({
      tab: "e1",
      item: "JHD",
      configuration: "Size=Small",
    });
    expect(pickTarget({ ...part, partId: null }, ["e1"]).item).toBeNull();
  });

  it("is the instance when its assembly is in the same document", () => {
    const pick = { ...part, configuration: null, instance: { elementId: "a1", itemId: "x1" } };
    expect(pickTarget(pick, ["e1", "a1"])).toEqual({ tab: "a1", item: "x1", configuration: null });
    expect(pickTarget(pick, ["e1"])).toEqual({ tab: "e1", item: "JHD", configuration: null });
  });
});

describe("isLink", () => {
  it("tells a pasted link from a search", () => {
    expect(isLink(" https://cad.onshape.com/documents/d1/w/w1/e/e1 ")).toBe(true);
    expect(isLink("documents for https")).toBe(false);
    expect(isLink("https://cad.onshape.com/documents/d1 lid")).toBe(false);
  });
});

describe("what any web page can cause", () => {
  it("changes nothing that the user has open, also when they opened it meanwhile", async () => {
    let open = false;
    let asked = 0;
    const read = (then: boolean) => () => {
      asked++;
      open = then;
      return Promise.resolve("doc");
    };
    expect(await ifFree(() => open, read(false))).toBe("doc");
    expect(await ifFree(() => open, read(true))).toBeUndefined();
    expect(asked).toBe(2);
    expect(await ifFree(() => open, read(false))).toBeUndefined();
    expect(asked).toBe(2);
  });

  it("uses no limited calls without a click", () => {
    const auth = (mode: AuthMode) => ({ mode }) as AuthSettings;
    expect(readsAtOnce(auth("password"))).toBe(true);
    expect(readsAtOnce(auth("session"))).toBe(true);
    expect(readsAtOnce(auth("apiKey"))).toBe(false);
    expect(readsAtOnce(null)).toBe(false);
  });
});
