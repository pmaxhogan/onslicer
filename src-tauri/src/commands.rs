//! Tauri commands for the document browser. JSON shapes: src/types.ts.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::ipc::Response;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex as AsyncMutex;

use crate::checks::{self, Checks};
use crate::configs;
use crate::data;
use crate::library::{self, ObjectLayout};
use crate::link::{self, Unsaved};
use crate::model::*;
use crate::onshape::Onshape;
use crate::pinned;
use crate::project::{self, NewPart, Swap};
use crate::receiver::{self, Pick};
use crate::server;
use crate::settings;
use crate::slicers::{self, Slicers};
use crate::source;
use crate::tool::{Answers, Cli, Outcome};
use crate::updates;

#[tauri::command]
pub async fn get_docs(app: AppHandle, refresh: Refresh) -> Result<DocsResult, String> {
    data::get_docs(&app, refresh).await
}

#[tauri::command]
pub async fn get_elements(
    app: AppHandle,
    doc: Doc,
    refresh: Refresh,
) -> Result<ElementsResult, String> {
    data::get_elements(&app, &doc, refresh).await
}

#[tauri::command]
pub async fn peek_parts(
    app: AppHandle,
    doc_id: String,
    element_id: String,
) -> Result<Option<PartsCache>, String> {
    data::peek_parts(&app, &doc_id, &element_id).await
}

#[tauri::command]
pub async fn get_parts(
    app: AppHandle,
    doc: Doc,
    element_id: String,
    refresh: bool,
) -> Result<PartsResult, String> {
    data::get_parts(&app, &doc, &element_id, refresh).await
}

/// The cached configuration inputs of a tab, null when they were not fetched
/// for its current microversion. No API call.
#[tauri::command]
pub async fn peek_inputs(
    app: AppHandle,
    doc: Doc,
    el: Element,
) -> Result<Option<configs::Inputs>, String> {
    configs::peek(&app, &doc, &el).await
}

/// The configuration inputs of a tab (1 call, then cached).
#[tauri::command]
pub async fn get_inputs(app: AppHandle, doc: Doc, el: Element) -> Result<configs::Inputs, String> {
    configs::inputs(&app, &doc, &el).await
}

/// The configuration that `picks` stand for.
#[tauri::command]
pub async fn encode_configuration(
    app: AppHandle,
    doc: Doc,
    el: Element,
    picks: configs::Picks,
) -> Result<configs::Configuration, String> {
    configs::configuration(&app, &doc, &el, &picks).await
}

/// The parts or instances of a tab in one configuration.
#[tauri::command]
pub async fn get_configured_parts(
    app: AppHandle,
    doc: Doc,
    el: Element,
    configuration: String,
) -> Result<PartsResult, String> {
    data::get_configured_parts(&app, &doc, &el, &configuration, false).await
}

/// The tab a link from the browser is of.
#[tauri::command]
pub fn read_link(text: String) -> Result<Pick, String> {
    receiver::read_link(&text)
}

/// A document as it is now, whether or not it is in the list (1 call).
#[tauri::command]
pub async fn find_doc(app: AppHandle, id: String) -> Result<Doc, String> {
    data::find_doc(&app, &id).await
}

/// The choices an encoded configuration stands for.
#[tauri::command]
pub async fn read_picks(
    app: AppHandle,
    doc: Doc,
    el: Element,
    configuration: String,
) -> Result<configs::Picks, String> {
    let inputs = configs::inputs(&app, &doc, &el).await?;
    Ok(configs::picks(&inputs, &configuration))
}

/// Where a send goes.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SendTo {
    /// `template`: the project whose printer, filament and print settings the
    /// new one gets.
    New {
        name: String,
        template: PathBuf,
    },
    Existing {
        path: PathBuf,
    },
    /// The program around the page has the project open: it gets the files
    /// and puts them in (`Sent::staged`).
    Open {
        path: PathBuf,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sent {
    #[serde(flatten)]
    written: project::Written,
    /// Parts Onshape did not export, and why.
    failed: Vec<String>,
    /// For the host; its answer goes to `finish_staged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    staged: Option<AddParts>,
}

/// The payload of `host.addParts`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddParts {
    project_path: PathBuf,
    parts: Vec<AddedPart>,
    one_object: Option<String>,
}

