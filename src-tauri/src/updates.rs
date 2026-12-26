//! Finding out which linked parts changed in Onshape, and fetching the new
//! meshes, so that applying them later needs no more calls.
//!
//! An unchanged document costs nothing. A changed one costs 2 calls, 1 per tab
//! and configuration that linked parts come from, and 1 per linked part.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::data;
use crate::library::{link_state, LinkState};
use crate::link::Link;
use crate::model::{check_id, Doc, SaveFailures};
use crate::onshape::api_url;
use crate::pinned::{self, Remote, Snapshots};
use crate::project::{Change, NewPart};
use crate::source::{check_configuration, is_gone, mesh_signature, request_key, Route, Source};

/// Where a linked part was at a revision of its tab.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Found {
    sig: String,
    /// Another one than the link's after some edits. None: not in the tab.
    part_id: Option<String>,
}

/// By request key.
pub type FoundParts = BTreeMap<String, Found>;

fn found_path(dir: &Path) -> PathBuf {
    dir.join("found.json")
}

pub async fn found_parts(dir: &Path) -> FoundParts {
    data::read_json(&found_path(dir)).await.unwrap_or_default()
}

/// The source as it is at `sig`: None when nobody looked, Some(None) when the
/// part is gone.
pub fn found_source(source: &Source, sig: &str, found: &FoundParts) -> Option<Option<Source>> {
    let key = request_key(source, &Route::current());
    let place = found.get(&key).filter(|f| f.sig == mesh_signature(sig))?;
    Some(place.part_id.clone().map(|part_id| Source {
        part_id,
        ..source.clone()
    }))
}

/// The id `source` has in a tab's part list. When its own is gone, the only
/// part of the same name and kind is it, if someone chose that name.
fn find_part(source: &Source, parts: &[Value]) -> Option<String> {
    let id = |p: &Value| p["partId"].as_str().map(str::to_string);
    if parts
        .iter()
        .any(|p| id(p).as_ref() == Some(&source.part_id))
    {
        return Some(source.part_id.clone());
    }
    if source.name_default || source.part_name.is_empty() {
        return None;
    }
    let mut same = parts.iter().filter(|p| {
        p["name"] == source.part_name.as_str() && p["bodyType"] == source.body_type.as_str()
    });
    match (same.next(), same.next()) {
        (Some(only), None) => id(only),
        _ => None,
    }
}

static FOUND_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// Looks up each of `sources` in its tab at the state in `snapshots`. What
/// Onshape exports for an id that is gone is not relied on.
pub async fn locate(
    remote: &impl Remote,
    dir: &Path,
    sources: &[Source],
    snapshots: &Snapshots,
) -> Vec<Result<Source, String>> {
    let _guard = FOUND_LOCK.lock().await;
    let mut found = found_parts(dir).await;
    let before = found.clone();
    let mut lists: PartLists = BTreeMap::new();
    let mut out = vec![];
    for source in sources {
        out.push(locate_one(remote, dir, source, snapshots, &mut found, &mut lists).await);
    }
    if found != before {
        if let Err(e) = data::write_json(&found_path(dir), &found).await {
            eprintln!("{e}");
        }
    }
    out
}

/// By document, tab and configuration.
type PartLists = BTreeMap<[String; 3], Result<Vec<Value>, String>>;

