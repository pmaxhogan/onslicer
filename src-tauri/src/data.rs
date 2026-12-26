//! Documents, elements, parts, thumbnails and exports: Onshape fetches behind
//! on-disk caches in the app data dir.
//!
//!   cache/docs.json                       document list
//!   cache/elements/<docId>.json           element (tab) list per document
//!   cache/parts/<docId>-<elementId>.json  part list per part studio
//!   cache/thumbs/<docId>-<stamp>.png      document thumbnails
//!   cache/thumbs/elements/<docId>-<elementId>-<stamp>.png        tab thumbnails
//!   cache/thumbs/parts/<docId>-<elementId>-<partId>-<stamp>.png  part thumbnails
//!   cache/exported.json                   tab microversion at each last export
//!   cache/exported.json.bak               copy of it, read when it is damaged
//!   cache/configured/<docId>-<elementId>-<hash>.json  part list of a tab in
//!                                         one chosen configuration
//!   cache/configured.json                 label of each configured export
//!   exports/...                           exported models, see export_rel

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::{Response, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::async_runtime::Mutex as AsyncMutex;
use tauri::{AppHandle, Manager};

use crate::auth::{self, AuthMode};
use crate::configs::Configuration;
use crate::embedded;
use crate::files;
use crate::model::*;
use crate::names::{self, cleaned};
use crate::onshape::{api_url, error_chain, Onshape, ANY, JSON_ACCEPT};
use crate::pictures;
use crate::selftest;
use crate::settings::now_iso;
use crate::updates;

const MAX_DOCS: usize = 200;

// ---------- paths and file helpers ----------

/// Where the caches and exports live: the app data dir, or for the selftest a
/// throwaway folder, so that it can never overwrite a real export.
pub fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if selftest::requested() {
        return Ok(selftest::scratch_dir());
    }
    app_data_dir(app)
}

/// The real app data dir, also in a selftest.
pub fn app_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if let Some(dir) = embedded::data_dir(app) {
        return Ok(dir);
    }
    app.path()
        .app_data_dir()
        .map_err(|e| format!("no app data dir: {e}"))
}

/// `rel` ('/'-separated) under `data_dir`.
pub fn data_path(app: &AppHandle, rel: &str) -> Result<PathBuf, String> {
    let mut path = data_dir(app)?;
    path.extend(rel.split('/'));
    Ok(path)
}

/// A missing or unreadable cache file is a cache miss.
pub async fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub async fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    files::write(path, bytes).await
}

/// Deletes the files in `dir` whose name matches. A missing `dir` has nothing
/// to delete; any other error propagates.
pub async fn remove_matching(dir: &Path, matches: impl Fn(&str) -> bool) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("cannot clean {}: {e}", dir.display());
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fail(e)),
    };
    while let Some(entry) = entries.next_entry().await.map_err(fail)? {
        if !entry.file_type().await.map_err(fail)?.is_file() {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().is_some_and(&matches) {
            match tokio::fs::remove_file(entry.path()).await {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(fail(e)),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Deletes the pictures `<prefix>-<stamp>.png` in `dir` except the `keep` that
/// were written last. A stamp has no '-' (`thumb_key`).
async fn drop_older(dir: &Path, prefix: &str, keep: usize) -> Result<(), String> {
    let is_one = |name: &str| {
        let stamp = name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('-')?.strip_suffix(".png"));
        stamp.is_some_and(|stamp| !stamp.contains('-'))
    };
    let fail = |e: std::io::Error| format!("cannot clean {}: {e}", dir.display());
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fail(e)),
    };
    let mut pictures = vec![];
    while let Some(entry) = entries.next_entry().await.map_err(fail)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_one(&name) {
            let written = entry.metadata().await.and_then(|m| m.modified());
            pictures.push((written.map_err(fail)?, name));
        }
    }
    pictures.sort_by(|a, b| b.cmp(a));
    let old: Vec<_> = pictures.into_iter().skip(keep).map(|p| p.1).collect();
    remove_matching(dir, |name| old.iter().any(|o| o == name)).await
}

// ---------- Onshape responses ----------

fn onshape(app: &AppHandle) -> tauri::State<'_, Onshape> {
    app.state::<Onshape>()
}

async fn fetch(app: &AppHandle, path: &str, accept: &str) -> Result<Response, String> {
    onshape(app).get(app, api_url(path)?, accept).await
}

/// See `error_text`.
async fn http_error(what: &str, res: Response) -> String {
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    error_text(what, status, &body)
}

async fn body_bytes(res: Response) -> Result<Vec<u8>, String> {
    res.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("download failed: {}", error_chain(&e)))
}

/// What `bytes` are if they are clearly not an STL file. Anything doubtful
/// passes: refusing a good file is worse.
fn not_an_stl(bytes: &[u8]) -> Option<&'static str> {
    let triangles = bytes
        .get(80..84)
        .map(|n| u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize);
    if triangles.is_some_and(|n| bytes.len() == 84 + 50 * n) {
        return None;
    }
    match bytes.trim_ascii_start().first() {
        None => Some("an empty file"),
        Some(b'<') => Some("a web page"),
        Some(b'{') => Some("a message"),
        Some(_) => None,
    }
}

/// The body of an STL download, which goes over the last good export.
async fn stl_bytes(res: Response) -> Result<Vec<u8>, String> {
    let bytes = body_bytes(res).await?;
    match not_an_stl(&bytes) {
        None => Ok(bytes),
        Some(what) => Err(format!("Onshape sent {what} instead of an STL file")),
    }
}

async fn body_json<T: DeserializeOwned>(what: &str, res: Response) -> Result<T, String> {
    let bytes = body_bytes(res).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{what}: unexpected response: {e}"))
}

pub fn workspace(doc: &Doc) -> Result<&str, String> {
    let ws = doc
        .workspace_id
        .as_deref()
        .ok_or_else(|| format!("document {} has no default workspace", doc.name))?;
    check_id("workspace", ws)?;
    Ok(ws)
}

// ---------- documents ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDocsPage {
    items: Option<Vec<RawDoc>>,
    next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDoc {
    id: String,
    #[serde(default, deserialize_with = "names::maybe")]
    name: Option<String>,
    modified_at: Option<String>,
    default_workspace: Option<RawId>,
    thumbnail: Option<RawThumbnail>,
}

#[derive(Deserialize)]
struct RawId {
    id: Option<String>,
}

#[derive(Deserialize)]
struct RawThumbnail {
    sizes: Option<Vec<RawThumbSize>>,
}

#[derive(Deserialize)]
struct RawThumbSize {
    size: Option<String>,
    href: Option<String>,
}

/// The 300x170 size (the gallery card's aspect ratio), else the first one.
fn pick_thumb(thumb: Option<RawThumbnail>) -> Option<String> {
    let sizes = thumb.and_then(|t| t.sizes).unwrap_or_default();
    sizes
        .iter()
        .find(|s| s.size.as_deref() == Some("300x170"))
        .or(sizes.first())
        .and_then(|s| s.href.clone())
}

