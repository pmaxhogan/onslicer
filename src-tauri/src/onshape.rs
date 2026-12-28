//! The Onshape REST client: one shared reqwest client with redirects
//! disabled, manual redirect following that keeps auth only on onshape.com,
//! and the API call counter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, COOKIE, LOCATION, RETRY_AFTER, USER_AGENT,
};
use reqwest::{redirect, Method, Response, StatusCode, Url};
use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_store::Store;

use crate::auth::{self, Auth, AuthMode, Tries};
use crate::checks;
use crate::data;
use crate::embedded::Embedded;
use crate::model::CallStats;
use crate::quota::{self, CallLog, KeyUsage, RequestLog};
use crate::settings;
use crate::waf;

pub const BASE: &str = "https://cad.onshape.com";
pub const JSON_ACCEPT: &str = "application/json;charset=UTF-8;qs=0.09";
/// Accept header of the downloads that can be big (STL, blobs).
pub const ANY: &str = "*/*";
const MAX_HOPS: usize = 5;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest silence, whether before the answer starts or in the middle of
/// it. Generous, because Onshape builds an STL before it sends the first
/// byte. A total limit would cut off big downloads.
const READ_TIMEOUT: Duration = Duration::from_secs(180);
/// Total time of a request that only moves a little data (JSON, thumbnails,
/// signing in).
pub const SMALL_TIMEOUT: Duration = Duration::from_secs(60);

/// A 429 that asks for at most this is waited out once, in the request.
const SHORT_WAIT: Duration = Duration::from_secs(10);
/// Worth a line in the log. 500 was seen at the start.
const FEW_LEFT: u32 = 100;
/// How long background work pauses after a 429 without a Retry-After.
const DEFAULT_PAUSE: Duration = Duration::from_secs(60);
/// The shortest and the longest pause, whatever Retry-After says.
const MIN_PAUSE: Duration = Duration::from_secs(5);
const MAX_PAUSE: Duration = Duration::from_secs(3600);

/// The shared HTTP client. Redirects are followed by hand in [`Onshape::get`].
pub fn http_client() -> reqwest::Client {
    // reqwest is built without a bundled crypto provider (same as the updater
    // plugin); ring is the process default. Err only means one is installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .user_agent(concat!("onslicer/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build the HTTP client")
}

const STAND_IN: &str = "ONSLICER_FAKE_ONSHAPE";

/// So that nobody who asks for the made-up one reaches the real one.
pub fn check_stand_in() -> Result<(), String> {
    if std::env::var_os(STAND_IN).is_some() && stand_in().is_none() {
        return Err(format!(
            "{STAND_IN} needs a debug build and http://127.0.0.1:<port>"
        ));
    }
    Ok(())
}

/// A made-up Onshape on this computer, to see what is asked and how often.
/// Never in a release build: the sign-in goes there.
pub fn stand_in() -> Option<&'static str> {
    static URL: LazyLock<Option<String>> = LazyLock::new(|| {
        let url = std::env::var(STAND_IN).ok()?;
        (cfg!(debug_assertions) && url.starts_with("http://127.0.0.1:")).then_some(url)
    });
    URL.as_deref()
}

/// `path` resolved against the Onshape base URL; absolute URLs pass through.
pub fn api_url(path: &str) -> Result<Url, String> {
    Url::parse(stand_in().unwrap_or(BASE))
        .and_then(|base| base.join(path))
        .map_err(|e| format!("bad Onshape URL {path}: {e}"))
}

/// The seconds a Retry-After header asks for. Its date form is not used by
/// Onshape and counts as absent.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let secs = headers.get(RETRY_AFTER)?.to_str().ok()?.trim().parse();
    secs.ok().map(Duration::from_secs)
}

/// Requests left before Onshape answers 429.
fn remaining(headers: &HeaderMap) -> Option<u32> {
    let left = headers.get("x-rate-limit-remaining")?.to_str().ok()?;
    left.trim().parse().ok()
}

fn too_many(wait: Duration) -> String {
    format!(
        "Onshape is getting too many requests (429) - try again in {}",
        human(wait)
    )
}

/// "45 s", "12 min", rounded up.
fn human(d: Duration) -> String {
    let secs = d.as_secs_f64().ceil() as u64;
    if secs < 120 {
        format!("{secs} s")
    } else {
        format!("{} min", secs.div_ceil(60))
    }
}

