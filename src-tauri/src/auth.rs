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
//! the client call `handle_auth_failure`, which signs in again and asks for one
//! retry. Session mode sends a cookie string pasted from the browser as is.

use base64::Engine;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::{AppHandle, Manager, State};

use crate::checks::Checks;
use crate::onshape::Onshape;
use crate::settings;
use crate::waf;

/// Keyring service name shared by every secret.
pub const KEYRING_SERVICE: &str = "com.pmaxhogan.onslicer";

static SERVICE: OnceLock<String> = OnceLock::new();

/// Data in another folder comes with its own sign-in, so that a test run can
/// neither read nor replace the user's. Before any other call here.
pub fn separate_secrets(data_dir: &Path) {
    let name = crate::model::text_hash(&data_dir.to_string_lossy());
    let _ = SERVICE.set(format!("{KEYRING_SERVICE}.{name:016x}"));
}

const STORE_KEY: &str = "auth";
const ACCESS_KEY: &str = "api-access-key";
const SECRET_KEY: &str = "api-secret-key";
const PASSWORD: &str = "password";
const SESSION: &str = "session";
const LOGIN: &str = "/api/users/session";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum AuthMode {
    ApiKey,
    /// Renews itself and does not use up the plan's yearly API calls.
    #[default]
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

/// How often the program may sign in by itself, whatever asks for it.
const LOGIN_EVERY: Duration = Duration::from_secs(5 * 60);
/// How often one request is sent again because the session changed meanwhile.
const NEWER_TRIES: u8 = 3;

/// Whether to send the stored email and password once more. Every request that
/// is turned down leads here, and failed sign-ins can lock the account.
#[derive(Default)]
struct LoginGate {
    /// Onshape did not take them: only the user can change that.
    refused: bool,
    /// Not before this, and why not.
    wait: Option<(Instant, String)>,
}

impl LoginGate {
    fn check(&self, now: Instant) -> Result<(), String> {
        if self.refused {
            return Err("Onshape did not accept the stored email or password. \
                        They are not tried again until you save them in Settings."
                .into());
        }
        match &self.wait {
            Some((until, why)) if now < *until => {
                let minutes = (*until - now).as_secs().div_ceil(60).max(1);
                Err(format!("{why} - the next sign-in is in {minutes} min"))
            }
            _ => Ok(()),
        }
    }

    fn wait(&mut self, time: Duration, why: &str) {
        self.wait = Some((Instant::now() + time, why.into()));
    }
}

/// Whether an answer to a sign-in is about the email or password, and not
/// about the moment, the account's calls (402) or a firewall, which sends a web
/// page. What Onshape answers to a wrong password is not documented, so any
/// other 4xx counts.
fn is_refusal(status: StatusCode, body: &str) -> bool {
    status.is_client_error()
        && !matches!(status.as_u16(), 402 | 408 | 425 | 429)
        && (status == StatusCode::UNAUTHORIZED || !body.trim_start().starts_with('<'))
}

/// The session that a request was sent with. Two are the same sign-in if their
/// number is; the text changes with nearly every answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    session: String,
    sign_in: u64,
}

/// What was already done for one request that Onshape turned down.
#[derive(Default)]
pub struct Tries {
    newer: u8,
    signed_in: bool,
}

/// What signing in needs to know of the program around it.
struct Host<'a> {
    /// Read while nothing else can sign in or change the sign-in.
    stored: &'a (dyn Fn() -> Result<StoredAuth, String> + Sync),
    login_url: reqwest::Url,
    /// Called for each sign-in that got an answer.
    count: &'a (dyn Fn() + Sync),
}

/// Secrets as read from the credential store; `None` means "known to be
/// absent".
#[derive(Default)]
struct Secrets {
    known: HashMap<&'static str, Option<String>>,
    /// Grows whenever the session is replaced, but not when Onshape rotates it.
    sign_in: u64,
}

/// Managed state, registered in lib.rs with `app.manage(Auth::new(client))`.
/// `client` is the shared reqwest client (redirects disabled).
pub struct Auth {
    client: reqwest::Client,
    secrets: std::sync::Mutex<Secrets>,
    /// The credential store; tests have their own.
    read: fn(&str) -> Result<Option<String>, String>,
    write: fn(&str, Option<&str>) -> Result<(), String>,
    /// Serializes password logins so parallel requests that all hit an
    /// expired session trigger one sign-in, not one each. Also held while the
    /// sign-in is changed in Settings.
    login: AsyncMutex<LoginGate>,
    /// Onshape turned the stored sign-in down: trying it over and over could
    /// lock the account.
    refused: AtomicBool,
}

