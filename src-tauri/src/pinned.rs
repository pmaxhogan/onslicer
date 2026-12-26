//! Exports for linked projects: one request per part with every option spelled
//! out, at a document microversion, so that two exports differ only when the
//! part does. Cached by request and revision; an unchanged part costs no call.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use futures_util::{stream, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::AppHandle;
use tokio::sync::Mutex as AsyncMutex;

use crate::data;
use crate::files;
use crate::library::Known;
use crate::mesh::{fingerprint, stl_header, Fingerprint};
use crate::model::{check_id, Doc};
use crate::onshape::api_url;
use crate::settings::now_iso;
use crate::source::{is_gone, mesh_signature, request_key, sig16, signature, Route, Source};
use crate::updates::{self, found_source, FoundParts};

/// Exports of one part that are kept: the one in use and what it can go back to.
const KEEP: usize = 3;
const PARALLEL: usize = 4;

/// The calls this module makes, so that tests can answer and count them.
pub trait Remote: Sync {
    fn json(&self, url: Url, what: &str) -> impl Future<Output = Result<Value, String>> + Send;
    fn stl(&self, url: Url) -> impl Future<Output = Result<Vec<u8>, String>> + Send;
}

pub struct Live<'a>(pub &'a AppHandle);

impl Remote for Live<'_> {
    async fn json(&self, url: Url, what: &str) -> Result<Value, String> {
        data::get_json(self.0, url, what).await
    }

    async fn stl(&self, url: Url) -> Result<Vec<u8>, String> {
        data::get_stl(self.0, url).await
    }
}

/// One consistent state of a document's workspace.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// The document's modifiedAt this was read for.
    pub modified_at: Option<String>,
    workspace_id: String,
    pub read_at: String,
    pub mid: String,
    /// Tab id -> microversion.
    tabs: BTreeMap<String, String>,
}

impl Snapshot {
    fn tab(&self, element_id: &str) -> Option<String> {
        self.tabs.get(element_id).cloned()
    }
}

pub type Snapshots = BTreeMap<String, Snapshot>;

fn snapshot_path(dir: &Path, doc_id: &str) -> PathBuf {
    dir.join("state").join(format!("{doc_id}.json"))
}

/// The last known state of a document. `doc_id` may come from a project file.
pub async fn cached_snapshot(dir: &Path, doc_id: &str) -> Option<Snapshot> {
    check_id("document", doc_id).ok()?;
    data::read_json(&snapshot_path(dir, doc_id)).await
}

/// What the caches say about the newest state of a link's part. `found`: see
/// updates.rs.
pub async fn known(
    dir: &Path,
    source: &Source,
    snapshots: &Snapshots,
    found: &FoundParts,
) -> Known {
    let Some(sig) = current_signature(source, snapshots) else {
        return Known::default();
    };
    let place = found_source(source, &sig, found);
    let gone = is_gone(&sig) || place == Some(None);
    let source = place.flatten().unwrap_or_else(|| source.clone());
    // Not the key in the project file: that text would become a path.
    let folder = dir.join(request_key(&source, &Route::current()));
    let hit = cached(&folder, mesh_signature(&sig)).await;
    Known {
        sig: Some(sig),
        gone,
        modified_at: snapshots
            .get(&source.document_id)
            .and_then(|s| s.modified_at.clone()),
        read_at: snapshots
            .get(&source.document_id)
            .map(|s| s.read_at.clone()),
        fp_cad: hit.as_ref().map(|p| p.export.fp.cad.clone()),
        mesh: hit.map(|p| p.file),
    }
}

/// The state that was read for `doc`, if that is still the one it is in.
async fn unchanged(dir: &Path, doc: &Doc) -> Result<Option<Snapshot>, String> {
    let ws = data::workspace(doc)?;
    let same = |s: &Snapshot| s.modified_at == doc.modified_at && s.workspace_id == ws;
    let known = cached_snapshot(dir, &doc.id).await;
    Ok(known.filter(|s| doc.modified_at.is_some() && same(s)))
}

