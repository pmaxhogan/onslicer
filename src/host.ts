// Talking to the program around the page. The messages are those of
// onslicer/bridge/protocol.json in that program's repo.
export interface HostMessages {
  "host.ready": Record<string, never>;
  "host.openProject": { path: string };
  "host.reloadLinked": {
    projectPath: string;
    updates: { linkId: string; oldFile: string; newFile: string }[];
  };
  "host.notify": { level: "info" | "warning" | "error"; title: string; text: string };
  "host.focus": Record<string, never>;
  // Writes a project without parts, with the settings selected now.
  "host.saveTemplate": { path: string };
  "host.updatesAvailable": { count: number; projects: { path: string; count: number }[] };
  "host.webCheck": { url: string; cookie: string };
}

export interface HostEvents {
  "host.projectChanged": { path: string | null; dirty: boolean };
  "host.applyResult": {
    projectPath: string;
    results: { linkId: string; ok: boolean; status: string; error?: string }[];
  };
}

type Handlers = { [K in keyof HostEvents]?: (payload: HostEvents[K]) => void };

export class Host {
  private next = 1;
  private readonly waiting = new Map<string, (error: string | null) => void>();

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

  receive(message: unknown): void {
    if (typeof message !== "object" || message === null) return;
    const m = message as {
      type?: string;
      id?: string;
      ok?: boolean;
      error?: string;
      payload?: unknown;
    };
    if (m.type === "host.result") {
      this.settle(String(m.id), m.ok ? null : m.error || "The app could not do that");
    } else if (m.type === "host.projectChanged" || m.type === "host.applyResult") {
      const handler = this.handlers[m.type] as ((payload: unknown) => void) | undefined;
      handler?.(m.payload);
    }
  }

  private settle(id: string, error: string | null): void {
    this.waiting.get(id)?.(error);
    this.waiting.delete(id);
  }
}
