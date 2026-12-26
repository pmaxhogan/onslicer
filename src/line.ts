// Requests that take a while, a few at a time: a web view has only six connections to the
// engine, and a click must not wait until a list of pictures is there. No DOM, no Tauri.

// The window that something is asked for.
export interface Place {
  // The larger, the nearer to the user: these go first.
  front: number;
  // For one that was closed nothing more is asked.
  isOpen: () => boolean;
}

export class Closed extends Error {}

interface Waiting {
  place: Place;
  start: () => Promise<void>;
  giveUp: () => void;
}

// `load` can give what somebody else waits for already, and be given up with their window:
// then it is asked for once more, as long as this one is open.
export async function whileOpen<T>(place: Place, load: () => Promise<T>): Promise<T> {
  for (;;) {
    try {
      return await load();
    } catch (e) {
      if (!(e instanceof Closed) || !place.isOpen()) throw e;
    }
  }
}

export class Line {
  private out = 0;
  private waiting: Waiting[] = [];

  constructor(private most: number) {}

  // Fails when `place` is closed before it is its turn.
  ask<T>(place: Place, run: () => Promise<T>): Promise<T> {
    return new Promise((done, failed) => {
      this.waiting.push({
        place,
        start: async () => {
          try {
            done(await run());
          } catch (e) {
            failed(e);
          }
        },
        giveUp: () => failed(new Closed("its window was closed")),
      });
      this.next();
    });
  }

  private next(): void {
    const closed = this.waiting.filter((w) => !w.place.isOpen());
    if (closed.length) {
      this.waiting = this.waiting.filter((w) => !closed.includes(w));
      for (const w of closed) w.giveUp();
      // Whoever still wants one of them asks again first (`whileOpen`).
      setTimeout(() => this.next());
      return;
    }
    while (this.out < this.most && this.waiting.length) {
      const front = Math.max(...this.waiting.map((w) => w.place.front));
      const at = this.waiting.findIndex((w) => w.place.front === front);
      const [first] = this.waiting.splice(at, 1);
      this.out++;
      void first.start().then(() => {
        this.out--;
        this.next();
      });
    }
  }
}
