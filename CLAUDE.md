# onslicer

Tauri 2 desktop app: browse Onshape documents, export STL, open it in a slicer. Releases are
Windows only (NSIS); macOS arm64 is built and tested, not released.

## Commands

- `npm run dev` - tauri dev (Vite dev server on :1420)
- `npm run build:web` - typecheck + Vite build into `dist/` (Rust builds need `dist/` to exist)
- `npm test` / `npm run lint` / `npm run format:check` / `npm run check:ascii`
- `cd src-tauri && cargo fmt|clippy|test` - on the Windows desktop use the rustup toolchain in
  `~/.cargo/bin`: the Chocolatey cargo on PATH has no rustfmt/clippy and mixing the two in one
  target dir needs a `cargo clean`. On the Mac the cargo on PATH is rustup's
- `npx tauri build --debug --no-bundle` then `src-tauri/target/debug/onslicer` - the real app
  with the built frontend; a debug build never updates itself
- `gh workflow run ci.yml --ref <branch>` - tests a pushed branch on Windows and macOS without
  releasing (clippy for Windows cannot run on a Mac: ring needs the Windows C headers)
- Live end-to-end check: run the app with `ONSLICER_SELFTEST=1` (headless, prints one JSON
  line, exits 0/1, writes `selftest-result.json` to the app data dir; its exports and caches go to
  a throwaway folder, and its last step checks that yours did not change); `=waf` needs no
  sign-in: reads a dummy firewall cookie from a webview, and passes the real check only if Onshape
  challenges the request (else that step says SKIPPED)
- `cargo test credential_store -- --ignored` - round trip through the real credential store

## Layout

- `src/` - TypeScript UI (`main.ts` wiring, `ui.ts` pure helpers with tests, `poll.ts` pace of
  the change checks, `pool.ts` limit on parallel re-saves, `api.ts` typed
  `invoke` wrappers, `types.ts` / `contract-types.ts` command JSON shapes)
- `src-tauri/src/` - Rust backend: `onshape.rs` HTTP client (manual redirects, auth only to
  https `*.onshape.com`, call counter, timeouts, 429/402 pause), `auth.rs` sign-in modes +
  credential store, `files.rs` atomic writes, `model.rs` pure logic with tests,
  `quota.rs` pace and budget of background calls per sign-in mode (all its numbers),
  `data.rs` disk caches and exports, `slicers.rs` detection/selection/launch,
  `commands.rs` Tauri commands, `selftest.rs`, `settings.rs`
- `.github/workflows/` - `ci.yml` (js, rust on Windows and macOS, coverage jobs on PRs and main), `build.yml`
  (Windows release after green ci on main), Dependabot auto-merge

## Gotchas

- Every push to `main` releases after ci is green, and installed copies auto-update.
- Dependabot merges do not release by themselves; the next push to `main` carries them.
- Every check for changes costs one call, and a tab that changed a refetch. Anything done per
  tracked export per check adds up to thousands of calls a day (it was once 18 a minute): keep
  failures from being retried (`SaveFailures`) and use the cached lists.
- Only API key calls (and those of a private OAuth app) count toward Onshape's yearly limit, on 2xx
  and 3xx answers; signed-in sessions do not. `quota.rs` slows and caps background work for keys
  only; a new background call must go through `background_allowed`.
- Failed sign-ins can lock the owner's account. `LoginGate` in `auth.rs` never repeats a refused one
  by itself and signs in at most every 5 minutes; sign in only through `Auth::login`. Never try a
  wrong password against Onshape: the tests in `auth.rs` have a made-up server.
- Onshape gives a part a new id after some edits. Its tracked export is then "gone": it stops
  updating and shows in Settings > Tracked exports.
- `cache/exported.json` cannot be fetched again, unlike the other files in `cache/`. An unreadable
  one is an error (after its `.bak`), never an empty list. Write files with `files::write`.
- Dev builds and the installed app share one app data dir (`%APPDATA%\com.pmaxhogan.onslicer`, on
  macOS `~/Library/Application Support/com.pmaxhogan.onslicer`:
  `settings.json`, `cache/`, `exports/`) and the same credential store entries.
- The Credential Manager is not reachable from SSH / session-0 shells (error 1312). Run the app
  or the selftest from the desktop session (over SSH: a one-off scheduled task with an interactive
  logon; in its `.cmd`, write the exit code with `>file echo %ERRORLEVEL%`, as `echo 0>file` writes
  nothing).
- Onshape's AWS WAF challenges the export endpoints (`/stl`, `/translations`) for any
  non-browser client without API keys. `waf.rs` passes the check in a hidden webview window
  (shown after 3 s or for a CAPTCHA) and sends its `aws-waf-token` cookie, memory only.
- macOS: start a slicer with `open -a <bundle>`, never the binary inside (a second copy each
  time). keyring needs its `apple-native` feature, or it silently keeps secrets in memory only.
  wry's `cookies_for_url` matches the exact host only. Bundles are ad-hoc signed, not notarized:
  the updater accepts them (it checks its own minisign signature), but every build is a new app to
  the Keychain, which refuses it the saved sign-in until the user allows it again;
  `tauri.macos.conf.json` replaces the arrays of `tauri.conf.json`.
- `GET /assemblies/...` leaves composite-part instances out unless `includeNonSolids=true`.
  Assembly instances (`get_asm_items`) export through the part studio STL endpoint with the
  instance's `configuration`, and are cached in `cache/parts/` like part lists.
- Tab folders (Onshape's tab-manager sidebar) come only from `GET /documents/d/{did}/w/{wid}/contents`
  (`folders` tree, fetched next to `/elements`); `/elements` has no folder info. BOM tabs are not in
  that tree.
- No settings or cache migration code: change the stored shape and move existing data by hand.
- Secrets: never in `settings.json`; keyring service `com.pmaxhogan.onslicer`, long values
  chunked (see `auth.rs`).

<!-- stack:begin (managed by the stack plugin; edit via /stack:remember or by hand, keep the markers) -->

## Stack

- mode: deps.dependabot-mechanism=workflow-run
- mode: test.coverage-ratchet=compare-job
- exception: lint.eslint-prettier - eslint.config.js adds browser globals for src/ and ignores Tauri/cache dirs. Reason: src/ is the Tauri webview frontend. (2026-11-07)
- exception: style.ascii-only - check-ascii.mjs also skips .icns. Reason: Tauri macOS icon binary. (2026-11-07)
- exception: test.coverage-ratchet - stays on compare-job although the repo is public (repo detect says ratchet: ruleset). Reason: the coverage ruleset is ruled out by repo.no-protection and direct push to main. (2026-12-24)
- exception: ci.deploy-on-main - ci.yml is ci/node-ts plus a Windows and macOS rust job (fmt, clippy, cargo test) and the coverage compare job inline; build.yml releases via workflow_run after ci is green on main. Reason: Tauri app with a Rust shell; workflow-run auto-merge keys on the single ci workflow. (2026-11-07)
- exception: deps.dependabot-policy - dependabot.yml is dependabot/multi-ecosystem (npm + cargo in /src-tauri + actions, one weekly PR). Reason: Tauri app with a Rust manifest. (2026-11-07)
- exception: deps.dependabot-mechanism - stays on workflow-run although the repo is public (repo detect says native). Reason: native auto-merge needs a ruleset with required checks, which repo.no-protection and direct push to main rule out. (2026-12-25)

<!-- stack:end -->