/// The mesh of `source` that was exported before, if it is the newest revision as
/// far as `doc` says. No call: None when it is not on this computer.
pub async fn kept(dir: &Path, doc: &Doc, source: &Source) -> Option<PathBuf> {
    let snapshot = unchanged(dir, doc).await.ok()??;
    let snapshots = [(doc.id.clone(), snapshot)].into();
    known(dir, source, &snapshots, &FoundParts::default())
        .await
        .mesh
}

/// The current state of a document: 2 calls when it changed since the last
/// time, else none. Without a modifiedAt it cannot be known to be unchanged.
pub async fn snapshot(remote: &impl Remote, dir: &Path, doc: &Doc) -> Result<Snapshot, String> {
    check_id("document", &doc.id)?;
    let ws = data::workspace(doc)?;
    if let Some(known) = unchanged(dir, doc).await? {
        return Ok(known);
    }
    let id = &doc.id;
    let url = api_url(&format!(
        "/api/v10/documents/d/{id}/w/{ws}/currentmicroversion"
    ))?;
    let answer = remote.json(url, "document state").await?;
    let mid = answer["microversion"]
        .as_str()
        .ok_or("Onshape did not say which state the document is in")?;
    check_id("microversion", mid)?;
    let url = api_url(&format!("/api/v10/documents/d/{id}/m/{mid}/elements"))?;
    let answer = remote.json(url, "tabs").await?;
    let tabs = answer
        .as_array()
        .ok_or("Onshape did not list the document's tabs")?
        .iter()
        .filter_map(|e| {
            Some((
                e["id"].as_str()?.into(),
                e["microversionId"].as_str()?.into(),
            ))
        })
        .collect();
    let snapshot = Snapshot {
        modified_at: doc.modified_at.clone(),
        workspace_id: ws.into(),
        read_at: now_iso(),
        mid: mid.into(),
        tabs,
    };
    data::write_json(&snapshot_path(dir, &doc.id), &snapshot).await?;
    Ok(snapshot)
}

/// The same for a send. `doc` can be from a list that is hours old, and a link
/// with the time of an older state than its mesh would make another computer
/// take the state in between for a newer one. So one more call when it has to
/// be read.
pub async fn snapshot_for_send(
    remote: &impl Remote,
    dir: &Path,
    doc: &Doc,
) -> Result<Snapshot, String> {
    if let Some(known) = unchanged(dir, doc).await? {
        return Ok(known);
    }
    check_id("document", &doc.id)?;
    let url = api_url(&format!("/api/v6/documents/{}", doc.id))?;
    let now = data::read_doc(remote.json(url, "document").await?)?;
    let read = snapshot(remote, dir, &now).await?;
    updates::read_document(&doc.id);
    Ok(read)
}

/// The revision `source` is at in `snapshots`, by document id.
pub fn current_signature(source: &Source, snapshots: &Snapshots) -> Option<String> {
    signature(source, |doc, el| Some(snapshots.get(doc)?.tab(el)))
}

/// What is known about a cached export; next to it as `<sig16>.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Exported {
    pub request_key: String,
    pub source: Source,
    pub route: Route,
    /// The revision of the mesh (`source::mesh_signature`), not of the assembly
    /// it was picked from.
    pub sig: String,
    pub sig16: String,
    pub mid: Option<String>,
    pub exported_at: String,
    pub bytes: usize,
    pub stl_header: String,
    pub fp: Fingerprint,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Pinned {
    pub file: PathBuf,
    pub from_cache: bool,
    #[serde(flatten)]
    pub export: Exported,
}

static WRITE_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

