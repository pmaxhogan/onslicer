import { readFileSync } from "node:fs";
import process from "node:process";
import { describe, expect, it, vi } from "vitest";
import { Host, STATUSES } from "./host";

// The contract is in the repo of the program around the page: ci/test.sh, which runs there, names it.
const contract = process.env.ONSLICER_PROTOCOL;

function host(handlers = {}) {
  const sent: { v: number; id: string; type: string; payload: unknown }[] = [];
  const h = new Host((m) => sent.push(JSON.parse(m) as (typeof sent)[number]), handlers);
  return { h, sent };
}

describe("Host", () => {
  it.skipIf(!contract)("knows each status of the contract, and no other", () => {
    const file = JSON.parse(readFileSync(String(contract), "utf8")) as {
      host_to_page: { "host.applyResult": { statuses: string[] } };
    };
    const { statuses } = file.host_to_page["host.applyResult"];
    expect([...statuses].sort()).toEqual([...STATUSES].sort());
  });

  it("matches each answer to its message", async () => {
    const { h, sent } = host();
    const a = h.send("host.openProject", { path: "/a.3mf" });
    const b = h.send("host.saveTemplate", { path: "/t.3mf" });
    expect(sent[0]).toEqual({
      v: 1,
      id: "1",
      type: "host.openProject",
      payload: { path: "/a.3mf" },
    });
    h.receive({ v: 1, type: "host.result", id: sent[1].id, ok: false, error: "busy" });
    h.receive({ v: 1, type: "host.result", id: sent[0].id, ok: true });
    await expect(a).resolves.toBeUndefined();
    await expect(b).rejects.toBe("busy");
  });

  it("has a reason when the host gives none, or is not there", async () => {
    const { h } = host();
    const a = h.send("host.saveTemplate", { path: "/t.3mf" });
    h.receive({ type: "host.result", id: "1", ok: false });
    await expect(a).rejects.toContain("could not");
    const alone = new Host(() => {
      throw new TypeError("no wx");
    });
    await expect(alone.send("host.saveTemplate", { path: "/t.3mf" })).rejects.toContain(
      "does not answer",
    );
  });

  it("knows what the host can do only from the host", async () => {
    const { h, sent } = host();
    const ready = h.ready();
    expect(sent[0].type).toBe("host.ready");
    h.receive({ type: "host.result", id: "1", ok: true });
    await ready;
    expect(h.can("host.reloadLinked")).toBe(false);
    h.receive({ type: "host.result", id: "1", ok: true, methods: ["host.reloadLinked"] });
    expect(h.can("host.reloadLinked")).toBe(true);
    expect(h.can("host.addParts")).toBe(false);
  });

  it("waits for the result of a change, not only for its receipt", async () => {
    const { h } = host();
    const change = h.apply("host.reloadLinked", { projectPath: "/a.3mf", updates: [] });
    h.receive({ type: "host.result", id: "1", ok: true });
    h.receive({ type: "host.applyResult", payload: { projectPath: "/b.3mf", results: [] } });
    const results = [{ linkId: "l_1", ok: true, status: "updated" }];
    h.receive({ type: "host.applyResult", payload: { projectPath: "/a.3mf", results } });
    await expect(change).resolves.toEqual({ results });

    const add = h.apply("host.addParts", { projectPath: "/a.3mf", parts: [], oneObject: null });
    h.receive({ type: "host.result", id: "2", ok: false, error: "not open" });
    await expect(add).rejects.toBe("not open");
  });

  it("takes no status that it does not know for done", async () => {
    const { h } = host();
    const add = h.apply("host.addParts", { projectPath: "/a.3mf", parts: [], oneObject: null });
    h.receive({ type: "host.result", id: "1", ok: true });
    const results = [
      { linkId: "l_1", ok: true, status: "half-done" },
      { linkId: "l_2", ok: false, status: "of a later app" },
      { linkId: "l_3", ok: true, status: "unchanged" },
    ];
    h.receive({ type: "host.applyResult", payload: { projectPath: "/a.3mf", results } });
    await expect(add).resolves.toEqual({
      results: [
        { linkId: "l_1", ok: false, status: "failed", unclear: true },
        { linkId: "l_2", ok: false, status: "failed" },
        { linkId: "l_3", ok: true, status: "unchanged" },
      ],
    });
  });

  it("hands on what the user has to decide first", async () => {
    const { h } = host();
    const change = h.apply("host.reloadLinked", { projectPath: "/a.3mf", updates: [] });
    h.receive({ type: "host.result", id: "1", ok: true });
    const question = { kind: "moved", parts: [] };
    const payload = { projectPath: "/a.3mf", results: [], question };
    h.receive({ type: "host.applyResult", payload });
    await expect(change).resolves.toEqual({ results: [], question });
  });

  it("hands events on and ignores what it does not know", () => {
    const changed = vi.fn();
    const { h } = host({ "host.projectChanged": changed });
    h.receive({ type: "host.projectChanged", payload: { path: "/a", dirty: true } });
    expect(changed).toHaveBeenCalledWith({ path: "/a", dirty: true });
    h.receive({ type: "host.applyResult", payload: { projectPath: "/a" } });
    h.receive({ type: "host.theme", payload: { dark: true } });
    h.receive({ type: "host.result", id: "77", ok: true });
    h.receive(null);
    h.receive("text");
    expect(changed).toHaveBeenCalledTimes(1);
  });
});
