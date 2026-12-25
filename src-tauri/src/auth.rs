//! Onshape authentication: API keys, email + password login, or a pasted
//! browser session.
//!
//! CONTRACT FILE. The public items below (types, field names, serde shapes,
//! function signatures, `#[tauri::command]` names) are shared by the Onshape
//! client (onshape.rs), the frontend (src/contract-types.ts) and this
//! implementation. Change only the bodies and private items.
//!
//! Storage:
//! - non-secret settings live in the tauri-plugin-store file `settings.json`
//!   under the key `auth`: `{ "mode": "apiKey" | "password" | "session",
//!   "username": "..." }`
//! - secrets live in the OS credential store (keyring crate: Windows
//!   Credential Manager, macOS login Keychain), service `com.pmaxhogan.onslicer`, accounts
//!   `api-access-key`, `api-secret-key`, `password`, `session`. Values longer
//!   than one credential blob allows are split across `<account>.<n>` entries
//!   (see `write_secret`).
//!
//! Password mode signs in the way the Onshape web client does
//! (`POST /api/users/session` with `{ email, password }`) and keeps the
//! returned cookies as the session. Sessions expire often, so a 401/403 makes
//! the client call `handle_auth_failure`, which signs in again if need be and
//! asks for a retry. Failed sign-ins can lock the account, so `LoginGate` limits
//! them: never again after a refusal, until the user saves the sign-in. Session
//! mode sends a cookie string pasted from the browser as is.

use base64::Engine;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::{AppHandle, State};
use tauri_plugin_store::StoreExt;

use crate::quota::{self, CheckPace};
use crate::waf::ACTION_HEADER as WAF_ACTION;

/// Keyring service name shared by every secret.
pub const KEYRING_SERVICE: &str = "com.pmaxhogan.onslicer";

const STORE_FILE: &str = "settings.json";
const STORE_KEY: &str = "auth";
const ACCESS_KEY: &str = "api-access-key";
const SECRET_KEY: &str = "api-secret-key";
const PASSWORD: &str = "password";
const SESSION: &str = "session";
const LOGIN_URL: &str = "https://cad.onshape.com/api/users/session";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum AuthMode {
    #[default]
    ApiKey,
    Password,
    Session,
}

/// What the settings dialog shows. Secrets never go back to the UI, only
/// whether one is stored.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AuthSettings {
    pub mode: AuthMode,
    pub has_api_keys: bool,
    pub username: String,
    pub has_password: bool,
    pub has_session: bool,
    /// How often to check for changes in this mode.
    pub check_pace: CheckPace,
}

/// A save from the settings dialog. For each field `None` keeps the stored
/// value and `Some("")` deletes it.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AuthInput {
    pub mode: AuthMode,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub session: Option<String>,
}

/// The non-secret part, as persisted in the store.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
struct StoredAuth {
    mode: AuthMode,
    username: String,
}

/// The shortest time between two sign-ins the app makes by itself.
const LOGIN_EVERY: Duration = Duration::from_secs(5 * 60);

/// Whether the stored email and password may be sent once more. Every request
/// that Onshape turns down leads here, and failed sign-ins can lock the account.
#[derive(Default)]
struct LoginGate {
    /// Why, once Onshape refused them. Only the user can change that.
    refused: Option<String>,
    /// Not before then, and why.
    wait: Option<(Instant, String)>,
}

impl LoginGate {
    fn check(&self, now: Instant) -> Result<(), String> {
        if let Some(why) = &self.refused {
            return Err(format!(
                "{why} - not trying this email and password again until you save them in Settings"
            ));
        }
        match &self.wait {
            Some((until, why)) if now < *until => Err(format!(
                "{why} - the next sign-in is in {}, or when you save it in Settings",
                crate::onshape::human(*until - now)
            )),
            _ => Ok(()),
        }
    }
}

/// Whether a failed answer to a sign-in is about the email or password, not
/// about the moment (too many requests, a server error), the API allowance
/// (402) or from the firewall.
/// What Onshape answers to a wrong password is not documented, so any 4xx of
/// its own counts.
fn is_refusal(status: StatusCode, headers: &HeaderMap, body: &str) -> bool {
    status.is_client_error()
        && !matches!(
            status,
            StatusCode::PAYMENT_REQUIRED
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_EARLY
                | StatusCode::TOO_MANY_REQUESTS
        )
        && !headers.contains_key(WAF_ACTION)
        && (status == StatusCode::UNAUTHORIZED || !body.trim_start().starts_with('<'))
}

