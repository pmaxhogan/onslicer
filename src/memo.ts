// Pictures by what they are of. No DOM, no Tauri.

export interface Memo {
  get(
    key: string,
    href: string | null | undefined,
    load: () => Promise<ArrayBuffer>,
  ): Promise<string | null>;
}

// Bytes become an address that a page can show, kept per `key` until `href`, which
// stands for the version, changes. `make` and `drop` are for such an address.
export function memo(make: (bytes: ArrayBuffer) => string, drop: (url: string) => void): Memo {
  const urls = new Map<string, { href: string; url: Promise<string | null> }>();
  return {
    async get(key, href, load) {
      if (!href) return null;
      const before = urls.get(key);
      if (before?.href === href) return before.url;
      // Kept at once: a list that is drawn again waits for the same picture.
      const url = load().then((bytes) => (bytes.byteLength ? make(bytes) : null));
      const entry = { href, url };
      urls.set(key, entry);
      try {
        await url;
      } catch (e) {
        if (urls.get(key) === entry) urls.delete(key);
        throw e;
      }
      before?.url.then((old) => old && drop(old)).catch(() => {});
      return url;
    },
  };
}