impl Auth {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            secrets: std::sync::Mutex::default(),
            read: read_secret,
            write: |account, value| match value {
                Some(v) => write_secret(account, v),
                None => delete_secret(account),
            },
            login: AsyncMutex::default(),
            refused: AtomicBool::new(false),
        }
    }

    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// Whether there is a sign-in to use at all.
    pub fn is_set(&self, app: &AppHandle) -> Result<bool, String> {
        let s = self.settings(app)?;
        Ok(match s.mode {
            AuthMode::ApiKey => s.has_api_keys,
            AuthMode::Password => s.has_session || s.has_password && !s.username.is_empty(),
            AuthMode::Session => s.has_session,
        })
    }

    /// Headers to attach to a request for `url`. Only called for
    /// `*.onshape.com` hosts, including the sibling host the STL export
    /// redirects to. Errors with a user-facing message when the selected mode
    /// has no usable credentials, e.g. "Onshape API keys not set - open Settings".
    /// The session among them, if any, is what the other two calls want back.
    pub async fn headers_for(
        &self,
        app: &AppHandle,
        _url: &reqwest::Url,
    ) -> Result<(HeaderMap, Option<Sent>), String> {
        let session = match load_stored(app)?.mode {
            AuthMode::ApiKey => {
                let (Some(access), Some(secret)) =
                    (self.secret(ACCESS_KEY)?, self.secret(SECRET_KEY)?)
                else {
                    return Err("Onshape API keys not set - open Settings".into());
                };
                let mut headers = HeaderMap::new();
                headers.insert(AUTHORIZATION, header_value(&basic_auth(&access, &secret))?);
                return Ok((headers, None));
            }
            AuthMode::Password => match self.session()? {
                Some(s) => s,
                None => {
                    self.renew(&host(&|| load_stored(app), &counter(app))?, None)
                        .await?
                }
            },
            AuthMode::Session => match self.session()? {
                Some(s) => s,
                None => return Err("Onshape session not set - open Settings".into()),
            },
        };
        Ok((cookie_headers(&session.session)?, Some(session)))
    }

    /// Onshape rotates the `on` session cookie on each response. GETs still
    /// take an older value but POSTs answer 401 to it, so a cookie session
    /// keeps the rotated values. Only in memory: the stored session still
    /// works for GETs, and the first response of a run rotates it again.
    /// Call only with successful responses (an error may set a fresh,
    /// signed-out session). A no-op with API keys, where nothing was `sent`,
    /// and for a late answer to a session that was replaced since.
    pub(crate) fn note_response_cookies(&self, headers: &HeaderMap, sent: Option<&Sent>) {
        let Some(sent) = sent else {
            self.refused.store(false, Ordering::Relaxed);
            return;
        };
        let Ok(mut secrets) = self.secrets.lock() else {
            return;
        };
        if secrets.sign_in != sent.sign_in {
            return;
        }
        self.refused.store(false, Ordering::Relaxed);
        let updates = session_cookies(headers);
        if let Some(Some(current)) = secrets.known.get_mut(SESSION) {
            if !updates.is_empty() {
                *current = merge_cookies(current, &updates);
            }
        }
    }

    /// Called when an onshape.com response came back 401 or 403, with the
    /// session it was `sent` with. `Ok(true)`: there is another session now, so
    /// the caller sends the request again. `Ok(false)`: nothing to refresh, so
    /// the caller surfaces the original error.
    pub async fn handle_auth_failure(
        &self,
        app: &AppHandle,
        status: StatusCode,
        sent: Option<&Sent>,
        tries: &mut Tries,
    ) -> Result<bool, String> {
        let stored = || load_stored(app);
        let count = counter(app);
        self.turned_down(&host(&stored, &count)?, status, sent, tries)
            .await
    }

    async fn turned_down(
        &self,
        host: &Host<'_>,
        status: StatusCode,
        sent: Option<&Sent>,
        tries: &mut Tries,
    ) -> Result<bool, String> {
        let Some(sent) = sent else {
            return Ok(false);
        };
        // Another request renewed it, or its answer rotated it, after this one
        // was sent. That says nothing about the session there is now.
        if self.session()?.is_some_and(|s| s != *sent) {
            tries.newer += 1;
            return Ok(tries.newer <= NEWER_TRIES);
        }
        if tries.signed_in {
            return Ok(false);
        }
        tries.signed_in = true;
        match (host.stored)()?.mode {
            AuthMode::ApiKey => Ok(false),
            AuthMode::Password => match self.renew(host, Some(sent)).await {
                Ok(_) => Ok(true),
                // It can be about one document only.
                Err(_) if status == StatusCode::FORBIDDEN => Ok(false),
                Err(e) => Err(e),
            },
            AuthMode::Session => {
                // A 403 can be about one document only.
                if status == StatusCode::UNAUTHORIZED {
                    self.refused.store(true, Ordering::Relaxed);
                }
                Err("Onshape session expired or invalid - paste a fresh one in Settings".into())
            }
        }
    }

    /// Signs in by itself. `failed` is the session that just got rejected: if
    /// there is another one after waiting for the lock, that is used.
    async fn renew(&self, host: &Host<'_>, failed: Option<&Sent>) -> Result<Sent, String> {
        let mut gate = self.login.lock().await;
        if let Some(current) = self.session()?.filter(|s| failed != Some(s)) {
            return Ok(current);
        }
        self.sign_in(&mut gate, host).await
    }

    /// The user saved the sign-in: whatever happened before does not count any
    /// more. `test` signs in at once, so that a typo shows in the dialog; so
    /// does saving again what was refused.
    async fn saved(&self, gate: &mut LoginGate, host: &Host<'_>, test: bool) -> Result<(), String> {
        let refused = std::mem::take(gate).refused;
        self.refused.store(false, Ordering::Relaxed);
        if test || refused && (host.stored)()?.mode == AuthMode::Password {
            self.set_secret(SESSION, None)?;
            self.sign_in(gate, host).await?;
        }
        Ok(())
    }

    /// Sends the stored email and password, if `gate` lets it, and stores the
    /// session.
    async fn sign_in(&self, gate: &mut LoginGate, host: &Host<'_>) -> Result<Sent, String> {
        let stored = (host.stored)()?;
        if stored.mode != AuthMode::Password {
            return Err("the Onshape sign-in was changed - try again".into());
        }
        let password = self.secret(PASSWORD)?;
        let Some(password) = password.filter(|_| !stored.username.is_empty()) else {
            return Err("Onshape email or password not set - open Settings".into());
        };
        gate.check(Instant::now())?;
        // Before it is sent: nobody may be left to wait for the answer.
        gate.wait(LOGIN_EVERY, "Onshape did not answer the last sign-in");
        let res = self
            .client
            .post(host.login_url.clone())
            .header("Accept", "application/json;charset=UTF-8; qs=0.09")
            .json(&json!({ "email": stored.username, "password": password }))
            .timeout(crate::onshape::SMALL_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    gate.wait = None;
                }
                format!("Onshape sign-in failed: {e}")
            })?;
        (host.count)();
        let status = res.status();
        let firewall = res.headers().contains_key(waf::ACTION_HEADER);
        let cookies = session_cookies(res.headers());
        let why = if firewall {
            "Onshape's firewall wants a browser check for the sign-in".to_string()
        } else if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            gate.refused = is_refusal(status, &body);
            crate::model::error_text("Onshape sign-in failed:", status.as_u16(), &body)
        } else if cookies.is_empty() {
            "Onshape sign-in returned no session cookies".into()
        } else {
            gate.wait(LOGIN_EVERY, "Onshape ended the session from a moment ago");
            self.refused.store(false, Ordering::Relaxed);
            return self.set_secret(SESSION, Some(&cookies));
        };
        self.refused.store(gate.refused, Ordering::Relaxed);
        gate.wait(LOGIN_EVERY, &why);
        Err(why)
    }

    fn secret(&self, account: &'static str) -> Result<Option<String>, String> {
        self.known(account).map(|(value, _)| value)
    }

    fn session(&self) -> Result<Option<Sent>, String> {
        let (session, sign_in) = self.known(SESSION)?;
        Ok(session.map(|session| Sent { session, sign_in }))
    }

    /// The secret, and the number of the sign-in at that moment.
    fn known(&self, account: &'static str) -> Result<(Option<String>, u64), String> {
        let mut secrets = self.secrets.lock().map_err(|e| e.to_string())?;
        if let Some(v) = secrets.known.get(account) {
            return Ok((v.clone(), secrets.sign_in));
        }
        let v = (self.read)(account)?;
        secrets.known.insert(account, v.clone());
        Ok((v, secrets.sign_in))
    }

    /// Returns it as the session it is, if it is one.
    fn set_secret(&self, account: &'static str, value: Option<&str>) -> Result<Sent, String> {
        let mut secrets = self.secrets.lock().map_err(|e| e.to_string())?;
        match (self.write)(account, value) {
            // Signed in all the same, until the program ends.
            Err(e) if account == SESSION && value.is_some() => {
                eprintln!("the Onshape session is kept in memory only: {e}");
            }
            result => result?,
        }
        secrets.known.insert(account, value.map(str::to_owned));
        if account == SESSION {
            secrets.sign_in += 1;
        }
        Ok(Sent {
            session: value.unwrap_or_default().to_owned(),
            sign_in: secrets.sign_in,
        })
    }

    fn settings(&self, app: &AppHandle) -> Result<AuthSettings, String> {
        let stored = load_stored(app)?;
        Ok(AuthSettings {
            mode: stored.mode,
            has_api_keys: self.secret(ACCESS_KEY)?.is_some() && self.secret(SECRET_KEY)?.is_some(),
            username: stored.username,
            has_password: self.secret(PASSWORD)?.is_some(),
            has_session: self.secret(SESSION)?.is_some(),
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
    // Nothing signs in with half of the old and half of the new sign-in, and
    // nothing that started before can pass for a test of the new one.
    let mut gate = auth.login.lock().await;
    let mut stored = load_stored(&app)?;
    let mode_changed = stored.mode != input.mode;
    stored.mode = input.mode;
    let mut credentials_changed = false;
    if let Some(u) = &input.username {
        credentials_changed |= u.trim() != stored.username;
        stored.username = u.trim().to_owned();
    }
    save_stored(&app, &stored)?;
    app.state::<Onshape>().start_over();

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
    let test = input.mode == AuthMode::Password && (credentials_changed || mode_changed);
    if mode_changed && input.mode == AuthMode::ApiKey {
        auth.set_secret(SESSION, None)?;
    }
    let from_store = || load_stored(&app);
    let count = counter(&app);
    auth.saved(&mut gate, &host(&from_store, &count)?, test)
        .await?;
    app.state::<Checks>().start_over();
    auth.settings(&app)
}

fn counter(app: &AppHandle) -> impl Fn() + Sync + '_ {
    || app.state::<Onshape>().count_request(app)
}

fn host<'a>(
    stored: &'a (dyn Fn() -> Result<StoredAuth, String> + Sync),
    count: &'a (dyn Fn() + Sync),
) -> Result<Host<'a>, String> {
    Ok(Host {
        stored,
        login_url: crate::onshape::api_url(LOGIN)?,
        count,
    })
}

