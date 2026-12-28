# onslicer

Tauri 2 desktop app (Windows NSIS, macOS arm64 app/dmg): browse Onshape documents, export STL, open it in a slicer.

Branch `v2`: the same code as a helper without a window ("engine") inside a slicer built from Bambu Studio, which
shows its page in a tab. It keeps a library of `.3mf` projects linked to Onshape parts and updates them. **Never merge
`v2` into `main` as it is**: installed copies are started without arguments and would update to a program that then
only prints its usage.

## Commands

- `npm run dev` - tauri dev (Vite dev server on :1420), with the argument `window`
- The program needs an argument: `window` (the old desktop window) or `serve --port 0 [--data-dir <dir>]` (the engine:
  reads a 64-digit hex token as the first line of stdin, prints `{"port": ...}`, ends when stdin ends; its page is
  `http://127.0.0.1:<port>/?embedded=1#token=<token>`). `--help` and `--version` exit 0, anything else exits 2
- `npm run build:web` - typecheck + Vite build into `dist/` (Rust builds need `dist/` to exist)
- `src/main.test.ts` runs the page itself in jsdom with a made-up engine. It has no layout: whether something moves or is in
  view can only be measured in a browser
- `npm test` / `npm run lint` / `npm run format:check` / `npm run check:ascii`
- `cd src-tauri && cargo fmt|clippy|test` - on the Windows desktop use the rustup toolchain in
  `~/.cargo/bin`: the Chocolatey cargo on PATH has no rustfmt/clippy and mixing the two in one
  target dir needs a `cargo clean`. On the Mac the cargo on PATH is rustup's
- `npx tauri build --debug --no-bundle` then `src-tauri/target/debug/onslicer` - the real app
  with the built frontend; a debug build never updates itself. `cargo test` puts another one in its place (for
  `tests/pictures.rs`), which reads its page from `dist/` as that is at the time: build again before keeping a copy
- `gh workflow run ci.yml --ref <branch>` - tests a pushed branch on Windows and macOS without
  releasing (clippy for Windows cannot run on a Mac: ring needs the Windows C headers)
- Live end-to-end check: run the app with `ONSLICER_SELFTEST=1` (headless, prints one JSON
  line, exits 0/1, writes `selftest-result.json` to the app data dir; its exports and caches go to
  a throwaway folder, and its last step checks that yours did not change); `=waf` needs no
  sign-in: reads a dummy firewall cookie from a webview, and passes the real check only if Onshape
  challenges the request (else that step says SKIPPED)
