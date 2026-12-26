//! The built engine on a made-up Onshape: how many pictures it asks for once that
//! answers 402 or 429, and what its checks say. The sign-in is made up and stays in the engine's memory.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

const PNG: &[u8] = b"\x89PNG and so on";
const TOKEN: [&str; 2] = ["0123456789abcdef", "0123456789abcdef"];

#[derive(Default)]
struct Made {
    /// The pictures that were asked for.
    pictures: usize,
    /// Every address with this in it is answered with that status.
    refuse: Vec<(&'static str, u16)>,
    /// The Retry-After of a 429.
    wait: &'static str,
    /// Whether the list has "shared", too, as the one that changed last.
    listed: bool,
    /// Whether all documents were changed since.
    changed: bool,
}

struct Onshape {
    port: u16,
    made: Arc<Mutex<Made>>,
}

impl Onshape {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let made = Arc::new(Mutex::new(Made::default()));
        let shared = made.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let made = shared.clone();
                std::thread::spawn(move || serve(stream, port, &made));
            }
        });
        Self { port, made }
    }

    fn refuse(&self, what: &'static str, status: u16) {
        self.made.lock().unwrap().refuse = vec![(what, status)];
    }

    fn refuse_too(&self, what: &'static str, status: u16) {
        self.made.lock().unwrap().refuse.push((what, status));
    }

    fn pause(&self, what: &'static str, wait: &'static str) {
        self.made.lock().unwrap().wait = wait;
        self.refuse(what, 429);
    }

    fn take_all(&self) {
        self.made.lock().unwrap().refuse.clear();
    }

    fn list_shared(&self) {
        self.made.lock().unwrap().listed = true;
    }

    fn change_all(&self) {
        self.made.lock().unwrap().changed = true;
    }

    fn pictures(&self) -> usize {
        self.made.lock().unwrap().pictures
    }
}