#[derive(Serialize)]
pub struct AddedPart {
    file: PathBuf,
    copies: usize,
    link: Value,
}

/// The payload of `host.reloadLinked`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReloadLinked {
    project_path: PathBuf,
    updates: Vec<ReloadedLink>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReloadedLink {
    link_id: String,
    old_file: Option<PathBuf>,
    new_file: PathBuf,
    link: Value,
}

/// Files that wait for the host's answer, with their projects. Lost with the
/// program; the files are then newer than the project, which an update copes
/// with (`project::swap`).
static STAGED: Mutex<Vec<(PathBuf, Swap)>> = Mutex::new(vec![]);

fn staged() -> MutexGuard<'static, Vec<(PathBuf, Swap)>> {
    STAGED.lock().unwrap_or_else(|e| e.into_inner())
}

fn remember_staged(project: &Path, swaps: &[Swap]) {
    let mut all = staged();
    all.retain(|(p, s)| p != project || !swaps.iter().any(|n| n.link == s.link));
    all.extend(swaps.iter().map(|s| (project.to_path_buf(), s.clone())));
}

/// What the host said about each link: the files of those it did not take are
/// put back.
#[tauri::command]
pub async fn finish_staged(
    app: AppHandle,
    path: PathBuf,
    taken: Vec<String>,
    refused: Vec<String>,
) -> Result<(), String> {
    let (mut back, mut has) = (vec![], Unsaved::new());
    staged().retain(|(project, swap)| {
        if *project != path {
            return true;
        }
        let no = refused.contains(&swap.link);
        let yes = !no && taken.contains(&swap.link);
        if no {
            back.push(swap.clone());
        } else if yes {
            has.insert(swap.link.clone(), swap.entry.clone());
        }
        !no && !yes
    });
    project::undo(&back).await;
    // Its file does not say so before it is saved.
    app.state::<Checks>().take(&path, has);
    library::list(&app).await.map(|_| ())
}

/// Looks for changed parts of all projects in Onshape and fetches them, now.
#[tauri::command]
pub async fn check_projects(app: AppHandle) -> Result<library::LibraryView, String> {
    checks::check(&app, true, false).await
}

/// The user looks at the projects: checks them soon, if that is worth it.
#[tauri::command]
pub fn look_at_projects(checks: State<'_, Checks>) {
    checks.look();
}

/// How the checks for changes stand. Held until that is newer than `after`,
/// or for a while.
#[tauri::command]
pub async fn get_check_status(
    checks: State<'_, Checks>,
    after: Option<u64>,
) -> Result<checks::Status, String> {
    Ok(checks.status(after, server::HOLD).await)
}

/// The changes of a project that are ready to go in.
async fn ready(
    app: &AppHandle,
    path: &Path,
) -> Result<(PathBuf, Vec<project::Change>, Vec<String>), String> {
    let path = library::known_project(app, path).await?;
    let links = library::links(app, Some(&path)).await?;
    let links: Vec<_> = links.into_iter().map(|(_, l)| l).collect();
    let dir = pinned::cache_dir(app)?;
    let (changes, problems) = updates::changes(&pinned::Live(app), &dir, &links).await;
    if changes.is_empty() {
        let why = match problems.is_empty() {
            true => "nothing to update".into(),
            false => problems.join("; "),
        };
        return Err(why);
    }
    Ok((path, changes, problems))
}

#[derive(Serialize)]
pub struct ProjectUpdate {
    #[serde(flatten)]
    pub updated: project::Updated,
    problems: Vec<String>,
}

/// Puts the fetched meshes into a closed project. `answers`: to the
/// outcomes "moved" and "unsure".
#[tauri::command]
pub async fn update_project(
    app: AppHandle,
    path: PathBuf,
    answers: Answers,
) -> Result<ProjectUpdate, String> {
    let done = update_closed(&app, &path, &answers).await?;
    // The host reads the count, and may have no page that lists them again.
    let _ = library::list(&app).await;
    Ok(done)
}

static UPDATE_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(AsyncMutex::default);