- `cargo test credential_store -- --ignored` - round trip through the real credential store
- `ONSLICER_CLI=<onslicer-cli> ONSLICER_TEMPLATE=<any .3mf the slicer saved> cargo test --lib -- --ignored
the_real_tool` - projects made, extended and updated by the real tool (`ONSLICER_SAMPLE`: `tests/onslicer/project/sample`
  of the slicer's repo)
- `ONSLICER_CAPTURES=<folder> cargo test --lib -- --ignored captures` - the parsers on saved real answers (private,
  never in this public repo)
- `node scripts/signed-in-check.mjs` - what only a real sign-in shows, step by step with a person (see its head)
- `scripts/stand-in-engine.mjs serve --port 0` - the real engine with a made-up document, no sign-in and no call to
  Onshape; takes the place of the engine for work on the program around it (see its head)
- `scripts/counting-engine.mjs serve --port 0` - the real engine on a made-up Onshape server that logs each request (see its
  head); takes the place of the engine like the stand-in, but needs a debug build
- `ONSLICER_FAKE_ONSHAPE=http://127.0.0.1:<port>` - a debug build asks a made-up Onshape there instead, to count requests
  (use `--data-dir` and a made-up session, never a real sign-in), with `ONSLICER_CHECK_SECS=1` one check a second;
  `ONSLICER_MADE_UP=1` - never asks Onshape, reads only the caches (what the stand-in sets)
- `ci/build-helper.sh`, `ci/test.sh` - for the CI of the program around the engine

## Layout

- `src/` - TypeScript UI (`main.ts` wiring, `ui.ts` pure helpers with tests, `api.ts` typed
  `invoke` wrappers, `types.ts` / `contract-types.ts` command JSON shapes)
- `src-tauri/src/` - Rust backend: `onshape.rs` HTTP client (manual redirects, auth only to
  https `*.onshape.com`, call counter, timeouts, 429/402 pause), `auth.rs` sign-in modes +
  credential store, `files.rs` atomic writes, `model.rs` pure logic with tests,
  `quota.rs` count of requests, and budget of background calls with API keys (all its numbers),
  `data.rs` disk caches and exports, `slicers.rs` detection/selection/launch,
  `commands.rs` Tauri commands, `selftest.rs`, `settings.rs`
- For v2, in `src-tauri/src/`: `embedded.rs` arguments, start and state of the engine, `server.rs` its HTTP side (token,
  own origin only), `bridge.rs` command name -> command (a test keeps it equal to `api.ts` and `lib.rs`),
  `receiver.rs` Onshape's menu item (port 47631) and pasted links, `configs.rs` configuration inputs and their encoding, `pictures.rs` when Onshape is asked for a picture,
  `names.rs` cleaning of every name from Onshape (a new field that holds one is read with it), `source.rs` / `pinned.rs` which part an export is of, and exports of one revision, `mesh.rs` STL fingerprint,
  `link.rs` the link data in a project, `library.rs` the projects and their states, `project.rs` making and changing
  them, `checks.rs` when to look for changes and what the page and the host are told of it, auto-save and "automatic"
  updates, `updates.rs` finding changed parts, `tool.rs` the program `onslicer-cli`, which alone writes `.3mf` files
- For v2, in `src/`: `api.ts` is the only place that knows whether Tauri or HTTP is behind it, `engine.ts` HTTP,
  `host.ts` messages to the program around the page, `config.ts` the configuration form, `send.ts` / `projects.ts` /
  `updates.ts` / `pick.ts` the pure halves of sending, the list, updating and picks, `picture.ts` pictures of parts,
  `memo.ts` pictures that were loaded, `line.ts` few requests at a time, the window in front first, `offer.ts` pictures that wait for a click with API keys, `notes.ts` warnings that stay, `press.ts` what waits while a mouse button is held
- `.github/workflows/` - `ci.yml` (js, rust on Windows and macOS, coverage jobs on PRs and main), `build.yml`
  (release after green ci on main, Windows first, then macOS into the same release), Dependabot auto-merge

## Gotchas

- Every push to `main` releases after ci is green, and installed copies auto-update.
- Dependabot merges do not release by themselves; the next push to `main` carries them.
- The program looks for changes, never its page: a hidden web view stops the page's timers within seconds. A check is one
  request for the list, whatever is linked; only what changed is followed up (see the head of `checks.rs`).
- Every check for changes costs one call, and a tab that changed a refetch. Anything done per
  tracked export per check adds up to thousands of calls a day (it was once 18 a minute): keep
  failures from being retried (`SaveFailures`) and use the cached lists.
- Only API key calls (and those of a private OAuth app) count toward Onshape's yearly limit, on 2xx
  and 3xx answers; signed-in sessions do not. With keys nothing looks for changes by
  itself, and `quota.rs` caps what is left; a new background call must go through `background_allowed`.
- Failed sign-ins can lock the owner's account. `LoginGate` in `auth.rs` never repeats a refused one
  by itself and signs in at most every 5 minutes; sign in only through `Auth::sign_in`. Never try a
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
- macOS: the engine must show no icon in the Dock and take no focus. Both are decided before the event loop starts (`at_start`
  in `lib.rs`): in tauri's `setup` it is too late, the icon is there and the program in front has lost the focus.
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
- An export without a configuration uses whatever the user's Onshape page showed last. Always name one, also the
  defaults (`configs::configuration` with no picks).
- Ids can contain "/" and "+". Read queries from Onshape with `receiver::parameter`: form decoding turns "+" into a
  space. In an assembly, `occurrencePath` joins instance ids with ".", our lists with "/".
- A tab's microversion changes with any edit in that tab, so a new one does not mean that a part changed: compare
  fingerprints. Two exports of one revision are the same byte for byte.
- `onslicer-cli` names parts by guid, and the slicer gives new guids to cut pieces: ask `inspect` right before every
  update. One link can own several slicer parts. A mesh beside a project is replaced before the tool runs and put back
  when it refuses, asks or skips (`project::Swap`).
- A part that the user deleted in the slicer leaves its link in the project ("no-part" in `inspect`). Adding that part
  again replaces the link (`project::drop_deleted`), but only when no part or cut piece of it is left: say "all".
- An old cut that can be read in several ways is asked about before anything else, and `--when-unsure` is not sent
  while that is open: with "apply" the tool takes the likely reading without asking. The numbers of the readings hold
  only for the project they were listed for (`Answers::project_state`). Without a user it is `Answers::careful`.
  A body of a split part may be another part now (`Unsure::replaced`): `--same-part` goes out only after the user said yes
  to that very question (`replaced_id`), never by itself.
- A part can have the name of a linked one and another shape ("undecided" in `inspect`): the user says whether it is that part
  (`Unsure::same_name`), and without a yes it stays as it is in this update. When the linked part is gone, each update asks.
  While it is there, the next one asks again only until a slicer has saved the project: that gives the part a guid, and then
  the tool leaves it and only a warning says so. Only closed projects: the program around the page does not ask. A list
  `bind.not_this` in a link is passed on and read by nobody.
- `--when-unsure skip` leaves only cuts and split parts alone, and holds for the whole call. A yes about a name is
  kept with it, and no part of a link gets a new shape while its cut is left. A yes beside split parts that are left is not
  sent (`yesBesideSplit` in `updates.ts`): with that part, `project::target` no longer names the split ones, so nobody would
  be asked about them again. `leave` sends nothing of the link (`toSend`).
- "Not now" for a part that only has the name (`Unsure::not_now`) is `--when-unsure skip` too, so it is offered only when the
  linked part is there and nothing else in the whole update is in doubt, whatever calls it takes (`tool::say_what_can_wait`).
  One choice for all such parts of a file (`yesBesideNotNow`): parts that share a mesh cannot get different answers. Where
  the linked part is gone, the tool never asks again about a part with a guid that was skipped beside a yes.
- `--when-moved` holds for the whole call of the tool, so an update with both answers takes two calls (`update_by_move`), each
  with a backup of its own. Without a user only the moved parts wait (`Answers::alone`). An open project takes one answer for
  all of them (`oneAnswer` in `updates.ts`).
- Beside a whole part, `project::target` names the pieces of every cut, also of one without a record: a piece that is not
  named stays old and nobody is told. Only split-off bodies without a record are left out, also those of a cut piece, since
  the tool notes them.
- The tool can make a cut without a record again only if flat cuts of the mesh that the project keeps give its pieces. If
  not (a groove, or a piece that the change to a newer kept mesh touched), it refuses the whole link ("cut-part"), also its
  whole parts, until the pieces are deleted. But pieces older than the kept mesh can still fit it, each for itself: then it
  asks, and no place may be right (`fitsNoneTogether` in `updates.ts`), or it cuts them again with only a warning, and what
  the part grew by is missing between them.
- `bind.left` of a link: pieces that stayed old although the link has the new revision. The list names them while a part with
  that guid is in the saved project. Tools without that field leave no trace of such a piece.
- A link in the tool's `skipped[]` can still have a part that was changed: count by `parts[]` (`tool::changed`).
- Every answer of the user holds only for what was asked about (`Answers::project_state`: the saved project, and the new
  version of each part); anything else in the call gives "changed", and the user is asked again.
- An update must not change link data that nothing else changes (no new time in it): the tool would write the project, and
  only the last few backups are kept.
- A part without a guid, from an older version of the slicer, goes to the tool as `part:<object>/<index>` (`project::target`).
- What an open project has, which its file may not say yet, is in `Checks::in_open` (only in memory): all its links as the
  program around the page reports them (`links` and `withoutPart` of `/api/host/open-project`), or with one that does not,
  what it took from us. `library::links` and `list` put it over the file's links: compare with Onshape by those, never by the
  file alone.
- Whether a project is ahead of this computer is decided by Onshape's own time of the document (`doc_modified_at`). Our
  clocks decide only when that time is missing or the same, and never when the mesh is of the same revision.
- `--old-part` only when the project keeps no mesh for the link (`applied.src_entry` in `inspect`): the mesh beside it can be
  older, and then stops the update.
- A project can be open in two copies of the program, each with an engine of its own, and it can be undone to an older
  update: the mesh beside it need not be the one it has. A kept mesh is named after the revision in its own header
  (`project::revision_of`).
- After an update that was refused or declined, the old mesh is put back beside the project: never advise "Reload from
  disk" there.
- "left-in-part" from the host (`mayBeThere` in `updates.ts`): the parts went in only in part, and the project could not be put
  back. Then their mesh files stay beside it. They also stay after `ok` with a status that is not in `STATUSES`, which never
  counts as done (`unclear`, set in `host.ts`). After anything else that is not `ok` they are taken back.
- What the host said is kept as a note before the engine is told of it (`finishOpen` in `main.ts`): that call can fail.
- What the host can do is what it lists in `methods`; never call `host.reloadLinked` or `host.addParts` without that.
- A picture stands beside a sentence, never instead of it: without a mesh, its place in a question stays empty and all else is
  the same. All room for pictures is there when the question opens, so that no answer moves under the pointer. The
  engine only hands over meshes it has (`get_kept_mesh`, `get_new_mesh`), never asking Onshape for one, and a question opens
  before its pictures are drawn. They show the part in Onshape, not what an update will write, and the page says so.
- A part with an update has its old and its new version beside each other in the list of projects, before anything is
  updated (`besidePictures`): one side, scale and place for both, or they could not be compared. The colours say where
  a part has material, so a mesh with a gap or a body inside out gets none, and a line says so (`marked`). A question
  lays them over each other (`comparePicture`). Without both meshes the row is as without pictures; when drawing is too much
  work, a line says so: of a mesh over the limit the engine sends only the head (`isTooLarge`).
- Beside a warning about a cut in the note after an update (`Updated::cuts`, `shownParts`): the mesh that the project keeps
  since then, by its revision, so a later update cannot put another part under the words. Only for a cut that is one flat
  plane: the tool says the planes of all pieces together, and with two of them a picture could show a cut where none is, so a line says that there is none.
  Not for a part that was only split: the tool lists it without a plane. Picture and line belong to the words that they came
  with (`Shown::lines`): said again about a newer cut, those words go to the new note.
  Beside a refusal (`Updated::refused_parts`) stands the part as the project has it by now (`solved`), and goes with the refusal.
  What has no picture is tried again with the next list (`tryNotesAgain`), but a slow part only twice, and once more after a Refresh.
- The pictures on the create page: first what is on this computer (`get_item_thumb` without `mayAsk`, or drawn from an
  export of the same version, `get_part_mesh`), else one request per part, for rows in view only. With API keys only after a
  click on a button that says how many calls it can cost (`offer.ts`). `cache/thumbs/parts` keeps the last 3 versions of each.
- Every picture from Onshape goes through `pictures::kept_or_asked`: after a 402 none is asked for, in any mode, until
  another call has succeeded or the sign-in is changed (`Onshape::used_up`, which the page gets with the call counts), and
  after a 429 none for as long as Onshape wants (5 s to 1 h). The open create page goes on by itself after two pauses, then
  only after a click. With keys they are asked for one after another. An instance in an assembly has the picture of its part only when the part
  studio has no configurations (`Part::one_shape`): the id that Onshape gives for the one of a picture cannot be compared
  with an instance's.
- In the page, every picture from Onshape goes through one `Line` (`line.ts`, used in `api.ts`): a web view has six
  connections to the engine, two are taken for good, and a click must not wait behind forty pictures. So at most
  three at a time (two with keys, where more gain nothing), and one less for each other request that is out. With a sign-in
  those that are out already are not called back: next to a slow request the first click can wait for one picture, and from
  the second one on a connection is free. All requests of the page go through `invoke` there, which counts them. A window
  that wants what another one waits for joins it (`Line.join`), so that what is in front comes first. What is on this
  computer does not go through it.
- An update by the tool leaves the slicer's picture of the project as it was. That it is old is only in the times inside the
  file: the slicer writes `_rels/.rels` last, the tool never (`link::has_old_picture`).
- Why a part was refused stays as a note only until an update of that project (by path: two can have one name) ends without
  it. That advice says to delete pieces, and later the same names can be good ones.
- What the page changes by itself (a list, an error line) goes through `press.whenReleased`: a button that is made again or
  moved while it is pressed gets no click.
- As long as nothing of any sign-in is stored (`neverSignedIn`), the documents view is a first page with one button, and
  the settings do not open by themselves; a pick or a pasted link opens them and reads nothing. Half of a sign-in, or one
  that ran out, is not "never". A debug build with `ONSLICER_FAKE_ONSHAPE` has no sign-in stored either: it shows the page.
- The menu item's address can be opened by any web page: it only fills in the send screen, one at a time (the page ends
  it with `pick_closed`), and with API keys nothing is read from Onshape before a click. Never log its user or company
  id.
- A project that was not made or opened on this computer (`known-projects.json`, by path) is listed, but not checked in
  the background nor updated by itself: a file from somebody else names the documents that are asked for.
- The engine's token is taken out of the page's address at once and kept in `sessionStorage` for a reload.
- `exports/<doc>/<tab>-<id>/`: before v2 there was no id. Exports from then stay where they are and are not written any more.
- A library can be a shared folder: write there with `files::write`, read what gets copied with `files::read_real`.
- A project file can be only in the cloud (iCloud Drive, OneDrive): reading a byte of it downloads it, for as long as that
  takes. So what reads by itself, the list and its pictures, asks `files::is_only_in_cloud` first (`link::must_be_here`).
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