/// One request for each connection.
fn serve(mut stream: TcpStream, port: u16, made: &Mutex<Made>) {
    let mut lines = BufReader::new(&stream).lines();
    let Some(Ok(first)) = lines.next() else {
        return;
    };
    while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
    let path = first.split(' ').nth(1).unwrap_or_default();
    let path = path.split('?').next().unwrap_or_default().to_owned();
    let mut made = made.lock().unwrap();
    let mesh = path.ends_with("/stl").then(stl);
    made.pictures += usize::from(path.contains("/thumbnails/"));
    let refused = made
        .refuse
        .iter()
        .find(|(what, _)| path.contains(what))
        .copied();
    let wait = made.wait;
    let (listed, changed) = (made.listed, made.changed);
    drop(made);
    let (status, body) = match (
        refused,
        mesh.or_else(|| answer(&path, port, listed, changed)),
    ) {
        (Some((_, status)), _) => (status, vec![]),
        (None, Some(body)) => (200, body),
        (None, None) => (404, vec![]),
    };
    let wait = if status == 429 {
        format!("retry-after: {wait}\r\n")
    } else {
        String::new()
    };
    let head = format!(
        "HTTP/1.1 {status} x\r\n{wait}content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&[head.as_bytes(), &body].concat());
}

/// One triangle.
fn stl() -> Vec<u8> {
    let corners: [f32; 12] = [0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 0.];
    let mut out = [&[0; 80][..], &1u32.to_le_bytes()].concat();
    out.extend(corners.iter().flat_map(|x| x.to_le_bytes()));
    out.extend([0; 2]);
    out
}

/// Documents "d1" to "d9", each with a part studio "plain", another one with
/// configurations, "sizes", and an assembly "all" of a part of each. "shared" is
/// one more, which the list does not have.
fn answer(path: &str, port: u16, listed: bool, changed: bool) -> Option<Vec<u8>> {
    if path.contains("/thumbnails/") {
        return Some(PNG.into());
    }
    let thumbnail = |of: &str| {
        let href = format!("http://127.0.0.1:{port}/api/thumbnails/{of}/s/300x170");
        json!({ "sizes": [{ "size": "300x170", "href": href }] })
    };
    let document = |id: &str| {
        let day = if changed { 2 } else { 1 };
        json!({
            "id": id, "name": id, "modifiedAt": format!("2026-12-0{day}T00:00:00.000+00:00"),
            "defaultWorkspace": { "id": "w1" }, "thumbnail": thumbnail(id),
        })
    };
    let ids: Vec<String> = (1..10).map(|n| format!("d{n}")).collect();
    let parts = |tab: &str, configuration: &str| {
        json!([{
            "partId": "P", "name": "lid", "bodyType": "solid",
            "configurationId": configuration, "thumbnailInfo": thumbnail(&format!("{tab}-P")),
        }])
    };
    let body = if path == "/api/v6/documents" {
        let shared = listed.then(|| document(SHARED)).into_iter();
        let items = shared.chain(ids.iter().map(|id| document(id)));
        json!({ "items": items.collect::<Vec<_>>() })
    } else {
        let shared = SHARED.to_string();
        let mut all = ids.iter().chain([&shared]);
        let id = all.find(|id| path.split('/').any(|p| p == *id))?;
        let last = path.rsplit('/').next()?;
        match last {
            "currentmicroversion" => json!({ "microversion": "m1" }),
            "contents" => json!({ "folders": { "groups": [] } }),
            "elements" => {
                let tab = |tab: &str, kind: &str| {
                    json!({
                        "id": tab, "name": tab, "elementType": kind, "type": kind,
                        "microversionId": "t1", "thumbnailInfo": thumbnail(&format!("{id}-{tab}")),
                    })
                };
                json!([
                    tab("plain", "PARTSTUDIO"),
                    tab("sizes", "PARTSTUDIO"),
                    tab("all", "ASSEMBLY")
                ])
            }
            _ if path.contains("/assemblies/") => {
                let instance = |tab: &str| {
                    json!({
                        "id": format!("i-{tab}"), "type": "Part", "name": tab, "documentId": id,
                        "elementId": tab, "partId": "P", "configuration": "default",
                        "fullConfiguration": "default", "documentMicroversion": "m1",
                        "bodyType": "solid",
                    })
                };
                let instances = [instance("plain"), instance("sizes")];
                json!({
                    "rootAssembly": { "instances": instances }, "subAssemblies": [],
                    "parts": instances,
                })
            }
            _ if path.contains("/parts/") && path.contains("/sizes") => parts("sizes", "abc"),
            _ if path.contains("/parts/") => parts("plain", ""),
            _ if last == id => document(id),
            _ => return None,
        }
    };
    Some(body.to_string().into_bytes())
}

const SHARED: &str = "shared";

/// A project in the library, made here, with a part "lid" of each document, and
/// the state of its tab that the part is from. It is "t1" by now.
fn project_of(data: &Path, links: &[(&str, &str)]) {
    let links: Vec<_> = links.iter().map(|(doc, tab)| link(doc, tab)).collect();
    let links = json!({ "schema": "onslicer.link/1", "project_id": "p_1", "links": links });
    let folder = data.join("library").join("box");
    std::fs::create_dir_all(&folder).unwrap();
    let project = folder.join("box.3mf");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&project).unwrap());
    let entries = [
        ("3D/3dmodel.model", "<model/>".to_string()),
        ("Auxiliaries/Onshape/link.json", links.to_string()),
    ];
    for (name, text) in entries {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let known = json!([project]).to_string();
    std::fs::write(data.join("known-projects.json"), known).unwrap();
}

fn link(doc: &str, tab: &str) -> Value {
    let source = json!({
        "kind": "part", "document_id": doc, "document_name": "n", "wvm": "w", "wvm_id": "w1",
        "element_id": "plain", "element_name": "plain", "element_type": "PARTSTUDIO",
        "part_id": "P", "part_name": "lid", "body_type": "solid", "configuration": "size=1",
    });
    json!({
        "id": format!("l_{doc}"), "source": source, "request_key": format!("rk_{doc}"),
        "mesh_file": format!("{doc}.stl"),
        "applied": { "sig": format!("e:{tab}"), "fp": { "cad": "c" } },
        "bind": { "guids": ["g1"], "object_names": [], "pieces": [] },
    })
}

struct Engine {
    child: Child,
    port: u16,
    data: PathBuf,
}