/// How many times one request may go through the WAF check. Two, because
/// the first token picked up can be a stale one left in the webview.
const WAF_TRIES: usize = 2;

/// `headers` with `name=value` added to its Cookie header.
fn add_cookie(headers: &mut HeaderMap, name: &str, value: &str) -> Result<(), String> {
    let pair = format!("{name}={value}");
    let cookie = match headers.get(COOKIE).and_then(|v| v.to_str().ok()) {
        Some(c) if !c.is_empty() => format!("{c}; {pair}"),
        _ => pair,
    };
    let value = HeaderValue::from_str(&cookie)
        .map_err(|_| "the Onshape security token is not a valid cookie".to_string())?;
    headers.insert(COOKIE, value);
    Ok(())
}

/// One of Onshape's own that gets no sign-in. Asked without, it would only say
/// that the user is not signed in.
fn unknown_server(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    (host.ends_with(".onshape.com") && !is_onshape(url)).then_some(host)
}

/// Auth is only ever sent to Onshape itself over https: to `BASE`, and to the
/// servers it sends exports to, such as `cad-usw2`.
pub fn is_onshape(url: &Url) -> bool {
    if let Some(base) = stand_in() {
        return url.as_str().starts_with(base);
    }
    let name = url.host_str().and_then(|h| h.strip_suffix(".onshape.com"));
    url.scheme() == "https"
        && url.port().is_none()
        && name.is_some_and(|n| n == "cad" || n.starts_with("cad-") && !n.contains('.'))
}

/// An error with its source chain, which is where reqwest keeps the cause.
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

