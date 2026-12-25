//! The HTTP side of the embedded mode: the page, and the same commands the
//! page otherwise reaches through Tauri. Only on 127.0.0.1, but every web page
//! the user visits can send requests there too, so: a token on everything but
//! the static files, no foreign Origin, and only our own Host (a DNS name
//! pointed at 127.0.0.1 has another one).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use hmac::{Hmac, KeyInit, Mac};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};

use crate::receiver::Pick;

/// Of `onslicer/bridge/protocol.json` in the host's repo.
pub const PROTOCOL: u32 = 1;
const MAX_BODY: usize = 32 << 20;
const MAX_CONNECTIONS: usize = 200;
/// For the head of a request, not for its body or the answer.
const HEADER_TIMEOUT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });
/// How long a request for news is held. Below the usual 30 s and 60 s limits.
pub const HOLD: Duration = Duration::from_secs(25);
const CHALLENGE: &str = "x-onslicer-challenge";
const PAGE_POLICY: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' blob: data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

pub enum Answer {
    Json(String),
    Raw(Vec<u8>),
}

pub enum CallError {
    /// No such command, or arguments of the wrong shape.
    BadCall(String),
    /// The command's own message for the user.
    Failed(String),
}

/// What waits for the user. State rather than events, so that a page that is
/// loaded again misses nothing.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub version: u64,
    pub web_check: Option<WebCheck>,
    /// Pointed at in Onshape, until the page took it.
    pub picked: Option<Pick>,
    /// Why Onshape's menu item does not reach this app.
    pub menu_problem: Option<String>,
    /// See `tool::problem`.
    pub tool_problem: Option<String>,
}

/// Onshape wants to see a browser, and maybe a person (waf.rs).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct WebCheck {
    pub url: String,
    pub cookie: String,
}

pub trait Backend: Send + Sync + 'static {
    fn call(
        &self,
        command: &str,
        args: Value,
    ) -> impl Future<Output = Result<Answer, CallError>> + Send;
    /// A file of the page, and its type.
    fn asset(&self, path: &str) -> Option<(Vec<u8>, String)>;
    fn pending(&self) -> watch::Receiver<Pending>;
    fn web_check_passed(&self, passed: Passed) -> Result<(), String>;
}

struct Shared<B> {
    backend: B,
    token: [u8; 32],
    /// For [`proof`].
    key: Hmac<Sha256>,
    /// The only Host this server answers to.
    host: String,
}

type App<B> = State<Arc<Shared<B>>>;

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

fn header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

async fn own_requests_only<B: Backend>(
    State(app): App<B>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    if header(headers, header::HOST) != Some(&app.host) {
        return refuse(StatusCode::MISDIRECTED_REQUEST, "unknown host");
    }
    if headers.contains_key(header::ORIGIN)
        && header(headers, header::ORIGIN) != Some(&format!("http://{}", app.host))
    {
        return refuse(StatusCode::FORBIDDEN, "foreign origin");
    }
    next.run(request).await
}

fn has_token<B>(app: &Shared<B>, headers: &HeaderMap) -> bool {
    header(headers, header::AUTHORIZATION)
        .and_then(|v| v.strip_prefix("Bearer "))
        // Hashes, so that the time a comparison takes tells nothing.
        .is_some_and(|t| digest(t) == app.token)
}

/// That we know the token of `key`: 64 hex digits, for 64 of them.
fn proof(key: &Hmac<Sha256>, challenge: &str) -> Option<String> {
    let random = challenge.len() == 64 && challenge.bytes().all(|b| b.is_ascii_hexdigit());
    random.then(|| {
        let mut mac = key.clone();
        mac.update(b"onslicer-engine:");
        mac.update(challenge.as_bytes());
        let code = mac.finalize().into_bytes();
        code.iter().map(|b| format!("{b:02x}")).collect()
    })
}

