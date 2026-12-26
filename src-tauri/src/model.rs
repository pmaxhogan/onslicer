//! Data shapes shared by the disk caches, the Tauri commands and the frontend
//! (src/types.ts), plus the pure helpers that decide paths and staleness.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::configs::Configuration;
use crate::names::{self, cleaned};
use crate::quota::{KeyUsage, RequestLog};

/// How hard a fetch should try to bypass the disk cache.
#[derive(Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Refresh {
    /// Use the cache when it is usable.
    #[default]
    None,
    /// Refetch, but keep whatever provably did not change (documents:
    /// incremental listing; elements: keep part lists of unchanged studios).
    Normal,
    /// Refetch everything and drop dependent caches.
    Full,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Doc {
    pub id: String,
    #[serde(default, deserialize_with = "names::clean")]
    pub name: String,
    #[serde(default)]
    pub modified_at: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub thumb_href: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Element {
    pub id: String,
    #[serde(default, deserialize_with = "names::clean")]
    pub name: String,
    #[serde(default)]
    pub element_type: String,
    #[serde(default)]
    pub data_type: Option<String>,
    #[serde(default)]
    pub microversion_id: Option<String>,
    #[serde(default)]
    pub printable: bool,
    /// The 300x170 thumbnail, when Onshape has one for this tab.
    #[serde(default)]
    pub thumb_href: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub part_id: String,
    #[serde(default, deserialize_with = "names::clean")]
    pub name: String,
    #[serde(default)]
    pub body_type: String,
    #[serde(default)]
    pub is_mesh: bool,
    /// The 300x170 thumbnail, when Onshape has one for this part.
    #[serde(default)]
    pub thumb_href: Option<String>,
    /// Its part studio has no configurations, so the part has this shape everywhere.
    /// False also for "not known".
    #[serde(default)]
    pub one_shape: bool,
    /// Set on an assembly instance (listed under its assembly; `part_id` is
    /// then the instance's id): where its geometry comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ItemSource>,
}

/// The part an assembly instance shows, in the configuration it shows it in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ItemSource {
    pub document_id: String,
    /// "w", "v" or "m": what kind of id `wvm_id` is (workspace, version,
    /// microversion).
    pub wvm: String,
    pub wvm_id: String,
    pub element_id: String,
    pub part_id: String,
    /// As Onshape encodes it ("default", or "name=value;..."); goes into the
    /// export URL as is.
    pub configuration: String,
    /// The configuration values that tell this instance apart from other
    /// instances of the same part in the assembly, for display; often empty.
    #[serde(default, deserialize_with = "names::clean")]
    pub config_label: String,
    /// The instance's "Reference designator" property (set per instance in
    /// Onshape's Instance properties dialog), with those of the
    /// sub-assemblies it sits in: "M1 / smol". Often empty.
    #[serde(default, deserialize_with = "names::clean")]
    pub designator: String,
}

/// cache/docs.json
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DocsCache {
    pub fetched_at: String,
    pub items: Vec<Doc>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DocsResult {
    #[serde(flatten)]
    pub data: DocsCache,
    pub from_cache: bool,
    pub new_calls: u32,
    /// Docs that were new or changed; only set on a fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<usize>,
}

/// cache/elements/<docId>.json. Holds every element, including the 3MF blobs
/// the UI hides.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ElementsCache {
    pub fetched_at: String,
    /// The document's modifiedAt when this list was fetched.
    #[serde(default)]
    pub doc_modified_at: Option<String>,
    /// Fetched with thumbnail hrefs. A list cached before thumbnails existed
    /// lacks them and is refetched once (see `elements_stale`).
    #[serde(default)]
    pub with_thumbs: bool,
    pub items: Vec<Element>,
    /// The tab folders, as Onshape's tab manager shows them: top-level
    /// nodes in sidebar order. `None` when the folder fetch failed.
    #[serde(default)]
    pub tree: Option<Vec<TabNode>>,
    /// The folder tree was fetched (successfully or not). A list cached
    /// before folders existed lacks it and is refetched once.
    #[serde(default)]
    pub with_folders: bool,
}

/// One node of a document's tab tree: a folder or a reference to an element.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TabNode {
    Folder {
        id: String,
        #[serde(deserialize_with = "names::clean")]
        name: String,
        children: Vec<TabNode>,
    },
    Tab {
        id: String,
    },
}

/// A group of the `folders` tree of GET /documents/.../contents
/// (`BTElementGroup-1458`), or an element reference inside one
/// (`BTDocumentElementReference-2484`, which has `elementId`).
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RawTabGroup {
    #[serde(deserialize_with = "names::maybe")]
    pub group_name: Option<String>,
    pub node_id: Option<String>,
    pub element_id: Option<String>,
    pub groups: Vec<RawTabGroup>,
}

/// The top-level nodes under the root group of a contents response.
pub fn tab_tree(root: RawTabGroup) -> Vec<TabNode> {
    root.groups.into_iter().filter_map(tab_node).collect()
}

fn tab_node(g: RawTabGroup) -> Option<TabNode> {
    if let Some(id) = g.element_id {
        return Some(TabNode::Tab { id });
    }
    let name = g.group_name?;
    Some(TabNode::Folder {
        id: g.node_id.unwrap_or_default(),
        name,
        children: tab_tree(RawTabGroup {
            groups: g.groups,
            ..Default::default()
        }),
    })
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ElementsResult {
    #[serde(flatten)]
    pub data: ElementsCache,
    pub from_cache: bool,
    /// Set when the doc changed but the refetch failed, so a cached list is shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_error: Option<String>,
}

/// cache/parts/<docId>-<elementId>.json
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PartsCache {
    pub fetched_at: String,
    /// Fetched with thumbnail hrefs; a list without them counts as a cache miss.
    #[serde(default)]
    pub with_thumbs: bool,
    pub items: Vec<Part>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PartsResult {
    #[serde(flatten)]
    pub data: PartsCache,
    pub from_cache: bool,
}

/// What to export: a whole part studio or blob (`part` null) or one part.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ExportTarget {
    pub doc: Doc,
    pub el: Element,
    #[serde(default)]
    pub part: Option<Part>,
    /// Null when nobody chose one: Onshape then uses the configuration
    /// selected in the browser.
    #[serde(default)]
    pub configuration: Option<Configuration>,
}

impl ExportTarget {
    /// The encoded configuration to send, if any.
    pub fn configuration_value(&self) -> Option<&str> {
        self.configuration
            .as_ref()
            .map(|c| c.value.as_str())
            .filter(|v| !v.is_empty())
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    /// Absolute path of the written file.
    pub file: String,
    pub bytes: usize,
}

/// cache/exported.json: per export target (see `export_key`), the tab's
/// microversion when it was last saved or printed.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExportRecords {
    #[serde(default)]
    pub items: BTreeMap<String, ExportRecord>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExportRecord {
    pub doc_id: String,
    pub element_id: String,
    /// The tab's `tab_signature` at the export. None when it could not be
    /// determined; such a record is stale as soon as the current one is known.
    #[serde(default)]
    pub element_microversion: Option<String>,
    /// Same-document tabs an assembly references; empty for other tabs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps: Vec<String>,
    pub exported_at: String,
}

/// The export targets whose tab changed in Onshape since their last save.
#[derive(Clone, Debug)]
pub struct ExportCheck {
    pub stale: Vec<String>,
    /// The stale targets auto-save should try now: all but those whose last
    /// attempt failed and is not worth repeating yet (`SaveFailures`).
    pub due: Vec<String>,
}

/// invoke("list_tracked"): one export auto-save and the change check follow,
/// named from the cached lists.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Tracked {
    /// As in `ExportCheck::stale`.
    pub key: String,
    /// "document / tab / part", as much of it as is still known.
    pub name: String,
    /// Not in Onshape any more as far as the cached lists tell, so it no
    /// longer updates.
    pub gone: bool,
    pub exported_at: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CallStats {
    pub session: u64,
    pub total: u64,
    pub since: Option<String>,
    pub keys: KeyUsage,
    pub requests: RequestLog,
    /// Why Onshape refuses every request (402), as long as it does.
    pub used_up: Option<&'static str>,
    /// For how long it wants no more requests (429).
    pub paused_secs: Option<u64>,
}

// ---------- pure helpers ----------

/// Onshape ids (documents, workspaces, elements) are short alphanumeric
/// strings. They end up in cache file names, so anything else is rejected
/// rather than allowed to walk the file system.
pub fn check_id(what: &str, id: &str) -> Result<(), String> {
    if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(format!("invalid {what} id"))
    }
}

/// A file name segment Windows accepts: anything outside `[A-Za-z0-9_.- ]`
/// collapses to `_`, whitespace runs to one space, at most 80 characters, and
/// no trailing `.` or space (Windows rejects those).
pub fn sanitize(name: &str) -> String {
    let name = if name.is_empty() { "model" } else { name };
    let mut out = String::with_capacity(name.len());
    let mut in_bad = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ' ') {
            if !(c == ' ' && out.ends_with(' ')) {
                out.push(c);
            }
            in_bad = false;
        } else if !in_bad {
            out.push('_');
            in_bad = true;
        }
    }
    let capped: String = out.trim().chars().take(80).collect();
    let trimmed = capped.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "model".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 3MF blob tabs are frozen snapshots of an export - they silently go stale