async fn cached(folder: &Path, sig: &str) -> Option<Pinned> {
    let name = sig16(sig);
    let export: Exported = data::read_json(&folder.join(format!("{name}.json"))).await?;
    let file = folder.join(format!("{name}.stl"));
    let size = tokio::fs::metadata(&file).await.ok()?.len();
    (export.sig == sig && size == export.bytes as u64).then_some(Pinned {
        file,
        from_cache: true,
        export,
    })
}

/// The mesh of `source` at the state in `snapshots`: from the cache, else 1
/// call. `dir` is the cache folder of this module.
pub async fn export(
    remote: &impl Remote,
    dir: &Path,
    source: &Source,
    snapshots: &Snapshots,
) -> Result<Pinned, String> {
    let route = Route::current();
    let request_key = request_key(source, &route);
    let sig = current_signature(source, snapshots)
        .ok_or("the state of the part's document is not known")?;
    if is_gone(&sig) {
        return Err("its tab is no longer in the document".into());
    }
    let sig = mesh_signature(&sig).to_string();
    let folder = dir.join(&request_key);
    if let Some(mut hit) = cached(&folder, &sig).await {
        // It may have been fetched for an instance of the same part.
        hit.export.source = source.clone();
        return Ok(hit);
    }
    let mid = (source.wvm == "w")
        .then(|| snapshots.get(&source.document_id).map(|s| s.mid.clone()))
        .flatten();
    let bytes = remote.stl(source.stl_url(&route, mid.as_deref())?).await?;
    let export = Exported {
        fp: fingerprint(&bytes)?,
        request_key,
        source: source.clone(),
        route,
        sig16: sig16(&sig),
        sig,
        mid,
        exported_at: now_iso(),
        bytes: bytes.len(),
        stl_header: stl_header(&bytes),
    };
    let file = folder.join(format!("{}.stl", export.sig16));
    let _guard = WRITE_LOCK.lock().await;
    files::write(&file, bytes).await?;
    // Last, so that its presence means the mesh is there too.
    data::write_json(&folder.join(format!("{}.json", export.sig16)), &export).await?;
    prune(&folder, &export.sig16).await;
    Ok(Pinned {
        file,
        from_cache: false,
        export,
    })
}

/// Whether the mesh of `source` at `sig` is here already.
pub async fn is_cached(dir: &Path, source: &Source, sig: &str) -> bool {
    let folder = dir.join(request_key(source, &Route::current()));
    cached(&folder, mesh_signature(sig)).await.is_some()
}

/// Drops all but the newest `KEEP` exports of a part, never `current`. A
/// leftover only costs space, so failures are ignored.
async fn prune(folder: &Path, current: &str) {
    let mut known = vec![];
    let Ok(mut entries) = tokio::fs::read_dir(folder).await else {
        return;
    };
    while let Ok(Some(e)) = entries.next_entry().await {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(stem) = name.strip_suffix(".json").filter(|s| *s != current) {
            if let Some(x) = data::read_json::<Exported>(&e.path()).await {
                known.push((x.exported_at, stem.to_string()));
            }
        }
    }
    known.sort();
    let extra = (known.len() + 1).saturating_sub(KEEP);
    for (_, stem) in &known[..extra] {
        let _ = tokio::fs::remove_file(folder.join(format!("{stem}.json"))).await;
        let _ = tokio::fs::remove_file(folder.join(format!("{stem}.stl"))).await;
    }
}

/// Exports all of `sources`, a few at a time, answers in the same order.
pub async fn export_all(
    remote: &impl Remote,
    dir: &Path,
    sources: &[Source],
    snapshots: &Snapshots,
) -> Vec<Result<Pinned, String>> {
    let jobs: Vec<_> = sources
        .iter()
        .map(|s| export(remote, dir, s, snapshots))
        .collect();
    stream::iter(jobs).buffered(PARALLEL).collect().await
}

pub fn cache_dir(app: &AppHandle) -> Result<PathBuf, String> {
    data::data_path(app, "cache/pinned")
}