async fn locate_one(
    remote: &impl Remote,
    dir: &Path,
    source: &Source,
    snapshots: &Snapshots,
    found: &mut FoundParts,
    lists: &mut PartLists,
) -> Result<Source, String> {
    const GONE: &str = "it is no longer in its Onshape tab";
    if source.wvm != "w" {
        // A frozen version always has it.
        return Ok(source.clone());
    }
    let sig = pinned::current_signature(source, snapshots)
        .ok_or("the state of the part's document is not known")?;
    if is_gone(&sig) {
        return Err("its tab is no longer in the document".into());
    }
    if let Some(known) = found_source(source, &sig, found) {
        return known.ok_or_else(|| GONE.to_string());
    }
    if pinned::is_cached(dir, source, &sig).await {
        // Sent to another project since: it was there.
        return Ok(source.clone());
    }
    let tab = [
        &source.document_id,
        &source.element_id,
        &source.configuration,
    ]
    .map(String::clone);
    if !lists.contains_key(&tab) {
        let mid = snapshots.get(&source.document_id).map(|s| s.mid.as_str());
        let list = list_parts(remote, source, mid.unwrap_or_default()).await;
        lists.insert(tab.clone(), list);
    }
    let parts = lists[&tab].as_ref().map_err(Clone::clone)?;
    let place = Found {
        sig: mesh_signature(&sig).into(),
        part_id: find_part(source, parts),
    };
    found.insert(request_key(source, &Route::current()), place);
    let known = found_source(source, &sig, found).flatten();
    known.ok_or_else(|| GONE.to_string())
}

async fn list_parts(
    remote: &impl Remote,
    source: &Source,
    mid: &str,
) -> Result<Vec<Value>, String> {
    check_id("document", &source.document_id)?;
    check_id("element", &source.element_id)?;
    check_id("microversion", mid)?;
    check_configuration(&source.configuration)?;
    let mut url = api_url(&format!(
        "/api/v6/parts/d/{}/m/{mid}/e/{}",
        source.document_id, source.element_id
    ))?;
    if !source.configuration.is_empty() {
        url.query_pairs_mut()
            .append_pair("configuration", &source.configuration);
    }
    match remote.json(url, "parts").await? {
        Value::Array(parts) => Ok(parts),
        _ => Err("Onshape did not list the tab's parts".into()),
    }
}

static FAILURES: LazyLock<Mutex<SaveFailures>> = LazyLock::new(Mutex::default);

fn failures() -> MutexGuard<'static, SaveFailures> {
    FAILURES.lock().unwrap_or_else(|e| e.into_inner())
}

/// By key: the state at which its last try failed, and why.
static REASONS: LazyLock<Mutex<BTreeMap<String, (String, String)>>> = LazyLock::new(Mutex::default);

/// Why `key` failed at the state `sig`, while it is too early to try again.
pub fn held_back(key: &str, sig: &str) -> Option<String> {
    let due = failures().due(key, Some(sig), Instant::now());
    let reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    (!due).then(|| reasons.get(key).cloned().unwrap_or_default().1)
}

/// The state at which the last try of `key` failed, and why, if it did.
fn failure(key: &str) -> Option<(String, String)> {
    let reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    reasons.get(key).cloned()
}

/// Why the last try of `key` failed, if it did.
pub fn last_failure(key: &str) -> Option<String> {
    failure(key).map(|(_, why)| why)
}

/// Remembers how a try went, and gives back the reason of a failure.
pub fn tried<T>(key: &str, sig: &str, what: &str, result: Result<T, String>) -> Result<T, String> {
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    result
        .inspect(|_| {
            reasons.remove(key);
            failures().succeeded(key);
        })
        .map_err(|e| {
            let text = format!("{what}: {e}");
            reasons.insert(key.into(), (sig.into(), text.clone()));
            failures().failed(key, Some(sig.into()), false, Instant::now());
            text
        })
}

/// `key` was fetched some other way.
fn solved(key: &str) {
    let mut reasons = REASONS.lock().unwrap_or_else(|e| e.into_inner());
    reasons.remove(key);
    failures().succeeded(key);
}

/// A send has read the newest state of a document.
pub fn read_document(id: &str) {
    solved(&format!("document:{id}"));
    solved(&format!("state:{id}"));
}

/// The documents whose changes matter to `link`; a frozen version has none.
pub fn documents(link: &Link) -> impl Iterator<Item = &str> + Clone {
    let source = &link.source;
    let own = (source.wvm == "w").then_some(source.document_id.as_str());
    let assembly = source.assembly.as_ref().filter(|a| a.wvm == "w");
    own.into_iter()
        .chain(assembly.map(|a| a.document_id.as_str()))
}

