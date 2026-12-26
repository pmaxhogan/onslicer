//! When to look for changes in Onshape, and what came of it. The program does
//! this and not its page: a web view slows down or stops the timers of a page
//! that is not shown.
//!
//! A check reads the list of documents, newest first: 1 request, however many
//! documents are linked, plus 1 for each linked one that the list leaves out.
//! What changed is followed up at once for the project that is open and for
//! exports, for all others every `ALL`, at the start and when the user looks
//! at the projects.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};

use crate::auth::{self, Auth, AuthMode};
use crate::commands;
use crate::data;
use crate::embedded;
use crate::library::{self, LibraryView, UpdatePolicy};
use crate::link::{InOpen, Link, Unsaved};
use crate::onshape::{self, Onshape};
use crate::pinned;
use crate::settings::{iso, now_iso};
use crate::tool::{Answers, Outcome as Updated};
use crate::updates;

const LIST: Duration = Duration::from_secs(60);
/// `LIST`, or what a test of the whole program with a made-up Onshape wants.
static EVERY: LazyLock<Duration> = LazyLock::new(|| {
    let secs = std::env::var("ONSLICER_CHECK_SECS").ok();
    let secs = secs.filter(|_| onshape::stand_in().is_some());
    let secs = secs.and_then(|s| s.parse().ok());
    secs.map_or(LIST, Duration::from_secs)
});
/// The same once the user has been in other programs for `AWAY`.
const LIST_AWAY: Duration = Duration::from_secs(5 * 60);
const AWAY: Duration = Duration::from_secs(10 * 60);
const ALL: Duration = Duration::from_secs(15 * 60);
const LONGEST: Duration = Duration::from_secs(30 * 60);
/// A web page can cause what brings the app to the front.
const FRONT: Duration = Duration::from_secs(5);
/// Exports saved again side by side, so that a slow one does not hold up all.
const SAVES: usize = 3;

tokio::task_local! {
    /// Set for everything a check does; true when nobody asked for it.
    static CHECK: bool;
}

/// Whether the caller works for a check.
pub fn is_check() -> bool {
    CHECK.try_with(|_| ()).is_ok()
}

/// Whether nobody waits for the caller's result.
pub fn in_background() -> bool {
    CHECK.try_with(|b| *b).unwrap_or(false)
}

#[derive(Default)]
struct Schedule {
    last: Option<Instant>,
    /// When all projects were followed up.
    last_all: Option<Instant>,
    failures: u32,
    /// Only the user can start checks again.
    stopped: bool,
    away_since: Option<Instant>,
}

impl Schedule {
    /// None: not by itself.
    fn next(&self, now: Instant) -> Option<Instant> {
        if self.stopped {
            return None;
        }
        let Some(last) = self.last else {
            return Some(now);
        };
        let wait = |every: Duration| (every * 2u32.pow(self.failures.min(10))).min(LONGEST);
        let near = last + wait(*EVERY);
        let far = last + wait(LIST_AWAY);
        Some(match self.away_since {
            // The first check that comes after `AWAY` is the first late one.
            Some(since) if near >= since + AWAY => far,
            _ => near,
        })
    }

    fn all_due(&self, now: Instant) -> bool {
        self.last_all.is_none_or(|t| now >= t + ALL)
    }

    /// The user looks at the projects. `changed`: something there waits to be
    /// followed up, which is worth a request even right after the last check.
    fn look(&mut self, changed: bool, now: Instant) {
        self.last_all = None;
        if changed || self.last.is_none_or(|t| now >= t + *EVERY) {
            self.last = None;
        }
    }

    fn done(&mut self, all: bool, outcome: Outcome, now: Instant) {
        self.last = Some(now);
        if all {
            self.last_all = Some(now);
        }
        self.failures = match outcome {
            Outcome::Fine => 0,
            _ => self.failures + 1,
        };
        self.stopped = outcome == Outcome::Refused;
    }

