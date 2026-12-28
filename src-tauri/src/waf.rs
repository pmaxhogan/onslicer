//! AWS WAF in front of Onshape challenges the export endpoints (part studio
//! STL, assembly translations) for every client that is not a browser: the
//! request comes back as an empty 202 with `x-amzn-waf-action: challenge` (a
//! silent JavaScript check) or `captcha`, whatever the user agent or session.
//! API-key requests skip it, but those are metered and can run out (402).
//!
//! A browser that passes the check gets an `aws-waf-token` cookie for the
//! host, and the token works from any client. So on a challenge a webview
//! window opens on a challenged URL of that host, the check runs in it (shown
//! to the user only when it does not finish on its own within a few seconds,
//! or right away for a CAPTCHA), and its token is read from the webview's
//! cookie store. The token lives in memory only; it is short-lived.

use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, SET_COOKIE};
use reqwest::{Response, StatusCode, Url};
use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::webview::Cookie;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::embedded;

pub const TOKEN_COOKIE: &str = "aws-waf-token";
const LABEL: &str = "onshape-check";
/// A silent challenge usually finishes in a second or two in the hidden
/// window; past this the window is shown so the user can see what is going on.
const SHOW_AFTER: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(250);
/// IDs of nothing, for a URL the WAF challenges without touching any data:
/// behind the check it answers 401 or 404.
const PROBE_ID: &str = "0123456789abcdef01234567";

/// Says that an answer comes from the WAF and what it wants.
pub const ACTION_HEADER: &str = "x-amzn-waf-action";

/// What the WAF wants, when `res` is a WAF challenge rather than a real answer.
pub fn action(res: &Response) -> Option<String> {
    if res.status() != StatusCode::ACCEPTED {
        return None;
    }
    res.headers()
        .get(ACTION_HEADER)
        .map(|v| v.to_str().unwrap_or("").to_ascii_lowercase())
}

/// A refreshed token the WAF set on a response, if any.
pub fn token_from_response(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next()?.trim().split_once('='))
        .find(|(k, v)| *k == TOKEN_COOKIE && !v.is_empty())
        .map(|(_, v)| v.to_owned())
}

/// The URL the check runs on: an export URL on the challenged host. GET, so
/// the page can load it, and pointing at no document.
pub fn probe_url(challenged: &Url) -> Result<Url, String> {
    let host = challenged
        .host_str()
        .ok_or("the challenged URL has no host")?;
    Url::parse(&format!(
        "https://{host}/api/v6/partstudios/d/{PROBE_ID}/w/{PROBE_ID}/e/{PROBE_ID}/stl"
    ))
    .map_err(|e| format!("bad security check URL: {e}"))
}

/// The WAF token in the webview's cookie store. Reading cookies must not
/// happen on the main thread (WebView2 deadlock); `solve` runs on the async
/// runtime.
fn webview_token(window: &WebviewWindow, url: &Url) -> Option<String> {
    // On macOS wry's cookies_for_url wants the cookie's domain to equal the
    // host, which drops the token when it is set for all of .onshape.com.
    let cookies = if cfg!(target_os = "macos") {
        window.cookies()
    } else {
        window.cookies_for_url(url.clone())
    };
    let host = url.host_str()?;
    cookies
        .ok()?
        .iter()
        .find(|c| {
            c.name() == TOKEN_COOKIE
                && !c.value().is_empty()
                && c.domain().is_none_or(|d| domain_matches(d, host))
        })
        .map(|c| c.value().to_owned())
}

