// The configuration picker's pure half (no DOM, no Tauri): the form's HTML and
// what the user changed in it. Values are checked and encoded in Rust
// (configs.rs).
import type { ConfigInput, ConfigInputs, Picks } from "./types";
import { esc } from "./ui";

const SHORT_UNITS: Record<string, string> = {
  millimeter: "mm",
  centimeter: "cm",
  meter: "m",
  inch: "in",
  foot: "ft",
  yard: "yd",
  degree: "deg",
  radian: "rad",
};

export function shortUnit(unit: string): string {
  return SHORT_UNITS[unit] ?? unit;
}

// The default as the form shows it and `Picks` holds it.
export function defaultPick(input: ConfigInput): string {
  return String(input.default);
}

// "0.8 to 10 mm", "at least 1", "" without limits.
export function rangeHint(input: ConfigInput): string {
  if (input.kind !== "quantity") return "";
  const { min, max } = input;
  const unit = shortUnit(input.unit);
  const range =
    min !== null && max !== null
      ? `${min} to ${max}`
      : min !== null
        ? `at least ${min}`
        : max !== null
          ? `at most ${max}`
          : "";
  return range && unit ? `${range} ${unit}` : range;
}

function control(input: ConfigInput, value: string): string {
  const attrs = `data-input="${esc(input.id)}"`;
  switch (input.kind) {
    case "list": {
      const options = input.options.map(
        (o) =>
          `<option value="${esc(o.value)}"${o.value === value ? " selected" : ""}>${esc(o.name)}</option>`,
      );
      return `<select ${attrs}>${options.join("")}</select>`;
    }
    case "boolean":
      return `<input type="checkbox" ${attrs}${value === "true" ? " checked" : ""} />`;
    case "quantity": {
      const unit = shortUnit(input.unit);
      const box = `<input type="text" inputmode="decimal" autocomplete="off" ${attrs} value="${esc(value)}" title="${esc(rangeHint(input))}" />`;
      return unit ? `${box}<span class="unit">${esc(unit)}</span>` : box;
    }
    case "text":
      return `<input type="text" autocomplete="off" ${attrs} value="${esc(value)}" />`;
  }
}

// One labelled control per input, showing `picks` over the defaults.
export function configFormHtml(inputs: ConfigInputs, picks: Picks): string {
  const fields = inputs.items.map((input) => {
    const value = picks[input.id] ?? defaultPick(input);
    return `<label class="field"><span>${esc(input.name)}</span><span class="control">${control(input, value)}</span></label>`;
  });
  if (inputs.unknown.length) {
    fields.push(
      `<div class="hint">Left as they are in Onshape: ${esc(inputs.unknown.join(", "))}</div>`,
    );
  }
  return fields.join("");
}

// What differs from the defaults, from the form's raw values. Quantities are
// compared as typed: "3 mm" for a default of 3 counts as a pick, harmlessly.
export function picksFrom(inputs: ConfigInputs, values: Record<string, string>): Picks {
  const picks: Picks = {};
  for (const input of inputs.items) {
    const raw = values[input.id];
    if (raw === undefined) continue;
    const value = input.kind === "text" ? raw : raw.trim();
    if (value !== defaultPick(input)) picks[input.id] = value;
  }
  return picks;
}
