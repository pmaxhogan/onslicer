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
    const rows = [...this.without].filter((row) => this.inView.has(row)).slice(0, PER_CLICK);
    if (!rows.length) return null;
    return { rows, label: `Show pictures (uses up to ${plural(rows.length, "API call")})` };
  }

  // Onshape is asked for these, whatever comes of it.
  taken(rows: Row[]): void {
    rows.forEach((row) => this.without.delete(row));
  }
}
