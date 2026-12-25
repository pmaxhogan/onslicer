//! Running inside another program: `onslicer serve` has no window of its own
//! and serves its page to a tab of that program (the host). The contract is
//! `onslicer/bridge/protocol.json` in the host's repo.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Url;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::sync::{oneshot, watch};

use crate::bridge;
use crate::server::{self, Answer, Backend, CallError, Passed, Pending, WebCheck};
use crate::waf;

/// How long an export waits for the user to pass Onshape's check.
const WEB_CHECK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    port: u16,
    /// Its own sign-in too (`auth::separate_secrets`).
    pub data_dir: Option<PathBuf>,
}

/// None: started as a normal app.
pub fn options(args: impl Iterator<Item = String>) -> Result<Option<Options>, String> {
    let mut args = args.skip(1);
    if args.next().as_deref() != Some("serve") {
        return Ok(None);
    }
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
    Ok(Some(options))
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

/// Managed state, only there in embedded mode.
pub struct Embedded {
    token: String,
    options: Options,
    pending: watch::Sender<Pending>,
    waiting: Mutex<Option<Waiting>>,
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
    });
    let mut out = std::io::stdout();
    writeln!(out, "{ready}")
        .and_then(|()| out.flush())
        .map_err(|e| format!("cannot tell the host the port: {e}"))?;
    exit_with_host(app.clone());
    Ok(())
}

/// The host keeps our stdin open for as long as it runs, however it ends.
fn exit_with_host(app: AppHandle) {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        app.exit(0);
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Option<Options>, String> {
        options(line.split(' ').map(String::from))
    }

    fn embedded() -> Embedded {
        Embedded::new(Options::default(), String::new())
    }

    #[test]
    fn only_serve_starts_the_embedded_mode() {
        assert_eq!(parse("onslicer"), Ok(None));
        assert_eq!(parse("onslicer file.3mf"), Ok(None));
        assert_eq!(parse("onslicer serve"), Ok(Some(Options::default())));
        let dir = std::env::temp_dir();
        let full = parse(&format!(
            "onslicer serve --port 0 --data-dir {}",
            dir.display()
        ));
        assert_eq!(full.unwrap().unwrap().data_dir, Some(dir));
        for bad in ["--port", "--port x", "--data-dir rel", "--else 1"] {
            assert!(parse(&format!("onslicer serve {bad}")).is_err(), "{bad}");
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