// ---------- store ----------

pub fn mode(app: &AppHandle) -> Result<AuthMode, String> {
    Ok(load_stored(app)?.mode)
}

fn load_stored(app: &AppHandle) -> Result<StoredAuth, String> {
    let store = settings::store(app)?;
    Ok(store
        .get(STORE_KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

fn save_stored(app: &AppHandle, stored: &StoredAuth) -> Result<(), String> {
    let store = settings::store(app)?;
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
    let service = SERVICE.get().map_or(KEYRING_SERVICE, String::as_str);
    keyring::Entry::new(service, account).map_err(|e| e.to_string())
}

/// The sign-in to a made-up Onshape is made up too, and stays out of the real store.
static MADE_UP: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

fn made_up() -> Option<MutexGuard<'static, BTreeMap<String, String>>> {
    crate::onshape::stand_in()?;
    Some(MADE_UP.lock().unwrap_or_else(|e| e.into_inner()))
}

fn set(account: &str, value: &str) -> Result<(), String> {
    if let Some(mut secrets) = made_up() {
        secrets.insert(account.into(), value.into());
        return Ok(());
    }
    entry(account)?
        .set_password(value)
        .map_err(|e| format!("saving {account} to the credential store: {e}"))
}

fn get(account: &str) -> Result<Option<String>, String> {
    if let Some(secrets) = made_up() {
        return Ok(secrets.get(account).cloned());
    }
    match entry(account)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("reading {account} from the credential store: {e}")),
    }
}

