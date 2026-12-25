# onslicer

Browse your [Onshape](https://www.onshape.com/) models and send them straight to your slicer
([Bambu Studio](https://bambulab.com/en/download/studio) and other common slicers are detected
automatically) - no export -> save -> import dance.

- Document grid with thumbnails, filterable; each document opens as a gallery of its tabs and parts
- Print a whole part studio, a single part, a composite part, or a whole assembly (exported
  as one STL in its assembled positions; that takes a few seconds and a few more API calls)
- STL is exported live from Onshape on every print, so geometry is never stale
- Aggressive on-disk caching to minimize latency and avoid waiting on network round-trips
- Auto-updates from GitHub releases

## Setup

1. Grab the latest installer from [Releases](https://github.com/pmaxhogan/onslicer/releases/latest):
   the `-setup.exe` for Windows, the `.dmg` for macOS 13+ on Apple Silicon. The macOS app is not
   notarized: on the first start macOS refuses to open it; allow it under System Settings >
   Privacy & Security > Open Anyway. After an update macOS asks again whether onslicer may read
   its saved sign-in.
2. Open the settings (&#x2699;) and choose how to sign in to Onshape:
   - **Email + password** (default): onslicer signs in the way the Onshape website does and keeps the
     session; when it expires it signs in again by itself. Accounts with 2FA or SSO cannot use
     this mode.
   - **Browser session**: paste the `Cookie` header of any request to cad.onshape.com from your
     browser's DevTools (Network tab). Paste a fresh one when it expires.
   - **API keys** (optional; limited calls a year, see 4): create a key pair in the
     [Onshape developer portal](https://cad.onshape.com/appstore/dev-portal) (read scopes are
     enough) and paste the access key + secret.

   Passwords, keys and sessions are stored in the Windows Credential Manager or the macOS
   Keychain and only ever sent to onshape.com.

3. Pick your slicer in the same dialog. Common slicers (Bambu Studio, OrcaSlicer, PrusaSlicer,
   Cura, Creality Print and more) are detected from their default install folders and the first
   one found is selected; refresh rescans, and "Other..." adds any executable. With no slicer
   available a banner says so and Print is disabled, but Save still works.

4. Optional: turn on **Auto-save** in the header. While onslicer is open (focused or not) it
   checks Onshape every minute (every three after a quiet hour) and re-exports every file you
   have saved or printed whose tab changed, overwriting it in place. Turning it on catches up on
   everything already out of date.

   With **API keys** every call counts toward your Onshape plan's yearly limit (2,500 per user on
   Free, 5,000 on Professional), so onslicer then checks far less often, only while its window is
   focused, and stops background work for the day once its share is used, or once Onshape itself
   says the limit is used up. It never holds back Save and Print. Settings shows the count and the
   limit. Signed-in sessions are not limited this way.

## Development

```sh
npm install
npm run dev        # tauri dev (starts the Vite dev server on :1420)
npm run build      # tauri build
npm run build:web  # typecheck + Vite build of the frontend into dist/
npm test           # vitest (UI helpers)
cd src-tauri && cargo test   # Rust unit tests (needs dist/, so build:web first)
```

The frontend (`src/`, TypeScript + Vite) is a thin UI over Tauri commands; all Onshape API
calls, the disk caches, exports and the slicer launch live in the Rust backend (`src-tauri/`).

End-to-end check against the real Onshape account (no window, no slicer): run the app with
`ONSLICER_SELFTEST=1`. It prints one JSON line, writes `selftest-result.json` to the app data
dir and exits 0 on success, 1 on failure. `ONSLICER_SELFTEST=waf` needs no
sign-in: it checks that the token cookie of Onshape's firewall page can be read, and the page
itself if Onshape happens to challenge the request (otherwise that step says SKIPPED).

The engine (`onslicer serve`, see `CLAUDE.md`) also reads these from its environment, in release
builds too: `ONSLICER_CLI` (the program that writes project files, which it runs),
`ONSLICER_TEMPLATE` (a project to take settings from) and `ONSLICER_MADE_UP=1` (never asks
Onshape). Whoever can set them can already run programs as you.

Built with [Tauri v2](https://v2.tauri.app/). Every push to `main` builds a release;
installed apps pick it up automatically.

## License

[MIT](LICENSE)