/// Onshape's answer about one document.
pub fn read_doc(answer: Value) -> Result<Doc, String> {
    let raw = serde_json::from_value(answer);
    raw.map(doc_item).map_err(|e| format!("bad document: {e}"))
}

fn doc_item(d: RawDoc) -> Doc {
    Doc {
        id: d.id,
        name: d.name.unwrap_or_default(),
        modified_at: d.modified_at,
        workspace_id: d.default_workspace.and_then(|w| w.id),
        thumb_href: pick_thumb(d.thumbnail),
    }
}

/// For tests of the programs around this one: everything is in the caches
/// already, and nothing is asked for (scripts/stand-in-engine.mjs).
pub fn made_up() -> bool {
    std::env::var_os("ONSLICER_MADE_UP").is_some()
}

/// The list of documents as it was last read.
pub async fn listed_docs(app: &AppHandle) -> Result<Vec<Doc>, String> {
    let cached: Option<DocsCache> = read_json(&data_path(app, "cache/docs.json")?).await;
    Ok(cached.map(|c| c.items).unwrap_or_default())
}

/// `docs` is the list as it was last read; empty if it never was.
fn list_helps(docs: &[Doc], followed: &BTreeSet<String>) -> bool {
    (docs.is_empty() && !followed.is_empty()) || docs.iter().any(|d| followed.contains(&d.id))
}

fn left_out<'a>(docs: &[Doc], ids: &'a BTreeSet<String>) -> Vec<&'a String> {
    let listed = |id: &&String| docs.iter().any(|d| d.id == **id);
    ids.iter().filter(|id| !listed(id)).collect()
}

/// Whether `newest_docs` asks Onshape for anything. A document that is not in the
/// list is only asked for when it is in `now`.
fn asks(docs: &[Doc], followed: &BTreeSet<String>, now: &BTreeSet<String>) -> bool {
    list_helps(docs, followed) || !left_out(docs, now).is_empty()
}

/// How `followed` documents are now, and why some of them are not known.
pub struct Newest {
    pub docs: Vec<Doc>,
    pub problems: Vec<String>,
    pub asked: bool,
}

/// One request for the list if any of them is in it, and one for each of `now`
/// that is not (one that somebody shared, say). So never more than there are
/// documents, as long as nothing changed.
pub async fn newest_docs(
    app: &AppHandle,
    followed: &BTreeSet<String>,
    now: &BTreeSet<String>,
    patient: bool,
) -> Result<Newest, String> {
    let mut docs = listed_docs(app).await?;
    let asked = asks(&docs, followed, now);
    if list_helps(&docs, followed) {
        docs = get_docs(app, Refresh::Normal).await?.data.items;
    }
    let mut problems = vec![];
    let mut found = 0;
    let unlisted = left_out(&docs, now);
    found += now.len() - unlisted.len();
    for id in unlisted {
        let key = format!("document:{id}");
        let doc = match updates::held_back(&key, "").filter(|_| patient) {
            Some(why) => Err(why),
            None => {
                let doc = find_doc(app, id).await;
                updates::tried(&key, "", "A linked document", doc)
            }
        };
        match doc {
            Ok(doc) => {
                found += 1;
                docs.push(doc);
            }
            Err(e) => problems.push(e),
        }
    }
    problems.dedup();
    if found == 0 && !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    // What was wrong with the others is not solved because nobody asks this time.
    let later: BTreeSet<String> = followed.difference(now).cloned().collect();
    for id in left_out(&docs, &later) {
        let why = updates::last_failure(&format!("document:{id}"));
        problems.extend(why.filter(|why| !problems.contains(why)));
    }
    Ok(Newest {
        docs,
        problems,
        asked,
    })
}

/// One document. It does not go into the cached list: `get_docs` stops at the
/// first document that list knows, and would then miss changes to others.
pub async fn find_doc(app: &AppHandle, id: &str) -> Result<Doc, String> {
    check_id("document", id)?;
    if made_up() {
        let doc = listed_docs(app).await?.into_iter().find(|d| d.id == id);
        return doc.ok_or_else(|| "no such document".into());
    }
    let path = format!("/api/v6/documents/{id}");
    let raw: RawDoc = fetch_json(app, &path, "document").await?;
    Ok(doc_item(raw))
}

/// `Refresh::Normal` walks the modifiedAt-desc listing only until it reaches
/// a doc that is unchanged in the cache - everything after that is unchanged
/// too - so a typical refresh is one call. It cannot see deletions;
/// `Refresh::Full` re-lists everything (1 call per 20 docs).
pub async fn get_docs(app: &AppHandle, refresh: Refresh) -> Result<DocsResult, String> {
    let path = data_path(app, "cache/docs.json")?;
    let cached: Option<DocsCache> = read_json(&path).await;
    if refresh == Refresh::None || made_up() {
        if let Some(data) = cached {
            return Ok(DocsResult {
                data,
                from_cache: true,
                new_calls: 0,
                changed: None,
            });
        }
    }

    let cached = cached.filter(|_| refresh != Refresh::Full);
    let known: HashMap<&str, &str> = cached
        .iter()
        .flat_map(|c| &c.items)
        .filter_map(|d| Some((d.id.as_str(), d.modified_at.as_deref()?)))
        .collect();
    let mut fresh = Vec::new();
    let mut reached_unchanged = false;
    let mut calls = 0;
    let mut next = Some(
        "/api/v6/documents?filter=0&limit=20&sortColumn=modifiedAt&sortOrder=desc".to_string(),
    );
    while let Some(page_url) = next.take() {
        if fresh.len() >= MAX_DOCS || reached_unchanged {
            break;
        }
        let res = fetch(app, &page_url, JSON_ACCEPT).await?;
        calls += 1;
        if !res.status().is_success() {
            return Err(http_error("documents", res).await);
        }
        let page: RawDocsPage = body_json("documents", res).await?;
        for d in page.items.unwrap_or_default() {
            let unchanged = d
                .modified_at
                .as_deref()
                .is_some_and(|m| known.get(d.id.as_str()) == Some(&m));
            if unchanged {
                reached_unchanged = true;
                break;
            }
            fresh.push(doc_item(d));
        }
        next = page.next.filter(|n| !n.is_empty());
    }

    let changed = fresh.len();
    let mut items = fresh;
    if let Some(cached) = &cached {
        let fresh_ids: HashSet<String> = items.iter().map(|d| d.id.clone()).collect();
        items.extend(
            cached
                .items
                .iter()
                .filter(|d| !fresh_ids.contains(&d.id))
                .cloned(),
        );
        items.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    }
    items.truncate(MAX_DOCS);
    let data = DocsCache {
        fetched_at: now_iso(),
        items,
    };
    write_json(&path, &data).await?;
    Ok(DocsResult {
        data,
        from_cache: false,
        new_calls: calls,
        changed: Some(changed),
    })
}

