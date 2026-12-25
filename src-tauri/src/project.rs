//! Making projects and adding parts to them: the meshes and the link data are
//! written here, the `.3mf` by the project tool (tool.rs). Nothing is left
//! behind when the tool refuses.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;

use crate::files;
use crate::library::ObjectLayout;
use crate::link;
use crate::model::sanitize;
use crate::pinned::{self, Pinned, Snapshots};
use crate::settings::now_iso;
use crate::source::{sig16, Kind, Source};
use crate::tool::{outcome, Outcome, Tool};

/// One write at a time, so that two sends cannot pick the same names.
static WRITING: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// A mesh on its way into a project.
#[derive(Clone, Debug)]
pub struct NewPart {
    pub pinned: Pinned,
    /// The source's whole signature, also of the assembly it was picked from.
    pub sig: String,
}

impl NewPart {
    pub fn new(pinned: Pinned, snapshots: &Snapshots) -> Self {
        let sig = pinned::current_signature(&pinned.export.source, snapshots)
            .unwrap_or_else(|| pinned.export.sig.clone());
        Self { pinned, sig }
    }

    fn source(&self) -> &Source {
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
    let link_data = folder.join(".onslicer").join("link.json");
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
    let data = tauri::async_runtime::spawn_blocking(move || link::read_data(&file))
        .await
        .map_err(|e| format!("reading the project failed: {e}"))??
        .ok_or("this project has no Onshape links")?;
    link::parse(&data)?;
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
    let have = data["links"].as_array().into_iter().flatten();
    let have = have
        .filter_map(|l| l["request_key"].as_str())
        .map(str::to_string)
        .collect();
    let (parts, present) = distinct(parts, have);
    if parts.is_empty() {
        return Ok(Written {
            path: Some(project.into()),
            added: 0,
            present,
            outcome: Outcome::Done { warnings: vec![] },
        });
    }
    // Also not over other files of the owner in that folder.
    if let Ok(entries) = std::fs::read_dir(folder) {
        used.extend(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase()),
        );
    }
    let mut files = vec![];
    let link_data = folder
        .join(".onslicer")
        .join(format!("{}.json", new_id("link-", 6)?));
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
    if !written {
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
    use crate::link::{parse, read_data, LinkedProject, LINK_ENTRY};
    use crate::pinned::tests::{sources, state, Fake};
    use crate::source::InAssembly;

    /// Stands in for the project tool: writes a file with the link data it was
    /// given and answers with the next of `answers` (0 when there is none).
    #[derive(Default)]
    pub struct FakeTool {
        pub calls: Mutex<Vec<Vec<String>>>,
        pub answers: Mutex<Vec<(i32, Value)>>,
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
            let mut answers = self.answers.lock().unwrap();
            let answer = match answers.is_empty() {
                true => (0, json!({ "findings": [] })),
                false => answers.remove(0),
            };
            if matches!(answer.0, 0 | 6) {
                let at = args.iter().position(|a| a == "--link-data").unwrap();
                let data = std::fs::read(&args[at + 1]).unwrap();
                for pair in args
                    .windows(2)
                    .filter(|p| p[0] == "--mesh" || p[0] == "--add")
                {
                    let file = pair[1].rsplit_once('*').map_or(pair[1].as_str(), |p| p.0);
                    assert!(Path::new(file).is_file(), "{file}");
                }
                write_zip(Path::new(&args[1]), &[(LINK_ENTRY, &data)]);
            }
            Ok(answer)
        }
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
        parse(&read_data(project).unwrap().unwrap()).unwrap()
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

        // Nothing new: the tool is not even started.
        let calls = tool.calls.lock().unwrap().len();
        let again = add(&tool, &project, &both, PER_PART).await.unwrap();
        assert_eq!((again.added, again.present.len()), (0, 2));
        assert_eq!(tool.calls.lock().unwrap().len(), calls);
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
        let p = linked(&made.path.unwrap());
        assert_eq!((p.links.len(), p.unreadable), (2, 0));
        for (link, part) in p.links.iter().zip(&new) {
            assert_eq!(link.sig.as_deref(), Some(part.sig.as_str()));
            // Both programs hash the mesh the same way.
            assert_eq!(link.fp_cad.as_ref(), Some(&part.pinned.export.fp.cad));
        }
    }
}
