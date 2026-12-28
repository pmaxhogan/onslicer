// The backend over HTTP, for the page inside another program (server.rs).
// Behaves like Tauri's invoke: JSON or bytes back, a string thrown.
import type { Pending } from "./types";

export interface Engine {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  version(): Promise<string>;
  // What waits for the user; with `after`, once there is something newer.
  pending(after?: number): Promise<Pending>;
}

// Thrown when a call did not get an answer: most likely it did not get there.
export const NOT_RUNNING = "The Onshape part of the app is not running";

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
      throw NOT_RUNNING;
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

const TOKEN = "token";

type Page = {
  location: Pick<Location, "search" | "hash" | "pathname">;
  history: Pick<History, "replaceState">;
  sessionStorage: Pick<Storage, "getItem" | "setItem">;
};

// The token the host put in the page's address, null in our own window. It does
// not stay in the address, but is kept for when the page is loaded again.
export function embeddedToken(page: Page): string | null {
  const { search, hash, pathname } = page.location;
  if (new URLSearchParams(search).get("embedded") !== "1") return null;
  const token = new URLSearchParams(hash.slice(1)).get(TOKEN);
  try {
    if (token === null) return page.sessionStorage.getItem(TOKEN);
    page.sessionStorage.setItem(TOKEN, token);
    page.history.replaceState(null, "", pathname + search);
  } catch {
    /* no storage: then it stays in the address */
  }
  return token;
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
