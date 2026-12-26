//! Non-secret settings in the tauri-plugin-store file `settings.json` (in the
//! app data dir). Only individual keys are read and written; the file also
//! holds the `auth` and `slicers` sections owned by those modules.

use std::sync::Arc;
use std::time::SystemTime;

use tauri::{AppHandle, Wry};
use tauri_plugin_store::{Store, StoreExt};

use crate::data;

pub const SETTINGS_FILE: &str = "settings.json";
pub const API_CALLS_TOTAL: &str = "apiCallsTotal";
pub const API_CALLS_SINCE: &str = "apiCallsSince";
/// Calls made with API keys, per day (`quota::CallLog`).
pub const API_KEY_CALLS: &str = "apiKeyCalls";
/// The day (as in `API_KEY_CALLS`) Onshape last refused a key call because the
/// limit is used up; gone once one gets through.
pub const API_LIMIT_HIT_ON: &str = "apiLimitHitOn";
/// Requests to Onshape in the last days (`quota::RequestLog`).
pub const REQUESTS: &str = "requests";
/// Calls a year the Onshape plan allows with API keys.
pub const API_CALL_LIMIT: &str = "apiCallLimit";
/// Re-export changed tracked files on their own while the app is open.
pub const AUTO_SAVE: &str = "autoSave";
/// Pictures of the parts on the page where a project is made; on if not set.
pub const SEND_PICTURES: &str = "sendPictures";

pub fn store(app: &AppHandle) -> Result<Arc<Store<Wry>>, String> {
    app.store(data::app_data_dir(app)?.join(SETTINGS_FILE))
        .map_err(|e| format!("cannot open {SETTINGS_FILE}: {e}"))
}

/// Writes pending changes now instead of on the autosave debounce.
pub fn flush(app: &AppHandle) -> Result<(), String> {
    store(app)?
        .save()
        .map_err(|e| format!("cannot save {SETTINGS_FILE}: {e}"))
}

/// UTC time as ISO 8601 with milliseconds, like JS toISOString().
pub fn iso(t: SystemTime) -> String {
    humantime::format_rfc3339_millis(t).to_string()
}

pub fn now_iso() -> String {
    iso(SystemTime::now())
}
