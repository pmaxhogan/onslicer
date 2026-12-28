//! Making projects and adding parts to them: the meshes and the link data are
//! written here, the `.3mf` by the project tool (tool.rs). Nothing is left
//! behind when the tool refuses.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;

use crate::files;
use crate::library::ObjectLayout;
use crate::link::{self, InOpen};
use crate::model::sanitize;
use crate::names::clean_link;
use crate::pinned::{self, Pinned, Snapshots};
use crate::settings::now_iso;
use crate::source::{sig16, Kind, Source};
use crate::tool::{
    changed, noted_cuts, outcome, say_what_can_wait, skipped, Answers, Chosen, Moved, Noted,
    Outcome, Plane, Skipped, Told, Tool, Unsure,
};

/// One write at a time, so that two sends cannot pick the same names.
static WRITING: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// Waits until nothing here writes to a project.
pub async fn idle() {
    let _ = WRITING.lock().await;
}

/// A mesh on its way into a project.
#[derive(Clone, Debug)]
pub struct NewPart {
    pub pinned: Pinned,
    /// The source's whole signature, also of the assembly it was picked from.
    pub sig: String,
    /// When its document was last changed, as Onshape said it.
    doc_modified_at: Option<String>,
}

impl NewPart {
    pub fn new(pinned: Pinned, snapshots: &Snapshots) -> Self {
        let doc = snapshots.get(&pinned.export.source.document_id);
        let doc_modified_at = doc.and_then(|s| s.modified_at.clone());
        let sig = pinned::current_signature(&pinned.export.source, snapshots)
            .unwrap_or_else(|| pinned.export.sig.clone());
        Self {
            pinned,
            sig,
            doc_modified_at,
        }
    }

    pub fn source(&self) -> &Source {
        &self.pinned.export.source
    }

    /// As many as the assembly had.
    fn copies(&self) -> usize {
        let seen = self.source().assembly.as_ref().map(|a| a.count_seen);
        seen.unwrap_or(1).max(1)
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    /// Of the project; only there if it was written.
    pub path: Option<PathBuf>,
    pub added: usize,
    /// Parts the project already has.
    pub present: Vec<String>,
    pub outcome: Outcome,
}

/// Unique for good: 5 bits per character, from the system's random source.
fn new_id(prefix: &str, len: usize) -> Result<String, String> {
    const LETTERS: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut random = vec![0; len];
    getrandom::fill(&mut random).map_err(|e| format!("no random numbers: {e}"))?;
    let id: String = random
        .iter()
        .map(|b| char::from(LETTERS[usize::from(b % 32)]))
        .collect();
    Ok(format!("{prefix}{id}"))
}

/// A name for a file or folder that Windows accepts too.
fn safe_name(name: &str) -> String {
    let name = sanitize(name);
    let name = name.trim_start_matches('.').trim_start();
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let numbered = |word: &str| {
        let rest = stem.get(..3).filter(|s| s.eq_ignore_ascii_case(word));
        rest.is_some() && stem.len() == 4 && stem.ends_with(|c: char| c.is_ascii_digit())
    };
    let reserved = ["con", "prn", "aux", "nul"]
        .iter()
        .any(|r| stem.eq_ignore_ascii_case(r));
    if name.is_empty() {
        "model".into()
    } else if reserved || numbered("com") || numbered("lpt") {
        format!("_{name}")
    } else {
        name.into()
    }
}

/// `name`, or `name 2`, `name 3`... until it is not `taken`.
fn free_name(name: &str, mut taken: impl FnMut(&str) -> bool) -> String {
    let mut free = name.to_string();
    let mut n = 2;
    while taken(&free) {
        free = format!("{name} {n}");
        n += 1;
    }
    free
}

/// The mesh file's name is also the part's name in the slicer, and stays the
/// same for good: the slicer finds the file again by it. `used` holds the
/// names of the project in lower case, and gets the new one.
fn mesh_name(source: &Source, used: &mut HashSet<String>) -> String {
    let name = match source.configuration_label.as_str() {
        "" => source.part_name.clone(),
        label => format!("{} - {label}", source.part_name),
    };
    let lower = |stem: &str| format!("{stem}.stl").to_lowercase();
    let stem = free_name(&safe_name(&name), |stem| used.contains(&lower(stem)));
    used.insert(lower(&stem));
    format!("{stem}.stl")
}

/// The mesh with a header that says which link and revision it is, so that a
/// file beside a project can be recognized. 80 bytes.
fn stamped(mut mesh: Vec<u8>, link: &str, sig: &str, cad: &str) -> Vec<u8> {
    let cad = cad.get(..16).unwrap_or(cad);
    let text = format!("onslicer/1 l={link} s={} h={cad}", sig16(sig));
    if let Some(header) = mesh.get_mut(..80) {
        header.fill(b' ');
        for (to, from) in header.iter_mut().zip(text.bytes()) {
            *to = from;
        }
    }
    mesh
}

/// The revision in the header of a mesh that is `link`'s, see `stamped`.
fn revision_of<'a>(mesh: &'a [u8], link: &str) -> Option<&'a str> {
    let header = std::str::from_utf8(mesh.get(..80)?).ok()?;
    let rest = header.strip_prefix(&format!("onslicer/1 l={link} s="))?;
    let sig = rest.split(' ').next()?;
    let hex = sig.len() == 16 && sig.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then_some(sig)
}

/// What this app knows about the mesh a link has now; the project tool adds
/// the rest (`fp`, `cad_center`, ...).
fn applied(part: &NewPart) -> Value {
    let export = &part.pinned.export;
    json!({
        "sig": part.sig,
        "sig16": sig16(&part.sig),
        "mid": export.mid,
        "route_id": export.route.id,
        "exported_at": export.exported_at,
        "doc_modified_at": part.doc_modified_at,
    })
}

fn new_link(id: &str, mesh_file: &str, part: &NewPart, now: &str) -> Value {
    let export = &part.pinned.export;
    json!({
        "id": id,
        "source": export.source,
        "route": export.route,
        "request_key": export.request_key,
        "mesh_file": mesh_file,
        "placement": "free",
        "applied": applied(part),
        "bind": { "guids": [], "object_names": [], "pieces": [] },
        "relink": null,
        "review": null,
        "detached": false,
        "history": [
            { "at": now, "event": "created", "part_id": export.source.part_id },
        ],
    })
}