// ---------- elements ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawElement {
    id: String,
    #[serde(default, deserialize_with = "names::maybe")]
    name: Option<String>,
    element_type: Option<String>,
    data_type: Option<String>,
    microversion_id: Option<String>,
    thumbnail_info: Option<RawThumbnail>,
}

async fn fetch_elements(app: &AppHandle, doc: &Doc) -> Result<Vec<Element>, String> {
    let ws = workspace(doc)?;
    let res = fetch(
        app,
        &format!(
            "/api/v6/documents/d/{}/w/{ws}/elements?withThumbnails=true",
            doc.id
        ),
        JSON_ACCEPT,
    )
    .await?;
    if !res.status().is_success() {
        return Err(http_error("elements", res).await);
    }
    let raw: Vec<RawElement> = body_json("elements", res).await?;
    Ok(raw
        .into_iter()
        .map(|e| {
            let name = e.name.unwrap_or_default();
            let element_type = e.element_type.unwrap_or_default();
            let data_type = e.data_type.filter(|t| !t.is_empty());
            Element {
                printable: is_printable(&element_type, data_type.as_deref(), &name),
                id: e.id,
                name,
                element_type,
                data_type,
                microversion_id: e.microversion_id,
                thumb_href: pick_thumb(e.thumbnail_info),
            }
        })
        .collect())
}

/// The tab folder tree (1 call). `None` on any failure: folders are only
/// layout, so the dialog then shows the tabs flat.
async fn fetch_tab_tree(app: &AppHandle, doc: &Doc) -> Option<Vec<TabNode>> {
    #[derive(Deserialize)]
    struct Contents {
        folders: Option<RawTabGroup>,
    }
    let ws = workspace(doc).ok()?;
    let res = fetch(
        app,
        &format!("/api/v6/documents/d/{}/w/{ws}/contents", doc.id),
        JSON_ACCEPT,
    )
    .await
    .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let contents: Contents = body_json("contents", res).await.ok()?;
    Some(tab_tree(contents.folders?))
}

/// `Refresh::Normal` refetches the element list (1 call) and drops only the
/// part lists of elements whose microversionId changed (or is unknown);
/// `Refresh::Full` drops every part list of this doc, as an escape hatch.
/// Without an explicit refresh, a cached list is still refetched when the doc
/// list says the doc changed since that list was cached, so after a top-level
/// refresh, opening an edited doc shows new tabs without a doc-level refresh.
pub async fn get_elements(
    app: &AppHandle,
    doc: &Doc,
    refresh: Refresh,
) -> Result<ElementsResult, String> {
    check_id("document", &doc.id)?;
    let path = data_path(app, &format!("cache/elements/{}.json", doc.id))?;
    let old: Option<ElementsCache> = read_json(&path).await;
    let from_old = |old: ElementsCache, stale_error: Option<String>| ElementsResult {
        data: visible(old),
        from_cache: true,
        stale_error,
    };
    if refresh == Refresh::None {
        if let Some(old) = &old {
            if !elements_stale(old, doc.modified_at.as_deref()) {
                return Ok(from_old(old.clone(), None));
            }
        }
    }
    let (items, tree) = tokio::join!(fetch_elements(app, doc), fetch_tab_tree(app, doc));
    let items = match items {
        Ok(items) => items,
        // An automatic (staleness-driven) refetch must never hide a usable
        // cache, e.g. offline or with the API allocation exhausted.
        Err(e) => match old {
            Some(old) if refresh == Refresh::None => return Ok(from_old(old, Some(e))),
            _ => return Err(e),
        },
    };
    let data = ElementsCache {
        fetched_at: now_iso(),
        doc_modified_at: doc.modified_at.clone(),
        with_thumbs: true,
        items,
        // A failed folder fetch keeps the last known folders; tabs they no
        // longer match are shown outside them.
        tree: tree.or_else(|| old.as_ref().and_then(|o| o.tree.clone())),
        with_folders: true,
    };

    let mv = |items: &[Element]| -> HashMap<String, Option<String>> {
        items
            .iter()
            .map(|e| (e.id.clone(), e.microversion_id.clone()))
            .collect()
    };
    let old_mv = old.as_ref().map(|o| mv(&o.items)).unwrap_or_default();
    let new_mv = mv(&data.items);
    let prefix = format!("{}-", doc.id);
    remove_matching(&data_path(app, "cache/parts")?, |name| {
        let Some(rest) = name.strip_prefix(&prefix) else {
            return false;
        };
        if refresh == Refresh::Full {
            return true;
        }
        let eid = rest.strip_suffix(".json").unwrap_or(rest);
        match new_mv.get(eid).cloned().flatten() {
            None => true,
            Some(now) => old_mv.get(eid).cloned().flatten().as_ref() != Some(&now),
        }
    })
    .await?;
    write_json(&path, &data).await?;
    Ok(ElementsResult {
        data: visible(data),
        from_cache: false,
        stale_error: None,
    })
}

/// The cached element list including hidden 3MF blobs, if any.
pub async fn raw_elements(app: &AppHandle, doc_id: &str) -> Result<Option<ElementsCache>, String> {
    check_id("document", doc_id)?;
    Ok(read_json(&data_path(app, &format!("cache/elements/{doc_id}.json"))?).await)
}

// ---------- parts ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPart {
    part_id: String,
    #[serde(default, deserialize_with = "names::maybe")]
    name: Option<String>,
    body_type: Option<String>,
    is_mesh: Option<bool>,
    thumbnail_info: Option<RawThumbnail>,
    /// Empty when the part studio has no configurations.
    configuration_id: Option<String>,
}

pub fn parts_path(app: &AppHandle, doc_id: &str, element_id: &str) -> Result<PathBuf, String> {
    check_id("document", doc_id)?;
    check_id("element", element_id)?;
    data_path(app, &format!("cache/parts/{doc_id}-{element_id}.json"))
}

/// A cached part list, unless it predates thumbnails (then it is refetched).
async fn read_parts(path: &Path) -> Option<PartsCache> {
    let mut parts = read_json::<PartsCache>(path)
        .await
        .filter(|p| p.with_thumbs)?;
    pictures::only_of_the_same_shape(&mut parts.items);
    Some(parts)
}

/// Disk-cached part list or None. Never hits the API, so the dialog filter can
/// match part names without a network round-trip.
pub async fn peek_parts(
    app: &AppHandle,
    doc_id: &str,
    element_id: &str,
) -> Result<Option<PartsCache>, String> {
    Ok(read_parts(&parts_path(app, doc_id, element_id)?).await)
}

pub async fn get_parts(
    app: &AppHandle,
    doc: &Doc,
    element_id: &str,
    refresh: bool,
) -> Result<PartsResult, String> {
    let path = parts_path(app, &doc.id, element_id)?;
    if !refresh {
        if let Some(data) = read_parts(&path).await {
            return Ok(PartsResult {
                data,
                from_cache: true,
            });
        }
    }
    let data = fetch_parts(app, doc, element_id, None).await?;
    write_json(&path, &data).await?;
    Ok(PartsResult {
        data,
        from_cache: false,
    })
}