impl Engine {
    fn start(onshape: &Onshape, name: &str) -> Self {
        Self::start_with(onshape, name, "60")
    }

    /// `check_secs`: how often it looks for changes by itself.
    fn start_with(onshape: &Onshape, name: &str, check_secs: &str) -> Self {
        let data = std::env::temp_dir().join(format!("onslicer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        // Its projects go there too, not into the user's folder for documents.
        let settings = json!({ "projects": { "library": data.join("library") } });
        std::fs::write(data.join("settings.json"), settings.to_string()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_onslicer"))
            .args(["serve", "--port", "0", "--data-dir"])
            .arg(&data)
            .env(
                "ONSLICER_FAKE_ONSHAPE",
                format!("http://127.0.0.1:{}", onshape.port),
            )
            .env("ONSLICER_SEND_PORT", "0")
            .env("ONSLICER_CHECK_SECS", check_secs)
            .env_remove("ONSLICER_SELFTEST")
            .env_remove("ONSLICER_MADE_UP")
            .env_remove("ONSLICER_CLI")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.as_mut().unwrap(), "{}", token()).unwrap();
        let mut line = String::new();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(&line).expect("the engine did not start");
        let port = ready["port"].as_u64().unwrap() as u16;
        Self { child, port, data }
    }

    fn call(&self, command: &str, args: Value) -> Result<Vec<u8>, String> {
        let body = args.to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let limit = Some(Duration::from_secs(60));
        stream.set_read_timeout(limit).unwrap();
        write!(
            stream,
            "POST /api/call/{command} HTTP/1.1\r\nhost: 127.0.0.1:{}\r\nauthorization: Bearer {}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            self.port,
            token(),
            body.len()
        )
        .unwrap();
        let mut answer = vec![];
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let body = answer.split_off(end + 4);
        if answer.starts_with(b"HTTP/1.1 200") {
            Ok(body)
        } else {
            Err(String::from_utf8(body).unwrap())
        }
    }

    fn json(&self, command: &str, args: Value) -> Value {
        serde_json::from_slice(&self.call(command, args).unwrap()).unwrap()
    }

    fn sign_in(&self, keys: bool) {
        let (mode, key, session) = if keys {
            ("apiKey", "made-up", "")
        } else {
            ("session", "", "on=made-up")
        };
        let input = json!({
            "mode": mode, "username": "", "password": "", "accessKey": key, "secretKey": key,
            "session": session,
        });
        self.json("save_auth_settings", json!({ "input": input }));
    }

    fn status(&self) -> Value {
        self.json("get_check_status", json!({}))
    }

    /// The status once `is` holds for it.
    fn wait_for(&self, is: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..600 {
            let status = self.status();
            if is(&status) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{}", self.status());
    }

    /// The status after two more checks by itself.
    fn two_checks_later(&self) -> Value {
        let mut status = self.status();
        for _ in 0..2 {
            let next = status["nextCheck"].clone();
            status = self.wait_for(|s| s["nextCheck"].is_string() && s["nextCheck"] != next);
        }
        status
    }

    fn stats(&self) -> Value {
        self.json("get_call_stats", json!({}))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // It ends when its stdin does.
        drop(self.child.stdin.take());
        for _ in 0..100 {
            if self.child.try_wait().is_ok_and(|s| s.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn token() -> String {
    TOKEN.concat().repeat(2)
}

fn no_more_pictures_after_a_402_or_429(keys: bool) {
    let onshape = Onshape::start();
    let engine = Engine::start(&onshape, if keys { "keys" } else { "session" });
    engine.sign_in(keys);
    let docs = engine.json("get_docs", json!({ "refresh": "none" }))["items"].take();
    let of_doc = |n: usize| engine.call("get_thumb", json!({ "doc": docs[n] }));
    let tabs = |n: usize, refresh: &str| {
        engine.call(
            "get_elements",
            json!({ "doc": docs[n], "refresh": refresh }),
        )
    };
    let of_item = |el: &Value, part: Value| {
        let args = json!({ "doc": docs[0], "el": el, "part": part, "mayAsk": true });
        engine.call("get_item_thumb", args)
    };
    let list = |command: &str, tab: &str| {
        engine.json(
            command,
            json!({ "doc": docs[0], "elementId": tab, "refresh": false }),
        )["items"]
            .take()
    };
    assert_eq!(of_doc(0).unwrap(), PNG);
    assert_eq!(onshape.pictures(), 1);
    let els: Value = serde_json::from_slice(&tabs(0, "none").unwrap()).unwrap();
    let el = &els["items"][0];
    let part = list("get_parts", "plain")[0].take();
    assert!(part["thumbHref"].is_string(), "{part}");

    // An instance only has the picture of its part when that has one shape.
    let instances = list("get_asm_items", "all");
    let has: Vec<_> = instances
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["name"].as_str().unwrap(), i["thumbHref"].is_string()))
        .collect();
    assert_eq!(has, [("plain", true), ("sizes", false)]);

    // The first refusal is the last request, for pictures of all kinds.
    let refused_from = |first: usize, code: &str| {
        let before = onshape.pictures();
        let all = [
            of_doc(first),
            of_item(el, Value::Null),
            of_item(el, part.clone()),
        ];
        for said in all {
            let said = said.unwrap_err();
            assert!(said.contains(code), "{said}");
        }
        onshape.pictures() - before
    };
    onshape.refuse("", 402);
    assert_eq!(refused_from(1, "(402)"), 1);
    let stats = engine.stats();
    let why = stats["usedUp"].as_str().unwrap();
    assert_eq!(why.contains("API keys"), keys, "{why}");
    // What is on this computer is still there.
    assert_eq!(of_doc(0).unwrap(), PNG);

    // Another call that fails, too, changes nothing; one that succeeds does.
    onshape.refuse("", 404);
    assert!(tabs(1, "full").is_err());
    assert_eq!(refused_from(1, "(402)"), 0);
    onshape.take_all();
    tabs(1, "full").unwrap();
    assert_eq!(engine.stats()["usedUp"], Value::Null);
    assert_eq!(of_doc(1).unwrap(), PNG);

    // Saving the sign-in does so without a call.
    onshape.refuse("", 402);
    assert_eq!(refused_from(2, "(402)"), 1);
    engine.sign_in(keys);
    assert_eq!(engine.stats()["usedUp"], Value::Null);
    assert_eq!(refused_from(2, "(402)"), 1);

    // A 429 stops the pictures, and not what the user asks for.
    onshape.take_all();
    tabs(2, "full").unwrap();
    // An hour: whatever is slow here, the pause is not over meanwhile.
    onshape.pause("/thumbnails/", "3600");
    assert_eq!(refused_from(2, "(429)"), 1);
    tabs(3, "full").unwrap();
    assert_eq!(refused_from(3, "(429)"), 0);
    let stats = engine.stats();
    assert_eq!(stats["usedUp"], Value::Null);
    assert!((1..=3600).contains(&stats["pausedSecs"].as_u64().unwrap()));
}

/// What the user is told is how long the pause was when it began, so no slow
/// computer changes it. The longest one counts, up to an hour.
#[test]
fn a_pause_is_as_long_as_the_engine_says() {
    let onshape = Onshape::start();
    let engine = Engine::start(&onshape, "pause");
    engine.sign_in(false);
    let docs = engine.json("get_docs", json!({ "refresh": "none" }))["items"].take();
    onshape.pause("", "0");
    let why = engine.call("get_thumb", json!({ "doc": docs[0] }));
    let why = why.unwrap_err();
    assert!(why.contains("(429) - try again in 5 s"), "{why}");
    // The engine tries once more by itself after so short a time.
    assert_eq!(onshape.pictures(), 2);
    let args = json!({ "doc": docs[0], "refresh": "full" });
    for (wait, said) in [("60", "60 s"), ("1000000000", "60 min"), ("0", "60 min")] {
        onshape.pause("", wait);
        let why = engine.call("get_elements", args.clone()).unwrap_err();
        assert!(why.contains(&format!("try again in {said}")), "{why}");
    }
}

/// A check by the user ends a pause, but only when Onshape answered in it and did
/// not ask for another one.
#[test]
fn a_check_ends_a_pause_only_when_onshape_takes_requests_again() {
    let onshape = Onshape::start();
    let engine = Engine::start(&onshape, "check");
    engine.sign_in(false);
    let docs = engine.json("get_docs", json!({ "refresh": "none" }))["items"].take();
    let paused = || engine.stats()["pausedSecs"].is_u64();
    let check = || {
        let _ = engine.call("check_projects", json!({}));
    };
    onshape.pause("/thumbnails/", "3600");
    let picture = engine.call("get_thumb", json!({ "doc": docs[0] }));
    assert!(picture.unwrap_err().contains("(429)"));
    onshape.take_all();
    check();
    assert!(paused(), "nothing is followed, so nothing was asked");

    let export = json!({ "docId": "d1", "elementId": "plain", "elementMicroversion": "t0",
        "exportedAt": "2026-12-01T00:00:00.000Z" });
    let exports = json!({ "items": { "d1/plain/P": export } });
    std::fs::write(engine.data.join("cache/exported.json"), exports.to_string()).unwrap();
    onshape.pause("/elements", "3600");
    check();
    assert!(paused(), "only the list of documents was answered");
    onshape.take_all();
    check();
    assert!(!paused());
}

/// A check by itself looks for a document outside of the list only every quarter of an
/// hour, unless its project is open. The checks in between ask nothing here.
#[test]
fn a_check_that_asks_nothing_says_nothing_new() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "asks-nothing", "1");
    project_of(&engine.data, &[(SHARED, "t1")]);
    engine.sign_in(false);
    let seen = engine.wait_for(|s| s["lastCheck"].is_string());
    let later = engine.two_checks_later();
    assert_eq!(later["lastCheck"], seen["lastCheck"], "{later}");
    assert_eq!(later["error"], Value::Null);

    onshape.refuse("/documents/shared", 404);
    let _ = engine.call("check_projects", json!({}));
    let why = engine.status()["error"].take();
    assert!(why.as_str().unwrap().contains("document 404"), "{why}");
    let later = engine.two_checks_later();
    assert_eq!(later["error"], why, "nobody asked for it again");

    onshape.take_all();
    engine.call("check_projects", json!({})).unwrap();
    assert_eq!(engine.status()["error"], Value::Null);
    assert_eq!(engine.two_checks_later()["error"], Value::Null);
}

/// The checks in between ask for the list here, and for nothing else.
#[test]
fn what_is_wrong_is_said_until_it_is_asked_for_again() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "still-wrong", "1");
    project_of(&engine.data, &[("d1", "t1"), (SHARED, "t1")]);
    onshape.refuse("/documents/shared", 404);
    engine.sign_in(false);
    let error = |status: &Value| status["error"].as_str().unwrap_or_default().to_string();
    let seen = engine.wait_for(|s| error(s).contains("document 404"));
    let later = engine.two_checks_later();
    assert_eq!(later["error"], seen["error"]);
    assert_ne!(later["lastCheck"], seen["lastCheck"]);
    drop(engine);

    // The tabs of one document cannot be read, and there is no STL of the other's part.
    let engine = Engine::start_with(&onshape, "still-wrong", "1");
    project_of(&engine.data, &[("d1", "t1"), ("d2", "t0")]);
    onshape.refuse("/d/d1/", 500);
    onshape.refuse_too("/stl", 500);
    engine.sign_in(false);
    let seen = engine.wait_for(|s| error(s).contains("500"));
    let [tabs, part] = ["d1: ", "lid: "].map(|what| {
        let line = error(&seen)
            .lines()
            .find(|l| l.starts_with(what))
            .map(String::from);
        line.unwrap_or_else(|| panic!("{what}{seen}"))
    });
    assert_eq!(error(&seen).lines().count(), 2, "{seen}");
    let later = error(&engine.two_checks_later());
    assert!(later.contains(&tabs) && later.contains(&part), "{later}");
    onshape.refuse("/stl", 500);
    engine.call("check_projects", json!({})).unwrap();
    assert_eq!(error(&engine.status()), part);
    assert_eq!(error(&engine.two_checks_later()), part);
}

/// What a send fetched is there for every other project with the same part.
#[test]
fn a_send_solves_what_it_fetches() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "send-solves", "1");
    project_of(&engine.data, &[("d1", "t1"), ("d2", "t0")]);
    onshape.refuse("/d/d1/", 500);
    onshape.refuse_too("/stl", 500);
    engine.sign_in(false);
    let lines = |s: &Value| s["error"].as_str().map_or(0, |e| e.lines().count());
    engine.wait_for(|s| lines(s) == 2);
    onshape.take_all();
    let doc = |id: &str| json!({ "id": id, "name": id, "workspaceId": "w1" });
    send(&engine, &doc("d1"));
    assert_eq!(lines(&engine.two_checks_later()), 1, "the part of d2");
    send(&engine, &doc("d2"));
    assert_eq!(lines(&engine.two_checks_later()), 0);
}

