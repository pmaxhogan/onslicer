// The pure half of "use what Onshape shows": which tab, part and configuration
// a pick from Onshape's menu or a pasted link means.
import type { AuthSettings, Pick } from "./types";

export interface PickTarget {
  tab: string;
  // Of the tab's part or instance list; null for the whole tab.
  item: string | null;
  // Encoded; null when Onshape does not say it.
  configuration: string | null;
}

export function pickTarget(pick: Pick, tabs: string[]): PickTarget {
  // The assembly knows the configuration of its instances; its own is not told.
  if (pick.instance && tabs.includes(pick.instance.elementId))
    return { tab: pick.instance.elementId, item: pick.instance.itemId, configuration: null };
  return { tab: pick.elementId, item: pick.partId, configuration: pick.configuration };
}

// Any web page can cause a pick, so it must not use up limited calls: with API
// keys, or while the sign-in is not known, reading waits for a click.
export function readsAtOnce(auth: AuthSettings | null): boolean {
  return auth?.mode === "password" || auth?.mode === "session";
}

// What `read` answers, or nothing when the user has something open before it or
// opened something meanwhile: a pick never changes that, however late it comes.
export async function ifFree<T>(
  busy: () => boolean,
  read: () => Promise<T>,
): Promise<T | undefined> {
  if (busy()) return undefined;
  const answer = await read();
  return busy() ? undefined : answer;
}

// Something typed into the search field that is an address, not a search.
export function isLink(text: string): boolean {
  return /^\s*https?:\/\/[^\s/]+\/documents\/\S+\s*$/.test(text);
}