/// The part list of a part studio, in `configuration` if given.
async fn fetch_parts(
    app: &AppHandle,
    doc: &Doc,
    element_id: &str,
    configuration: Option<&str>,
) -> Result<PartsCache, String> {
    let ws = workspace(doc)?;
    let mut url = api_url(&format!(
        "/api/v6/parts/d/{}/w/{ws}/e/{element_id}?withThumbnails=true",
        doc.id
    ))?;
    add_configuration(&mut url, configuration);
    let res = onshape(app).get(app, url, JSON_ACCEPT).await?;
    let raw: Vec<RawPart> = json_answer("parts", res).await?;
    Ok(PartsCache {
        fetched_at: now_iso(),
        with_thumbs: true,
        items: raw
            .into_iter()
            .map(|p| Part {
                source: None,
                part_id: p.part_id,
                name: p.name.unwrap_or_default(),
                body_type: p.body_type.unwrap_or_default(),
                is_mesh: p.is_mesh.unwrap_or(false),
                thumb_href: pick_thumb(p.thumbnail_info),
                one_shape: p.configuration_id.is_some_and(|c| c.is_empty()),
            })
            .collect(),
    })
}

/// The encoded string goes in as it is; the URL's own escaping is added here.
fn add_configuration(url: &mut Url, configuration: Option<&str>) {
    if let Some(c) = configuration.filter(|c| !c.is_empty()) {
        url.query_pairs_mut().append_pair("configuration", c);
    }
}

/// cache/configured/<docId>-<elementId>-<hash>.json
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfiguredParts {
    microversion: String,
    configuration: String,
    parts: PartsCache,
}

fn configured_path(
    app: &AppHandle,
    doc_id: &str,
    element_id: &str,
    configuration: &str,
) -> Result<PathBuf, String> {
    check_id("document", doc_id)?;
    check_id("element", element_id)?;
    let hash = text_hash(configuration);
    data_path(
        app,
        &format!("cache/configured/{doc_id}-{element_id}-{hash:016x}.json"),
    )
}

/// The parts of a part studio, or the instances of an assembly, in one
/// configuration (part ids differ between configurations). 1 call per
/// configuration and tab microversion.
pub async fn get_configured_parts(
    app: &AppHandle,
    doc: &Doc,
    el: &Element,
    configuration: &str,
    refresh: bool,
) -> Result<PartsResult, String> {
    let assembly = el.element_type == "ASSEMBLY";
    if configuration.is_empty() {
        return if assembly {
            get_asm_items(app, doc, &el.id, refresh).await
        } else {
            get_parts(app, doc, &el.id, refresh).await
        };
    }
    let path = configured_path(app, &doc.id, &el.id, configuration)?;
    if !refresh {
        let cached = read_json::<ConfiguredParts>(&path).await.filter(|c| {
            c.configuration == configuration && Some(&c.microversion) == el.microversion_id.as_ref()
        });
        if let Some(mut c) = cached {
            pictures::only_of_the_same_shape(&mut c.parts.items);
            return Ok(PartsResult {
                data: c.parts,
                from_cache: true,
            });
        }
    }
    let data = if assembly {
        fetch_asm_items(app, doc, &el.id, Some(configuration)).await?
    } else {
        fetch_parts(app, doc, &el.id, Some(configuration)).await?
    };
    if let Some(microversion) = el.microversion_id.clone() {
        let cache = ConfiguredParts {
            microversion,
            configuration: configuration.into(),
            parts: data.clone(),
        };
        write_json(&path, &cache).await?;
    }
    Ok(PartsResult {
        data,
        from_cache: false,
    })
}

// ---------- thumbnails ----------

/// PNG bytes of the document's thumbnail, or None when it has none. Cached as
/// cache/thumbs/<thumb_key>.png, so a refresh only downloads thumbnails of new
/// or changed docs.
pub async fn get_thumb(app: &AppHandle, doc: &Doc) -> Result<Option<Vec<u8>>, String> {
    check_id("document", &doc.id)?;
    cached_thumb(
        app,
        "cache/thumbs",
        &doc.id,
        doc.thumb_href.as_deref(),
        true,
    )
    .await
}

/// PNG bytes of a tab's thumbnail (`part` None) or of one part's, or None when
/// it has none. Cached like document thumbnails, in their own directories so a
/// document thumbnail's cleanup never touches them. Without `may_ask` only from
/// there, never from Onshape.
pub async fn get_item_thumb(
    app: &AppHandle,
    doc: &Doc,
    el: &Element,
    part: Option<&Part>,
    may_ask: bool,
) -> Result<Option<Vec<u8>>, String> {
    check_id("document", &doc.id)?;
    check_id("element", &el.id)?;
    match part {
        None => {
            let prefix = format!("{}-{}", doc.id, el.id);
            cached_thumb(
                app,
                "cache/thumbs/elements",
                &prefix,
                el.thumb_href.as_deref(),
                may_ask,
            )
            .await
        }
        Some(p) => {
            let (tab, part) = pictures::shown(&el.id, p);
            check_id("element", tab)?;
            let prefix = format!("{}-{tab}-{}", doc.id, part_file_id(part));
            let href = p.thumb_href.as_deref();
            cached_thumb(app, PART_THUMBS, &prefix, href, may_ask).await
        }
    }
}

/// Pictures of parts, also of the versions before: a part can be back at one, by
/// an undo in Onshape, and must not cost a call again.
const PART_THUMBS: &str = "cache/thumbs/parts";
const PART_THUMBS_KEPT: usize = 3;

/// `<dir>/<prefix>-<stamp>.png`, downloaded from `href` on a miss. A download
/// replaces the older stamps of the same prefix (for parts, all but the last few);
/// the trailing '-' keeps that cleanup from matching another item whose prefix extends this one.
async fn cached_thumb(
    app: &AppHandle,
    dir: &str,
    prefix: &str,
    href: Option<&str>,
    may_ask: bool,
) -> Result<Option<Vec<u8>>, String> {
    let Some(href) = href else {
        return Ok(None);
    };
    let key = thumb_key(prefix, Some(href));
    let path = data_path(app, &format!("{dir}/{key}.png"))?;
    let folder = data_path(app, dir)?;
    let ask = async {
        // The page says where it is.
        if !crate::onshape::is_onshape(&crate::onshape::api_url(href)?) {
            return Err("that picture is not at Onshape".into());
        }
        let res = fetch(app, href, "image/png").await?;
        if !res.status().is_success() {
            return Ok(None);
        }
        body_bytes(res).await.map(Some)
    };
    let store = |bytes| async {
        files::write(&path, bytes).await?;
        let keep = if dir == PART_THUMBS {
            PART_THUMBS_KEPT
        } else {
            1
        };
        drop_older(&folder, prefix, keep).await
    };
    let onshape = app.state::<Onshape>();
    // Only calls with API keys are limited; the others can go out together.
    let turns = (auth::mode(app)? == AuthMode::ApiKey).then_some(&onshape.picture_turns);
    let refused = || onshape.no_pictures();
    pictures::kept_or_asked(&path, may_ask, turns, refused, ask, store).await
}

