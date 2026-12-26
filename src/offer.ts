// Pictures of parts in a list: which are here, and which Onshape would be asked for.
// No DOM, no Tauri.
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

// `why`: what the engine says of Onshape's 402. Any other call that Onshape answers
// ends it, and that is what Refresh makes.
export const noPictures = (why: string): string => `No new pictures: ${why}. Refresh tries again.`;

// With API keys each picture can use a call of the plan's yearly limit. So none is asked
// for until the user clicks on a button that says how many that can be.
export class Offer<Row> {
  // With what tells its picture from others: several rows can share one.
  private without = new Map<Row, string>();
  private inView = new Set<Row>();
  private last: Promise<unknown> = Promise.resolve();
  // Why there are no more pictures, for the user: the account's calls are used up (402).
  // Holds until the page is opened again.
  refusal = "";

  // `usedUp`: why Onshape refuses every request, null when it does not.
  constructor(private usedUp: () => Promise<string | null>) {}

  // Whether there is anything to offer at all.
  async check(): Promise<void> {
    const why = await this.usedUp().catch(() => null);
    if (why) this.refusal = noPictures(why);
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
