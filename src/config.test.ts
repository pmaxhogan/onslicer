import { describe, expect, it } from "vitest";
import { configFormHtml, picksFrom, rangeHint, shortUnit } from "./config";
import type { ConfigInput, ConfigInputs } from "./types";

const size: ConfigInput = {
  id: "List_a1",
  name: "Size <s>",
  kind: "list",
  default: "Default",
  options: [
    { value: "Default", name: "Small" },
    { value: "_XL", name: "Extra & large" },
  ],
};
const lid: ConfigInput = { id: "lid", name: "Lid", kind: "boolean", default: true };
const wall: ConfigInput = {
  id: "wall",
  name: "Wall",
  kind: "quantity",
  default: 2.1,
  min: 0.8,
  max: 10,
  unit: "millimeter",
  integer: false,
};
const note: ConfigInput = { id: "note", name: "Note", kind: "text", default: "hi" };
const inputs: ConfigInputs = { items: [size, lid, wall, note], unknown: [] };

describe("configFormHtml", () => {
  it("preselects the defaults", () => {
    const html = configFormHtml(inputs, {});
    expect(html).toContain('<option value="Default" selected>Small</option>');
    expect(html).toContain('type="checkbox" data-input="lid" checked');
    expect(html).toContain('data-input="wall" value="2.1" title="0.8 to 10 mm"');
    expect(html).toContain('<span class="unit">mm</span>');
    expect(html).toContain('data-input="note" value="hi"');
  });

  it("shows picks over the defaults", () => {
    const html = configFormHtml(inputs, { List_a1: "_XL", lid: "false", wall: "3 mm" });
    expect(html).toContain('<option value="_XL" selected>Extra &amp; large</option>');
    expect(html).not.toContain(" checked");
    expect(html).toContain('value="3 mm"');
  });

  it("escapes names and tells which inputs it cannot offer", () => {
    const html = configFormHtml({ items: [size], unknown: ["Paint <b>"] }, {});
    expect(html).toContain("Size &lt;s&gt;");
    expect(html).toContain("Left as they are in Onshape: Paint &lt;b&gt;");
  });
});

describe("picksFrom", () => {
  it("keeps only what differs from the defaults", () => {
    const values = { List_a1: "_XL", lid: "true", wall: " 2.1 ", note: "hi" };
    expect(picksFrom(inputs, values)).toEqual({ List_a1: "_XL" });
  });

  it("keeps spaces in text and ignores inputs without a value", () => {
    expect(picksFrom(inputs, { note: " hi" })).toEqual({ note: " hi" });
  });
});

describe("rangeHint", () => {
  it("reads naturally with one, both or no limits", () => {
    expect(rangeHint({ ...wall, max: null })).toBe("at least 0.8 mm");
    expect(rangeHint({ ...wall, min: null, unit: "" })).toBe("at most 10");
    expect(rangeHint({ ...wall, min: null, max: null })).toBe("");
    expect(rangeHint(lid)).toBe("");
  });
});

it("shortUnit passes unknown units through", () => {
  expect(shortUnit("degree")).toBe("deg");
  expect(shortUnit("kilogram")).toBe("kilogram");
});