/// The state of every document that `links` follow and `docs` knows. One that
/// cannot be read keeps its cached state, and with `patient` is not asked for
/// again for a while.
pub async fn snapshots(
    remote: &impl Remote,
    dir: &Path,
    links: &[Link],
    docs: &[Doc],
    patient: bool,
    problems: &mut Vec<String>,
) -> Snapshots {
    let mut out = Snapshots::new();
    for link in links.iter().filter(|l| l.followed()) {
        for id in documents(link) {
            if out.contains_key(id) {
                continue;
            }
            let mut state = None;
            if let Some(doc) = docs.iter().find(|d| d.id == id) {
                // One that is in the list is not asked for by itself any more.
                solved(&format!("document:{id}"));
                let key = format!("state:{id}");
                let sig = doc.modified_at.as_deref().unwrap_or_default();
                let read = match held_back(&key, sig).filter(|_| patient) {
                    Some(why) => Err(why),
                    None => {
                        let read = pinned::snapshot(remote, dir, doc).await;
                        tried(&key, sig, &doc.name, read)
                    }
                };
                state = read.map_err(|e| problems.push(e)).ok();
            }
            if state.is_none() {
                state = pinned::cached_snapshot(dir, id).await;
            }
            if let Some(state) = state {
                out.insert(id.into(), state);
            }
        }
    }
    out
}

/// Brings the caches up to date for `links`. What could not be fetched is
/// returned; with `patient` it is not tried again for a while, only said.
pub async fn fetch(
    remote: &impl Remote,
    dir: &Path,
    links: &[Link],
    docs: &[Doc],
    patient: bool,
) -> Vec<String> {
    let mut problems = vec![];
    let snapshots = snapshots(remote, dir, links, docs, patient, &mut problems).await;
    let found = found_parts(dir).await;
    let mut due: BTreeMap<String, (Source, String)> = BTreeMap::new();
    for link in links.iter().filter(|l| l.followed()) {
        let Some(sig) = other_state(link, &snapshots) else {
            continue;
        };
        let key = request_key(&link.source, &Route::current());
        if is_there(dir, link, &snapshots, &found).await {
            solved(&key);
            continue;
        }
        match held_back(&key, &sig).filter(|_| patient) {
            Some(why) if problems.contains(&why) => {}
            Some(why) => problems.push(why),
            None => {
                due.insert(key, (link.source.clone(), sig));
            }
        }
    }
    let sources: Vec<Source> = due.values().map(|(s, _)| s.clone()).collect();
    let places = locate(remote, dir, &sources, &snapshots).await;
    let there: Vec<Source> = places.iter().flatten().cloned().collect();
    let mut exports = pinned::export_all(remote, dir, &there, &snapshots)
        .await
        .into_iter();
    for ((key, (source, sig)), place) in due.into_iter().zip(places) {
        let done = place.and_then(|_| match exports.next() {
            Some(export) => export.map(|_| ()),
            None => Err("not exported".into()),
        });
        problems.extend(tried(&key, &sig, &source.part_name, done).err());
    }
    problems
}

/// The state of the part when the project has another one.
fn other_state(link: &Link, snapshots: &Snapshots) -> Option<String> {
    let sig = pinned::current_signature(&link.source, snapshots)?;
    (!is_gone(&sig) && link.sig.as_ref() != Some(&sig)).then_some(sig)
}

/// Whether the newest mesh of the part is on this computer, also when a send has
/// fetched it, or under the id that the part has now.
async fn is_there(dir: &Path, link: &Link, snapshots: &Snapshots, found: &FoundParts) -> bool {
    let known = pinned::known(dir, &link.source, snapshots, found).await;
    known.mesh.is_some() && !known.gone
}

