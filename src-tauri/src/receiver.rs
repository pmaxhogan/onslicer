//! What the user points at in Onshape: the right-click item "Send to Onslicer"
//! opens an address on this computer that says which tab, part and
//! configuration it was used on. A pasted link of a tab says the same.
//!
//! Any web page can open that address, so it only fills in the send screen:
//! no project or export is written until the user confirms there, and one at a
//! time: what comes while another one is open is dropped. To show it, the page
//! reads the document's tabs and parts; with API keys, whose calls are limited,
//! only after a click.
//! Onshape also adds who the user is, which is neither used nor logged.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use reqwest::Url;
use serde::Serialize;
use tokio::net::TcpListener;

use crate::model::{check_id, part_file_id};
use crate::server;

/// Part of the addresses registered with Onshape.
const PORT: u16 = 47631;
const SITE: &str = "https://cad.onshape.com";
const MAX_CONNECTIONS: usize = 16;
/// Another copy of the app may have the port and end some time.
const TRY_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 30_000 });

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    pub document_id: String,
    pub workspace_id: String,
    pub element_id: String,
    pub part_id: Option<String>,
    /// The encoded string, "" for a tab without inputs. None: not known, as
    /// Onshape does not say it for what is picked in an assembly.
    pub configuration: Option<String>,
    pub instance: Option<Instance>,
}

/// A part picked in an assembly.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    /// The tab that was open.
    pub element_id: String,
    /// Its id in the list of `assembly_items`.
    pub item_id: String,
}

/// Only %XX: ids can have a "+", which form decoding makes a space.
fn percent_decode(text: &str) -> Option<String> {
    let mut out = vec![];
    let mut rest = text.as_bytes();
    while let Some((&b, after)) = rest.split_first() {
        rest = after;
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hex = std::str::from_utf8(rest.get(..2)?).ok()?;
        out.push(u8::from_str_radix(hex, 16).ok()?);
        rest = &rest[2..];
    }
    String::from_utf8(out).ok()
}

/// A parameter, unless it is missing or a placeholder that Onshape left as it
/// is ("{$configuration}").
fn parameter(query: &str, name: &str) -> Result<Option<String>, String> {
    let pairs = query.split('&').filter_map(|p| p.split_once('='));
    let Some((_, value)) = pairs.into_iter().find(|(n, _)| *n == name) else {
        return Ok(None);
    };
    let value = percent_decode(value).ok_or("The address is damaged.")?;
    Ok((!value.starts_with("{$")).then_some(value))
}

/// Part and instance ids can have more than letters and digits.
fn loose_id(id: &str, max: usize) -> bool {
    let odd = |b: u8| !b.is_ascii_alphanumeric() && !b"/+-_=.".contains(&b);
    !id.is_empty() && id.len() <= max && !id.bytes().any(odd)
}

fn pick(
    document_id: String,
    wvm: &str,
    workspace_id: String,
    element_id: String,
) -> Result<Pick, String> {
    if wvm != "w" {
        return Err("That is a saved version of the document. Open the document itself.".into());
    }
    for (what, id) in [
        ("document", &document_id),
        ("workspace", &workspace_id),
        ("tab", &element_id),
    ] {
        check_id(what, id).map_err(|_| "The address is not one of an Onshape tab.")?;
    }
    Ok(Pick {
        document_id,
        workspace_id,
        element_id,
        part_id: None,
        configuration: None,
        instance: None,
    })
}

/// The query of the right-click item's address.
fn read_query(query: &str) -> Result<Pick, String> {
    let get = |name: &str| parameter(query, name);
    if get("server")?.is_some_and(|s| s.trim_end_matches('/') != SITE) {
        return Err(format!("Only documents on {SITE} can be used."));
    }
    let need = |name: &str| get(name).map(Option::unwrap_or_default);
    let mut out = pick(need("d")?, &need("wv")?, need("wvid")?, need("e")?)?;
    out.part_id = get("p")?.filter(|p| !p.is_empty());
    out.configuration = get("c")?;
    if out.part_id.as_ref().is_some_and(|p| !loose_id(p, 64)) {
        return Err("The address has a bad part id.".into());
    }
    if out.configuration.as_ref().is_some_and(|c| c.len() > 4000) {
        return Err("The address is too long.".into());
    }
    // Without a part it is a subassembly, which has a tab of its own.
    if let (Some(_), Some(tab), Some(path)) =
        (&out.part_id, get("tabElementId")?, get("occurrencePath")?)
    {
        if tab != out.element_id && check_id("tab", &tab).is_ok() && loose_id(&path, 1000) {
            out.instance = Some(Instance {
                element_id: tab,
                item_id: part_file_id(&path.replace('.', "/")),
            });
        }
    }
    Ok(out)
}