// ---------- export ----------

/// Exports from Onshape and writes to the stable path. Launches nothing.
/// Records the tab's `tab_signature` for `check_exports`, read from an element
/// list fetched *before* the export (2 calls): an edit made during the export
/// then shows as a change instead of being hidden. When that fetch fails, the
/// cached list serves: it can only be older, so the target may show as
/// changed once too often, but never as current when it is not.
pub async fn save(app: &AppHandle, target: &ExportTarget) -> Result<SaveResult, String> {
    check_id("document", &target.doc.id)?;
    let _ = get_elements(app, &target.doc, Refresh::Normal).await;
    save_as_listed(app, target).await
}

/// The microversion of each tab in the cached element list of a document.
async fn cached_microversions(
    app: &AppHandle,
    doc_id: &str,
) -> Result<HashMap<(String, String), Option<String>>, String> {
    let items = raw_elements(app, doc_id).await?.map(|c| c.items);
    Ok(items
        .unwrap_or_default()
        .into_iter()
        .map(|e| ((doc_id.to_string(), e.id), e.microversion_id))
        .collect())
}

/// `save` against the cached element list, whatever its age.
async fn save_as_listed(app: &AppHandle, target: &ExportTarget) -> Result<SaveResult, String> {
    let ExportTarget {
        doc,
        el,
        part,
        configuration,
    } = target;
    let chosen = target.configuration_value();
    check_id("document", &doc.id)?;
    check_id("element", &el.id)?;
    let ws = workspace(doc)?;
    let mut current = cached_microversions(app, &doc.id).await?;
    current
        .entry((doc.id.clone(), el.id.clone()))
        .or_insert_with(|| el.microversion_id.clone());
    let mut deps = vec![];
    let (bytes, ext) = match el.element_type.as_str() {
        "PARTSTUDIO" => {
            let mut url = api_url(&format!(
                "/api/v6/partstudios/d/{}/w/{ws}/e/{}/stl?units=millimeter&mode=binary&grouping=true",
                doc.id, el.id
            ))?;
            if let Some(p) = part {
                url.query_pairs_mut().append_pair("partIds", &p.part_id);
            }
            add_configuration(&mut url, chosen);
            (get_stl(app, url).await?, ".stl")
        }
        "BLOB" => {
            let res = fetch(
                app,
                &format!("/api/v6/blobelements/d/{}/w/{ws}/e/{}", doc.id, el.id),
                ANY,
            )
            .await?;
            if !res.status().is_success() {
                return Err(http_error("file download", res).await);
            }
            (
                body_bytes(res).await?,
                blob_ext(el.data_type.as_deref(), &el.name),
            )
        }
        "ASSEMBLY" => match part {
            Some(p) => {
                let src = p
                    .source
                    .as_ref()
                    .ok_or("not an instance of this assembly")?;
                if src.document_id == doc.id && src.wvm == "w" {
                    deps = vec![src.element_id.clone()];
                }
                (export_instance(app, src).await?, ".stl")
            }
            None => {
                let def = assembly_def(app, doc, ws, &el.id, chosen).await?;
                if def.root_assembly.instances.is_empty() {
                    return Err("this assembly is empty".into());
                }
                deps = def.same_doc_deps(&doc.id, &el.id);
                (export_assembly(app, doc, ws, el, chosen).await?, ".stl")
            }
        },
        other => return Err(format!("unsupported element type {other}")),
    };

    let part_name = part.as_ref().map(|p| match &p.source {
        Some(s) => item_file_stem(&p.name, &s.designator),
        None => p.name.clone(),
    });
    // The configuration goes into the name of the file, not of its folder.
    let stem = |name: &str| configured_stem(name, configuration.as_ref());
    let key = export_key(
        &doc.id,
        &el.id,
        part.as_ref().map(|p| p.part_id.as_str()),
        chosen,
    );
    let name = stem(part_name.as_deref().unwrap_or(&el.name));
    let path = data_path(app, &export_rel(&doc.name, &el.name, &name, &key, ext))?;
    let size = bytes.len();
    files::write(&path, bytes).await?;
    if let (Some(c), Some(_)) = (configuration, chosen) {
        remember_label(app, &key, &c.label).await?;
    }
    let record = ExportRecord {
        doc_id: doc.id.clone(),
        element_id: el.id.clone(),
        element_microversion: tab_signature(&doc.id, &el.id, &deps, &current),
        deps,
        exported_at: now_iso(),
    };
    update_records(app, |r| {
        r.items.insert(key, record);
    })
    .await?;
    Ok(SaveResult {
        file: path.to_string_lossy().into_owned(),
        bytes: size,
    })
}

static LABELS_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// cache/configured.json: the label of each export of a chosen configuration,
/// so that saving it again finds the same file name.
async fn labels(app: &AppHandle) -> Result<BTreeMap<String, String>, String> {
    let path = data_path(app, "cache/configured.json")?;
    Ok(read_json(&path).await.unwrap_or_default())
}

async fn remember_label(app: &AppHandle, key: &str, label: &str) -> Result<(), String> {
    let _guard = LABELS_LOCK.lock().await;
    let mut all = labels(app).await?;
    if all.get(key).map(String::as_str) == Some(label) {
        return Ok(());
    }
    all.insert(key.into(), label.into());
    write_json(&data_path(app, "cache/configured.json")?, &all).await
}

/// The configuration a tracked export was saved in. A lost label is made up
/// from the encoded string, which always gives the same one.
async fn key_target_configuration(
    app: &AppHandle,
    key: &str,
) -> Result<Option<Configuration>, String> {
    let Some(value) = key_configuration(key) else {
        return Ok(None);
    };
    Ok(Some(labelled(value, labels(app).await?.remove(key))))
}

fn labelled(value: &str, label: Option<String>) -> Configuration {
    Configuration {
        value: value.into(),
        label: cleaned(&label.unwrap_or_else(|| config_label(value, &[value, ""]))),
    }
}

/// The body of an STL export request.
pub async fn get_stl(app: &AppHandle, url: Url) -> Result<Vec<u8>, String> {
    let res = onshape(app).get(app, url, ANY).await?;
    if !res.status().is_success() {
        return Err(http_error("STL export", res).await);
    }
    stl_bytes(res).await
}