/// Whether a cookie of `domain` is sent to `host`.
fn domain_matches(domain: &str, host: &str) -> bool {
    let domain = domain.trim_start_matches('.');
    host.strip_suffix(domain)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Whether a token cookie set for all of .onshape.com is found in a webview.
/// Uses a dummy in a private window, so no stored cookie is touched.
pub async fn cookie_selfcheck(app: &AppHandle) -> Result<String, String> {
    let blank = Url::parse("about:blank").map_err(|e| e.to_string())?;
    let window = WebviewWindowBuilder::new(app, "waf-selftest", WebviewUrl::External(blank))
        .incognito(true)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    let cookie = Cookie::build((TOKEN_COOKIE, "selftest"))
        .domain(".onshape.com")
        .path("/")
        .secure(true)
        .build();
    let url = Url::parse(crate::onshape::BASE).map_err(|e| e.to_string())?;
    let mut found = None;
    if let Err(e) = window.set_cookie(cookie) {
        let _ = window.destroy();
        return Err(format!("cannot set a cookie: {e}"));
    }
    for _ in 0..10 {
        found = webview_token(&window, &url);
        if found.is_some() {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    let _ = window.destroy();
    match found.as_deref() {
        Some("selftest") => Ok("found the dummy token".into()),
        other => Err(format!("expected the dummy token, found {other:?}")),
    }
}

/// The selftest's WAF check, which needs no account: a request that is
/// challenged must get through with a solved token. Onshape does not
/// challenge every request, and then there is nothing to check.
pub async fn selfcheck(app: &AppHandle, client: &reqwest::Client) -> Result<String, String> {
    let url = probe_url(&Url::parse(crate::onshape::BASE).map_err(|e| e.to_string())?)?;
    let get = |cookie: Option<String>| {
        let mut req = client.get(url.clone());
        if let Some(c) = cookie {
            req = req.header(reqwest::header::COOKIE, c);
        }
        async { req.send().await.map_err(|e| e.to_string()) }
    };
    let first = get(None).await?;
    let Some(wants) = action(&first) else {
        return Ok(format!(
            "SKIPPED: not challenged ({}), so the check itself did not run",
            first.status()
        ));
    };
    let started = Instant::now();
    let token = solve(app, &url, wants == "captcha", None, false).await?;
    let took = started.elapsed().as_secs_f32();
    let second = get(Some(format!("{TOKEN_COOKIE}={token}"))).await?;
    match action(&second) {
        None => Ok(format!(
            "{wants} solved in {took:.1} s, then {}",
            second.status()
        )),
        Some(again) => Err(format!("still challenged ({again}) after {took:.1} s")),
    }
}

/// Runs the check in a webview and returns the new token. `stale` is the
/// token the WAF just turned down; the webview's cookie store may still hold
/// it, so it does not count as an answer. `clicked`: the user asked for the
/// window just now, so it comes to the front.
pub async fn solve(
    app: &AppHandle,
    challenged: &Url,
    captcha: bool,
    stale: Option<&str>,
    clicked: bool,
) -> Result<String, String> {
    let url = probe_url(challenged)?;
    if let Some(old) = app.get_webview_window(LABEL) {
        let _ = old.destroy();
    }
    let mut window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url.clone()));
    if let Some(dir) = embedded::data_dir(app) {
        // On Windows; else its files go to the user's profile. macOS ignores it.
        window = window.data_directory(dir.join("browser"));
    }
    let window = window
        .title("onslicer - Onshape security check")
        .inner_size(520.0, 680.0)
        .center()
        .visible(captcha)
        // macOS slows down the scripts of a window that is not on screen.
        .background_throttling(BackgroundThrottlingPolicy::Disabled)
        .build()
        .map_err(|e| format!("could not open the Onshape security check: {e}"))?;
    if clicked {
        // In another program, which is in front (`web_check_here`).
        let _ = window.set_focus();
    }
    let started = Instant::now();
    let mut shown = captcha;
    let result = loop {
        tokio::time::sleep(POLL).await;
        if app.get_webview_window(LABEL).is_none() {
            break Err(
                "the Onshape security check was closed before it finished - try again".into(),
            );
        }
        if let Some(token) = webview_token(&window, &url).filter(|t| Some(t.as_str()) != stale) {
            break Ok(token);
        }
        let elapsed = started.elapsed();
        if elapsed > SHOW_AFTER && !shown {
            shown = true;
            // Shown, not focused: with auto-save this can run while the user
            // types elsewhere. A CAPTCHA window is visible (and focused) from
            // the start.
            let _ = window.show();
        }
        if elapsed > TIMEOUT {
            break Err("the Onshape security check timed out - try again".into());
        }
    };
    let _ = window.destroy();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    /// The engine is behind the program that the user has just clicked in, and does not come
    /// to the front by itself (`at_start` in lib.rs). Only a look at the screen could tell,
    /// so this reads the order of the calls.
    #[test]
    fn only_a_window_that_was_clicked_for_comes_to_the_front() {
        let code = include_str!("waf.rs").split("mod tests").next().unwrap();
        let (_, solve) = code.split_once("pub async fn solve(").unwrap();
        let at = |call: &str| solve.find(call).unwrap_or_else(|| panic!("no {call}"));
        assert_eq!(code.matches(".set_focus()").count(), 1);
        assert!(at(".build()") < at("if clicked {"));
        assert!(at("if clicked {") < at(".set_focus()"));
        assert!(at(".set_focus()") < at("let started"));
        // In the engine, `solve` is only for the button: Onshape's own question goes to the
        // program around it.
        let asks = include_str!("onshape.rs");
        assert_eq!(asks.matches("waf::solve(").count(), 1);
        assert!(asks.contains("None => waf::solve(") && asks.contains("used, false).await?"));
        let button = include_str!("bridge.rs");
        assert_eq!(button.matches("waf::solve(").count(), 1);
        assert!(button.contains("waf::solve(app, &url, true, None, true)"));
        assert_eq!(code.matches(" solve(app, ").count(), 1);
        assert!(code.contains("None, false).await?"), "the selftest");
    }

    #[test]
    fn probe_url_keeps_the_host_and_points_at_no_document() {
        let u = probe_url(&Url::parse("https://cad.onshape.com/api/v6/translations/x").unwrap())
            .unwrap();
        assert_eq!(
            u.as_str(),
            format!(
                "https://cad.onshape.com/api/v6/partstudios/d/{PROBE_ID}/w/{PROBE_ID}/e/{PROBE_ID}/stl"
            )
        );
    }

    #[test]
    fn cookie_domains_cover_their_subdomains_only() {
        assert!(domain_matches("cad.onshape.com", "cad.onshape.com"));
        assert!(domain_matches(".onshape.com", "cad.onshape.com"));
        assert!(domain_matches("onshape.com", "cad.onshape.com"));
        assert!(!domain_matches("shape.com", "cad.onshape.com"));
        assert!(!domain_matches("eu.onshape.com", "cad.onshape.com"));
    }

    #[test]
    fn token_from_response_reads_only_the_waf_cookie() {
        let mut h = HeaderMap::new();
        for v in [
            "on=abc; Path=/",
            "aws-waf-token=t0k=en; Domain=.onshape.com; Secure",
        ] {
            h.append(SET_COOKIE, HeaderValue::from_str(v).unwrap());
        }
        assert_eq!(token_from_response(&h).as_deref(), Some("t0k=en"));
        let mut h = HeaderMap::new();
        h.append(
            SET_COOKIE,
            HeaderValue::from_static("aws-waf-token=; Max-Age=0"),
        );
        assert_eq!(token_from_response(&h), None);
    }
}