/// when the source part studio changes, so they are hidden entirely.
pub fn is_stale_3mf_blob(el: &Element) -> bool {
    el.element_type == "BLOB"
        && (el.data_type.as_deref() == Some("application/3mf") || ends_with_ci(&el.name, ".3mf"))
}

/// An element list as shown: stale 3MF blobs dropped, and `printable`
/// recomputed, since a list cached by an older version may predate a newly
/// printable element type (assemblies).
pub fn visible(mut data: ElementsCache) -> ElementsCache {
    data.items.retain(|e| !is_stale_3mf_blob(e));
    for e in &mut data.items {
        e.printable = is_printable(&e.element_type, e.data_type.as_deref(), &e.name);
    }
    data
}

/// File extension of a blob whose data type marks it printable.
fn printable_blob_ext(data_type: Option<&str>) -> Option<&'static str> {
    match data_type {
        Some("model/stl" | "application/sla") => Some(".stl"),
        _ => None,
    }
}

pub fn is_printable(element_type: &str, data_type: Option<&str>, name: &str) -> bool {
    element_type == "PARTSTUDIO"
        || element_type == "ASSEMBLY"
        || (element_type == "BLOB"
            && (printable_blob_ext(data_type).is_some() || ends_with_ci(name, ".stl")))
}

/// Extension to save a blob under: from its data type, else its name, else .stl.
pub fn blob_ext(data_type: Option<&str>, name: &str) -> &'static str {
    if let Some(ext) = printable_blob_ext(data_type) {
        ext
    } else if ends_with_ci(name, ".3mf") {
        ".3mf"
    } else {
        ".stl"
    }
}

/// Whether a cached element list must be refetched for a document whose
/// current modifiedAt is `doc_modified_at`. A list without a recorded
/// docModifiedAt, or fetched without thumbnails, is stale.
pub fn elements_stale(old: &ElementsCache, doc_modified_at: Option<&str>) -> bool {
    if !old.with_thumbs || !old.with_folders {
        return true;
    }
    match doc_modified_at {
        None => false,
        Some(now) => old.doc_modified_at.as_deref() != Some(now),
    }
}

/// Thumbnail cache key `<prefix>-<stamp>`. The stamp changes whenever the
/// image does: the href's `t` parameter (documents and tabs, bumped by Onshape
/// on change), else the content hash in a `/thumbnails/<hash>/s/<size>` path
/// (parts), else `0`. `prefix` must already be file-name safe.
pub fn thumb_key(prefix: &str, thumb_href: Option<&str>) -> String {
    let url = thumb_href.and_then(|href| Url::parse(href).ok());
    let t = url.as_ref().and_then(|url| {
        url.query_pairs()
            .find(|(k, _)| k == "t")
            .map(|(_, v)| v.into_owned())
    });
    let hash = || {
        let mut segs = url.as_ref()?.path_segments()?;
        segs.find(|s| *s == "thumbnails")?;
        let h = segs.next()?;
        (h.len() >= 16 && h.bytes().all(|b| b.is_ascii_hexdigit())).then(|| h.to_owned())
    };
    let stamp: String = t
        .filter(|t| !t.is_empty())
        .or_else(hash)
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if stamp.is_empty() {
        format!("{prefix}-0")
    } else {
        format!("{prefix}-{stamp}")
    }
}

/// A part id as a file-name segment. Part ids are short alphanumeric strings in
/// practice; anything else is replaced by a hex hash of the id.
pub fn part_file_id(part_id: &str) -> String {
    if check_id("part", part_id).is_ok() {
        return part_id.to_owned();
    }
    format!("x{:016x}", text_hash(part_id))
}

/// FNV-1a, for file names: stable across runs and builds, unlike std's
/// DefaultHasher.
pub fn text_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Stable export path of what `key` ([`export_key`]) names, relative to the app
/// data dir and '/'-separated. The file has the name of the thing itself, which
/// the slicer shows, and its folder has an id, as Onshape allows two documents,
/// tabs or parts of one name. Because the path never changes, a save can
/// overwrite it and the slicer's "Reload from disk" picks up new geometry:
///   exports/<doc>/<tab>-<id>/<part, or tab>.stl
pub fn export_rel(doc_name: &str, el_name: &str, name: &str, key: &str, ext: &str) -> String {
    let mut base = sanitize(name);
    if ends_with_ci(&base, ".stl") || ends_with_ci(&base, ".3mf") {
        // sanitize() output is ASCII, so the last 4 bytes are the extension.
        base.truncate(base.len() - 4);
    }
    let (doc, el) = (sanitize(doc_name), sanitize(el_name));
    // 32 bits: the names before it have to be equal too.
    let id = text_hash(key) as u32;
    format!("exports/{doc}/{el}-{id:08x}/{base}{ext}")
}

fn ends_with_ci(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.is_char_boundary(s.len() - suffix.len())
        && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// `<docId>/<elementId>/<partId or empty>`, then `?<configuration>` when one
/// was chosen; src/ui.ts `exportKey` builds the same string for the Save
/// buttons.
pub fn export_key(
    doc_id: &str,
    element_id: &str,
    part_id: Option<&str>,
    configuration: Option<&str>,
) -> String {
    let key = format!("{doc_id}/{element_id}/{}", part_id.unwrap_or(""));
    match configuration {
        Some(c) if !c.is_empty() => format!("{key}?{c}"),
        _ => key,
    }
}

/// The encoded configuration in an `export_key`.
pub fn key_configuration(key: &str) -> Option<&str> {
    key.split_once('?').map(|(_, c)| c)
}

/// The part (or assembly instance) id in an `export_key`, None for a whole tab.
pub fn key_part<'a>(key: &'a str, rec: &ExportRecord) -> Option<&'a str> {
    key.split('?')
        .next()?
        .strip_prefix(&format!("{}/{}/", rec.doc_id, rec.element_id))
        .filter(|p| !p.is_empty())
}

