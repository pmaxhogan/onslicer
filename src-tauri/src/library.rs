//! The project library: a folder with one subfolder per project, holding the
//! `.3mf` and the meshes it was made from. The files are the truth; the index
//! only saves reading unchanged files again and can be deleted at any time.
//! Looking at the library never calls Onshape.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex as AsyncMutex;

use crate::checks::{Checks, Due};
use crate::data;
use crate::link::{self, InOpen, Link, LinkedProject};
use crate::names::cleaned;
use crate::pinned::{self, Snapshots};
use crate::settings;
use crate::source::{is_gone, mesh_signature, sig16};
use crate::updates;

/// `<Library>/<Project>/<project>.3mf`, and room for the owner's own folders.
const MAX_DEPTH: usize = 5;
const DEFAULT_FOLDER: &str = "Onslicer";

// ---------- settings ----------

/// When a project gets the new mesh of a part that changed in Onshape.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UpdatePolicy {
    /// Fetch in the background, apply on a click.
    #[default]
    OnClick,
    /// Fetch and apply on their own.
    Automatic,
    /// Do nothing until asked.
    Manual,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ObjectLayout {
    /// One slicer object per Onshape part.
    #[default]
    PerPart,
    /// One object with every part of the send in it.
    OneObject,
}

/// Everything about projects the owner can choose, in one settings key. What
/// is not a choice: STL by the pinned route (source.rs), assemblies as flat
/// parts, one per distinct part.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectSettings {
    /// None: `Documents/Onslicer`.
    pub library: Option<PathBuf>,
    pub updates: UpdatePolicy,
    pub objects: ObjectLayout,
}

const PROJECTS_KEY: &str = "projects";

pub fn project_settings(app: &AppHandle) -> Result<ProjectSettings, String> {
    Ok(settings::store(app)?
        .get(PROJECTS_KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

pub fn set_project_settings(app: &AppHandle, s: &ProjectSettings) -> Result<(), String> {
    if s.library.as_ref().is_some_and(|p| !p.is_absolute()) {
        return Err("the library folder must be a full path".into());
    }
    let value = serde_json::to_value(s).map_err(|e| e.to_string())?;
    settings::store(app)?.set(PROJECTS_KEY, value);
    settings::flush(app)
}

pub fn library_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if let Some(dir) = project_settings(app)?.library {
        return Ok(dir);
    }
    app.path()
        .document_dir()
        .map(|d| d.join(DEFAULT_FOLDER))
        .map_err(|e| format!("no Documents folder: {e}"))
}

// ---------- index ----------

/// Goes up whenever [`link::read`] finds more in a file, or something else: what
/// another version of the program read is read again, though the file is the same.
const READ_AS: u32 = 2;

/// One `.3mf` file as it was when last read.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Row {
    /// See [`READ_AS`].
    read_as: u32,
    size: u64,
    modified_ms: u64,
    /// None: not one of ours.
    project: Option<LinkedProject>,
    error: Option<String>,
}

/// By full path.
type Index = BTreeMap<PathBuf, Row>;

fn project_files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = vec![];
    let mut folders = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = folders.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if depth == 0 => return Err(e),
            // One unreadable folder does not hide the others.
            Err(_) => continue,
        };
        for e in entries.flatten() {
            // Backups (`.onslicer`), and the slicer's and system's own files.
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            // Of the entry itself, so links are not followed into a loop.
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() && depth < MAX_DEPTH {
                folders.push((path, depth + 1));
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("3mf"))
            {
                found.push(path);
            }
        }
    }
    Ok(found)
}

fn read_row(path: &Path, size: u64, modified_ms: u64) -> Row {
    let (project, error) = match link::read(path) {
        Ok(project) => (project, None),
        Err(e) => (None, Some(e)),
    };
    Row {
        read_as: READ_AS,
        size,
        modified_ms,
        project,
        error,
    }
}

/// The current rows; files that `old` could read at the same size and time are not
/// opened. A library that does not exist yet is empty.
fn scan(root: &Path, old: &Index) -> Result<Index, String> {
    let files = match project_files(root) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(format!("cannot read {}: {e}", root.display())),
    };
    let mut index = Index::new();
    for path in files {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let known = old
            .get(&path)
            .filter(|r| (r.read_as, r.size, r.modified_ms) == (READ_AS, meta.len(), modified_ms))
            // The reason can be gone without a change of the file.
            .filter(|r| r.error.is_none());
        let row = match known {
            Some(row) => row.clone(),
            None => read_row(&path, meta.len(), modified_ms),
        };
        index.insert(path, row);
    }
    Ok(index)
}

/// The projects that were made or opened on this computer, by full path. A
/// project from somebody else names the documents that are asked for in the
/// user's name, so it waits until the user has opened it once.
const KNOWN_FILE: &str = "known-projects.json";
static KNOWN_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

async fn known(file: &Path) -> Result<BTreeSet<PathBuf>, String> {
    data::read_kept(file, "It lists the projects that were made or opened here").await
}

