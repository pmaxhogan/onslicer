import { describe, expect, it, vi } from "vitest";
import { embeddedToken, httpEngine, watchPending } from "./engine";
import type { Pending } from "./types";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });

function engine(answer: Response | Error) {
  const fetchFn = vi.fn((_url: string, _init: RequestInit) =>
    answer instanceof Error ? Promise.reject(answer) : Promise.resolve(answer),
  );
  return { fetchFn, api: httpEngine("t0", fetchFn) };
}

describe("httpEngine", () => {
  it("sends the command with the token and reads JSON", async () => {
    const { fetchFn, api } = engine(json({ a: 1 }));
    expect(await api.invoke("get_docs", { refresh: "none" })).toEqual({ a: 1 });
    const [url, init] = fetchFn.mock.calls[0];
    expect(url).toBe("/api/call/get_docs");
    expect(init.body).toBe('{"refresh":"none"}');
    expect(init.headers).toMatchObject({ Authorization: "Bearer t0" });
  });

  it("reads bytes", async () => {
    const bytes = new Response(new Uint8Array([1, 2]), {
      headers: { "content-type": "application/octet-stream" },
    });
    const got = await engine(bytes).api.invoke<ArrayBuffer>("get_thumb");
    expect(got.byteLength).toBe(2);
  });

  it("throws the command's own message, as Tauri does", async () => {
    await expect(engine(json({ error: "why" }, 422)).api.invoke("x")).rejects.toBe("why");
    const odd = new Response("<html>", { status: 502 });
    await expect(engine(odd).api.invoke("x")).rejects.toBe("onslicer answered 502");
    await expect(engine(json({}, 500)).api.invoke("x")).rejects.toBe("onslicer answered 500");
    await expect(engine(new TypeError("net")).api.invoke("x")).rejects.toContain("not running");
  });

  it("asks for the version and for news", async () => {
    expect(await engine(json({ version: "1.2.3" })).api.version()).toBe("1.2.3");
    const { fetchFn, api } = engine(json({ version: 4, webCheck: null }));
    await api.pending(3);
    expect(fetchFn.mock.calls[0][0]).toBe("/api/pending?after=3");
  });
});

it("embeddedToken reads the address the host opened", () => {
  expect(embeddedToken({ search: "?embedded=1", hash: "#token=ab" })).toBe("ab");
  expect(embeddedToken({ search: "?embedded=1", hash: "" })).toBeNull();
  expect(embeddedToken({ search: "", hash: "#token=ab" })).toBeNull();
});

it("watchPending shows each state once and survives errors", async () => {
  const p = (version: number): Pending => ({ version, webCheck: null, picked: null });
  const answers: (Pending | Error)[] = [p(0), p(0), new Error("down"), p(2)];
  const asked: (number | undefined)[] = [];
  const shown: number[] = [];
  const slept: number[] = [];
  await watchPending(
    {
      pending: (after) => {
        asked.push(after);
        const a = answers.shift() as Pending | Error;
        return a instanceof Error ? Promise.reject(a) : Promise.resolve(a);
      },
    },
    (s) => shown.push(s.version),
    (ms) => {
      slept.push(ms);
      return Promise.resolve();
    },
    () => answers.length > 0,
  );
  expect(asked).toEqual([undefined, 0, 0, 0]);
  expect(shown).toEqual([0, 2]);
  expect(slept).toEqual([5000]);
});
