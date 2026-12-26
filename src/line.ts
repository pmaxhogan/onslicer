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
  name: string;
  // Of all who want it.
  places: Place[];
  start: () => Promise<void>;
  giveUp: () => void;
}

const isOpen = (w: Waiting) => w.places.some((p) => p.isOpen());
const frontOf = (w: Waiting) => Math.max(...w.places.filter((p) => p.isOpen()).map((p) => p.front));

// `load` can give what somebody else waits for already, and be given up with their window
// just before this one wants it (`Line.join`): then it is asked for once more, as long as
// this one is open.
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

  // `most`: how many may be out now. When that is more than before, call `next`.
  constructor(private most: () => number) {}

  // `place` wants what somebody else may wait for under this name: it goes as early as the
  // one in front, and is only given up with both.
  join(name: string, place: Place): void {
    this.waiting.find((w) => w.name === name)?.places.push(place);
  }

  // Fails when `place` is closed before it is its turn.
  ask<T>(place: Place, run: () => Promise<T>, name = ""): Promise<T> {
    return new Promise((done, failed) => {
      this.waiting.push({
        name,
        places: [place],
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

  next(): void {
    const closed = this.waiting.filter((w) => !isOpen(w));
    if (closed.length) {
      this.waiting = this.waiting.filter((w) => !closed.includes(w));
      for (const w of closed) w.giveUp();
      // Whoever still wants one of them asks again first (`whileOpen`).
      setTimeout(() => this.next());
      return;
    }
    while (this.out < this.most() && this.waiting.length) {
      const front = Math.max(...this.waiting.map(frontOf));
      const at = this.waiting.findIndex((w) => frontOf(w) === front);
      const [first] = this.waiting.splice(at, 1);
      this.out++;
      void first.start().then(() => {
        this.out--;
        this.next();
      });
    }
  }
}