/// The part an assembly instance shows, in its configuration and in its own
/// part studio's coordinates (not where the assembly places it). `src` comes
/// from the UI, so every id is checked before it goes into the URL.
async fn export_instance(app: &AppHandle, src: &ItemSource) -> Result<Vec<u8>, String> {
    check_id("document", &src.document_id)?;
    check_id("element", &src.element_id)?;
    check_id("part", &src.part_id)?;
    check_id("workspace or version", &src.wvm_id)?;
    if !matches!(src.wvm.as_str(), "w" | "v" | "m") {
        return Err(format!("bad workspace kind {:?}", src.wvm));
    }
    let mut url = api_url(&format!(
        "/api/v6/partstudios/d/{}/{}/{}/e/{}/stl?units=millimeter&mode=binary&grouping=true",
        src.document_id, src.wvm, src.wvm_id, src.element_id
    ))?;
    url.query_pairs_mut().append_pair("partIds", &src.part_id);
    if !src.configuration.is_empty() && src.configuration != "default" {
        url.query_pairs_mut()
            .append_pair("configuration", &src.configuration);
    }
    get_stl(app, url).await
}

/// The assembly's definition, composite parts included.
async fn assembly_def(
    app: &AppHandle,
    doc: &Doc,
    ws: &str,
    element_id: &str,
    configuration: Option<&str>,
) -> Result<AssemblyDef, String> {
    check_id("element", element_id)?;
    let mut url = api_url(&format!(
        "/api/v6/assemblies/d/{}/w/{ws}/e/{element_id}?includeNonSolids=true",
        doc.id
    ))?;
    add_configuration(&mut url, configuration);
    json_answer("assembly", onshape(app).get(app, url, JSON_ACCEPT).await?).await
}

/// The part instances of an assembly (see `assembly_items`), cached like a
/// part list in `parts_path`, so `peek_parts` and the cache invalidation of
/// `get_elements` cover them. 1 call for the definition, plus 1 per part
/// studio of this document they come from whose part list (for thumbnails)
/// is not cached yet.
pub async fn get_asm_items(
    app: &AppHandle,
    doc: &Doc,
    element_id: &str,
    refresh: bool,
) -> Result<PartsResult, String> {
    let path = parts_path(app, &doc.id, element_id)?;
    if !refresh {
        if let Some(data) = read_parts(&path).await {
            return Ok(PartsResult {
                data,
                from_cache: true,
            });
        }
    }
    let data = fetch_asm_items(app, doc, element_id, None).await?;
    write_json(&path, &data).await?;
    Ok(PartsResult {
        data,
        from_cache: false,
    })
}

/// The instances of an assembly, in `configuration` if given.
async fn fetch_asm_items(
    app: &AppHandle,
    doc: &Doc,
    element_id: &str,
    configuration: Option<&str>,
) -> Result<PartsCache, String> {
    let ws = workspace(doc)?;
    let def = assembly_def(app, doc, ws, element_id, configuration).await?;
    let mut items = assembly_items(&def, &doc.id, ws);
    // Thumbnails: the source part's, from its part studio's part list.
    let studios: BTreeSet<String> = items
        .iter()
        .filter_map(|p| p.source.as_ref())
        .filter(|s| s.document_id == doc.id && s.wvm == "w")
        .map(|s| s.element_id.clone())
        .collect();
    let mut thumbs = HashMap::new();
    for studio in studios {
        // A part list that fails only costs the thumbnails.
        if let Ok(parts) = get_parts(app, doc, &studio, false).await {
            for p in parts.data.items {
                thumbs.insert((studio.clone(), p.part_id), (p.thumb_href, p.one_shape));
            }
        }
    }
    for item in &mut items {
        if let Some(s) = &item.source {
            let key = (s.element_id.clone(), s.part_id.clone());
            (item.thumb_href, item.one_shape) = thumbs.get(&key).cloned().unwrap_or_default();
        }
    }
    pictures::only_of_the_same_shape(&mut items);
    Ok(PartsCache {
        fetched_at: now_iso(),
        with_thumbs: true,
        items,
    })
}

pub async fn fetch_json<T: DeserializeOwned>(
    app: &AppHandle,
    path: &str,
    what: &str,
) -> Result<T, String> {
    json_answer(what, fetch(app, path, JSON_ACCEPT).await?).await
}

/// GET a JSON answer from a ready-made API URL.
pub async fn get_json<T: DeserializeOwned>(
    app: &AppHandle,
    url: Url,
    what: &str,
) -> Result<T, String> {
    json_answer(what, onshape(app).get(app, url, JSON_ACCEPT).await?).await
}

/// The JSON body of a response, or its error.
pub async fn json_answer<T: DeserializeOwned>(what: &str, res: Response) -> Result<T, String> {
    if !res.status().is_success() {
        return Err(http_error(what, res).await);
    }
    body_json(what, res).await
}

/// How long an assembly export may take before it is given up on.
const TRANSLATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Onshape has no direct STL download for assemblies: start a translation,
/// poll it until done, then download the result (one STL of every part in
/// its assembled position). 3 calls plus one per poll; the polls back off
/// from 1 to 5 seconds.
async fn export_assembly(
    app: &AppHandle,
    doc: &Doc,
    ws: &str,
    el: &Element,
    configuration: Option<&str>,
) -> Result<Vec<u8>, String> {
    let url = api_url(&format!(
        "/api/v6/assemblies/d/{}/w/{ws}/e/{}/translations",
        doc.id, el.id
    ))?;
    let mut body = json!({
        "formatName": "STL",
        "storeInDocument": false,
        "grouping": true,
        "stlMode": "BINARY",
        "destinationName": el.name,
    });
    if let Some(c) = configuration {
        body["configuration"] = c.into();
    }
    let res = onshape(app).post_json(app, url, &body).await?;
    if !res.status().is_success() {
        return Err(http_error("assembly export", res).await);
    }
    let mut t: Translation = res
        .json()
        .await
        .map_err(|e| format!("bad assembly export response: {}", error_chain(&e)))?;
    check_id("translation", &t.id)?;
    let started = Instant::now();
    let mut delay = Duration::from_secs(1);
    while t.request_state == "ACTIVE" {
        if started.elapsed() > TRANSLATION_TIMEOUT {
            return Err("assembly export timed out in Onshape".into());
        }
        tokio::time::sleep(delay).await;
        delay = (delay + Duration::from_secs(1)).min(Duration::from_secs(5));
        let id = t.id.clone();
        t = fetch_json(
            app,
            &format!("/api/v6/translations/{id}"),
            "assembly export",
        )
        .await?;
        t.id = id;
    }
    if t.request_state != "DONE" {
        let why = t.failure_reason.unwrap_or_else(|| t.request_state.clone());
        return Err(format!("assembly export failed in Onshape: {why}"));
    }
    let fid = t
        .result_external_data_ids
        .and_then(|ids| ids.into_iter().next())
        .ok_or("assembly export finished without a file")?;
    check_id("export file", &fid)?;
    let res = fetch(
        app,
        &format!("/api/v6/documents/d/{}/externaldata/{fid}", doc.id),
        ANY,
    )
    .await?;
    if !res.status().is_success() {
        return Err(http_error("assembly download", res).await);
    }
    let mut bytes = stl_bytes(res).await?;
    stl_to_mm(&mut bytes)?;
    Ok(bytes)
}