fn call_log(store: &Store<Wry>) -> CallLog {
    store
        .get(settings::API_KEY_CALLS)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn request_log(store: &Store<Wry>) -> RequestLog {
    store
        .get(settings::REQUESTS)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// Managed state.
pub struct Onshape {
    client: reqwest::Client,
    session_calls: AtomicU64,
    /// Serializes read-modify-write of the persisted counter, so parallel
    /// requests (thumbnails) don't lose increments.
    count_lock: Mutex<()>,
    /// The token from the last passed Onshape WAF check (see waf.rs).
    waf_token: Mutex<Option<String>>,
    /// The browser that passed it, when it was not our own webview.
    waf_agent: Mutex<Option<String>>,
    /// One WAF check at a time: parallel requests that all get challenged
    /// share the first one's answer.
    waf_lock: AsyncMutex<()>,
    /// Set by a 429: background work leaves Onshape alone until then.
    paused_until: Mutex<Option<Instant>>,
    /// How often Onshape asked for a pause.
    pauses: AtomicU64,
    /// The text for the last answer, when it was a 402.
    used_up: Mutex<Option<&'static str>>,
    /// Pictures with API keys are asked for one after another.
    pub picture_turns: AsyncMutex<()>,
}

impl Onshape {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            session_calls: AtomicU64::new(0),
            count_lock: Mutex::new(()),
            waf_token: Mutex::new(None),
            waf_agent: Mutex::new(None),
            waf_lock: AsyncMutex::new(()),
            paused_until: Mutex::new(None),
            pauses: AtomicU64::new(0),
            used_up: Mutex::new(None),
            picture_turns: AsyncMutex::new(()),
        }
    }

    /// Why Onshape refuses every request, when the account has none left.
    pub fn used_up(&self) -> Option<&'static str> {
        *self.used_up.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Why no picture is asked for now: after a 402 until another call succeeds, after
    /// a 429 until the pause is over.
    pub fn no_pictures(&self) -> Option<String> {
        let used_up = self.used_up().map(String::from);
        used_up.or_else(|| self.paused().map(too_many))
    }

    /// What an answer of Onshape says about the calls that are left. `metered`: it was
    /// asked with API keys.
    fn note_status(&self, status: StatusCode, metered: bool) -> Result<(), String> {
        if status == StatusCode::PAYMENT_REQUIRED {
            let why = if metered {
                "Onshape says this account's yearly API call limit is used up (402). \
                 Signing in without API keys (Settings) is not limited"
            } else {
                "Onshape says this account has no API calls left (402)"
            };
            self.set_used_up(Some(why));
            return Err(why.into());
        }
        if status.as_u16() < 400 {
            self.set_used_up(None);
        }
        Ok(())
    }

    fn set_used_up(&self, why: Option<&'static str>) {
        *self.used_up.lock().unwrap_or_else(|e| e.into_inner()) = why;
    }

    /// The sign-in was changed: what Onshape said about the one before is over.
    pub fn start_over(&self) {
        self.set_used_up(None);
    }

    /// How long the pause is that Onshape gets when it asks for `wait`: never less than
    /// is left of the one before.
    fn pause(&self, wait: Duration) -> Duration {
        self.pauses.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let mut paused = self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
        let until = (*paused).max(Some(now + wait.clamp(MIN_PAUSE, MAX_PAUSE)));
        *paused = until;
        until.map_or(MIN_PAUSE, |until| until - now)
    }

    /// Tells whether Onshape asked for one meanwhile. When it ends does not: that stays
    /// the same when the one before is longer.
    pub fn pauses(&self) -> u64 {
        self.pauses.load(Ordering::Relaxed)
    }

    /// Onshape takes requests again.
    pub fn end_pause(&self) {
        *self.paused_until.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// What is left of the pause Onshape asked for. Only background work
    /// (change checks, auto-save) has to respect it: something the user asked
    /// for is worth a try, and gets Onshape's own answer.
    pub fn paused(&self) -> Option<Duration> {
        self.paused_until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    }

    fn waf_token(&self) -> Option<String> {
        self.waf_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_waf_token(&self, token: String) {
        *self.waf_token.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
    }

    /// Passes the WAF check for `url`, unless another request already did
    /// since `used` (the token this request was sent with) was turned down.
    async fn pass_waf(
        &self,
        app: &AppHandle,
        url: &Url,
        action: &str,
        used: Option<&str>,
    ) -> Result<(), String> {
        if checks::in_background() && self.waf_token().as_deref() == used {
            // Nobody may be there for minutes.
            return Err(
                "Onshape wants to check your browser first. Click Refresh to do that.".into(),
            );
        }
        let _guard = self.waf_lock.lock().await;
        let current = self.waf_token();
        if current.is_some() && current.as_deref() != used {
            return Ok(());
        }
        // Inside a host the check belongs in the host's own tab: a window
        // from a hidden process is easily missed.
        let token = match app.try_state::<Embedded>() {
            Some(e) => {
                let passed = e.web_check(&waf::probe_url(url)?, used).await?;
                *self.waf_agent.lock().unwrap_or_else(|e| e.into_inner()) = passed.user_agent;
                passed.cookie
            }
            None => waf::solve(app, url, action == "captcha", used, false).await?,
        };
        self.set_waf_token(token);
        Ok(())
    }

    /// GET `start`. Onshape redirects some endpoints (e.g. STL export) to a
    /// sibling cad-*.onshape.com host; an automatic redirect would drop the auth
    /// headers on that cross-origin hop, so redirects are followed here (at
    /// most 5) and auth is re-attached while the URL stays on those.
    /// On a 401/403 from Onshape, auth gets one chance to refresh its
    /// credentials, after which the request starts over once.
    pub async fn get(&self, app: &AppHandle, start: Url, accept: &str) -> Result<Response, String> {
        self.send(app, Method::GET, start, accept, None).await
    }

    /// POST a JSON body, with the same auth handling as [`Onshape::get`]. A
    /// redirect is returned as is rather than followed.
    pub(crate) async fn post_json(
        &self,
        app: &AppHandle,
        url: Url,
        body: &serde_json::Value,
    ) -> Result<Response, String> {
        self.send(app, Method::POST, url, JSON_ACCEPT, Some(body))
            .await
    }

    async fn send(
        &self,
        app: &AppHandle,
        method: Method,
        start: Url,
        accept: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<Response, String> {
        if data::made_up() {
            return Err("nothing is asked for with made-up documents".into());
        }
        let auth = app.state::<Auth>();
        let mut url = start.clone();
        let mut hops = 0;
        let mut auth_tries = Tries::default();
        let mut waf_tries = 0;
        let mut waited = false;
        while hops < MAX_HOPS {
            let onshape = is_onshape(&url);
            let mut req = self
                .client
                .request(method.clone(), url.clone())
                .header(ACCEPT, accept);
            if let Some(body) = body {
                req = req.json(body);
            }
            if accept != ANY {
                req = req.timeout(SMALL_TIMEOUT);
            }
            // Whether this request counts toward the plan's yearly limit.
            let mut metered = false;
            let mut session = None;
            let waf_token = if onshape { self.waf_token() } else { None };
            if onshape {
                let (mut headers, sent) = auth.headers_for(app, &url).await?;
                session = sent;
                metered = headers.contains_key(AUTHORIZATION);
                if let Some(t) = &waf_token {
                    add_cookie(&mut headers, waf::TOKEN_COOKIE, t)?;
                    let agent = self.waf_agent.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(a) = agent.as_deref().and_then(|a| a.parse().ok()) {
                        headers.insert(USER_AGENT, a);
                    }
                }
                req = req.headers(headers);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("request failed: {}", error_chain(&e)))?;
            let status = res.status();
            if onshape {
                self.count_request(app);
            }
            if let Some(left) = remaining(res.headers()).filter(|l| onshape && *l < FEW_LEFT) {
                eprintln!("Onshape takes {left} more requests for now");
            }
            if let Some(action) = waf::action(&res) {
                if !onshape {
                    return Err(format!("{url} wants a browser security check ({action})"));
                }
                if waf_tries >= WAF_TRIES {
                    return Err(format!(
                        "Onshape's firewall still wants a security check ({action}) after \
                         passing one - try again in a few minutes"
                    ));
                }
                waf_tries += 1;
                self.pass_waf(app, &url, &action, waf_token.as_deref())
                    .await?;
                url = start.clone();
                hops = 0;
                continue;
            }
            if onshape && status == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(res.headers());
                if let Some(wait) = wait.filter(|w| !waited && *w <= SHORT_WAIT) {
                    waited = true;
                    tokio::time::sleep(wait.max(Duration::from_secs(1))).await;
                    url = start.clone();
                    hops = 0;
                    continue;
                }
                return Err(too_many(self.pause(wait.unwrap_or(DEFAULT_PAUSE))));
            }
            if onshape {
                if status == StatusCode::PAYMENT_REQUIRED && metered {
                    self.note_limit_hit(app);
                }
                self.note_status(status, metered)?;
            }
            if onshape && status.as_u16() < 400 {
                self.count_call(app, metered);
                auth.note_response_cookies(res.headers(), session.as_ref());
                if let Some(t) = waf::token_from_response(res.headers()) {
                    self.set_waf_token(t);
                }
            }
            if onshape
                && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
                && auth
                    .handle_auth_failure(app, status, session.as_ref(), &mut auth_tries)
                    .await?
            {
                url = start.clone();
                hops = 0;
                continue;
            }
            if status.is_redirection() && method == Method::GET {
                let loc = res
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| format!("redirect without location ({})", status.as_u16()))?;
                url = url
                    .join(loc)
                    .map_err(|e| format!("bad redirect location {loc}: {e}"))?;
                if let Some(host) = unknown_server(&url) {
                    return Err(format!(
                        "Onshape sent the request on to {host}, which this version does not know"
                    ));
                }
                hops += 1;
                continue;
            }
            return Ok(res);
        }
        Err(format!("too many redirects: {start}"))
    }

    /// Every request, whatever came back, for the settings dialog.
    pub fn count_request(&self, app: &AppHandle) {
        let _guard = self.count_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(store) = settings::store(app) else {
            return;
        };
        let mut log = request_log(&store);
        log.add(checks::is_check(), SystemTime::now());
        if let Ok(v) = serde_json::to_value(&log) {
            store.set(settings::REQUESTS, v);
        }
    }

    /// Our own count of the answers Onshape counts (2xx and 3xx), to show
    /// roughly where the yearly limit stands. Onshape's count at
    /// https://cad.onshape.com/user/developer is authoritative.
    fn count_call(&self, app: &AppHandle, metered: bool) {
        self.session_calls.fetch_add(1, Ordering::Relaxed);
        let _guard = self.count_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(store) = settings::store(app) else {
            return;
        };
        let total = store
            .get(settings::API_CALLS_TOTAL)
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        store.set(settings::API_CALLS_TOTAL, total + 1);
        let has_since = store
            .get(settings::API_CALLS_SINCE)
            .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()));
        if !has_since {
            store.set(settings::API_CALLS_SINCE, settings::now_iso());
        }
        if metered {
            let mut log = call_log(&store);
            log.add(SystemTime::now());
            if let Ok(v) = serde_json::to_value(&log) {
                store.set(settings::API_KEY_CALLS, v);
            }
            store.delete(settings::API_LIMIT_HIT_ON);
        }
    }

    /// Onshape refused a key call with 402. That goes over our own count and
    /// holds until a key call gets through, or the day ends.
    fn note_limit_hit(&self, app: &AppHandle) {
        let _guard = self.count_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(store) = settings::store(app) {
            store.set(settings::API_LIMIT_HIT_ON, quota::day(SystemTime::now()));
        }
    }

    fn key_usage(&self, app: &AppHandle) -> KeyUsage {
        let store = settings::store(app).ok();
        let log = store.as_deref().map(call_log).unwrap_or_default();
        let get = |key: &str| store.as_ref().and_then(|s| s.get(key));
        let limit = get(settings::API_CALL_LIMIT)
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .unwrap_or(quota::DEFAULT_LIMIT);
        let hit_on = get(settings::API_LIMIT_HIT_ON);
        let hit_on = hit_on.as_ref().and_then(|v| v.as_str());
        log.usage(limit, hit_on, SystemTime::now())
    }

    /// Fails when background work (change checks, auto-save) has to leave the
    /// remaining API calls to what the user asks for. Never with a signed-in
    /// session, whose calls Onshape does not count.
    pub fn background_allowed(&self, app: &AppHandle) -> Result<(), String> {
        if auth::mode(app)? != AuthMode::ApiKey {
            return Ok(());
        }
        let _guard = self.count_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.key_usage(app)
            .background_block(SystemTime::now())
            .map_or(Ok(()), Err)
    }

    pub fn call_stats(&self, app: &AppHandle) -> CallStats {
        let _guard = self.count_lock.lock().unwrap_or_else(|e| e.into_inner());
        let store = settings::store(app).ok();
        let get = |key: &str| store.as_ref().and_then(|s| s.get(key));
        CallStats {
            session: self.session_calls.load(Ordering::Relaxed),
            total: get(settings::API_CALLS_TOTAL)
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            since: get(settings::API_CALLS_SINCE).and_then(|v| v.as_str().map(String::from)),
            keys: self.key_usage(app),
            requests: store.as_deref().map(request_log).unwrap_or_default(),
            used_up: self.used_up(),
            paused_secs: self.paused().map(|p| p.as_secs_f64().ceil() as u64),
        }
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn session_calls(&self) -> u64 {
        self.session_calls.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_only_goes_to_onshape_over_https() {
        assert!(is_onshape(&api_url("/api/v6/documents").unwrap()));
        assert!(is_onshape(
            &Url::parse("https://cad-usw2.onshape.com:443/x").unwrap()
        ));
        for other in [
            "https://cad.onshape.com:8443/x",
            "https://forum.onshape.com/x",
            "https://cad-usw2.evil.onshape.com/x",
            "https://cad-usw2.onshape.com.evil.io/x",
        ] {
            let url = Url::parse(other).unwrap();
            assert!(!is_onshape(&url), "{other}");
            assert_eq!(unknown_server(&url).is_some(), !other.contains(".io/"));
        }
        for known in ["https://cad-usw2.onshape.com/x", "https://s3.example.com/x"] {
            assert_eq!(unknown_server(&Url::parse(known).unwrap()), None);
        }
        assert!(!is_onshape(
            &Url::parse("http://cad.onshape.com/x").unwrap()
        ));
        assert!(!is_onshape(
            &Url::parse("https://onshape.com.evil.io/x").unwrap()
        ));
        assert!(!is_onshape(
            &Url::parse("https://evilonshape.com/x").unwrap()
        ));
    }

    #[test]
    fn retry_after_reads_seconds_only() {
        let with = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(RETRY_AFTER, HeaderValue::from_static(v));
            retry_after(&h)
        };
        assert_eq!(with("7"), Some(Duration::from_secs(7)));
        assert_eq!(with("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }

    #[test]
    fn a_pause_ends_by_itself_and_is_capped() {
        let o = Onshape::new(http_client());
        assert_eq!(o.paused(), None);
        o.pause(Duration::from_secs(1_000_000));
        let left = o.paused().unwrap();
        assert!(left <= MAX_PAUSE && left > MAX_PAUSE - Duration::from_secs(5));
        // "0" is one too, else every picture is asked for at once again.
        // But it does not end a longer one that another answer asked for.
        assert_eq!(o.pauses(), 1);
        assert!(o.pause(Duration::ZERO) > MAX_PAUSE - Duration::from_secs(5));
        // Whoever looks whether there was one meanwhile sees it.
        assert_eq!(o.pauses(), 2);
        assert!(o.paused().unwrap() > MAX_PAUSE - Duration::from_secs(5));
        o.end_pause();
        assert_eq!(o.pause(Duration::ZERO), MIN_PAUSE);
        let left = o.paused().unwrap();
        assert!(left <= MIN_PAUSE && left > MIN_PAUSE - Duration::from_secs(1));
        o.end_pause();
        assert_eq!(o.paused(), None);
    }

    #[test]
    fn after_a_402_there_are_no_pictures_until_a_call_succeeds() {
        for (metered, says) in [
            (true, "yearly API call limit"),
            (false, "no API calls left"),
        ] {
            let o = Onshape::new(http_client());
            let after = |code: u16| {
                let said = o.note_status(StatusCode::from_u16(code).unwrap(), metered);
                (said.is_ok(), o.no_pictures())
            };
            assert_eq!(after(200), (true, None));
            let said = o.note_status(StatusCode::PAYMENT_REQUIRED, metered);
            let why = said.unwrap_err();
            assert!(why.contains(says) && why.contains("(402)"), "{why}");
            assert_eq!(o.used_up(), Some(why.as_str()));
            // An answer that is no success says nothing about it.
            for code in [401, 403, 404, 429, 500, 503] {
                assert_eq!(after(code), (true, Some(why.clone())), "{code}");
            }
            assert_eq!(after(200), (true, None));
            assert_eq!(after(402), (false, Some(why)));
            assert_eq!(after(307), (true, None));
            // So does another sign-in.
            assert!(!after(402).0);
            o.start_over();
            assert_eq!(o.no_pictures(), None);
        }
    }

    #[test]
    fn after_a_429_there_are_no_pictures_until_the_pause_is_over() {
        let o = Onshape::new(http_client());
        o.pause(Duration::from_secs(45));
        assert!(o.no_pictures().unwrap().contains("(429)"));
        // The other calls are not used up, so a success does not end it.
        assert_eq!(o.used_up(), None);
        o.note_status(StatusCode::OK, true).unwrap();
        assert!(o.no_pictures().is_some());
        o.end_pause();
        assert_eq!(o.no_pictures(), None);
    }

    #[test]
    fn waits_read_like_people_say_them() {
        assert_eq!(human(Duration::from_millis(1500)), "2 s");
        assert_eq!(human(Duration::from_secs(119)), "119 s");
        assert_eq!(human(Duration::from_secs(3541)), "60 min");
    }

    #[test]
    fn add_cookie_appends_to_an_existing_cookie_header() {
        let mut h = HeaderMap::new();
        add_cookie(&mut h, "aws-waf-token", "t").unwrap();
        assert_eq!(h.get(COOKIE).unwrap(), "aws-waf-token=t");
        let mut h = HeaderMap::new();
        h.insert(COOKIE, HeaderValue::from_static("on=s; XSRF-TOKEN=x"));
        add_cookie(&mut h, "aws-waf-token", "t").unwrap();
        assert_eq!(
            h.get(COOKIE).unwrap(),
            "on=s; XSRF-TOKEN=x; aws-waf-token=t"
        );
    }

    #[test]
    fn api_url_resolves_paths_and_keeps_absolute_urls() {
        assert_eq!(
            api_url("/api/v6/documents?limit=20").unwrap().as_str(),
            "https://cad.onshape.com/api/v6/documents?limit=20"
        );
        assert_eq!(
            api_url("https://cad.onshape.com/api/thumbnails/x?t=1")
                .unwrap()
                .as_str(),
            "https://cad.onshape.com/api/thumbnails/x?t=1"
        );
    }
}