/// Fetches the part "lid" of a document for the project of `project_of`.
fn send(engine: &Engine, doc: &Value) {
    let tab = json!({ "id": "plain", "name": "plain", "elementType": "PARTSTUDIO" });
    let part = json!({ "partId": "P", "name": "lid", "bodyType": "solid" });
    let sent = engine.call(
        "send_to_project",
        json!({
            "doc": doc, "el": tab, "configuration": { "value": "size=1" }, "picked": [part],
            "to": { "kind": "open", "path": engine.data.join("library/box/box.3mf") },
        }),
    );
    // What puts it into the project is not there. It was fetched by then.
    assert!(sent.unwrap_err().contains("onslicer-cli"));
}

/// The page's list can be hours old. What was read for it is there, and is no news.
#[test]
fn a_send_from_an_old_list_solves_nothing() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "old-list", "1");
    project_of(&engine.data, &[("d1", "t1")]);
    engine.sign_in(false);
    engine.wait_for(|s| s["lastCheck"].is_string());
    let docs = engine.json("get_docs", json!({ "refresh": "none" }))["items"].take();
    let old = docs.as_array().unwrap().iter().find(|d| d["id"] == "d1");
    onshape.change_all();
    onshape.refuse("/documents/d/d1/", 500);
    engine.call("check_projects", json!({})).unwrap();
    let why = engine.status()["error"].take();
    assert!(why.as_str().unwrap().contains("500"), "{why}");
    send(&engine, old.unwrap());
    assert_eq!(engine.two_checks_later()["error"], why);
}