fn delete(account: &str) -> Result<(), String> {
    if let Some(mut secrets) = made_up() {
        secrets.remove(account);
        return Ok(());
    }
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
        set(&format!("{account}.{i}"), c)?;
    }
    set(account, &chunks.len().to_string())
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
/// Cookie header. Cookies the server deletes (empty value) are skipped, and so
/// is the firewall's, which is kept apart from the session.
fn session_cookies(headers: &HeaderMap) -> String {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(str::trim)
        .filter(|p| {
            p.split_once('=')
                .is_some_and(|(k, v)| !k.is_empty() && !v.is_empty() && k != waf::TOKEN_COOKIE)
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
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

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

    const EXPIRED: &str = "on=expired";

    /// An `Auth` with an email and a password, and a server that answers its
    /// sign-ins. Nothing of it touches the credential store.
    struct Fake {
        auth: Auth,
        url: reqwest::Url,
        /// The passwords it was asked to sign in with.
        asked: Arc<Mutex<Vec<String>>>,
        /// The next answers, with or without a body; the last one stays.
        /// "" does not answer at all.
        answers: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn new(session: Option<&str>, answers: &[&str]) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let asked = Arc::new(Mutex::new(vec![]));
            let answers: Vec<String> = answers.iter().map(|s| s.to_string()).collect();
            let answers = Arc::new(Mutex::new(answers));
            let (log, next) = (asked.clone(), answers.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let (log, next) = (log.clone(), next.clone());
                    std::thread::spawn(move || answer(stream.unwrap(), &log, &next));
                }
            });
            crate::onshape::http_client(); // sets up what every client needs
            let client = reqwest::Client::builder()
                .no_proxy()
                .read_timeout(Duration::from_millis(300))
                .build()
                .unwrap();
            let mut auth = Auth::new(client);
            auth.read = |_| Ok(None);
            auth.write = |_, _| Ok(());
            auth.set_secret(PASSWORD, Some("one")).unwrap();
            auth.set_secret(SESSION, session).unwrap();
            let url = format!("http://127.0.0.1:{port}/").parse().unwrap();
            Self {
                auth,
                url,
                asked,
                answers,
            }
        }

        fn will_answer(&self, answer: &str) {
            *self.answers.lock().unwrap() = vec![answer.into()];
        }

        fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }

        fn host(&self) -> Host<'_> {
            Host {
                stored: &|| {
                    Ok(StoredAuth {
                        mode: AuthMode::Password,
                        username: "made@up.example".into(),
                    })
                },
                login_url: self.url.clone(),
                count: &|| (),
            }
        }

        /// A request that is taken with any session but `EXPIRED`.
        async fn request(&self) -> Result<(), String> {
            let mut tries = Tries::default();
            loop {
                let sent = match self.auth.session()? {
                    Some(s) => s,
                    None => self.auth.renew(&self.host(), None).await?,
                };
                if sent.session != EXPIRED {
                    return Ok(());
                }
                if !self.turned_down(401, &sent, &mut tries).await? {
                    return Err("401".into());
                }
            }
        }

        async fn turned_down(
            &self,
            status: u16,
            sent: &Sent,
            tries: &mut Tries,
        ) -> Result<bool, String> {
            let status = StatusCode::from_u16(status).unwrap();
            self.auth
                .turned_down(&self.host(), status, Some(sent), tries)
                .await
        }

        async fn save(&self, password: &str) -> Result<(), String> {
            let mut gate = self.auth.login.lock().await;
            self.auth.set_secret(PASSWORD, Some(password))?;
            self.auth.saved(&mut gate, &self.host(), true).await
        }

        /// How long until it may sign in again, and then lets that pass.
        async fn time_passes(&self) -> u64 {
            let mut gate = self.auth.login.lock().await;
            let (until, _) = gate.wait.take().expect("nothing to wait for");
            (until - Instant::now()).as_secs().div_ceil(60)
        }
    }

    fn answer(mut stream: TcpStream, log: &Mutex<Vec<String>>, next: &Mutex<Vec<String>>) {
        let mut text = String::new();
        let mut buf = [0; 4096];
        while !text.ends_with('}') {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "half a request: {text}");
            text += std::str::from_utf8(&buf[..n]).unwrap();
        }
        let body: serde_json::Value =
            serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap();
        let number = {
            let mut log = log.lock().unwrap();
            log.push(body["password"].as_str().unwrap().to_string());
            log.len()
        };
        let answer = {
            let mut next = next.lock().unwrap();
            if next.len() > 1 {
                next.remove(0)
            } else {
                next[0].clone()
            }
        };
        if answer.is_empty() {
            std::thread::sleep(Duration::from_secs(1));
            return;
        }
        let answer = answer.replace('#', &number.to_string());
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        // A little late, so that others wait for the lock meanwhile.
        std::thread::sleep(Duration::from_millis(50));
        let _ = write!(
            stream,
            "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            head.trim_end(),
            body.len()
        );
    }

    fn signed_in() -> String {
        "200 OK\r\nSet-Cookie: on=new#; Path=/\r\n".into()
    }

    fn refusal() -> String {
        "401 Unauthorized\r\n\r\n{}".into()
    }

    #[tokio::test]
    async fn a_refused_password_is_sent_once() {
        for status in ["401 Unauthorized", "403 Forbidden", "400 Bad Request"] {
            let f = Fake::new(Some(EXPIRED), &[&format!("{status}\r\n\r\n{{}}")]);
            let many = futures_util::future::join_all((0..10).map(|_| f.request())).await;
            assert!(many.iter().all(|r| r.is_err()));
            for _ in 0..5 {
                let e = f.request().await.unwrap_err();
                assert!(e.contains("until you save them in Settings"), "{e}");
            }
            assert!(f.auth.refused());
            f.auth.login.lock().await.wait = None; // a day later, say
            f.request().await.unwrap_err();
            assert_eq!(f.asked(), 1);
        }
    }

    #[tokio::test]
    async fn only_a_refusal_blocks_for_good() {
        let challenge = format!(
            "202 Accepted\r\n{}: challenge\r\nSet-Cookie: x=y",
            waf::ACTION_HEADER
        );
        let captcha = format!(
            "405 Not Allowed\r\n{}: captcha\r\n\r\nno",
            waf::ACTION_HEADER
        );
        for answer in [
            "503 Unavailable",
            "429 Too Many\r\n\r\n{}",
            "408 Timeout",
            "402 Payment Required\r\n\r\n{}",
            "403 Forbidden\r\n\r\n <html>firewall</html>",
            "200 OK\r\nSet-Cookie: aws-waf-token=t",
            &challenge,
            &captcha,
            "",
        ] {
            let f = Fake::new(None, &[answer]);
            f.request().await.unwrap_err();
            assert_eq!(f.auth.session().unwrap(), None, "{answer}");
            assert!(!f.auth.refused(), "{answer}");
            let e = f.request().await.unwrap_err();
            assert!(e.contains("in 5 min"), "{answer}: {e}");
            assert_eq!(f.asked(), 1, "{answer}");
            f.will_answer(&signed_in());
            assert_eq!(f.time_passes().await, 5, "{answer}");
            f.request().await.unwrap();
            assert_eq!(f.asked(), 2, "{answer}");
        }
    }

    #[tokio::test]
    async fn a_session_that_cannot_be_stored_still_works() {
        let mut f = Fake::new(None, &[&signed_in()]);
        f.auth.write = |_, value| value.map_or(Ok(()), |_| Err("locked".into()));
        f.request().await.unwrap();
        f.request().await.unwrap();
        assert_eq!(f.asked(), 1);
        assert!(f.auth.set_secret(PASSWORD, Some("two")).is_err());
    }

    #[tokio::test]
    async fn nothing_was_sent_without_a_connection() {
        let mut f = Fake::new(None, &[&signed_in()]);
        // Windows tries for two seconds.
        f.auth.client = crate::onshape::http_client();
        let url = std::mem::replace(&mut f.url, "http://127.0.0.1:1/".parse().unwrap());
        f.request().await.unwrap_err();
        f.url = url;
        f.request().await.unwrap();
    }

    #[tokio::test]
    async fn one_expired_session_is_one_sign_in() {
        let f = Fake::new(Some(EXPIRED), &[&signed_in()]);
        let old = f.auth.session().unwrap().unwrap();
        let (a, b) = tokio::join!(f.request(), f.request());
        a.and(b).unwrap();
        // The answer to a third one, sent before that, comes only now.
        let mut tries = Tries::default();
        assert!(f.turned_down(401, &old, &mut tries).await.unwrap());
        assert!(!tries.signed_in);
        let mut late = HeaderMap::new();
        late.insert("set-cookie", HeaderValue::from_static("on=late"));
        f.auth.note_response_cookies(&late, Some(&old));
        assert_eq!(f.auth.session().unwrap().unwrap().session, "on=new1");
        assert_eq!(f.asked(), 1);
    }

    #[tokio::test]
    async fn a_rotated_cookie_is_no_reason_to_sign_in() {
        let f = Fake::new(Some("on=1"), &[&signed_in()]);
        let mut sent = f.auth.session().unwrap().unwrap();
        let mut tries = Tries::default();
        for i in 2..=4 {
            let mut headers = HeaderMap::new();
            headers.insert("set-cookie", format!("on={i}").parse().unwrap());
            f.auth.note_response_cookies(&headers, Some(&sent));
            assert!(f.turned_down(401, &sent, &mut tries).await.unwrap());
            sent = f.auth.session().unwrap().unwrap();
            assert_eq!(sent.session, format!("on={i}"));
        }
        assert_eq!(f.asked(), 0);
        // It has ended all the same: that still renews it, once.
        assert!(f.turned_down(401, &sent, &mut tries).await.unwrap());
        assert_eq!(f.asked(), 1);
        let sent = f.auth.session().unwrap().unwrap();
        assert!(!f.turned_down(401, &sent, &mut tries).await.unwrap());
        assert_eq!(f.asked(), 1);
    }

    #[tokio::test]
    async fn it_signs_in_again_by_itself_after_a_while() {
        let f = Fake::new(Some(EXPIRED), &[&signed_in()]);
        f.request().await.unwrap();
        f.auth.set_secret(SESSION, Some(EXPIRED)).unwrap();
        let e = f.request().await.unwrap_err();
        assert!(e.contains("in 5 min"), "{e}");
        // One document may be refused with a good session.
        let sent = f.auth.session().unwrap().unwrap();
        let one = f.turned_down(403, &sent, &mut Tries::default()).await;
        assert_eq!(one, Ok(false));
        assert_eq!(f.asked(), 1);
        assert_eq!(f.time_passes().await, 5);
        f.request().await.unwrap();
        assert_eq!(f.asked(), 2);
    }

    #[tokio::test]
    async fn saving_is_always_a_new_try() {
        let f = Fake::new(Some(EXPIRED), &[&refusal()]);
        f.request().await.unwrap_err();
        f.save("two").await.unwrap_err();
        assert!(f.auth.refused());
        f.request().await.unwrap_err();
        assert_eq!(f.asked(), 2);
        f.will_answer(&signed_in());
        f.save("three").await.unwrap();
        assert!(!f.auth.refused());
        f.request().await.unwrap();
        // Refused, and saved again as it is.
        f.auth.login.lock().await.refused = true;
        let mut gate = f.auth.login.lock().await;
        f.auth.saved(&mut gate, &f.host(), false).await.unwrap();
        f.auth.saved(&mut gate, &f.host(), false).await.unwrap();
        drop(gate);
        // Also right after another sign-in, and although there is a session.
        f.will_answer(&refusal());
        f.save("four").await.unwrap_err();
        f.request().await.unwrap_err();
        assert_eq!(
            *f.asked.lock().unwrap(),
            ["one", "two", "three", "three", "four"]
        );
    }

    #[tokio::test]
    async fn a_new_password_is_tested_although_the_old_one_just_signed_in() {
        let f = Fake::new(Some(EXPIRED), &[&signed_in(), &refusal()]);
        let (old, new) = tokio::join!(f.request(), f.save("typo"));
        old.unwrap();
        new.unwrap_err();
        assert_eq!(f.auth.session().unwrap(), None);
        assert_eq!(*f.asked.lock().unwrap(), ["one", "typo"]);
    }

    #[test]
    fn signing_in_with_the_account_is_the_default() {
        let s: StoredAuth = serde_json::from_value(json!({})).unwrap();
        assert_eq!(s.mode, AuthMode::Password);
        let s: StoredAuth =
            serde_json::from_value(json!({ "mode": "apiKey", "username": "a@b" })).unwrap();
        assert_eq!(s.mode, AuthMode::ApiKey);
        assert_eq!(s.username, "a@b");
    }
}
