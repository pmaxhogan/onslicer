// Talking to the program around the page. The messages are those of
// onslicer/bridge/protocol.json in that program's repo.
import type { AddParts, ReloadLinked, Undecided } from "./types";

// The same list as in protocol.json. "left-in-part", of host.addParts: not all parts went in,
// and the project could not be put back, so any of them can be there. All links of the message
// have it then. A status that is not in this list becomes "failed" when it arrives.
export const STATUSES = [
  "updated",
  "unchanged",
  "declined",
  "refused",
  "notFound",
  "failed",
  "left-in-part",
] as const;

// What became of one link of host.reloadLinked or host.addParts.
export interface ApplyResult {
  linkId: string;
  ok: boolean;
  status: (typeof STATUSES)[number];
  // Only in this page: the host said `ok` with a status that is not in the list. Not done,
  // for all that is known, but the project may have the part.
  unclear?: boolean;
  error?: string;
  // Of a refusal, for a program.
  code?: string;
  // Also of a change that was made.
  warnings?: string[];
}

export interface Applied {
  results: ApplyResult[];
  // Then nothing changed yet: the same message goes again with the answer.
  question?: Undecided;
}

function known(r: ApplyResult): ApplyResult {
  if (STATUSES.includes(r.status)) return r;
  return { ...r, ok: false, status: "failed", ...(r.ok ? { unclear: true } : {}) };
}

export interface HostMessages {
  "host.ready": Record<string, never>;
  "host.openProject": { path: string };
  "host.reloadLinked": ReloadLinked;
  "host.addParts": AddParts;
  // Writes a project without parts, with the settings selected now.
  "host.saveTemplate": { path: string };
  "host.webCheck": { url: string; cookie: string };
}

export interface HostEvents {
  // What is open; null when that has no file yet.
  "host.projectChanged": { path: string | null; dirty: boolean; projectId?: string | null };
  "host.applyResult": Applied & { projectPath: string };
}

type Handlers = {
  "host.projectChanged"?: (payload: HostEvents["host.projectChanged"]) => void;
};

export class Host {
  private next = 1;
  private readonly waiting = new Map<string, (error: string | null) => void>();
  private readonly applying = new Map<string, (applied: Applied) => void>();
  private methods = new Set<string>();

  constructor(
    private readonly post: (message: string) => void,
    private readonly handlers: Handlers = {},
  ) {}

  // Resolves when the host did it, rejects with its reason.
  send<K extends keyof HostMessages>(type: K, payload: HostMessages[K]): Promise<void> {
    const id = String(this.next++);
    return new Promise((resolve, reject) => {
      this.waiting.set(id, (error) => (error === null ? resolve() : reject(error)));
      try {
        this.post(JSON.stringify({ v: 1, id, type, payload }));
      } catch {
        this.settle(id, "The app around this page does not answer");
      }
    });
  }

  // Says that the page listens, and learns what this version of the host does.
  async ready(): Promise<void> {
    await this.send("host.ready", {});
  }

  // Only for messages that came after the first version of the contract.
  can(type: "host.reloadLinked" | "host.addParts"): boolean {
    return this.methods.has(type);
  }

  // Changes the open project. The host may ask the user first, so its answer
  // can take a while.
  async apply<K extends "host.reloadLinked" | "host.addParts">(
    type: K,
    payload: HostMessages[K],
  ): Promise<Applied> {
    const path = payload.projectPath;
    const applied = new Promise<Applied>((resolve) => this.applying.set(path, resolve));
    try {
      await this.send(type, payload);
    } catch (e) {
      this.applying.delete(path);
      throw e;
    }
    return applied;
  }

  receive(message: unknown): void {
    if (typeof message !== "object" || message === null) return;
    const m = message as {
      type?: string;
      id?: string;
      ok?: boolean;
      error?: string;
      methods?: unknown;
      payload?: unknown;
    };
    if (m.type === "host.result") {
      if (Array.isArray(m.methods)) this.methods = new Set(m.methods.map(String));
      this.settle(String(m.id), m.ok ? null : m.error || "The app could not do that");
    } else if (m.type === "host.projectChanged") {
      this.handlers[m.type]?.(m.payload as HostEvents["host.projectChanged"]);
    } else if (m.type === "host.applyResult") {
      const { projectPath, results, question } = m.payload as HostEvents["host.applyResult"];
      this.applying.get(projectPath)?.({ results: (results ?? []).map(known), question });
      this.applying.delete(projectPath);
    }
  }

  private settle(id: string, error: string | null): void {
    this.waiting.get(id)?.(error);
    this.waiting.delete(id);
  }
}