/// It is not asked for by itself any more, so nothing else says that it is there.
#[test]
fn a_document_that_was_missing_can_have_other_problems() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "listed", "1");
    project_of(&engine.data, &[(SHARED, "t1")]);
    onshape.refuse("/documents/shared", 404);
    engine.sign_in(false);
    let says = |s: &Value, what: &str| s["error"].as_str().is_some_and(|e| e.contains(what));
    engine.wait_for(|s| says(s, "404"));
    onshape.list_shared();
    onshape.refuse("/d/shared/", 500);
    // Now the list is read, which the engine has no other reason for.
    engine.json("get_docs", json!({ "refresh": "full" }));
    engine.call("check_projects", json!({})).unwrap();
    let seen = engine.status();
    assert!(says(&seen, "500") && !says(&seen, "404"), "{seen}");
    assert_eq!(engine.two_checks_later()["error"], seen["error"]);
}

/// Nobody asks for the tabs of a document that is gone.
#[test]
fn only_the_missing_document_is_said_and_not_its_tabs() {
    let onshape = Onshape::start();
    let engine = Engine::start_with(&onshape, "gone", "1");
    project_of(&engine.data, &[(SHARED, "t1")]);
    onshape.refuse("/d/shared/", 500);
    engine.sign_in(false);
    let says = |s: &Value, what: &str| s["error"].as_str().is_some_and(|e| e.contains(what));
    engine.wait_for(|s| says(s, "500"));
    onshape.refuse("/documents/shared", 404);
    let _ = engine.call("check_projects", json!({}));
    let seen = engine.status();
    assert!(says(&seen, "404") && !says(&seen, "500"), "{seen}");
    assert_eq!(engine.two_checks_later()["error"], seen["error"]);
}

#[test]
fn with_api_keys() {
    no_more_pictures_after_a_402_or_429(true);
}

#[test]
fn with_a_sign_in() {
    no_more_pictures_after_a_402_or_429(false);
}