pub async fn update_closed(
    app: &AppHandle,
    path: &Path,
    answers: &Answers,
) -> Result<ProjectUpdate, String> {
    // The user can click while the "automatic" setting is at work.
    let _guard = UPDATE_LOCK.lock().await;
    let tool = Cli::find()?;
    let (path, changes, problems) = ready(app, path).await?;
    let updated = project::update(&tool, &path, &changes, answers).await?;
    Ok(ProjectUpdate { updated, problems })
}

/// The same for a project that is open in the host: what to send there.
#[tauri::command]
pub async fn stage_update(app: AppHandle, path: PathBuf) -> Result<ReloadLinked, String> {
    let (path, changes, _) = ready(&app, &path).await?;
    let open = app.state::<Checks>().in_open(&path);
    let staged = project::stage_update(&path, &changes, &open).await?;
    let project::Staged { swaps, links } = staged;
    remember_staged(&path, &swaps);
    let updates = swaps
        .into_iter()
        .zip(links)
        .map(|(swap, link)| ReloadedLink {
            link_id: swap.link,
            old_file: swap.old,
            new_file: swap.file,
            link,
        });
    Ok(ReloadLinked {
        updates: updates.collect(),
        project_path: path,
    })
}

/// Puts `picked` (parts of a studio, or instances of an assembly) into a
/// project, one mesh per distinct part. A document that changed costs 3 calls,
/// a part that changed 1.
#[tauri::command]
pub async fn send_to_project(
    app: AppHandle,
    doc: Doc,
    el: Element,
    configuration: configs::Configuration,
    picked: Vec<Part>,
    to: SendTo,
) -> Result<Sent, String> {
    // Everything that can fail without Onshape goes first.
    let mut layout = library::project_settings(&app)?.objects;
    match &to {
        SendTo::New { template, .. } => library::check_template(template)?,
        SendTo::Existing { path } | SendTo::Open { path } => {
            library::known_project(&app, path).await?;
        }
    }
    let tool = match &to {
        SendTo::Open { .. } => None,
        _ => {
            let tool = Cli::find()?;
            if !tool.abilities().await?.group {
                layout = ObjectLayout::PerPart;
            }
            Some(tool)
        }
    };
    let none = configs::Picks::default();
    let defaults = || configs::configuration(&app, &doc, &el, &none);
    let configuration = configs::named(configuration, defaults).await?;
    let listed = data::get_configured_parts(&app, &doc, &el, &configuration.value, false).await?;
    let sources = source::part_sources(&doc, &el, &configuration, &listed.data.items, &picked)?;
    if sources.is_empty() {
        return Err("no parts that can be printed".into());
    }
    let dir = pinned::cache_dir(&app)?;
    let remote = pinned::Live(&app);
    let state = pinned::snapshot_for_send(&remote, &dir, &doc).await?;
    let snapshots = [(doc.id.clone(), state)].into();
    let exports = pinned::export_all(&remote, &dir, &sources, &snapshots).await;
    let (mut parts, mut failed) = (vec![], vec![]);
    for (export, source) in exports.into_iter().zip(&sources) {
        match export {
            Ok(p) => parts.push(NewPart::new(p, &snapshots)),
            Err(e) => failed.push(format!("{}: {e}", source.part_name)),
        }
    }
    if parts.is_empty() {
        return Err(failed.join("; "));
    }
    let mut staged = None;
    let written = match (&to, &tool) {
        (SendTo::New { name, template }, Some(tool)) => {
            let library = library::library_dir(&app)?;
            let written = project::create(tool, &library, name, template, &parts, layout).await?;
            if let Some(path) = &written.path {
                if let Err(e) = library::know(&app, path).await {
                    eprintln!("a new project counts as somebody else's: {e}");
                }
            }
            written
        }
        (SendTo::Existing { path }, Some(tool)) => project::add(tool, path, &parts, layout).await?,
        (SendTo::Open { path }, _) => {
            let open = app.state::<Checks>().in_open(path);
            let new = project::stage_add(&Cli::find()?, path, &parts, layout, &open).await?;
            remember_staged(path, &new.staged.swaps);
            let added = new.staged.swaps.len();
            let swaps = new.staged.swaps.into_iter();
            let parts = swaps.zip(new.copies).zip(new.staged.links);
            let parts = parts.map(|((swap, copies), link)| AddedPart {
                file: swap.file,
                copies,
                link,
            });
            staged = (added > 0).then(|| AddParts {
                project_path: path.clone(),
                parts: parts.collect(),
                one_object: new.one_object,
            });
            project::Written {
                path: Some(path.clone()),
                added,
                present: new.present,
                outcome: Outcome::Done { warnings: vec![] },
            }
        }
        (_, None) => return Err("the project tool is missing".into()),
    };
    Ok(Sent {
        written,
        failed,
        staged,
    })
}