/// What `fetch` could not do for `links` when they were last asked for. No call.
pub async fn still_wrong(remote: &impl Remote, dir: &Path, links: &[Link]) -> Vec<String> {
    let snapshots = snapshots(remote, dir, links, &[], false, &mut vec![]).await;
    let found = found_parts(dir).await;
    let mut problems = vec![];
    for link in links.iter().filter(|l| l.followed()) {
        // Nobody asks for the tabs of a document that cannot be read.
        let tabs = documents(link)
            .filter(|id| last_failure(&format!("document:{id}")).is_none())
            .filter_map(|id| last_failure(&format!("state:{id}")));
        let mut part = other_state(link, &snapshots).and_then(|now| {
            let (sig, why) = failure(&request_key(&link.source, &Route::current()))?;
            (sig == now).then_some(why)
        });
        if part.is_some() && is_there(dir, link, &snapshots, &found).await {
            part = None;
        }
        for why in tabs.chain(part) {
            if !problems.contains(&why) {
                problems.push(why);
            }
        }
    }
    problems
}

/// The mesh that an update of `link` would put in, to draw it. Only from the
/// caches; None when there is no update.
pub async fn new_mesh(dir: &Path, link: &Link) -> Option<PathBuf> {
    let mut snapshots = Snapshots::new();
    for id in documents(link) {
        if let Some(s) = pinned::cached_snapshot(dir, id).await {
            snapshots.insert(id.to_string(), s);
        }
    }
    let known = pinned::known(dir, &link.source, &snapshots, &found_parts(dir).await).await;
    let update = link_state(link, &known) == LinkState::UpdateAvailable;
    known.mesh.filter(|_| update)
}