async fn with_token<B: Backend>(State(app): App<B>, request: Request, next: Next) -> Response {
    if !has_token(&app, request.headers()) {
        return refuse(StatusCode::UNAUTHORIZED, "no valid token");
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Also for a host that has not given its token yet: it asks with a random
/// challenge, and only who knows the token can give the right proof.
async fn health<B: Backend>(State(app): App<B>, headers: HeaderMap) -> Response {
    let challenge = headers.get(CHALLENGE).and_then(|v| v.to_str().ok());
    let proof = challenge.and_then(|c| proof(&app.key, c));
    if proof.is_none() && !has_token(&app, &headers) {
        return refuse(StatusCode::UNAUTHORIZED, "no valid token");
    }
    let mut answer = json!({
        "ok": true,
        "protocol": PROTOCOL,
        "version": env!("CARGO_PKG_VERSION"),
    });
    if let Some(proof) = proof {
        answer["proof"] = proof.into();
    }
    let headers = [(header::CACHE_CONTROL, "no-store")];
    (headers, Json(answer)).into_response()
}

async fn call<B: Backend>(
    State(app): App<B>,
    Path(command): Path<String>,
    Json(args): Json<Value>,
) -> Response {
    run(app, command, args).await
}

/// For the host: how many updates there are, and when it was checked.
async fn host_status<B: Backend>(
    State(app): App<B>,
    Query(After { after }): Query<After>,
) -> Response {
    run(app, "get_check_status".into(), json!({ "after": after })).await
}

/// From the host: which project it has open.
async fn host_open_project<B: Backend>(State(app): App<B>, Json(open): Json<Value>) -> Response {
    run(app, "host_open_project".into(), json!({ "open": open })).await
}

async fn run<B: Backend>(app: Arc<Shared<B>>, command: String, args: Value) -> Response {
    // On its own task: a page that is closed or loaded again must not stop a
    // save halfway.
    let done = tokio::spawn(async move { app.backend.call(&command, args).await }).await;
    match done {
        Ok(Ok(Answer::Json(body))) => {
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }
        Ok(Ok(Answer::Raw(body))) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], body).into_response()
        }
        Ok(Err(CallError::BadCall(why))) => refuse(StatusCode::BAD_REQUEST, &why),
        Ok(Err(CallError::Failed(why))) => refuse(StatusCode::UNPROCESSABLE_ENTITY, &why),
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "onslicer failed inside"),
    }
}

#[derive(Deserialize)]
struct After {
    after: Option<u64>,
}

/// Answers when there is something newer than `after`, or after `HOLD`.
async fn pending<B: Backend>(State(app): App<B>, Query(After { after }): Query<After>) -> Response {
    let mut news = app.backend.pending();
    if let Some(after) = after {
        let newer = news.wait_for(|p| p.version > after);
        let _ = tokio::time::timeout(HOLD, newer).await;
    }
    let now = news.borrow().clone();
    Json(now).into_response()
}

/// The answer of a passed check, and the browser that passed it: the firewall
/// may tie the one to the other.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Passed {
    pub cookie: String,
    #[serde(default)]
    pub user_agent: Option<String>,
}

async fn web_check<B: Backend>(State(app): App<B>, Json(passed): Json<Passed>) -> Response {
    match app.backend.web_check_passed(passed) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(why) => refuse(StatusCode::CONFLICT, &why),
    }
}

