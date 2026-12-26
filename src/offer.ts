// Pictures of parts in a list: which are here, and which Onshape would be asked for.
// No DOM, no Tauri.
import type { CallStats } from "./types";
import { plural } from "./ui";

// The first picture that one of the `ways` has. One that fails has none.
export async function firstOf(ways: (() => Promise<string | null>)[]): Promise<string | null> {
  for (const way of ways) {
    const picture = await way().catch(() => null);
    if (picture) return picture;
  }
  return null;
}

const PER_CLICK = 24;

export interface Refusal {
  text: string;
  // For where there is only one line.
  short: string;
  // Over by itself after that many ms; null when it is not.
  overIn: number | null;
}

// Why Onshape is asked for no pictures, null when it is. Any other call that it answers
// ends a 402, and that is what Refresh makes; a 429 ends by itself.
export function noPictures(
  { usedUp, pausedSecs }: Pick<CallStats, "usedUp" | "pausedSecs">,
  now = new Date(),
): Refusal | null {
  if (usedUp)
    return {
      text: `No new pictures: ${usedUp}. Refresh tries again.`,
      short: "No new pictures: no API calls left (402)",
      overIn: null,
    };
  if (!pausedSecs) return null;
  // The first full minute after it.
  const end = new Date(Math.ceil((now.getTime() + 1000 * pausedSecs) / 60_000) * 60_000);
  const time = end.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  return {
    text: `No new pictures until ${time}: Onshape is getting too many requests (429). After that, Refresh gets them.`,
    short: `No new pictures until ${time}: too many requests (429)`,
    overIn: 1000 * pausedSecs + 100,
  };
}

// With API keys each picture can use a call of the plan's yearly limit. So none is asked
// for until the user clicks on a button that says how many that can be.
export class Offer<Row> {
  // With what tells its picture from others: several rows can share one.
  private without = new Map<Row, string>();
  private inView = new Set<Row>();
  private last: Promise<unknown> = Promise.resolve();
  // Why there are no more pictures. Holds until the page is opened again, or as if it was.
  refusal: Refusal | null = null;

  // `refused`: why Onshape is asked for none now, null when it is.
  constructor(private refused: () => Promise<Refusal | null>) {}

  // Whether there is anything to offer at all.
  async check(): Promise<void> {
    this.refusal ??= await this.refused().catch(() => null);
  }

  // Asks for a picture once those before it are there, so that nothing more goes to
  // Onshape after the first refusal. null when it is not asked for.
  inTurn<T>(ask: () => Promise<T>): Promise<T | null> {
    const picture = this.last.then(() => this.unlessRefused(ask));
    this.last = picture.catch(() => {});
    return picture;
  }

  async unlessRefused<T>(ask: () => Promise<T>): Promise<T | null> {
    if (this.refusal) return null;
    try {
      return await ask();
    } catch (e) {
      await this.check();
      throw e;
    }
  }

  // `row` has no picture on this computer.
  missing(row: Row, picture: string): void {
    this.without.set(row, picture);
  }

  view(row: Row, inView: boolean): void {
    if (inView) this.inView.add(row);
    else this.inView.delete(row);
  }

  // What a click gets now, and what the button says; null when there is nothing to offer.
  // Rows out of view that show one of these pictures get it too.
  now(): { rows: Row[]; label: string } | null {
    if (this.refusal) return null;
    const all = [...this.without];
    const seen = all.filter(([row]) => this.inView.has(row)).map(([, picture]) => picture);
    const pictures = new Set([...new Set(seen)].slice(0, PER_CLICK));
    if (!pictures.size) return null;
    const rows = all.filter(([, picture]) => pictures.has(picture)).map(([row]) => row);
    return { rows, label: `Show pictures (uses up to ${plural(pictures.size, "API call")})` };
  }

  // Onshape is asked for these, whatever comes of it.
  taken(rows: Row[]): void {
    rows.forEach((row) => this.without.delete(row));
  }
}
