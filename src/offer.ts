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

// With API keys each picture can use a call of the plan's yearly limit. So none is asked
// for until the user clicks on a button that says how many that can be.
export class Offer<Row> {
  private without = new Set<Row>();
  private inView = new Set<Row>();
  private last: Promise<unknown> = Promise.resolve();
  // Why there are no more pictures, for the user: the account's calls are used up (402).
  // Holds until the page is opened again.
  refusal = "";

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
      const why = e instanceof Error ? e.message : String(e);
      // The number is in both texts of the engine for it (`onshape.rs`).
      if (why.includes("(402)")) this.refusal = `No pictures: ${why}`;
      throw e;
    }
  }

  // `row` has no picture on this computer.
  missing(row: Row): void {
    this.without.add(row);
  }

  view(row: Row, inView: boolean): void {
    if (inView) this.inView.add(row);
    else this.inView.delete(row);
  }

  // What a click gets now, and what the button says; null when there is nothing to offer.
  now(): { rows: Row[]; label: string } | null {
    if (this.refusal) return null;
    const rows = [...this.without].filter((row) => this.inView.has(row)).slice(0, PER_CLICK);
    if (!rows.length) return null;
    return { rows, label: `Show pictures (uses up to ${plural(rows.length, "API call")})` };
  }

  // Onshape is asked for these, whatever comes of it.
  taken(rows: Row[]): void {
    rows.forEach((row) => this.without.delete(row));
  }
}