/// The address of a tab, copied from the browser.
pub fn read_link(text: &str) -> Result<Pick, String> {
    const NOT_A_TAB: &str = "That is not the link of a tab in an Onshape document.";
    let url = Url::parse(text.trim()).map_err(|_| NOT_A_TAB)?;
    if url.origin().ascii_serialization() != SITE {
        return Err(format!("Only links that start with {SITE} can be used."));
    }
    let path: Vec<&str> = url.path().trim_matches('/').split('/').collect();
    let ["documents", document, wvm, workspace, "e", element] = path[..] else {
        return Err(NOT_A_TAB.into());
    };
    let mut out = pick(document.into(), wvm, workspace.into(), element.into())?;
    out.configuration = parameter(url.query().unwrap_or_default(), "configuration")?;
    Ok(out)
}

/// What became of a pick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Received {
    Shown,
    /// No page is there yet to show it.
    Waits,
    /// An earlier one is not finished.
    Dropped,
    TooSoon,
}

type Receive = Arc<dyn Fn(Pick) -> Received + Send + Sync>;

fn answer(status: StatusCode, title: &str, text: &str) -> Response {
    // Fixed texts only: nothing of the address goes in here.
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font:16px system-ui;margin:15vh auto;max-width:30em;\
         padding:0 1em;text-align:center;color-scheme:light dark}}</style>\
         <h1>{title}</h1><p>{text}</p>"
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (status, headers, body).into_response()
}

fn refused(status: StatusCode, why: &str) -> Response {
    answer(status, "Not sent", why)
}

/// Somebody went to the address, and not a page that loads it as a picture or
/// a script or ahead of time, and not through another host name.
fn opened(method: &Method, headers: &HeaderMap, port: u16) -> bool {
    let is = |name: &str, wanted: &[&str]| {
        headers
            .get(name)
            .is_some_and(|v| wanted.iter().any(|w| v.as_bytes() == w.as_bytes()))
    };
    let hosts = ["localhost", "127.0.0.1", "[::1]"].map(|h| format!("{h}:{port}"));
    let ahead = ["sec-purpose", "purpose", "x-purpose", "x-moz"];
    method == Method::GET
        && !ahead.iter().any(|name| headers.contains_key(*name))
        && is("host", &hosts.each_ref().map(String::as_str))
        && is("sec-fetch-mode", &["navigate"])
        && is("sec-fetch-dest", &["document"])
}

async fn send(State((receive, port)): State<(Receive, u16)>, request: Request) -> Response {
    if !opened(request.method(), request.headers(), port) {
        return refused(StatusCode::FORBIDDEN, "Use the menu item in Onshape.");
    }
    match read_query(request.uri().query().unwrap_or_default()) {
        Ok(pick) => {
            let sent = |text| answer(StatusCode::OK, "Sent to Onslicer", text);
            match receive(pick) {
                Received::Shown => sent("Go on in the app. You can close this tab."),
                Received::Waits => {
                    sent("Open the Onshape tab in the app to go on. You can close this tab.")
                }
                Received::Dropped => refused(
                    StatusCode::CONFLICT,
                    "What you sent before is still open in the app. Finish or close it \
                         there, then send this again.",
                ),
                Received::TooSoon => refused(
                    StatusCode::TOO_MANY_REQUESTS,
                    "That was too soon after the last one. Wait a minute, then send this again.",
                ),
            }
        }
        Err(why) => refused(StatusCode::BAD_REQUEST, &why),
    }
}

async fn serve(listener: TcpListener, port: u16, receive: Receive) {
    let app = Router::new()
        .route("/send", get(send))
        .route(
            "/oauth",
            get(|| async { answer(StatusCode::OK, "Onslicer", "This address is not used.") }),
        )
        .fallback(|| async { refused(StatusCode::NOT_FOUND, "There is nothing here.") })
        .with_state((receive, port));
    server::serve_app(listener, app, MAX_CONNECTIONS).await;
}