/// What the project tool at hand can do, and where the program around the page
/// may write a project with its current settings, for use as a template.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTool {
    /// Why no project can be written.
    missing: Option<String>,
    can_add: bool,
    can_group: bool,
    template: PathBuf,
}

#[tauri::command]
pub async fn get_project_tool(app: AppHandle) -> Result<ProjectTool, String> {
    // The host only writes to a file of this name.
    let template = data::data_path(&app, "cache/onslicer-template.3mf")?;
    if let Some(folder) = template.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    }
    let can = match Cli::find() {
        Ok(cli) => cli.abilities().await,
        Err(e) => Err(e),
    };
    let missing = can.as_ref().err().cloned();
    let can = can.unwrap_or_default();
    Ok(ProjectTool {
        missing,
        can_add: can.add,
        can_group: can.group,
        template,
    })
}

/// A project file to take the settings from.
#[tauri::command]
pub async fn pick_template(app: AppHandle) -> Result<Option<PathBuf>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Take the printer and print settings from")
        .add_filter("Project", &["3mf"])
        .blocking_pick_file();
    picked
        .map(|f| f.into_path().map_err(|e| e.to_string()))
        .transpose()
}

/// The part instances of an assembly, shaped like a part list.
#[tauri::command]
pub async fn get_asm_items(
    app: AppHandle,
    doc: Doc,
    element_id: String,
    refresh: bool,
) -> Result<PartsResult, String> {
    data::get_asm_items(&app, &doc, &element_id, refresh).await
}

/// Raw PNG bytes (an ArrayBuffer in the UI); empty when the doc has no
/// thumbnail.
#[tauri::command]
pub async fn get_thumb(app: AppHandle, doc: Doc) -> Result<Response, String> {
    let bytes = data::get_thumb(&app, &doc).await?;
    Ok(Response::new(bytes.unwrap_or_default()))
}

/// Raw PNG bytes of a tab's thumbnail (`part` null) or one part's; empty when
/// it has none.
#[tauri::command]
pub async fn get_item_thumb(
    app: AppHandle,
    doc: Doc,
    el: Element,
    part: Option<Part>,
    may_ask: bool,
) -> Result<Response, String> {
    let bytes = data::get_item_thumb(&app, &doc, &el, part.as_ref(), may_ask).await?;
    Ok(Response::new(bytes.unwrap_or_default()))
}

/// Re-export in place without opening anything.
#[tauri::command]
pub async fn save_export(app: AppHandle, target: ExportTarget) -> Result<SaveResult, String> {
    let saved = data::save(&app, &target).await?;
    let part = target.part.as_ref().map(|p| p.part_id.as_str());
    let configuration = target.configuration.as_ref().map(|c| c.value.as_str());
    let key = export_key(&target.doc.id, &target.el.id, part, configuration);
    app.state::<Checks>().saved(&key);
    Ok(saved)
}

/// Export, then open the file in the selected slicer.
#[tauri::command]
pub async fn print_export(
    app: AppHandle,
    slicers: State<'_, Slicers>,
    target: ExportTarget,
) -> Result<SaveResult, String> {
    let res = save_export(app.clone(), target).await?;
    slicers::launch(&app, &slicers, Path::new(&res.file))?;
    Ok(res)
}