/// The cookie session a request was sent with.
pub(crate) struct Sent {
    cookies: String,
    /// `Auth::renewals` at that time.
    renewal: u64,
}

/// Managed state, registered in lib.rs with `app.manage(Auth::new(client))`.
/// `client` is the shared reqwest client (redirects disabled).
pub struct Auth {
    client: reqwest::Client,
    /// Keyring reads are cached; `None` inside means "known to be absent".
    secrets: std::sync::Mutex<HashMap<&'static str, Option<String>>>,
    /// Serializes password logins so parallel requests that all hit an
    /// expired session trigger one sign-in, not one each.
    login: AsyncMutex<LoginGate>,
    /// Goes up whenever another session is stored, but not when Onshape only
    /// rotates its cookies. Changed under the `secrets` lock.
    renewals: AtomicU64,
    login_url: String,
}

impl Auth {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            secrets: std::sync::Mutex::new(HashMap::new()),
            login: AsyncMutex::default(),
            renewals: AtomicU64::new(0),
            login_url: LOGIN_URL.into(),
        }
    }

    /// Headers to attach to a request for `url`. Only called for
    /// `*.onshape.com` hosts, including the sibling host the STL export
    /// redirects to. Errors with a user-facing message when the selected mode
    /// has no usable credentials, e.g. "Onshape API keys not set - open Settings".
    /// The second value goes back to `handle_auth_failure` and
    /// `note_response_cookies`; None with API keys.
    pub(crate) async fn headers_for(
        &self,
        app: &AppHandle,
        _url: &reqwest::Url,
    ) -> Result<(HeaderMap, Option<Sent>), String> {
        match load_stored(app)?.mode {
            AuthMode::ApiKey => {
                let (Some(access), Some(secret)) =
                    (self.secret(ACCESS_KEY)?, self.secret(SECRET_KEY)?)
                else {
                    return Err("Onshape API keys not set - open Settings".into());
                };
                let mut headers = HeaderMap::new();
                headers.insert(AUTHORIZATION, header_value(&basic_auth(&access, &secret))?);
                Ok((headers, None))
            }
            AuthMode::Password => self.with_session(|| stored_email(app)).await,
            AuthMode::Session => match self.session()? {
                Some(sent) => Ok((cookie_headers(&sent.cookies)?, Some(sent))),
                None => Err("Onshape session not set - open Settings".into()),
            },
        }
    }

    /// The headers of password mode: the stored session, or a new one.
    async fn with_session(
        &self,
        email: impl FnOnce() -> Result<String, String>,
    ) -> Result<(HeaderMap, Option<Sent>), String> {
        let sent = match self.session()? {
            Some(sent) => sent,
            None => {
                self.login(email, None).await?;
                self.session()?
                    .ok_or("the Onshape sign-in just changed - try again")?
            }
        };
        Ok((cookie_headers(&sent.cookies)?, Some(sent)))
    }

    fn session(&self) -> Result<Option<Sent>, String> {
        // Read first: a session stored in between then looks renewed, which
        // costs a retry at most.
        let renewal = self.renewals.load(Ordering::SeqCst);
        Ok(self
            .secret(SESSION)?
            .map(|cookies| Sent { cookies, renewal }))
    }

    /// Onshape rotates the `on` session cookie on each response. GETs still
    /// take an older value but POSTs answer 401 to it, so a cookie session
    /// keeps the rotated values. Only in memory: the stored session still
    /// works for GETs, and the first response of a run rotates it again.
    /// Call only with successful responses (an error may set a fresh,
    /// signed-out session). A no-op with API keys, and when another session
    /// has been stored since the request was sent.
    pub(crate) fn note_response_cookies(&self, sent: Option<&Sent>, headers: &HeaderMap) {
        let Some(sent) = sent else {
            return;
        };
        let updates = session_cookies(headers);
        if updates.is_empty() {
            return;
        }
        let Ok(mut cache) = self.secrets.lock() else {
            return;
        };
        if sent.renewal != self.renewals.load(Ordering::SeqCst) {
            return;
        }
        if let Some(Some(current)) = cache.get(SESSION) {
            let merged = merge_cookies(current, &updates);
            if merged != *current {
                cache.insert(SESSION, Some(merged));
            }
        }
    }

    /// Called when an onshape.com response to a request sent with `sent` came
    /// back 401 or 403 (`status`). `Ok(true)`: there is another session now, so
    /// the caller retries the request, a limited number of times. `Ok(false)`:
    /// nothing to refresh, so the caller surfaces the original error.
    pub(crate) async fn handle_auth_failure(
        &self,
        app: &AppHandle,
        status: StatusCode,
        sent: Option<&Sent>,
    ) -> Result<bool, String> {
        match load_stored(app)?.mode {
            AuthMode::ApiKey => Ok(false),
            AuthMode::Password => self.renew(|| stored_email(app), status, sent).await,
            AuthMode::Session => {
                Err("Onshape session expired or invalid - paste a fresh one in Settings".into())
            }
        }
    }

    /// `handle_auth_failure` in password mode.
    async fn renew(
        &self,
        email: impl FnOnce() -> Result<String, String>,
        status: StatusCode,
        sent: Option<&Sent>,
    ) -> Result<bool, String> {
        let Err(e) = self.login(email, sent).await else {
            return Ok(true);
        };
        // A 403 can be about one document only. Not hidden behind that: a
        // refused password, which needs the user.
        if status == StatusCode::FORBIDDEN && self.login.lock().await.refused.is_none() {
            return Ok(false);
        }
        Err(e)
    }

    /// Signs in with the stored email + password and stores the session, if
    /// the `LoginGate` allows it. `failed` is the session that just got
    /// rejected: if it is not the current one any more (another request
    /// replaced it while this one was on its way or waited for the lock, or
    /// Onshape rotated it), there is no need to.
    async fn login(
        &self,
        email: impl FnOnce() -> Result<String, String>,
        failed: Option<&Sent>,
    ) -> Result<(), String> {
        let mut gate = self.login.lock().await;
        if let Some(current) = self.secret(SESSION)? {
            if failed.map(|f| f.cookies.as_str()) != Some(current.as_str()) {
                return Ok(());
            }
        }
        // Read under the lock, as a pair: an old email with a new password
        // would be refused.
        let email = email()?;
        let password = self.secret(PASSWORD)?;
        let Some(password) = password.filter(|_| !email.is_empty()) else {
            return Err("Onshape email or password not set - open Settings".into());
        };
        gate.check(Instant::now())?;
        let mut wait = |why: String| gate.wait = Some((Instant::now() + LOGIN_EVERY, why));
        let res = match self
            .client
            .post(&self.login_url)
            .header("Accept", "application/json;charset=UTF-8; qs=0.09")
            .json(&json!({ "email": email, "password": password }))
            .timeout(crate::onshape::SMALL_TIMEOUT)
            .send()
            .await
        {
            Ok(res) => res,
            Err(e) => {
                let why = format!("Onshape sign-in failed: {e}");
                // Unless there was no connection, it may have arrived.
                if !e.is_connect() {
                    wait(why.clone());
                }
                return Err(why);
            }
        };
        let status = res.status();
        let headers = res.headers().clone();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            let why = crate::model::error_text("Onshape sign-in failed:", status.as_u16(), &body);
            if is_refusal(status, &headers, &body) {
                gate.refused = Some(why.clone());
            } else {
                wait(why.clone());
            }
            return Err(why);
        }
        let cookies = session_cookies(&headers);
        if headers.contains_key(WAF_ACTION) || cookies.is_empty() {
            let why = if cookies.is_empty() {
                "Onshape sign-in returned no session cookies"
            } else {
                "Onshape wants a browser security check for the sign-in"
            };
            wait(why.into());
            return Err(why.into());
        }
        wait("Onshape turned the request down although the last sign-in worked".into());
        self.set_secret(SESSION, Some(&cookies))
    }

    /// The user saved the sign-in, so it may be tried at once. In password
    /// mode that happens here if anything `changed` or Onshape had refused it.
    /// `sign_out` drops the session in the other modes. Under the login lock,
    /// so that a sign-in with the earlier email or password cannot come in
    /// between.
    async fn saved(
        &self,
        email: impl FnOnce() -> Result<String, String>,
        password_mode: bool,
        changed: bool,
        sign_out: bool,
    ) -> Result<(), String> {
        let sign_in = {
            let mut gate = self.login.lock().await;
            let sign_in = password_mode && (changed || gate.refused.is_some());
            *gate = LoginGate::default();
            if sign_in || sign_out {
                self.set_secret(SESSION, None)?;
            }
            sign_in
        };
        if sign_in {
            self.login(email, None).await?;
        }
        Ok(())
    }

    fn secret(&self, account: &'static str) -> Result<Option<String>, String> {
        let mut cache = self.secrets.lock().map_err(|e| e.to_string())?;
        if let Some(v) = cache.get(account) {
            return Ok(v.clone());
        }
        let v = read_secret(account)?;
        cache.insert(account, v.clone());
        Ok(v)
    }

    fn set_secret(&self, account: &'static str, value: Option<&str>) -> Result<(), String> {
        let mut cache = self.secrets.lock().map_err(|e| e.to_string())?;
        match value {
            Some(v) => write_secret(account, v)?,
            None => delete_secret(account)?,
        }
        cache.insert(account, value.map(str::to_owned));
        if account == SESSION {
            self.renewals.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    fn settings(&self, app: &AppHandle) -> Result<AuthSettings, String> {
        let stored = load_stored(app)?;
        Ok(AuthSettings {
            mode: stored.mode,
            has_api_keys: self.secret(ACCESS_KEY)?.is_some() && self.secret(SECRET_KEY)?.is_some(),
            username: stored.username,
            has_password: self.secret(PASSWORD)?.is_some(),
            has_session: self.secret(SESSION)?.is_some(),
            check_pace: quota::pace(stored.mode),
        })
    }
}

#[tauri::command]
pub async fn get_auth_settings(
    app: AppHandle,
    auth: State<'_, Auth>,
) -> Result<AuthSettings, String> {
    auth.settings(&app)
}

/// Stores the input, then returns the new settings. In password mode with a
/// new username or password it logs in right away so a bad password fails here,
/// in the dialog, instead of on the next API call.
#[tauri::command]
pub async fn save_auth_settings(
    app: AppHandle,
    auth: State<'_, Auth>,
    input: AuthInput,
) -> Result<AuthSettings, String> {
    let mut stored = load_stored(&app)?;
    let mode_changed = stored.mode != input.mode;
    stored.mode = input.mode;
    let mut credentials_changed = false;
    if let Some(u) = &input.username {
        credentials_changed |= u.trim() != stored.username;
        stored.username = u.trim().to_owned();
    }
    save_stored(&app, &stored)?;

    for (account, value) in [
        (ACCESS_KEY, &input.access_key),
        (SECRET_KEY, &input.secret_key),
        (PASSWORD, &input.password),
    ] {
        if let Some(v) = value {
            let v = v.trim();
            auth.set_secret(account, (!v.is_empty()).then_some(v))?;
            credentials_changed |= account == PASSWORD;
        }
    }
    if let Some(s) = &input.session {
        let s = normalize_cookie(s);
        auth.set_secret(SESSION, (!s.is_empty()).then_some(s.as_str()))?;
    }

    // A session from one mode is not valid for the other: a pasted browser
    // session must not survive a switch to password mode or the reverse.
    auth.saved(
        || stored_email(&app),
        input.mode == AuthMode::Password,
        credentials_changed || mode_changed,
        mode_changed && input.mode != AuthMode::Session,
    )
    .await?;
    auth.settings(&app)
}

// ---------- store ----------

pub fn mode(app: &AppHandle) -> Result<AuthMode, String> {
    Ok(load_stored(app)?.mode)
}

fn load_stored(app: &AppHandle) -> Result<StoredAuth, String> {
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    Ok(store
        .get(STORE_KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

fn stored_email(app: &AppHandle) -> Result<String, String> {
    Ok(load_stored(app)?.username)
}

fn save_stored(app: &AppHandle, stored: &StoredAuth) -> Result<(), String> {
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    store.set(
        STORE_KEY,
        serde_json::to_value(stored).map_err(|e| e.to_string())?,
    );
    store.save().map_err(|e| e.to_string())
}

// ---------- keyring ----------

/// Windows caps one credential blob at 2560 bytes (and may store the text as
/// UTF-16), so a long browser cookie string is split into chunks: `<account>` holds
/// the chunk count, `<account>.0` .. `<account>.<n-1>` the text.
const CHUNK_CHARS: usize = 1000;

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, account).map_err(|e| e.to_string())
}

fn get(account: &str) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("reading {account} from the credential store: {e}")),
    }
}