    /// Whatever stood in the way may be gone.
    fn start_over(&mut self) {
        *self = Self {
            away_since: self.away_since,
            ..Self::default()
        };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Fine,
    Failed,
    /// Out of calls, or signed out: asking again cannot help.
    Refused,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ProjectCount {
    path: PathBuf,
    /// Updates that are fetched and can go in.
    count: usize,
    /// Parts whose document changed; whether they did is not known yet.
    changed: usize,
}

/// For the page and for the program around it.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    version: u64,
    updates_available: usize,
    changed: usize,
    /// Those with either.
    per_project: Vec<ProjectCount>,
    last_check: Option<String>,
    /// None: no check is planned, for the reason in `idle`.
    next_check: Option<String>,
    idle: Option<String>,
    /// What went wrong in the last check, or stays undone since.
    error: Option<String>,
    /// What was last done without being asked: exports saved, projects updated.
    done: Option<String>,
    /// Exports whose tab changed.
    stale: Vec<String>,
    /// How often something came up that the user should see now. When it grows,
    /// the host shows the page in front: a page that is not shown cannot ask.
    to_front: u64,
    /// How often the open project said something new about its links: the list
    /// can be another one then, also with the same counts.
    #[serde(skip)]
    links_told: u64,
}

/// What the program around the page has open.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Open {
    path: Option<PathBuf>,
    #[serde(default)]
    dirty: bool,
    /// Whether its window is in front. None: not said.
    #[serde(default)]
    active: Option<bool>,
    /// All links of the project as a save would write them now. None: not said.
    #[serde(default)]
    links: Option<Vec<Value>>,
    /// The ids of those that no part belongs to.
    #[serde(default)]
    without_part: BTreeSet<String>,
}

/// An update of a project: its link, and the revision it is to.
pub type Due = (PathBuf, String, Option<String>);

#[derive(Default)]
struct State {
    schedule: Schedule,
    front_at: Option<Instant>,
    open: Open,
    /// The host itself says what is open, so the page need not.
    host_tells: bool,
    /// Whether anybody said what is open.
    open_known: bool,
    /// What the open project got since it was saved. Only in memory: it ends
    /// with the program, as what is not saved does.
    in_app: InOpen,
    /// Updates the "automatic" setting tried: a refusal is not tried again
    /// until the part changes once more.
    tried: BTreeSet<Due>,
    /// What is wrong: with the check, by export, and by project.
    problems: Vec<String>,
    unsaved: BTreeMap<String, String>,
    not_updated: BTreeMap<PathBuf, String>,
    /// Warnings about a project that was updated, until it is opened.
    to_look_at: BTreeMap<PathBuf, (String, BTreeSet<String>)>,
}

/// Managed state.
pub struct Checks {
    state: Mutex<State>,
    status: watch::Sender<Status>,
    running: AsyncMutex<()>,
    acting: AsyncMutex<()>,
    wake: Notify,
}

