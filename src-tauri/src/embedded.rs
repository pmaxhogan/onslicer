//! Running inside another program: `onslicer serve` has no window of its own
//! and serves its page to a tab of that program (the host). The contract is
//! `onslicer/bridge/protocol.json` in the host's repo.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Url;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::sync::{oneshot, watch};

use crate::bridge;
use crate::checks::Checks;
use crate::project;
use crate::receiver::{self, Pick, Received};
use crate::server::{self, Answer, Backend, CallError, Passed, Pending, WebCheck};
use crate::tool;
use crate::waf;

/// How long an export waits for the user to pass Onshape's check.
const WEB_CHECK_TIMEOUT: Duration = Duration::from_secs(300);
/// How long an unfinished pick holds up the next once its page is not heard of
/// any more; the page says every 20 s that it still shows it.
const PICK_TIMEOUT: Duration = Duration::from_secs(60);
/// The least time between two picks, doubled for each one in a row that came
/// to nothing. Any web page can send them, and each asks Onshape something.
const PICK_EVERY: Duration = Duration::from_secs(3);
const PICK_RARELY: Duration = Duration::from_secs(60);

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    port: u16,
    /// Its own sign-in too (`auth::separate_secrets`).
    pub data_dir: Option<PathBuf>,
}

pub const USAGE: &str = "\
usage: onslicer serve [--port <n>] [--data-dir <full path>]
         run inside another program: a token of 64 hex digits is the first
         line on stdin, the port is printed, and it ends when stdin does
       onslicer window
         the app in its own window
       onslicer --help | --version";

/// What the program was started for. A wrong call must never end in a window
/// that nobody asked for.
#[derive(Debug, PartialEq)]
pub enum Start {
    Serve(Options),
    Window,
    /// Print this and end.
    Print(String),
}

pub fn start_as(args: impl Iterator<Item = String>) -> Result<Start, String> {
    let args: Vec<String> = args.skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Start::Print(USAGE.into()));
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version"] => Ok(Start::Print(env!("CARGO_PKG_VERSION").into())),
        ["window"] => Ok(Start::Window),
        ["serve", ..] => options(args.into_iter().skip(1)).map(Start::Serve),
        [] => Err("nothing to do".into()),
        [other, ..] => Err(format!("unknown argument {other}")),
    }
}

/// The options after `serve`.
fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    while let Some(name) = args.next() {
        let value = args.next().ok_or(format!("{name} needs a value"))?;
        match name.as_str() {
            "--port" => options.port = value.parse().map_err(|_| "bad port")?,
            "--data-dir" => {
                let dir = PathBuf::from(value);
                if !dir.is_absolute() {
                    return Err("--data-dir must be a full path".into());
                }
                options.data_dir = Some(dir);
            }
            _ => return Err(format!("unknown option {name}")),
        }
    }
    Ok(options)
}

/// The first line the host writes: 32 random bytes in hex.
pub fn read_token(input: impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    input
        .take(200)
        .read_line(&mut line)
        .map_err(|e| format!("cannot read the token: {e}"))?;
    let token = line.trim();
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(token.into())
    } else {
        Err("the first line on stdin must be a token of 64 hex digits".into())
    }
}

/// An export that waits for a new token, and the one Onshape turned down.
struct Waiting {
    stale: Option<String>,
    answer: oneshot::Sender<Passed>,
}

/// Room for one pick at a time.
#[derive(Default)]
struct Slot {
    /// When the one that is open was last heard of.
    open: Option<Instant>,
    not_before: Option<Instant>,
    failed: u32,
    /// Whether the log already says that one was dropped.
    said: bool,
}

/// Managed state, only there in embedded mode.
pub struct Embedded {
    token: String,
    options: Options,
    pending: watch::Sender<Pending>,
    waiting: Mutex<Option<Waiting>>,
    pick: Mutex<Slot>,
}

/// Withdraws the question when the wait ends in any way.
struct Asking<'a>(&'a Embedded);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.set_waiting(None);
        self.0.show(|p| p.web_check = None);
    }
}

impl Embedded {
    pub fn new(options: Options, token: String) -> Self {
        Self {
            token,
            options,
            pending: watch::channel(Pending::default()).0,
            waiting: Mutex::default(),
            pick: Mutex::default(),
        }
    }