fn delete(account: &str) -> Result<(), String> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("deleting {account} from the credential store: {e}")),
    }
}

fn read_secret(account: &str) -> Result<Option<String>, String> {
    let Some(count) = get(account)? else {
        return Ok(None);
    };
    let count: usize = count.parse().map_err(|_| {
        format!("credential store entry {account} is corrupt - save it again in Settings")
    })?;
    let mut value = String::new();
    for i in 0..count {
        match get(&format!("{account}.{i}"))? {
            Some(chunk) => value.push_str(&chunk),
            None => return Ok(None),
        }
    }
    Ok(Some(value))
}

fn write_secret(account: &str, value: &str) -> Result<(), String> {
    delete_secret(account)?;
    let chunks = chunk(value, CHUNK_CHARS);
    for (i, c) in chunks.iter().enumerate() {
        entry(&format!("{account}.{i}"))?
            .set_password(c)
            .map_err(|e| format!("saving {account} to the credential store: {e}"))?;
    }
    entry(account)?
        .set_password(&chunks.len().to_string())
        .map_err(|e| format!("saving {account} to the credential store: {e}"))
}

fn delete_secret(account: &str) -> Result<(), String> {
    if let Some(count) = get(account)?.and_then(|c| c.parse::<usize>().ok()) {
        for i in 0..count {
            delete(&format!("{account}.{i}"))?;
        }
    }
    delete(account)
}