#[cfg(test)]
pub mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::configs::Configuration;
    use crate::files::tests::TempDir;
    use crate::mesh::tests::{stl, tetra};
    use crate::source::part_sources;
    use crate::source::tests::{doc, el, part};

    /// Answers for one document, and the paths that were asked for.
    #[derive(Default)]
    pub struct Fake {
        pub asked: Mutex<Vec<String>>,
        pub mid: Mutex<String>,
        pub modified_at: Mutex<String>,
        pub tabs: Mutex<Vec<(&'static str, String)>>,
        pub size: Mutex<f32>,
        /// Id and name of the parts in every tab.
        pub parts: Mutex<Vec<(&'static str, &'static str)>>,
        pub broken: bool,
    }

    impl Fake {
        pub fn new() -> Self {
            let fake = Self::default();
            fake.change("mid1", &[("e1", "t1"), ("e2", "t1")], 5.0);
            *fake.parts.lock().unwrap() = vec![("JHD", "JHD"), ("JFD", "JFD")];
            fake
        }

        pub fn change(&self, mid: &str, tabs: &[(&'static str, &str)], size: f32) {
            *self.mid.lock().unwrap() = mid.into();
            *self.tabs.lock().unwrap() = tabs.iter().map(|(k, v)| (*k, v.to_string())).collect();
            *self.size.lock().unwrap() = size;
        }

        pub fn calls(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    impl Remote for Fake {
        async fn json(&self, url: Url, _: &str) -> Result<Value, String> {
            self.asked.lock().unwrap().push(url.path().into());
            if url.path().ends_with("/currentmicroversion") {
                return Ok(serde_json::json!({ "microversion": *self.mid.lock().unwrap() }));
            }
            if url.path() == "/api/v6/documents/doc1" {
                let time = &*self.modified_at.lock().unwrap();
                let ws = serde_json::json!({ "id": "ws1" });
                return Ok(
                    serde_json::json!({ "id": "doc1", "name": "sample", "modifiedAt": time, "defaultWorkspace": ws }),
                );
            }
            if url.path().starts_with("/api/v6/parts/") {
                let part = |(id, name): &(&str, &str)| serde_json::json!({ "partId": id, "name": name, "bodyType": "solid" });
                return Ok(self.parts.lock().unwrap().iter().map(part).collect());
            }
            let tabs = self.tabs.lock().unwrap();
            Ok(tabs
                .iter()
                .map(|(id, mv)| serde_json::json!({ "id": id, "microversionId": mv }))
                .collect())
        }

        async fn stl(&self, url: Url) -> Result<Vec<u8>, String> {
            self.asked.lock().unwrap().push(url.path().into());
            let bytes = stl("test release", &tetra(*self.size.lock().unwrap()));
            Ok(if self.broken {
                bytes[..100].to_vec()
            } else {
                bytes
            })
        }
    }

    pub fn at(modified_at: &str) -> Doc {
        Doc {
            modified_at: Some(modified_at.into()),
            ..doc()
        }
    }

    pub fn sources(tab: &str, ids: &[&str]) -> Vec<Source> {
        let parts: Vec<_> = ids.iter().map(|id| part(id, id)).collect();
        let tab = el(tab, "PARTSTUDIO");
        part_sources(&doc(), &tab, &Configuration::default(), &parts, &parts).unwrap()
    }

    pub async fn state(fake: &Fake, dir: &Path, modified_at: &str) -> Snapshots {
        let s = snapshot(fake, dir, &at(modified_at)).await.unwrap();
        [("doc1".to_string(), s)].into()
    }

    #[tokio::test]
    async fn an_unchanged_document_costs_no_calls() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let first = state(&fake, &dir.0, "1").await;
        assert_eq!(
            *fake.asked.lock().unwrap(),
            [
                "/api/v10/documents/d/doc1/w/ws1/currentmicroversion",
                "/api/v10/documents/d/doc1/m/mid1/elements"
            ]
        );
        assert_eq!(state(&fake, &dir.0, "1").await, first);
        assert_eq!(fake.calls(), 2);
        state(&fake, &dir.0, "2").await;
        assert_eq!(fake.calls(), 4);
    }

    #[tokio::test]
    async fn a_send_with_an_old_list_has_the_time_of_what_it_read() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        // The list of the page is of "1", and the document is at "3" by now.
        fake.change("mid3", &[("e1", "t3")], 7.0);
        *fake.modified_at.lock().unwrap() = "3".into();
        let sent = snapshot_for_send(&fake, &dir.0, &at("1")).await.unwrap();
        assert_eq!(sent.tab("e1").as_deref(), Some("t3"));
        // Else it is older than the "2" that another computer has seen.
        assert_eq!(sent.modified_at.as_deref(), Some("3"));
        assert_eq!(fake.calls(), 3);
        // The list still says "1", which this state is not of.
        let again = snapshot_for_send(&fake, &dir.0, &at("1")).await.unwrap();
        assert_eq!((again, fake.calls()), (sent.clone(), 4));
        // Known, and nothing to ask.
        let known = snapshot_for_send(&fake, &dir.0, &at("3")).await.unwrap();
        assert_eq!((known, fake.calls()), (sent, 4));
    }

    #[tokio::test]
    async fn a_document_without_a_change_time_is_read_every_time() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let doc = Doc {
            modified_at: None,
            ..doc()
        };
        snapshot(&fake, &dir.0, &doc).await.unwrap();
        snapshot(&fake, &dir.0, &doc).await.unwrap();
        assert_eq!(fake.calls(), 4);
    }

    #[tokio::test]
    async fn a_part_is_exported_once_per_revision_of_its_tab() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let source = &sources("e1", &["JHD"])[0];
        let now = state(&fake, &dir.0, "1").await;
        let a = export(&fake, &dir.0, source, &now).await.unwrap();
        assert!(!a.from_cache && a.file.is_file());
        assert_eq!(a.export.mid.as_deref(), Some("mid1"));
        assert_eq!(a.export.stl_header, "test release");
        let again = export(&fake, &dir.0, source, &now).await.unwrap();
        assert!(again.from_cache);
        assert_eq!(again.export, a.export);
        assert_eq!(fake.calls(), 3);

        // Another tab changed: the document moved on, this part did not.
        fake.change("mid2", &[("e1", "t1"), ("e2", "t2")], 5.0);
        let now = state(&fake, &dir.0, "2").await;
        let same = export(&fake, &dir.0, source, &now).await.unwrap();
        assert!(same.from_cache);

        fake.change("mid3", &[("e1", "t3")], 6.0);
        let now = state(&fake, &dir.0, "3").await;
        let b = export(&fake, &dir.0, source, &now).await.unwrap();
        assert!(!b.from_cache);
        assert_ne!(b.export.fp.cad, a.export.fp.cad);
        assert_eq!(b.export.request_key, a.export.request_key);
        assert!(a.file.is_file(), "the project still uses the old one");
    }

    #[tokio::test]
    async fn a_mesh_that_is_here_is_found_without_a_call() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let source = &sources("e1", &["JHD"])[0];
        assert_eq!(kept(&dir.0, &at("1"), source).await, None);
        let now = state(&fake, &dir.0, "1").await;
        assert_eq!(kept(&dir.0, &at("1"), source).await, None);
        let export = self::export(&fake, &dir.0, source, &now).await.unwrap();
        let calls = fake.calls();
        assert_eq!(kept(&dir.0, &at("1"), source).await, Some(export.file));
        // The document changed since, or may have: then it can be an old one.
        assert_eq!(kept(&dir.0, &at("2"), source).await, None);
        assert_eq!(kept(&dir.0, &doc_without_time(), source).await, None);
        assert_eq!(fake.calls(), calls);
    }

    fn doc_without_time() -> Doc {
        Doc {
            modified_at: None,
            ..doc()
        }
    }

    #[tokio::test]
    async fn a_part_and_its_instance_share_a_mesh_but_not_a_source() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let now = state(&fake, &dir.0, "1").await;
        let source = &sources("e1", &["JHD"])[0];
        let mut instance = source.clone();
        instance.assembly = Some(crate::source::InAssembly {
            document_id: "doc1".into(),
            wvm: "w".into(),
            wvm_id: "ws1".into(),
            element_id: "e2".into(),
            element_name: "asm".into(),
            instance_path: vec!["i1".into()],
            count_seen: 1,
        });
        export(&fake, &dir.0, source, &now).await.unwrap();
        let taken = export(&fake, &dir.0, &instance, &now).await.unwrap();
        assert!(taken.from_cache);
        assert_eq!(taken.export.source, instance);
        // The assembly changed, the part did not.
        fake.change("mid2", &[("e1", "t1"), ("e2", "t2")], 5.0);
        let now = state(&fake, &dir.0, "2").await;
        assert!(
            export(&fake, &dir.0, &instance, &now)
                .await
                .unwrap()
                .from_cache
        );
    }

    #[tokio::test]
    async fn a_removed_tab_is_an_error_without_an_export() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let now = state(&fake, &dir.0, "1").await;
        let gone = export(&fake, &dir.0, &sources("e9", &["JHD"])[0], &now).await;
        assert!(gone.unwrap_err().contains("no longer"));
        assert_eq!(fake.calls(), 2);
    }

    #[tokio::test]
    async fn a_broken_answer_is_not_cached() {
        let dir = TempDir::new();
        let mut fake = Fake::new();
        fake.broken = true;
        let now = state(&fake, &dir.0, "1").await;
        let source = &sources("e1", &["JHD"])[0];
        assert!(export(&fake, &dir.0, source, &now).await.is_err());
        fake.broken = false;
        assert!(
            !export(&fake, &dir.0, source, &now)
                .await
                .unwrap()
                .from_cache
        );
    }

    #[tokio::test]
    async fn a_damaged_cache_file_is_fetched_again() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let now = state(&fake, &dir.0, "1").await;
        let source = &sources("e1", &["JHD"])[0];
        let a = export(&fake, &dir.0, source, &now).await.unwrap();
        std::fs::write(&a.file, b"cut short").unwrap();
        assert!(
            !export(&fake, &dir.0, source, &now)
                .await
                .unwrap()
                .from_cache
        );
    }

    #[tokio::test]
    async fn many_parts_keep_their_order_and_fail_one_by_one() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let now = state(&fake, &dir.0, "1").await;
        let mut all = sources("e1", &["JA", "JB", "JC", "JD", "JE", "JF"]);
        all[2].element_id = "e9".into();
        let done = export_all(&fake, &dir.0, &all, &now).await;
        for (i, r) in done.iter().enumerate() {
            match r {
                Ok(p) => assert_eq!(p.export.source, all[i]),
                Err(_) => assert_eq!(i, 2),
            }
        }
        assert_eq!(fake.calls(), 2 + 5);
    }

    #[tokio::test]
    async fn old_exports_are_dropped_but_not_the_latest() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let source = &sources("e1", &["JHD"])[0];
        let mut last = None;
        for i in 0..6 {
            let n = i.to_string();
            fake.change(&format!("mid{n}"), &[("e1", &n)], 1.0 + i as f32);
            let now = state(&fake, &dir.0, &n).await;
            last = Some(export(&fake, &dir.0, source, &now).await.unwrap());
        }
        let last = last.unwrap();
        assert!(last.file.is_file());
        let files = std::fs::read_dir(last.file.parent().unwrap()).unwrap();
        assert_eq!(files.count(), 2 * KEEP);
    }
}