/// Whether an address of this computer is missing, not taken.
fn not_there(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::AddrNotAvailable || e.kind() == ErrorKind::Unsupported
}

/// Listens on both addresses "localhost" can mean, as soon as they are free.
/// The browser takes either, so the menu item only works for sure with both.
/// `problem` gets what is wrong, and None once nothing is.
pub fn start(
    receive: impl Fn(Pick) -> Received + Send + Sync + 'static,
    problem: impl Fn(Option<String>) + Send + Sync + 'static,
) {
    // Another port is for tests.
    let port = std::env::var("ONSLICER_SEND_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(PORT);
    tauri::async_runtime::spawn(listen(port, Arc::new(receive), problem));
}

async fn listen(port: u16, receive: Receive, problem: impl Fn(Option<String>) + Send + 'static) {
    let mut missing = vec![
        IpAddr::from(Ipv4Addr::LOCALHOST),
        IpAddr::from(Ipv6Addr::LOCALHOST),
    ];
    let mut said = false;
    loop {
        let mut taken = vec![];
        for ip in missing {
            match TcpListener::bind((ip, port)).await {
                Ok(listener) => {
                    tokio::spawn(serve(listener, port, receive.clone()));
                }
                // Then "localhost" cannot mean that one either.
                Err(e) if ip.is_ipv6() && not_there(&e) => {}
                Err(e) => {
                    if !said {
                        eprintln!("not listening for Onshape's menu item on {ip} port {port}: {e}");
                    }
                    taken.push(ip);
                }
            }
        }
        missing = taken;
        if missing.is_empty() {
            return if said {
                problem(None)
            };
        }
        if !said {
            said = true;
            problem(Some(format!(
                "Onshape's menu item does not work: another program, or a second window of \
                 this app, uses port {port}."
            )));
        }
        tokio::time::sleep(TRY_AGAIN).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::http::HeaderValue;

    use super::*;

    const IDS: &str = "d=d0c&wv=w&wvid=ab1&e=e1e";
    const ADDED: &str = "companyId=c&sessionCompanyId=c&server=https%3A%2F%2Fcad.onshape.com\
                         &userId=u&clientId=x&locale=en-US&theme=dark";

    #[test]
    fn a_tab_and_a_part_with_their_configuration() {
        let tab = read_query(&format!("{IDS}&c=Size%3DSmall&{ADDED}")).unwrap();
        assert_eq!(tab.document_id, "d0c");
        assert_eq!(tab.workspace_id, "ab1");
        assert_eq!(tab.element_id, "e1e");
        assert_eq!(tab.configuration.as_deref(), Some("Size=Small"));
        assert_eq!((tab.part_id, tab.instance), (None, None));
        let part = read_query(&format!("{IDS}&p=J+D/x&c=a%3D0.06%2Bmeter&{ADDED}")).unwrap();
        assert_eq!(part.part_id.as_deref(), Some("J+D/x"));
        assert_eq!(part.configuration.as_deref(), Some("a=0.06+meter"));
    }

    #[test]
    fn an_instance_is_found_in_the_open_assembly() {
        let c = "c=%7B$configuration%7D&microversionId=%7B$microversionId%7D";
        let path = "nodeId=Mb&occurrencePath=Ma/1.Mb";
        let query = format!("{IDS}&p=JHD&{c}&tabElementId=a5m&{path}&{ADDED}");
        let part = read_query(&query).unwrap();
        assert_eq!(part.configuration, None);
        let instance = part.instance.unwrap();
        assert_eq!(instance.element_id, "a5m");
        assert_eq!(instance.item_id, part_file_id("Ma/1/Mb"));
        // A subassembly is a tab.
        let sub = read_query(&format!("{IDS}&{c}&tabElementId=a5m&{path}")).unwrap();
        assert_eq!((sub.configuration, sub.instance), (None, None));
    }

    #[test]
    fn odd_addresses_are_refused() {
        for bad in [
            "",
            "d=d0c&wv=w&wvid=ab1",
            "d=../x&wv=w&wvid=ab1&e=e1e",
            "d=d0c&wv=v&wvid=ab1&e=e1e",
            "d={$documentId}&wv=w&wvid=ab1&e=e1e",
            "d=d0c&wv=w&wvid=ab1&e=e1e&p=%3Cb%3E",
            "d=d0c&wv=w&wvid=ab1&e=e1e&c=%zz",
            "d=d0c&wv=w&wvid=ab1&e=e1e&server=https%3A%2F%2Fcad.example.com",
        ] {
            assert!(read_query(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_link_from_the_browser() {
        let link = "https://cad.onshape.com/documents/d0c/w/ab1/e/e1e";
        let tab = read_link(&format!(" {link}?renderMode=0&configuration=Size%3DLarge ")).unwrap();
        assert_eq!(tab.element_id, "e1e");
        assert_eq!(tab.configuration.as_deref(), Some("Size=Large"));
        assert_eq!(read_link(link).unwrap().configuration, None);
        for bad in [
            "https://cad.onshape.com/documents/d0c",
            "https://cad.onshape.com/documents/d0c/v/ab1/e/e1e",
            "https://cad.onshape.com.example.com/documents/d0c/w/ab1/e/e1e",
            "http://cad.onshape.com/documents/d0c/w/ab1/e/e1e",
            "lid",
        ] {
            assert!(read_link(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn only_an_opened_address_counts() {
        let got: Arc<Mutex<Vec<Pick>>> = Arc::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = got.clone();
        let receive: Receive = Arc::new(move |p| {
            let mut got = to.lock().unwrap();
            if !got.is_empty() {
                return Received::Dropped;
            }
            got.push(p);
            Received::Shown
        });
        tokio::spawn(serve(listener, port, receive));
        let client = crate::onshape::http_client();
        // As a browser sends it after a click on a link, but for one header.
        let ask = |method: Method, path: &str, name: &'static str, value: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
            headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
            headers.remove(name);
            if let Some(value) = value {
                headers.insert(name, value.parse().unwrap());
            }
            let request = client.request(method, format!("http://127.0.0.1:{port}{path}"));
            let request = request.headers(headers);
            async move {
                let answer = request.send().await.unwrap();
                (answer.status().as_u16(), answer.text().await.unwrap())
            }
        };
        let get = |path: &str| ask(Method::GET, path, "accept", None);
        let send = format!("/send?{IDS}&c=&{ADDED}");
        for (name, value) in [
            ("host", Some("evil.example:47631")),
            ("sec-fetch-mode", Some("no-cors")),
            ("sec-fetch-mode", None),
            ("sec-fetch-dest", Some("iframe")),
            ("sec-fetch-dest", None),
            ("sec-purpose", Some("prefetch")),
            ("sec-purpose", Some("prefetch;prerender")),
            ("purpose", Some("prefetch")),
        ] {
            let (code, _) = ask(Method::GET, &send, name, value).await;
            assert_eq!(code, 403, "{name}: {value:?}");
        }
        assert_eq!(ask(Method::HEAD, &send, "accept", None).await.0, 403);
        assert_eq!(ask(Method::POST, &send, "accept", None).await.0, 405);
        assert_eq!(got.lock().unwrap().len(), 0);

        let (code, text) = get(&send).await;
        assert_eq!(code, 200);
        assert!(text.contains("Sent to Onslicer"));
        assert_eq!(got.lock().unwrap().len(), 1);
        let (code, text) = get(&send).await;
        assert_eq!(code, 409);
        assert!(!text.contains("Sent to Onslicer"));
        let (code, text) = get(&format!("/send?{IDS}&p=%3Cscript%3E")).await;
        assert_eq!(code, 400);
        assert!(!text.contains("script"));
        assert_eq!(get("/oauth?code=1").await.0, 200);
        assert_eq!(get("/api/health").await.0, 404);
        assert_eq!(got.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn one_address_that_somebody_else_has_is_a_problem() {
        // Not every computer has the other one.
        let Ok(other) = TcpListener::bind("[::1]:0").await else {
            return;
        };
        let port = other.local_addr().unwrap().port();
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let problem = move |p| tell.send(p).unwrap();
        tokio::spawn(listen(port, Arc::new(|_| Received::Shown), problem));
        let first = told.recv().await.unwrap().unwrap();
        assert!(first.contains(&port.to_string()), "{first}");
        drop(other);
        assert_eq!(told.recv().await.unwrap(), None);
        assert!(told.recv().await.is_none(), "and nothing more");
    }
}