async fn page<B: Backend>(State(app): App<B>, request: Request) -> Response {
    let path = match request.uri().path() {
        "/" => "/index.html",
        path => path,
    };
    // The page's files have plain names; nothing else is looked up.
    let plain = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        && !path.contains("..");
    let asset = plain.then(|| app.backend.asset(path)).flatten();
    let Some((bytes, kind)) = asset else {
        return refuse(StatusCode::NOT_FOUND, "no such file");
    };
    Response::builder()
        .header(header::CONTENT_TYPE, kind)
        .header(header::CONTENT_SECURITY_POLICY, PAGE_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Serves until the process ends.
pub async fn serve<B: Backend>(
    listener: TcpListener,
    token: &str,
    backend: B,
) -> std::io::Result<()> {
    let shared = Arc::new(Shared {
        backend,
        token: digest(token),
        key: Hmac::new_from_slice(token.as_bytes()).map_err(std::io::Error::other)?,
        host: listener.local_addr()?.to_string(),
    });
    let api = Router::new()
        .route("/pending", get(pending::<B>))
        .route("/call/{command}", post(call::<B>))
        .route("/host/web-check", post(web_check::<B>))
        .route("/host/status", get(host_status::<B>))
        .route("/host/open-project", post(host_open_project::<B>))
        .fallback(|| async { refuse(StatusCode::NOT_FOUND, "no such address") })
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(
            shared.clone(),
            with_token::<B>,
        ));
    let app = Router::new()
        .route("/api/health", get(health::<B>))
        .nest("/api", api)
        .fallback(get(page::<B>))
        .layer(middleware::from_fn_with_state(
            shared.clone(),
            own_requests_only::<B>,
        ))
        .with_state(shared);
    serve_app(listener, app, MAX_CONNECTIONS).await;
    Ok(())
}

/// Like `axum::serve`, for as long as the program runs, but nobody can keep
/// it busy with half a request. One request for each connection: a client
/// never sends one into a connection that is just being closed.
pub async fn serve_app(listener: TcpListener, app: Router, most: usize) {
    let places = Arc::new(Semaphore::new(most));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .keep_alive(false);
    while let Ok(place) = places.clone().acquire_owned().await {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(_) => {
                // Too many open files, say.
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let app = TowerToHyperService::new(app.clone());
        let connection = http.serve_connection(TokioIo::new(stream), app);
        tokio::spawn(async move {
            let _ = connection.await;
            drop(place);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use reqwest::{Client, RequestBuilder};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;

    struct Fake {
        pending: watch::Sender<Pending>,
        passed: Mutex<Vec<Passed>>,
        finished: Arc<Mutex<bool>>,
    }

    impl Backend for Arc<Fake> {
        async fn call(&self, command: &str, args: Value) -> Result<Answer, CallError> {
            match command {
                "echo" | "get_check_status" | "host_open_project" => {
                    Ok(Answer::Json(args.to_string()))
                }
                "picture" => Ok(Answer::Raw(vec![1, 2, 3])),
                "fails" => Err(CallError::Failed("the reason".into())),
                "slow" => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    *self.finished.lock().unwrap() = true;
                    Ok(Answer::Json("null".into()))
                }
                _ => Err(CallError::BadCall("unknown command".into())),
            }
        }

        fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
            assert!(!path.contains("..") && !path.contains('%'), "{path}");
            (path == "/index.html").then(|| (b"<html>".to_vec(), "text/html".into()))
        }

        fn pending(&self) -> watch::Receiver<Pending> {
            self.pending.subscribe()
        }

        fn web_check_passed(&self, passed: Passed) -> Result<(), String> {
            if passed.cookie == "old" {
                return Err("an old one".into());
            }
            self.passed.lock().unwrap().push(passed);
            Ok(())
        }
    }

    const TOKEN: &str = "0123";

    struct Running {
        fake: Arc<Fake>,
        base: String,
        client: Client,
    }

    async fn start() -> Running {
        let fake = Arc::new(Fake {
            pending: watch::channel(Pending::default()).0,
            passed: Mutex::default(),
            finished: Arc::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve(listener, TOKEN, fake.clone()));
        let client = crate::onshape::http_client();
        Running { fake, base, client }
    }

    impl Running {
        fn get(&self, path: &str) -> RequestBuilder {
            self.client.get(format!("{}{path}", self.base))
        }

        fn post(&self, path: &str, body: Value) -> RequestBuilder {
            let url = format!("{}{path}", self.base);
            self.client.post(url).bearer_auth(TOKEN).json(&body)
        }
    }

    async fn status(request: RequestBuilder) -> u16 {
        request.send().await.unwrap().status().as_u16()
    }

    #[tokio::test]
    async fn the_host_can_check_who_answers_before_it_gives_its_token() {
        // The same in the tests of the host.
        let key = Hmac::new_from_slice("a".repeat(64).as_bytes()).unwrap();
        assert_eq!(
            proof(&key, &"0".repeat(64)).unwrap(),
            "2539ae8a14bf0e20b297afe87d8270433dde47ab279dd9c3349d476b632d1f3d"
        );
        let r = start().await;
        let ask = |path: &str, challenge: &str| r.get(path).header(CHALLENGE, challenge);
        let challenge = "0f".repeat(32);
        let answer = ask("/api/health", &challenge).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        let answer: Value = answer.json().await.unwrap();
        let key = Hmac::new_from_slice(TOKEN.as_bytes()).unwrap();
        assert_eq!(answer["proof"], proof(&key, &challenge).unwrap());
        assert_eq!(answer["ok"], true);
        for wrong in ["", "0f", &"0g".repeat(32), &"0f".repeat(33)] {
            assert_eq!(status(ask("/api/health", wrong)).await, 401, "{wrong}");
        }
        // It opens nothing else.
        assert_eq!(status(ask("/api/pending", &challenge)).await, 401);
    }

    #[tokio::test]
    async fn the_host_has_its_own_addresses_for_status_and_open_project() {
        let r = start().await;
        assert_eq!(status(r.get("/api/host/status")).await, 401);
        let status = r.get("/api/host/status?after=3").bearer_auth(TOKEN);
        let body: Value = status.send().await.unwrap().json().await.unwrap();
        assert_eq!(body, json!({ "after": 3 }));
        let open = json!({ "path": "/a.3mf", "dirty": true });
        let sent = r.post("/api/host/open-project", open.clone());
        let body: Value = sent.send().await.unwrap().json().await.unwrap();
        assert_eq!(body, json!({ "open": open }));
    }

    #[tokio::test]
    async fn the_page_needs_no_token_and_everything_else_does() {
        let s = start().await;
        let page = s.get("/?embedded=1").send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.headers().contains_key("content-security-policy"));
        assert_eq!(page.text().await.unwrap(), "<html>");
        assert_eq!(status(s.get("/missing.js")).await, 404);
        assert_eq!(status(s.get("/%2e%2e/%2e%2e/etc/passwd")).await, 404);

        for path in ["/api/health", "/api/pending", "/api/nothing"] {
            assert_eq!(status(s.get(path)).await, 401, "{path}");
            assert_eq!(status(s.get(path).bearer_auth("wrong")).await, 401);
        }
        let call = s.client.post(format!("{}/api/call/echo", s.base));
        assert_eq!(status(call.json(&json!({}))).await, 401);
        assert_eq!(status(s.get("/api/health").bearer_auth(TOKEN)).await, 200);
        assert_eq!(status(s.get("/api/nothing").bearer_auth(TOKEN)).await, 404);
    }

    #[tokio::test]
    async fn other_sites_are_refused_even_with_the_token() {
        let s = start().await;
        let health = || s.get("/api/health").bearer_auth(TOKEN);
        assert_eq!(status(health().header("origin", &s.base)).await, 200);
        for origin in ["https://example.com", "null", "http://127.0.0.1:1"] {
            assert_eq!(status(health().header("origin", origin)).await, 403);
        }
        // DNS rebinding: another name for this address.
        assert_eq!(status(health().header("host", "example.com")).await, 421);
        assert_eq!(status(s.get("/").header("host", "example.com")).await, 421);
    }

    #[tokio::test]
    async fn half_a_request_does_not_keep_others_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/", get(|| async { "hello" }));
        tokio::spawn(serve_app(listener, app, 4));
        let mut slow = vec![];
        for _ in 0..12 {
            let mut half = TcpStream::connect(addr).await.unwrap();
            half.write_all(b"GET / HTTP/1.1\r\nHost: x").await.unwrap();
            slow.push(half);
        }
        let get = crate::onshape::http_client().get(format!("http://{addr}/"));
        let mut get = Box::pin(get.send());
        let soon = tokio::time::timeout(Duration::from_millis(100), &mut get).await;
        assert!(soon.is_err(), "only so many at once");
        let answer = tokio::time::timeout(Duration::from_secs(5), get).await;
        assert_eq!(answer.unwrap().unwrap().text().await.unwrap(), "hello");
        let mut rest = vec![];
        let end = slow[0].read_to_end(&mut rest);
        let ended = tokio::time::timeout(Duration::from_secs(5), end).await;
        assert!(ended.is_ok(), "it is closed");
    }

    #[tokio::test]
    async fn commands_answer_like_through_tauri() {
        let s = start().await;
        let echo = s.post("/api/call/echo", json!({ "a": 1 })).send().await;
        assert_eq!(
            echo.unwrap().json::<Value>().await.unwrap(),
            json!({ "a": 1 })
        );
        let raw = s.post("/api/call/picture", json!({})).send().await.unwrap();
        assert_eq!(raw.headers()["content-type"], "application/octet-stream");
        assert_eq!(raw.bytes().await.unwrap().as_ref(), [1, 2, 3]);
        let failed = s.post("/api/call/fails", json!({})).send().await.unwrap();
        assert_eq!(failed.status(), 422);
        assert_eq!(
            failed.json::<Value>().await.unwrap(),
            json!({ "error": "the reason" })
        );
        assert_eq!(status(s.post("/api/call/none", json!({}))).await, 400);
    }

    #[tokio::test]
    async fn a_closed_page_does_not_stop_a_command() {
        let s = start().await;
        let slow = s.post("/api/call/slow", json!({}));
        let cut = slow.timeout(Duration::from_millis(80)).send().await;
        assert!(cut.is_err());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(*s.fake.finished.lock().unwrap());
    }

    #[tokio::test]
    async fn news_arrive_when_they_happen() {
        let s = start().await;
        let ask = |after: &str| s.get(&format!("/api/pending{after}")).bearer_auth(TOKEN);
        let first: Value = ask("").send().await.unwrap().json().await.unwrap();
        assert_eq!(
            first,
            json!({ "version": 0, "webCheck": null, "picked": null, "menuProblem": null,
                "toolProblem": null })
        );
        let waiting = tokio::spawn(ask("?after=0").send());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        s.fake.pending.send_modify(|p| {
            p.version = 1;
            p.web_check = Some(WebCheck {
                url: "https://x".into(),
                cookie: "c".into(),
            });
        });
        let news: Value = waiting.await.unwrap().unwrap().json().await.unwrap();
        assert_eq!(news["webCheck"]["url"], "https://x");
        // A page loaded later sees it too.
        let again: Value = ask("").send().await.unwrap().json().await.unwrap();
        assert_eq!(again, news);
    }

    #[tokio::test]
    async fn the_host_hands_over_the_passed_check() {
        let s = start().await;
        let send = |body| s.post("/api/host/web-check", body);
        assert_eq!(status(send(json!({ "cookie": "a" }))).await, 200);
        let with_agent = json!({ "cookie": "b", "userAgent": "Browser/1" });
        assert_eq!(status(send(with_agent)).await, 200);
        assert_eq!(status(send(json!({ "cookie": "old" }))).await, 409);
        let passed = s.fake.passed.lock().unwrap();
        assert_eq!(passed[0].user_agent, None);
        assert_eq!(passed[1].user_agent.as_deref(), Some("Browser/1"));
    }
}
