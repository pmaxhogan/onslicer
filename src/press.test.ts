import { describe, expect, it } from "vitest";
import { Press } from "./press";

const soon = () => new Promise((r) => setTimeout(r));

describe("Press", () => {
  it("changes the page at once when nothing is held", () => {
    const press = new Press();
    const done: string[] = [];
    press.whenReleased("list", () => done.push("list"));
    expect(done).toEqual(["list"]);
  });

  it("waits until the click of a held press is over", async () => {
    const press = new Press();
    const done: string[] = [];
    press.down();
    press.whenReleased("list", () => done.push("old list"));
    press.whenReleased("list", () => done.push("list"));
    press.whenReleased("error", () => done.push("error"));
    await soon();
    expect(done).toEqual([]);
    press.up();
    // The browser sends the click right after this, before anything else.
    done.push("click");
    await soon();
    expect(done).toEqual(["click", "list", "error"]);
    press.up();
    await soon();
    expect(done).toHaveLength(3);
  });

  it("waits again when the next press comes before the change", async () => {
    const press = new Press();
    const done: string[] = [];
    press.down();
    press.whenReleased("list", () => done.push("list"));
    press.up();
    press.down();
    await soon();
    expect(done).toEqual([]);
    press.up();
    await soon();
    expect(done).toEqual(["list"]);
  });

  it("does not run an older change after a newer one", async () => {
    const press = new Press();
    const done: string[] = [];
    press.down();
    press.whenReleased("list", () => done.push("old"));
    press.up();
    press.whenReleased("list", () => done.push("new"));
    await soon();
    expect(done).toEqual(["new"]);
  });
});
