import { describe, expect, it } from "vitest";
import { isLink, pickTarget } from "./pick";
import type { Pick } from "./types";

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