fn sign(data: &mut Value, now: &str) {
    data["written_at"] = json!(now);
    data["written_by"] = json!(format!(
        "onslicer {} ({})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    ));
}

/// Writes the meshes of `parts` to `folder` and adds their links to `data`.
/// The names of the files, also of those before an error, go to `files`.
async fn place(
    folder: &Path,
    parts: &[&NewPart],
    used: &mut HashSet<String>,
    data: &mut Value,
    files: &mut Vec<(PathBuf, usize)>,
) -> Result<(), String> {
    let now = now_iso();
    let links = data["links"]
        .as_array_mut()
        .ok_or("its Onshape links are not readable")?;
    for part in parts {
        let id = new_id("l_", 10)?;
        let name = mesh_name(part.source(), used);
        let from = &part.pinned.file;
        let mesh = tokio::fs::read(from)
            .await
            .map_err(|e| format!("cannot read {}: {e}", from.display()))?;
        let mesh = stamped(mesh, &id, &part.sig, &part.pinned.export.fp.cad);
        let to = folder.join(&name);
        files.push((to.clone(), part.copies()));
        files::write(&to, mesh).await?;
        links.push(new_link(&id, &name, part, &now));
    }
    sign(data, &now);
    Ok(())
}

/// `one_object`: the name of the object that all files become parts of. The
/// tool then takes no copies, they would be of the whole object.
fn mesh_args(option: &str, files: &[(PathBuf, usize)], one_object: Option<&str>) -> Vec<OsString> {
    let mut args = vec![];
    for (file, copies) in files {
        args.push(option.into());
        let mut mesh = file.clone().into_os_string();
        if one_object.is_none() {
            // Always with the number: a folder may have a * in its name.
            mesh.push(format!("*{copies}"));
        }
        args.push(mesh);
    }
    if let Some(name) = one_object {
        args.extend(["--one-object".into(), name.into()]);
    }
    args
}

/// Parts of one studio keep their places in one object. Instances do not: each
/// is in the coordinates of its own studio, so they would sit in each other.
fn in_one_object(layout: ObjectLayout, parts: &[&NewPart]) -> bool {
    layout == ObjectLayout::OneObject
        && parts.len() > 1
        && parts.iter().all(|p| p.source().kind == Kind::Part)
}

fn distinct(parts: &[NewPart], mut have: HashSet<String>) -> (Vec<&NewPart>, Vec<String>) {
    let mut present = vec![];
    let new = parts
        .iter()
        .filter(|p| {
            let new = have.insert(p.pinned.export.request_key.clone());
            if !new {
                present.push(p.source().part_name.clone());
            }
            new
        })
        .collect();
    (new, present)
}

// ---------- new meshes for parts a project has ----------

/// The newest state of a linked part.
#[derive(Clone, Debug)]
pub struct Change {
    pub link: String,
    pub part: NewPart,
}

/// Replaced meshes kept per link: the slicer side compares with them, and an
/// update can be taken back by hand.
const KEEP_OLD: usize = 3;
const MAX_HISTORY: usize = 20;

/// A file name and nothing else. It comes out of a project file, which may be
/// from anywhere, and gets written to.
fn plain_name(name: &str) -> Result<&str, String> {
    let odd = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    let stl = name.len() > 4 && name.to_ascii_lowercase().ends_with(".stl");
    if stl && !name.starts_with('.') && !name.contains(odd) {
        Ok(name)
    } else {
        Err(format!(
            "the project names a mesh file {name:?}, which cannot be used"
        ))
    }
}

/// The same for what becomes part of a file name.
fn plain_id(id: &str) -> Result<&str, String> {
    let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    plain.then_some(id).ok_or(format!("bad link id {id:?}"))
}

/// A mesh beside a project that was replaced or added, and what to do if the
/// project does not take it.
#[derive(Clone, Debug)]
pub struct Swap {
    pub link: String,
    pub file: PathBuf,
    /// The one before, if there was one.
    pub old: Option<PathBuf>,
    /// The link of the new one, with its mesh hash.
    pub entry: Value,
}

/// `entry` as `Unsaved` has it.
fn with_hash(entry: &Value, part: &NewPart) -> Value {
    let mut entry = entry.clone();
    entry["applied"]["fp"] = json!({ "cad": part.pinned.export.fp.cad });
    entry
}

impl Swap {
    async fn undo(&self) {
        let undone = match &self.old {
            Some(old) => match files::read_real(old).await {
                Ok(Some(bytes)) => files::write(&self.file, bytes).await,
                Ok(None) => Err(format!("{} is gone", old.display())),
                Err(e) => Err(e),
            },
            None => tokio::fs::remove_file(&self.file)
                .await
                .map_err(|e| e.to_string()),
        };
        if let Err(e) = undone {
            eprintln!("cannot put {} back: {e}", self.file.display());
        }
    }
}

pub async fn undo(swaps: &[Swap]) {
    for swap in swaps {
        swap.undo().await;
    }
}

/// Where our own files beside a project go.
fn own_dir(folder: &Path) -> Result<PathBuf, String> {
    files::real_dir(folder, ".onslicer")
}

/// Puts the new mesh beside the project, under the name the old one had.
async fn swap(
    folder: &Path,
    entry: &Value,
    change: &Change,
    saved: Option<&String>,
) -> Result<Swap, String> {
    let name = plain_name(entry["mesh_file"].as_str().unwrap_or_default())?;
    let id = plain_id(&change.link)?;
    let file = folder.join(name);
    let export = &change.part.pinned.export;
    let from = &change.part.pinned.file;
    let mesh = tokio::fs::read(from)
        .await
        .map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    let mut old = None;
    if let Some(bytes) = files::read_real(&file).await? {
        let prev = files::real_dir(&own_dir(folder)?, "prev")?;
        let is_kept = |f: &PathBuf| f.is_file() && !f.is_symlink();
        let sig = entry["applied"]["sig"].as_str().map(sig16);
        let own = revision_of(&bytes, id).map(String::from).or(sig.clone());
        let copy = |sig: &str| prev.join(format!("{id}.{sig}.stl"));
        let beside = copy(own.as_deref().unwrap_or("unknown"));
        if own.is_none() || !is_kept(&beside) {
            files::write(&beside, bytes).await?;
        }
        // The project can have another one than its folder: when it was closed
        // without saving, or after an undo.
        let has = sig.as_deref().map(copy).filter(is_kept);
        let kept = has.unwrap_or(beside);
        let saved = saved.map(|sig| format!("{id}.{sig}.stl"));
        drop_oldest(&kept, id, saved).await;
        old = Some(kept);
    }
    files::write(&file, stamped(mesh, id, &change.part.sig, &export.fp.cad)).await?;
    Ok(Swap {
        link: change.link.clone(),
        file,
        old,
        entry: Value::Null,
    })
}

/// Keeps the newest replaced meshes of a link, always the `current` one and
/// that of the project file, which can be older than what is open.
async fn drop_oldest(current: &Path, id: &str, saved: Option<String>) {
    let Some(entries) = current.parent().and_then(|d| std::fs::read_dir(d).ok()) else {
        return;
    };
    let mut old: Vec<_> = entries
        .flatten()
        .filter(|e| e.path() != current)
        .filter(|e| saved.as_deref().is_none_or(|s| e.file_name() != s))
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&format!("{id}."))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old.sort();
    let extra = (old.len() + 1).saturating_sub(KEEP_OLD);
    for (_, path) in &old[..extra] {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Makes `entry` the link of the new mesh. `src_entry` and `cad_center` stay:
/// the slicer side finds the old mesh by them, and then replaces them. `fp`
/// must never be that of another mesh than `sig`, so it is empty until then.
fn change_entry(entry: &mut Value, change: &Change, now: &str) {
    let export = &change.part.pinned.export;
    let mut event = json!({
        "at": now,
        "event": "updated",
        "from": entry["applied"]["sig16"],
        "to": sig16(&change.part.sig),
    });
    if entry["source"]["part_id"] != export.source.part_id.as_str() {
        event["from_part_id"] = entry["source"]["part_id"].take();
        event["to_part_id"] = json!(export.source.part_id);
        entry["source"]["part_id"] = json!(export.source.part_id);
        entry["request_key"] = json!(export.request_key);
    }
    entry["route"] = json!(export.route);
    if !entry["applied"].is_object() {
        entry["applied"] = json!({});
    }
    if let (Some(to), Value::Object(new)) =
        (entry["applied"].as_object_mut(), applied(&change.part))
    {
        // Written by whoever swaps the mesh, unless given.
        to.remove("applied_at");
        to.remove("by");
        to.insert("fp".into(), Value::Null);
        to.extend(new);
    }
    if !entry["history"].is_array() {
        entry["history"] = json!([]);
    }
    if let Some(history) = entry["history"].as_array_mut() {
        history.push(event);
        let extra = history.len().saturating_sub(MAX_HISTORY);
        history.drain(..extra);
    }
}

/// By link: the revision, as `sig16`.
fn revisions(data: &Value) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for link in data["links"].as_array().into_iter().flatten() {
        if let (Some(id), Some(sig)) = (link["id"].as_str(), link["applied"]["sig"].as_str()) {
            all.insert(id.into(), sig16(sig));
        }
    }
    all
}

/// The parts of `changes` as the project has them now, those that it keeps a mesh for.
fn as_kept(data: &Value, changes: &[Change]) -> Vec<Shown> {
    let links = data["links"].as_array().into_iter().flatten();
    let ours = links.filter(|l| changes.iter().any(|c| l["id"] == c.link.as_str()));
    let kept = ours.filter(|l| l["applied"]["src_entry"].is_string());
    kept.filter_map(|l| {
        Some(Shown {
            link: l["id"].as_str()?.into(),
            sig: l["applied"]["sig"].as_str()?.into(),
            plane: None,
            lines: vec![],
        })
    })
    .collect()
}

/// Swaps the mesh files of `changes` and changes their links in `data`. All or
/// nothing; the ids that are not in the project any more are left out. `saved`:
/// the revisions in the project file.
async fn swap_all(
    project: &Path,
    changes: &[Change],
    data: &mut Value,
    saved: &BTreeMap<String, String>,
) -> Result<Vec<Swap>, String> {
    let folder = project.parent().ok_or("not a project file")?;
    let now = now_iso();
    let mut swaps = vec![];
    for change in changes {
        let links = data["links"].as_array_mut();
        let entry = links.and_then(|l| l.iter_mut().find(|l| l["id"] == change.link.as_str()));
        let Some(entry) = entry else { continue };
        match swap(folder, entry, change, saved.get(&change.link)).await {
            Ok(done) => swaps.push(done),
            Err(e) => {
                undo(&swaps).await;
                return Err(e);
            }
        }
        change_entry(entry, change, &now);
        if let Some(swap) = swaps.last_mut() {
            swap.entry = with_hash(entry, &change.part);
        }
    }
    // Not signed: when the user skips all of them, the tool must find nothing
    // new in `data`, or it writes the project and spends a backup on it.
    Ok(swaps)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Updated {
    pub updated: usize,
    /// Left as they were, as the user answered. A link of which only the cut was
    /// left counts in both.
    pub skipped: usize,
    /// Which those are and why, for when nobody was asked.
    #[serde(skip)]
    pub left: Vec<String>,
    pub outcome: Outcome,
    /// To give back with the answer, see `Answers::project_state`.
    pub project_state: Option<String>,
    /// About all that was written, also when the outcome is a question about
    /// the rest, and why some of the parts were refused.
    pub warnings: Vec<String>,
    /// Why some of the parts were refused; a question about others leaves them
    /// out of `warnings`.
    pub refused: Vec<String>,
    /// The parts that were refused, as the project has them, for a picture.
    pub refused_parts: Vec<Shown>,
    /// Where the cuts are that `warnings` are about, for a picture; without a plane when
    /// that cannot be shown.
    pub cuts: Vec<Shown>,
    /// Which parts are new and which are not, when it was stopped halfway. Only
    /// about this call.
    pub last_step: Option<String>,
}

/// A part to draw beside what is said about it: the mesh that the project keeps for
/// `link` at the revision `sig`, and nothing when it has another one by then.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    pub link: String,
    pub sig: String,
    pub plane: Option<Plane>,
    /// Those of `warnings` that are about this cut.
    pub lines: Vec<String>,
}

impl Updated {
    fn none(outcome: Outcome) -> Self {
        Self {
            updated: 0,
            skipped: 0,
            left: vec![],
            outcome,
            project_state: None,
            warnings: vec![],
            refused: vec![],
            refused_parts: vec![],
            cuts: vec![],
            last_step: None,
        }
    }
}

/// What a question is about: the project as it was saved, and the new versions
/// of its parts, one per line.
async fn project_state(project: &Path, changes: &[Change]) -> Option<String> {
    let meta = tokio::fs::metadata(project).await.ok()?;
    let saved = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let mut state = format!("{}-{}", saved.as_nanos(), meta.len());
    for change in changes {
        state += &format!("\n{}={}", change.link, sig16(&change.part.sig));
    }
    Some(state)
}

/// Whether the question of the state `asked` was about all that is there `now`.
/// It can be less: some parts were updated before the question.
fn was_asked(asked: Option<&str>, now: Option<&str>) -> bool {
    let (Some(asked), Some(now)) = (asked, now) else {
        return false;
    };
    let asked: Vec<_> = asked.lines().collect();
    now.lines().all(|line| asked.contains(&line))
}

/// How the tool is told which parts get the mesh of a link: by what `inspect`
/// finds now, since the app gives new guids to the pieces of a cut.
#[derive(Default, Debug, PartialEq)]
struct Target {
    /// `guid:<guid>`, or `part:<object>/<index>` for one without a guid, as an
    /// older app saves them.
    parts: Vec<String>,
    /// The project keeps no mesh for the link, so the tool gets the old one.
    /// Given in place of a kept one, it can stop the update.
    need_old: bool,
}

fn target(seen: &Value, link: &str) -> Target {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let links = list(&seen["links"]);
    let Some(entry) = links.iter().find(|l| l["id"] == link) else {
        return Target::default();
    };
    let objects = list(&seen["objects"]);
    let find = |at: &Value| {
        let object = objects.iter().find(|o| o["id"] == at["object_id"])?;
        let parts = object["parts"].as_array()?;
        let part = parts.iter().find(|p| p["index"] == at["part"])?;
        let name = match part["guid"].as_str() {
            Some(guid) if !guid.is_empty() => format!("guid:{guid}"),
            _ => format!("part:{}/{}", at["object_id"], at["part"]),
        };
        Some((name, part.clone()))
    };
    let whole: Vec<_> = list(&entry["parts"]).iter().filter_map(find).collect();
    let pieces: Vec<_> = list(&entry["pieces"]).iter().filter_map(find).collect();
    // A piece of a cut without a record is asked about only when it is named. One
    // that was split off without a record can stop the update, and the tool notes
    // it when it is left out: it is named only when there is nothing else.
    let recorded = |p: &Value| !p["source"]["cut_from"].is_null();
    let alone = whole.is_empty() && !pieces.iter().any(|(_, p)| recorded(p));
    let named = |p: &Value| alone || recorded(p) || p["source"]["split_from"].is_null();
    let pieces = pieces.iter().filter(|(_, p)| named(p));
    let mut parts: Vec<_> = whole.iter().chain(pieces).collect();
    // Only the name says that they belong to it: the tool asks about them.
    let undecided = list(&entry["undecided"]);
    let undecided: Vec<_> = undecided.iter().filter_map(find).collect();
    parts.extend(&undecided);
    let data = list(&seen["link_data"]["links"]);
    let kept = data.iter().filter(|l| l["id"] == link);
    let mut kept = kept.filter_map(|l| l["applied"]["src_entry"].as_str());
    Target {
        parts: parts.into_iter().map(|(name, _)| name.clone()).collect(),
        need_old: !kept.any(|entry| !entry.is_empty()),
    }
}

/// Puts the new meshes into a closed project. `answers`: to `Outcome::Moved`
/// and `Outcome::Unsure`.
pub async fn update(
    tool: &impl Tool,
    project: &Path,
    changes: &[Change],
    answers: &Answers,
) -> Result<Updated, String> {
    let _guard = WRITING.lock().await;
    let now = project_state(project, changes).await;
    if answers.decided() && !was_asked(answers.project_state.as_deref(), now.as_deref()) {
        return Ok(Updated::none(Outcome::Changed));
    }
    let all = changes;
    let left = |c: &&Change| answers.leave.contains(&c.link);
    let (left, changes): (Vec<_>, Vec<_>) = changes.iter().partition(left);
    let changes: Vec<Change> = changes.into_iter().cloned().collect();
    let mut done = if changes.is_empty() {
        Updated::none(Outcome::Done { warnings: vec![] })
    } else {
        update_by_move(tool, project, &changes, answers).await?
    };
    match done.outcome {
        Outcome::Done { .. } => done.skipped += left.len(),
        Outcome::Open | Outcome::Changed | Outcome::Failed { .. } if done.updated > 0 => {
            say_what_went_in(project, &changes, &mut done).await;
        }
        _ => {}
    }
    done.project_state = project_state(project, all).await;
    Ok(done)
}

/// For an update that was stopped halfway: by what the project has now, since
/// the last call can have written it, too.
async fn say_what_went_in(project: &Path, changes: &[Change], done: &mut Updated) {
    let Ok((data, _)) = read_links(project).await else {
        return;
    };
    let now = revisions(&data);
    let is_in = |c: &&Change| now.get(&c.link) == Some(&sig16(&c.part.sig));
    let (new, old): (Vec<_>, Vec<_>) = changes.iter().partition(is_in);
    let names = |of: &[&Change]| {
        let names = of.iter().map(|c| c.part.source().part_name.as_str());
        names.collect::<Vec<_>>().join(", ")
    };
    done.updated = new.len();
    let mut said = format!("In the last step, updated: {}.", names(&new));
    if !old.is_empty() {
        said += &format!(" Not updated: {}.", names(&old));
    }
    done.last_step = Some(said);
}

/// What came of several calls for one update.
#[derive(Default)]
struct Sum {
    updated: usize,
    skipped: usize,
    left: Vec<String>,
    refused: Vec<String>,
    refused_parts: Vec<Shown>,
    said: Vec<String>,
    cuts: Vec<Shown>,
    moved: Vec<Moved>,
    unsure: Vec<Unsure>,
}

impl Sum {
    /// Gives back what stops the whole update, if this does.
    fn add(&mut self, done: Updated) -> Option<Outcome> {
        self.updated += done.updated;
        self.skipped += done.skipped;
        self.cuts.extend(done.cuts);
        self.refused_parts.extend(done.refused_parts);
        // `end` puts the refusals to the others again, once.
        let other = |said: &String| !done.refused.contains(said);
        self.left.extend(done.left.into_iter().filter(other));
        match done.outcome {
            Outcome::Done { warnings } => {
                self.said.extend(warnings.into_iter().filter(other));
                self.refused.extend(done.refused);
            }
            Outcome::Refused { reasons } => {
                self.said.extend(done.warnings);
                self.refused.extend(reasons);
            }
            outcome => {
                // What was written before the question.
                self.said.extend(done.warnings);
                self.refused.extend(done.refused);
                match outcome {
                    Outcome::Moved { parts } => self.moved.extend(parts),
                    Outcome::Unsure { parts } => self.unsure.extend(parts),
                    outcome => return Some(outcome),
                }
            }
        }
        None
    }

    fn end(mut self, stopped: Option<Outcome>) -> Updated {
        // One question at a time: what is not answered yet is asked again.
        let outcome = if let Some(outcome) = stopped {
            outcome
        } else if !self.moved.is_empty() {
            Outcome::Moved { parts: self.moved }
        } else if !self.unsure.is_empty() {
            say_what_can_wait(&mut self.unsure);
            Outcome::Unsure { parts: self.unsure }
        } else if self.updated + self.skipped == 0 {
            Outcome::Refused {
                reasons: self.refused.clone(),
            }
        } else {
            // With nothing new nobody looks at the warnings.
            if self.updated == 0 {
                self.left.extend(self.refused.iter().cloned());
            }
            self.said.extend(self.refused.iter().cloned());
            Outcome::Done {
                warnings: self.said.clone(),
            }
        };
        Updated {
            updated: self.updated,
            skipped: self.skipped,
            left: self.left,
            warnings: self.said,
            refused: self.refused,
            refused_parts: self.refused_parts,
            cuts: self.cuts,
            ..Updated::none(outcome)
        }
    }
}

/// The tool takes one answer about moved parts for a whole call, so parts with
/// another answer get a call of their own.
async fn update_by_move(
    tool: &impl Tool,
    project: &Path,
    changes: &[Change],
    answers: &Answers,
) -> Result<Updated, String> {
    let said = |c: &Change| answers.moves.get(&c.link).or(answers.when_moved.as_ref());
    let with = |said: Option<&String>| Answers {
        when_moved: said.cloned(),
        ..answers.clone()
    };
    let follows = |c: &&Change| said(c).is_some_and(|s| s == "follow");
    // One that was not asked about did not move, so it can go with any of them.
    let Some(stay) = changes.iter().find(|c| said(c).is_some() && !follows(c)) else {
        let any = changes.iter().find_map(said);
        return update_all(tool, project, changes, &with(any)).await;
    };
    let (follow, rest): (Vec<_>, Vec<_>) = changes.iter().cloned().partition(|c| follows(&c));
    if follow.is_empty() {
        return update_all(tool, project, &rest, &with(said(stay))).await;
    }
    let mut sum = Sum::default();
    // Always in this order, so the same answers always make the same project.
    for part in [follow, rest] {
        let answers = with(part.iter().find_map(said));
        let done = update_all(tool, project, &part, &answers).await;
        // Also after an error it is told what was written before that.
        let done = done.unwrap_or_else(|error| Updated::none(Outcome::Failed { error }));
        if let Some(stopped) = sum.add(done) {
            return Ok(sum.end(Some(stopped)));
        }
    }
    Ok(sum.end(None))
}

async fn update_all(
    tool: &impl Tool,
    project: &Path,
    changes: &[Change],
    answers: &Answers,
) -> Result<Updated, String> {
    let mut all = update_again(tool, project, changes, answers).await?;
    let mut changes = changes.to_vec();
    let mut sum = Sum::default();
    // Without a user the moved parts wait, but do not hold up the others.
    if let (Outcome::Moved { parts }, true) = (&all.outcome, answers.alone()) {
        let waits = |c: &Change| parts.iter().any(|p| p.link == c.link);
        let (moved, rest): (Vec<_>, Vec<_>) = changes.iter().cloned().partition(waits);
        if moved.is_empty() || rest.is_empty() {
            return Ok(all);
        }
        let of = |c: &Change| parts.iter().find(|p| p.link == c.link);
        let names = moved.iter().filter_map(of);
        sum.left = names
            .map(|p| format!("{}: it may have moved in Onshape", p.mesh_file))
            .collect();
        sum.skipped = moved.len();
        all = update_again(tool, project, &rest, answers).await?;
        changes = rest;
    }
    if changes.len() < 2 || !matches!(all.outcome, Outcome::Refused { .. }) {
        let stopped = sum.add(all);
        return Ok(sum.end(stopped));
    }
    // One part that cannot be updated does not hold up the others.
    for change in &changes {
        let one = std::slice::from_ref(change);
        // Also after an error it is told what was written before that.
        let done = update_again(tool, project, one, answers).await;
        let done = done.unwrap_or_else(|error| Updated::none(Outcome::Failed { error }));
        if let Some(stopped) = sum.add(done) {
            return Ok(sum.end(Some(stopped)));
        }
    }
    Ok(sum.end(None))
}

/// A second time if somebody saved the project in between.
async fn update_again(
    tool: &impl Tool,
    project: &Path,
    changes: &[Change],
    answers: &Answers,
) -> Result<Updated, String> {
    let done = update_once(tool, project, changes, answers).await?;
    if done.outcome != Outcome::Changed || answers.decided() {
        return Ok(done);
    }
    update_once(tool, project, changes, answers).await
}

fn part_arg(part: &str, file: &Path) -> OsString {
    let mut arg = OsString::from(format!("{part}="));
    arg.push(file);
    arg
}

async fn update_once(
    tool: &impl Tool,
    project: &Path,
    changes: &[Change],
    answers: &Answers,
) -> Result<Updated, String> {
    let folder = project.parent().ok_or("not a project file")?;
    let before = project_state(project, &[]).await;
    let (code, seen) = tool.run(vec!["inspect".into(), project.into()]).await?;
    if code != 0 && code != 6 {
        return Ok(Updated::none(outcome(code, &seen)));
    }
    // Before any mesh is replaced: another window can have a newer one, that it
    // did not save, and only knows it by the file beside the project.
    if seen["open"]["open"] == true {
        return Ok(Updated::none(Outcome::Open));
    }
    let (here, away): (Vec<_>, Vec<_>) = changes
        .iter()
        .cloned()
        .partition(|c| !target(&seen, &c.link).parts.is_empty());
    let away: Vec<_> = away
        .iter()
        .map(|c| {
            let name = &c.part.source().part_name;
            format!("{name}: the project has no part of it any more")
        })
        .collect();
    if here.is_empty() {
        return Ok(Updated::none(Outcome::Refused { reasons: away }));
    }
    let (mut data, _) = read_links(project).await?;
    let saved = revisions(&data);
    let now = as_kept(&data, &here);
    let link_data = own_dir(folder)?.join(format!("{}.json", new_id("link-", 6)?));
    let swaps = swap_all(project, &here, &mut data, &saved).await?;
    if swaps.is_empty() {
        return Err("nothing to update".into());
    }
    let mut cuts = vec![];
    let run = async {
        json_file(&link_data, &data).await?;
        let mut args: Vec<OsString> = vec![
            "update".into(),
            project.into(),
            "--link-data".into(),
            link_data.clone().into(),
        ];
        for swap in &swaps {
            let to = target(&seen, &swap.link);
            for part in &to.parts {
                args.extend(["--part".into(), part_arg(part, &swap.file)]);
                if let Some(old) = swap.old.as_ref().filter(|_| to.need_old) {
                    args.extend(["--old-part".into(), part_arg(part, old)]);
                }
            }
        }
        for (flag, answer) in [
            ("--when-moved", &answers.when_moved),
            ("--when-unsure", &answers.when_unsure),
        ] {
            if let Some(answer) = answer {
                args.extend([flag.into(), answer.into()]);
            }
        }
        // For a part that is not in this call it would be an error.
        let here = |link: &str| swaps.iter().any(|swap| swap.link == link);
        for Chosen { link, n } in answers.readings.iter().filter(|r| here(&r.link)) {
            args.extend(["--reading".into(), format!("{link}={n}").into()]);
        }
        for (link, id) in answers.same_part.iter().filter(|(link, _)| here(link)) {
            args.extend(["--same-part".into(), format!("{link}=yes:{id}").into()]);
        }
        for Told { link, id } in answers.same_name.iter().filter(|t| here(&t.link)) {
            args.extend(["--same-name".into(), format!("{link}=yes:{id}").into()]);
        }
        let (code, answer) = tool.run(args).await?;
        cuts = noted_cuts(&answer);
        Ok::<_, String>((outcome(code, &answer), skipped(&answer), changed(&answer)))
    }
    .await;
    let _ = tokio::fs::remove_file(&link_data).await;
    let (mut left, mut partly, mut kept_yes) = (vec![], 0, vec![]);
    let (kept, back): (Vec<_>, Vec<_>) = match &run {
        // The tool kept the link entries of those, so the old meshes stay too.
        Ok((Outcome::Done { .. }, skipped, changed)) => {
            left.extend(skipped.iter().map(|s| s.why.clone()));
            let yes = |s: &&Skipped| answers.same_name.iter().any(|t| t.link == s.link);
            let files = skipped.iter().filter(yes).map(|s| &s.mesh_file);
            kept_yes.extend(files.map(|file| {
                format!(
                    "{file}: your \"Yes\" is kept, but no part from this file was changed, \
                     because its cut was left as it is. The next update comes back to this file."
                )
            }));
            let is_left = |swap: &Swap| skipped.iter().any(|s| s.link == swap.link);
            let has_new = |swap: &&Swap| {
                let name = swap.file.file_name().unwrap_or_default().to_string_lossy();
                is_left(swap) && changed.iter().any(|c| *c == name)
            };
            partly = swaps.iter().filter(has_new).count();
            swaps.into_iter().partition(|swap| !is_left(swap))
        }
        // It can have written the project before it was stopped.
        Err(_) => match read_links(project).await {
            Ok((now, _)) => swaps.into_iter().partition(|swap| {
                let links = now["links"].as_array().into_iter().flatten();
                let mut entry = links.filter(|l| l["id"] == swap.link.as_str());
                entry.any(|l| l["applied"]["sig"] == swap.entry["applied"]["sig"])
            }),
            // Nobody knows. A new mesh too many does no harm.
            Err(_) => (swaps, vec![]),
        },
        Ok(_) => (vec![], swaps),
    };
    undo(&back).await;
    let (mut outcome, ..) = run?;
    // The answer would count for the project as it is now.
    let asks = matches!(outcome, Outcome::Moved { .. } | Outcome::Unsure { .. });
    if asks && project_state(project, &[]).await != before {
        outcome = Outcome::Changed;
    }
    let mut said = vec![];
    if let Outcome::Done { warnings } = &mut outcome {
        warnings.extend(kept_yes);
        warnings.extend(away);
        said.clone_from(warnings);
    } else {
        cuts.clear();
    }
    let shown = |Noted { link, plane, lines }: Noted| {
        let swap = kept.iter().find(|swap| swap.link == link)?;
        Some(Shown {
            sig: swap.entry["applied"]["sig"].as_str()?.into(),
            link,
            plane,
            lines,
        })
    };
    Ok(Updated {
        updated: kept.len() + partly,
        skipped: match outcome {
            Outcome::Done { .. } => back.len(),
            _ => 0,
        },
        left,
        warnings: said,
        cuts: cuts.into_iter().filter_map(shown).collect(),
        refused_parts: match outcome {
            Outcome::Refused { .. } => now,
            _ => vec![],
        },
        ..Updated::none(outcome)
    })
}

// ---------- a project that is open in the program around the page ----------

/// New meshes that wait for that program to take them.
pub struct Staged {
    pub swaps: Vec<Swap>,
    /// The new link entries, in the order of `swaps`.
    pub links: Vec<Value>,
}

fn entries(data: &Value, swaps: &[Swap]) -> Vec<Value> {
    let links = data["links"].as_array();
    let find = |s: &Swap| links?.iter().find(|l| l["id"] == s.link.as_str()).cloned();
    swaps.iter().filter_map(find).collect()
}

pub async fn stage_update(
    project: &Path,
    changes: &[Change],
    open: &InOpen,
) -> Result<Staged, String> {
    let _guard = WRITING.lock().await;
    let (mut data, _) = read_links(project).await?;
    let saved = revisions(&data);
    link::put_open_data(&mut data, open);
    let swaps = swap_all(project, changes, &mut data, &saved).await?;
    let links = entries(&data, &swaps);
    Ok(Staged { swaps, links })
}

/// What `add` does, for a project that is open.
pub struct StagedParts {
    pub staged: Staged,
    pub copies: Vec<usize>,
    /// The name of the object that all parts become one of.
    pub one_object: Option<String>,
    pub present: Vec<String>,
}

pub async fn stage_add(
    tool: &impl Tool,
    project: &Path,
    parts: &[NewPart],
    layout: ObjectLayout,
    open: &InOpen,
) -> Result<StagedParts, String> {
    let _guard = WRITING.lock().await;
    let folder = project.parent().ok_or("not a project file")?;
    let (mut data, mut used) = read_links(project).await?;
    match open {
        // Its file says which parts were deleted.
        InOpen::Taken(_) => drop_deleted(tool, project, &mut data, parts).await?,
        InOpen::Told(..) => {}
    }
    link::put_open_data(&mut data, open);
    if let (InOpen::Told(_, without_part), Some(links)) = (open, data["links"].as_array_mut()) {
        let deleted = |l: &Value| l["id"].as_str().is_some_and(|id| without_part.contains(id));
        links.retain(|l| !(is_of(l, parts) && deleted(l)));
    }
    let have = request_keys(&data);
    let (parts, present) = distinct(parts, have);
    used.extend(names_in(folder));
    let before = data["links"].as_array().map_or(0, Vec::len);
    let mut files = vec![];
    let placed = place(folder, &parts, &mut used, &mut data, &mut files).await;
    if let Err(e) = placed {
        for (file, _) in &files {
            let _ = tokio::fs::remove_file(file).await;
        }
        return Err(e);
    }
    let links = data["links"].as_array().map_or(&[][..], |l| &l[before..]);
    let swaps = files.iter().zip(links).zip(&parts);
    let swaps = swaps.map(|(((file, _), link), part)| Swap {
        link: link["id"].as_str().unwrap_or_default().into(),
        file: file.clone(),
        old: None,
        entry: with_hash(link, part),
    });
    let one = in_one_object(layout, &parts);
    Ok(StagedParts {
        staged: Staged {
            swaps: swaps.collect(),
            links: links.to_vec(),
        },
        copies: files.iter().map(|(_, n)| *n).collect(),
        one_object: one.then(|| parts[0].source().element_name.clone()),
        present,
    })
}

fn request_keys(data: &Value) -> HashSet<String> {
    let links = data["links"].as_array().into_iter().flatten();
    links
        .filter_map(|l| Some(l["request_key"].as_str()?.to_string()))
        .collect()
}

fn link_ids(data: &Value) -> HashSet<String> {
    let links = data["links"].as_array().into_iter().flatten();
    links
        .filter_map(|l| Some(l["id"].as_str()?.to_string()))
        .collect()
}

/// Whether `link` is of one of `parts`.
fn is_of(link: &Value, parts: &[NewPart]) -> bool {
    let key = link["request_key"].as_str();
    parts
        .iter()
        .any(|p| key == Some(p.pinned.export.request_key.as_str()))
}

/// The slicer keeps the link of a part that the user deleted. It must not be
/// in the way of adding that part again.
async fn drop_deleted(
    tool: &impl Tool,
    project: &Path,
    data: &mut Value,
    parts: &[NewPart],
) -> Result<(), String> {
    let again = |l: &Value| is_of(l, parts);
    let Some(links) = data["links"].as_array_mut() else {
        return Ok(());
    };
    if !links.iter().any(again) {
        return Ok(());
    }
    let (_, seen) = tool.run(vec!["inspect".into(), project.into()]).await?;
    let seen = seen["links"].as_array().cloned().unwrap_or_default();
    let deleted = |l: &Value| {
        let state = seen.iter().find(|s| s["id"] == l["id"]);
        state.is_some_and(|s| s["state"] == "no-part")
    };
    links.retain(|l| !(again(l) && deleted(l)));
    Ok(())
}

/// Also other files of the owner must not be written over.
fn names_in(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect()
}

async fn json_file(path: &Path, data: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    files::write(path, bytes).await
}

/// Makes `<library>/<name>/<name>.3mf` with the settings of `template`.
pub async fn create(
    tool: &impl Tool,
    library: &Path,
    name: &str,
    template: &Path,
    parts: &[NewPart],
    layout: ObjectLayout,
) -> Result<Written, String> {
    let _guard = WRITING.lock().await;
    let (parts, present) = distinct(parts, HashSet::new());
    if parts.is_empty() {
        return Err("no parts to send".into());
    }
    let name = free_name(&safe_name(name), |n| library.join(n).exists());
    // Complete or not there at all: made under a hidden name, then renamed.
    let staging = library.join(format!(".{}", new_id("new-", 10)?));
    let made = make(tool, &staging, &name, template, &parts, layout).await;
    let written = matches!(made, Ok(Outcome::Done { .. }));
    let folder = library.join(&name);
    let moved = match written {
        true => files::rename_dir(&staging, &folder).await,
        false => Ok(()),
    };
    if !written || moved.is_err() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
    }
    moved?;
    Ok(Written {
        path: written.then(|| folder.join(format!("{name}.3mf"))),
        added: if written { parts.len() } else { 0 },
        present,
        outcome: made?,
    })
}

async fn make(
    tool: &impl Tool,
    folder: &Path,
    name: &str,
    template: &Path,
    parts: &[&NewPart],
    layout: ObjectLayout,
) -> Result<Outcome, String> {
    let mut data = json!({
        "schema": link::SCHEMA,
        "project_id": new_id("p_", 16)?,
        "name": name,
        "created_at": now_iso(),
        "copied_from": null,
        "origin": { "kind": "own" },
        "scope": null,
        "links": [],
    });
    let mut files = vec![];
    place(folder, parts, &mut HashSet::new(), &mut data, &mut files).await?;
    let link_data = own_dir(folder)?.join("link.json");
    json_file(&link_data, &data).await?;
    let mut args: Vec<OsString> = vec![
        "create".into(),
        folder.join(format!("{name}.3mf")).into(),
        "--template".into(),
        template.into(),
        "--link-data".into(),
        link_data.clone().into(),
    ];
    let one = in_one_object(layout, parts).then_some(name);
    args.extend(mesh_args("--mesh", &files, one));
    let (code, answer) = tool.run(args).await?;
    let _ = tokio::fs::remove_file(&link_data).await;
    Ok(outcome(code, &answer))
}

/// Adds the parts that `project` does not have yet.
pub async fn add(
    tool: &impl Tool,
    project: &Path,
    parts: &[NewPart],
    layout: ObjectLayout,
) -> Result<Written, String> {
    let _guard = WRITING.lock().await;
    let mut done = add_once(tool, project, parts, layout).await?;
    if done.outcome == Outcome::Changed {
        done = add_once(tool, project, parts, layout).await?;
    }
    Ok(done)
}

/// The link data of a project, and the mesh names it uses, in lower case.
pub async fn read_links(project: &Path) -> Result<(Value, HashSet<String>), String> {
    let file = project.to_path_buf();
    let mut data = tauri::async_runtime::spawn_blocking(move || link::read_data(&file))
        .await
        .map_err(|e| format!("reading the project failed: {e}"))??
        .ok_or("this project has no Onshape links")?;
    link::parse(&data)?;
    let links = data["links"].as_array_mut().into_iter().flatten();
    links.for_each(clean_link);
    let names = data["links"].as_array().into_iter().flatten();
    let used = names
        .filter_map(|l| l["mesh_file"].as_str())
        .map(str::to_lowercase)
        .collect();
    Ok((data, used))
}

async fn add_once(
    tool: &impl Tool,
    project: &Path,
    parts: &[NewPart],
    layout: ObjectLayout,
) -> Result<Written, String> {
    let folder = project.parent().ok_or("not a project file")?;
    let (mut data, mut used) = read_links(project).await?;
    drop_deleted(tool, project, &mut data, parts).await?;
    let (parts, present) = distinct(parts, request_keys(&data));
    if parts.is_empty() {
        return Ok(Written {
            path: Some(project.into()),
            added: 0,
            present,
            outcome: Outcome::Done { warnings: vec![] },
        });
    }
    used.extend(names_in(folder));
    let mut files = vec![];
    let before = link_ids(&data);
    let link_data = own_dir(folder)?.join(format!("{}.json", new_id("link-", 6)?));
    let run = async {
        place(folder, &parts, &mut used, &mut data, &mut files).await?;
        json_file(&link_data, &data).await?;
        let mut args: Vec<OsString> = vec![
            "update".into(),
            project.into(),
            "--link-data".into(),
            link_data.clone().into(),
        ];
        let name = parts[0].source().element_name.as_str();
        let one = in_one_object(layout, &parts).then_some(name);
        args.extend(mesh_args("--add", &files, one));
        let (code, answer) = tool.run(args).await?;
        Ok::<_, String>(outcome(code, &answer))
    }
    .await;
    let _ = tokio::fs::remove_file(&link_data).await;
    let written = matches!(run, Ok(Outcome::Done { .. }));
    // It can have written the project before it was stopped.
    let landed = run.is_err()
        && match read_links(project).await {
            // By id: a part that was deleted and sent again has its old link.
            Ok((now, _)) => {
                let (now, sent) = (link_ids(&now), &link_ids(&data) - &before);
                sent.len() == parts.len() && sent.is_subset(&now)
            }
            // Nobody knows. A mesh too many does no harm.
            Err(_) => true,
        };
    if !written && !landed {
        for (file, _) in &files {
            let _ = tokio::fs::remove_file(file).await;
        }
    }
    Ok(Written {
        path: Some(project.into()),
        added: if written { parts.len() } else { 0 },
        present,
        outcome: run?,
    })
}

#[cfg(test)]
pub mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::files::tests::TempDir;
    use crate::link::tests::write_zip;
    use crate::link::{read_data, LinkedProject, LINK_ENTRY};
    use crate::pinned::tests::{sources, state, Fake};
    use crate::source::InAssembly;

    /// Not codes of the tool: `run` fails before or after it wrote the project.
    const STOPPED_BEFORE: i32 = -1;
    const STOPPED_AFTER: i32 = -2;
    /// The same, and nobody can read the project then: it is `away`.
    const STOPPED_AND_AWAY: i32 = -3;

    fn away(project: &Path) -> PathBuf {
        project.with_extension("away")
    }

    /// Stands in for the project tool: writes a file with the link data it was
    /// given and answers with the next of `answers` (0 when there is none).
    #[derive(Default)]
    pub struct FakeTool {
        pub calls: Mutex<Vec<Vec<String>>>,
        pub answers: Mutex<Vec<(i32, Value)>>,
        /// Mesh files whose parts the user deleted.
        pub deleted: Vec<String>,
        /// Mesh files of which only the name is left.
        pub undecided: Vec<String>,
        /// The slicer has the project open.
        pub open: bool,
        /// What `inspect` says of the parts that stayed old, for each link.
        pub left: Vec<Value>,
    }

    impl FakeTool {
        pub fn answering(answers: Vec<(i32, Value)>) -> Self {
            Self {
                answers: Mutex::new(answers),
                ..Self::default()
            }
        }
    }

    impl Tool for FakeTool {
        async fn run(&self, args: Vec<OsString>) -> Result<(i32, Value), String> {
            let args: Vec<String> = args.into_iter().map(|a| a.into_string().unwrap()).collect();
            self.calls.lock().unwrap().push(args.clone());
            if args[0] == "inspect" {
                let mut seen = seen(Path::new(&args[1]), &self.deleted);
                seen["open"] = json!({ "open": self.open, "pids": [] });
                for (i, left) in self.left.iter().enumerate() {
                    seen["links"][i]["left"] = left.clone();
                }
                for link in seen["links"].as_array_mut().unwrap() {
                    let file = link["mesh_file"].as_str().unwrap().to_string();
                    if self.undecided.contains(&file) {
                        link["undecided"] = link["parts"].take();
                        link["parts"] = json!([]);
                        link["state"] = json!("undecided");
                    }
                }
                return Ok((0, seen));
            }
            let mut answers = self.answers.lock().unwrap();
            let answer = match answers.is_empty() {
                true => (0, json!({ "findings": [] })),
                false => answers.remove(0),
            };
            if matches!(answer.0, 0 | 6 | STOPPED_AFTER | STOPPED_AND_AWAY) {
                let at = args.iter().position(|a| a == "--link-data").unwrap();
                let data = std::fs::read(&args[at + 1]).unwrap();
                for pair in args
                    .windows(2)
                    .filter(|p| p[0] == "--mesh" || p[0] == "--add")
                {
                    let file = pair[1].rsplit_once('*').map_or(pair[1].as_str(), |p| p.0);
                    assert!(Path::new(file).is_file(), "{file}");
                }
                let data = with_old_entries(Path::new(&args[1]), data, &answer.1["old_entries"]);
                write_zip(Path::new(&args[1]), &[(LINK_ENTRY, &data)]);
            }
            if answer.1["away"] == true {
                std::fs::rename(&args[1], away(Path::new(&args[1]))).unwrap();
            }
            if answer.1["saved_by_others"] == true {
                let data = std::fs::read(&args[1]).unwrap();
                std::fs::write(&args[1], data).unwrap();
            }
            if answer.0 == STOPPED_AND_AWAY {
                std::fs::rename(&args[1], away(Path::new(&args[1]))).unwrap();
            }
            if matches!(answer.0, STOPPED_BEFORE | STOPPED_AFTER | STOPPED_AND_AWAY) {
                return Err("stopped".into());
            }
            Ok(answer)
        }
    }

    /// `data` with the entries that `project` has now for the links in `ids`: the
    /// tool puts them back when it wrote nothing of a link.
    fn with_old_entries(project: &Path, data: Vec<u8>, ids: &Value) -> Vec<u8> {
        let Some(ids) = ids.as_array() else {
            return data;
        };
        let old = read_data(project).unwrap().unwrap();
        let mut new: Value = serde_json::from_slice(&data).unwrap();
        for entry in new["links"].as_array_mut().unwrap() {
            if ids.contains(&entry["id"]) {
                let mut links = old["links"].as_array().unwrap().iter();
                *entry = links.find(|l| l["id"] == entry["id"]).unwrap().clone();
            }
        }
        new.to_string().into_bytes()
    }

    /// `inspect` of a project with one part per link, "g-" and the link's id.
    fn seen(project: &Path, deleted: &[String]) -> Value {
        let links = linked(project).links;
        let at = |i: usize| json!({ "object_id": i, "part": 0 });
        let link = |(i, l): (usize, &crate::link::Link)| match deleted.contains(&l.mesh_file) {
            true => {
                json!({ "id": l.id, "mesh_file": l.mesh_file, "state": "no-part", "parts": [], "pieces": [] })
            }
            false => {
                json!({ "id": l.id, "mesh_file": l.mesh_file, "state": "applied", "parts": [at(i)], "pieces": [] })
            }
        };
        let object = |(i, l): (usize, &crate::link::Link)| {
            let guid = format!("g-{}", l.id);
            json!({ "id": i, "parts": [{ "index": 0, "guid": guid, "source": {} }] })
        };
        let kept = |l: &crate::link::Link| json!({ "id": l.id, "applied": { "src_entry": "x" } });
        json!({
            "link_data": { "links": links.iter().map(kept).collect::<Vec<_>>() },
            "links": links.iter().enumerate().map(link).collect::<Vec<_>>(),
            "objects": links.iter().enumerate().map(object).collect::<Vec<_>>(),
        })
    }

    pub async fn parts(cache: &Path, sources: &[Source]) -> Vec<NewPart> {
        let fake = Fake::new();
        let snapshots = state(&fake, cache, "t").await;
        let exports = pinned::export_all(&fake, cache, sources, &snapshots).await;
        exports
            .into_iter()
            .map(|p| NewPart::new(p.unwrap(), &snapshots))
            .collect()
    }

    fn linked(project: &Path) -> LinkedProject {
        link::read(project).unwrap().unwrap()
    }

    fn listing(dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return vec![];
        };
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    const PER_PART: ObjectLayout = ObjectLayout::PerPart;

    #[test]
    fn names_work_on_windows_and_stay_unique() {
        assert_eq!(safe_name("a/b: c"), "a_b_ c");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("com1.x"), "_com1.x");
        assert_eq!(safe_name("comb"), "comb");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name("..."), "model");
        let mut used = HashSet::new();
        let mut s = sources("e1", &["JHD"]).remove(0);
        s.part_name = "Lid".into();
        assert_eq!(mesh_name(&s, &mut used), "Lid.stl");
        s.part_name = "lid".into();
        assert_eq!(mesh_name(&s, &mut used), "lid 2.stl");
        s.configuration_label = "wall 2 mm".into();
        assert_eq!(mesh_name(&s, &mut used), "lid - wall 2 mm.stl");
    }

    #[test]
    fn ids_have_the_agreed_form() {
        let id = new_id("l_", 10).unwrap();
        assert_eq!(id.len(), 12);
        assert_ne!(id, new_id("l_", 10).unwrap());
    }

    #[test]
    fn the_stamp_fills_the_header_and_leaves_the_mesh() {
        let mut mesh = vec![7; 200];
        mesh = stamped(mesh, "l_abcdefghij", "e:t1", &"a".repeat(32));
        assert_eq!(mesh.len(), 200);
        assert!(mesh[80..].iter().all(|b| *b == 7));
        let header = String::from_utf8(mesh[..80].to_vec()).unwrap();
        let s = sig16("e:t1");
        let expected = format!("onslicer/1 l=l_abcdefghij s={s} h={}", "a".repeat(16));
        assert_eq!(header.trim_end(), expected);
    }

    #[tokio::test]
    async fn a_new_project_has_its_folder_meshes_and_links() {
        let dir = TempDir::new();
        let library = dir.0.join("lib");
        let mut from = sources("e1", &["JHD", "JFD"]);
        from[1].kind = Kind::Instance;
        from[1].assembly = Some(InAssembly {
            document_id: "doc1".into(),
            wvm: "w".into(),
            wvm_id: "ws1".into(),
            element_id: "e2".into(),
            element_name: "asm".into(),
            instance_path: vec!["i1".into()],
            count_seen: 3,
        });
        let new = parts(&dir.0.join("cache"), &from).await;
        let tool = FakeTool::default();
        let template = dir.0.join("template.3mf");
        let made = create(&tool, &library, "my: box", &template, &new, PER_PART).await;
        let made = made.unwrap();
        let project = library.join("my_ box/my_ box.3mf");
        assert_eq!(made.path.as_ref(), Some(&project));
        assert_eq!(made.added, 2);
        assert_eq!(listing(&library), ["my_ box"]);
        let folder = project.parent().unwrap();
        assert_eq!(
            listing(folder),
            [".onslicer", "JFD.stl", "JHD.stl", "my_ box.3mf"]
        );
        assert!(listing(&folder.join(".onslicer")).is_empty());

        let p = linked(&project);
        assert_eq!(p.links.len(), 2);
        assert_eq!(p.links[0].sig.as_deref(), Some("e:t1"));
        assert_eq!(p.links[1].sig.as_deref(), Some("e:t1|a:t1"));
        let stamp = std::fs::read(folder.join("JFD.stl")).unwrap();
        let stamp = String::from_utf8_lossy(&stamp[..80]).into_owned();
        assert!(stamp.contains(&p.links[1].id) && stamp.contains(&sig16("e:t1|a:t1")));

        let calls = tool.calls.lock().unwrap();
        assert!(calls[0].contains(&template.to_string_lossy().into_owned()));
        assert!(calls[0].iter().any(|a| a.ends_with("JHD.stl*1")));
        assert!(calls[0].iter().any(|a| a.ends_with("JFD.stl*3")));
        assert!(!calls[0].iter().any(|a| a == "--one-object"));
    }

    #[tokio::test]
    async fn a_second_project_of_a_name_gets_a_number() {
        let dir = TempDir::new();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let (tool, lib) = (FakeTool::default(), dir.0.join("lib"));
        for expected in ["box", "box 2"] {
            let layout = ObjectLayout::OneObject;
            let made = create(&tool, &lib, "box", &dir.0, &new, layout).await;
            let path = lib.join(expected).join(format!("{expected}.3mf"));
            assert_eq!(made.unwrap().path, Some(path));
        }
        let calls = tool.calls.lock().unwrap();
        assert!(calls[1].windows(2).any(|a| a == ["--one-object", "box 2"]));
        assert!(calls[1].iter().any(|a| a.ends_with("JHD.stl")));
    }

    #[tokio::test]
    async fn only_parts_of_one_studio_share_an_object() {
        let dir = TempDir::new();
        let new = parts(&dir.0, &sources("e1", &["JHD", "JFD"])).await;
        let one = |parts: &[&NewPart]| in_one_object(ObjectLayout::OneObject, parts);
        assert!(one(&[&new[0], &new[1]]));
        assert!(!one(&[&new[0]]));
        assert!(!in_one_object(PER_PART, &[&new[0], &new[1]]));
        let mut instance = new[1].clone();
        instance.pinned.export.source.kind = Kind::Instance;
        assert!(!one(&[&new[0], &instance]));
    }

    #[tokio::test]
    async fn a_refused_project_leaves_nothing() {
        let dir = TempDir::new();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
        let refused = json!({ "findings": [{ "level": "refuse", "text": "too big" }] });
        let tool = FakeTool::answering(vec![(3, refused)]);
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &dir.0, &new, PER_PART).await;
        let made = made.unwrap();
        assert_eq!((made.path, made.added), (None, 0));
        let reasons = vec!["too big".to_string()];
        assert_eq!(made.outcome, Outcome::Refused { reasons });
        assert!(listing(&lib).is_empty());
    }

    #[tokio::test]
    async fn parts_are_added_once_and_unknown_fields_stay() {
        let dir = TempDir::new();
        let cache = dir.0.join("cache");
        let both = parts(&cache, &sources("e1", &["JHD", "JFD"])).await;
        let tool = FakeTool::default();
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &dir.0, &both[..1], PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let folder = project.parent().unwrap().to_path_buf();
        let mut data = read_data(&project).unwrap().unwrap();
        data["links"][0]["of_a_later_version"] = json!(1);
        write_zip(&project, &[(LINK_ENTRY, data.to_string().as_bytes())]);
        // Something of the owner's that has the name the mesh would get.
        std::fs::write(folder.join("jfd.stl"), b"mine").unwrap();

        // The file changes under the first try.
        let changed = (1, json!({ "code": "project-changed" }));
        tool.answers.lock().unwrap().push(changed);
        let added = add(&tool, &project, &both, PER_PART).await.unwrap();
        assert_eq!((added.added, added.present), (1, vec!["JHD".to_string()]));
        assert_eq!(std::fs::read(folder.join("jfd.stl")).unwrap(), b"mine");
        let data = read_data(&project).unwrap().unwrap();
        assert_eq!(data["links"][0]["of_a_later_version"], 1);
        assert_eq!(data["links"][1]["mesh_file"], "JFD 2.stl");
        assert!(folder.join("JFD 2.stl").is_file());

        // Nothing new: the tool only looks whether both are still there.
        let calls = tool.calls.lock().unwrap().len();
        let again = add(&tool, &project, &both, PER_PART).await.unwrap();
        assert_eq!((again.added, again.present.len()), (0, 2));
        let all = tool.calls.lock().unwrap().clone();
        let since: Vec<_> = all[calls..].iter().map(|c| c[0].as_str()).collect();
        assert_eq!(since, ["inspect"]);
    }

    #[tokio::test]
    async fn an_open_project_stays_as_it_is() {
        let dir = TempDir::new();
        let cache = dir.0.join("cache");
        let both = parts(&cache, &sources("e1", &["JHD", "JFD"])).await;
        let tool = FakeTool::default();
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &dir.0, &both[..1], PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let folder = project.parent().unwrap();
        let before = (listing(folder), std::fs::read(&project).unwrap());
        tool.answers.lock().unwrap().push((5, json!({})));
        let added = add(&tool, &project, &both, PER_PART).await.unwrap();
        assert_eq!((added.added, added.outcome), (0, Outcome::Open));
        assert_eq!((listing(folder), std::fs::read(&project).unwrap()), before);
        assert!(listing(&folder.join(".onslicer")).is_empty());
    }

    fn change(link: &str, part: &NewPart) -> Change {
        Change {
            link: link.into(),
            part: part.clone(),
        }
    }

    /// A project with the parts JHD and JFD, and JHD as it is after an edit
    /// that also gave it another id.
    async fn with_update(dir: &Path, tool: &FakeTool) -> (PathBuf, Change) {
        let cache = dir.join("cache");
        let fake = Fake::new();
        let from = sources("e1", &["JHD", "JFD"]);
        let s = state(&fake, &cache, "1").await;
        let mut old = vec![];
        for source in &from {
            let export = pinned::export(&fake, &cache, source, &s).await.unwrap();
            old.push(NewPart::new(export, &s));
        }
        let lib = dir.join("lib");
        let made = create(tool, &lib, "box", dir, &old, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        fake.change("mid2", &[("e1", "t2")], 8.0);
        let s = state(&fake, &cache, "2").await;
        let mut source = from[0].clone();
        source.part_id = "KKD".into();
        let new = pinned::export(&fake, &cache, &source, &s).await.unwrap();
        let id = linked(&project).links[0].id.clone();
        (project, change(&id, &NewPart::new(new, &s)))
    }

    #[tokio::test]
    async fn an_update_swaps_the_mesh_and_keeps_the_old_one() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, change) = with_update(&dir.0, &tool).await;
        let folder = project.parent().unwrap();
        let before = std::fs::read(folder.join("JHD.stl")).unwrap();
        let other = std::fs::read(folder.join("JFD.stl")).unwrap();
        // As the real tool leaves it.
        let mut data = read_data(&project).unwrap().unwrap();
        data["links"][0]["applied"]["src_entry"] = json!("Auxiliaries/x.stl");
        data["links"][0]["applied"]["by"] = json!("create");
        write_zip(&project, &[(LINK_ENTRY, data.to_string().as_bytes())]);

        let done = update(
            &tool,
            &project,
            std::slice::from_ref(&change),
            &Answers::default(),
        )
        .await;
        let done = done.unwrap();
        assert_eq!(done.updated, 1);
        let calls = tool.calls.lock().unwrap().last().unwrap().clone();
        let mesh = folder.join("JHD.stl");
        let part = format!("guid:g-{}={}", change.link, mesh.display());
        assert!(calls.windows(2).any(|a| a == ["--part", part.as_str()]));
        assert!(!calls
            .iter()
            .any(|a| a.ends_with("JFD.stl") || a == "--when-moved" || a == "--old-part"));

        let after = std::fs::read(folder.join("JHD.stl")).unwrap();
        assert_ne!(after[80..], before[80..]);
        assert_eq!(std::fs::read(folder.join("JFD.stl")).unwrap(), other);
        let kept = format!(".onslicer/prev/{}.{}.stl", change.link, sig16("e:t1"));
        assert_eq!(std::fs::read(folder.join(kept)).unwrap(), before);

        let data = read_data(&project).unwrap().unwrap();
        let link = &data["links"][0];
        assert_eq!(link["applied"]["sig"], "e:t2");
        assert_eq!(link["applied"]["src_entry"], "Auxiliaries/x.stl");
        assert_eq!(link["applied"]["fp"], Value::Null, "that of the old mesh");
        assert!(link["applied"]["by"].is_null());
        assert_eq!(link["source"]["part_id"], "KKD");
        assert_eq!(link["request_key"], change.part.pinned.export.request_key);
        assert_eq!(link["history"][1]["from_part_id"], "JHD");
        assert_eq!(data["links"][1]["applied"]["sig"], "e:t1");
    }

    #[tokio::test]
    async fn an_update_that_is_not_taken_changes_no_file() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, change) = with_update(&dir.0, &tool).await;
        let mesh = project.with_file_name("JHD.stl");
        let before = (
            std::fs::read(&mesh).unwrap(),
            std::fs::read(&project).unwrap(),
        );
        let moved = json!({ "mesh_file": "JHD.stl" });
        let question = (4, json!({ "decision": { "moved": [moved] } }));
        for answer in [question, (5, json!({})), (3, json!({}))] {
            tool.answers.lock().unwrap().push(answer);
            let done = update(
                &tool,
                &project,
                std::slice::from_ref(&change),
                &Answers::default(),
            )
            .await;
            assert_eq!(done.unwrap().updated, 0);
            let now = (
                std::fs::read(&mesh).unwrap(),
                std::fs::read(&project).unwrap(),
            );
            assert!(now == before);
        }
        // The same again with the answer.
        let follow = Answers {
            when_moved: Some("follow".into()),
            project_state: project_state(&project, std::slice::from_ref(&change)).await,
            ..Answers::default()
        };
        let done = update(&tool, &project, &[change], &follow).await;
        assert_eq!(done.unwrap().updated, 1);
        let calls = tool.calls.lock().unwrap();
        let last = calls.last().unwrap();
        assert!(last.windows(2).any(|a| a == ["--when-moved", "follow"]));
    }

    #[tokio::test]
    async fn a_part_the_user_skips_keeps_its_old_mesh() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let old = std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let skipped = json!({ "skipped": [{ "link": first.link, "mesh_file": "JHD.stl" }] });
        *tool.answers.lock().unwrap() = vec![(6, skipped)];
        let both = [first, second];
        let answers = Answers {
            when_moved: Some("stay".into()),
            project_state: project_state(&project, &both).await,
            ..Answers::careful()
        };
        let done = update(&tool, &project, &both, &answers).await;
        let done = done.unwrap();
        assert_eq!((done.updated, done.skipped), (1, 1));
        let now = |name| std::fs::read(project.with_file_name(name)).unwrap();
        assert!(now("JHD.stl") == old);
        assert!(now("JFD.stl")[80..] != old[80..]);
        let calls = tool.calls.lock().unwrap();
        let last = calls.last().unwrap();
        for flag in [["--when-moved", "stay"], ["--when-unsure", "skip"]] {
            assert!(last.windows(2).any(|a| a == flag));
        }
    }

    #[tokio::test]
    async fn each_moved_part_has_its_own_answer() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let (one, two) = (first.link.clone(), second.link.clone());
        let both = [first, second];
        let moved = json!({ "decision": { "moved": [
            { "link": one, "mesh_file": "JHD.stl", "by": [0, 0, 5] },
            { "link": two, "mesh_file": "JFD.stl" }] } });
        *tool.answers.lock().unwrap() = vec![(4, moved)];
        let asked = update(&tool, &project, &both, &Answers::default()).await;
        let asked = asked.unwrap();
        let Outcome::Moved { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        assert_eq!((&parts[0].link, &parts[1].link), (&one, &two));
        assert_eq!(
            (&parts[0].by[..], parts[1].by.len()),
            (&[0.0, 0.0, 5.0][..], 0)
        );

        let calls = || {
            let calls = tool.calls.lock().unwrap();
            let updates = calls.iter().filter(|c| c[0] == "update");
            let read = |c: &Vec<String>| {
                let at = c.iter().position(|a| a == "--when-moved");
                let parts = c.iter().filter(|a| *a == "--part").count();
                (at.map(|at| c[at + 1].clone()), parts)
            };
            updates.map(read).collect::<Vec<_>>()
        };
        let answers = |state: &Updated| Answers {
            moves: [(one.clone(), "follow".into()), (two.clone(), "stay".into())].into(),
            project_state: state.project_state.clone(),
            ..Answers::default()
        };
        // A question of one call: the other part is written, and only the rest
        // is asked about again.
        let mut answers = answers(&asked);
        let before = calls().len();
        let unsure = json!({ "decision": { "unsure": [{ "link": two, "mesh_file": "JFD.stl",
            "reasons": ["cut-large-change"] }] } });
        *tool.answers.lock().unwrap() = vec![(6, json!({})), (4, unsure)];
        let next = update(&tool, &project, &both, &answers).await.unwrap();
        assert!(matches!(next.outcome, Outcome::Unsure { .. }), "{next:?}");
        let said = |answer: &str| (Some(answer.to_string()), 1);
        assert_eq!(calls()[before..], [said("follow"), said("stay")]);
        assert_eq!(next.updated, 1);

        answers.project_state = next.project_state;
        answers.when_unsure = Some("apply".into());
        let done = update(&tool, &project, &both[1..], &answers).await.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.updated, done.skipped), (1, 0));
        assert_eq!(calls()[before + 2..], [said("stay")]);
    }

    #[tokio::test]
    async fn it_is_told_what_went_in_when_the_second_call_does_not_end_well() {
        let refused =
            json!({ "findings": [{ "level": "refuse", "text": "no", "name": "JFD.stl" }] });
        let ends = [
            (1, json!({ "error": "disk full" })),
            (5, json!({})),
            (STOPPED_BEFORE, json!({})),
            (STOPPED_AFTER, json!({})),
            (3, refused),
        ];
        for (code, answer) in ends {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let mut second = change(&linked(&project).links[1].id, &first.part);
            second.part.pinned.export.source.part_name = "pin".into();
            let both = [first, second];
            let answers = Answers {
                // The one that moves along always goes first.
                moves: [
                    (both[1].link.clone(), "stay".into()),
                    (both[0].link.clone(), "follow".into()),
                ]
                .into(),
                project_state: project_state(&project, &both).await,
                ..Answers::default()
            };
            *tool.answers.lock().unwrap() = vec![(0, json!({})), (code, answer)];
            let old = std::fs::read(project.with_file_name("JFD.stl")).unwrap();
            let done = update(&tool, &project, &both, &answers).await.unwrap();
            let both_in = code == STOPPED_AFTER;
            assert_eq!(done.updated, 1 + usize::from(both_in), "{done:?}");
            let is_new = |at: usize| linked(&project).links[at].sig == Some("e:t2".into());
            assert!(is_new(0));
            let told = done.last_step.unwrap_or_default();
            let part = &both[0].part.source().part_name;
            match code {
                // The reason names it.
                3 => assert_eq!(
                    (told.as_str(), &done.warnings[..]),
                    ("", &["JFD.stl: no".to_string()][..])
                ),
                // It was written before the tool was stopped.
                STOPPED_AFTER => {
                    assert_eq!(told, format!("In the last step, updated: {part}, pin."))
                }
                _ => assert_eq!(
                    told,
                    format!("In the last step, updated: {part}. Not updated: pin.")
                ),
            }
            assert_eq!(is_new(1), both_in);
            let now = std::fs::read(project.with_file_name("JFD.stl")).unwrap();
            assert_eq!(now == old, !both_in);
        }
    }

    /// One call where one is enough: each that writes uses up a backup.
    #[tokio::test]
    async fn parts_that_did_not_move_need_no_call_of_their_own() {
        for (answer, moved) in [("follow", 1), ("stay", 1), ("follow", 2), ("stay", 2)] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let second = change(&linked(&project).links[1].id, &first.part);
            let both = [first, second];
            let links = both.iter().take(moved).map(|c| c.link.clone());
            let answers = Answers {
                moves: links.map(|l| (l, answer.into())).collect(),
                project_state: project_state(&project, &both).await,
                ..Answers::default()
            };
            let done = update(&tool, &project, &both, &answers).await.unwrap();
            assert_eq!(done.updated, 2);
            let calls = tool.calls.lock().unwrap();
            let updates: Vec<_> = calls.iter().filter(|c| c[0] == "update").collect();
            assert_eq!(updates.len(), 1);
            let said = |a: &[String]| a == ["--when-moved", answer];
            assert!(updates[0].windows(2).any(said));
        }
    }

    /// Without the user a moved part waits, but not the others.
    #[tokio::test]
    async fn an_automatic_update_leaves_out_only_the_moved_parts() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let moved = |links: &[&Change]| {
            let moved = links
                .iter()
                .map(|c| json!({ "link": c.link, "mesh_file": "JHD.stl" }));
            json!({ "decision": { "moved": moved.collect::<Vec<_>>() } })
        };
        let old = std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let both = [first.clone(), second.clone()];
        let run = async |answers: Vec<(i32, Value)>| {
            *tool.answers.lock().unwrap() = answers;
            let done = update(&tool, &project, &both, &Answers::careful()).await;
            tool.answers.lock().unwrap().clear();
            done.unwrap()
        };
        let all = run(vec![(4, moved(&[&first, &second]))]).await;
        assert!(matches!(all.outcome, Outcome::Moved { .. }), "{all:?}");
        assert_eq!(all.updated, 0);

        let no = json!({ "findings": [{ "level": "refuse", "text": "no", "name": "JFD.stl" }] });
        let none = run(vec![(4, moved(&[&first])), (3, no)]).await;
        assert_eq!((none.updated, none.skipped), (0, 1), "{none:?}");
        assert_eq!(none.left.len(), 2);
        assert_eq!(none.left[1], "JFD.stl: no");

        let done = run(vec![(4, moved(&[&first]))]).await;
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.updated, done.skipped), (1, 1));
        assert_eq!(done.left.len(), 1);
        assert!(done.left[0].starts_with("JHD.stl: it may have moved"));
        let now = |name| std::fs::read(project.with_file_name(name)).unwrap();
        assert!(now("JHD.stl") == old);
        assert!(now("JFD.stl")[80..] != old[80..]);
    }

    /// The link of a cut that stays as it is can have a whole part, too.
    #[tokio::test]
    async fn a_part_that_was_changed_is_counted_although_its_link_was_skipped() {
        for (action, updated) in [("replace", 1), ("move", 1), ("cut", 1), ("unchanged", 0)] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let said = json!({ "skipped": [{ "link": first.link, "mesh_file": "JHD.stl" }],
                "parts": [{ "mesh_file": "JHD.stl", "action": action }] });
            *tool.answers.lock().unwrap() = vec![(6, said)];
            let done = update(&tool, &project, &[first], &Answers::careful()).await;
            let done = done.unwrap();
            assert_eq!((done.updated, done.skipped), (updated, 1), "{action}");
        }
    }

    /// The tool only says that the link was skipped.
    #[tokio::test]
    async fn it_is_told_that_a_yes_is_kept_beside_a_cut_that_was_left() {
        for skips in [true, false] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let skipped = [json!({ "link": first.link, "mesh_file": "JHD.stl",
                "reason": "cut-large-change" })];
            let skipped = if skips { &skipped[..] } else { &[] };
            *tool.answers.lock().unwrap() = vec![(6, json!({ "skipped": skipped }))];
            let answers = Answers {
                same_name: vec![Told {
                    link: first.link.clone(),
                    id: "0a".into(),
                }],
                when_unsure: Some("skip".into()),
                project_state: project_state(&project, std::slice::from_ref(&first)).await,
                ..Answers::default()
            };
            let done = update(&tool, &project, &[first], &answers).await.unwrap();
            let counts = (done.updated, done.skipped);
            assert_eq!(counts, if skips { (0, 1) } else { (1, 0) });
            // Not that it asks about the cut: it can also be refused, when the part
            // does not fit, and the tool does not say so yet.
            let told = "JHD.stl: your \"Yes\" is kept, but no part from this file was changed, \
                        because its cut was left as it is. The next update comes back to this file.";
            let is_told = done.warnings.iter().any(|w| w == told);
            assert_eq!(is_told, skips, "{done:?}");
        }
    }

    #[tokio::test]
    async fn a_reading_is_only_given_for_the_part_and_the_project_it_was_asked_of() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let (one, two) = (first.link.clone(), second.link.clone());
        let both = [first, second];
        let unsure = |link: &str| {
            json!({ "link": link, "mesh_file": "x.stl", "reasons": ["cut-inferred-ambiguous"],
                "readings": [{ "n": 1, "text": "t", "used": false, "selectable": true }] })
        };
        let question = json!({ "decision": { "unsure": [unsure(&one), unsure(&two)] } });
        *tool.answers.lock().unwrap() = vec![(4, question)];
        let asked = update(&tool, &project, &both, &Answers::default()).await;
        let mut answers = Answers {
            readings: vec![Chosen {
                link: one.clone(),
                n: 1,
            }],
            leave: vec![two.clone()],
            project_state: asked.unwrap().project_state,
            ..Answers::default()
        };
        assert!(answers.project_state.is_some());

        // Somebody saved it: the numbers can mean something else now.
        let calls = tool.calls.lock().unwrap().len();
        let state = answers.project_state.replace("other".into());
        let done = update(&tool, &project, &both, &answers).await.unwrap();
        assert_eq!((done.updated, done.outcome), (0, Outcome::Changed));
        assert_eq!(tool.calls.lock().unwrap().len(), calls);
        // The same while the tool is at work: not tried again.
        answers.project_state = state;
        let changed = json!({ "code": "project-changed" });
        *tool.answers.lock().unwrap() = vec![(1, changed)];
        let done = update(&tool, &project, &both, &answers).await.unwrap();
        assert_eq!(done.outcome, Outcome::Changed);

        let done = update(&tool, &project, &both, &answers).await.unwrap();
        assert_eq!((done.updated, done.skipped), (1, 1));
        let last = tool.calls.lock().unwrap().last().unwrap().clone();
        let given: Vec<_> = last.iter().filter(|a| *a == "--reading").collect();
        assert_eq!(given.len(), 1);
        assert!(last.contains(&format!("{one}=1")));
        assert!(!last.iter().any(|a| a == "--when-unsure"));

        // Alone, the other part gets no answer that is not its own.
        answers.leave = vec![];
        answers.project_state = done.project_state;
        update(&tool, &project, &both[1..], &answers).await.unwrap();
        let last = tool.calls.lock().unwrap().last().unwrap().clone();
        assert!(!last.iter().any(|a| a == "--reading"));

        // Nothing left to do is no call.
        let calls = tool.calls.lock().unwrap().len();
        let leave = Answers {
            leave: vec![one, two],
            ..Answers::default()
        };
        let done = update(&tool, &project, &both, &leave).await.unwrap();
        assert_eq!((done.updated, done.skipped), (0, 2));
        assert_eq!(tool.calls.lock().unwrap().len(), calls);
    }

    #[tokio::test]
    async fn an_answer_holds_only_for_what_was_asked_about() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let mut later = first.clone();
        later.part.sig = "e:t3".into();
        let unsure =
            json!({ "decision": { "unsure": [{ "link": first.link, "mesh_file": "x.stl" }] } });
        let moved = json!({ "decision": { "moved": [{ "mesh_file": "x.stl" }] } });
        for (question, answer) in [
            (unsure, json!({ "whenUnsure": "apply" })),
            (moved.clone(), json!({ "whenMoved": "follow" })),
            (moved, json!({ "moves": { first.link.clone(): "follow" } })),
        ] {
            *tool.answers.lock().unwrap() = vec![(4, question)];
            let asked = std::slice::from_ref(&first);
            let asked = update(&tool, &project, asked, &Answers::default()).await;
            let mut answers: Answers = serde_json::from_value(answer).unwrap();
            answers.project_state = asked.unwrap().project_state;
            let calls = || tool.calls.lock().unwrap().len();
            let before = calls();
            // A newer version, another part as well, and no question at all.
            for changes in [vec![later.clone()], vec![first.clone(), second.clone()]] {
                let done = update(&tool, &project, &changes, &answers).await.unwrap();
                assert_eq!((done.updated, done.outcome), (0, Outcome::Changed));
            }
            let mut unasked = answers.clone();
            unasked.project_state = None;
            let one = std::slice::from_ref(&first);
            let done = update(&tool, &project, one, &unasked).await.unwrap();
            assert_eq!((done.updated, done.outcome), (0, Outcome::Changed));
            assert_eq!(calls(), before);
        }
    }

    #[tokio::test]
    async fn only_the_user_says_that_a_new_body_is_the_same_part() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let one = first.link.clone();
        let both = [first, second];
        let given = |flag: &str| {
            let last = tool.calls.lock().unwrap().last().unwrap().clone();
            let pairs = last.windows(2).filter(|a| a[0] == flag);
            pairs.map(|a| a[1].clone()).collect::<Vec<_>>()
        };
        let body = json!({ "guid": "g", "part": "x.stl_2", "likely": true,
            "size_before": [1, 2, 3], "size_after": [4, 5, 6] });
        let question = json!({ "contract": 5, "decision": { "unsure": [{ "link": one,
            "mesh_file": "x.stl", "reasons": ["cut-body-replaced"], "replaced": [body], "replaced_id": "0f" }] } });
        let left = json!({ "skipped": [{ "link": one }], "findings":
            [{ "level": "warn", "code": "cut-skipped", "text": "left as it is" }] });

        // Without the user it stays as it is, and that is said.
        *tool.answers.lock().unwrap() = vec![(6, left)];
        let careful = update(&tool, &project, &both, &Answers::careful()).await;
        let careful = careful.unwrap();
        assert_eq!((careful.updated, careful.skipped), (1, 1));
        assert_eq!(careful.warnings, ["left as it is"]);
        assert_eq!(given("--when-unsure"), ["skip"]);
        assert!(given("--same-part").is_empty());

        *tool.answers.lock().unwrap() = vec![(4, question)];
        let asked = update(&tool, &project, &both, &Answers::default()).await;
        let asked = asked.unwrap();
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        assert_eq!(parts[0].replaced[0].part, "x.stl_2");
        assert_eq!(parts[0].replaced[0].size_after, [4.0, 5.0, 6.0]);

        assert!(given("--same-part").is_empty());

        // The tool knows by the id whether it is still the same question.
        let yes = Answers {
            same_part: [(one.clone(), parts[0].replaced_id.clone())].into(),
            project_state: asked.project_state.clone(),
            ..Answers::default()
        };
        update(&tool, &project, &both[1..], &yes).await.unwrap();
        assert!(given("--same-part").is_empty(), "not a part of this call");
        let state = project_state(&project, &both).await;
        let yes = Answers {
            project_state: state,
            ..yes
        };
        update(&tool, &project, &both, &yes).await.unwrap();
        assert_eq!(given("--same-part"), [format!("{one}=yes:0f")]);
        assert!(given("--when-unsure").is_empty());
    }

    #[tokio::test]
    async fn only_the_user_says_that_a_part_with_the_name_is_the_linked_one() {
        let dir = TempDir::new();
        let mut tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let link = new.link.clone();
        let one = std::slice::from_ref(&new);
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let before = mesh();
        tool.undecided = vec!["JHD.stl".into()];
        let given = |flag: &str| {
            let last = tool.calls.lock().unwrap().last().unwrap().clone();
            let pairs = last.windows(2).filter(|a| a[0] == flag);
            pairs.map(|a| a[1].clone()).collect::<Vec<_>>()
        };
        let next = |answer: (i32, Value)| *tool.answers.lock().unwrap() = vec![answer];
        let named = |id: &str| json!({ "id": id, "name": "JHD.stl", "size_here": [1, 2, 3] });
        let question = json!({ "contract": 6, "decision": { "unsure": [{ "link": link,
            "mesh_file": "JHD.stl", "reasons": ["same-name-other-shape"], "bound": false,
            "same_name": [named("7a"), named("7b")] }] } });
        next((4, question));
        let asked = update(&tool, &project, one, &Answers::default()).await;
        let asked = asked.unwrap();
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        assert_eq!(parts[0].same_name.len(), 2);
        // The tool has to be told which part is meant, or it asks nothing.
        let named = given("--part");
        assert_eq!(named.len(), 1);
        assert!(
            named[0].starts_with(&format!("guid:g-{link}=")),
            "{named:?}"
        );
        assert!(given("--same-name").is_empty());
        assert!(mesh() == before);

        let told = |id: &str| Told {
            link: link.clone(),
            id: id.into(),
        };
        let mut answers = Answers {
            same_name: vec![told("7a"), told("7b")],
            ..Answers::default()
        };
        // Not without saying what was asked about.
        let unasked = update(&tool, &project, one, &answers).await.unwrap();
        assert_eq!(unasked.outcome, Outcome::Changed);
        answers.project_state = asked.project_state.clone();
        let yes = update(&tool, &project, one, &answers).await.unwrap();
        assert_eq!((yes.updated, yes.skipped), (1, 0));
        let both = [format!("{link}=yes:7a"), format!("{link}=yes:7b")];
        assert_eq!(given("--same-name"), both);
        assert!(mesh() != before);
    }

    /// Waits for contract 7 of the project tool. Through JSON, as the page sends and gets it.
    #[tokio::test]
    async fn only_the_user_says_that_parts_of_a_known_shape_are_pieces() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let link = new.link.clone();
        let one = std::slice::from_ref(&new);
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let before = mesh();
        let given = |flag: &str| {
            let last = tool.calls.lock().unwrap().last().unwrap().clone();
            let pairs = last.windows(2).filter(|a| a[0] == flag);
            pairs.map(|a| a[1].clone()).collect::<Vec<_>>()
        };
        let next = |answer: (i32, Value)| *tool.answers.lock().unwrap() = vec![answer];
        let half = |name: &str| json!({ "name": name, "object_name": "box", "piece": "", "size_here": [1, 2, 3] });
        let question = json!({ "contract": 7, "policy": { "keep_backups": 5 }, "decision": { "unsure": [{
            "link": link, "mesh_file": "JHD.stl", "reasons": ["cut-found-by-shape"], "bound": true,
            "same_shape": [half("JHD.stl_A"), half("JHD.stl_B")], "same_shape_id": "5c" }] } });

        // Without the user they stay as they are, and nothing is remembered.
        next((
            6,
            json!({ "skipped": [{ "link": link, "mesh_file": "JHD.stl" }], "old_entries": [link] }),
        ));
        update(&tool, &project, one, &Answers::careful())
            .await
            .unwrap();
        assert_eq!(given("--when-unsure"), ["skip"]);
        assert!(given("--same-shape").is_empty());

        next((4, question.clone()));
        let asked = update(&tool, &project, one, &Answers::default()).await;
        let asked = asked.unwrap();
        let shown = serde_json::to_value(&asked.outcome).unwrap();
        assert_eq!(shown["kind"], "unsure", "{shown}");
        assert_eq!(shown["parts"][0]["sameShapeId"], "5c");
        let names = shown["parts"][0]["sameShape"].as_array().unwrap();
        assert_eq!((names.len(), &names[1]["name"]), (2, &json!("JHD.stl_B")));
        assert!(mesh() == before);

        for (yes, wanted) in [(true, "yes:5c"), (false, "no")] {
            let told = json!({ "sameShape": { &link: { "yes": yes, "id": "5c" } },
                "projectState": asked.project_state });
            let answers: Answers = serde_json::from_value(told).unwrap();
            next((4, question.clone()));
            update(&tool, &project, one, &answers).await.unwrap();
            assert_eq!(given("--same-shape"), [format!("{link}={wanted}")]);
            assert!(given("--when-unsure").is_empty());
        }
        // The answer goes by the link.
        let mut mute = question;
        mute["decision"]["unsure"][0]["link"] = json!(null);
        next((4, mute));
        let done = update(&tool, &project, one, &Answers::default()).await;
        assert!(matches!(done.unwrap().outcome, Outcome::Failed { .. }));
    }

    fn shown(link: &str, sig: &str) -> Shown {
        Shown {
            link: link.into(),
            sig: sig.into(),
            plane: None,
            lines: vec![],
        }
    }

    /// As the real tool leaves the link.
    fn keep_mesh(project: &Path, link: &str) {
        let mut data = read_data(project).unwrap().unwrap();
        for entry in data["links"].as_array_mut().unwrap() {
            if entry["id"] == link {
                entry["applied"]["src_entry"] = json!("Auxiliaries/x.stl");
            }
        }
        write_zip(project, &[(LINK_ENTRY, data.to_string().as_bytes())]);
    }

    /// The one that the project has, not the one that it did not get.
    #[tokio::test]
    async fn a_refused_part_is_shown_as_the_project_has_it() {
        let no = json!({ "findings": [{ "level": "refuse", "text": "no" }] });
        for (keeps, answers, expected) in [
            (true, vec![(3, no.clone())], true),
            // Nothing to draw.
            (false, vec![(3, no)], false),
            (true, vec![(0, json!({}))], false),
        ] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, one) = with_update(&dir.0, &tool).await;
            if keeps {
                keep_mesh(&project, &one.link);
            }
            *tool.answers.lock().unwrap() = answers;
            let changes = std::slice::from_ref(&one);
            let done = update(&tool, &project, changes, &Answers::default()).await;
            let expected: &[Shown] = match expected {
                true => &[shown(&one.link, "e:t1")],
                false => &[],
            };
            assert_eq!(done.unwrap().refused_parts, expected);
        }
    }

    #[tokio::test]
    async fn a_part_that_is_refused_does_not_hold_up_the_others() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let no = json!({ "findings": [{ "level": "refuse", "text": "no" }] });
        let ok = json!({ "findings": [] });
        *tool.answers.lock().unwrap() = vec![(3, no.clone()), (3, no), (0, ok)];
        let id = first.link.clone();
        keep_mesh(&project, &id);
        let done = update(&tool, &project, &[first, second], &Answers::default()).await;
        let done = done.unwrap();
        assert_eq!(done.updated, 1);
        assert_eq!(done.refused_parts, [shown(&id, "e:t1")]);
        let warnings = vec!["no".to_string()];
        assert_eq!((&done.warnings, &done.refused), (&warnings, &warnings));
        assert_eq!(done.outcome, Outcome::Done { warnings });
        let p = linked(&project);
        let sigs: Vec<_> = p.links.iter().map(|l| l.sig.as_deref()).collect();
        assert_eq!(sigs, [Some("e:t1"), Some("e:t2")]);
    }

    /// Parts that move and parts that stay take a call each. What was refused in one of
    /// them is a refusal of the whole update, too, said once.
    #[tokio::test]
    async fn a_refusal_stays_one_beside_another_answer_about_moved_parts() {
        let no = json!({ "findings": [{ "level": "refuse", "text": "no" }] });
        let warned = json!({ "findings": [{ "level": "warn", "text": "paint is lost" }] });
        for asks in [false, true] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let second = linked(&project).links[1].id.clone();
            let changes = [
                change("l_gone", &first.part),
                change(&second, &first.part),
                first,
            ];
            let answers = Answers {
                moves: [("l_gone", "follow"), (&second, "stay")]
                    .map(|(id, answer)| (id.to_string(), answer.to_string()))
                    .into(),
                project_state: project_state(&project, &changes).await,
                ..Answers::default()
            };
            let last = match asks {
                true => (
                    4,
                    json!({ "decision": { "unsure": [{ "link": "l", "mesh_file": "x" }] } }),
                ),
                false => (6, warned.clone()),
            };
            // The two that stay: at once, then one by one.
            *tool.answers.lock().unwrap() = vec![(3, no.clone()), (3, no.clone()), last];
            let done = update(&tool, &project, &changes, &answers).await.unwrap();
            assert_eq!(done.updated, usize::from(!asks), "{done:?}");
            let gone = "JHD: the project has no part of it any more";
            assert_eq!(done.refused, [gone, "no"], "{done:?}");
            // As with one call: a question leaves them out.
            let expected: &[&str] = match asks {
                true => &[],
                false => &["paint is lost", gone, "no"],
            };
            assert_eq!(done.warnings, expected);
        }
    }

    #[tokio::test]
    async fn an_error_with_one_part_keeps_the_warnings_about_another() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let warned = json!({ "findings": [{ "level": "warn", "text": "paint is lost" }] });
        let answers = vec![(3, json!({})), (6, warned), (STOPPED_BEFORE, json!({}))];
        *tool.answers.lock().unwrap() = answers;
        let done = update(&tool, &project, &[first, second], &Answers::default()).await;
        let done = done.unwrap();
        assert_eq!(
            (done.updated, done.warnings),
            (1, vec!["paint is lost".into()])
        );
        let error = "stopped".to_string();
        assert_eq!(done.outcome, Outcome::Failed { error });
    }

    #[tokio::test]
    async fn a_question_about_one_part_keeps_the_warnings_about_another() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let no = json!({ "findings": [{ "level": "refuse", "text": "no" }] });
        let warned = json!({ "findings": [{ "level": "warn", "text": "paint lost" }] });
        let asks =
            json!({ "decision": { "unsure": [{ "link": second.link, "mesh_file": "x.stl" }] } });
        *tool.answers.lock().unwrap() = vec![(3, no), (0, warned), (4, asks)];
        let done = update(&tool, &project, &[first, second], &Answers::default()).await;
        let done = done.unwrap();
        assert!(matches!(done.outcome, Outcome::Unsure { .. }), "{done:?}");
        assert_eq!(
            (done.updated, done.warnings),
            (1, vec!["paint lost".to_string()])
        );
    }

    #[tokio::test]
    async fn a_warning_about_a_cut_comes_with_its_place_in_the_new_mesh() {
        let no = || {
            (
                3,
                json!({ "findings": [{ "level": "refuse", "text": "no" }] }),
            )
        };
        let plane = Plane {
            normal: [1.0, 0.0, 0.0],
            offset: 5.0,
        };
        // Which of the calls say where a cut is, and which links they leave as they were.
        for (which, left, expected) in [
            ("both at once", "", vec![0, 1]),
            ("both at once", "second", vec![0]),
            ("each alone", "", vec![0, 1]),
            ("first, then a question", "", vec![0]),
        ] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let second = change(&linked(&project).links[1].id, &first.part);
            let changes = [first, second];
            let warned = |links: &[&Change]| {
                let cut = |c: &&Change| {
                    json!({ "link": c.link, "mesh_file": "x.stl",
                        "planes": [{ "normal": [1, 0, 0], "offset_after": 5 }] })
                };
                let finding = |c: &&Change| {
                    json!({ "level": "warn", "code": "cut-inferred-cut", "file": c.link,
                        "text": "read off" })
                };
                let left: Vec<_> = links.iter().filter(|_| left == "second").skip(1).collect();
                let ids: Vec<_> = left.iter().map(|c| &c.link).collect();
                let skipped: Vec<_> = ids
                    .iter()
                    .map(|id| json!({ "link": id, "mesh_file": "x.stl" }))
                    .collect();
                (
                    6,
                    json!({
                        "cuts": links.iter().map(cut).collect::<Vec<_>>(),
                        "findings": links.iter().map(finding).collect::<Vec<_>>(),
                        "skipped": skipped,
                        "old_entries": ids,
                    }),
                )
            };
            let [one, two] = &changes;
            let asks =
                json!({ "decision": { "unsure": [{ "link": two.link, "mesh_file": "x.stl" }] } });
            *tool.answers.lock().unwrap() = match which {
                "both at once" => vec![warned(&[one, two])],
                "each alone" => vec![no(), warned(&[one]), warned(&[two])],
                _ => vec![no(), warned(&[one]), (4, asks)],
            };
            let done = update(&tool, &project, &changes, &Answers::default()).await;
            let expected: Vec<_> = expected
                .into_iter()
                .map(|i: usize| Shown {
                    link: changes[i].link.clone(),
                    sig: changes[i].part.sig.clone(),
                    plane: Some(plane.clone()),
                    lines: vec!["x.stl: read off".into()],
                })
                .collect();
            assert_eq!(done.unwrap().cuts, expected, "{which}, {left}");
        }
    }

    /// "Not now" is "skip" for all calls of an update, so each has to be without
    /// another doubt, also when it was asked in a call of its own.
    #[tokio::test]
    async fn a_name_cannot_wait_beside_a_doubt_of_another_call() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let no = json!({ "findings": [{ "level": "refuse", "text": "no" }] });
        let name = json!({ "link": first.link, "mesh_file": "JHD.stl", "bound": true,
            "reasons": ["same-name-other-shape"], "same_name": [{ "id": "7a" }] });
        let cut = json!({ "link": second.link, "mesh_file": "JFD.stl",
            "reasons": ["cut-large-change"] });
        let mut other = name.clone();
        other["link"] = second.link.as_str().into();
        // Wherever the doubt is in the list.
        for (one, two, can_wait) in [
            (&name, &cut, false),
            (&cut, &name, false),
            (&name, &other, true),
        ] {
            let asks = |u: &Value| (4, json!({ "decision": { "unsure": [u] } }));
            *tool.answers.lock().unwrap() = vec![(3, no.clone()), asks(one), asks(two)];
            let both = [first.clone(), second.clone()];
            let done = update(&tool, &project, &both, &Answers::default()).await;
            let done = done.unwrap();
            let Outcome::Unsure { parts } = &done.outcome else {
                panic!("{done:?}");
            };
            let not_now: Vec<_> = parts.iter().map(|p| p.not_now).collect();
            assert_eq!(not_now, [can_wait; 2]);
        }
    }

    /// The tool says "done" and nothing about a link that it left as it was.
    #[tokio::test]
    async fn a_link_counts_as_updated_only_with_its_new_revision_in_the_file() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let old = std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let said = json!({ "findings": [], "old_entries": [first.link] });
        *tool.answers.lock().unwrap() = vec![(0, said)];
        let done = update(&tool, &project, &[first, second], &Answers::default()).await;
        let sigs: Vec<_> = linked(&project).links.into_iter().map(|l| l.sig).collect();
        assert_eq!(sigs, [Some("e:t1".to_string()), Some("e:t2".to_string())]);
        let now = |name| std::fs::read(project.with_file_name(name)).unwrap();
        // The mesh beside the project is the one that it has.
        let is_old = now("JHD.stl") == old;
        assert_eq!((done.unwrap().updated, is_old), (1, true));
        assert!(now("JFD.stl")[80..] != old[80..]);
    }

    /// Nobody can look at the revisions then: what the tool says counts.
    #[tokio::test]
    async fn an_update_counts_when_the_project_cannot_be_read_after_it() {
        for (skipped, counts) in [(false, (1, 0)), (true, (0, 1))] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let mut said = json!({ "findings": [], "away": true });
            if skipped {
                said["skipped"] = json!([{ "link": first.link, "mesh_file": "JHD.stl" }]);
            }
            *tool.answers.lock().unwrap() = vec![(0, said)];
            let done = update(&tool, &project, &[first], &Answers::default()).await;
            let done = done.unwrap();
            assert_eq!((done.updated, done.skipped), counts, "{done:?}");
        }
    }

    // The next four wait for contract 7 of the project tool: until then nothing says
    // that a part stayed old only because it has nothing but the shape of a linked one.

    /// Stands where the command will be: `guids` are parts that stayed old when the
    /// rest of `link` was updated, and the user wants them updated, too.
    async fn update_left(
        _tool: &impl Tool,
        _project: &Path,
        _link: &str,
        _guids: &[&str],
        _answers: &Answers,
    ) -> Result<Updated, String> {
        Err("waits for contract 7 of the project tool".into())
    }

    /// A project that keeps a mesh for its first link.
    async fn with_left(dir: &Path, tool: &FakeTool) -> (PathBuf, String) {
        let (project, first) = with_update(dir, tool).await;
        let mut data = read_data(&project).unwrap().unwrap();
        data["links"][0]["applied"]["src_entry"] = json!("Auxiliaries/x.stl");
        let mesh = std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let data = data.to_string();
        let entries = [(LINK_ENTRY, data.as_bytes()), ("Auxiliaries/x.stl", &mesh)];
        write_zip(&project, &entries);
        let kept = crate::link::read_kept_mesh(&project, &first.link, Some("e:t1"));
        assert_eq!(kept.unwrap(), Some(mesh));
        tool.calls.lock().unwrap().clear();
        (project, first.link)
    }

    fn left_part(guid: &str, id: &str) -> Value {
        json!({ "object_id": 7, "part": 0, "guid": guid, "id": id, "name": "JHD.stl",
            "object_name": "box", "reason": "unanswered", "by": "shape" })
    }

    /// Each call writes a backup, and only the last few are kept. The ids hold only
    /// for the project that `inspect` saw.
    #[tokio::test]
    async fn all_left_copies_are_updated_in_one_call_after_one_look() {
        for guids in [&["a", "b", "c"][..], &["b"]] {
            let dir = TempDir::new();
            // One id for two halves of a part.
            let left = json!([
                left_part("a", "1"),
                left_part("b", "2"),
                left_part("c", "2"),
                left_part("d", "4")
            ]);
            // Its shape can fit parts of two links: the id is of this link.
            let of_another = json!([left_part("a", "8"), left_part("b", "9")]);
            let tool = FakeTool {
                left: vec![left, of_another],
                ..FakeTool::default()
            };
            let (project, link) = with_left(&dir.0, &tool).await;
            let done = update_left(&tool, &project, &link, guids, &Answers::default()).await;
            let done = done.unwrap();
            assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
            let calls = tool.calls.lock().unwrap();
            let commands: Vec<_> = calls.iter().map(|c| c[0].as_str()).collect();
            assert_eq!(commands, ["inspect", "update"]);
            let yes = calls[1].windows(2).filter(|a| a[0] == "--same-name");
            let yes: Vec<_> = yes.map(|a| a[1].clone()).collect();
            let ids = if guids.len() > 1 {
                &["1", "2"][..]
            } else {
                &["2"]
            };
            let wanted: Vec<_> = ids.iter().map(|id| format!("{link}=yes:{id}")).collect();
            assert_eq!(yes, wanted);
        }
    }

    /// The way back that is promised at the "no": the list still has a button for that part.
    #[tokio::test]
    async fn a_part_that_was_answered_with_no_can_be_taken_after_all() {
        let dir = TempDir::new();
        let mut no = left_part("a", "1");
        no["reason"] = json!("answered-no");
        let tool = FakeTool {
            left: vec![json!([no, left_part("b", "2")])],
            ..FakeTool::default()
        };
        let (project, link) = with_left(&dir.0, &tool).await;
        let done = update_left(&tool, &project, &link, &["a"], &Answers::default()).await;
        let done = done.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        let calls = tool.calls.lock().unwrap();
        let last = calls.last().unwrap();
        let yes = last.windows(2).filter(|a| a[0] == "--same-name");
        let yes: Vec<_> = yes.map(|a| a[1].clone()).collect();
        assert_eq!(yes, [format!("{link}=yes:1")]);
        assert!(!last.contains(&"--same-shape".to_string()), "{last:?}");
    }

    /// Another part of that link can wait for an answer. Nothing is written until then.
    #[tokio::test]
    async fn left_copies_are_sent_again_with_the_answer_to_a_question() {
        let dir = TempDir::new();
        let tool = FakeTool {
            left: vec![json!([left_part("a", "1"), left_part("b", "2")])],
            ..FakeTool::default()
        };
        let (project, link) = with_left(&dir.0, &tool).await;
        let moved = json!({ "link": link, "mesh_file": "JHD.stl" });
        *tool.answers.lock().unwrap() = vec![(4, json!({ "decision": { "moved": [moved] } }))];
        let guids = ["a", "b"];
        let asked = update_left(&tool, &project, &link, &guids, &Answers::default()).await;
        let asked = asked.unwrap();
        assert!(matches!(asked.outcome, Outcome::Moved { .. }), "{asked:?}");
        let answers = Answers {
            when_moved: Some("stay".into()),
            project_state: asked.project_state,
            ..Answers::default()
        };
        let done = update_left(&tool, &project, &link, &guids, &answers).await;
        let done = done.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        let calls = tool.calls.lock().unwrap();
        let last = calls.last().unwrap();
        for pair in [
            ["--when-moved", "stay"],
            ["--same-name", &format!("{link}=yes:1")],
            ["--same-name", &format!("{link}=yes:2")],
        ] {
            assert!(last.windows(2).any(|a| a == pair), "{pair:?}: {last:?}");
        }
    }

    /// All or nothing, before anything is sent.
    #[tokio::test]
    async fn a_left_copy_that_is_not_as_the_list_showed_it_stops_the_call() {
        let without = |key: &str| {
            let mut part = left_part("b", "2");
            part.as_object_mut().unwrap().remove(key);
            json!([left_part("a", "1"), part])
        };
        let twice = json!([
            left_part("a", "1"),
            left_part("b", "2"),
            left_part("b", "3")
        ]);
        let mut other_reason = json!([left_part("a", "1"), left_part("b", "2")]);
        other_reason[1]["reason"] = json!("not-clear");
        let changed = "Changed";
        for (case, left, wanted) in [
            ("gone", json!([left_part("a", "1")]), changed),
            ("not only the shape", without("by"), changed),
            ("another reason", other_reason, changed),
            ("without an id", without("id"), "Refused"),
            ("two ids", twice, "Refused"),
        ] {
            let dir = TempDir::new();
            let tool = FakeTool {
                left: vec![left],
                ..FakeTool::default()
            };
            let (project, link) = with_left(&dir.0, &tool).await;
            let before = std::fs::read(&project).unwrap();
            let done = update_left(&tool, &project, &link, &["a", "b"], &Answers::default()).await;
            let done = done.unwrap_or_else(|e| panic!("{case}: {e}"));
            let outcome = format!("{:?}", done.outcome);
            assert!(outcome.starts_with(wanted), "{case}: {outcome}");
            let calls = tool.calls.lock().unwrap();
            assert!(calls.iter().all(|c| c[0] == "inspect"), "{case}: {calls:?}");
            assert!(std::fs::read(&project).unwrap() == before, "{case}");
        }
    }

    /// Its cut was left, so the link keeps the old revision.
    #[tokio::test]
    async fn a_changed_part_of_a_skipped_link_counts_beside_the_old_revision() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let said = json!({ "skipped": [{ "link": first.link, "mesh_file": "JHD.stl" }],
            "parts": [{ "mesh_file": "JHD.stl", "action": "replace" }],
            "old_entries": [first.link] });
        *tool.answers.lock().unwrap() = vec![(6, said)];
        let done = update(&tool, &project, &[first], &Answers::default()).await;
        let done = done.unwrap();
        assert_eq!(linked(&project).links[0].sig.as_deref(), Some("e:t1"));
        assert_eq!((done.updated, done.skipped), (1, 1), "{done:?}");
    }

    /// `updated` counts links. `copies`: the parts in the project that got the
    /// new shape, the linked one and those that follow it.
    #[tokio::test]
    async fn an_update_says_how_many_copies_of_a_part_it_changed() {
        let used = |objects: &[i32]| -> Vec<Value> {
            let one = |id: &i32| json!({ "object_id": id, "part": 0, "name": "JHD.stl" });
            objects.iter().map(one).collect()
        };
        for objects in [&[1, 2][..], &[1]] {
            let dir = TempDir::new();
            let tool = FakeTool::default();
            let (project, first) = with_update(&dir.0, &tool).await;
            let part = json!({ "mesh_file": "JHD.stl", "action": "replace",
                "used_by": used(objects) });
            let said = json!({ "findings": [], "parts": [part] });
            *tool.answers.lock().unwrap() = vec![(0, said)];
            let done = update(&tool, &project, &[first], &Answers::default()).await;
            let done = serde_json::to_value(done.unwrap()).unwrap();
            assert_eq!(done["updated"], 1);
            assert_eq!(done["copies"], objects.len(), "{done}");
        }
    }

    /// Nothing was written, and without the "Yes" the linked part gets its update:
    /// nobody has to delete anything.
    #[tokio::test]
    async fn a_refusal_after_a_yes_does_not_advise_to_delete_the_part() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let second = change(&linked(&project).links[1].id, &first.part);
        let no = |name: &str| {
            let finding = json!({ "level": "refuse", "code": "center-unverified",
                "name": name, "text": "no" });
            (3, json!({ "findings": [finding] }))
        };
        let both = [first.clone(), second];
        let answers = Answers {
            same_name: vec![Told {
                link: first.link.clone(),
                id: "7a".into(),
            }],
            project_state: project_state(&project, &both).await,
            ..Answers::default()
        };
        *tool.answers.lock().unwrap() = vec![no("JHD.stl"), no("JHD.stl"), no("JFD.stl")];
        let done = update(&tool, &project, &both, &answers).await.unwrap();
        let Outcome::Refused { reasons } = done.outcome else {
            panic!("{done:?}");
        };
        let [yes, other] = &reasons[..] else {
            panic!("{reasons:?}");
        };
        assert!(other.starts_with("JFD.stl: ") && other.contains("delete it in the slicer"));
        assert!(yes.starts_with("JHD.stl: "), "{yes}");
        assert!(!yes.contains("delete it"), "{yes}");
        assert!(yes.contains("update again and choose \"Not now\""), "{yes}");
    }

    /// An error of the call is only a passing message on the page; what comes as
    /// an outcome can stay there.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_update_in_a_locked_folder_has_an_outcome() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, first) = with_update(&dir.0, &tool).await;
        let folder = project.parent().unwrap();
        let mode = |mode| {
            let permissions = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(folder, permissions).unwrap();
        };
        mode(0o555);
        let done = update(&tool, &project, &[first], &Answers::default()).await;
        mode(0o755);
        let calls = tool.calls.lock().unwrap();
        assert_eq!(calls.last().unwrap()[0], "inspect", "nothing was written");
        match done {
            Ok(done) => {
                assert!(matches!(done.outcome, Outcome::Failed { .. }), "{done:?}");
                assert_eq!(done.updated, 0);
            }
            Err(e) => panic!(
                "only an error: {}",
                e.replace(&*folder.to_string_lossy(), "")
            ),
        }
    }

    /// Either way it is not added. But only what is there can be updated, and only
    /// another part of that file name has to go before it can be added.
    #[tokio::test]
    async fn a_part_that_is_there_is_told_from_another_of_its_file_name() {
        for (undecided, there, only_name) in [
            (vec!["JHD.stl".to_string()], json!([]), json!(["JHD"])),
            (vec![], json!(["JHD"]), json!([])),
        ] {
            let dir = TempDir::new();
            let made_by = FakeTool::default();
            let cache = dir.0.join("cache");
            let one = parts(&cache, &sources("e1", &["JHD"])).await;
            let made = create(&made_by, &dir.0.join("lib"), "box", &dir.0, &one, PER_PART).await;
            let project = made.unwrap().path.unwrap();
            let tool = FakeTool {
                undecided,
                ..FakeTool::default()
            };
            let sent = add(&tool, &project, &one, PER_PART).await.unwrap();
            let sent = serde_json::to_value(sent).unwrap();
            assert_eq!(sent["added"], 0);
            assert_eq!((&sent["present"], &sent["onlyName"]), (&there, &only_name));
        }
    }

    #[test]
    fn parts_are_named_by_what_the_project_has_now() {
        let part = |i: u32, guid: &str, cut: Value, split: &str| {
            json!({ "index": i, "guid": guid,
            "source": { "cut_from": cut, "split_from": { "by": split } } })
        };
        let unrecorded = |i: u32, guid: &str| json!({ "index": i, "guid": guid, "source": { "cut_from": null, "split_from": null } });
        let link = |state: &str, parts: Value, pieces: Value| json!({ "id": "l_1", "state": state, "parts": parts, "pieces": pieces });
        let at = |i: u32| json!({ "object_id": 7, "part": i });
        let of = |link: Value| {
            let parts = [
                part(0, "a", json!(null), ""),
                part(1, "b", json!("lid.stl"), ""),
                part(2, "c", json!(null), "name"),
                part(3, "", json!(null), "mesh"),
                unrecorded(4, "e"),
                unrecorded(5, "f"),
            ];
            let seen = json!({ "links": [link], "objects": [{ "id": 7, "parts": parts }] });
            target(&seen, "l_1").parts.join(",")
        };
        assert_eq!(
            of(link("applied", json!([at(0)]), json!([at(1)]))),
            "guid:a,guid:b"
        );
        assert_eq!(of(link("unverified", json!([at(0)]), json!([]))), "guid:a");
        // Nothing but split-off bodies.
        let split = link("only-pieces", json!([]), json!([at(2), at(3)]));
        assert_eq!(of(split.clone()), "guid:c,part:7/3");
        // A cut without a record beside a whole part: nobody else asks about it.
        let beside = link("applied", json!([at(0)]), json!([at(4), at(5)]));
        assert_eq!(of(beside), "guid:a,guid:e,guid:f");
        // A split-off body is only noted there, but is not lost beside a cut.
        let mixed = |parts: Value| link("applied", parts, json!([at(4), at(2)]));
        assert_eq!(of(mixed(json!([at(0)]))), "guid:a,guid:e");
        assert_eq!(of(mixed(json!([]))), "guid:e,guid:c");
        // Also left out beside a recorded piece, without a whole part.
        let recorded = link("only-pieces", json!([]), json!([at(1), at(2)]));
        assert_eq!(of(recorded), "guid:b");
        assert_eq!(of(link("no-part", json!([]), json!([]))), "");
        assert_eq!(target(&json!({}), "l_1"), Target::default());

        let need_old = |entry: Value| {
            let kept = json!({ "id": "l_1", "applied": { "src_entry": entry } });
            let other = json!({ "id": "l_2", "applied": { "src_entry": "x" } });
            let data = json!({ "links": [other, kept] });
            target(&json!({ "links": [split], "link_data": data }), "l_1").need_old
        };
        assert!(need_old(Value::Null) && need_old(json!("")));
        assert!(!need_old(json!("Auxiliaries/Onshape/src/l_1.stl")));
    }

    #[tokio::test]
    async fn a_mesh_the_slicer_took_without_saving_is_not_kept_as_the_old_one() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, change) = with_update(&dir.0, &tool).await;
        let before = std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        for _ in 0..2 {
            let staged = stage_update(&project, std::slice::from_ref(&change), &InOpen::default())
                .await
                .unwrap();
            let old = staged.swaps[0].old.as_ref().unwrap();
            assert!(std::fs::read(old).unwrap() == before);
        }
    }

    #[tokio::test]
    async fn the_open_project_gets_the_mesh_back_that_it_has() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, second) = with_update(&dir.0, &tool).await;
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let saved = mesh();
        let none = InOpen::default();
        let staged = stage_update(&project, std::slice::from_ref(&second), &none).await;
        let taken = staged.unwrap().swaps.remove(0);
        let has = mesh();
        assert!(has != saved);
        let unsaved = InOpen::Taken([(taken.link.clone(), taken.entry)].into());
        let mut newer = second.clone();
        // The second one comes before there is an answer to the first.
        for sig in ["e:t3", "e:t4"] {
            newer.part.sig = sig.into();
            let staged = stage_update(&project, std::slice::from_ref(&newer), &unsaved).await;
            let staged = staged.unwrap();
            assert!(mesh() != has);
            if sig == "e:t4" {
                undo(&staged.swaps).await;
                assert!(mesh() == has);
            }
        }
        // Closed without saving: what its file has.
        let staged = stage_update(&project, &[newer], &none).await.unwrap();
        undo(&staged.swaps).await;
        assert!(mesh() == saved);
    }

    #[tokio::test]
    async fn the_mesh_of_the_saved_project_is_kept_through_many_unsaved_updates() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, mut new) = with_update(&dir.0, &tool).await;
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let saved = mesh();
        let mut unsaved = link::Unsaved::new();
        for n in 2..=6 {
            new.part.sig = format!("e:t{n}");
            let one = std::slice::from_ref(&new);
            let open = InOpen::Taken(unsaved.clone());
            let taken = stage_update(&project, one, &open).await.unwrap();
            let swap = taken.swaps[0].clone();
            unsaved.insert(swap.link, swap.entry);
        }
        let kept = project.with_file_name(".onslicer").join("prev");
        assert!(listing(&kept).len() <= KEEP_OLD + 1);
        // Closed without saving, and the next update is not taken either.
        new.part.sig = "e:t7".into();
        let staged = stage_update(&project, &[new], &InOpen::default()).await;
        undo(&staged.unwrap().swaps).await;
        assert!(mesh() == saved);
    }

    /// After an undo the open project has an older mesh than its folder.
    #[test]
    fn only_our_own_header_names_a_revision() {
        let mesh = |header: &str| format!("{header:<80}rest").into_bytes();
        let ours = mesh("onslicer/1 l=l_a s=0123456789abcdef h=00");
        assert_eq!(revision_of(&ours, "l_a"), Some("0123456789abcdef"));
        assert_eq!(revision_of(&ours, "l_b"), None);
        assert_eq!(revision_of(&ours[..60], "l_a"), None);
        for other in [
            "",
            "solid part",
            "onslicer/1 l=l_a s=",
            "onslicer/1 l=l_a s=0123 h=00",
            "onslicer/1 l=l_a s=../../../../abcd h=00",
        ] {
            assert_eq!(revision_of(&mesh(other), "l_a"), None, "{other}");
        }
    }

    #[tokio::test]
    async fn a_mesh_is_kept_under_its_own_revision() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, second) = with_update(&dir.0, &tool).await;
        let (cache, fake) = (dir.0.join("cache"), Fake::new());
        let source = second.part.source().clone();
        let mut versions = vec![];
        for n in 2..=7u8 {
            fake.change(
                &format!("mid{n}"),
                &[("e1", &format!("t{n}"))],
                f32::from(n),
            );
            let s = state(&fake, &cache, &n.to_string()).await;
            let export = pinned::export(&fake, &cache, &source, &s).await.unwrap();
            let mut version = change(&second.link, &NewPart::new(export, &s));
            // The cache only keeps the newest ones.
            let file = dir.0.join(format!("{n}.stl"));
            std::fs::copy(&version.part.pinned.file, &file).unwrap();
            version.part.pinned.file = file;
            versions.push(version);
        }
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let first = read_data(&project).unwrap().unwrap()["links"].take();
        let first = first.as_array().unwrap().clone();
        let has = |entry: &Value| {
            let mut links = first.clone();
            links[0] = entry.clone();
            InOpen::Told(links, [].into())
        };
        let take = async |version: &Change, open: &InOpen| {
            let staged = stage_update(&project, std::slice::from_ref(version), open).await;
            staged.unwrap()
        };
        let kept = project.with_file_name(".onslicer").join("prev");
        let honest = || {
            for name in listing(&kept) {
                let bytes = std::fs::read(kept.join(&name)).unwrap();
                let header = String::from_utf8_lossy(&bytes[..80]).into_owned();
                let sig = name.split('.').nth(1).unwrap();
                assert!(header.contains(&format!(" s={sig} ")), "{name}: {header}");
            }
        };

        // Taken, undone, the next one declined, redone, the next one declined.
        let saved = mesh();
        let taken = take(&versions[0], &has(&first[0])).await;
        let (second, has_second) = (taken.links[0].clone(), mesh());
        undo(&take(&versions[1], &has(&first[0])).await.swaps).await;
        assert!(mesh() == saved);
        undo(&take(&versions[2], &has(&second)).await.swaps).await;
        assert!(mesh() == has_second);
        honest();

        // Five that were taken, and back to the first of them, which is not
        // kept any more: then at least nothing changes.
        let mut open = second.clone();
        for version in &versions[1..5] {
            open = take(version, &has(&open)).await.links[0].clone();
        }
        let sixth = mesh();
        undo(&take(&versions[5], &has(&second)).await.swaps).await;
        assert!(mesh() == sixth);
        honest();
        assert!(listing(&kept).len() <= KEEP_OLD + 1);
    }

    /// The program around the page takes the entry as a whole, also a list in it
    /// that nobody reads.
    #[tokio::test]
    async fn an_open_project_gets_the_whole_link_back() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let bind = json!({ "guids": ["g1"], "object_names": [], "pieces": [], "not_this": ["g9"] });
        rewrite(&project, LINK_ENTRY, |text| {
            let mut data: Value = serde_json::from_str(&text).unwrap();
            data["links"][0]["bind"] = bind.clone();
            data.to_string()
        });
        let saved = read_data(&project).unwrap().unwrap()["links"].take();
        let told = InOpen::Told(saved.as_array().unwrap().clone(), [].into());
        for open in [InOpen::default(), told] {
            let staged = stage_update(&project, std::slice::from_ref(&new), &open).await;
            let staged = staged.unwrap();
            assert_eq!(staged.links[0]["bind"], bind);
            undo(&staged.swaps).await;
        }
    }

    #[tokio::test]
    async fn new_links_are_made_from_what_the_open_project_says() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let mut says = read_data(&project).unwrap().unwrap()["links"].take();
        says[0]["bind"] = json!({ "guids": ["g1"], "not_this": ["g9"] });
        says[0]["source"]["part_name"] = json!("a\nb");
        let says = says.as_array().unwrap().clone();
        let open = InOpen::Told(says.clone(), [].into());
        let staged = stage_update(&project, std::slice::from_ref(&new), &open).await;
        let staged = staged.unwrap();
        assert_eq!(staged.links[0]["bind"], says[0]["bind"]);
        assert_eq!(staged.links[0]["source"]["part_name"], "a b");
        undo(&staged.swaps).await;

        // The user deleted the first part and did not save that yet.
        let parts = parts(&dir.0.join("other"), &sources("e1", &["JHD", "JFD"])).await;
        for (without, added) in [(vec![], 0), (vec![new.link.clone()], 1)] {
            let without = without.into_iter().collect();
            let open = InOpen::Told(says.clone(), without);
            let staged = stage_add(&tool, &project, &parts, PER_PART, &open).await;
            let staged = staged.unwrap();
            assert_eq!(
                (staged.staged.links.len(), staged.present.len()),
                (added, 2 - added)
            );
            undo(&staged.staged.swaps).await;
        }
    }

    #[tokio::test]
    async fn a_project_that_is_open_in_another_window_keeps_its_mesh() {
        let dir = TempDir::new();
        let mut tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let mesh = project.with_file_name("JHD.stl");
        // The other window took this and did not save it.
        let one = std::slice::from_ref(&new);
        stage_update(&project, one, &InOpen::default())
            .await
            .unwrap();
        let taken = std::fs::read(&mesh).unwrap();
        tool.open = true;
        *tool.answers.lock().unwrap() = vec![(5, json!({}))];
        let mut newer = new.clone();
        newer.part.sig = "e:t3".into();
        let done = update(&tool, &project, &[newer], &Answers::default()).await;
        assert_eq!(done.unwrap().outcome, Outcome::Open);
        assert!(std::fs::read(&mesh).unwrap() == taken);
    }

    #[tokio::test]
    async fn a_question_about_a_project_that_was_saved_since_is_not_asked() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, new) = with_update(&dir.0, &tool).await;
        let asks = |saved: bool| {
            let moved = json!([{ "mesh_file": "JHD.stl" }]);
            let answer = json!({ "decision": { "moved": moved }, "saved_by_others": saved });
            (4, answer)
        };
        let one = std::slice::from_ref(&new);
        for (saved, asked) in [(vec![true, false], true), (vec![true, true], false)] {
            *tool.answers.lock().unwrap() = saved.into_iter().map(asks).collect();
            let done = update(&tool, &project, one, &Answers::default()).await;
            let outcome = done.unwrap().outcome;
            assert_eq!(matches!(outcome, Outcome::Moved { .. }), asked);
            assert_eq!(outcome == Outcome::Changed, !asked);
        }
    }

    #[tokio::test]
    async fn parts_that_were_added_before_the_tool_was_stopped_keep_their_mesh() {
        for (code, stays) in [
            (STOPPED_BEFORE, false),
            (STOPPED_AFTER, true),
            (STOPPED_AND_AWAY, true),
        ] {
            let dir = TempDir::new();
            let mut tool = FakeTool::default();
            let cache = dir.0.join("cache");
            let new = parts(&cache, &sources("e1", &["JHD", "JFD"])).await;
            let made = create(&tool, &dir.0, "box", &dir.0, &new[..1], PER_PART).await;
            let project = made.unwrap().path.unwrap();
            let stop = async |tool: &FakeTool, parts: &[NewPart]| {
                *tool.answers.lock().unwrap() = vec![(code, json!({}))];
                assert!(add(tool, &project, parts, PER_PART).await.is_err());
                let _ = std::fs::rename(away(&project), &project);
            };
            stop(&tool, &new).await;
            assert_eq!(linked(&project).links.len() == 2, stays);
            assert_eq!(project.with_file_name("JFD.stl").is_file(), stays);

            // Again after the user deleted it. Its old link is still there.
            tool.deleted = vec!["JHD.stl".into()];
            stop(&tool, &new[..1]).await;
            let again = project.with_file_name("JHD 2.stl").is_file();
            assert_eq!(again, stays, "{code}");
        }
    }

    #[tokio::test]
    async fn a_tool_that_is_stopped_after_writing_leaves_the_new_mesh() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, change) = with_update(&dir.0, &tool).await;
        let mesh = || std::fs::read(project.with_file_name("JHD.stl")).unwrap();
        let old = mesh();
        let saved = std::fs::read(&project).unwrap();
        for (code, stays) in [
            (STOPPED_BEFORE, true),
            (STOPPED_AND_AWAY, false),
            (STOPPED_AFTER, false),
        ] {
            std::fs::write(&project, &saved).unwrap();
            std::fs::write(project.with_file_name("JHD.stl"), &old).unwrap();
            *tool.answers.lock().unwrap() = vec![(code, json!({}))];
            let one = std::slice::from_ref(&change);
            let stopped = update(&tool, &project, one, &Answers::default()).await;
            assert!(stopped.is_err());
            assert_eq!(mesh() == old, stays, "{code}");
        }
    }

    #[tokio::test]
    async fn parts_for_an_open_project_leave_its_file_alone() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let cache = dir.0.join("cache");
        let new = parts(&cache, &sources("e1", &["JHD", "JFD"])).await;
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &dir.0, &new[..1], PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let before = std::fs::read(&project).unwrap();
        let added = stage_add(&tool, &project, &new, PER_PART, &InOpen::default())
            .await
            .unwrap();
        assert_eq!(added.present, ["JHD"]);
        assert_eq!((added.copies, added.one_object), (vec![1], None));
        assert_eq!(added.staged.links[0]["mesh_file"], "JFD.stl");
        assert!(std::fs::read(&project).unwrap() == before);
        let mesh = project.with_file_name("JFD.stl");
        assert!(mesh.is_file());
        // The project that is open has it, although its file does not say so.
        let swap = added.staged.swaps[0].clone();
        let has = InOpen::Taken([(swap.link, swap.entry)].into());
        let again = stage_add(&tool, &project, &new, PER_PART, &has)
            .await
            .unwrap();
        assert_eq!(again.present, ["JHD", "JFD"]);
        assert!(again.staged.swaps.is_empty());
        undo(&added.staged.swaps).await;
        assert!(!mesh.exists());
    }

    #[tokio::test]
    async fn a_part_that_was_deleted_can_be_added_again() {
        let dir = TempDir::new();
        let mut tool = FakeTool::default();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &dir.0, &new, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let ids = || -> Vec<_> { linked(&project).links.into_iter().map(|l| l.id).collect() };
        let before = ids();
        tool.deleted = vec!["JHD.stl".into()];
        std::fs::remove_file(project.with_file_name("JHD.stl")).unwrap();
        let staged = stage_add(&tool, &project, &new, PER_PART, &InOpen::default())
            .await
            .unwrap();
        assert_eq!(staged.present, ["JFD"]);
        assert_eq!(staged.staged.links.len(), 1);
        // The slicer refuses a name that any of its links has, also without
        // the file beside the project.
        assert_eq!(staged.staged.links[0]["mesh_file"], "JHD 2.stl");
        undo(&staged.staged.swaps).await;
        assert_eq!(ids(), before);

        // A deleted part that is not asked for keeps its link.
        let other = add(&tool, &project, &new[1..], PER_PART).await.unwrap();
        assert_eq!((other.added, ids()), (0, before.clone()));

        let done = add(&tool, &project, &new, PER_PART).await.unwrap();
        assert_eq!((done.added, done.present), (1, vec!["JFD".to_string()]));
        let after = ids();
        assert_eq!((after.len(), &after[0]), (2, &before[1]));
        assert!(!before.contains(&after[1]));
    }

    /// Waits for contract 7 of the project tool. Parts that the user said no to are still on
    /// the plate when the link gets a new part, and nobody asks about them again. Ruled for
    /// that contract: a closed project gets the answers from here, an open one from the
    /// program that has it.
    #[tokio::test]
    async fn a_new_link_keeps_the_answers_about_parts_that_are_not_its_own() {
        let dir = TempDir::new();
        let mut tool = FakeTool::default();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
        let made = create(&tool, &dir.0.join("lib"), "box", &dir.0, &new, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let mut data = read_data(&project).unwrap().unwrap();
        let old =
            |guid: &str, reason: &str| json!({ "guid": guid, "name": "JHD.stl", "reason": reason });
        let answered = [old("g1", "answered-no"), old("g2", "not-linked")];
        let left = json!([answered[0], old("g3", "not-clear"), answered[1]]);
        let bind = &mut data["links"][0]["bind"];
        *bind = json!({
            "guids": ["g8"], "object_names": ["box"], "pieces": [{ "guid": "g9" }],
            "not_this": ["g1", "g2"], "left": left, "no_part": true,
        });
        let link = data["links"][0].clone();
        write_zip(&project, &[(LINK_ENTRY, data.to_string().as_bytes())]);
        tool.deleted = vec!["JHD.stl".into()];

        // The program around an open project does it, as it knows what the user has undone.
        let without = [link["id"].as_str().unwrap().to_string()].into();
        for open in [InOpen::default(), InOpen::Told(vec![link.clone()], without)] {
            let staged = stage_add(&tool, &project, &new, PER_PART, &open).await;
            let staged = staged.unwrap().staged;
            let bind = &staged.links[0]["bind"];
            for key in ["not_this", "left", "no_part"] {
                assert!(bind.get(key).is_none(), "{key} {open:?}");
            }
            undo(&staged.swaps).await;
        }
        add(&tool, &project, &new, PER_PART).await.unwrap();
        let data = read_data(&project).unwrap().unwrap();
        assert_eq!(data["links"].as_array().unwrap().len(), 1);
        let bind = &data["links"][0]["bind"];
        assert_eq!(bind["not_this"], json!(["g1", "g2"]));
        assert_eq!(bind["left"], json!(answered));
        assert!(bind.get("no_part").is_none());
        for of_the_old in ["g8", "g9"] {
            assert!(!bind.to_string().contains(of_the_old), "{of_the_old}");
        }
    }

    /// Waits for contract 7 of the project tool, as the test above. Each answer is about a
    /// part, so those of all old links count, and for a part in both the first one. An open
    /// question is no answer. A part is named by its guid, or by its id when it has none, and
    /// capital letters make no other name.
    #[tokio::test]
    async fn a_new_link_keeps_the_answers_of_all_old_ones_that_it_replaces() {
        let old =
            |guid: &str, reason: &str| json!({ "guid": guid, "name": "JHD.stl", "reason": reason });
        let by_id =
            |id: &str, reason: &str| json!({ "id": id, "name": "JHD.stl", "reason": reason });
        let first = json!([
            old("g3", "unanswered"),
            old("g1", "answered-no"),
            old("g2", "answered-no"),
            by_id("7a", "answered-no")
        ]);
        let second = json!([
            old("G2", "not-linked"),
            by_id("7A", "not-linked"),
            old("g3", "not-linked"),
            old("g4", "unanswered")
        ]);
        let both = json!([first[1], first[2], first[3], second[2]]);
        let none = json!([old("g4", "unanswered")]);
        for (lefts, wanted) in [([&first, &second], Some(both)), ([&none, &none], None)] {
            let dir = TempDir::new();
            let mut tool = FakeTool::default();
            let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
            let made = create(&tool, &dir.0.join("lib"), "box", &dir.0, &new, PER_PART).await;
            let project = made.unwrap().path.unwrap();
            let mut data = read_data(&project).unwrap().unwrap();
            let links = data["links"].as_array_mut().unwrap();
            let mut twin = links[0].clone();
            twin["id"] = json!("l_twin");
            links.push(twin);
            for (link, left) in links.iter_mut().zip(lefts) {
                link["bind"] = json!({ "guids": [], "pieces": [], "left": left });
            }
            write_zip(&project, &[(LINK_ENTRY, data.to_string().as_bytes())]);
            tool.deleted = vec!["JHD.stl".into()];
            add(&tool, &project, &new, PER_PART).await.unwrap();
            let data = read_data(&project).unwrap().unwrap();
            assert_eq!(data["links"].as_array().unwrap().len(), 1);
            assert_eq!(data["links"][0]["bind"].get("left"), wanted.as_ref());
        }
    }

    /// Waits for contract 7 of the project tool, as the test above.
    #[tokio::test]
    async fn each_new_link_keeps_only_the_answers_of_its_own_old_one() {
        let dir = TempDir::new();
        let mut tool = FakeTool::default();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let made = create(&tool, &dir.0.join("lib"), "box", &dir.0, &new, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        let mut data = read_data(&project).unwrap().unwrap();
        for link in data["links"].as_array_mut().unwrap() {
            let guid = format!("no to {}", link["source"]["part_id"].as_str().unwrap());
            let left = json!([{ "guid": guid, "name": "x.stl", "reason": "answered-no" }]);
            link["bind"] = json!({ "guids": [], "pieces": [], "not_this": [guid], "left": left });
        }
        write_zip(&project, &[(LINK_ENTRY, data.to_string().as_bytes())]);
        tool.deleted = vec!["JHD.stl".into(), "JFD.stl".into()];
        // In the other order than the old links.
        let mut again = new;
        again.reverse();
        add(&tool, &project, &again, PER_PART).await.unwrap();
        let data = read_data(&project).unwrap().unwrap();
        let links = data["links"].as_array().unwrap();
        assert_eq!(links.len(), 2);
        for link in links {
            let guid = format!("no to {}", link["source"]["part_id"].as_str().unwrap());
            assert_eq!(link["bind"]["not_this"], json!([guid]));
            assert_eq!(link["bind"]["left"][0]["guid"], json!(guid));
        }
    }

    #[tokio::test]
    async fn an_open_project_gets_files_and_links_and_can_give_them_back() {
        let dir = TempDir::new();
        let tool = FakeTool::default();
        let (project, change) = with_update(&dir.0, &tool).await;
        let mesh = project.with_file_name("JHD.stl");
        let before = (
            std::fs::read(&mesh).unwrap(),
            std::fs::read(&project).unwrap(),
        );
        let staged = stage_update(&project, &[change], &InOpen::default())
            .await
            .unwrap();
        assert_eq!(staged.swaps[0].file, mesh);
        assert_eq!(staged.links[0]["applied"]["sig"], "e:t2");
        assert_ne!(std::fs::read(&mesh).unwrap(), before.0);
        assert!(std::fs::read(&project).unwrap() == before.1);
        undo(&staged.swaps).await;
        assert!(std::fs::read(&mesh).unwrap() == before.0);
    }

    #[test]
    fn a_project_file_cannot_name_files_elsewhere() {
        assert!(plain_name("lid - wall 2 mm.stl").is_ok());
        for bad in [
            "../x.stl", "/x.stl", "a\\b.stl", "C:x.stl", ".stl", "x.exe", "",
        ] {
            assert!(plain_name(bad).is_err(), "{bad}");
        }
        assert!(plain_id("l_abc234").is_ok());
        assert!(plain_id("../l").is_err() && plain_id("").is_err());
    }

    /// With the real tool: `ONSLICER_CLI` and `ONSLICER_TEMPLATE` (any project
    /// saved by Bambu Studio).
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_makes_a_project() {
        let tool = crate::tool::Cli::find().unwrap();
        let template = PathBuf::from(std::env::var_os("ONSLICER_TEMPLATE").unwrap());
        let dir = TempDir::new();
        let new = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let lib = dir.0.join("lib");
        let made = create(&tool, &lib, "box", &template, &new, PER_PART).await;
        let made = made.unwrap();
        assert!(matches!(made.outcome, Outcome::Done { .. }), "{made:?}");
        let project = made.path.unwrap();
        let p = linked(&project);
        assert_eq!((p.links.len(), p.unreadable), (2, 0));
        for (link, part) in p.links.iter().zip(&new) {
            assert_eq!(link.sig.as_deref(), Some(part.sig.as_str()));
            // Both programs hash the mesh the same way.
            assert_eq!(link.fp_cad.as_ref(), Some(&part.pinned.export.fp.cad));
        }

        // And takes an update of the first part, twice.
        for (tab, size) in [("t2", 5.1), ("t3", 5.2)] {
            let fake = Fake::new();
            fake.change(tab, &[("e1", tab)], size);
            let cache = dir.0.join("cache");
            let s = state(&fake, &cache, tab).await;
            let source = sources("e1", &["JHD"]).remove(0);
            let new = pinned::export(&fake, &cache, &source, &s).await.unwrap();
            let change = change(&p.links[0].id, &NewPart::new(new, &s));
            let done = update(
                &tool,
                &project,
                std::slice::from_ref(&change),
                &Answers::default(),
            )
            .await
            .unwrap();
            assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
            let now = linked(&project);
            assert_eq!(now.links[0].sig, Some(format!("e:{tab}")));
            assert_eq!(
                now.links[0].fp_cad.as_ref(),
                Some(&change.part.pinned.export.fp.cad)
            );
            assert_eq!(now.links[1].sig, p.links[1].sig);
        }
    }

    /// Needs contract 2.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_adds_parts_and_groups_them() {
        let tool = crate::tool::Cli::find().unwrap();
        let template = PathBuf::from(std::env::var_os("ONSLICER_TEMPLATE").unwrap());
        let dir = TempDir::new();
        let cache = dir.0.join("cache");
        let first = parts(&cache, &sources("e1", &["JHD"])).await;
        let made = create(&tool, &dir.0, "box", &template, &first, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        // One that is there already, and one that is not.
        let both = parts(&cache, &sources("e1", &["JHD", "JFD"])).await;
        let done = add(&tool, &project, &both, PER_PART).await.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.added, done.present.len()), (1, 1));
        let group = parts(&cache, &sources("e2", &["JHD", "JFD"])).await;
        let one = ObjectLayout::OneObject;
        let done = add(&tool, &project, &group, one).await.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!(linked(&project).links.len(), 4);

        let (code, seen) = tool
            .run(vec!["inspect".into(), project.clone().into()])
            .await
            .unwrap();
        assert_eq!(code, 0, "{seen}");
        let objects = seen["objects"].as_array().unwrap();
        let sizes: Vec<_> = objects
            .iter()
            .map(|o| o["parts"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, [1, 1, 2]);
        for link in seen["links"].as_array().unwrap() {
            assert_eq!(link["parts"].as_array().unwrap().len(), 1, "{link}");
        }

        // A part inside the group takes an update of its own.
        let fake = Fake::new();
        fake.change("t2", &[("e2", "t2")], 5.1);
        let s = state(&fake, &cache, "t2").await;
        let source = sources("e2", &["JFD"]).remove(0);
        let new = pinned::export(&fake, &cache, &source, &s).await.unwrap();
        let links = linked(&project).links;
        let change = change(&links[3].id, &NewPart::new(new, &s));
        let done = update(&tool, &project, &[change], &Answers::default()).await;
        let done = done.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        let sigs: Vec<_> = linked(&project)
            .links
            .iter()
            .map(|l| l.sig.clone())
            .collect();
        assert_eq!(sigs[3].as_deref(), Some("e:t2"));
        assert_eq!(sigs[2], links[2].sig);
    }

    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_adds_a_deleted_part_again() {
        let tool = crate::tool::Cli::find().unwrap();
        let template = PathBuf::from(std::env::var_os("ONSLICER_TEMPLATE").unwrap());
        let dir = TempDir::new();
        let both = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let mut made = vec![];
        for (name, part) in ["a", "b"].iter().zip(both.chunks(1)) {
            let done = create(&tool, &dir.0, name, &template, part, PER_PART).await;
            made.push(done.unwrap().path.unwrap());
        }
        // What is left after deleting: the link of a part that is not there.
        let mut data = read_data(&made[0]).unwrap().unwrap();
        let other = read_data(&made[1]).unwrap().unwrap();
        let links = data["links"].as_array_mut().unwrap();
        links.push(other["links"][0].clone());
        let (id, file) = (links[0]["id"].clone(), dir.0.join("links.json"));
        json_file(&file, &data).await.unwrap();
        let mut args: Vec<OsString> = vec!["update".into(), made[0].clone().into()];
        args.extend(["--link-data".into(), file.into(), "--part".into()]);
        let inspect = || tool.run(vec!["inspect".into(), made[0].clone().into()]);
        let named = target(&inspect().await.unwrap().1, id.as_str().unwrap()).parts;
        args.push(part_arg(&named[0], &made[0].with_file_name("JHD.stl")));
        let (code, said) = tool.run(args).await.unwrap();
        assert!(matches!(code, 0 | 6), "{said}");
        let states = |seen: Value| -> Vec<Value> {
            let links = seen["links"].as_array().unwrap();
            links.iter().map(|l| l["state"].clone()).collect()
        };
        assert_eq!(states(inspect().await.unwrap().1), ["applied", "no-part"]);

        let done = add(&tool, &made[0], &both, PER_PART).await.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.added, done.present), (1, vec!["JHD".to_string()]));
        assert_eq!(states(inspect().await.unwrap().1), ["applied", "applied"]);
    }

    /// On a cut project: `ONSLICER_SAMPLE`, the folder
    /// `tests/onslicer/project/sample` of the slicer's repo.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_asks_about_a_cut_part() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let dir = TempDir::new();
        let (project, mesh) = (dir.0.join("cut.3mf"), dir.0.join("part.stl"));
        let fresh = || {
            std::fs::copy(sample.join("cut.3mf"), &project).unwrap();
            std::fs::copy(sample.join("part.stl"), &mesh).unwrap();
        };
        // The mesh of the sample in place of an exported one.
        let made = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
        let to = |which: &str| {
            let mut part = made[0].clone();
            part.pinned.file = sample.join(which).join("part.stl");
            let bytes = std::fs::read(&part.pinned.file).unwrap();
            part.pinned.export.fp = crate::mesh::fingerprint(&bytes).unwrap();
            change("l_0", &part)
        };
        let large = to("large");
        // The one beside the project says in its header whose it is.
        let same_mesh = |as_in: &Path| {
            let of = |file: &Path| crate::mesh::fingerprint(&std::fs::read(file).unwrap());
            of(&mesh) == of(&as_in.join("part.stl"))
        };
        let run = |change: &Change, when_unsure: Option<&'static str>| {
            let mut answers: Answers =
                serde_json::from_value(json!({ "whenUnsure": when_unsure })).unwrap();
            let (tool, project, change) = (&tool, &project, [change.clone()]);
            async move {
                if when_unsure.is_some() {
                    answers.project_state = project_state(project, &change).await;
                }
                update(tool, project, &change, &answers).await.unwrap()
            }
        };

        fresh();
        let asked = run(&large, None).await;
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        assert_eq!(parts[0].mesh_file, "part.stl");
        assert!(same_mesh(&sample), "nothing changed yet");

        let skipped = run(&large, Some("skip")).await;
        assert_eq!((skipped.updated, skipped.skipped), (0, 1), "{skipped:?}");
        assert!(matches!(skipped.outcome, Outcome::Done { .. }));
        assert!(same_mesh(&sample), "left as it was");

        let applied = run(&large, Some("apply")).await;
        assert_eq!((applied.updated, applied.skipped), (1, 0), "{applied:?}");
        assert!(matches!(applied.outcome, Outcome::Done { .. }));
        assert!(same_mesh(&sample.join("large")));

        fresh();
        let moved = run(&to("moved"), None).await;
        assert!(matches!(moved.outcome, Outcome::Moved { .. }), "{moved:?}");
        assert!(same_mesh(&sample));

        // For the picture beside a warning: the cut goes through the mesh that is new, also
        // when the part lies elsewhere in it.
        let mut places = vec![];
        for (mesh, answers) in [
            ("large", json!({ "whenUnsure": "apply" })),
            ("moved", json!({ "whenMoved": "stay" })),
            ("moved", json!({ "whenMoved": "follow" })),
        ] {
            fresh();
            let change = [to(mesh)];
            let mut answers: Answers = serde_json::from_value(answers).unwrap();
            answers.project_state = project_state(&project, &change).await;
            let done = update(&tool, &project, &change, &answers).await.unwrap();
            assert_eq!(done.updated, 1, "{done:?}");
            assert_eq!(done.cuts.is_empty(), done.warnings.is_empty(), "{done:?}");
            for shown in done.cuts {
                let kept = crate::link::read_kept_mesh(&project, &shown.link, Some(&shown.sig));
                goes_through(shown.plane.as_ref().unwrap(), &kept.unwrap().unwrap());
                places.push(shown.plane.unwrap().offset);
            }
        }
        assert_eq!(places.len(), 2, "{places:?}");
    }

    fn goes_through(plane: &Plane, mesh: &[u8]) {
        let sides = corners(mesh).map(|p| {
            let at: f64 = (0..3).map(|k| plane.normal[k] * p[k]).sum();
            at > plane.offset
        });
        let out = sides.filter(|out| *out).count();
        let all = corners(mesh).count();
        assert!(out > 0 && out < all, "{out} of {all}: {plane:?}");
    }

    /// On `readings.3mf` and `readings-likely.3mf` of `ONSLICER_SAMPLE`: a bar
    /// that was cut without a record, so the cut can be read in two ways.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_takes_the_reading_the_user_chose() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let dir = TempDir::new();
        let (project, mesh) = (dir.0.join("bar.3mf"), dir.0.join("part.stl"));
        let made = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
        let to = |file: PathBuf| {
            let mut part = made[0].clone();
            part.pinned.export.fp =
                crate::mesh::fingerprint(&std::fs::read(&file).unwrap()).unwrap();
            part.pinned.file = file;
            [change("l_0", &part)]
        };
        let before = to(sample.join("readings/part.stl"));
        let longer = to(sample.join("readings/longer/part.stl"));
        for (name, likely) in [("readings", None), ("readings-likely", Some(1))] {
            let mut results = vec![];
            for n in [1, 2] {
                std::fs::copy(sample.join(format!("{name}.3mf")), &project).unwrap();
                std::fs::copy(sample.join("readings/part.stl"), &mesh).unwrap();
                let old = std::fs::read(&mesh).unwrap();
                // Its link names no part of Onshape, so it is only read raw.
                let sig = || {
                    let data = read_data(&project).unwrap().unwrap();
                    data["links"][0]["applied"]["sig"].clone()
                };
                let asked = update(&tool, &project, &longer, &Answers::default()).await;
                let asked = asked.unwrap();
                let Outcome::Unsure { parts } = &asked.outcome else {
                    panic!("{asked:?}");
                };
                assert!(parts[0].unclear && parts[0].link == "l_0", "{parts:?}");
                let offered: Vec<_> = parts[0].readings.iter().map(|r| r.n).collect();
                assert_eq!(offered, [1, 2]);
                let first = parts[0].readings.iter().find(|r| r.likely).map(|r| r.n);
                assert_eq!(first, likely);
                // For the pictures: each cut goes through the mesh that the project keeps.
                let kept = crate::link::read_kept_mesh(&project, "l_0", Some("e:1"))
                    .unwrap()
                    .unwrap();
                assert!(kept == old);
                for reading in &parts[0].readings {
                    goes_through(&reading.planes[0], &kept);
                }

                let careful = update(&tool, &project, &longer, &Answers::careful()).await;
                let careful = careful.unwrap();
                assert_eq!((careful.updated, careful.skipped), (0, 1), "{careful:?}");
                assert!(std::fs::read(&mesh).unwrap() == old);
                assert_eq!(sig(), "e:1", "left as it was");
                let asked = update(&tool, &project, &longer, &Answers::default()).await;
                let asked = asked.unwrap();

                let answers = Answers {
                    readings: vec![Chosen {
                        link: "l_0".into(),
                        n,
                    }],
                    project_state: asked.project_state,
                    ..Answers::default()
                };
                let done = update(&tool, &project, &longer, &answers).await.unwrap();
                assert_eq!((done.updated, done.skipped), (1, 0), "{done:?}");
                assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
                assert_ne!(sig(), "e:1");
                // And the one that was taken goes through the new one, at the place chosen.
                let [shown] = &done.cuts[..] else {
                    panic!("{done:?}");
                };
                let now = crate::link::read_kept_mesh(&project, "l_0", Some(&shown.sig));
                let plane = shown.plane.as_ref().unwrap();
                goes_through(plane, &now.unwrap().unwrap());
                let chosen = &parts[0].readings[n as usize - 1].planes[0];
                assert!(
                    (plane.offset.abs() - chosen.offset.abs()).abs() < 0.01,
                    "{plane:?}"
                );
                results.push(std::fs::read(&project).unwrap());
                // The project keeps the answer.
                let next = update(&tool, &project, &before, &Answers::default()).await;
                let next = next.unwrap();
                assert!(matches!(next.outcome, Outcome::Done { .. }), "{next:?}");
                assert_eq!(next.updated, 1);
            }
            assert!(results[0] != results[1], "they are different cuts");
        }
    }

    /// On `split*.3mf` of `ONSLICER_SAMPLE`: a part that was split into its
    /// bodies, and gets one more.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_updates_split_parts() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let made = |dir: &Path| dir.join("cache");
        for (name, beside, works) in [
            ("split", true, true),
            ("split-not-recorded", true, true),
            // Its own copy is enough.
            ("split-not-recorded", false, true),
            ("split-no-source", true, true),
            ("split-no-source", false, false),
        ] {
            let dir = TempDir::new();
            let (project, mesh) = (dir.0.join("split.3mf"), dir.0.join("part.stl"));
            std::fs::copy(sample.join(format!("{name}.3mf")), &project).unwrap();
            if beside {
                std::fs::copy(sample.join("split/part.stl"), &mesh).unwrap();
            }
            let mut part = parts(&made(&dir.0), &sources("e1", &["JHD"])).await[0].clone();
            part.pinned.file = sample.join("split/added/part.stl");
            let new = std::fs::read(&part.pinned.file).unwrap();
            part.pinned.export.fp = crate::mesh::fingerprint(&new).unwrap();
            let before = std::fs::read(&project).unwrap();
            let change = [change("l_0", &part)];
            let done = update(&tool, &project, &change, &Answers::default()).await;
            let done = done.unwrap();
            let changed = std::fs::read(&project).unwrap() != before;
            assert_eq!(changed, works, "{name} {beside}: {done:?}");
            // Nothing was cut.
            assert_eq!(done.cuts, [], "{name} {beside}");
            match done.outcome {
                Outcome::Done { .. } if works => {
                    let warnings = &done.warnings;
                    assert!(warnings.iter().any(|w| w.contains("added")), "{warnings:?}");
                }
                Outcome::Refused { reasons } if !works => {
                    assert!(reasons[0].contains("is missing"), "{reasons:?}");
                }
                other => panic!("{name} {beside}: {other:?}"),
            }
        }
    }

    /// The link has the new revision then, so only its note tells of the piece.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_notes_a_piece_that_stays_old() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let sample = sample.join("piece-noted");
        let dir = TempDir::new();
        let project = dir.0.join("p.3mf");
        linked_sample(&sample.join("piece-noted.3mf"), &project);
        let new = [new_mesh(&dir.0.join("cache"), "l_0", &sample.join("new/part.stl")).await];
        assert_ne!(linked(&project).links[0].sig, Some(new[0].part.sig.clone()));
        let done = update(&tool, &project, &new, &Answers::default()).await;
        let done = done.unwrap();
        assert_eq!((done.updated, done.skipped), (1, 0), "{done:?}");
        let link = &linked(&project).links[0];
        assert_eq!(link.sig.as_ref(), Some(&new[0].part.sig));
        let left: Vec<_> = link.left.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(left, ["part.stl_7"], "{done:?}");
    }

    /// One body gone and another one new: maybe the same, and maybe not.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_does_not_guess_about_a_replaced_body() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let dir = TempDir::new();
        let (project, mesh) = (dir.0.join("split.3mf"), dir.0.join("part.stl"));
        std::fs::copy(sample.join("split-not-recorded.3mf"), &project).unwrap();
        std::fs::copy(sample.join("split/part.stl"), &mesh).unwrap();
        // Without the body beyond x = 70, the third one.
        let new = std::fs::read(sample.join("split/added/part.stl")).unwrap();
        let x = |t: &&[u8]| f32::from_le_bytes(t[12..16].try_into().unwrap());
        let left: Vec<_> = new[84..].chunks(50).filter(|t| x(t) < 70.0).collect();
        let count = u32::try_from(left.len()).unwrap().to_le_bytes();
        let new = [&new[..80], &count, &left.concat()].concat();
        let mut part = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await[0].clone();
        part.pinned.file = dir.0.join("new.stl");
        part.pinned.export.fp = crate::mesh::fingerprint(&new).unwrap();
        std::fs::write(&part.pinned.file, new).unwrap();
        let change = [change("l_0", &part)];
        let before = (
            std::fs::read(&project).unwrap(),
            std::fs::read(&mesh).unwrap(),
        );
        let same = || {
            let now = (std::fs::read(&project), std::fs::read(&mesh));
            (now.0.unwrap(), now.1.unwrap()) == before
        };
        let ask = |answers: Answers| {
            let (tool, project, change) = (&tool, &project, &change);
            async move { update(tool, project, change, &answers).await.unwrap() }
        };
        let id = |asked: &Updated| {
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{asked:?}");
            };
            assert_eq!(parts[0].replaced[0].part, "part.stl_3");
            assert_eq!(parts[0].replaced[0].size_after.len(), 3);
            assert!(parts[0].backups.is_some());
            parts[0].replaced_id.clone()
        };
        let yes = async |id: String| Answers {
            same_part: [("l_0".to_string(), id)].into(),
            project_state: project_state(&project, &change).await,
            ..Answers::default()
        };
        let seen = id(&ask(Answers::default()).await);
        // An answer to another question.
        let other = seen.chars().rev().collect::<String>();
        assert_ne!(other, seen);
        assert_eq!(id(&ask(yes(other).await).await), seen);
        assert!(same(), "asked again");
        let careful = ask(Answers::careful()).await;
        assert_eq!((careful.updated, careful.skipped), (0, 1), "{careful:?}");
        assert!(!careful.warnings.is_empty());
        assert!(same(), "each write costs a backup, and only some are kept");

        let done = ask(yes(seen).await).await;
        assert_eq!((done.updated, done.skipped), (1, 0), "{done:?}");
        let about = |w: &String| w.starts_with("part.stl_3: ") && w.contains("same part");
        assert!(done.warnings.iter().any(about), "{:?}", done.warnings);
        assert!(!same());
        // As the question says.
        let kept = std::fs::read_dir(dir.0.join(".onslicer/backups")).unwrap();
        let mut kept = kept.map(|f| std::fs::read(f.unwrap().path()).unwrap());
        assert!(kept.any(|f| f == before.0));
    }

    /// Changes one text file inside a project.
    fn rewrite(project: &Path, name: &str, change: impl Fn(String) -> String) {
        use std::io::Read;
        let mut zip = zip::ZipArchive::new(std::fs::File::open(project).unwrap()).unwrap();
        let mut entries = vec![];
        for i in 0..zip.len() {
            let (mut entry, mut bytes) = (zip.by_index(i).unwrap(), vec![]);
            entry.read_to_end(&mut bytes).unwrap();
            let at = entry.name().unwrap().to_string();
            if at == name {
                bytes = change(String::from_utf8(bytes).unwrap()).into_bytes();
            }
            entries.push((at, bytes));
        }
        let entries: Vec<_> = entries.iter().map(|(n, b)| (n.as_str(), &b[..])).collect();
        write_zip(project, &entries);
    }

    /// The user can name any part like a linked one. It is left alone, and said.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_says_which_part_only_has_the_name() {
        let tool = crate::tool::Cli::find().unwrap();
        let template = PathBuf::from(std::env::var_os("ONSLICER_TEMPLATE").unwrap());
        let (dir, fake) = (TempDir::new(), Fake::new());
        let (cache, from) = (dir.0.join("cache"), sources("e1", &["JHD", "JFD"]));
        let mut both = vec![];
        for (source, (rev, size)) in from.iter().zip([("t1", 5.0), ("t2", 9.0)]) {
            fake.change(rev, &[("e1", rev)], size);
            let s = state(&fake, &cache, rev).await;
            let export = pinned::export(&fake, &cache, source, &s).await.unwrap();
            both.push(NewPart::new(export, &s));
        }
        let made = create(&tool, &dir.0, "box", &template, &both, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        rewrite(&project, "Metadata/model_settings.config", |text| {
            text.replace("JFD", "JHD")
        });
        rewrite(&project, LINK_ENTRY, |text| {
            let mut data: Value = serde_json::from_str(&text).unwrap();
            data["links"].as_array_mut().unwrap().truncate(1);
            data.to_string()
        });
        fake.change("t3", &[("e1", "t3")], 5.5);
        let s = state(&fake, &cache, "t3").await;
        let export = pinned::export(&fake, &cache, &from[0], &s).await.unwrap();
        let new = change(&linked(&project).links[0].id, &NewPart::new(export, &s));
        let done = update(&tool, &project, &[new], &Answers::default())
            .await
            .unwrap();
        assert_eq!(done.updated, 1, "{done:?}");
        let said = |w: &String| w.starts_with("JHD.stl: ") && w.contains("same name");
        assert!(done.warnings.iter().any(said), "{:?}", done.warnings);
    }

    /// An older app saves projects whose parts have no guid.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_updates_the_right_part_without_a_guid() {
        let tool = crate::tool::Cli::find().unwrap();
        let template = PathBuf::from(std::env::var_os("ONSLICER_TEMPLATE").unwrap());
        let dir = TempDir::new();
        let both = parts(&dir.0.join("cache"), &sources("e1", &["JHD", "JFD"])).await;
        let made = create(&tool, &dir.0, "box", &template, &both, PER_PART).await;
        let project = made.unwrap().path.unwrap();
        rewrite(&project, "Metadata/model_settings.config", |text| {
            let mut pieces = text.split(" uuid=\"");
            let first = pieces.next().unwrap().to_string();
            let rest = pieces.map(|p| p.split_once('"').unwrap().1);
            rest.fold(first, |all, p| all + p)
        });

        let links = linked(&project).links;
        let look = async || {
            let (_, seen) = tool
                .run(vec!["inspect".into(), project.clone().into()])
                .await
                .unwrap();
            let hash = |link: &crate::link::Link| {
                let at = seen["links"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|l| l["id"] == link.id.as_str());
                let at = at.unwrap()["parts"][0].clone();
                let object = seen["objects"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|o| o["id"] == at["object_id"]);
                object.unwrap()["parts"][0]["mesh"]["hash"].clone()
            };
            (
                target(&seen, &links[0].id).parts,
                hash(&links[0]),
                hash(&links[1]),
            )
        };
        let (named, one, two) = look().await;
        assert!(named[0].starts_with("part:"), "{named:?}");
        let fake = Fake::new();
        fake.change("mid2", &[("e1", "t2")], 5.5);
        let s = state(&fake, &dir.0.join("cache"), "2").await;
        let export = pinned::export(&fake, &dir.0.join("cache"), &links[0].source, &s).await;
        let new = change(&links[0].id, &NewPart::new(export.unwrap(), &s));
        let done = update(&tool, &project, &[new], &Answers::default())
            .await
            .unwrap();
        assert_eq!(done.updated, 1, "{done:?}");
        let (_, now_one, now_two) = look().await;
        assert!(now_one != one);
        assert_eq!(now_two, two, "the other part has its own mesh");
    }

    /// The mesh beside a project can be older than the one inside.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_goes_by_the_mesh_that_the_project_keeps() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        for (name, file) in [
            ("sample", "bracket.stl"),
            ("split", "part.stl"),
            ("split-not-recorded", "part.stl"),
            ("cut", "part.stl"),
            ("readings", "part.stl"),
        ] {
            let dir = TempDir::new();
            let (project, mesh) = (dir.0.join("p.3mf"), dir.0.join(file));
            std::fs::copy(sample.join(format!("{name}.3mf")), &project).unwrap();
            std::fs::copy(sample.join("large/part.stl"), &mesh).unwrap();
            let made = parts(&dir.0.join("cache"), &sources("e1", &["JHD"])).await;
            let mut part = made[0].clone();
            let new = match name {
                "sample" => None,
                "cut" => Some("moved/part.stl"),
                "readings" => Some("readings/longer/part.stl"),
                _ => Some("split/added/part.stl"),
            };
            if let Some(new) = new {
                part.pinned.file = sample.join(new);
                let new = std::fs::read(&part.pinned.file).unwrap();
                part.pinned.export.fp = crate::mesh::fingerprint(&new).unwrap();
            }
            let change = [change("l_0", &part)];
            let done = update(&tool, &project, &change, &Answers::default()).await;
            let done = done.unwrap();
            // Those that were cut bring up their usual question.
            let asks = matches!(done.outcome, Outcome::Moved { .. } | Outcome::Unsure { .. });
            let cut = matches!(name, "cut" | "readings");
            assert_eq!((done.updated == 1, asks), (!cut, cut), "{name}: {done:?}");
        }
    }

    /// Copies a sample project, and gives its links what they are links to.
    fn linked_sample(from: &Path, project: &Path) {
        std::fs::copy(from, project).unwrap();
        rewrite(project, LINK_ENTRY, |text| {
            let mut data: Value = serde_json::from_str(&text).unwrap();
            let links = data["links"].as_array_mut().unwrap();
            let ids = ["JHD", "JFD"];
            for (link, source) in links.iter_mut().zip(sources("e1", &ids)) {
                let route = crate::source::Route::current();
                link["request_key"] = crate::source::request_key(&source, &route).into();
                link["source"] = serde_json::to_value(source).unwrap();
            }
            data.to_string()
        });
    }

    /// A new version of a linked part with the mesh of a sample.
    async fn new_mesh(cache: &Path, link: &str, mesh: &Path) -> Change {
        let mut part = parts(cache, &sources("e1", &["JHD"])).await.remove(0);
        part.pinned.file = mesh.to_path_buf();
        let bytes = std::fs::read(mesh).unwrap();
        part.pinned.export.fp = crate::mesh::fingerprint(&bytes).unwrap();
        change(link, &part)
    }

    /// The width of each part, in the order of the project.
    async fn widths(tool: &impl Tool, project: &Path) -> Vec<f64> {
        let args = vec!["inspect".into(), project.into()];
        let (_, seen) = tool.run(args).await.unwrap();
        let objects = seen["objects"].as_array().unwrap().iter();
        let all = objects.flat_map(|o| o["parts"].as_array().unwrap());
        all.map(|p| p["mesh"]["size"][0].as_f64().unwrap())
            .collect()
    }

    /// By the name of the part: its corners on the plate and its size.
    async fn places(tool: &impl Tool, project: &Path) -> Vec<(String, Value, Value)> {
        let args = vec!["inspect".into(), project.into()];
        let (_, seen) = tool.run(args).await.unwrap();
        let objects = seen["objects"].as_array().unwrap().iter();
        let all = objects.flat_map(|o| o["parts"].as_array().unwrap());
        let all = all.map(|p| {
            let name = p["name"].as_str().unwrap().to_string();
            (name, p["world"][0].clone(), p["mesh"]["size"].clone())
        });
        all.collect()
    }

    /// On `same-name` of `ONSLICER_SAMPLE`: the linked part was 40 mm wide and
    /// is 52 now. Parts that only have its name are 36 and 48.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_asks_whether_a_part_with_the_name_is_the_linked_one() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap()).join("same-name");
        // The widths before, and after a yes to all.
        type Case = (&'static str, bool, bool, &'static [f64], &'static [f64]);
        let cases: [Case; 4] = [
            (
                "beside-the-linked-part",
                true,
                true,
                &[40.0, 36.0],
                &[52.0, 52.0],
            ),
            ("linked-part-gone", false, true, &[36.0], &[52.0]),
            (
                "linked-part-gone-no-mesh-file",
                false,
                false,
                &[36.0],
                &[52.0],
            ),
            (
                "linked-part-gone-two",
                false,
                true,
                &[36.0, 48.0],
                &[52.0, 52.0],
            ),
        ];
        for (name, bound, known_size, before, after) in cases {
            let cache = TempDir::new();
            let longer = [new_mesh(&cache.0, "l_a", &sample.join("longer/part.stl")).await];
            let shorter = [new_mesh(&cache.0, "l_a", &sample.join("../part.stl")).await];
            let dir = TempDir::new();
            let project = dir.0.join("p.3mf");
            linked_sample(&sample.join(format!("{name}.3mf")), &project);
            let ask = async |answers: Answers| {
                let done = update(&tool, &project, &longer, &answers).await;
                done.unwrap()
            };
            let asked = ask(Answers::default()).await;
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{name}: {asked:?}");
            };
            let named = &parts[0].same_name;
            assert_eq!(
                (parts.len(), named.len()),
                (1, before.len() - usize::from(bound)),
                "{name}"
            );
            for part in named {
                assert_eq!(part.bound, bound, "{name}");
                assert_eq!(!part.size_linked.is_empty(), known_size, "{name}");
            }
            let told = |ids: &[String]| Answers {
                same_name: (ids.iter())
                    .map(|id| Told {
                        link: "l_a".into(),
                        id: id.clone(),
                    })
                    .collect(),
                project_state: asked.project_state.clone(),
                ..Answers::default()
            };
            let ids: Vec<_> = named.iter().map(|n| n.id.clone()).collect();
            let other: Vec<_> = ids.iter().map(|id| id.chars().rev().collect()).collect();
            let again = ask(told(&other)).await;
            assert_eq!(again.outcome, asked.outcome, "{name}: another question");
            assert_eq!(widths(&tool, &project).await, before, "{name}: only asked");

            let done = ask(told(&ids)).await;
            assert!(
                matches!(done.outcome, Outcome::Done { .. }),
                "{name}: {done:?}"
            );
            assert_eq!((done.updated, done.skipped), (1, 0), "{name}");
            assert_eq!(widths(&tool, &project).await, after, "{name}");
            let link = &linked(&project).links[0];
            let taken = longer[0].part.pinned.export.sig.as_str();
            assert_eq!(link.sig.as_deref(), Some(taken), "{name}");
            assert!(project.with_file_name("part.stl").exists(), "{name}");

            // Nobody is asked again.
            let done = update(&tool, &project, &shorter, &Answers::default()).await;
            let done = done.unwrap();
            let asks = matches!(done.outcome, Outcome::Moved { .. } | Outcome::Unsure { .. });
            assert!(!asks, "{name}: {done:?}");
            assert_eq!(done.updated, 1, "{name}");
            assert!(widths(&tool, &project).await.iter().all(|now| *now != 52.0));

            // Without a user such a part is left alone, and the question stays.
            let dir = TempDir::new();
            let project = dir.0.join("p.3mf");
            linked_sample(&sample.join(format!("{name}.3mf")), &project);
            let done = update(&tool, &project, &longer, &Answers::careful()).await;
            let done = done.unwrap();
            assert_eq!(done.updated, usize::from(bound), "{name}: {done:?}");
            assert!(!done.warnings.is_empty(), "{name}");
            let now = widths(&tool, &project).await;
            assert_eq!(now.last(), before.last(), "{name}");
            let asked = update(&tool, &project, &shorter, &Answers::default()).await;
            let asked = asked.unwrap();
            assert!(
                matches!(asked.outcome, Outcome::Unsure { .. }),
                "{name}: {asked:?}"
            );
        }
    }

    /// The linked part gets its new shape while the user has not decided about
    /// another one with its name. Without the linked part there is no rest, and
    /// the tool then changes nothing.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_updates_the_rest_while_a_name_waits() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap()).join("same-name");
        for (name, before, after) in [
            ("beside-the-linked-part", [40.0, 36.0], [52.0, 36.0]),
            ("linked-part-gone-two", [36.0, 48.0], [36.0, 48.0]),
        ] {
            let dir = TempDir::new();
            let project = dir.0.join("p.3mf");
            linked_sample(&sample.join(format!("{name}.3mf")), &project);
            let cache = dir.0.join("cache");
            let new = [new_mesh(&cache, "l_a", &sample.join("longer/part.stl")).await];
            let asked = update(&tool, &project, &new, &Answers::default()).await;
            let asked = asked.unwrap();
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{name}: {asked:?}");
            };
            let bound = parts[0].same_name[0].bound;
            assert_eq!(parts[0].not_now, bound, "{name}");
            assert_eq!(widths(&tool, &project).await, before, "{name}");
            let file = std::fs::read(&project).unwrap();

            let skip = Answers {
                when_unsure: Some("skip".into()),
                project_state: asked.project_state.clone(),
                ..Answers::default()
            };
            let done = update(&tool, &project, &new, &skip).await.unwrap();
            assert!(
                matches!(done.outcome, Outcome::Done { .. }),
                "{name}: {done:?}"
            );
            let counts = (done.updated, done.skipped);
            assert_eq!(counts, if bound { (1, 0) } else { (0, 1) }, "{name}");
            assert!(!done.warnings.is_empty(), "{name}: {done:?}");
            assert_eq!(widths(&tool, &project).await, after, "{name}");
            let sig = linked(&project).links[0].sig.clone();
            let is_new = sig.as_deref() == Some(new[0].part.pinned.export.sig.as_str());
            assert_eq!(is_new, bound, "{name}");
            let is_same = std::fs::read(&project).unwrap() == file;
            assert_eq!(is_same, !bound, "{name}");

            // The user is asked again with the next new version.
            let next = [new_mesh(&cache, "l_a", &sample.join("../part.stl")).await];
            let asked = update(&tool, &project, &next, &Answers::default()).await;
            let asked = asked.unwrap();
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{name}: {asked:?}");
            };
            let waiting = parts[0].same_name.len();
            assert_eq!(waiting, before.len() - usize::from(bound), "{name}");
        }
    }

    /// A copy of a sample with one more part, `mesh`, that only has the name of
    /// the linked one.
    async fn with_named(tool: &impl Tool, sample: &Path, mesh: &[u8], project: &Path) {
        with_other(tool, sample, mesh, project, |text| {
            text.replace("other.stl", "part.stl")
        })
        .await;
    }

    /// A copy of a sample with one more part, `other.stl`, and with `change` made to
    /// what the project says about its parts.
    async fn with_other(
        tool: &impl Tool,
        sample: &Path,
        mesh: &[u8],
        project: &Path,
        change: impl Fn(String) -> String,
    ) {
        let other = project.with_file_name("other.stl");
        linked_sample(sample, project);
        std::fs::write(&other, mesh).unwrap();
        let args = [
            "update".into(),
            project.into(),
            "--add".into(),
            other.into(),
        ];
        let (code, said) = tool.run(args.into()).await.unwrap();
        assert!([0, 6].contains(&code), "{said}");
        rewrite(project, "Metadata/model_settings.config", change);
    }

    /// The corners of all triangles of an STL file.
    fn corners(mesh: &[u8]) -> impl Iterator<Item = [f64; 3]> + '_ {
        let triangles = mesh[84..].as_chunks::<50>().0.iter();
        let corners = triangles.flat_map(|t| t[12..48].as_chunks::<12>().0);
        corners.map(|c| {
            [0, 4, 8].map(|o| f64::from(f32::from_le_bytes(c[o..o + 4].try_into().unwrap())))
        })
    }

    /// The same mesh with its far end 3 mm nearer.
    fn shorter(mesh: &[u8]) -> Vec<u8> {
        shorter_along(0, mesh)
    }

    /// 0 is X, 1 is Y.
    fn shorter_along(axis: usize, mesh: &[u8]) -> Vec<u8> {
        let mut mesh = mesh.to_vec();
        let xs = (84 + 4 * axis..mesh.len()).step_by(50);
        let xs: Vec<_> = xs.flat_map(|t| [t + 12, t + 24, t + 36]).collect();
        let x = |mesh: &[u8], at: usize| f32::from_le_bytes(mesh[at..at + 4].try_into().unwrap());
        let end = xs.iter().map(|at| x(&mesh, *at)).fold(f32::MIN, f32::max);
        for at in xs {
            if end - x(&mesh, at) < 0.001 {
                mesh[at..at + 4].copy_from_slice(&(end - 3.0).to_le_bytes());
            }
        }
        mesh
    }

    /// A part that only has the name of a link whose cut stays as it is: a yes is
    /// kept, and no part of the link gets a new shape.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_keeps_an_answer_beside_a_cut_that_is_left() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let longer = sample.join("readings/longer/part.stl");
        let cases = [
            ("readings.3mf", "readings", longer.clone()),
            ("readings-dowel.3mf", "readings", longer),
            ("cut.3mf", "", sample.join("large/part.stl")),
        ];
        for (name, old, mesh) in cases {
            let old = std::fs::read(sample.join(old).join("part.stl")).unwrap();
            let dir = TempDir::new();
            let project = dir.0.join("p.3mf");
            with_named(&tool, &sample.join(name), &shorter(&old), &project).await;
            if name == "readings-dowel.3mf" {
                // Beside a whole copy that fits, the tool does not ask about others.
                rewrite(&project, "Metadata/model_settings.config", |text| {
                    let (copy, rest) = text.split_once("</object>").unwrap();
                    copy.replace("part.stl", "spare.stl") + "</object>" + rest
                });
            }
            // The link has known a part before.
            rewrite(&project, LINK_ENTRY, |text| {
                let mut data: Value = serde_json::from_str(&text).unwrap();
                data["links"][0]["bind"] = json!({ "object_names": [], "pieces": [],
                        "guids": ["11111111-2222-4333-8444-555555555555"] });
                data.to_string()
            });
            if name == "cut.3mf" {
                // Beside a recorded cut the tool only asks about a part without
                // a guid, as an older version of the slicer saves it.
                rewrite(&project, "Metadata/model_settings.config", |text| {
                    let (before, id) = text.rsplit_once(" uuid=\"").unwrap();
                    before.to_string() + id.split_once('"').unwrap().1
                });
            }
            let link = linked(&project).links[0].clone();
            let new = [new_mesh(&dir.0.join("cache"), &link.id, &mesh).await];
            let ask =
                async |answers: Answers| update(&tool, &project, &new, &answers).await.unwrap();
            let before = widths(&tool, &project).await;
            let asked = ask(Answers::default()).await;
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{name}: {asked:?}");
            };
            let named = &parts[0].same_name;
            assert_eq!(named.len(), 1, "{name}: {asked:?}");
            assert!(!parts[0].not_now, "{name}: {asked:?}");
            let said = Told {
                link: link.id.clone(),
                id: named[0].id.clone(),
            };
            let done = ask(Answers {
                same_name: vec![said],
                when_unsure: Some("skip".into()),
                project_state: asked.project_state.clone(),
                ..Answers::default()
            })
            .await;
            assert!(
                matches!(done.outcome, Outcome::Done { .. }),
                "{name}: {done:?}"
            );
            assert_eq!((done.updated, done.skipped), (0, 1), "{name}: {done:?}");
            let told = "part.stl: your \"Yes\" is kept";
            let is_told = done.warnings.iter().any(|w| w.starts_with(told));
            assert!(is_told, "{name}: {done:?}");
            assert_eq!(widths(&tool, &project).await, before, "{name}");
            let now = linked(&project).links[0].clone();
            assert_eq!(now.sig, link.sig, "{name}");

            // Only about the cut.
            let asked = ask(Answers::default()).await;
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{name}: {asked:?}");
            };
            assert!(parts[0].same_name.is_empty(), "{name}: {asked:?}");
            assert_eq!(parts[0].unclear, name.starts_with("readings"), "{name}");
            assert_eq!(linked(&project).links[0].sig, link.sig, "{name}");
            if !parts[0].unclear {
                continue;
            }
            let done = ask(Answers {
                readings: vec![Chosen {
                    link: link.id.clone(),
                    n: parts[0].readings[0].n,
                }],
                project_state: asked.project_state.clone(),
                ..Answers::default()
            })
            .await;
            assert_eq!((done.updated, done.skipped), (1, 0), "{name}: {done:?}");
            let now = widths(&tool, &project).await;
            // One piece and the part that the yes was about.
            let grown = before.iter().zip(&now).filter(|(a, b)| *b - *a > 1.0);
            assert_eq!(grown.count(), 2, "{name}: {before:?} {now:?}");
        }
    }

    /// A whole part, and another copy of it that was cut without a record. In the
    /// last case there is a split-off body as well: naming it would stop the update.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_asks_about_an_old_cut_beside_a_whole_copy() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let old = std::fs::read(sample.join("readings/part.stl")).unwrap();
        // It has a cut id, as every cut with a dowel.
        let dowel = sample.join("readings-dowel.3mf");
        for case in ["no cut id", "dowel", "dowel and split"] {
            let dir = TempDir::new();
            let project = dir.0.join("p.3mf");
            match case {
                "no cut id" => {
                    with_named(&tool, &sample.join("readings.3mf"), &old, &project).await;
                }
                "dowel" => linked_sample(&dowel, &project),
                _ => {
                    with_other(&tool, &dowel, &old, &project, |text| {
                        text.replace("key=\"source_file\" value=\"other.stl\"", "key=\"x\"")
                            .replace("other.stl", "part.stl_7")
                    })
                    .await;
                }
            }
            let link = linked(&project).links[0].clone();
            let mesh = sample.join("readings/longer/part.stl");
            let new = [new_mesh(&dir.0.join("cache"), &link.id, &mesh).await];
            let ask = async |answers| update(&tool, &project, &new, &answers).await.unwrap();
            let before = std::fs::read(&project).unwrap();
            let asked = ask(Answers::default()).await;
            let Outcome::Unsure { parts } = &asked.outcome else {
                panic!("{case}: {asked:?}");
            };
            assert!(parts[0].unclear, "{case}: {asked:?}");
            assert!(std::fs::read(&project).unwrap() == before);

            let was = widths(&tool, &project).await;
            let done = ask(Answers {
                readings: vec![Chosen {
                    link: link.id.clone(),
                    n: parts[0].readings[0].n,
                }],
                project_state: asked.project_state.clone(),
                ..Answers::default()
            })
            .await;
            assert_eq!((done.updated, done.skipped), (1, 0), "{case}: {done:?}");
            let now = widths(&tool, &project).await;
            // One piece has the longer end, and so has the whole part.
            let grown = was.iter().zip(&now).filter(|(a, b)| *b - *a > 1.0).count();
            assert_eq!(grown, 2, "{case}: {was:?} {now:?}");
            let now = linked(&project).links[0].clone();
            assert_ne!(now.sig, link.sig, "{case}");
            let left: Vec<_> = now.left.iter().map(|l| l.name.as_str()).collect();
            let noted = case == "dowel and split";
            assert_eq!(left, ["part.stl_7"][usize::from(!noted)..], "{case}");
        }
    }

    /// The user said yes to a part of quite another shape, beside a cut that was
    /// left. Nothing of the link can be updated then, and the way out works.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_updates_a_link_again_without_a_part_that_did_not_fit() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let dir = TempDir::new();
        let project = dir.0.join("p.3mf");
        let other = std::fs::read(sample.join("same-name/longer/part.stl")).unwrap();
        with_named(&tool, &sample.join("readings.3mf"), &other, &project).await;
        rewrite(&project, LINK_ENTRY, |text| {
            let mut data: Value = serde_json::from_str(&text).unwrap();
            data["links"][0]["bind"] = json!({ "object_names": [], "pieces": [],
                "guids": ["11111111-2222-4333-8444-555555555555"] });
            data.to_string()
        });
        let link = linked(&project).links[0].id.clone();
        let mesh = sample.join("readings/longer/part.stl");
        let new = [new_mesh(&dir.0.join("cache"), &link, &mesh).await];
        let ask = async |answers: Answers| update(&tool, &project, &new, &answers).await.unwrap();
        let asked = ask(Answers::default()).await;
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        let yes = Told {
            link,
            id: parts[0].same_name[0].id.clone(),
        };
        let done = ask(Answers {
            same_name: vec![yes],
            when_unsure: Some("skip".into()),
            project_state: asked.project_state.clone(),
            ..Answers::default()
        })
        .await;
        assert_eq!((done.updated, done.skipped), (0, 1), "{done:?}");

        let before = std::fs::read(&project).unwrap();
        let refused = ask(Answers::default()).await;
        let Outcome::Refused { reasons } = &refused.outcome else {
            panic!("{refused:?}");
        };
        let way_out = "delete it in the slicer, save, and update again.";
        assert!(reasons.iter().any(|r| r.contains(way_out)), "{reasons:?}");
        let [shown] = &refused.refused_parts[..] else {
            panic!("{refused:?}");
        };
        let kept = crate::link::read_kept_mesh(&project, &shown.link, Some(&shown.sig));
        assert!(kept.unwrap().is_some());
        assert!(std::fs::read(&project).unwrap() == before);

        // Without that part, and with all that the link says about it.
        let data = read_data(&project).unwrap().unwrap().to_string();
        std::fs::copy(sample.join("readings.3mf"), &project).unwrap();
        rewrite(&project, LINK_ENTRY, |_| data.clone());
        let asked = ask(Answers::default()).await;
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        assert!(parts[0].unclear && parts[0].same_name.is_empty());
        let done = ask(Answers {
            readings: vec![Chosen {
                link: parts[0].link.clone(),
                n: parts[0].readings[0].n,
            }],
            project_state: asked.project_state.clone(),
            ..Answers::default()
        })
        .await;
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.updated, done.skipped), (1, 0), "{done:?}");
    }

    /// The tool, as if it was called without these parts.
    struct Without<'a, T>(&'a T, Vec<String>);

    impl<T: Tool> Tool for Without<'_, T> {
        async fn run(&self, args: Vec<OsString>) -> Result<(i32, Value), String> {
            let (mut kept, mut args) = (vec![], args.into_iter());
            while let Some(arg) = args.next() {
                if arg != "--part" {
                    kept.push(arg);
                    continue;
                }
                let part = args.next().unwrap();
                let named = part.to_string_lossy().into_owned();
                if !self.1.iter().any(|guid| named.contains(guid)) {
                    kept.extend([arg, part]);
                }
            }
            self.0.run(kept).await
        }
    }

    /// Deletes these objects, given by their place in the project and their id.
    fn delete_objects(project: &Path, gone: &[(usize, u64)]) {
        let without = |text: &mut String, from: String, to: &str| {
            let at = text.find(&from).unwrap();
            let end = at + text[at..].find(to).unwrap() + to.len();
            text.replace_range(at..end, "");
        };
        rewrite(project, "3D/3dmodel.model", |mut text| {
            for (_, id) in gone {
                without(&mut text, format!("<object id=\"{id}\""), "</object>");
                without(&mut text, format!("<item objectid=\"{id}\""), "/>");
            }
            text
        });
        rewrite(project, "Metadata/model_settings.config", |mut text| {
            for (_, id) in gone {
                without(&mut text, format!("<object id=\"{id}\""), "</object>");
            }
            text
        });
        // Numbered by place.
        rewrite(project, "Metadata/cut_information.xml", |text| {
            let mut objects = text.split("<object id=\"");
            let mut now = objects.next().unwrap().to_string();
            let left = objects.enumerate();
            let left = left.filter(|(i, _)| !gone.iter().any(|(at, _)| at == i));
            for (n, (_, object)) in left.enumerate() {
                let (_, rest) = object.split_once('"').unwrap();
                now += &format!("<object id=\"{}\"{rest}", n + 1);
            }
            if !now.ends_with("</objects>") {
                now += "</objects>";
            }
            now
        });
    }

    /// The whole part of a link was updated without the pieces of an old cut, as
    /// older versions did. They do not fit the mesh that the project keeps now.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_updates_a_link_again_without_pieces_that_do_not_fit() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let dir = TempDir::new();
        let (project, cache) = (dir.0.join("p.3mf"), dir.0.join("cache"));
        linked_sample(&sample.join("readings-dowel.3mf"), &project);
        let link = linked(&project).links[0].id.clone();
        let args = vec!["inspect".into(), project.clone().into()];
        let (_, seen) = tool.run(args).await.unwrap();
        let objects = seen["objects"].as_array().unwrap();
        let pieces: Vec<_> = seen["links"][0]["pieces"]
            .as_array()
            .unwrap()
            .iter()
            .collect();
        assert_eq!(pieces.len(), 2);
        let place = |id: &Value| objects.iter().position(|o| o["id"] == *id).unwrap();
        let halves: Vec<_> = pieces.iter().map(|p| place(&p["object_id"])).collect();
        let guid = |i: &usize| {
            objects[*i]["parts"][0]["guid"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let older = Without(&tool, halves.iter().map(guid).collect());

        // Both halves are narrower in the new mesh.
        let (narrow, next) = (dir.0.join("narrow.stl"), dir.0.join("next.stl"));
        let mesh = shorter_along(1, &std::fs::read(sample.join("readings/part.stl")).unwrap());
        std::fs::write(&narrow, &mesh).unwrap();
        std::fs::write(&next, shorter(&mesh)).unwrap();
        let new = [new_mesh(&cache, &link, &narrow).await];
        let done = update(&older, &project, &new, &Answers::default()).await;
        assert_eq!(done.unwrap().updated, 1);

        let mut new = [new_mesh(&cache, &link, &next).await];
        new[0].part.pinned.export.sig = "e:3".into();
        let before = std::fs::read(&project).unwrap();
        let refused = update(&tool, &project, &new, &Answers::default()).await;
        let refused = refused.unwrap();
        let Outcome::Refused { reasons } = &refused.outcome else {
            panic!("{refused:?}");
        };
        let way_out = "delete all pieces of that cut in the slicer, save, and update again.";
        assert!(reasons.iter().any(|r| r.contains(way_out)), "{reasons:?}");
        assert!(std::fs::read(&project).unwrap() == before);

        let id = |i: &usize| (*i, objects[*i]["id"].as_u64().unwrap());
        delete_objects(&project, &halves.iter().map(id).collect::<Vec<_>>());
        let was = widths(&tool, &project).await;
        assert_eq!(was.len(), 2, "the whole part and the dowel");
        let done = update(&tool, &project, &new, &Answers::default()).await;
        let done = done.unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
        assert_eq!((done.updated, done.skipped), (1, 0), "{done:?}");
        let now = widths(&tool, &project).await;
        assert!(
            (was[0] - now[0] - 3.0).abs() < 0.01 && now[1] == was[1],
            "{was:?} {now:?}"
        );
    }

    /// On `piece-left` of `ONSLICER_SAMPLE`: nothing says which body the parts
    /// of the first link are. They stay as they are, and hold up no other.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_leaves_split_parts_that_it_cannot_tell_apart() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap()).join("piece-left");
        let dir = TempDir::new();
        let (project, cache) = (dir.0.join("p.3mf"), dir.0.join("cache"));
        linked_sample(&sample.join("piece-left.3mf"), &project);
        let sigs = || -> Vec<_> { linked(&project).links.into_iter().map(|l| l.sig).collect() };
        let before = sigs();
        let new = [
            new_mesh(&cache, "l_a", &sample.join("new/a.stl")).await,
            new_mesh(&cache, "l_b", &sample.join("new/b.stl")).await,
        ];
        let done = update(&tool, &project, &new, &Answers::default()).await;
        let done = done.unwrap();
        assert_eq!(done.updated, 1, "{done:?}");
        let why = |w: &String| w.starts_with("a.stl: ") && w.contains("equal bodies");
        assert!(done.warnings.iter().any(why), "{:?}", done.warnings);
        let now = sigs();
        assert_eq!((&now[0], now[1] != before[1]), (&before[0], true));
        let beside = ["a.stl", "b.stl"].map(|name| project.with_file_name(name).exists());
        assert_eq!(beside, [false, true]);
    }

    /// On `two-questions` of `ONSLICER_SAMPLE`, with both parts only moved.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_takes_an_answer_for_each_moved_part() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let sample = sample.join("two-questions/two-questions.3mf");
        let dir = TempDir::new();
        // What the project was made from, `by` mm further along X. (Along Z it would
        // be put back on the plate.)
        let mesh = async |link: &str, by: f32| {
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&sample).unwrap()).unwrap();
            // The slicer keeps that of the cut one.
            let of = if link == "l_0" {
                "/.recut/src-"
            } else {
                "/src/l_1.stl"
            };
            let name = zip
                .file_names()
                .flatten()
                .find(|n| n.contains(of))
                .unwrap()
                .to_string();
            let mut bytes = vec![];
            std::io::Read::read_to_end(&mut zip.by_name(&name).unwrap(), &mut bytes).unwrap();
            for triangle in bytes[84..].as_chunks_mut::<50>().0 {
                for at in [12, 24, 36] {
                    let x = f32::from_le_bytes(triangle[at..at + 4].try_into().unwrap()) + by;
                    triangle[at..at + 4].copy_from_slice(&x.to_le_bytes());
                }
            }
            let file = dir.0.join(format!("{link}-{by}.stl"));
            std::fs::write(&file, bytes).unwrap();
            new_mesh(&dir.0.join("cache"), link, &file).await
        };
        let left = |places: &[(String, Value, Value)]| {
            let cube = places.iter().find(|p| p.0 == "cube.stl").unwrap();
            cube.1["min"][0].as_f64().unwrap()
        };
        let both = [mesh("l_0", 5.0).await, mesh("l_1", 5.0).await];
        for (cut, cube, by) in [("stay", "follow", 5.0), ("follow", "stay", 0.0)] {
            let project = dir.0.join(format!("{cube}.3mf"));
            linked_sample(&sample, &project);
            let before = left(&places(&tool, &project).await);
            let asked = update(&tool, &project, &both, &Answers::default()).await;
            let asked = asked.unwrap();
            let Outcome::Moved { parts } = &asked.outcome else {
                panic!("{asked:?}");
            };
            let mut links: Vec<_> = parts.iter().map(|p| p.link.as_str()).collect();
            links.sort_unstable();
            assert_eq!(links, ["l_0", "l_1"]);
            assert!(
                parts.iter().all(|p| (p.by[0] - 5.0).abs() < 0.01),
                "{parts:?}"
            );
            let answers = Answers {
                moves: [("l_0".into(), cut.into()), ("l_1".into(), cube.into())].into(),
                project_state: asked.project_state,
                ..Answers::default()
            };
            let done = update(&tool, &project, &both, &answers).await.unwrap();
            assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
            assert_eq!(done.updated, 2);
            let now = left(&places(&tool, &project).await);
            assert!((now - before - by).abs() < 0.01, "{cube}: {before} {now}");
        }

        // Without a user the moved one waits, and the other one is updated.
        let project = dir.0.join("alone.3mf");
        linked_sample(&sample, &project);
        let before = places(&tool, &project).await;
        let one = [mesh("l_0", 0.0).await, mesh("l_1", 5.0).await];
        let done = update(&tool, &project, &one, &Answers::careful()).await;
        let done = done.unwrap();
        assert_eq!((done.updated, done.skipped), (1, 1), "{done:?}");
        assert!(done.left[0].starts_with("cube.stl: "), "{done:?}");
        assert_eq!(places(&tool, &project).await, before);
        let links = linked(&project).links;
        assert_eq!(links[1].sig.as_deref(), Some("e:old"));
        assert_ne!(links[0].sig.as_deref(), Some("e:old"));
    }

    /// Two calls, as the parts have other answers about moving: a part that only has
    /// the name in one, and a cut that changed a lot in the other.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_asks_about_a_cut_beside_a_name_of_another_call() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let sample = sample.join("two-questions");
        let dir = TempDir::new();
        let (project, cache) = (dir.0.join("p.3mf"), dir.0.join("cache"));
        let cube = std::fs::read(sample.join("cube.stl")).unwrap();
        let from = sample.join("two-questions.3mf");
        with_other(&tool, &from, &shorter(&cube), &project, |text| {
            // Without a guid, as an older version of the slicer saves it.
            let (before, id) = text.rsplit_once(" uuid=\"").unwrap();
            (before.to_string() + id.split_once('"').unwrap().1).replace("other.stl", "cube.stl")
        })
        .await;
        let new = [
            new_mesh(&cache, "l_0", &sample.join("part.stl")).await,
            new_mesh(&cache, "l_1", &sample.join("cube.stl")).await,
        ];
        let ask = async |answers: Answers| update(&tool, &project, &new, &answers).await.unwrap();
        let asked = ask(Answers::default()).await;
        assert!(matches!(asked.outcome, Outcome::Moved { .. }), "{asked:?}");
        let answers = |when_unsure: Option<&str>, asked: &Updated| Answers {
            moves: [
                ("l_0".into(), "stay".into()),
                ("l_1".into(), "follow".into()),
            ]
            .into(),
            when_unsure: when_unsure.map(String::from),
            project_state: asked.project_state.clone(),
            ..Answers::default()
        };
        let asked = ask(answers(None, &asked)).await;
        let Outcome::Unsure { parts } = &asked.outcome else {
            panic!("{asked:?}");
        };
        let mut seen: Vec<_> = parts
            .iter()
            .map(|p| (p.link.as_str(), p.same_name.len(), p.not_now))
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, [("l_0", 0, false), ("l_1", 1, false)]);

        // Who leaves the cut is told which part that is.
        let done = ask(answers(Some("skip"), &asked)).await;
        assert_eq!((done.updated, done.skipped), (1, 1), "{done:?}");
        let cut = |w: &&String| w.contains("the cut could end up in the wrong place");
        let said = done.warnings.iter().find(cut).unwrap();
        assert!(said.starts_with("part.stl: "), "{said}");
    }

    /// On `two-questions` of `ONSLICER_SAMPLE`: one part was moved, and a cut
    /// one changed a lot. Each is asked about once.
    #[tokio::test]
    #[ignore = "needs onslicer-cli"]
    async fn the_real_tool_goes_on_to_the_next_question() {
        let tool = crate::tool::Cli::find().unwrap();
        let sample = PathBuf::from(std::env::var_os("ONSLICER_SAMPLE").unwrap());
        let sample = sample.join("two-questions");
        let dir = TempDir::new();
        let (project, cache) = (dir.0.join("p.3mf"), dir.0.join("cache"));
        linked_sample(&sample.join("two-questions.3mf"), &project);
        let new = [
            new_mesh(&cache, "l_0", &sample.join("part.stl")).await,
            new_mesh(&cache, "l_1", &sample.join("cube.stl")).await,
        ];
        let before = places(&tool, &project).await;
        let ask = async |answers: Answers| update(&tool, &project, &new, &answers).await.unwrap();
        let first = ask(Answers::default()).await;
        let Outcome::Moved { parts } = &first.outcome else {
            panic!("{first:?}");
        };
        assert_eq!((parts.len(), parts[0].mesh_file.as_str()), (1, "cube.stl"));
        let moved = Answers {
            when_moved: Some("stay".into()),
            project_state: first.project_state,
            ..Answers::default()
        };
        let second = ask(moved.clone()).await;
        let Outcome::Unsure { parts } = &second.outcome else {
            panic!("{second:?}");
        };
        assert_eq!((parts.len(), parts[0].mesh_file.as_str()), (1, "part.stl"));
        let both = Answers {
            when_unsure: Some("apply".into()),
            project_state: second.project_state,
            ..moved
        };
        let done = ask(both).await;
        assert_eq!((done.updated, done.skipped), (2, 0), "{done:?}");
        assert!(matches!(done.outcome, Outcome::Done { .. }));
        let now = places(&tool, &project).await;
        // The cut one is twice as large, the other one stays where it was.
        assert_eq!((before.len(), now.len()), (3, 3));
        for (before, now) in before.iter().zip(&now) {
            assert_eq!(before.0, now.0);
            if before.0 == "cube.stl" {
                assert_eq!(before, now);
                continue;
            }
            for axis in 0..3 {
                let size = |part: &Value| part[axis].as_f64().unwrap();
                assert!(size(&now.2) > 1.1 * size(&before.2), "{before:?} {now:?}");
            }
        }
    }
}