/// The file name (before `sanitize`) of an export in a chosen configuration.
pub fn configured_stem(stem: &str, configuration: Option<&Configuration>) -> String {
    match configuration.filter(|c| !c.value.is_empty()) {
        Some(c) if c.label.is_empty() => format!("{stem} - default"),
        Some(c) => format!("{stem} - {}", c.label),
        None => stem.to_string(),
    }
}

/// How to list the export `key`. `docs`, `tabs` and `parts` are the cached
/// lists it is looked up in; None (not cached) says nothing about it being gone.
pub fn tracked(
    key: &str,
    rec: &ExportRecord,
    docs: Option<&[Doc]>,
    tabs: Option<&[Element]>,
    parts: Option<&[Part]>,
) -> Tracked {
    let entry = |name: String, gone: bool| Tracked {
        key: key.to_string(),
        name,
        gone,
        exported_at: rec.exported_at.clone(),
    };
    let Some(doc) = docs.and_then(|d| d.iter().find(|d| d.id == rec.doc_id)) else {
        return entry("a document not in the list".into(), docs.is_some());
    };
    let Some(tab) = tabs.and_then(|t| t.iter().find(|e| e.id == rec.element_id)) else {
        return entry(
            format!("{} / a tab no longer in it", doc.name),
            tabs.is_some(),
        );
    };
    let tab_name = format!("{} / {}", doc.name, tab.name);
    let Some(id) = key_part(key, rec) else {
        return entry(tab_name, false);
    };
    match parts.map(|p| p.iter().find(|p| p.part_id == id)) {
        Some(Some(p)) => entry(format!("{tab_name} / {}", p.name), false),
        Some(None) => entry(format!("{tab_name} / a part no longer in it"), true),
        None => entry(format!("{tab_name} / one part"), false),
    }
}

/// What an export record compares: the tab's microversion, followed for an
/// assembly by `|<tab>=<microversion>` for each same-document tab it
/// references (sorted), since editing a referenced part studio need not move
/// the assembly's own microversion. None when any of them is unknown.
pub fn tab_signature(
    doc_id: &str,
    element_id: &str,
    deps: &[String],
    current: &HashMap<(String, String), Option<String>>,
) -> Option<String> {
    let mv = |el: &str| {
        current
            .get(&(doc_id.to_string(), el.to_string()))
            .cloned()
            .flatten()
    };
    let mut sig = mv(element_id)?;
    let mut deps: Vec<&String> = deps.iter().collect();
    deps.sort();
    deps.dedup();
    for dep in deps {
        sig.push_str(&format!("|{dep}={}", mv(dep)?));
    }
    Some(sig)
}

/// Keys of the records whose tab (or, for an assembly, a tab it references)
/// now has a different microversion. A tab that is gone, or whose current
/// microversion is unknown, is not stale: there is nothing reliable to
/// compare. A record without a microversion is stale, or changes to that tab
/// would go unnoticed for good; saving it again records one.
pub fn stale_keys(
    records: &ExportRecords,
    current: &HashMap<(String, String), Option<String>>,
) -> Vec<String> {
    records
        .items
        .iter()
        .filter(|(_, r)| {
            let now = tab_signature(&r.doc_id, &r.element_id, &r.deps, current);
            now.is_some() && now != r.element_microversion
        })
        .map(|(k, _)| k.clone())
        .collect()
}

/// First pause after a failed auto-save; doubles with each further failure.
const RETRY_FIRST: Duration = Duration::from_secs(120);
const RETRY_MAX: Duration = Duration::from_secs(3600);

/// Auto-saves that failed, so a target that cannot be exported (its part was
/// deleted, its geometry is broken) is not tried again on every change check.
/// In memory only: a restart tries each once more.
#[derive(Default, Debug)]
pub struct SaveFailures(HashMap<String, SaveFailure>);

#[derive(Debug)]
struct SaveFailure {
    /// The target's `tab_signature` when it failed.
    signature: Option<String>,
    failures: u32,
    /// None: pointless until the tab changes.
    retry_at: Option<Instant>,
}

impl SaveFailures {
    /// Whether `key`, whose tab is now at `signature`, should be tried.
    pub fn due(&self, key: &str, signature: Option<&str>, now: Instant) -> bool {
        match self.0.get(key) {
            None => true,
            Some(f) if f.signature.as_deref() != signature => true,
            Some(f) => f.retry_at.is_some_and(|t| now >= t),
        }
    }

    /// `gone`: the target itself no longer exists in that version of the tab.
    pub fn failed(&mut self, key: &str, signature: Option<String>, gone: bool, now: Instant) {
        let before = self.0.get(key).filter(|f| f.signature == signature);
        let failures = before.map_or(0, |f| f.failures) + 1;
        let wait = RETRY_FIRST * 2u32.pow((failures - 1).min(10));
        let retry_at = (!gone).then(|| now + wait.min(RETRY_MAX));
        self.0.insert(
            key.to_string(),
            SaveFailure {
                signature,
                failures,
                retry_at,
            },
        );
    }

    pub fn succeeded(&mut self, key: &str) {
        self.0.remove(key);
    }
}