// ---------- change checks ----------

/// Serializes read-modify-write of cache/exported.json between parallel saves.
static RECORDS_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

fn records_path(app: &AppHandle) -> Result<PathBuf, String> {
    data_path(app, "cache/exported.json")
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// None when it does not exist.
async fn read_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let fail = |e: String| format!("cannot read {}: {e}", path.display());
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| fail(e.to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fail(e.to_string())),
    }
}

/// A list that, unlike the caches, cannot be fetched again; none yet is an
/// empty one. An unreadable one is an error (after trying its backup), never an
/// empty list that the next save would write over it. `what`: it lists.
pub async fn read_kept<T: DeserializeOwned + Default>(
    path: &Path,
    what: &str,
) -> Result<T, String> {
    match read_file(path).await {
        Ok(list) => Ok(list.unwrap_or_default()),
        Err(e) => match read_file(&backup_path(path)).await {
            Ok(Some(list)) => Ok(list),
            _ => Err(format!(
                "{e}. {what} and was left as it is; rename it to start a new list."
            )),
        },
    }
}

pub async fn write_kept<T: Serialize>(path: &Path, list: &T) -> Result<(), String> {
    write_json(path, list).await?;
    // Second, so there is a good copy at any moment. Its failure costs only
    // the safety net.
    let _ = write_json(&backup_path(path), list).await;
    Ok(())
}

async fn read_records(path: &Path) -> Result<ExportRecords, String> {
    read_kept(path, "It lists the exports to keep up to date").await
}

async fn update_records(app: &AppHandle, f: impl FnOnce(&mut ExportRecords)) -> Result<(), String> {
    let _guard = RECORDS_LOCK.lock().await;
    let path = records_path(app)?;
    let mut records = read_records(&path).await?;
    f(&mut records);
    write_kept(&path, &records).await
}

static SAVE_FAILURES: LazyLock<Mutex<SaveFailures>> = LazyLock::new(Mutex::default);

fn save_failures() -> std::sync::MutexGuard<'static, SaveFailures> {
    SAVE_FAILURES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a `resave` did not work out.
struct ResaveError {
    message: String,
    /// The target is no longer in its tab, so trying again is pointless
    /// until the tab changes.
    gone: bool,
}

impl From<String> for ResaveError {
    fn from(message: String) -> Self {
        let gone = false;
        Self { message, gone }
    }
}

/// Saves the export recorded under `key` again (auto-save) and remembers a
/// failure for `check_exports`. Costs only the export itself, plus one part
/// list per changed tab: the change check that found the target stale has
/// just brought the document and tab lists up to date.
pub async fn resave(app: &AppHandle, key: &str) -> Result<SaveResult, String> {
    let records = read_records(&records_path(app)?).await?;
    let rec = records
        .items
        .get(key)
        .ok_or_else(|| format!("{key} was never exported"))?;
    let signature = tab_signature(
        &rec.doc_id,
        &rec.element_id,
        &rec.deps,
        &cached_microversions(app, &rec.doc_id).await?,
    );
    match resave_record(app, key, rec).await {
        Ok(res) => {
            save_failures().succeeded(key);
            Ok(res)
        }
        Err(e) => {
            save_failures().failed(key, signature, e.gone, Instant::now());
            Err(e.message)
        }
    }
}