async fn add_known(file: &Path, project: &Path) -> Result<(), String> {
    let _guard = KNOWN_LOCK.lock().await;
    let mut all = known(file).await?;
    if all.insert(project.to_path_buf()) {
        data::write_kept(file, &all).await?;
    }
    Ok(())
}

/// From now on `project` is looked after in the background.
pub async fn know(app: &AppHandle, project: &Path) -> Result<(), String> {
    add_known(&data::data_path(app, KNOWN_FILE)?, project).await
}

static INDEX_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

async fn current_index(app: &AppHandle) -> Result<Index, String> {
    let _guard = INDEX_LOCK.lock().await;
    let path = data::data_path(app, "cache/projects.json")?;
    let old: Index = data::read_json(&path).await.unwrap_or_default();
    let root = library_dir(app)?;
    let (old, index) = tauri::async_runtime::spawn_blocking(move || {
        let index = scan(&root, &old);
        (old, index)
    })
    .await
    .map_err(|e| format!("library scan failed: {e}"))?;
    let index = index?;
    if index != old {
        data::write_json(&path, &index).await?;
    }
    Ok(index)
}

// ---------- state of the links ----------

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LinkState {
    Current,
    /// The document or the tab changed; whether the part did is not known yet.
    TabChanged,
    /// A newer mesh that differs is in the cache.
    UpdateAvailable,
    /// The part, its tab, or the assembly it was picked from is gone in Onshape.
    SourceMissing,
    /// Onshape was not asked, or not since the document was as in the project.
    NotChecked,
    /// The project that is open has the update, its file does not yet.
    InOpenProject,
    /// No part in the project belongs to the link any more.
    NoPart,
    Detached,
}

/// What is known about the newest state of a part, from the caches only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    /// Its revision in Onshape, and when its document was last changed then.
    pub sig: Option<String>,
    pub modified_at: Option<String>,
    /// When that was read, by our clock. None: nobody read its document.
    pub read_at: Option<String>,
    /// The part, its tab or its assembly is not there any more.
    pub gone: bool,
    /// The mesh hash of the cached export of that revision.
    pub fp_cad: Option<String>,
    /// That export.
    pub mesh: Option<PathBuf>,
}

pub fn link_state(link: &Link, known: &Known) -> LinkState {
    if link.detached {
        return LinkState::Detached;
    }
    if link.no_part {
        return LinkState::NoPart;
    }
    let Some(sig) = &known.sig else {
        return LinkState::NotChecked;
    };
    if link.sig.as_ref() == Some(sig) && !is_gone(sig) {
        return LinkState::Current;
    }
    if known.gone {
        return LinkState::SourceMissing;
    }
    // A project from another computer can be ahead of what this one has seen.
    let ahead = match (&link.modified_at, &known.modified_at) {
        (Some(used), Some(seen)) if used != seen => used > seen,
        // Onshape's times do not say it: links from before they were kept have
        // none, and an edit right before a send leaves the time of the state
        // before it. Then by our clocks, but only when there are two meshes.
        _ => {
            let used = link.sig.as_deref().map(mesh_signature);
            let read = known.read_at.is_some() && link.exported_at > known.read_at;
            read && used != Some(mesh_signature(sig))
        }
    };
    if ahead {
        return LinkState::NotChecked;
    }
    match (&known.fp_cad, &link.fp_cad) {
        (Some(new), Some(used)) if new == used => LinkState::Current,
        (Some(_), _) => LinkState::UpdateAvailable,
        (None, _) => LinkState::TabChanged,
    }
}

