// The backend over HTTP, for the page inside another program (server.rs).
// Behaves like Tauri's invoke: JSON or bytes back, a string thrown.
import type { Pending } from "./types";

export interface Engine {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  version(): Promise<string>;
  // What waits for the user; with `after`, once there is something newer.
  pending(after?: number): Promise<Pending>;
}

type Fetch = (url: string, init: RequestInit) => Promise<Response>;

async function failure(res: Response): Promise<string> {
  try {
    const { error } = (await res.json()) as { error?: unknown };
    if (typeof error === "string") return error;
  } catch {
    /* not our own answer */
  }
  return `onslicer answered ${res.status}`;
}

export function httpEngine(token: string, fetchFn: Fetch): Engine {
  async function request(path: string, init: RequestInit = {}): Promise<Response> {
    let res: Response;
    try {
      res = await fetchFn(path, {
        ...init,
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      });
    } catch {
      throw "The Onshape part of the app is not running";
    }
    if (!res.ok) throw await failure(res);
    return res;
  }
  return {
    async invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
      const res = await request(`/api/call/${command}`, {
        method: "POST",
        body: JSON.stringify(args),
      });
      const json = res.headers.get("content-type")?.startsWith("application/json");
      return (await (json ? res.json() : res.arrayBuffer())) as T;
    },
    async version() {
      return ((await (await request("/api/health")).json()) as { version: string }).version;
    },
    async pending(after) {
      const query = after === undefined ? "" : `?after=${after}`;
      return (await (await request(`/api/pending${query}`)).json()) as Pending;
    },
  };
}

// The token the host put in the page's address, null in our own window.
export function embeddedToken(location: { search: string; hash: string }): string | null {
  if (new URLSearchParams(location.search).get("embedded") !== "1") return null;
  return new URLSearchParams(location.hash.slice(1)).get("token");
}

// Hands every state to `show`, for as long as the page is open. `read` answers
// at once, or with `after` when there is something newer.
export async function watch<T extends { version: number }>(
  read: (after?: number) => Promise<T>,
  show: (state: T) => void,
  sleep: (ms: number) => Promise<void>,
  open: () => boolean = () => true,
): Promise<void> {
  let seen: number | undefined;
  while (open()) {
    try {
      const news = await read(seen);
      if (news.version !== seen) show(news);
      seen = news.version;
    } catch {
      await sleep(5000);
    }
  }
}