/// Every tracked export, the ones that are gone first, then by name. Reads
/// only the caches.
pub async fn list_tracked(app: &AppHandle) -> Result<Vec<Tracked>, String> {
    let records = read_records(&records_path(app)?).await?;
    let docs: Option<DocsCache> = read_json(&data_path(app, "cache/docs.json")?).await;
    let docs = docs.map(|d| d.items);
    let mut out = Vec::with_capacity(records.items.len());
    for (key, rec) in &records.items {
        let tabs = raw_elements(app, &rec.doc_id).await?;
        // Part ids differ between configurations, so the plain list says
        // nothing about a configured export.
        let parts = match key_configuration(key) {
            None => peek_parts(app, &rec.doc_id, &rec.element_id).await?,
            Some(_) => None,
        };
        out.push(tracked(
            key,
            rec,
            docs.as_deref(),
            tabs.as_ref().map(|t| t.items.as_slice()),
            parts.as_ref().map(|p| p.items.as_slice()),
        ));
    }
    out.sort_by(|a, b| b.gone.cmp(&a.gone).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Stops following an export. Its file stays where it is.
pub async fn untrack(app: &AppHandle, key: &str) -> Result<(), String> {
    update_records(app, |r| {
        r.items.remove(key);
    })
    .await?;
    save_failures().succeeded(key);
    Ok(())
}

/// The folder exports are written to, created if need be.
pub fn exports_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = data_path(app, "exports")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Lets re-saves of several parts of one tab share a single part list fetch.
static PART_LIST_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

async fn resave_record(
    app: &AppHandle,
    key: &str,
    rec: &ExportRecord,
) -> Result<SaveResult, ResaveError> {
    if let Some(left) = onshape(app).paused() {
        return Err(format!("Onshape asked for a pause ({} s left)", left.as_secs()).into());
    }
    let part_id = key_part(key, rec);
    let doc = get_docs(app, Refresh::None)
        .await?
        .data
        .items
        .into_iter()
        .find(|d| d.id == rec.doc_id)
        .ok_or_else(|| "its document is no longer in Onshape".to_string())?;
    let el = get_elements(app, &doc, Refresh::None)
        .await?
        .data
        .items
        .into_iter()
        .find(|e| e.id == rec.element_id)
        .ok_or_else(|| format!("its tab is no longer in {}", doc.name))?;
    let part = match part_id {
        None => None,
        Some(id) => {
            // A cached list can predate the part; then look in a fresh one.
            let _guard = PART_LIST_LOCK.lock().await;
            let mut found = None;
            for refresh in [false, true] {
                let chosen = key_configuration(key).unwrap_or("");
                let list = get_configured_parts(app, &doc, &el, chosen, refresh).await?;
                found = list.data.items.into_iter().find(|p| p.part_id == id);
                if found.is_some() || !list.from_cache {
                    break;
                }
            }
            Some(found.ok_or_else(|| ResaveError {
                message: format!("its part is no longer in {} / {}", doc.name, el.name),
                gone: true,
            })?)
        }
    };
    let configuration = key_target_configuration(app, key).await?;
    let target = ExportTarget {
        doc,
        el,
        part,
        configuration,
    };
    Ok(save_as_listed(app, &target).await?)
}

/// The documents exports come from.
pub async fn tracked_docs(app: &AppHandle) -> Result<BTreeSet<String>, String> {
    let records = read_records(&records_path(app)?).await?;
    Ok(records.items.into_values().map(|r| r.doc_id).collect())
}

/// Which exported targets changed in Onshape since their last save. `docs`: as
/// they are now. Costs calls only for a document that changed, whose list of
/// tabs `get_elements` then reads again; with `patient` not over and over when
/// that fails.
pub async fn check_exports(
    app: &AppHandle,
    docs: &[Doc],
    patient: bool,
) -> Result<ExportCheck, String> {
    let path = records_path(app)?;
    let mut current = HashMap::new();
    for id in tracked_docs(app).await? {
        let Some(doc) = docs.iter().find(|d| d.id == id) else {
            continue;
        };
        let key = format!("tabs:{id}");
        let sig = doc.modified_at.as_deref().unwrap_or_default();
        if patient && updates::held_back(&key, sig).is_some() {
            continue;
        }
        let els = get_elements(app, doc, Refresh::None).await;
        let els = els.and_then(|e| match e.stale_error {
            Some(why) => Err(why),
            None => Ok(e),
        });
        // A failed refetch leaves the tabs of this doc unknown, not stale.
        let Ok(els) = updates::tried(&key, sig, &doc.name, els) else {
            continue;
        };
        for e in els.data.items {
            current.insert((doc.id.clone(), e.id), e.microversion_id);
        }
    }
    // Read again: a save can have finished during the fetches.
    let records = read_records(&path).await?;
    let stale = stale_keys(&records, &current);
    let now = Instant::now();
    let failures = save_failures();
    let due = stale
        .iter()
        .filter(|key| {
            let r = &records.items[*key];
            let sig = tab_signature(&r.doc_id, &r.element_id, &r.deps, &current);
            failures.due(key, sig.as_deref(), now)
        })
        .cloned()
        .collect();
    Ok(ExportCheck { stale, due })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;

    fn records(keys: &[&str]) -> ExportRecords {
        let record = |k: &str| ExportRecord {
            doc_id: "d".into(),
            element_id: k.into(),
            element_microversion: Some("m".into()),
            deps: vec![],
            exported_at: "t".into(),
        };
        ExportRecords {
            items: keys.iter().map(|k| (k.to_string(), record(k))).collect(),
        }
    }

    fn keys(r: &ExportRecords) -> Vec<&str> {
        r.items.keys().map(String::as_str).collect()
    }

    #[tokio::test]
    async fn only_the_newest_pictures_of_a_part_stay() {
        let t = TempDir::new();
        drop_older(&t.0.join("missing"), "d-e-J", 3).await.unwrap();
        let hour = std::time::Duration::from_secs(3600);
        let start = std::time::SystemTime::now() - 10 * hour;
        // Of another part, whose id only begins the same, and of one that is
        // called like a version.
        let others = ["d-e-JK-a.png", "d-e-J-x-a.png", "d-e-J-1.tmp"];
        let mine = ["d-e-J-5.png", "d-e-J-1.png", "d-e-J-4.png", "d-e-J-2.png"];
        for (i, name) in others.iter().chain(&mine).enumerate() {
            let file = std::fs::File::create(t.0.join(name)).unwrap();
            file.set_modified(start + hour * i as u32).unwrap();
        }
        drop_older(&t.0, "d-e-J", 3).await.unwrap();
        let left = std::fs::read_dir(&t.0).unwrap();
        let mut left: Vec<_> = left
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let mut want = [&others[..], &mine[1..]].concat();
        want.sort();
        assert_eq!(left, want);
    }

    #[tokio::test]
    async fn records_survive_a_damaged_file() {
        let t = TempDir::new();
        let path = t.0.join("exported.json");
        assert!(read_records(&path).await.unwrap().items.is_empty());
        write_kept(&path, &records(&["a", "b"])).await.unwrap();
        assert_eq!(keys(&read_records(&path).await.unwrap()), ["a", "b"]);
        std::fs::write(&path, b"{\"items\": {\"a\"").unwrap();
        assert_eq!(keys(&read_records(&path).await.unwrap()), ["a", "b"]);
    }

    #[test]
    fn a_saved_configuration_makes_a_name_of_one_line() {
        for saved in [None, Some("t a\nb".to_string())] {
            let c = labelled("t=a\nb", saved);
            assert_eq!((c.value.as_str(), c.label.as_str()), ("t=a\nb", "t a b"));
        }
    }

    #[test]
    fn a_check_never_asks_more_often_than_there_are_documents() {
        let ids =
            |s: &str| -> BTreeSet<String> { s.split_terminator(' ').map(String::from).collect() };
        let requests = |listed: &str, followed: &str| {
            let docs: Vec<Doc> = ids(listed)
                .iter()
                .map(|id| serde_json::from_value(json!({ "id": id, "name": "n" })).unwrap())
                .collect();
            let followed = ids(followed);
            usize::from(list_helps(&docs, &followed)) + left_out(&docs, &followed).len()
        };
        let asks = |listed: &str, followed: &str, now: &str| {
            let docs: Vec<Doc> = ids(listed)
                .iter()
                .map(|id| serde_json::from_value(json!({ "id": id, "name": "n" })).unwrap())
                .collect();
            asks(&docs, &ids(followed), &ids(now))
        };
        assert!(asks("a b", "a x", ""));
        assert!(asks("a b", "x", "x"));
        assert!(asks("", "x", ""), "the list was not read yet");
        assert!(!asks("a b", "x", ""), "x is not in the list");
        assert!(!asks("a b", "", ""));
        assert_eq!(requests("a b c d", "a b c"), 1);
        assert_eq!(requests("a b", "a x y"), 3);
        assert_eq!(requests("a b", "x y"), 2, "no use reading the list");
        assert_eq!(requests("a b", ""), 0);
        assert_eq!(requests("", ""), 0);
        assert!(list_helps(&[], &ids("a")), "not read yet");
    }

    #[test]
    fn web_pages_and_empty_bodies_are_not_stl_files() {
        assert_eq!(not_an_stl(b""), Some("an empty file"));
        assert_eq!(not_an_stl(b"\n <!DOCTYPE html>"), Some("a web page"));
        assert_eq!(not_an_stl(b"{\"message\":\"x\"}"), Some("a message"));
        assert_eq!(not_an_stl(b"solid part\nendsolid"), None);
        // Whatever the free-form header of a binary file starts with.
        let mut binary = vec![b'<'; 80];
        binary.extend(1u32.to_le_bytes());
        binary.extend([0; 50]);
        assert_eq!(not_an_stl(&binary), None);
    }

    #[tokio::test]
    async fn damaged_records_without_a_backup_are_an_error_not_an_empty_list() {
        let t = TempDir::new();
        let path = t.0.join("exported.json");
        std::fs::write(&path, b"").unwrap();
        let e = read_records(&path).await.unwrap_err();
        assert!(e.contains("exported.json"), "{e}");
        assert_eq!(std::fs::read(&path).unwrap(), b"");
    }

    #[tokio::test]
    async fn a_deleted_list_starts_empty_even_with_a_backup() {
        let t = TempDir::new();
        let path = t.0.join("exported.json");
        write_kept(&path, &records(&["a"])).await.unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(read_records(&path).await.unwrap().items.is_empty());
    }
}