    fn show(&self, change: impl FnOnce(&mut Pending)) {
        self.pending.send_modify(|p| {
            change(p);
            p.version += 1;
        });
    }

    fn set_waiting(&self, waiting: Option<Waiting>) {
        *self.waiting.lock().unwrap_or_else(|e| e.into_inner()) = waiting;
    }

    /// Asks the user, through the page, to pass the check at `url`. One at a
    /// time (`Onshape::pass_waf` sees to that).
    pub async fn web_check(&self, url: &Url, stale: Option<&str>) -> Result<Passed, String> {
        let (answer, passed) = oneshot::channel();
        self.set_waiting(Some(Waiting {
            stale: stale.map(str::to_string),
            answer,
        }));
        let _asking = Asking(self);
        self.show(|p| {
            p.web_check = Some(WebCheck {
                url: url.to_string(),
                cookie: waf::TOKEN_COOKIE.into(),
            });
        });
        match tokio::time::timeout(WEB_CHECK_TIMEOUT, passed).await {
            Ok(Ok(passed)) => Ok(passed),
            Ok(Err(_)) => Err("Onshape's security check was not passed - try again".into()),
            Err(_) => Err("Onshape's security check is still open - try again".into()),
        }
    }

    pub fn web_check_passed(&self, passed: Passed) -> Result<(), String> {
        let cookie = &passed.cookie;
        let clean = !cookie.is_empty()
            && cookie.len() <= 4096
            && cookie.bytes().all(|b| b.is_ascii_graphic() && b != b';');
        if !clean {
            return Err("not a cookie value".into());
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        match waiting.take() {
            None => Err("no check is open".into()),
            Some(w) if w.stale.as_ref() == Some(cookie) => {
                *waiting = Some(w);
                Err("Onshape already turned this cookie down".into())
            }
            Some(w) => w
                .answer
                .send(passed)
                .map_err(|_| "no check is open".to_string()),
        }
    }

    /// Shows what the user pointed at in Onshape, one at a time.
    fn picked(&self, pick: Pick, now: Instant) -> Received {
        let mut slot = self.slot();
        let open = slot.open.is_some_and(|heard| now < heard + PICK_TIMEOUT);
        if open || slot.not_before.is_some_and(|t| now < t) {
            if !slot.said {
                eprintln!("dropped what the menu item sent: too soon after the one before");
            }
            slot.said = true;
            return if open {
                Received::Dropped
            } else {
                Received::TooSoon
            };
        }
        slot.open = Some(now);
        slot.not_before = Some(now + PICK_EVERY);
        slot.said = false;
        // Before the change, which ends the page's request.
        let page = self.pending.receiver_count() > 0;
        self.show(|p| p.picked = Some(pick));
        if page {
            Received::Shown
        } else {
            Received::Waits
        }
    }

    /// The page has it now; one that is loaded later must not show it again.
    pub fn take_picked(&self) {
        self.show(|p| p.picked = None);
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.pick.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The page still shows the pick it took.
    pub fn pick_open(&self, now: Instant) {
        if let Some(heard) = &mut self.slot().open {
            *heard = now;
        }
    }

    /// The page is done with the pick it took, or was loaded again without it.
    /// `failed`: before the user had anything to decide.
    pub fn pick_closed(&self, failed: bool, now: Instant) {
        let mut slot = self.slot();
        // One that no page took yet stays.
        if self.pending.borrow().picked.is_some() || slot.open.take().is_none() {
            return;
        }
        slot.failed = if failed { slot.failed + 1 } else { 0 };
        if failed {
            let pause = PICK_EVERY * 2_u32.pow(slot.failed.min(5));
            slot.not_before = Some(now + pause.min(PICK_RARELY));
        }
    }

    /// Whether Onshape's menu item reaches this app.
    fn menu_problem(&self, problem: Option<String>) {
        self.show(|p| p.menu_problem = problem);
    }

    fn tool_problem(&self, problem: Option<String>) {
        self.show(|p| p.tool_problem = problem);
    }

    /// The user does not want to do the check now.
    pub fn cancel_web_check(&self) {
        self.set_waiting(None);
    }
}

pub fn active(app: &AppHandle) -> bool {
    app.try_state::<Embedded>().is_some()
}

/// Another place for settings, caches and exports, if the host names one.
pub fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    app.try_state::<Embedded>()?.options.data_dir.clone()
}

struct Engine(AppHandle);

impl Backend for Engine {
    async fn call(&self, command: &str, args: Value) -> Result<Answer, CallError> {
        bridge::call(&self.0, command, args).await
    }

    fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
        let asset = self.0.asset_resolver().get(path.into())?;
        Some((asset.bytes().to_vec(), asset.mime_type().into()))
    }

    fn pending(&self) -> watch::Receiver<Pending> {
        self.0.state::<Embedded>().pending.subscribe()
    }

    fn web_check_passed(&self, passed: Passed) -> Result<(), String> {
        self.0.state::<Embedded>().web_check_passed(passed)
    }
}

/// Binds the port, tells the host, and serves until the host is gone.
pub fn start(app: &AppHandle) -> Result<(), String> {
    crate::onshape::check_stand_in()?;
    let state = app.state::<Embedded>();
    let bind = || {
        let listener = std::net::TcpListener::bind(("127.0.0.1", state.options.port))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok::<_, std::io::Error>((listener, port))
    };
    let (listener, port) = bind().map_err(|e| format!("cannot listen on 127.0.0.1: {e}"))?;
    let (engine, token) = (Engine(app.clone()), state.token.clone());
    tauri::async_runtime::spawn(async move {
        let served = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => server::serve(listener, &token, engine).await,
            Err(e) => Err(e),
        };
        eprintln!("server stopped: {served:?}");
        std::process::exit(1);
    });
    let ready = json!({
        "protocol": server::PROTOCOL,
        "port": port,
        "version": env!("CARGO_PKG_VERSION"),
        // Asked for in `server::health`.
        "proof": true,
        // The template and exports are below it, meshes beside their project.
        "dataDir": crate::data::app_data_dir(app)?,
    });
    let mut out = std::io::stdout();
    writeln!(out, "{ready}")
        .and_then(|()| out.flush())
        .map_err(|e| format!("cannot tell the host the port: {e}"))?;
    let picks = app.clone();
    let menu = app.clone();
    receiver::start(
        move |pick| {
            let now = Instant::now();
            let received = picks.state::<Embedded>().picked(pick, now);
            if matches!(received, Received::Shown | Received::Waits) {
                picks.state::<Checks>().to_front(now);
            }
            received
        },
        move |problem| menu.state::<Embedded>().menu_problem(problem),
    );
    let page = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(problem) = tool::problem(tool::Cli::find()).await {
            eprintln!("{problem}");
            page.state::<Embedded>().tool_problem(Some(problem));
        }
    });
    exit_with_host(app.clone());
    Ok(())
}