/// Re-export a target from its export record, `key` as in `ExportCheck::stale`.
/// Gives the name of the file.
pub async fn auto_save(app: &AppHandle, key: &str) -> Result<String, String> {
    app.state::<Onshape>().background_allowed(app)?;
    let file = PathBuf::from(data::resave(app, key).await?.file);
    let name = file.file_name().unwrap_or_default();
    Ok(name.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn list_tracked(app: AppHandle) -> Result<Vec<Tracked>, String> {
    data::list_tracked(&app).await
}

/// Stop following an export; its file stays.
#[tauri::command]
pub async fn untrack_export(app: AppHandle, key: String) -> Result<(), String> {
    data::untrack(&app, &key).await
}

/// Shows the folder with the exported files in Explorer or Finder.
#[tauri::command]
pub async fn open_exports(app: AppHandle) -> Result<(), String> {
    let dir = data::exports_dir(&app)?;
    let program = if cfg!(windows) { "explorer" } else { "open" };
    std::process::Command::new(program)
        .arg(&dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open {}: {e}", dir.display()))
}

/// The projects in the library and the state of their links. No API call.
#[tauri::command]
pub async fn list_projects(app: AppHandle) -> Result<library::LibraryView, String> {
    app.state::<Checks>().reconsider();
    library::list(&app).await
}

#[tauri::command]
pub fn get_project_settings(app: AppHandle) -> Result<library::ProjectSettings, String> {
    library::project_settings(&app)
}

#[tauri::command]
pub fn set_project_settings(
    app: AppHandle,
    settings: library::ProjectSettings,
) -> Result<(), String> {
    library::set_project_settings(&app, &settings)?;
    app.state::<Checks>().start_over();
    Ok(())
}

/// Asks for the library folder; unchanged settings when cancelled.
#[tauri::command]
pub async fn pick_library(app: AppHandle) -> Result<library::ProjectSettings, String> {
    let mut settings = library::project_settings(&app)?;
    let picked = app
        .dialog()
        .file()
        .set_title("Folder for projects")
        .blocking_pick_folder();
    if let Some(folder) = picked {
        settings.library = Some(folder.into_path().map_err(|e| e.to_string())?);
        library::set_project_settings(&app, &settings)?;
        app.state::<Checks>().start_over();
    }
    Ok(settings)
}

/// Opens a project of the library in the selected slicer.
#[tauri::command]
pub async fn open_project(
    app: AppHandle,
    slicers: State<'_, Slicers>,
    path: PathBuf,
) -> Result<(), String> {
    let path = library::known_project(&app, &path).await?;
    library::know(&app, &path).await?;
    slicers::launch(&app, &slicers, &path)
}

/// Shows a project of the library in Finder or Explorer.
#[tauri::command]
pub async fn reveal_project(app: AppHandle, path: PathBuf) -> Result<(), String> {
    let path = library::known_project(&app, &path).await?;
    slicers::reveal(&path)
}

/// Raw PNG bytes of the picture the slicer saved in a project, or empty.
#[tauri::command]
pub async fn get_project_thumb(app: AppHandle, path: PathBuf) -> Result<Response, String> {
    let path = library::known_project(&app, &path).await?;
    let bytes = tauri::async_runtime::spawn_blocking(move || link::read_thumb(&path))
        .await
        .map_err(|e| e.to_string())??;
    Ok(Response::new(bytes.unwrap_or_default()))
}

/// A link of a project of the library.
async fn link_of(app: &AppHandle, path: &Path, id: &str) -> Result<(PathBuf, link::Link), String> {
    let path = library::known_project(app, path).await?;
    let links = library::links(app, Some(&path)).await?;
    let found = links.into_iter().find(|(_, l)| l.id == id);
    Ok((path, found.ok_or("no such part in the project")?.1))
}

/// The mesh that a project keeps for one of its links, to draw it. Nothing when
/// there is none, or not the one of the revision `sig` when that is asked for.
#[tauri::command]
pub async fn get_kept_mesh(
    app: AppHandle,
    path: PathBuf,
    link: String,
    sig: Option<String>,
) -> Result<Response, String> {
    let (path, link) = link_of(&app, &path, &link).await?;
    let sig = sig.or(link.sig);
    let read = move || link::read_kept_mesh(&path, &link.id, sig.as_deref());
    let bytes = tauri::async_runtime::spawn_blocking(read)
        .await
        .map_err(|e| e.to_string())??;
    Ok(Response::new(bytes.unwrap_or_default()))
}

/// The mesh that an update of a link would put in, to draw it. Nothing when it is
/// not on this computer: a picture is no reason to ask Onshape.
#[tauri::command]
pub async fn get_new_mesh(app: AppHandle, path: PathBuf, link: String) -> Result<Response, String> {
    let (_, link) = link_of(&app, &path, &link).await?;
    let bytes = match updates::new_mesh(&pinned::cache_dir(&app)?, &link).await {
        Some(file) => mesh_up_to(&file, link::MAX_PICTURED).await?,
        None => vec![],
    };
    Ok(Response::new(bytes))
}

/// Only its head ([`link::MESH_HEAD`]) when it is larger than `most`: it would take
/// too long to draw.
async fn mesh_up_to(file: &Path, most: u64) -> Result<Vec<u8>, String> {
    let read = async {
        let file = tokio::fs::File::open(file).await?;
        let is_large = file.metadata().await?.len() > most;
        let read = if is_large {
            link::MESH_HEAD as u64
        } else {
            most
        };
        let mut bytes = vec![];
        file.take(read).read_to_end(&mut bytes).await?;
        Ok(bytes)
    };
    read.await.map_err(|e: std::io::Error| e.to_string())
}

/// The mesh of a part as it was exported for a project before, to draw it.
/// Nothing when Onshape would have to be asked, or for a very large one: a list
/// of parts has many pictures.
#[tauri::command]
pub async fn get_part_mesh(
    app: AppHandle,
    doc: Doc,
    el: Element,
    configuration: configs::Configuration,
    part: Part,
) -> Result<Response, String> {
    let nothing = || Ok(Response::new(vec![]));
    let configuration = if configuration.value.is_empty() {
        match configs::known_defaults(&app, &doc, &el).await {
            Some(defaults) => defaults,
            None => return nothing(),
        }
    } else {
        configuration
    };
    let part = [part];
    let sources = source::part_sources(&doc, &el, &configuration, &part, &part)?;
    let Some(source) = sources.first() else {
        return nothing();
    };
    let Some(file) = pinned::kept(&pinned::cache_dir(&app)?, &doc, source).await else {
        return nothing();
    };
    Ok(Response::new(mesh_up_to(&file, MAX_LISTED).await?))
}

/// 100,000 triangles.
const MAX_LISTED: u64 = 5 << 20;

/// Whether the parts have pictures when a project is made. Each one that is not
/// on this computer is a request to Onshape.
#[tauri::command]
pub fn get_send_pictures(app: AppHandle) -> Result<bool, String> {
    Ok(settings::store(&app)?
        .get(settings::SEND_PICTURES)
        .and_then(|v| v.as_bool())
        .unwrap_or(true))
}

#[tauri::command]
pub fn set_send_pictures(app: AppHandle, on: bool) -> Result<(), String> {
    settings::store(&app)?.set(settings::SEND_PICTURES, on);
    settings::flush(&app)
}

#[tauri::command]
pub fn get_auto_save(app: AppHandle) -> Result<bool, String> {
    Ok(settings::store(&app)?
        .get(settings::AUTO_SAVE)
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

#[tauri::command]
pub fn set_auto_save(app: AppHandle, on: bool) -> Result<(), String> {
    settings::store(&app)?.set(settings::AUTO_SAVE, on);
    settings::flush(&app)?;
    if on {
        // Catch up on whatever changed while it was off.
        app.state::<Checks>().start_over();
    }
    Ok(())
}

#[tauri::command]
pub fn get_call_stats(app: AppHandle, onshape: State<'_, Onshape>) -> CallStats {
    onshape.call_stats(&app)
}

/// Calls a year the plan allows with API keys.
#[tauri::command]
pub fn set_call_limit(app: AppHandle, limit: u32) -> Result<(), String> {
    if limit == 0 {
        return Err("the API call limit must be above 0".into());
    }
    settings::store(&app)?.set(settings::API_CALL_LIMIT, limit);
    settings::flush(&app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::TempDir;

    #[tokio::test]
    async fn of_a_mesh_over_the_limit_only_the_head_is_read() {
        let dir = TempDir::new();
        let file = dir.0.join("a.stl");
        std::fs::write(&file, [7; 100]).unwrap();
        assert_eq!(mesh_up_to(&file, 100).await.unwrap(), [7; 100]);
        assert_eq!(mesh_up_to(&file, 99).await.unwrap(), [7; link::MESH_HEAD]);
        assert!(mesh_up_to(&dir.0.join("none.stl"), 99).await.is_err());
    }
}