/// The parts of an assembly definition (`GET /assemblies/...` with
/// `includeNonSolids=true`, without which composite parts are left out) that
/// matter here: its instances, the sub-assemblies they nest, and the body
/// type of each part.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AssemblyDef {
    pub root_assembly: SubAssembly,
    pub sub_assemblies: Vec<SubAssembly>,
    pub parts: Vec<AsmPart>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SubAssembly {
    pub instances: Vec<AsmInstance>,
    pub document_id: String,
    pub element_id: String,
    pub full_configuration: String,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AsmInstance {
    pub id: String,
    #[serde(deserialize_with = "names::clean")]
    pub name: String,
    /// "Part" or "Assembly".
    #[serde(rename = "type")]
    pub kind: String,
    pub suppressed: bool,
    /// The "Reference designator" instance property; "" when unset.
    #[serde(deserialize_with = "names::clean")]
    pub designator: String,
    pub document_id: String,
    pub element_id: String,
    pub part_id: String,
    pub configuration: String,
    pub full_configuration: String,
    pub document_microversion: String,
    /// Set when the instance comes from a version of another document.
    pub document_version: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AsmPart {
    pub document_id: String,
    pub element_id: String,
    pub part_id: String,
    pub full_configuration: String,
    pub body_type: String,
}

/// Sub-assemblies nest no deeper than this; deeper is taken for a cycle.
const MAX_ASM_DEPTH: usize = 16;

/// A part instance found by [`assembly_items`], with its id path, its
/// display name and its reference designators from the root.
struct FoundInstance<'a> {
    path: String,
    name: String,
    designator: String,
    inst: &'a AsmInstance,
}

/// Where `walk_instances` is in the tree: the id path, display name and
/// reference designators of the sub-assembly instance it walks.
#[derive(Default)]
struct WalkAt {
    path: String,
    name: String,
    designator: String,
}

/// `parent / child`, or whichever of the two is not empty.
fn join_path(parent: &str, child: &str) -> String {
    match (parent.is_empty(), child.is_empty()) {
        (true, _) => child.to_owned(),
        (_, true) => parent.to_owned(),
        _ => format!("{parent} / {child}"),
    }
}

fn walk_instances<'a>(
    def: &'a AssemblyDef,
    insts: &'a [AsmInstance],
    at: &WalkAt,
    depth: usize,
    out: &mut Vec<FoundInstance<'a>>,
) {
    for i in insts.iter().filter(|i| !i.suppressed) {
        let here = WalkAt {
            path: if at.path.is_empty() {
                i.id.clone()
            } else {
                format!("{}/{}", at.path, i.id)
            },
            name: join_path(&at.name, &i.name),
            designator: join_path(&at.designator, i.designator.trim()),
        };
        match i.kind.as_str() {
            "Part" if !i.part_id.is_empty() => out.push(FoundInstance {
                path: here.path,
                name: here.name,
                designator: here.designator,
                inst: i,
            }),
            "Assembly" if depth < MAX_ASM_DEPTH => {
                let sub = def.sub_assemblies.iter().find(|s| {
                    s.document_id == i.document_id
                        && s.element_id == i.element_id
                        && s.full_configuration == i.full_configuration
                });
                if let Some(sub) = sub {
                    walk_instances(def, &sub.instances, &here, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

/// Every part instance of an assembly, sub-assemblies flattened into their
/// parts ("motor <1> / casing <1>"), as items to list and export one by one.
/// Suppressed instances and bodies that cannot be printed (sheets, wires) are
/// left out. `workspace` is the workspace of `doc_id`, in which the assembly
/// sees the other tabs of its own document.
pub fn assembly_items(def: &AssemblyDef, doc_id: &str, workspace: &str) -> Vec<Part> {
    let mut found = Vec::new();
    walk_instances(
        def,
        &def.root_assembly.instances,
        &WalkAt::default(),
        0,
        &mut found,
    );
    let body_type = |i: &AsmInstance| {
        def.parts
            .iter()
            .find(|p| {
                p.document_id == i.document_id
                    && p.element_id == i.element_id
                    && p.part_id == i.part_id
                    && p.full_configuration == i.full_configuration
            })
            .map(|p| p.body_type.clone())
            .unwrap_or_default()
    };
    // Configurations of every instance of each part, to label what differs.
    let configs_of = |i: &AsmInstance| -> Vec<&str> {
        found
            .iter()
            .map(|f| f.inst)
            .filter(|o| {
                o.document_id == i.document_id
                    && o.element_id == i.element_id
                    && o.part_id == i.part_id
            })
            .map(|o| o.full_configuration.as_str())
            .collect()
    };
    found
        .iter()
        .filter_map(|f| {
            let i = f.inst;
            let body_type = body_type(i);
            if matches!(body_type.as_str(), "sheet" | "wire" | "point") {
                return None;
            }
            let version = i.document_version.as_deref().filter(|v| !v.is_empty());
            let (wvm, wvm_id) = match version {
                Some(v) => ("v", v.to_owned()),
                None if i.document_id == doc_id => ("w", workspace.to_owned()),
                None => ("m", i.document_microversion.clone()),
            };
            Some(Part {
                part_id: part_file_id(&f.path),
                name: f.name.clone(),
                body_type,
                is_mesh: false,
                thumb_href: None,
                one_shape: false,
                source: Some(ItemSource {
                    document_id: i.document_id.clone(),
                    wvm: wvm.into(),
                    wvm_id,
                    element_id: i.element_id.clone(),
                    part_id: i.part_id.clone(),
                    configuration: i.configuration.clone(),
                    config_label: cleaned(&config_label(&i.full_configuration, &configs_of(i))),
                    designator: f.designator.clone(),
                }),
            })
        })
        .collect()
}

/// "a=1;b=2" as (name, value) pairs; "default" and "" have none.
fn config_pairs(config: &str) -> Vec<(&str, &str)> {
    config
        .split(';')
        .filter_map(|p| p.split_once('='))
        .collect()
}

/// The values of `config` that differ among `all` (the configurations of
/// every instance of the same part), readable: "motor_depth 60 mm". Empty
/// when they are all alike.
pub fn config_label(config: &str, all: &[&str]) -> String {
    let parsed: Vec<Vec<(&str, &str)>> = all.iter().map(|c| config_pairs(c)).collect();
    let differs = |pairs: &[(&str, &str)], name: &str, value: &str| {
        !pairs.iter().any(|(k, v)| *k == name && *v == value)
    };
    config_pairs(config)
        .into_iter()
        .filter(|(name, value)| parsed.iter().any(|p| differs(p, name, value)))
        .map(|(name, value)| format!("{name} {}", config_value(value)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A configuration value as Onshape encodes it ("0.06+meter", "true",
/// "Option_2"), readable, with lengths in mm.
fn config_value(v: &str) -> String {
    let Some((num, unit)) = v.split_once('+') else {
        return v.to_owned();
    };
    let Ok(x) = num.parse::<f64>() else {
        return v.replace('+', " ");
    };
    let round = |x: f64| (x * 1e6).round() / 1e6;
    match unit {
        "meter" => format!("{} mm", round(x * 1000.0)),
        "centimeter" => format!("{} mm", round(x * 10.0)),
        "millimeter" => format!("{} mm", round(x)),
        "inch" => format!("{} in", round(x)),
        "foot" => format!("{} ft", round(x)),
        "degree" => format!("{} deg", round(x)),
        "radian" => format!("{} rad", round(x)),
        other => format!("{} {other}", round(x)),
    }
}

/// The file name (before `sanitize`, which would turn the brackets into
/// underscores) of an assembly instance's export, its reference designators
/// last so instances of one part tell apart:
/// ("motor <1> / casing <2>", "M1 / C2") -> "motor 1 - casing 2 - M1 - C2".
pub fn item_file_stem(name: &str, designator: &str) -> String {
    let stem = name.replace(" / ", " - ").replace(['<', '>'], "");
    if designator.is_empty() {
        stem
    } else {
        format!("{stem} - {}", designator.replace(" / ", " - "))
    }
}

impl AssemblyDef {
    /// Tabs of `doc_id` other than `self_id` that the assembly references,
    /// sorted and deduplicated. References into other documents point at
    /// versions, which never change.
    pub fn same_doc_deps(&self, doc_id: &str, self_id: &str) -> Vec<String> {
        let set: BTreeSet<String> = std::iter::once(&self.root_assembly)
            .chain(&self.sub_assemblies)
            .flat_map(|a| &a.instances)
            .filter(|i| {
                i.document_id == doc_id && !i.element_id.is_empty() && i.element_id != self_id
            })
            .map(|i| i.element_id.clone())
            .collect();
        set.into_iter().collect()
    }
}

/// Rescales a binary STL to millimeters, in place. Onshape's assembly STL
/// translation ignores the requested unit and writes meters, saying so in the
/// header ("... Units = meters"); slicers read STL as millimeters. A header
/// without a unit is left alone.
pub fn stl_to_mm(bytes: &mut [u8]) -> Result<(), String> {
    let n = match bytes.get(80..84) {
        Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize,
        None => return Err("export is not a binary STL".into()),
    };
    if bytes.len() != 84 + 50 * n {
        return Err("export is not a single binary STL".into());
    }
    let header = String::from_utf8_lossy(&bytes[..80]).to_ascii_lowercase();
    let Some(unit) = header.split("units =").nth(1) else {
        return Ok(());
    };
    let unit = unit.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    let unit = unit
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    let scale: f32 = match unit {
        "meter" | "meters" | "m" => 1000.0,
        "centimeter" | "centimeters" | "cm" => 10.0,
        "millimeter" | "millimeters" | "mm" => return Ok(()),
        "inch" | "inches" | "in" => 25.4,
        "foot" | "feet" | "ft" => 304.8,
        other => return Err(format!("export has an unknown unit ({other})")),
    };
    for t in 0..n {
        // Each triangle: normal (3 floats, unchanged), 3 vertices, attribute.
        for k in 0..9 {
            let o = 84 + 50 * t + 12 + 4 * k;
            let v = f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
            bytes[o..o + 4].copy_from_slice(&(v * scale).to_le_bytes());
        }
    }
    let mut h = [0u8; 80];
    let text = b"STL generated by ONSHAPE, rescaled by onslicer. Units = millimeters";
    h[..text.len()].copy_from_slice(text);
    bytes[..80].copy_from_slice(&h);
    Ok(())
}

/// `GET /translations/{id}`, and the response to starting one.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Translation {
    pub id: String,
    /// ACTIVE, DONE or FAILED.
    pub request_state: String,
    pub failure_reason: Option<String>,
    pub result_external_data_ids: Option<Vec<String>>,
}

/// "<what> <status>: <reason>" for a failed response: the `message` of
/// Onshape's JSON errors, a short plain-text body as is, and nothing for an
/// HTML page or other markup nobody wants to read in a toast.
pub fn error_text(what: &str, status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct Body {
        message: Option<String>,
    }
    let body = body.trim();
    let reason = match serde_json::from_str::<Body>(body) {
        Ok(b) => b.message.unwrap_or_default(),
        Err(_) if body.starts_with(['<', '{', '[']) => String::new(),
        Err(_) => body.to_string(),
    };
    let reason: String = reason.trim().chars().take(200).collect();
    if reason.is_empty() {
        format!("{what} {status}")
    } else {
        format!("{what} {status}: {reason}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(element_type: &str, data_type: Option<&str>, name: &str) -> Element {
        Element {
            id: "e1".into(),
            name: name.into(),
            element_type: element_type.into(),
            data_type: data_type.map(Into::into),
            microversion_id: None,
            printable: false,
            thumb_href: None,
        }
    }

    fn cache(doc_modified_at: Option<&str>) -> ElementsCache {
        ElementsCache {
            fetched_at: "2026-01-15T00:00:00Z".into(),
            doc_modified_at: doc_modified_at.map(Into::into),
            with_thumbs: true,
            items: vec![],
            tree: None,
            with_folders: true,
        }
    }

    #[test]
    fn tab_tree_keeps_sidebar_order_and_nesting() {
        let raw: RawTabGroup = serde_json::from_str(
            r#"{"btType":"BTElementGroup-1458","groupName":"","nodeId":"root","groups":[
                {"btType":"BTDocumentElementReference-2484","nodeId":"n1","elementId":"e1"},
                {"btType":"BTElementGroup-1458","groupName":"Brackets","nodeId":"f1","groups":[
                    {"btType":"BTDocumentElementReference-2484","nodeId":"n2","elementId":"e2"},
                    {"btType":"BTElementGroup-1458","groupName":"Old","nodeId":"f2","groups":[]}
                ]},
                {"btType":"BTDocumentElementReference-2484","nodeId":"n3","elementId":"e3"}
            ]}"#,
        )
        .unwrap();
        let tab = |id: &str| TabNode::Tab { id: id.into() };
        assert_eq!(
            tab_tree(raw),
            vec![
                tab("e1"),
                TabNode::Folder {
                    id: "f1".into(),
                    name: "Brackets".into(),
                    children: vec![
                        tab("e2"),
                        TabNode::Folder {
                            id: "f2".into(),
                            name: "Old".into(),
                            children: vec![],
                        },
                    ],
                },
                tab("e3"),
            ]
        );
    }

    #[test]
    fn tab_nodes_serialize_with_a_kind_tag() {
        let json = serde_json::to_string(&TabNode::Tab { id: "e1".into() }).unwrap();
        assert_eq!(json, r#"{"kind":"tab","id":"e1"}"#);
    }

    #[test]
    fn elements_fetched_without_folders_are_stale() {
        let mut old = cache(Some("2026-01-01T00:00:00Z"));
        old.with_folders = false;
        assert!(elements_stale(&old, Some("2026-01-01T00:00:00Z")));
    }

    #[test]
    fn sanitize_replaces_characters_windows_rejects() {
        assert_eq!(sanitize("a/b\\c:d*e?f\"g<h>i|j"), "a_b_c_d_e_f_g_h_i_j");
    }

    #[test]
    fn sanitize_collapses_runs_of_invalid_characters() {
        assert_eq!(sanitize("a//b"), "a_b");
        assert_eq!(sanitize("tab\there"), "tab_here");
    }

    #[test]
    fn sanitize_collapses_whitespace_and_trims_trailing_dots_and_spaces() {
        assert_eq!(sanitize("  my   part. . "), "my part");
    }

    #[test]
    fn sanitize_falls_back_to_model() {
        assert_eq!(sanitize(""), "model");
        assert_eq!(sanitize("..."), "model");
    }

    #[test]
    fn sanitize_caps_the_length_at_80_characters() {
        assert_eq!(sanitize(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn stale_3mf_blobs_are_flagged_by_data_type_or_name() {
        assert!(is_stale_3mf_blob(&el("BLOB", Some("application/3mf"), "")));
        assert!(is_stale_3mf_blob(&el("BLOB", None, "Plate.3MF")));
    }

    #[test]
    fn stl_blobs_and_part_studios_are_not_stale_3mf() {
        assert!(!is_stale_3mf_blob(&el("BLOB", Some("model/stl"), "a.stl")));
        assert!(!is_stale_3mf_blob(&el("PARTSTUDIO", None, "x.3mf")));
    }

    #[test]
    fn visible_recomputes_printable_and_hides_3mf_blobs() {
        let mut c = cache(None);
        c.items = vec![
            el("ASSEMBLY", None, "Asm"),
            el("BLOB", Some("application/3mf"), "Plate.3mf"),
            el("VARIABLESTUDIO", None, "vars"),
        ];
        let v = visible(c);
        let got: Vec<_> = v
            .items
            .iter()
            .map(|e| (e.name.as_str(), e.printable))
            .collect();
        assert_eq!(got, vec![("Asm", true), ("vars", false)]);
    }

    #[test]
    fn printable_and_blob_ext() {
        assert!(is_printable("PARTSTUDIO", None, "x"));
        assert!(is_printable("BLOB", Some("application/sla"), "x"));
        assert!(is_printable("BLOB", None, "Bracket.STL"));
        assert!(!is_printable("BLOB", None, "notes.txt"));
        assert!(is_printable("ASSEMBLY", None, "x"));
        assert!(!is_printable("DRAWING", None, "x.stl"));
        assert_eq!(blob_ext(Some("model/stl"), "x.3mf"), ".stl");
        assert_eq!(blob_ext(None, "Plate.3MF"), ".3mf");
        assert_eq!(blob_ext(None, "thing"), ".stl");
    }

    #[test]
    fn elements_never_stale_without_doc_modified_at() {
        assert!(!elements_stale(&cache(Some("2026-01-01T00:00:00Z")), None));
    }

    #[test]
    fn elements_stale_compares_the_recorded_doc_modified_at() {
        let old = cache(Some("2026-01-01T00:00:00Z"));
        assert!(!elements_stale(&old, Some("2026-01-01T00:00:00Z")));
        assert!(elements_stale(&old, Some("2026-02-01T00:00:00Z")));
    }

    #[test]
    fn elements_without_recorded_doc_modified_at_are_stale() {
        assert!(elements_stale(&cache(None), Some("2026-01-01T00:00:00Z")));
    }

    #[test]
    fn thumb_key_is_stamped_with_the_t_parameter() {
        assert_eq!(
            thumb_key("d1", Some("https://cad.onshape.com/thumb?t=12:34-ab")),
            "d1-1234ab"
        );
    }

    #[test]
    fn thumb_key_uses_the_content_hash_of_a_part_thumbnail() {
        assert_eq!(
            thumb_key(
                "d1-e1-JJD",
                Some("https://cad.onshape.com/api/thumbnails/dcbf8fe354db4fbf7da6a914ee1e69de4870c8ae/s/300x170")
            ),
            "d1-e1-JJD-dcbf8fe354db4fbf7da6a914ee1e69de4870c8ae"
        );
        // A short or non-hex segment is not a content hash.
        assert_eq!(
            thumb_key(
                "p",
                Some("https://cad.onshape.com/api/thumbnails/d/abc/s/300x170")
            ),
            "p-0"
        );
    }

    #[test]
    fn part_file_id_keeps_plain_ids_and_hashes_the_rest() {
        assert_eq!(part_file_id("JJD"), "JJD");
        let odd = part_file_id("J/../D");
        assert!(odd.starts_with('x') && odd.len() == 17);
        assert!(check_id("part", &odd).is_ok());
        assert_eq!(odd, part_file_id("J/../D"));
    }

    #[test]
    fn elements_fetched_without_thumbnails_are_stale() {
        let mut old = cache(Some("2026-01-01T00:00:00Z"));
        old.with_thumbs = false;
        assert!(elements_stale(&old, Some("2026-01-01T00:00:00Z")));
        assert!(elements_stale(&old, None));
    }

    #[test]
    fn thumb_key_uses_0_without_t_or_with_an_invalid_href() {
        assert_eq!(
            thumb_key("d1", Some("https://cad.onshape.com/thumb")),
            "d1-0"
        );
        assert_eq!(thumb_key("d1", Some("not a url")), "d1-0");
        assert_eq!(thumb_key("d1", None), "d1-0");
    }

    #[test]
    fn an_export_has_a_plain_name_in_a_folder_of_its_own() {
        let whole = export_rel("My Doc", "Bracket.stl", "Bracket.stl", "d1/e1/", ".stl");
        let id = whole.strip_prefix("exports/My Doc/Bracket.stl-").unwrap();
        assert_eq!(id.split_once('/').unwrap().1, "Bracket.stl");
        let part = |key| export_rel("My Doc", "Tab", "Arm: left", key, ".stl");
        assert!(part("d1/e1/a").ends_with("/Arm_ left.stl"));
        assert_eq!(part("d1/e1/a"), part("d1/e1/a"));
        // Another document, tab and part with the same names.
        assert_ne!(part("d1/e1/a"), part("d2/e1/a"));
        assert_ne!(part("d1/e1/a"), part("d1/e2/a"));
        assert_ne!(part("d1/e1/a"), part("d1/e1/b"));
    }

    fn record(el: &str, mv: Option<&str>) -> ExportRecord {
        ExportRecord {
            doc_id: "d".into(),
            element_id: el.into(),
            element_microversion: mv.map(Into::into),
            deps: vec![],
            exported_at: "t".into(),
        }
    }

    fn mvs(pairs: &[(&str, Option<&str>)]) -> HashMap<(String, String), Option<String>> {
        pairs
            .iter()
            .map(|(e, mv)| (("d".to_string(), e.to_string()), mv.map(String::from)))
            .collect()
    }

    #[test]
    fn tab_signature_is_the_microversion_plus_sorted_deps() {
        let cur = mvs(&[
            ("a", Some("1")),
            ("s1", Some("x")),
            ("s2", Some("y")),
            ("u", None),
        ]);
        assert_eq!(tab_signature("d", "a", &[], &cur).as_deref(), Some("1"));
        let deps = vec!["s2".to_string(), "s1".to_string(), "s2".to_string()];
        assert_eq!(
            tab_signature("d", "a", &deps, &cur).as_deref(),
            Some("1|s1=x|s2=y")
        );
        assert_eq!(tab_signature("d", "a", &["u".to_string()], &cur), None);
        assert_eq!(tab_signature("d", "a", &["gone".to_string()], &cur), None);
        assert_eq!(tab_signature("d", "u", &[], &cur), None);
        assert_eq!(tab_signature("other", "a", &[], &cur), None);
    }

    #[test]
    fn an_assembly_goes_stale_when_a_referenced_tab_changes() {
        let mut records = ExportRecords::default();
        let mut asm = record("asm", Some("1|ps=x"));
        asm.deps = vec!["ps".into()];
        records.items.insert("d/asm/".into(), asm);
        let same = mvs(&[("asm", Some("1")), ("ps", Some("x"))]);
        assert!(stale_keys(&records, &same).is_empty());
        let moved = mvs(&[("asm", Some("1")), ("ps", Some("x2"))]);
        assert_eq!(stale_keys(&records, &moved), vec!["d/asm/"]);
        let gone = mvs(&[("asm", Some("1"))]);
        assert!(stale_keys(&records, &gone).is_empty());
    }

    #[test]
    fn records_without_deps_keep_their_old_shape() {
        let r: ExportRecord = serde_json::from_str(
            r#"{"docId":"d","elementId":"e","elementMicroversion":"m","exportedAt":"t"}"#,
        )
        .unwrap();
        assert!(r.deps.is_empty());
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("deps").is_none());
    }

    #[test]
    fn assembly_def_lists_same_doc_tabs_once() {
        let def: AssemblyDef = serde_json::from_str(
            r#"{
              "rootAssembly": {"instances": [
                {"documentId": "d", "elementId": "ps1", "type": "Part"},
                {"documentId": "d", "elementId": "ps1", "type": "Part"},
                {"documentId": "other", "elementId": "ext", "type": "Part"},
                {"documentId": "d", "elementId": "sub", "type": "Assembly"}
              ]},
              "subAssemblies": [{"instances": [
                {"documentId": "d", "elementId": "ps2"},
                {"documentId": "d", "elementId": "asm"}
              ]}]
            }"#,
        )
        .unwrap();
        assert_eq!(def.same_doc_deps("d", "asm"), vec!["ps1", "ps2", "sub"]);
        let empty: AssemblyDef = serde_json::from_str("{}").unwrap();
        assert!(empty.root_assembly.instances.is_empty());
    }

    #[test]
    fn assembly_items_flattens_instances_and_labels_their_configurations() {
        let def: AssemblyDef = serde_json::from_str(
            r#"{
              "rootAssembly": {"instances": [
                {"type": "Part", "id": "i1", "name": "mount <1>", "documentId": "d",
                 "elementId": "ps", "partId": "JhD",
                 "configuration": "depth=0.04+meter;show=false",
                 "fullConfiguration": "depth=0.04+meter;show=false"},
                {"type": "Part", "id": "i2", "name": "mount <2>", "designator": " big ",
                 "documentId": "d",
                 "elementId": "ps", "partId": "JhD",
                 "configuration": "depth=0.06+meter;show=false",
                 "fullConfiguration": "depth=0.06+meter;show=false"},
                {"type": "Part", "id": "i3", "name": "gone <1>", "suppressed": true,
                 "documentId": "d", "elementId": "ps", "partId": "JkD"},
                {"type": "Part", "id": "i4", "name": "skin <1>", "documentId": "d",
                 "elementId": "ps", "partId": "JmD", "configuration": "default",
                 "fullConfiguration": "default"},
                {"type": "Assembly", "id": "a/1", "name": "motor <1>", "designator": "M1",
                 "documentId": "d",
                 "elementId": "sub", "fullConfiguration": "default"}
              ]},
              "subAssemblies": [{"documentId": "d", "elementId": "sub",
                "fullConfiguration": "default", "instances": [
                {"type": "Part", "id": "s1", "name": "shaft <1>", "designator": "S1",
                 "documentId": "other",
                 "elementId": "ext", "partId": "JPD", "configuration": "default",
                 "fullConfiguration": "default", "documentVersion": "ver"}
              ]}],
              "parts": [
                {"documentId": "d", "elementId": "ps", "partId": "JhD",
                 "fullConfiguration": "depth=0.04+meter;show=false", "bodyType": "composite"},
                {"documentId": "d", "elementId": "ps", "partId": "JmD",
                 "fullConfiguration": "default", "bodyType": "sheet"}
              ]
            }"#,
        )
        .unwrap();
        let items = assembly_items(&def, "d", "ws");
        let names: Vec<&str> = items.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["mount <1>", "mount <2>", "motor <1> / shaft <1>"]);
        let src = |i: usize| items[i].source.clone().unwrap();
        assert_eq!(items[0].part_id, "i1");
        assert_eq!(items[0].body_type, "composite");
        assert_eq!((src(0).wvm.as_str(), src(0).wvm_id.as_str()), ("w", "ws"));
        assert_eq!(src(0).configuration, "depth=0.04+meter;show=false");
        assert_eq!(src(0).config_label, "depth 40 mm");
        assert_eq!(src(1).config_label, "depth 60 mm");
        // A nested id path is not a plain id, so it is hashed.
        assert!(items[2].part_id.starts_with('x'));
        assert_eq!((src(2).wvm.as_str(), src(2).wvm_id.as_str()), ("v", "ver"));
        assert_eq!(src(2).config_label, "");
        assert_eq!(src(0).designator, "", "unset stays empty");
        assert_eq!(src(1).designator, "big");
        assert_eq!(src(2).designator, "M1 / S1");
    }

    #[test]
    fn config_labels_read_like_units() {
        assert_eq!(config_value("0.1+meter"), "100 mm");
        assert_eq!(config_value("2.5+centimeter"), "25 mm");
        assert_eq!(config_value("0.5+inch"), "0.5 in");
        assert_eq!(config_value("90+degree"), "90 deg");
        assert_eq!(config_value("true"), "true");
        assert_eq!(config_value("Option_2"), "Option_2");
        assert_eq!(config_label("default", &["default", "a=1"]), "");
        assert_eq!(
            config_label("a=1;b=x", &["a=1;b=x", "a=2;b=x"]),
            "a 1",
            "values all instances share are left out"
        );
    }

    #[test]
    fn item_file_stem_reads_well_after_sanitizing() {
        let stem = item_file_stem("motor <1> / casing <2>", "");
        assert_eq!(stem, "motor 1 - casing 2");
        assert_eq!(sanitize(&stem), stem);
        let stem = item_file_stem("motor <1> / casing <2>", "M1 / big one");
        assert_eq!(stem, "motor 1 - casing 2 - M1 - big one");
        assert_eq!(sanitize(&stem), stem);
    }

    fn stl(header: &str, verts: &[f32]) -> Vec<u8> {
        let mut b = vec![0u8; 80];
        b[..header.len()].copy_from_slice(header.as_bytes());
        let n = verts.len() / 9;
        b.extend_from_slice(&(n as u32).to_le_bytes());
        for tri in verts.chunks(9) {
            b.extend_from_slice(&[0u8; 12]);
            for v in tri {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&[0u8; 2]);
        }
        b
    }

    fn verts(b: &[u8]) -> Vec<f32> {
        (0..9)
            .map(|k| f32::from_le_bytes(b[96 + 4 * k..100 + 4 * k].try_into().unwrap()))
            .collect()
    }

    #[test]
    fn stl_to_mm_scales_meters_and_rewrites_the_header() {
        let v = [0.0, 0.0, 0.0, 0.065, 0.0, 0.0, 0.0, 0.11, 0.001];
        let mut b = stl(
            "root\0 STL generated by ONSHAPE BY PTC INC, 1.223. Units = meters",
            &v,
        );
        stl_to_mm(&mut b).unwrap();
        let got = verts(&b);
        for (g, want) in got
            .iter()
            .zip([0.0, 0.0, 0.0, 65.0, 0.0, 0.0, 0.0, 110.0, 1.0])
        {
            assert!((g - want).abs() < 1e-3, "{got:?}");
        }
        assert!(String::from_utf8_lossy(&b[..80]).contains("Units = millimeters"));
        // Already millimeters now: a second pass changes nothing.
        let again = b.clone();
        stl_to_mm(&mut b).unwrap();
        assert_eq!(b, again);
    }

    #[test]
    fn stl_to_mm_handles_other_units_and_bad_input() {
        let mut b = stl("Units = inches", &[1.0; 9]);
        stl_to_mm(&mut b).unwrap();
        assert!((verts(&b)[0] - 25.4).abs() < 1e-4);
        let mut b = stl("no unit here", &[2.0; 9]);
        stl_to_mm(&mut b).unwrap();
        assert_eq!(verts(&b)[0], 2.0);
        assert!(stl_to_mm(&mut stl("Units = parsecs", &[1.0; 9])).is_err());
        assert!(stl_to_mm(&mut b"PK\x03\x04 zip".to_vec()).is_err());
        let mut short = stl("Units = meters", &[1.0; 9]);
        short.pop();
        assert!(stl_to_mm(&mut short).is_err());
    }

    #[test]
    fn translation_parses_the_api_shape() {
        let t: Translation = serde_json::from_str(
            r#"{"id":"t1","requestState":"FAILED","failureReason":"no geometry","resultExternalDataIds":null}"#,
        )
        .unwrap();
        assert_eq!(t.request_state, "FAILED");
        assert_eq!(t.failure_reason.as_deref(), Some("no geometry"));
        assert!(t.result_external_data_ids.is_none());
        let t: Translation = serde_json::from_str(
            r#"{"id":"t1","requestState":"DONE","resultExternalDataIds":["f"]}"#,
        )
        .unwrap();
        assert_eq!(t.result_external_data_ids, Some(vec!["f".to_string()]));
    }

    #[test]
    fn export_key_leaves_the_part_empty_for_a_whole_tab() {
        assert_eq!(export_key("d", "e", None, None), "d/e/");
        assert_eq!(export_key("d", "e", Some("JHD"), None), "d/e/JHD");
    }

    #[test]
    fn a_chosen_configuration_is_part_of_the_export_key() {
        let key = export_key("d", "e", Some("JHD"), Some("a=1;b=0.1+meter"));
        assert_eq!(key, "d/e/JHD?a=1;b=0.1+meter");
        let rec = record("e", None);
        assert_eq!(key_part(&key, &rec), Some("JHD"));
        assert_eq!(key_configuration(&key), Some("a=1;b=0.1+meter"));
        let whole = export_key("d", "e", None, Some("a=1"));
        assert_eq!(key_part(&whole, &rec), None);
        assert_eq!(export_key("d", "e", None, Some("")), "d/e/");
        assert_eq!(key_configuration("d/e/JHD"), None);
    }

    #[test]
    fn a_configured_export_gets_its_own_file_name() {
        let c = |value: &str, label: &str| Configuration {
            value: value.into(),
            label: label.into(),
        };
        assert_eq!(configured_stem("cap", None), "cap");
        assert_eq!(configured_stem("cap", Some(&c("", ""))), "cap");
        assert_eq!(configured_stem("cap", Some(&c("a=1", ""))), "cap - default");
        assert_eq!(configured_stem("cap", Some(&c("a=2", "a 2"))), "cap - a 2");
    }

    #[test]
    fn tracked_exports_are_named_and_flagged_from_the_cached_lists() {
        let docs: Vec<Doc> = serde_json::from_str(r#"[{"id":"d","name":"Doc"}]"#).unwrap();
        let mut tab = el("PARTSTUDIO", None, "Tab");
        tab.id = "e".into();
        let tabs = [tab];
        let parts: Vec<Part> = serde_json::from_str(r#"[{"partId":"P","name":"Arm"}]"#).unwrap();
        let rec = record("e", Some("1"));
        let get = |key: &str, tabs: Option<&[Element]>, parts: Option<&[Part]>| {
            let t = tracked(key, &rec, Some(&docs), tabs, parts);
            (t.name, t.gone)
        };
        let parts = Some(&parts[..]);
        let tabs = Some(&tabs[..]);
        assert_eq!(get("d/e/", tabs, None), ("Doc / Tab".into(), false));
        assert_eq!(get("d/e/P", tabs, parts), ("Doc / Tab / Arm".into(), false));
        assert!(get("d/e/Q", tabs, parts).1, "the part is gone");
        assert!(
            !get("d/e/Q", tabs, None).1,
            "an unknown list proves nothing"
        );
        assert!(get("d/e/P", Some(&[]), None).1, "the tab is gone");
        assert!(!get("d/e/P", None, None).1);
        assert!(tracked("d/e/", &rec, Some(&[]), None, None).gone);
        assert!(!tracked("d/e/", &rec, None, None, None).gone);
    }

    #[test]
    fn stale_keys_flag_only_tabs_whose_microversion_moved() {
        let mut records = ExportRecords::default();
        records
            .items
            .insert("d/e1/".into(), record("e1", Some("a")));
        records
            .items
            .insert("d/e1/P".into(), record("e1", Some("a")));
        records
            .items
            .insert("d/e2/".into(), record("e2", Some("b")));
        records.items.insert("d/e3/".into(), record("e3", None));
        records
            .items
            .insert("d/gone/".into(), record("gone", Some("c")));
        records
            .items
            .insert("d/e4/".into(), record("e4", Some("x")));
        let current: HashMap<_, _> = [
            ("e1", Some("a2")),
            ("e2", Some("b")),
            ("e3", Some("z")),
            ("e4", None),
        ]
        .into_iter()
        .map(|(e, mv)| (("d".to_string(), e.to_string()), mv.map(String::from)))
        .collect();
        // e3 was saved without a microversion, so it is due for a new save.
        assert_eq!(
            stale_keys(&records, &current),
            vec!["d/e1/", "d/e1/P", "d/e3/"]
        );
    }

    #[test]
    fn failed_auto_saves_back_off_until_the_tab_changes() {
        let t0 = Instant::now();
        let min = |m: u64| t0 + Duration::from_secs(60 * m);
        let mut f = SaveFailures::default();
        assert!(f.due("k", Some("1"), t0));
        f.failed("k", Some("1".into()), false, t0);
        assert!(!f.due("k", Some("1"), min(1)));
        assert!(f.due("k", Some("1"), min(2)));
        f.failed("k", Some("1".into()), false, min(2));
        assert!(!f.due("k", Some("1"), min(5)), "the pause doubles");
        assert!(f.due("k", Some("1"), min(6)));
        for _ in 0..40 {
            f.failed("k", Some("1".into()), false, t0);
        }
        assert!(!f.due("k", Some("1"), min(59)));
        assert!(f.due("k", Some("1"), min(60)), "at most an hour");
        assert!(f.due("k", Some("2"), t0), "a changed tab is tried at once");
        f.failed("k", Some("2".into()), false, t0);
        assert!(f.due("k", Some("2"), min(2)), "and starts over");
        f.succeeded("k");
        assert!(f.due("k", Some("2"), t0));
    }

    #[test]
    fn a_target_that_is_gone_waits_for_the_tab_to_change() {
        let t0 = Instant::now();
        let mut f = SaveFailures::default();
        f.failed("k", Some("1".into()), true, t0);
        assert!(!f.due("k", Some("1"), t0 + Duration::from_secs(1_000_000)));
        assert!(f.due("k", Some("2"), t0));
    }

    #[test]
    fn error_text_keeps_the_reason_and_drops_markup() {
        assert_eq!(
            error_text(
                "elements",
                404,
                r#"{"message":"Not found.","code":0,"status":404,"moreInfoUrl":""}"#
            ),
            "elements 404: Not found."
        );
        assert_eq!(error_text("parts", 502, "<html>..</html>"), "parts 502");
        assert_eq!(error_text("parts", 500, r#"{"code":1}"#), "parts 500");
        assert_eq!(error_text("parts", 500, ""), "parts 500");
        assert_eq!(error_text("parts", 503, " busy\n"), "parts 503: busy");
    }

    #[test]
    fn check_id_rejects_path_tricks() {
        assert!(check_id("document", "0123abcdef").is_ok());
        assert!(check_id("document", "").is_err());
        assert!(check_id("document", "../x").is_err());
        assert!(check_id("document", "a/b").is_err());
    }

    #[test]
    fn serde_shapes_match_the_frontend() {
        let r: Refresh = serde_json::from_str("\"full\"").unwrap();
        assert_eq!(r, Refresh::Full);
        let d: Doc = serde_json::from_str(r#"{"id":"d","name":"n","thumbHref":null}"#).unwrap();
        assert_eq!(d.modified_at, None);
        let res = DocsResult {
            data: DocsCache {
                fetched_at: "t".into(),
                items: vec![],
            },
            from_cache: true,
            new_calls: 0,
            changed: None,
        };
        assert_eq!(
            serde_json::to_string(&res).unwrap(),
            r#"{"fetchedAt":"t","items":[],"fromCache":true,"newCalls":0}"#
        );
    }
}