impl Checks {
    pub fn new() -> Self {
        Self {
            state: Mutex::default(),
            status: watch::channel(Status::default()).0,
            running: AsyncMutex::default(),
            acting: AsyncMutex::default(),
            wake: Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn show(&self, change: impl FnOnce(&mut Status)) {
        self.status.send_if_modified(|s| {
            let before = s.clone();
            change(s);
            let news = *s != before;
            s.version += u64::from(news);
            news
        });
    }

    /// The status, with `after` once there is a newer one or after `hold`.
    pub async fn status(&self, after: Option<u64>, hold: Duration) -> Status {
        let mut news = self.status.subscribe();
        if let Some(after) = after {
            let newer = news.wait_for(|s| s.version > after);
            let _ = tokio::time::timeout(hold, newer).await;
        }
        let now = news.borrow().clone();
        now
    }

    fn show_error(&self) {
        let state = self.state();
        let all = state.problems.iter();
        let all = all
            .chain(state.unsaved.values())
            .chain(state.not_updated.values())
            .chain(state.to_look_at.values().map(|(text, _)| text));
        let text = all.map(String::as_str).collect::<Vec<_>>().join("\n");
        drop(state);
        self.show(|s| s.error = Some(text).filter(|t| !t.is_empty()));
    }

    /// The user saved an export again.
    pub fn saved(&self, key: &str) {
        self.show(|s| s.stale.retain(|k| k != key));
        self.reconsider();
    }

    /// The program around the page put `links` into the project, which is not
    /// saved yet. Nothing when another one is open by now: they are lost. Nor
    /// when it says itself what it has: that is newer.
    pub fn take(&self, project: &Path, links: Unsaved) {
        let mut state = self.state();
        if state.open.path.as_deref() != Some(project) {
            return;
        }
        if let InOpen::Taken(all) = &mut state.in_app {
            all.extend(links);
        }
    }

    /// The open project, and what it has that its file does not say yet.
    pub fn open_project(&self) -> Option<(PathBuf, InOpen)> {
        let state = self.state();
        Some((state.open.path.clone()?, state.in_app.clone()))
    }

    /// The same, if `project` is the open one.
    pub fn in_open(&self, project: &Path) -> InOpen {
        let open = self.open_project().filter(|(path, _)| path == project);
        open.map(|(_, links)| links).unwrap_or_default()
    }

    pub fn count(&self, view: &LibraryView) {
        let per_project: Vec<_> = view
            .counts()
            .map(|(path, count, changed)| ProjectCount {
                path: path.to_path_buf(),
                count,
                changed,
            })
            .filter(|p| p.count + p.changed > 0)
            .collect();
        self.show(|s| {
            s.updates_available = per_project.iter().map(|p| p.count).sum();
            s.changed = per_project.iter().map(|p| p.changed).sum();
            s.per_project = per_project;
        });
        // Up to date by now, so nothing is left to say about it.
        let waiting: BTreeSet<_> = view.updates().map(|(path, ..)| path).collect();
        let retain = |path: &PathBuf, _: &mut String| waiting.contains(path);
        self.state().not_updated.retain(retain);
        self.show_error();
    }

    pub fn to_front(&self, now: Instant) {
        let before = self.state().front_at;
        if before.is_none_or(|t| now >= t + FRONT) {
            self.state().front_at = Some(now);
            self.show(|s| s.to_front += 1);
        }
    }

    /// Something that decides about the next check may be different now.
    pub fn reconsider(&self) {
        self.wake.notify_one();
    }

    /// The sign-in or the settings changed.
    pub fn start_over(&self) {
        self.state().schedule.start_over();
        self.reconsider();
    }

    pub fn look(&self) {
        let changed = self.status.borrow().changed > 0;
        self.state().schedule.look(changed, Instant::now());
        self.reconsider();
    }

    /// False if this is not news.
    fn set_open(&self, open: Open, from_host: bool) -> bool {
        let mut state = self.state();
        state.host_tells |= from_host;
        state.open_known = true;
        if state.host_tells && !from_host || state.open == open {
            return false;
        }
        // Saved, so its file says it; or closed, so it is lost.
        if !open.dirty || open.path != state.open.path {
            state.in_app = InOpen::default();
        }
        if let Some(links) = &open.links {
            state.in_app = InOpen::Told(links.clone(), open.without_part.clone());
        }
        let away = open.active == Some(false);
        let since = state.schedule.away_since;
        state.schedule.away_since = away.then(|| since.unwrap_or_else(Instant::now));
        if let Some(path) = &open.path {
            state.to_look_at.remove(path);
        }
        state.open = open;
        true
    }

    /// Whether the "automatic" setting may put `updates` into a project now.
    /// Never into the open one: it would change under the user's hands.
    fn may_update(&self, path: &Path, updates: &[Due], has_host: bool) -> bool {
        let mut state = self.state();
        let open = state.open.path.as_deref() == Some(path);
        if open || (has_host && !state.open_known) {
            return false;
        }
        let before = state.tried.len();
        state.tried.extend(updates.iter().cloned());
        state.tried.len() > before
    }

    /// Nobody saw this update happen.
    fn look_at(&self, path: &Path, name: &str, what: &[String]) {
        if !what.is_empty() {
            // Also what was said about an update before this one.
            let mut state = self.state();
            let (_, all) = state.to_look_at.entry(path.into()).or_default();
            all.extend(what.iter().cloned());
            let lines = all.iter().map(String::as_str).collect::<Vec<_>>();
            let text = format!("{name} was updated. Look at it: {}", lines.join("; "));
            state.to_look_at.entry(path.into()).or_default().0 = text;
        }
    }

    fn is_open(&self, path: &Path) -> bool {
        self.state().open.path.as_deref() == Some(path)
    }
}

/// `from_host`: not by way of the page, which is then not listened to any more.
/// Answers with the path that the library has for it.
pub async fn opened(
    app: &AppHandle,
    mut open: Open,
    from_host: bool,
) -> Result<Option<PathBuf>, String> {
    let checks = app.state::<Checks>();
    if let Some(path) = &mut open.path {
        // Without a library it is not in there.
        if let Ok(listed) = library::listed_path(app, path).await {
            *path = listed;
        }
    }
    let project = open.path.clone();
    let listed = project.clone();
    let before = checks.open_project();
    if checks.set_open(open, from_host) {
        if let Some(path) = project {
            // Others can be open too.
            if library::known_project(app, &path).await.is_ok() {
                library::know(app, &path).await?;
            }
        }
        checks.show_error();
        checks.reconsider();
        library::list(app).await?;
        if checks.open_project() != before {
            checks.show(|s| s.links_told += 1);
        }
    }
    Ok(listed)
}

/// The links whose parts are followed. In the background as far as the user
/// wants that, and only in projects that they made or opened.
async fn followed(app: &AppHandle, background: bool) -> Result<Vec<(PathBuf, Link)>, String> {
    if background && library::project_settings(app)?.updates == UpdatePolicy::Manual {
        return Ok(vec![]);
    }
    let mut links = match background {
        true => library::known_links(app).await?,
        false => library::links(app, None).await?,
    };
    links.retain(|(_, l)| l.followed());
    Ok(links)
}

/// Why there is no check by itself, if so. What needs the credential store
/// comes last.
async fn idle(app: &AppHandle) -> Result<Option<&'static str>, String> {
    if auth::mode(app)? == AuthMode::ApiKey {
        return Ok(Some("With API keys, only Refresh looks for changes."));
    }
    if followed(app, true).await?.is_empty() && data::tracked_docs(app).await?.is_empty() {
        let manual = library::project_settings(app)?.updates == UpdatePolicy::Manual;
        return Ok(Some(if manual {
            "Only Refresh looks for changes, as set below."
        } else if !followed(app, false).await?.is_empty() {
            "Open a project once, then its parts are looked after."
        } else {
            "Nothing here comes from Onshape yet."
        }));
    }
    if !data::made_up() && !app.state::<Auth>().is_set(app)? {
        return Ok(Some("Not signed in to Onshape."));
    }
    if app.state::<Auth>().refused() {
        return Ok(Some(
            "Onshape refused the sign-in. Save it again in Settings.",
        ));
    }
    let stopped = app.state::<Checks>().state().schedule.stopped;
    Ok(stopped.then_some("Stopped. Refresh tries again."))
}

/// Looks for changes for as long as the program runs.
pub async fn run(app: AppHandle) {
    let checks = app.state::<Checks>();
    let mut shown = None;
    loop {
        let idle = idle(&app).await.unwrap_or_else(|e| {
            eprintln!("cannot look for changes: {e}");
            Some("Cannot read the settings or projects.")
        });
        let now = Instant::now();
        let next = checks.state().schedule.next(now);
        let next = next.filter(|_| idle.is_none()).map(|t| {
            let pause = app.state::<Onshape>().paused().unwrap_or_default();
            t.max(now + pause)
        });
        // The clock time of one instant differs a little each time.
        if next.is_none() || next != shown {
            shown = next;
            checks.show(|s| {
                s.next_check = next.map(|t| iso(SystemTime::now() + (t - now)));
                s.idle = idle.map(String::from);
            });
        }
        let due = async {
            match next {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = due => {
                let all = checks.state().schedule.all_due(Instant::now());
                // Its error is in the status.
                let _ = check(&app, all, true).await;
            }
            () = checks.wake.notified() => {}
        }
    }
}

/// One check. `all`: follow up every project, not only the open one.
pub async fn check(app: &AppHandle, all: bool, background: bool) -> Result<LibraryView, String> {
    let checks = app.state::<Checks>();
    let _one = checks.running.lock().await;
    let onshape = app.state::<Onshape>();
    let pauses = onshape.pauses();
    let result = CHECK
        .scope(background, find_changes(app, all, background))
        .await;
    let refused = onshape.used_up().is_some() || app.state::<Auth>().refused();
    let outcome = match &result {
        _ if refused => Outcome::Refused,
        // Parts that failed are in `problems`; they do not hold up the rest.
        Ok(_) if onshape.pauses() == pauses => Outcome::Fine,
        _ => Outcome::Failed,
    };
    let answered = result.as_ref().is_ok_and(|found| found.asked);
    if outcome == Outcome::Fine && answered && !background {
        onshape.end_pause();
    }
    checks.state().schedule.done(all, outcome, Instant::now());
    if !background {
        checks.reconsider();
    }
    let view = library::list(app).await?;
    {
        let mut state = checks.state();
        match &result {
            Ok(found) => {
                state.problems = found.problems.clone();
                state.unsaved.retain(|key, _| found.stale.contains(key));
            }
            Err(e) => state.problems = vec![e.clone()],
        }
    }
    checks.show_error();
    let found = result?;
    checks.show(|s| {
        if found.asked {
            s.last_check = Some(now_iso());
        }
        s.stale = found.stale;
    });
    // Not waited for: the next check must not wait for a slow export.
    tauri::async_runtime::spawn(act(app.clone(), view.clone(), found.due));
    Ok(view)
}

/// Does with the changes what the settings say, without the user.
async fn act(app: AppHandle, view: LibraryView, due: Vec<String>) {
    let checks = app.state::<Checks>();
    let Ok(_one) = checks.acting.try_lock() else {
        // The next check finds what is left.
        return;
    };
    let mut done = vec![];
    if commands::get_auto_save(app.clone()).unwrap_or(false) {
        let save = |key: String| async {
            let result = CHECK.scope(true, commands::auto_save(&app, &key)).await;
            (key, result)
        };
        let mut saves = stream::iter(due.into_iter().map(save)).buffer_unordered(SAVES);
        while let Some((key, result)) = saves.next().await {
            match result {
                Ok(name) => {
                    checks.state().unsaved.remove(&key);
                    checks.show(|s| s.stale.retain(|k| *k != key));
                    done.push(format!("Auto-saved {name}"));
                }
                Err(e) => {
                    let text = format!("Auto-save: {e}");
                    checks.state().unsaved.insert(key, text);
                }
            }
        }
    }
    let automatic =
        library::project_settings(&app).is_ok_and(|s| s.updates == UpdatePolicy::Automatic);
    if automatic {
        for (path, name, updates) in view.updates() {
            if !checks.may_update(path, updates, embedded::active(&app)) {
                continue;
            }
            let result = commands::update_closed(&app, path, &Answers::careful()).await;
            let text = match result {
                Ok(u) => {
                    let n = u.updated.updated;
                    if n > 0 {
                        checks.look_at(path, name, &u.updated.warnings);
                        let s = if n == 1 { "" } else { "s" };
                        done.push(format!("{n} part{s} updated in {name}"));
                    }
                    match not_done(&u.updated) {
                        None => continue,
                        Some(why) => why,
                    }
                }
                Err(e) => e,
            };
            let text = format!("{name}: {text}");
            checks.state().not_updated.insert(path.clone(), text);
        }
    }
    checks.show_error();
    if !done.is_empty() {
        checks.show(|s| s.done = Some(done.join("\n")));
        let _ = library::list(&app).await;
    }
}

/// Why an update without the user did not go in.
fn not_done(all: &crate::project::Updated) -> Option<String> {
    match &all.outcome {
        // Those the tool is not sure about, see `Answers::careful`.
        Updated::Done { .. } if all.skipped > 0 => {
            Some(format!("{}. Click Update there.", all.left.join("; ")))
        }
        Updated::Done { .. } => None,
        Updated::Moved { .. } | Updated::Unsure { .. } => {
            Some("an update needs a decision. Click Update there.".into())
        }
        Updated::Open => Some("it is open. Close it, then click Update there.".into()),
        Updated::Changed => Some("it was saved meanwhile. Click Update there.".into()),
        Updated::Refused { reasons } => Some(reasons.join("; ")),
        Updated::Failed { error } => Some(error.clone()),
    }
}

struct FoundChanges {
    /// Whether a request went to Onshape.
    asked: bool,
    problems: Vec<String>,
    stale: Vec<String>,
    due: Vec<String>,
}

async fn find_changes(
    app: &AppHandle,
    all: bool,
    background: bool,
) -> Result<FoundChanges, String> {
    let links = followed(app, background).await?;
    let mut now = data::tracked_docs(app).await?;
    let mut followed = now.clone();
    let checks = app.state::<Checks>();
    let (mut near, mut far) = (vec![], vec![]);
    for (path, link) in links {
        let docs = updates::documents(&link).map(String::from);
        if all || checks.is_open(&path) {
            now.extend(docs.clone());
            followed.extend(docs);
            near.push(link);
        } else {
            followed.extend(docs);
            far.push(link);
        }
    }
    let data::Newest {
        docs,
        mut problems,
        asked,
    } = data::newest_docs(app, &followed, &now, background).await?;
    let exports = data::check_exports(app, &docs, background).await?;
    let dir = pinned::cache_dir(app)?;
    let onshape = pinned::Live(app);
    problems.extend(updates::fetch(&onshape, &dir, &near, &docs, background).await);
    for why in updates::still_wrong(&onshape, &dir, &far).await {
        if !problems.contains(&why) {
            problems.push(why);
        }
    }
    Ok(FoundChanges {
        asked,
        problems,
        stale: exports.stale,
        due: exports.due,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn after(outcomes: &[Outcome], t0: Instant) -> Schedule {
        let mut s = Schedule::default();
        for o in outcomes {
            s.done(false, *o, t0);
        }
        s
    }

    #[test]
    fn the_list_is_read_every_minute_and_all_projects_every_quarter_hour() {
        let t0 = Instant::now();
        let mut s = Schedule::default();
        let (mut now, mut checks, mut full) = (t0, 0, 0);
        while now < t0 + 60 * MIN {
            now = s.next(now).unwrap();
            let all = s.all_due(now);
            s.done(all, Outcome::Fine, now);
            checks += 1;
            full += usize::from(all);
        }
        assert_eq!((checks, full), (61, 5));
    }

    #[test]
    fn failures_double_the_wait_up_to_half_an_hour() {
        let t0 = Instant::now();
        let wait = |n: usize| after(&vec![Outcome::Failed; n], t0).next(t0).unwrap() - t0;
        assert_eq!(
            [0, 1, 2, 4, 5, 90].map(|n| wait(n).as_secs() / 60),
            [0, 2, 4, 16, 30, 30]
        );
        let mended = after(&[Outcome::Failed, Outcome::Failed, Outcome::Fine], t0);
        assert_eq!(mended.next(t0), Some(t0 + MIN));
    }

    #[test]
    fn a_refusal_stops_the_checks_until_the_user_does_something() {
        let t0 = Instant::now();
        let mut s = after(&[Outcome::Refused], t0);
        s.look(true, t0 + 60 * MIN);
        assert_eq!(s.next(t0 + 60 * MIN), None);
        s.start_over();
        assert_eq!(s.next(t0), Some(t0));
        let mut s = after(&[Outcome::Refused], t0);
        s.done(true, Outcome::Fine, t0);
        assert_eq!(s.next(t0), Some(t0 + MIN));
    }

    #[test]
    fn looking_at_the_projects_checks_them_but_not_over_and_over() {
        let t0 = Instant::now();
        let mut s = after(&[Outcome::Fine], t0);
        s.last_all = Some(t0);
        s.look(false, t0 + MIN / 2);
        assert_eq!(s.next(t0 + MIN / 2), Some(t0 + MIN), "just checked");
        assert!(s.all_due(t0 + MIN));
        s.look(true, t0 + MIN / 2);
        assert_eq!(s.next(t0 + MIN / 2), Some(t0 + MIN / 2), "something waits");
    }

    #[test]
    fn checks_slow_down_while_the_user_is_away() {
        let t0 = Instant::now();
        let mut s = Schedule {
            away_since: Some(t0),
            ..Schedule::default()
        };
        s.done(true, Outcome::Fine, t0 + 5 * MIN);
        assert_eq!(s.next(t0), Some(t0 + 6 * MIN));
        s.done(true, Outcome::Fine, t0 + 10 * MIN);
        assert_eq!(s.next(t0), Some(t0 + 15 * MIN));
        s.away_since = None;
        assert_eq!(s.next(t0), Some(t0 + 11 * MIN));
    }

    fn open(path: &str, dirty: bool) -> Open {
        Open {
            path: Some(path.into()),
            dirty,
            ..Open::default()
        }
    }

    #[test]
    fn what_the_open_project_says_itself_is_what_counts() {
        let c = Checks::new();
        let a = Path::new("/a");
        let says = |dirty: bool, rest: Value| {
            let mut open = json!({ "path": "/a", "dirty": dirty });
            let rest = rest.as_object().unwrap().clone();
            open.as_object_mut().unwrap().extend(rest);
            c.set_open(serde_json::from_value(open).unwrap(), true)
        };
        let told = |sig: &str, without: &[&str]| {
            let without = without.iter().map(|s| s.to_string()).collect();
            InOpen::Told(
                vec![json!({ "id": "l_1", "applied": { "sig": sig } })],
                without,
            )
        };
        let links = |sig: &str| json!([{ "id": "l_1", "applied": { "sig": sig } }]);
        assert!(says(
            true,
            json!({ "links": links("s1"), "withoutPart": [] })
        ));
        assert_eq!(c.in_open(a), told("s1", &[]));
        // By way of the page, when the user has undone it already.
        c.take(a, Unsaved::from([("l_1".into(), json!("s2"))]));
        assert_eq!(c.in_open(a), told("s1", &[]));
        assert!(says(
            true,
            json!({ "links": links("s1"), "withoutPart": ["l_1"] })
        ));
        assert_eq!(c.in_open(a), told("s1", &["l_1"]));
        // It cannot read them now.
        for unread in [json!({}), json!({ "links": null })] {
            says(true, unread);
            assert_eq!(c.in_open(a), told("s1", &["l_1"]));
        }
        says(false, json!({ "links": links("s0") }));
        assert_eq!(c.in_open(a), told("s0", &[]));
        // Then the file says it.
        says(false, json!({}));
        assert_eq!(c.in_open(a), InOpen::default());
        says(true, json!({ "links": links("s1") }));
        c.set_open(open("/b", true), true);
        assert_eq!(c.in_open(Path::new("/b")), InOpen::default());
    }

    #[test]
    fn a_taken_update_counts_until_the_project_is_saved_or_closed() {
        let c = Checks::new();
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let take = |project: &Path, sig: &str| {
            c.take(project, Unsaved::from([("l_1".into(), json!(sig))]));
        };
        // The host may say that something is not saved only after its answer.
        c.set_open(open("/a", false), false);
        take(a, "s1");
        c.set_open(open("/a", true), false);
        take(a, "s2");
        let taken = InOpen::Taken([("l_1".into(), json!("s2"))].into());
        assert_eq!(c.in_open(a), taken);
        assert!(c.in_open(b) == InOpen::default());
        assert!(!c.set_open(open("/a", true), false), "not news");
        assert!(c.in_open(a) == taken);
        for (what, now) in [
            ("saved, or opened again", open("/a", false)),
            ("another one opened", open("/b", true)),
            ("closed", Open::default()),
        ] {
            c.set_open(open("/a", true), false);
            take(a, "s2");
            assert!(c.in_open(a) == taken);
            c.set_open(now, false);
            assert!(c.in_open(a) == InOpen::default(), "{what}");
        }
        // An answer that comes after another project was opened.
        c.set_open(open("/b", true), false);
        take(a, "s2");
        c.set_open(open("/a", true), false);
        assert!(c.in_open(a) == InOpen::default());
    }

    #[test]
    fn automatic_updates_leave_the_open_project_alone_and_are_tried_once() {
        let c = Checks::new();
        let update = |sig: &str| -> Due { ("/a".into(), "l_1".into(), Some(sig.into())) };
        let may = |sig: &str, host| c.may_update(Path::new("/a"), &[update(sig)], host);
        assert!(!may("s1", true), "nobody said what is open");
        c.set_open(open("/a", false), false);
        assert!(!may("s1", true));
        c.set_open(Open::default(), false);
        assert!(may("s1", true));
        assert!(!may("s1", true), "tried");
        assert!(may("s2", true), "changed since");
    }

    #[test]
    fn the_page_is_not_listened_to_once_the_host_tells_itself() {
        let c = Checks::new();
        assert!(c.set_open(open("/a", false), false));
        assert!(c.set_open(open("/b", false), true));
        assert!(!c.set_open(open("/a", false), false));
        assert!(c.is_open(Path::new("/b")));
    }

    #[tokio::test]
    async fn only_news_changes_the_version() {
        let c = Checks::new();
        c.show(|s| s.updates_available = 0);
        assert_eq!(c.status(None, MIN).await.version, 0);
        c.show(|s| s.updates_available = 2);
        let now = c.status(Some(0), MIN).await;
        assert_eq!((now.version, now.updates_available), (1, 2));
        let held = c.status(Some(1), Duration::from_millis(5)).await;
        assert_eq!(held.version, 1);
    }

    #[test]
    fn the_status_has_the_names_the_host_reads() {
        let c = Checks::new();
        c.show(|s| {
            s.per_project = vec![ProjectCount {
                path: "/a".into(),
                count: 1,
                changed: 2,
            }];
        });
        let json = serde_json::to_value(&*c.status.borrow()).unwrap();
        for name in [
            "updatesAvailable",
            "changed",
            "lastCheck",
            "nextCheck",
            "error",
            "idle",
        ] {
            assert!(json.get(name).is_some(), "{name}");
        }
        assert_eq!(json["perProject"][0]["path"], "/a");
    }

    #[test]
    fn a_part_that_was_left_alone_is_told() {
        let of = |skipped| {
            not_done(&crate::project::Updated {
                updated: 0,
                skipped,
                left: vec!["lid.stl: its name".into(), "pin.stl: its cut".into()],
                outcome: Updated::Done { warnings: vec![] },
                refused: vec![],
                cuts: vec![],
                refused_parts: vec![],
                project_state: None,
                warnings: vec![],
                last_step: None,
            })
        };
        assert_eq!(of(0), None);
        let told = of(2).unwrap();
        assert_eq!(
            told,
            "lid.stl: its name; pin.stl: its cut. Click Update there."
        );
    }

    #[test]
    fn what_an_automatic_update_left_out_is_told_until_the_project_is_opened() {
        let checks = Checks::new();
        checks.look_at(Path::new("/a.3mf"), "a", &[]);
        checks.look_at(Path::new("/b.3mf"), "b", &["a new body".into()]);
        checks.count(&LibraryView::default());
        let error = || checks.status.borrow().error.clone();
        assert_eq!(error().unwrap(), "b was updated. Look at it: a new body");
        for what in ["paint is lost", "a new body"] {
            checks.look_at(Path::new("/b.3mf"), "b", &[what.into()]);
        }
        checks.show_error();
        let both = "b was updated. Look at it: a new body; paint is lost";
        assert_eq!(error().unwrap(), both);
        for (path, told) in [("/a.3mf", true), ("/b.3mf", false)] {
            let path = Some(path.into());
            checks.set_open(
                Open {
                    path,
                    ..Open::default()
                },
                false,
            );
            checks.show_error();
            assert_eq!(error().is_some(), told);
        }
    }

    #[test]
    fn a_project_that_is_up_to_date_has_nothing_to_decide() {
        let checks = Checks::new();
        let text = "box: an update needs a decision".to_string();
        checks.state().not_updated.insert("/box.3mf".into(), text);
        checks.show_error();
        assert!(checks.status.borrow().error.is_some());
        checks.count(&LibraryView::default());
        assert_eq!(checks.status.borrow().error, None);
    }

    #[test]
    fn the_app_does_not_come_to_the_front_again_and_again() {
        let checks = Checks::new();
        let start = Instant::now();
        let fronts = [0, 1, 4, 5, 9, 30].map(|s| {
            checks.to_front(start + Duration::from_secs(s));
            checks.status.borrow().to_front
        });
        assert_eq!(fronts, [1, 1, 1, 2, 2, 3]);
    }
}