/// The host keeps our stdin open for as long as it runs, however it ends.
fn exit_with_host(app: AppHandle) {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        tool::end();
        // Meshes beside a project are put back. The host does not wait long.
        let idle = async { tokio::time::timeout(Duration::from_secs(1), project::idle()).await };
        let _ = tauri::async_runtime::block_on(idle);
        app.exit(0);
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Start, String> {
        start_as(line.split(' ').map(String::from))
    }

    fn embedded() -> Embedded {
        Embedded::new(Options::default(), String::new())
    }

    #[test]
    fn only_a_right_call_starts_something() {
        assert_eq!(parse("onslicer window"), Ok(Start::Window));
        assert_eq!(
            parse("onslicer serve"),
            Ok(Start::Serve(Options::default()))
        );
        let data_dir = Some(std::env::temp_dir());
        let full = format!(
            "onslicer serve --port 0 --data-dir {}",
            std::env::temp_dir().display()
        );
        let options = Options { port: 0, data_dir };
        assert_eq!(parse(&full), Ok(Start::Serve(options)));
        for bad in ["--port", "--port x", "--data-dir rel", "--else 1"] {
            assert!(parse(&format!("onslicer serve {bad}")).is_err(), "{bad}");
        }
        for bad in ["onslicer", "onslicer file.3mf", "onslicer window x"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_token_is_the_first_line() {
        let token = "ab".repeat(32);
        let read = |s: String| read_token(s.as_bytes());
        assert_eq!(read(format!("{token}\r\nmore")), Ok(token.clone()));
        assert!(read(String::new()).is_err());
        assert!(read("short\n".into()).is_err());
        assert!(read(format!("{token}00\n")).is_err());
    }

    #[test]
    fn a_pick_stays_until_the_page_takes_it() {
        let e = embedded();
        let link = "https://cad.onshape.com/documents/d1/w/w1/e/e1";
        let pick = receiver::read_link(link).unwrap();
        let now = Instant::now();
        assert_eq!(e.picked(pick.clone(), now), Received::Waits, "no page");
        let page = e.pending.subscribe();
        // A page that starts has nothing open, but did not take it yet.
        e.pick_closed(false, now);
        assert_eq!(page.borrow().picked, Some(pick.clone()));
        assert_eq!(e.picked(pick.clone(), now), Received::Dropped);
        e.take_picked();
        assert_eq!(page.borrow().picked, None);

        let other = receiver::read_link(&link.replace("e1", "e2")).unwrap();
        assert_eq!(e.picked(other.clone(), now), Received::Dropped, "on screen");
        assert_eq!(page.borrow().picked, None);
        // As long as the page says that it is open, however long that is.
        let soon = PICK_TIMEOUT - Duration::from_secs(1);
        e.pick_open(now + soon);
        assert_eq!(e.picked(other.clone(), now + 2 * soon), Received::Dropped);
        let late = now + soon + PICK_TIMEOUT;
        assert_eq!(e.picked(other, late), Received::Shown, "its page is lost");
        e.take_picked();
        e.pick_closed(false, late);
        assert_eq!(e.picked(pick, late + PICK_EVERY), Received::Shown);
    }

    #[test]
    fn a_page_that_sends_picks_all_the_time_gets_few_through() {
        let pick = receiver::read_link("https://cad.onshape.com/documents/d1/w/w1/e/e1").unwrap();
        let start = Instant::now();
        // Three a second for ten minutes, each closed at once.
        let count = |failed: bool| {
            let e = embedded();
            let _page = e.pending.subscribe();
            let times = (0..1800).map(|i| start + Duration::from_millis(333) * i);
            let shown = times.filter(|now| {
                let shown = e.picked(pick.clone(), *now) == Received::Shown;
                if shown {
                    e.take_picked();
                    e.pick_closed(failed, *now);
                }
                shown
            });
            shown.count()
        };
        assert!((180..=200).contains(&count(false)), "{}", count(false));
        assert!((10..=14).contains(&count(true)), "{}", count(true));
        // The user finished one after some that failed: no more waiting.
        let e = embedded();
        for failed in [true, true, false] {
            e.slot().not_before = None;
            e.picked(pick.clone(), start);
            e.take_picked();
            e.pick_closed(failed, start);
        }
        assert_eq!(e.picked(pick.clone(), start), Received::TooSoon);
        assert_eq!(e.picked(pick, start + PICK_EVERY), Received::Waits);
    }

    fn passed(cookie: &str) -> Passed {
        Passed {
            cookie: cookie.into(),
            user_agent: None,
        }
    }

    fn url() -> Url {
        Url::parse("https://cad.onshape.com/x").unwrap()
    }

    #[tokio::test]
    async fn a_check_is_shown_until_the_host_answers() {
        let e = embedded();
        let answer = async {
            tokio::task::yield_now().await;
            let shown = e.pending.borrow().web_check.clone().unwrap();
            assert_eq!(shown.cookie, "aws-waf-token");
            assert!(e.web_check_passed(passed("used")).is_err());
            assert!(e.web_check_passed(passed("a; b=c")).is_err());
            assert!(e.pending.borrow().web_check.is_some());
            e.web_check_passed(passed("fresh")).unwrap();
        };
        let url = url();
        let (got, ()) = tokio::join!(e.web_check(&url, Some("used")), answer);
        assert_eq!(got, Ok(passed("fresh")));
        assert_eq!(e.pending.borrow().web_check, None);
        assert!(e.web_check_passed(passed("late")).is_err());
    }

    #[tokio::test]
    async fn a_cancelled_or_dropped_check_leaves_nothing_behind() {
        let e = embedded();
        let url = url();
        let cancel = async {
            tokio::task::yield_now().await;
            e.cancel_web_check();
        };
        let (got, ()) = tokio::join!(e.web_check(&url, None), cancel);
        assert!(got.unwrap_err().contains("not passed"));
        assert_eq!(e.pending.borrow().web_check, None);
        let dropped = tokio::time::timeout(Duration::from_millis(20), e.web_check(&url, None));
        assert!(dropped.await.is_err());
        assert_eq!(e.pending.borrow().web_check, None);
    }
}