// ---------- the view ----------

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LinkView {
    #[serde(flatten)]
    link: Link,
    state: LinkState,
    /// The newest state known of its source; tells one update from the next.
    newest: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProjectView {
    /// Also what the other commands take.
    path: PathBuf,
    name: String,
    /// Relative to the library.
    folder: String,
    modified_ms: u64,
    links: Vec<LinkView>,
    #[serde(skip)]
    updates: Vec<Due>,
    unreadable: usize,
    error: Option<String>,
    /// Made or opened on this computer, see [`know`].
    known: bool,
    picture_old: bool,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct LibraryView {
    library: PathBuf,
    /// Newest first.
    projects: Vec<ProjectView>,
}

/// The cached state of every document `links` refer to.
async fn cached_snapshots(cache: &Path, index: &Index) -> Snapshots {
    let mut snapshots = Snapshots::new();
    for link in index
        .values()
        .flat_map(|r| &r.project)
        .flat_map(|p| &p.links)
    {
        let assembly = link.source.assembly.as_ref().map(|a| &a.document_id);
        for id in assembly.into_iter().chain([&link.source.document_id]) {
            if !snapshots.contains_key(id) {
                if let Some(s) = pinned::cached_snapshot(cache, id).await {
                    snapshots.insert(id.clone(), s);
                }
            }
        }
    }
    snapshots
}

impl LibraryView {
    /// By project: updates to put in, and links whose document changed.
    pub fn counts(&self) -> impl Iterator<Item = (&Path, usize, usize)> {
        self.projects.iter().map(|p| {
            let n = |state| p.links.iter().filter(|l| l.state == state).count();
            let updates = n(LinkState::UpdateAvailable);
            (p.path.as_path(), updates, n(LinkState::TabChanged))
        })
    }

    /// The known projects that have updates, with their names.
    pub fn updates(&self) -> impl Iterator<Item = (&PathBuf, &str, &[Due])> {
        let waiting = self
            .projects
            .iter()
            .filter(|p| p.known && !p.updates.is_empty());
        waiting.map(|p| (&p.path, p.name.as_str(), p.updates.as_slice()))
    }
}

/// Whether a document of `link` changed since its state was read. `listed`:
/// when each document was last changed. A send can read a newer state than the
/// list has.
fn may_have_changed(link: &Link, snapshots: &Snapshots, listed: &Modified) -> bool {
    updates::documents(link).any(|id| {
        let (Some(read), Some(now)) = (snapshots.get(id), listed.get(id)) else {
            return false;
        };
        read.modified_at.as_ref().is_none_or(|read| read < now)
    })
}

/// By document id.
pub type Modified = BTreeMap<String, String>;

/// Makes the links of the open project what it has, which its file may not say
/// yet. Everything that compares with Onshape has to go by that. Returns the
/// ids of the links that are not saved.
fn put_open(index: &mut Index, open: Option<(PathBuf, InOpen)>) -> Option<Loose> {
    let (path, open) = open?;
    let project = index.get_mut(&path)?.project.as_mut()?;
    let ids = link::put_open(&mut project.links, &open);
    Some((path, ids))
}

/// The open project, and its links that are not saved.
type Loose = (PathBuf, BTreeSet<String>);

async fn view(
    root: &Path,
    cache: &Path,
    mut index: Index,
    open: Option<(PathBuf, InOpen)>,
    listed: &Modified,
    ours: &BTreeSet<PathBuf>,
) -> LibraryView {
    let loose = put_open(&mut index, open);
    let snapshots = cached_snapshots(cache, &index).await;
    let found = updates::found_parts(cache).await;
    let mut projects = vec![];
    for (path, row) in index {
        // Without links and readable: some other project in the folder.
        let (links, unreadable, picture_old) = match row.project {
            Some(p) => (p.links, p.unreadable, p.picture_old),
            None if row.error.is_some() => (vec![], 0, false),
            None => continue,
        };
        let loose = loose.as_ref().filter(|(open, _)| *open == path);
        let (mut shown, mut updates) = (vec![], vec![]);
        for link in links {
            let known = pinned::known(cache, &link.source, &snapshots, &found).await;
            let state = match link_state(&link, &known) {
                LinkState::Current if may_have_changed(&link, &snapshots, listed) => {
                    LinkState::TabChanged
                }
                LinkState::Current if loose.is_some_and(|(_, ids)| ids.contains(&link.id)) => {
                    LinkState::InOpenProject
                }
                state => state,
            };
            let newest = known.sig.as_deref().map(sig16);
            if state == LinkState::UpdateAvailable {
                updates.push((path.clone(), link.id.clone(), newest.clone()));
            }
            shown.push(LinkView {
                state,
                newest,
                link,
            });
        }
        let folder = path.parent().and_then(|p| p.strip_prefix(root).ok());
        projects.push(ProjectView {
            name: path
                .file_stem()
                .map(|s| cleaned(&s.to_string_lossy()))
                .unwrap_or_default(),
            folder: folder
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default(),
            modified_ms: row.modified_ms,
            links: shown,
            updates,
            unreadable,
            error: row.error,
            known: ours.contains(&path),
            picture_old,
            path,
        });
    }
    projects.sort_by_key(|p| std::cmp::Reverse(p.modified_ms));
    LibraryView {
        library: root.to_path_buf(),
        projects,
    }
}

/// Every project in the library with the state of its links. No API call.
pub async fn list(app: &AppHandle) -> Result<LibraryView, String> {
    let index = current_index(app).await?;
    let listed = data::listed_docs(app).await?;
    let listed = listed
        .into_iter()
        .filter_map(|d| Some((d.id, d.modified_at?)));
    let (root, cache) = (library_dir(app)?, pinned::cache_dir(app)?);
    let ours = known(&data::data_path(app, KNOWN_FILE)?).await?;
    let checks = app.state::<Checks>();
    let open = checks.open_project();
    let view = view(&root, &cache, index, open, &listed.collect(), &ours).await;
    checks.count(&view);
    Ok(view)
}

/// The links of the projects that were made or opened on this computer.
pub async fn known_links(app: &AppHandle) -> Result<Vec<(PathBuf, Link)>, String> {
    let ours = known(&data::data_path(app, KNOWN_FILE)?).await?;
    Ok(only_known(links(app, None).await?, &ours))
}

fn only_known(mut links: Vec<(PathBuf, Link)>, ours: &BTreeSet<PathBuf>) -> Vec<(PathBuf, Link)> {
    links.retain(|(path, _)| ours.contains(path));
    links
}

/// What the library knows of one project, or of all.
pub async fn links(app: &AppHandle, only: Option<&Path>) -> Result<Vec<(PathBuf, Link)>, String> {
    let mut index = current_index(app).await?;
    put_open(&mut index, app.state::<Checks>().open_project());
    Ok(index
        .into_iter()
        .filter(|(path, _)| only.is_none_or(|o| o == path))
        .flat_map(|(path, row)| {
            let links = row.project.map(|p| p.links).unwrap_or_default();
            links.into_iter().map(move |l| (path.clone(), l))
        })
        .collect())
}

/// `path` if it is a project in the library. Paths come from the UI, and the
/// commands that take them start programs on them.
/// The path that the library has for the file at `path`: the program around the
/// page can have opened it by a link, or in other upper and lower case.
fn listed_as(index: &Index, path: &Path) -> PathBuf {
    if !index.contains_key(path) {
        if let Ok(file) = path.canonicalize() {
            let same = |p: &&PathBuf| {
                p.file_name().map(|n| n.to_ascii_lowercase())
                    == file.file_name().map(|n| n.to_ascii_lowercase())
                    && p.canonicalize().is_ok_and(|p| p == file)
            };
            if let Some(listed) = index.keys().find(same) {
                return listed.clone();
            }
        }
    }
    path.to_path_buf()
}

pub async fn listed_path(app: &AppHandle, path: &Path) -> Result<PathBuf, String> {
    Ok(listed_as(&current_index(app).await?, path))
}

pub async fn known_project(app: &AppHandle, path: &Path) -> Result<PathBuf, String> {
    current_index(app)
        .await?
        .contains_key(path)
        .then(|| path.to_path_buf())
        .ok_or_else(|| format!("no project at {}", path.display()))
}

/// A project to take settings from can be anywhere on the computer.
pub fn check_template(path: &Path) -> Result<(), String> {
    let is_project = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("3mf"));
    if path.is_absolute() && is_project && path.is_file() {
        Ok(())
    } else {
        Err(format!("{} is not a project file", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::files::tests::TempDir;
    use crate::link::tests::{link_json, write_linked, write_project, write_with_times, write_zip};
    use crate::pinned::tests::{sources, state, Fake};
    use crate::source::Source;

    fn part() -> Source {
        sources("e1", &["JHD"]).remove(0)
    }

    fn rescan(root: &Path) -> Index {
        scan(root, &Index::new()).unwrap()
    }

    #[test]
    fn projects_are_found_in_their_folders() {
        let dir = TempDir::new();
        let links = [link_json("l_1", &part(), "e:t1", "abc")];
        write_project(&dir.0.join("box/box.3mf"), &links);
        write_project(&dir.0.join("group/lamp/lamp.3MF"), &links);
        write_project(&dir.0.join("box/.onslicer/backups/box.old.3mf"), &links);
        std::fs::write(dir.0.join("box/lid.stl"), b"x").unwrap();
        let index = rescan(&dir.0);
        assert_eq!(index.len(), 2);
        assert!(index.values().all(|r| r.project.is_some()));
    }

    #[test]
    fn unchanged_files_are_not_opened_again() {
        let dir = TempDir::new();
        let file = dir.0.join("box/box.3mf");
        write_project(&file, &[link_json("l_1", &part(), "e:t1", "abc")]);
        let mut old = rescan(&dir.0);
        // A mark that only survives if the row is taken over.
        old.get_mut(&file)
            .unwrap()
            .project
            .as_mut()
            .unwrap()
            .project_id = "mark".into();
        assert_eq!(scan(&dir.0, &old).unwrap(), old);
        write_project(&file, &[]);
        let new = scan(&dir.0, &old).unwrap();
        assert_eq!(new[&file].project.as_ref().unwrap().project_id, "p_1");
    }

    /// It may have been locked, or not have been on this computer yet.
    #[test]
    fn a_project_that_could_not_be_opened_is_tried_again() {
        let dir = TempDir::new();
        let file = dir.0.join("box.3mf");
        write_project(&file, &[link_json("l_1", &part(), "e:t1", "abc")]);
        let read = rescan(&dir.0);
        let mut old = read.clone();
        let row = old.get_mut(&file).unwrap();
        (row.project, row.error) = (None, Some("cannot read the project file".into()));
        assert_eq!(scan(&dir.0, &old).unwrap(), read);
    }

    /// Reading it would download it, and all other looks would wait for that.
    #[test]
    fn a_project_that_is_only_in_the_cloud_is_not_read() {
        let dir = TempDir::new();
        let file = dir.0.join("box.3mf");
        write_linked(&file, &[("Metadata/plate_1.png", 1)], &json!([]), "");
        let mark = dir.0.join("box.only-in-cloud");
        let here = rescan(&dir.0);
        std::fs::write(&mark, "").unwrap();
        let away = rescan(&dir.0);
        assert_eq!(away[&file].project, None);
        let said = away[&file].error.as_deref();
        assert_eq!(said, Some(link::ONLY_IN_CLOUD));
        // What was read of it while it was here still holds.
        assert_eq!(scan(&dir.0, &here).unwrap(), here);
        // Nor for a picture.
        assert_eq!(link::read_thumb(&file), Err(link::ONLY_IN_CLOUD.into()));
        let mesh = link::read_kept_mesh(&file, "l_1", None);
        assert_eq!(mesh, Err(link::ONLY_IN_CLOUD.into()));
        std::fs::remove_file(mark).unwrap();
        assert_eq!(scan(&dir.0, &away).unwrap(), here);
        assert!(link::read_thumb(&file).unwrap().is_some());
    }

    /// It did not look for all that this one looks for, and the file has not changed.
    #[tokio::test]
    async fn what_another_version_of_the_program_read_is_read_again() {
        let dir = TempDir::new();
        let file = dir.0.join("box.3mf");
        let old_picture = [
            ("Metadata/plate_1.png", 1),
            ("3D/Objects/object_1.model", 5),
            ("_rels/.rels", 1),
        ];
        write_with_times(&file, &old_picture);
        let is_old = |index: &Index| index[&file].project.as_ref().unwrap().picture_old;
        let ours = rescan(&dir.0);
        assert!(is_old(&ours));
        let stored = dir.0.join("projects.json");
        let row = |change: &dyn Fn(&mut Value)| {
            let mut index = serde_json::to_value(&ours).unwrap();
            change(&mut index[file.to_str().unwrap()]);
            std::fs::write(&stored, index.to_string()).unwrap();
        };
        let without = |row: &mut Value| {
            row.as_object_mut().unwrap().remove("readAs");
            row["project"].as_object_mut().unwrap().remove("pictureOld");
        };
        let other = |row: &mut Value| {
            row["readAs"] = 0.into();
            row["project"]["pictureOld"] = false.into();
        };
        for change in [&without as &dyn Fn(&mut Value), &other] {
            row(change);
            let old: Index = data::read_json(&stored).await.unwrap_or_default();
            assert!(is_old(&scan(&dir.0, &old).unwrap()));
        }
    }

    /// When this fails, raise [`READ_AS`] together with what is expected here: else
    /// the rows of the version before are shown as they are, until each file changes.
    #[test]
    fn what_is_read_from_a_project_goes_with_its_version() {
        let dir = TempDir::new();
        let file = dir.0.join("box.3mf");
        let mut link = link_json("l_1", &part(), "e:t1", "abc");
        link["request_key"] = "key".into();
        link["applied"]["doc_modified_at"] = "2026-11-30T00:00:00.000Z".into();
        link["bind"]["pieces"] = json!([{ "guid": "g3" }]);
        link["bind"]["left"] = json!([
            { "guid": "g1", "name": "a.stl", "reason": "unanswered", "by": "shape" },
            { "guid": "gone", "name": "b.stl" },
        ]);
        let entries = [
            ("Metadata/plate_1.png", 1),
            ("3D/Objects/object_1.model", 5),
            ("_rels/.rels", 1),
        ];
        let parts = "<object id=\"1\"><metadata key=\"name\" value=\"box\"/>\
                     <part id=\"1\" uuid=\"g1\"></part></object>";
        write_linked(&file, &entries, &json!([link, {}]), parts);
        let mut row = serde_json::to_value(&rescan(&dir.0)[&file]).unwrap();
        for of_the_file in ["size", "modifiedMs"] {
            assert!(row[of_the_file].take().is_u64());
        }
        let source = json!({
            "kind": "part",
            "document_id": "doc1", "document_name": "sample",
            "wvm": "w", "wvm_id": "ws1",
            "element_id": "e1", "element_name": "tab e1", "element_type": "PARTSTUDIO",
            "part_id": "JHD", "part_name": "JHD",
            "name_default": false, "name_unique": true,
            "body_type": "solid", "assembly": null,
            "configuration": "", "configuration_from": "picked", "configuration_label": "",
        });
        let link = json!({
            "id": "l_1",
            "source": source,
            "requestKey": "key",
            "meshFile": "JHD.stl",
            "sig": "e:t1",
            "fpCad": "abc",
            "modifiedAt": "2026-11-30T00:00:00.000Z",
            "exportedAt": "2026-12-01T00:00:00.000Z",
            "pieces": 1,
            "detached": false,
            "noPart": false,
            "left": [{ "guid": "g1", "name": "a.stl" }],
        });
        let expected = json!({
            "readAs": 2,
            "size": null,
            "modifiedMs": null,
            "project": {
                "projectId": "p_1", "links": [link], "unreadable": 1, "pictureOld": true,
            },
            "error": null,
        });
        assert_eq!(row, expected);

        // A picture that cannot be shown is not an old one.
        let entries = entries.map(|(name, at)| match at {
            1 if name.contains("plate_1") => ("Metadata/plate_3.png", at),
            _ => (name, at),
        });
        write_linked(&file, &entries, &json!([]), parts);
        let row = serde_json::to_value(&rescan(&dir.0)[&file]).unwrap();
        let project = json!({
            "projectId": "p_1", "links": [], "unreadable": 0, "pictureOld": false,
        });
        assert_eq!(row["project"], project);
    }

    #[test]
    fn a_missing_library_is_empty_and_moved_projects_follow() {
        let dir = TempDir::new();
        assert!(rescan(&dir.0.join("none")).is_empty());
        let link = link_json("l_1", &part(), "e:t1", "abc");
        write_project(&dir.0.join("a/a.3mf"), &[link]);
        let old = rescan(&dir.0);
        std::fs::rename(dir.0.join("a"), dir.0.join("b")).unwrap();
        let new = scan(&dir.0, &old).unwrap();
        assert_eq!(new.keys().collect::<Vec<_>>(), [&dir.0.join("b/a.3mf")]);
    }

    #[tokio::test]
    async fn the_view_leaves_other_projects_out_but_shows_damaged_ones() {
        let (dir, cache) = (TempDir::new(), TempDir::new());
        write_zip(&dir.0.join("other.3mf"), &[("3D/3dmodel.model", b"x")]);
        std::fs::write(dir.0.join("damaged.3mf"), b"x").unwrap();
        write_project(
            &dir.0.join("box/box.3mf"),
            &[link_json("l_1", &part(), "e:t1", "abc")],
        );
        let v = view(
            &dir.0,
            &cache.0,
            rescan(&dir.0),
            None,
            &Modified::new(),
            &BTreeSet::new(),
        )
        .await;
        let mut names: Vec<_> = v.projects.iter().map(|p| p.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["box", "damaged"]);
        let boxed = v.projects.iter().find(|p| p.name == "box").unwrap();
        assert_eq!(boxed.folder, "box");
        assert_eq!(boxed.links[0].state, LinkState::NotChecked);
    }

    #[tokio::test]
    async fn the_state_comes_from_the_caches() {
        let (dir, cache, fake) = (TempDir::new(), TempDir::new(), Fake::new());
        let source = part();
        let file = dir.0.join("box/box.3mf");
        let ours = [file.clone()].into();
        let now = state(&fake, &cache.0, "1").await;
        let first = pinned::export(&fake, &cache.0, &source, &now)
            .await
            .unwrap();
        let used = link_json("l_1", &source, "e:t1", &first.export.fp.cad);
        write_project(&file, &[used]);
        let shown = async || {
            let v = view(
                &dir.0,
                &cache.0,
                rescan(&dir.0),
                None,
                &Modified::new(),
                &ours,
            )
            .await;
            v.projects[0].links[0].state
        };
        assert_eq!(shown().await, LinkState::Current);

        // The list of documents alone tells that it may have changed.
        for (modified, state) in [("1", LinkState::Current), ("2", LinkState::TabChanged)] {
            let listed = [("doc1".to_string(), modified.to_string())].into();
            let v = view(&dir.0, &cache.0, rescan(&dir.0), None, &listed, &ours).await;
            assert_eq!(v.projects[0].links[0].state, state);
        }

        // The tab changed, but the part did not.
        fake.change("mid2", &[("e1", "t2")], 5.0);
        let now = state(&fake, &cache.0, "2").await;
        assert_eq!(shown().await, LinkState::TabChanged);
        pinned::export(&fake, &cache.0, &source, &now)
            .await
            .unwrap();
        assert_eq!(shown().await, LinkState::Current);

        fake.change("mid3", &[("e1", "t3")], 6.0);
        let now = state(&fake, &cache.0, "3").await;
        pinned::export(&fake, &cache.0, &source, &now)
            .await
            .unwrap();
        let calls = fake.calls();
        assert_eq!(shown().await, LinkState::UpdateAvailable);

        let mut v = view(
            &dir.0,
            &cache.0,
            rescan(&dir.0),
            None,
            &Modified::new(),
            &ours,
        )
        .await;
        let newest = v.projects[0].links[0].newest.clone();
        let all: Vec<Due> = vec![(file.clone(), "l_1".into(), newest)];
        assert_eq!(v.updates().next().unwrap().2, all);
        assert_eq!(v.counts().next(), Some((file.as_path(), 1, 0)));
        // Nothing in a project from somebody else: not asked for ...
        let link = v.projects[0].links[0].link.clone();
        let theirs = (PathBuf::from("/theirs.3mf"), link.clone());
        let links = vec![(file.clone(), link), theirs];
        let followed = only_known(links, &ours);
        assert_eq!(followed.len(), 1);
        assert_eq!(followed[0].0, file);
        // ... and not updated by itself.
        v.projects[0].known = false;
        assert_eq!(v.updates().count(), 0);

        fake.change("mid4", &[("e2", "t1")], 6.0);
        state(&fake, &cache.0, "4").await;
        assert_eq!(shown().await, LinkState::SourceMissing);
        assert_eq!(fake.calls(), calls + 2, "looking costs nothing");
    }

    #[tokio::test]
    async fn an_unsaved_update_is_not_up_to_date_when_onshape_goes_back() {
        let (dir, cache, fake) = (TempDir::new(), TempDir::new(), Fake::new());
        let file = dir.0.join("box/box.3mf");
        let ours = [file.clone()].into();
        let mut sources = sources("e1", &["JHD", "JFD"]).into_iter();
        let (lid, pin) = (sources.next().unwrap(), sources.next().unwrap());
        // What each part is at a state of the document, as an entry of a link.
        let at = async |n: &str, height: f32| {
            fake.change(&format!("mid{n}"), &[("e1", &format!("t{n}"))], height);
            let now = state(&fake, &cache.0, n).await;
            let mut entries = vec![];
            for (id, source) in [("l_1", &lid), ("l_2", &pin)] {
                let e = pinned::export(&fake, &cache.0, source, &now).await;
                let cad = e.unwrap().export.fp.cad;
                entries.push(link_json(id, source, &format!("e:t{n}"), &cad));
            }
            entries
        };
        let shows = async |open: InOpen| {
            let open = Some((file.clone(), open));
            let index = rescan(&dir.0);
            let v = view(&dir.0, &cache.0, index, open, &Modified::new(), &ours).await;
            let states: Vec<_> = v.projects[0].links.iter().map(|l| l.state).collect();
            // The list, the number for the program around the page, and what
            // the command behind "Update" takes.
            let updates = states.iter().filter(|s| **s == LinkState::UpdateAvailable);
            let updates = updates.count();
            assert_eq!(v.counts().next().unwrap().1, updates);
            assert_eq!(v.projects[0].updates.len(), updates);
            states
        };
        let shown = async |unsaved: &[Value]| {
            let id = |l: &Value| l["id"].as_str().unwrap().to_string();
            let unsaved = unsaved.iter().map(|l| (id(l), l.clone())).collect();
            shows(InOpen::Taken(unsaved)).await
        };
        let told = async |links: &[Value], without: &[&str]| {
            let without = without.iter().map(|s| s.to_string()).collect();
            shows(InOpen::Told(links.to_vec(), without)).await
        };
        let saved = at("1", 5.0).await;
        write_project(&file, &saved[..1]);
        // Read for a send, after the list of documents.
        let index = rescan(&dir.0);
        let read = cached_snapshots(&cache.0, &index).await;
        let link = &index[&file].project.as_ref().unwrap().links[0];
        for (listed, changed) in [("0", false), ("1", false), ("2", true)] {
            let listed = [("doc1".to_string(), listed.to_string())].into();
            assert_eq!(may_have_changed(link, &read, &listed), changed);
        }
        assert_eq!(shown(&[]).await, [LinkState::Current]);
        // The open project gets the lid as it is now, and the pin.
        let has = at("2", 6.0).await;
        let not_saved = LinkState::InOpenProject;
        assert_eq!(shown(&has[..1]).await, [not_saved]);
        assert_eq!(shown(&has).await, [not_saved, not_saved]);
        // Back to the shape that is in the file.
        at("3", 5.0).await;
        assert_eq!(shown(&[]).await, [LinkState::Current]);
        let update = LinkState::UpdateAvailable;
        assert_eq!(
            shown(&has[..1]).await,
            [update],
            "the app has another shape"
        );
        assert_eq!(shown(&has).await, [update, update]);
        // Saved without a word of it: what is remembered is in the file.
        write_project(&file, &has);
        assert_eq!(shown(&has).await, [update, update]);
        at("4", 6.0).await;
        assert_eq!(shown(&has).await, [LinkState::Current, LinkState::Current]);
        // The project says itself what it has: that, one undone since, one
        // undone to before the last save, and one whose part was deleted.
        let current = LinkState::Current;
        assert_eq!(told(&has, &[]).await, [current, current]);
        assert_eq!(told(&has[..1], &[]).await, [current]);
        assert_eq!(told(&saved, &[]).await, [update, update]);
        let deleted = told(&has, &["l_2"]).await;
        assert_eq!(deleted, [current, LinkState::NoPart]);
        at("5", 5.0).await;
        assert_eq!(told(&has, &[]).await, [update, update]);
        assert_eq!(told(&saved, &[]).await, [not_saved, not_saved]);
        assert!(told(&[], &[]).await.is_empty());
    }

    #[tokio::test]
    async fn a_project_stays_known() {
        let dir = TempDir::new();
        let file = dir.0.join(KNOWN_FILE);
        assert!(known(&file).await.unwrap().is_empty());
        for path in ["/a.3mf", "/b.3mf", "/a.3mf"] {
            add_known(&file, Path::new(path)).await.unwrap();
        }
        assert_eq!(known(&file).await.unwrap().len(), 2);
        // Damaged: from its copy, and without one it is left as it is.
        std::fs::write(&file, "{").unwrap();
        assert_eq!(known(&file).await.unwrap().len(), 2);
        std::fs::write(file.with_extension("json.bak"), "{").unwrap();
        assert!(add_known(&file, Path::new("/c.3mf")).await.is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{");
    }

    #[cfg(unix)]
    #[test]
    fn a_project_is_the_same_one_by_another_path() {
        let dir = TempDir::new();
        let file = dir.0.join("lib/box.3mf");
        write_project(&file, &[]);
        std::os::unix::fs::symlink(dir.0.join("lib"), dir.0.join("other")).unwrap();
        let index = rescan(&dir.0.join("lib"));
        for path in [&file, &dir.0.join("other/box.3mf")] {
            assert_eq!(listed_as(&index, path), file);
        }
        let away = dir.0.join("away.3mf");
        assert_eq!(listed_as(&index, &away), away);
    }

    #[test]
    fn states_that_need_no_export() {
        let raw = link_json("l_1", &part(), "e:t1", "abc");
        let mut link = link::parse(&serde_json::json!({
            "schema": link::SCHEMA, "links": [raw]
        }))
        .unwrap()
        .links
        .remove(0);
        link.modified_at = Some("2026-12-01T00:00:00.000Z".into());
        assert_eq!(link_state(&link, &Known::default()), LinkState::NotChecked);
        let old = Known {
            sig: Some("e:t0".into()),
            gone: false,
            modified_at: Some("2026-11-01T00:00:00.000Z".into()),
            read_at: Some("2026-12-01T09:00:00.000Z".into()),
            fp_cad: Some("other".into()),
            mesh: None,
        };
        assert_eq!(
            link_state(&link, &old),
            LinkState::NotChecked,
            "the project is ahead of this computer"
        );
        // The part went back to a shape that it had before.
        let known = Known {
            modified_at: Some("2026-12-02T00:00:00.000Z".into()),
            ..old.clone()
        };
        assert_eq!(link_state(&link, &known), LinkState::UpdateAvailable);
        link.fp_cad = known.fp_cad.clone();
        assert_eq!(link_state(&link, &known), LinkState::Current);
        // Nobody reads the document of a part from a version: only the assembly
        // around it changed.
        link.sig = Some("v:v7|a:m1".into());
        let version = Known {
            sig: Some("v:v7|a:m2".into()),
            modified_at: None,
            ..known.clone()
        };
        assert_eq!(link_state(&link, &version), LinkState::Current);
        link.no_part = true;
        assert_eq!(link_state(&link, &known), LinkState::NoPart);
        link.detached = true;
        assert_eq!(link_state(&link, &old), LinkState::Detached);
    }

    #[test]
    fn an_older_mesh_is_not_offered_as_an_update() {
        let raw = link_json("l_1", &part(), "e:t1", "abc");
        let data = serde_json::json!({ "schema": link::SCHEMA, "links": [raw] });
        let mut link = link::parse(&data).unwrap().links.remove(0);
        let (nine, ten) = ("2026-12-01T09:00:00.000Z", "2026-12-01T10:00:00.000Z");
        let time = Some("2026-12-01T00:00:00.000Z".to_string());
        let known = |modified_at: &Option<String>, read_at: &str, sig: &str| Known {
            sig: Some(sig.into()),
            modified_at: modified_at.clone(),
            read_at: Some(read_at.into()),
            gone: false,
            fp_cad: Some("other".into()),
            mesh: None,
        };
        // Links from before `doc_modified_at` have no time. An edit within the
        // minute before a send gives the new revision the time of the old one.
        for (used, seen) in [(&None, &time), (&time, &time), (&time, &None)] {
            link.modified_at.clone_from(used);
            link.exported_at = Some(ten.into());
            let state = link_state(&link, &known(seen, nine, "e:t0"));
            assert_eq!(state, LinkState::NotChecked, "{used:?} {seen:?}");
            link.exported_at = Some(nine.into());
            let state = link_state(&link, &known(seen, ten, "e:t2"));
            assert_eq!(state, LinkState::UpdateAvailable, "{used:?} {seen:?}");
        }
        // Onshape's times say which one is newer: our clocks do not matter.
        link.modified_at.clone_from(&time);
        link.exported_at = Some(ten.into());
        let later = Some("2026-12-02T00:00:00.000Z".to_string());
        let state = link_state(&link, &known(&later, nine, "e:t2"));
        assert_eq!(state, LinkState::UpdateAvailable);
        // Only the assembly around the part changed: its mesh cannot go back.
        link.modified_at = None;
        link.sig = Some("v:v7|a:m1".into());
        let mut moved = known(&time, nine, "v:v7|a:m2");
        moved.fp_cad.clone_from(&link.fp_cad);
        assert_eq!(link_state(&link, &moved), LinkState::Current);
    }

    #[test]
    fn settings_have_defaults_and_survive_unknown_keys() {
        let s: ProjectSettings = serde_json::from_str(r#"{"later": 1}"#).unwrap();
        assert_eq!(s, ProjectSettings::default());
        assert_eq!(s.updates, UpdatePolicy::OnClick);
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({ "library": null, "updates": "onClick", "objects": "perPart" })
        );
    }
}