/// What there is to update for `links`, from the caches: no call, unless a
/// file in them was lost.
pub async fn changes(
    remote: &impl Remote,
    dir: &Path,
    links: &[Link],
) -> (Vec<Change>, Vec<String>) {
    let mut problems = vec![];
    let snapshots = snapshots(remote, dir, links, &[], false, &mut problems).await;
    let found = found_parts(dir).await;
    let mut due = vec![];
    for link in links {
        let known = pinned::known(dir, &link.source, &snapshots, &found).await;
        if link_state(link, &known) == LinkState::UpdateAvailable {
            due.push(link);
        }
    }
    let sources: Vec<Source> = due.iter().map(|l| l.source.clone()).collect();
    let places = locate(remote, dir, &sources, &snapshots).await;
    let mut changes = vec![];
    for (link, place) in due.into_iter().zip(places) {
        let export = match place {
            Ok(source) => pinned::export(remote, dir, &source, &snapshots).await,
            Err(e) => Err(e),
        };
        match export {
            Ok(export) => changes.push(Change {
                link: link.id.clone(),
                part: NewPart::new(export, &snapshots),
            }),
            Err(e) => problems.push(format!("{}: {e}", link.source.part_name)),
        }
    }
    (changes, problems)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::files::tests::TempDir;
    use crate::link::tests::link_json;
    use crate::pinned::tests::{at, sources, Fake};

    fn link(source: &Source, cad: &str) -> Link {
        let data = json!({
            "schema": crate::link::SCHEMA,
            "links": [link_json("l_1", source, "e:t1", cad)],
        });
        crate::link::parse(&data).unwrap().links.remove(0)
    }

    async fn state(dir: &Path, link: &Link) -> LinkState {
        let s = pinned::cached_snapshot(dir, "doc1").await.unwrap();
        let snapshots = [("doc1".to_string(), s)].into();
        let found = found_parts(dir).await;
        link_state(
            link,
            &pinned::known(dir, &link.source, &snapshots, &found).await,
        )
    }

    /// A part as the slicer has it, made at the first state of the document.
    async fn sent(fake: &Fake, dir: &Path, id: &'static str) -> Link {
        let source = sources("e1", &[id]).remove(0);
        let s = pinned::tests::state(fake, dir, "1").await;
        let export = pinned::export(fake, dir, &source, &s).await.unwrap();
        link(&source, &export.export.fp.cad)
    }

    #[tokio::test]
    async fn a_changed_part_becomes_an_update_and_an_unchanged_one_does_not() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let l = sent(&fake, &dir.0, "JHD").await;
        let links = [l.clone()];
        let calls = fake.calls();
        assert!(fetch(&fake, &dir.0, &links, &[at("1")], true)
            .await
            .is_empty());
        assert_eq!(fake.calls(), calls);
        assert_eq!(state(&dir.0, &l).await, LinkState::Current);

        // Its tab changed, the part did not: 2 + 1 list + 1 mesh.
        fake.change("mid2", &[("e1", "t2")], 5.0);
        assert!(fetch(&fake, &dir.0, &links, &[at("2")], true)
            .await
            .is_empty());
        assert_eq!(fake.calls(), calls + 4);
        assert_eq!(state(&dir.0, &l).await, LinkState::Current);
        assert_eq!(new_mesh(&dir.0, &l).await, None);

        fake.change("mid3", &[("e1", "t3")], 6.0);
        assert!(fetch(&fake, &dir.0, &links, &[at("3")], true)
            .await
            .is_empty());
        assert_eq!(state(&dir.0, &l).await, LinkState::UpdateAvailable);
        // Known now: no more calls until the next change.
        let calls = fake.calls();
        let (changes, _) = changes(&fake, &dir.0, &links).await;
        let new = new_mesh(&dir.0, &l).await;
        assert_eq!(new.as_ref(), Some(&changes[0].part.pinned.file));
        assert!(fetch(&fake, &dir.0, &links, &[at("3")], true)
            .await
            .is_empty());
        assert_eq!(fake.calls(), calls);
        std::fs::remove_file(new.unwrap()).unwrap();
        assert_eq!(
            new_mesh(&dir.0, &l).await,
            None,
            "never fetched for a picture"
        );
        assert_eq!(fake.calls(), calls);
    }

    #[tokio::test]
    async fn a_part_with_a_new_id_is_found_by_its_name() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let mut l = sent(&fake, &dir.0, "JHD").await;
        l.source.part_name = "lid".into();
        fake.change("mid2", &[("e1", "t2")], 6.0);
        *fake.parts.lock().unwrap() = vec![("KKD", "lid"), ("JFD", "pin")];
        let links = [l.clone()];
        assert!(fetch(&fake, &dir.0, &links, &[at("2")], true)
            .await
            .is_empty());
        assert_eq!(state(&dir.0, &l).await, LinkState::UpdateAvailable);
        let found = found_parts(&dir.0).await;
        let now = found_source(&l.source, "e:t2", &found).unwrap().unwrap();
        assert_eq!(now.part_id, "KKD");

        let calls = fake.calls();
        let (changes, problems) = changes(&fake, &dir.0, &links).await;
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(changes[0].link, "l_1");
        assert_eq!(changes[0].part.sig, "e:t2");
        assert_eq!(changes[0].part.source().part_id, "KKD");
        assert_eq!(fake.calls(), calls);
    }

    #[tokio::test]
    async fn a_missing_part_is_said_and_not_asked_for_again() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let l = sent(&fake, &dir.0, "JQD").await;
        fake.change("mid2", &[("e1", "t2")], 6.0);
        // Two of the name: nobody can tell which one it became.
        *fake.parts.lock().unwrap() = vec![("KKD", "JQD"), ("KLD", "JQD")];
        let links = [l.clone()];
        let problems = fetch(&fake, &dir.0, &links, &[at("2")], true).await;
        assert!(problems[0].contains("no longer"), "{problems:?}");
        assert_eq!(state(&dir.0, &l).await, LinkState::SourceMissing);
        let calls = fake.calls();
        let again = fetch(&fake, &dir.0, &links, &[at("2")], true).await;
        assert_eq!(again, problems, "still said");
        assert_eq!(still_wrong(&fake, &dir.0, &links).await, problems);
        assert_eq!(fake.calls(), calls);

        // Put in some other way, or not looked at since the part changed again.
        let mut there = l.clone();
        there.sig = Some("e:t2".into());
        assert!(still_wrong(&fake, &dir.0, &[there]).await.is_empty());
        fake.change("mid3", &[("e1", "t3")], 7.0);
        pinned::tests::state(&fake, &dir.0, "3").await;
        assert!(still_wrong(&fake, &dir.0, &links).await.is_empty());
    }

    #[tokio::test]
    async fn only_a_mesh_of_the_same_state_solves_a_failed_export() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        *fake.parts.lock().unwrap() = vec![("JSD", "JSD")];
        let links = [sent(&fake, &dir.0, "JSD").await];
        let old = pinned::tests::state(&fake, &dir.0, "1").await;
        let broken = Fake {
            broken: true,
            ..Fake::new()
        };
        // It has another id in the new state.
        *broken.parts.lock().unwrap() = vec![("KSD", "JSD")];
        broken.change("mid2", &[("e1", "t2")], 6.0);
        let problems = fetch(&broken, &dir.0, &links, &[at("2")], true).await;
        assert_eq!(problems.len(), 1, "{problems:?}");

        let source = &links[0].source;
        pinned::export(&fake, &dir.0, source, &old).await.unwrap();
        assert_eq!(still_wrong(&fake, &dir.0, &links).await, problems);
        fake.change("mid2", &[("e1", "t2")], 6.0);
        let new = pinned::tests::state(&fake, &dir.0, "2").await;
        let source = sources("e1", &["KSD"]).remove(0);
        pinned::export(&fake, &dir.0, &source, &new).await.unwrap();
        assert!(still_wrong(&fake, &dir.0, &links).await.is_empty());
        let calls = fake.calls();
        let again = fetch(&fake, &dir.0, &links, &[at("2")], true).await;
        assert_eq!(
            (again, fake.calls()),
            (vec![], calls),
            "too early for a new try"
        );
    }

    #[test]
    fn a_made_up_name_identifies_nothing() {
        let mut s = sources("e1", &["JHD"]).remove(0);
        let parts = [json!({ "partId": "K", "name": "Part 1", "bodyType": "solid" })];
        (s.part_name, s.name_default) = ("Part 1".into(), true);
        assert_eq!(find_part(&s, &parts), None);
        s.name_default = false;
        assert_eq!(find_part(&s, &parts).as_deref(), Some("K"));
        s.body_type = "composite".into();
        assert_eq!(find_part(&s, &parts), None);
    }

    #[tokio::test]
    async fn a_part_sent_elsewhere_since_needs_no_call() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let l = sent(&fake, &dir.0, "JHD").await;
        fake.change("mid2", &[("e1", "t2")], 6.0);
        let s = pinned::tests::state(&fake, &dir.0, "2").await;
        pinned::export(&fake, &dir.0, &l.source, &s).await.unwrap();
        let calls = fake.calls();
        let (changes, problems) = changes(&fake, &dir.0, &[l]).await;
        assert_eq!((changes.len(), problems.len()), (1, 0));
        assert_eq!(fake.calls(), calls);
    }

    #[tokio::test]
    async fn detached_links_and_unknown_documents_cost_nothing() {
        let (fake, dir) = (Fake::new(), TempDir::new());
        let mut l = link(&sources("e1", &["JHD"])[0], "x");
        fetch(&fake, &dir.0, &[l.clone()], &[], true).await;
        l.detached = true;
        fetch(&fake, &dir.0, &[l.clone()], &[at("1")], true).await;
        // The open project has no part of it any more.
        (l.detached, l.no_part) = (false, true);
        fetch(&fake, &dir.0, &[l], &[at("1")], true).await;
        assert_eq!(fake.calls(), 0);
    }
}