fn chunk(value: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

// ---------- headers ----------

fn header_value(v: &str) -> Result<HeaderValue, String> {
    HeaderValue::from_str(v)
        .map_err(|_| "credentials contain characters not allowed in a header".into())
}

fn basic_auth(access: &str, secret: &str) -> String {
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{access}:{secret}"));
    format!("Basic {token}")
}

/// Cookie header plus, when the session carries an XSRF-TOKEN cookie, the
/// matching X-XSRF-TOKEN header the web client sends with it.
fn cookie_headers(session: &str) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    headers.insert(COOKIE, header_value(session)?);
    if let Some(token) = cookie_value(session, "XSRF-TOKEN") {
        headers.insert("X-XSRF-TOKEN", header_value(token)?);
    }
    Ok(headers)
}

/// `current` with each `name=value` of `updates` replacing the cookie of
/// that name, or appended when there is none.
fn merge_cookies(current: &str, updates: &str) -> String {
    let mut pairs: Vec<(String, String)> = current
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    for (k, v) in updates.split(';').filter_map(|p| p.trim().split_once('=')) {
        match pairs.iter_mut().find(|(name, _)| name == k) {
            Some(pair) => pair.1 = v.to_string(),
            None => pairs.push((k.to_string(), v.to_string())),
        }
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn cookie_value<'a>(cookies: &'a str, name: &str) -> Option<&'a str> {
    cookies
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// `name=value` pairs of every Set-Cookie in a login response, joined into a
/// Cookie header. Cookies the server deletes (empty value) are skipped.
fn session_cookies(headers: &HeaderMap) -> String {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(str::trim)
        .filter(|p| {
            p.split_once('=')
                .is_some_and(|(k, v)| !k.is_empty() && !v.is_empty())
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Accepts what people paste from DevTools: a bare cookie string, or the whole
/// `Cookie: ...` header line, possibly spread over several lines.
fn normalize_cookie(raw: &str) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = joined.trim();
    let s = match s.split_once(':') {
        Some((k, rest)) if k.eq_ignore_ascii_case("cookie") => rest.trim(),
        _ => s,
    };
    s.trim_end_matches(';').trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_auth_encodes_key_pair() {
        assert_eq!(basic_auth("a", "b"), "Basic YTpi");
    }

    #[test]
    fn normalize_cookie_strips_header_name_and_whitespace() {
        assert_eq!(normalize_cookie("Cookie: a=1; b=2;\n"), "a=1; b=2");
        assert_eq!(normalize_cookie("  a=1;\n  b=2 "), "a=1; b=2");
        assert_eq!(normalize_cookie("cookie:a=1"), "a=1");
        assert_eq!(normalize_cookie(""), "");
    }

    #[test]
    fn cookie_value_finds_named_cookie() {
        let c = "on_session=abc; XSRF-TOKEN=tok=en; x=1";
        assert_eq!(cookie_value(c, "XSRF-TOKEN"), Some("tok=en"));
        assert_eq!(cookie_value(c, "missing"), None);
    }

    #[test]
    fn cookie_headers_adds_xsrf_when_present() {
        let h = cookie_headers("a=1; XSRF-TOKEN=t").unwrap();
        assert_eq!(h.get(COOKIE).unwrap(), "a=1; XSRF-TOKEN=t");
        assert_eq!(h.get("X-XSRF-TOKEN").unwrap(), "t");
        assert!(cookie_headers("a=1").unwrap().get("X-XSRF-TOKEN").is_none());
    }

    #[test]
    fn merge_cookies_replaces_by_name_and_appends_new_ones() {
        assert_eq!(
            merge_cookies("on=old; XSRF-TOKEN=t; _u=u", "on=new; extra=1"),
            "on=new; XSRF-TOKEN=t; _u=u; extra=1"
        );
        assert_eq!(merge_cookies("a=1", ""), "a=1");
        assert_eq!(merge_cookies("a=x=y", "a=b=c"), "a=b=c");
    }

    #[test]
    fn session_cookies_keeps_name_value_pairs_only() {
        let mut h = HeaderMap::new();
        for v in [
            "on_session=abc; Path=/; HttpOnly; Secure",
            "XSRF-TOKEN=t; Path=/",
            "deleted=; Max-Age=0",
        ] {
            h.append(
                reqwest::header::SET_COOKIE,
                HeaderValue::from_str(v).unwrap(),
            );
        }
        assert_eq!(session_cookies(&h), "on_session=abc; XSRF-TOKEN=t");
    }

    #[test]
    fn chunk_splits_on_char_boundaries() {
        assert_eq!(chunk("", 3), vec![""]);
        assert_eq!(chunk("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(chunk(&"x".repeat(2500), 1000).len(), 3);
    }

    /// Touches the real credential store, so it is not part of a normal run:
    /// `cargo test credential_store -- --ignored`. The keyring crate silently
    /// falls back to an in-memory mock on a platform whose feature is not
    /// enabled; a second, new entry finds nothing there.
    #[test]
    #[ignore]
    fn credential_store_keeps_a_long_secret() {
        let account = "selftest-round-trip";
        let value = "k=v; ".repeat(700);
        write_secret(account, &value).unwrap();
        let read = read_secret(account);
        delete_secret(account).unwrap();
        assert_eq!(read.unwrap().as_deref(), Some(value.as_str()));
        assert_eq!(read_secret(account).unwrap(), None);
    }

    #[test]
    fn stored_auth_defaults_to_api_key_mode() {
        let s: StoredAuth = serde_json::from_value(json!({})).unwrap();
        assert_eq!(s.mode, AuthMode::ApiKey);
        let s: StoredAuth =
            serde_json::from_value(json!({ "mode": "password", "username": "a@b" })).unwrap();
        assert_eq!(s.mode, AuthMode::Password);
        assert_eq!(s.username, "a@b");
    }

    /// A made-up Onshape: `POST /login` signs in, any other path wants the
    /// cookie of the last session.
    struct Server {
        addr: std::net::SocketAddr,
        state: std::sync::Arc<std::sync::Mutex<ServerState>>,
    }

    #[derive(Default)]
    struct ServerState {
        /// Body of each sign-in that arrived.
        logins: Vec<String>,
        /// Answers to the next sign-ins: status line and headers, body. With
        /// none left they succeed. An empty one closes the connection.
        answers: std::collections::VecDeque<(&'static str, &'static str)>,
        /// The session cookie that works now, if any.
        valid: Option<String>,
    }

    const WRONG_PASSWORD: (&str, &str) = ("401 Unauthorized", r#"{"message":"Bad login"}"#);

    impl Server {
        fn start() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let state = std::sync::Arc::new(std::sync::Mutex::new(ServerState::default()));
            let shared = state.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let shared = shared.clone();
                    std::thread::spawn(move || Self::answer(stream.unwrap(), &shared));
                }
            });
            Self { addr, state }
        }

        fn answer(stream: std::net::TcpStream, state: &std::sync::Mutex<ServerState>) {
            use std::io::{BufRead, Read, Write};
            let mut reader = std::io::BufReader::new(stream);
            let (mut first, mut cookie, mut length) = (String::new(), String::new(), 0);
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let Some((name, value)) = line.trim().split_once(": ") else {
                    break;
                };
                match name.to_ascii_lowercase().as_str() {
                    "cookie" => cookie = value.to_string(),
                    "content-length" => length = value.parse().unwrap(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let (head, body) = if first.starts_with("POST /login ") {
                // Long enough for parallel requests to pile up.
                std::thread::sleep(Duration::from_millis(50));
                let mut state = state.lock().unwrap();
                state.logins.push(String::from_utf8(body).unwrap());
                match state.answers.pop_front() {
                    Some(("", _)) => return,
                    Some((head, body)) => (head.to_string(), body),
                    None => {
                        let session = format!("on=s{}", state.logins.len());
                        state.valid = Some(session.clone());
                        (format!("200 OK\r\nSet-Cookie: {session}; Path=/"), "{}")
                    }
                }
            } else if first.contains("/forbidden ") {
                ("403 Forbidden".to_string(), "")
            } else if state.lock().unwrap().valid.as_ref() == Some(&cookie) {
                ("200 OK".to_string(), "")
            } else {
                ("401 Unauthorized".to_string(), "")
            };
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }

        fn then(&self, answers: &[(&'static str, &'static str)]) {
            self.state.lock().unwrap().answers.extend(answers);
        }

        fn logins(&self) -> usize {
            self.state.lock().unwrap().logins.len()
        }

        fn end_session(&self) {
            self.state.lock().unwrap().valid = None;
        }

        /// Signed in at this server, with the email and password stored but no
        /// session. Never touches the real credential store.
        fn auth(&self) -> Auth {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
            let _ = rustls::crypto::ring::default_provider().install_default();
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let auth = Auth {
                login_url: format!("http://{}/login", self.addr),
                ..Auth::new(client)
            };
            auth.secrets
                .lock()
                .unwrap()
                .extend([(PASSWORD, Some("pw".to_string())), (SESSION, None)]);
            auth
        }

        /// One request, retried like `Onshape::send` does.
        async fn get(&self, auth: &Auth, path: &str) -> Result<u16, String> {
            let mut tries = 0;
            loop {
                let (headers, sent) = auth.with_session(email).await?;
                let res = auth
                    .client
                    .get(format!("http://{}{path}", self.addr))
                    .headers(headers)
                    .send()
                    .await
                    .unwrap();
                let status = res.status();
                if (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN)
                    && tries < crate::onshape::AUTH_TRIES
                {
                    tries += 1;
                    if auth.renew(email, status, sent.as_ref()).await? {
                        continue;
                    }
                }
                return Ok(status.as_u16());
            }
        }
    }

    fn email() -> Result<String, String> {
        Ok("me@example.com".into())
    }

    /// As if the time since the last sign-in had passed.
    async fn time_passes(auth: &Auth) {
        if let Some((until, _)) = &mut auth.login.lock().await.wait {
            *until = Instant::now();
        }
    }

    #[tokio::test]
    async fn a_refused_password_is_never_sent_again_by_itself() {
        for refusal in [
            WRONG_PASSWORD,
            ("403 Forbidden", r#"{"message":"Bad login"}"#),
            ("400 Bad Request", r#"{"message":"Bad login"}"#),
        ] {
            let server = Server::start();
            let auth = server.auth();
            assert_eq!(server.get(&auth, "/docs").await, Ok(200));
            server.end_session();
            server.then(&[refusal]);
            time_passes(&auth).await;
            // All at once: the later ones wait for the lock.
            let (a, b, c, d) = tokio::join!(
                server.get(&auth, "/docs"),
                server.get(&auth, "/docs"),
                server.get(&auth, "/forbidden"),
                server.get(&auth, "/docs"),
            );
            for res in [a, b, c, d] {
                assert!(res.unwrap_err().contains("Bad login"));
            }
            assert_eq!(server.logins(), 2, "{refusal:?}");
            for _ in 0..5 {
                time_passes(&auth).await;
                let e = server.get(&auth, "/docs").await.unwrap_err();
                assert!(e.contains("until you save them in Settings"), "{e}");
            }
            assert_eq!(server.logins(), 2, "{refusal:?}");
        }
    }

    #[tokio::test]
    async fn a_bad_moment_only_delays_the_next_sign_in() {
        for trouble in [
            ("500 Internal Server Error", ""),
            ("503 Service Unavailable", "<html>busy</html>"),
            ("429 Too Many Requests", r#"{"message":"slow down"}"#),
            ("402 Payment Required", "{}"),
            ("408 Request Timeout", ""),
            ("403 Forbidden", "<html>firewall</html>"),
            ("405 Method Not Allowed\r\nx-amzn-waf-action: captcha", ""),
            (
                "202 Accepted\r\nx-amzn-waf-action: challenge\r\nSet-Cookie: aws-waf-token=t",
                "",
            ),
            ("200 OK", "no cookies"),
            // No answer, as with a timeout.
            ("", ""),
        ] {
            let server = Server::start();
            let auth = server.auth();
            server.then(&[trouble]);
            assert!(server.get(&auth, "/docs").await.is_err(), "{trouble:?}");
            assert_eq!(auth.secret(SESSION), Ok(None), "{trouble:?}");
            for _ in 0..3 {
                let e = server.get(&auth, "/docs").await.unwrap_err();
                assert!(e.contains("next sign-in is in"), "{trouble:?}: {e}");
            }
            assert_eq!(server.logins(), 1, "{trouble:?}");
            time_passes(&auth).await;
            assert_eq!(server.get(&auth, "/docs").await, Ok(200), "{trouble:?}");
            assert_eq!(server.logins(), 2, "{trouble:?}");
        }
    }

    #[tokio::test]
    async fn without_a_connection_the_next_request_may_sign_in() {
        let server = Server::start();
        let mut auth = server.auth();
        let url = std::mem::replace(&mut auth.login_url, "http://127.0.0.1:1/login".into());
        assert!(server.get(&auth, "/docs").await.is_err());
        auth.login_url = url;
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
    }

    #[tokio::test]
    async fn an_ended_session_is_renewed_once_for_all_requests() {
        let server = Server::start();
        let auth = server.auth();
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        server.end_session();
        time_passes(&auth).await;
        let (_, late) = auth.with_session(email).await.unwrap();
        let (a, b, c) = tokio::join!(
            server.get(&auth, "/docs"),
            server.get(&auth, "/docs"),
            server.get(&auth, "/docs"),
        );
        assert_eq!((a, b, c), (Ok(200), Ok(200), Ok(200)));
        // Sent before the renewal, turned down after it.
        let renewed = auth
            .renew(email, StatusCode::UNAUTHORIZED, late.as_ref())
            .await;
        assert_eq!(renewed, Ok(true));
        assert_eq!(server.logins(), 2);
    }

    #[tokio::test]
    async fn a_session_that_ends_early_is_renewed_when_the_time_has_passed() {
        let server = Server::start();
        let auth = server.auth();
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        server.end_session();
        let e = server.get(&auth, "/docs").await.unwrap_err();
        assert!(e.contains("next sign-in is in 5 min"), "{e}");
        assert_eq!(server.logins(), 1);
        time_passes(&auth).await;
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        assert_eq!(server.logins(), 2);
    }

    #[tokio::test]
    async fn a_forbidden_document_does_not_sign_in_each_time() {
        let server = Server::start();
        let auth = server.auth();
        for _ in 0..5 {
            assert_eq!(server.get(&auth, "/forbidden").await, Ok(403));
            assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        }
        assert_eq!(server.logins(), 1);
    }

    #[tokio::test]
    async fn a_rotated_cookie_needs_no_sign_in() {
        let server = Server::start();
        let auth = server.auth();
        let (_, first) = auth.with_session(email).await.unwrap();
        let mut rotated = HeaderMap::new();
        rotated.insert(
            reqwest::header::SET_COOKIE,
            HeaderValue::from_static("on=rotated"),
        );
        auth.note_response_cookies(first.as_ref(), &rotated);
        assert_eq!(auth.secret(SESSION), Ok(Some("on=rotated".into())));
        // Another request sent with the first value, turned down for that.
        let renewed = auth
            .renew(email, StatusCode::UNAUTHORIZED, first.as_ref())
            .await;
        assert_eq!((renewed, server.logins()), (Ok(true), 1));

        // A late answer to the old session leaves the new one alone.
        server.end_session();
        time_passes(&auth).await;
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        auth.note_response_cookies(first.as_ref(), &rotated);
        assert_eq!(auth.secret(SESSION), Ok(Some("on=s2".into())));
    }

    #[tokio::test]
    async fn saving_the_sign_in_tries_it_at_once() {
        let server = Server::start();
        let auth = server.auth();
        server.then(&[WRONG_PASSWORD, WRONG_PASSWORD, WRONG_PASSWORD]);
        assert!(server.get(&auth, "/docs").await.is_err());
        // Saved with another wrong password: refused at once, and for good.
        auth.set_secret(PASSWORD, Some("typo")).unwrap();
        assert!(auth.saved(email, true, true, false).await.is_err());
        assert!(server.get(&auth, "/docs").await.is_err());
        assert_eq!(server.logins(), 2);
        // Saved once more as it is: one try, and the dialog gets the answer.
        assert!(auth.saved(email, true, false, false).await.is_err());
        assert!(server.get(&auth, "/docs").await.is_err());
        assert_eq!(server.logins(), 3);
        // Then with the right one.
        auth.set_secret(PASSWORD, Some("right")).unwrap();
        assert_eq!(auth.saved(email, true, true, false).await, Ok(()));
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        let sent = server.state.lock().unwrap().logins.clone();
        assert_eq!(sent.len(), 4);
        assert!(sent[3].contains(r#""password":"right""#));
        // Nothing to try, but the next sign-in need not wait.
        assert_eq!(auth.saved(email, true, false, false).await, Ok(()));
        assert_eq!(server.logins(), 4);
        server.end_session();
        assert_eq!(server.get(&auth, "/docs").await, Ok(200));
        // Leaving password mode drops the session and signs in nowhere.
        assert_eq!(auth.saved(email, false, true, true).await, Ok(()));
        assert_eq!(auth.secret(SESSION), Ok(None));
        assert_eq!(server.logins(), 5);
    }
}
