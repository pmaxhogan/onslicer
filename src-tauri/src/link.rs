//! Reading `Auxiliaries/Onshape/link.json` (schema `onslicer.link/1`) out of a
//! project file. A link this version cannot read is reported, not dropped: the
//! file may come from a newer version.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::files::is_only_in_cloud;
use crate::names::{clean_link, cleaned};
use crate::source::Source;

pub const SCHEMA: &str = "onslicer.link/1";
pub const LINK_ENTRY: &str = "Auxiliaries/Onshape/link.json";
const SCHEMA_NAME: &str = "onslicer.link/";
const PARTS_ENTRY: &str = "Metadata/model_settings.config";
const MAX_LINK_DATA: u64 = 32 << 20;
/// 500,000 triangles. A larger part gets no picture.
pub const MAX_PICTURED: u64 = 25 << 20;
/// Of a larger one the page gets only this much, the head of an STL file: that is no
/// mesh, but tells it from none at all.
pub const MESH_HEAD: usize = 84;
/// The slicer's pictures are 512 x 512: 1 MB even without any compression.
const MAX_THUMB: u64 = 2 << 20;
/// In pixels, each way: a small file can hold a picture that takes gigabytes.
const MAX_THUMB_SIDE: u32 = 2048;
/// The slicer makes no more.
const MAX_PLATES: usize = 36;
const MAX_PARTS: u64 = 64 << 20;

/// What the library needs to know about a project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedProject {
    pub project_id: String,
    pub links: Vec<Link>,
    /// Links that could not be read.
    pub unreadable: usize,
    /// See [`has_old_picture`].
    pub picture_old: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub id: String,
    /// In the names of link.json (snake case), like everywhere else.
    pub source: Source,
    pub request_key: String,
    pub mesh_file: String,
    pub sig: Option<String>,
    pub fp_cad: Option<String>,
    /// When the part's document was last changed at that revision, as Onshape
    /// said it. Unlike our own clock it is the same on every computer.
    pub modified_at: Option<String>,
    /// By the clock of the computer that exported the mesh.
    pub exported_at: Option<String>,
    /// Cut or split-off bodies made from this part in the slicer.
    pub pieces: usize,
    /// Kept without a source on purpose; never checked.
    pub detached: bool,
    /// The program that has the project open says that no part belongs to it.
    /// Nothing to update before it is sent again.
    pub no_part: bool,
    /// Parts that stayed old when the rest of the link was updated, since
    /// nothing says which body of the new mesh they are.
    pub left: Vec<Left>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Left {
    pub guid: String,
    pub name: String,
}

impl Link {
    /// Whether changes in Onshape matter to it.
    pub fn followed(&self) -> bool {
        !self.detached && !self.no_part
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn parse_link(v: &Value) -> Option<Link> {
    let (applied, bind) = (&v["applied"], &v["bind"]);
    Some(Link {
        id: text(&v["id"])?,
        source: serde_json::from_value(v["source"].clone()).ok()?,
        request_key: text(&v["request_key"])?,
        mesh_file: text(&v["mesh_file"])?,
        sig: text(&applied["sig"]),
        fp_cad: text(&applied["fp"]["cad"]),
        modified_at: text(&applied["doc_modified_at"]),
        exported_at: text(&applied["exported_at"]),
        pieces: bind["pieces"].as_array().map_or(0, Vec::len),
        detached: v["detached"].as_bool().unwrap_or(false),
        no_part: false,
        left: bind["left"]
            .as_array()
            .into_iter()
            .flatten()
            .map(left)
            .collect(),
    })
}

fn left(v: &Value) -> Left {
    Left {
        guid: text(&v["guid"]).unwrap_or_default(),
        name: cleaned(v["name"].as_str().unwrap_or_default()),
    }
}

/// By link id: entries that a project open in the slicer has and its file does
/// not yet, with the mesh hash (`applied.fp.cad`) of what the part got.
pub type Unsaved = BTreeMap<String, Value>;

/// Leaves out what the file says by now: a save can go unnoticed when the next
/// edit follows at once.
fn newer<'a>(unsaved: &'a Unsaved, id: &str, sig: Option<&str>) -> Option<&'a Value> {
    let entry = unsaved.get(id)?;
    (entry["applied"]["sig"].as_str() != sig).then_some(entry)
}

/// What the open project has, which its file may not say yet.
#[derive(Clone, Debug, PartialEq)]
pub enum InOpen {
    /// All that it took from us. It does not say when the user undoes that.
    Taken(Unsaved),
    /// All its links as it says itself, and the ids of those without a part.
    Told(Vec<Value>, BTreeSet<String>),
}

impl Default for InOpen {
    fn default() -> Self {
        Self::Taken(Unsaved::new())
    }
}

/// Makes `links` what the open project has. Returns the ids of those that its
/// file does not have like that.
pub fn put_open(links: &mut Vec<Link>, open: &InOpen) -> BTreeSet<String> {
    match open {
        InOpen::Taken(unsaved) => put_unsaved(links, unsaved),
        InOpen::Told(all, without_part) => {
            let saved = std::mem::take(links);
            let is_saved = |l: &Link| saved.iter().any(|s| s.id == l.id && s.sig == l.sig);
            *links = all.iter().filter_map(parse_link).collect();
            for link in links.iter_mut() {
                link.no_part = without_part.contains(&link.id);
                // Only its file says which of them are still there.
                let saved = saved.iter().find(|s| s.id == link.id);
                link.left = saved.map(|s| s.left.clone()).unwrap_or_default();
            }
            let new = links.iter().filter(|l| !is_saved(l));
            new.map(|l| l.id.clone()).collect()
        }
    }
}

/// The same for link data as it is in the file.
pub fn put_open_data(data: &mut Value, open: &InOpen) {
    match open {
        InOpen::Taken(unsaved) => put_unsaved_data(data, unsaved),
        InOpen::Told(all, _) => {
            data["links"] = all.clone().into();
            let links = data["links"].as_array_mut().into_iter().flatten();
            links.for_each(clean_link);
        }
    }
}

fn put_unsaved(links: &mut Vec<Link>, unsaved: &Unsaved) -> BTreeSet<String> {
    let mut put = BTreeSet::new();
    let mut new: BTreeMap<_, _> = unsaved.iter().collect();
    for link in links.iter_mut() {
        new.remove(&link.id);
        let entry = newer(unsaved, &link.id, link.sig.as_deref());
        if let Some(l) = entry.and_then(parse_link) {
            put.insert(l.id.clone());
            // Only the slicer knows how the part is cut, and its file.
            *link = Link {
                pieces: link.pieces,
                left: std::mem::take(&mut link.left),
                ..l
            };
        }
    }
    for l in new.into_values().filter_map(parse_link) {
        put.insert(l.id.clone());
        links.push(l);
    }
    put
}

fn put_unsaved_data(data: &mut Value, unsaved: &Unsaved) {
    let Some(links) = data["links"].as_array_mut() else {
        return;
    };
    let mut new: BTreeMap<_, _> = unsaved.iter().collect();
    for link in links.iter_mut() {
        let Some(id) = text(&link["id"]) else {
            continue;
        };
        new.remove(&id);
        if let Some(entry) = newer(unsaved, &id, link["applied"]["sig"].as_str()) {
            *link = entry.clone();
        }
    }
    links.extend(new.into_values().cloned());
}

/// Fails for data that is not link data, or of a newer major version.
pub fn parse(data: &Value) -> Result<LinkedProject, String> {
    match data["schema"].as_str() {
        Some(SCHEMA) => {}
        Some(s) if s.starts_with(SCHEMA_NAME) => {
            return Err("made by a newer version of onslicer".into());
        }
        _ => return Err("its Onshape links are not readable".into()),
    }
    let raw = data["links"]
        .as_array()
        .ok_or("its Onshape links are not readable")?;
    let links: Vec<Link> = raw.iter().filter_map(parse_link).collect();
    Ok(LinkedProject {
        project_id: text(&data["project_id"]).unwrap_or_default(),
        unreadable: raw.len() - links.len(),
        links,
        picture_old: false,
    })
}

/// One entry of a zip file; None when there is none of that name.
fn read_entry(file: &Path, name: &str, max: u64) -> Result<Option<Vec<u8>>, String> {
    // The size in the file's directory is only a claim.
    let bytes = read_start(file, name, max + 1)?;
    if bytes.as_ref().is_some_and(|b| b.len() as u64 > max) {
        return Err(format!("cannot read the project file: {name} is too large"));
    }
    Ok(bytes)
}

/// Of a project file whose bytes are not on this computer.
pub const ONLY_IN_CLOUD: &str = "This file is only in the cloud, not on this computer. \
                                 Download it, or open it once, to see its parts here.";

/// Before anything is read that no user asked for: the list, and its pictures.
fn must_be_here(file: &Path) -> Result<(), String> {
    if is_only_in_cloud(file) {
        return Err(ONLY_IN_CLOUD.into());
    }
    Ok(())
}

/// No more than `most` bytes of it.
fn read_start(file: &Path, name: &str, most: u64) -> Result<Option<Vec<u8>>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("cannot read the project file: {e}");
    let reader = BufReader::new(File::open(file).map_err(|e| bad(&e))?);
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| bad(&e))?;
    let entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(bad(&e)),
    };
    let mut bytes = vec![];
    entry
        .take(most)
        .read_to_end(&mut bytes)
        .map_err(|e| bad(&e))?;
    Ok(Some(bytes))
}

/// The number of the plate that an entry is the picture of.
fn plate_of(name: &str) -> Option<u32> {
    let name = name.strip_prefix("Metadata/plate_")?;
    name.strip_suffix(".png")?.parse().ok()
}

/// Whether the parts were changed after the slicer made the picture of them:
/// `onslicer-cli` cannot draw a new one. The slicer writes "_rels/.rels" as the
/// last entry of all, however long a save takes, and the tool leaves it alone.
/// So a newer model is from the tool. None when the file does not say.
fn has_old_picture(file: &Path) -> Option<bool> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(file).ok()?)).ok()?;
    let saved = zip.by_name("_rels/.rels").ok()?.last_modified()?;
    let mut newest = None;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).ok()?;
        if entry.name().ok()?.ends_with(".model") {
            newest = newest.max(entry.last_modified());
        }
    }
    Some(newest? > saved)
}

/// The raw link data of a project file; None for a project without any.
pub fn read_data(file: &Path) -> Result<Option<Value>, String> {
    let Some(bytes) = read_entry(file, LINK_ENTRY, MAX_LINK_DATA)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "its Onshape links are not readable".into())
}

/// What the library needs of a project file; None for one without links.
pub fn read(file: &Path) -> Result<Option<LinkedProject>, String> {
    must_be_here(file)?;
    let Some(data) = read_data(file)? else {
        return Ok(None);
    };
    let mut project = parse(&data)?;
    // Of the one that the page shows: without any it draws a part, as that is now.
    project.picture_old = has_old_picture(file).unwrap_or_default()
        && read_thumb(file).is_ok_and(|shown| shown.is_some());
    if project.links.iter().any(|l| !l.left.is_empty()) {
        // Without that list a part too many is the safe answer.
        let parts = read_entry(file, PARTS_ENTRY, MAX_PARTS).ok().flatten();
        let parts = parts.unwrap_or_default();
        let parts = String::from_utf8_lossy(&parts);
        if !parts.is_empty() {
            let there: Vec<_> = parts.split("<part ").skip(1).flat_map(guids).collect();
            let is_there = |l: &Left| there.iter().any(|g| g.eq_ignore_ascii_case(&l.guid));
            for link in &mut project.links {
                link.left.retain(is_there);
            }
        }
    }
    Ok(Some(project))
}

/// The values of the attribute `key` in XML.
fn values(text: &str, key: &str) -> Vec<String> {
    let key = format!(" {key}=\"");
    text.split(&key)
        .skip(1)
        .filter_map(|t| Some(unescape(t.split_once('"')?.0)))
        .collect()
}

/// Of one part, given as what comes after its "<part ".
fn guids(part: &str) -> Vec<String> {
    let head = part.split('>').next().unwrap_or_default();
    values(&format!(" {head}"), "uuid")
}

fn unescape(text: &str) -> String {
    [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ]
    .iter()
    .fold(text.to_string(), |text, (from, to)| text.replace(from, to))
}

/// The mesh that a project keeps for a link: the part as the project has it, where
/// it is in Onshape, or its head ([`MESH_HEAD`]) when it is too large for a picture.
/// None without one, or when the file has another revision than `sig`: the open
/// project can be ahead of it.
pub fn read_kept_mesh(
    file: &Path,
    link: &str,
    sig: Option<&str>,
) -> Result<Option<Vec<u8>>, String> {
    must_be_here(file)?;
    let data = read_data(file)?.unwrap_or_default();
    let links = data["links"].as_array().into_iter().flatten();
    let mut kept = links
        .filter(|l| l["id"] == link && l["applied"]["sig"].as_str() == sig)
        .filter_map(|l| l["applied"]["src_entry"].as_str());
    // The name is out of a file that can be from anywhere.
    let Some(name) = kept.next().filter(|name| name.ends_with(".stl")) else {
        return Ok(None);
    };
    let mut mesh = read_start(file, name, MAX_PICTURED + 1).ok().flatten();
    if let Some(mesh) = mesh.as_mut().filter(|m| m.len() as u64 > MAX_PICTURED) {
        mesh.truncate(MESH_HEAD);
    }
    Ok(mesh)
}

/// The numbers of the plates that a project has a picture of.
fn pictured_plates(file: &Path) -> Result<Vec<u32>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("cannot read the project file: {e}");
    let reader = BufReader::new(File::open(file).map_err(|e| bad(&e))?);
    let zip = zip::ZipArchive::new(reader).map_err(|e| bad(&e))?;
    let mut plates: Vec<u32> = zip
        .file_names()
        .filter_map(|name| plate_of(&name.ok()?))
        .collect();
    plates.sort_unstable();
    Ok(plates)
}

/// The numbers of the plates with something on them, as far as the file says.
fn full_plates(file: &Path) -> Vec<u32> {
    let settings = read_entry(file, PARTS_ENTRY, MAX_PARTS).ok().flatten();
    let settings = settings.unwrap_or_default();
    let settings = String::from_utf8_lossy(&settings);
    let plate = |text: &str| {
        let text = text.split("</plate>").next()?;
        let (_, id) = text.split_once("key=\"plater_id\"")?;
        let id = values(id, "value").first()?.parse().ok()?;
        text.contains("<model_instance").then_some(id)
    };
    settings
        .split("<plate>")
        .skip(1)
        .filter_map(plate)
        .collect()
}

/// Whether this is a PNG file of a size that the page can show.
fn is_picture(bytes: &[u8]) -> bool {
    let side = |at: usize| {
        let side = bytes.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(side))
    };
    let fits = |side: Option<u32>| side.is_some_and(|s| (1..=MAX_THUMB_SIDE).contains(&s));
    bytes.starts_with(b"\x89PNG\r\n\x1a\n") && fits(side(16)) && fits(side(20))
}

/// The picture of the first plate with something on it that has one. The slicer
/// writes them when it saves, also of empty plates.
pub fn read_thumb(file: &Path) -> Result<Option<Vec<u8>>, String> {
    must_be_here(file)?;
    let mut plates = pictured_plates(file)?;
    if plates.len() > 1 {
        let full = full_plates(file);
        plates.sort_by_key(|n| !full.contains(n));
        plates.truncate(MAX_PLATES);
    }
    let names = plates.iter().flat_map(|n| {
        let name = format!("Metadata/plate_{n}");
        [format!("{name}.png"), format!("{name}_small.png")]
    });
    let mut pictures = names.filter_map(|name| read_entry(file, &name, MAX_THUMB).ok().flatten());
    Ok(pictures.find(|bytes| is_picture(bytes)))
}

#[cfg(test)]
pub mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;
    use crate::files::tests::TempDir;
    use crate::source::{request_key, Route};

    pub fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    pub fn link_json(id: &str, source: &Source, sig: &str, cad: &str) -> Value {
        json!({
            "id": id,
            "source": source,
            "route": Route::current(),
            "request_key": request_key(source, &Route::current()),
            "mesh_file": format!("{}.stl", source.part_name),
            "applied": {
                "sig": sig,
                "exported_at": "2026-12-01T00:00:00.000Z",
                "fp": { "algo": "tri-set/1", "cad": cad },
            },
            "bind": { "guids": ["g1"], "object_names": [], "pieces": [] },
            "detached": false,
            "history": [],
        })
    }

    pub fn write_project(path: &Path, links: &[Value]) {
        let data = json!({ "schema": SCHEMA, "project_id": "p_1", "links": links });
        write_zip(
            path,
            &[
                ("3D/3dmodel.model", b"<model/>"),
                (LINK_ENTRY, data.to_string().as_bytes()),
            ],
        );
    }

    fn source() -> Source {
        crate::pinned::tests::sources("e1", &["JHD"]).remove(0)
    }

    #[test]
    fn a_part_that_was_left_is_told_as_long_as_it_is_there() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        let mut link = link_json("l_1", &source(), "e:t2", "abc");
        link["bind"]["left"] = json!([{ "guid": "G1", "name": "a.stl_2" },
            { "guid": "g2", "name": "a.stl_3" }]);
        let data = json!({ "schema": SCHEMA, "project_id": "p_1", "links": [link] });
        let text = data.to_string();
        let names = |links: &[Link]| -> Vec<String> {
            links[0].left.iter().map(|l| l.name.clone()).collect()
        };
        let part = |guid| format!("<part id=\"1\" uuid=\"{guid}\" subtype=\"x\"></part>");
        for (parts, left) in [
            (part("g1") + &part("g2"), vec!["a.stl_2", "a.stl_3"]),
            (part("g1") + &part("g4"), vec!["a.stl_2"]),
            (part("g4"), vec![]),
            // Better one too many than one too few.
            (String::new(), vec!["a.stl_2", "a.stl_3"]),
        ] {
            write_zip(
                &file,
                &[
                    (LINK_ENTRY, text.as_bytes()),
                    (PARTS_ENTRY, parts.as_bytes()),
                ],
            );
            let read = read(&file).unwrap().unwrap().links;
            assert_eq!(names(&read), left, "{parts}");
            // An open project shows what was saved.
            let mut newer = data["links"][0].clone();
            newer["applied"]["sig"] = "e:t3".into();
            newer["applied"]["fp"]["cad"] = "def".into();
            let taken = InOpen::Taken([("l_1".to_string(), newer.clone())].into());
            for open in [InOpen::Told(vec![newer], BTreeSet::new()), taken] {
                let mut links = read.clone();
                put_open(&mut links, &open);
                assert_eq!(links[0].sig.as_deref(), Some("e:t3"));
                assert_eq!(names(&links), left, "{open:?}");
            }
        }
        // As every tool before wrote it.
        write_project(&file, &[link_json("l_1", &source(), "e:t2", "abc")]);
        assert!(names(&read(&file).unwrap().unwrap().links).is_empty());
    }

    /// Nothing but the slicer knows whether a part belongs to it, and it may still
    /// have a list of parts that do not.
    #[test]
    fn only_the_open_project_says_that_a_link_has_no_part() {
        let mut raw = link_json("l_1", &source(), "e:t1", "abc");
        raw["bind"] = json!({ "guids": [], "pieces": [], "not_this": ["g1"] });
        let read = parse_link(&raw).unwrap();
        assert!(!read.no_part && read.followed());
        for (without, no_part) in [(vec![], false), (vec!["l_1".to_string()], true)] {
            let mut links = vec![read.clone()];
            let told = InOpen::Told(vec![raw.clone()], without.into_iter().collect());
            put_open(&mut links, &told);
            assert_eq!(links[0].no_part, no_part);
            assert_eq!(links[0].followed(), !no_part);
        }
        let mut links = vec![read];
        put_open(&mut links, &InOpen::default());
        assert!(!links[0].no_part);
    }

    /// Waits for contract 7 of the project tool: the user said of all its parts that they do
    /// not belong to it. An update could only be refused, but each can still be taken after all.
    /// Ruled for that contract: `no_part` counts only without any guid and piece.
    #[test]
    fn a_link_that_an_answer_left_without_a_part_is_not_followed() {
        let mut raw = link_json("l_1", &source(), "e:t1", "abc");
        raw["bind"] = json!({
            "guids": [], "pieces": [], "not_this": ["g1"], "no_part": true,
            "left": [{ "guid": "g1", "name": "a.stl", "reason": "answered-no", "by": "shape" }],
        });
        let read = parse_link(&raw).unwrap();
        assert!(read.no_part && !read.followed());
        assert_eq!(read.left.len(), 1);

        // A program that does not know the mark can carry it over to a link that has a part.
        for (key, has) in [
            ("guids", json!(["g2"])),
            ("pieces", json!([{ "guid": "g2" }])),
        ] {
            let mut raw = raw.clone();
            raw["bind"][key] = has;
            assert!(parse_link(&raw).unwrap().followed(), "{key}");
        }
    }

    /// The way back for a part without an id beside a mark that was left over: the program
    /// that has the project open knows its parts.
    #[test]
    fn the_open_project_says_that_a_link_has_a_part_after_all() {
        let mut raw = link_json("l_1", &source(), "e:t1", "abc");
        raw["bind"] = json!({ "guids": [], "pieces": [], "no_part": true });
        let read = parse_link(&raw).unwrap();
        // Waits for contract 7 of the project tool.
        assert!(read.no_part && !read.followed());
        let mut links = vec![read];
        put_open(&mut links, &InOpen::Told(vec![raw], BTreeSet::new()));
        assert!(!links[0].no_part && links[0].followed());
    }

    #[test]
    fn links_are_read_from_a_project_file() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        let mut l = link_json("l_1", &source(), "e:t1", "abc");
        l["bind"]["pieces"] = json!([{ "guid": "x" }, { "guid": "y" }]);
        l["field_of_a_later_version"] = json!(1);
        write_project(&file, &[l]);
        let p = parse(&read_data(&file).unwrap().unwrap()).unwrap();
        assert_eq!((p.project_id.as_str(), p.unreadable), ("p_1", 0));
        let link = &p.links[0];
        assert_eq!(link.source, source());
        assert_eq!(link.sig.as_deref(), Some("e:t1"));
        assert_eq!(link.fp_cad.as_deref(), Some("abc"));
        assert_eq!(link.pieces, 2);
    }

    #[test]
    fn a_link_of_an_unknown_kind_is_counted() {
        let good = link_json("l_1", &source(), "e:t1", "abc");
        let mut odd = good.clone();
        odd["source"]["kind"] = json!("drawing");
        let p = parse(&json!({ "schema": SCHEMA, "links": [good, odd] })).unwrap();
        assert_eq!((p.links.len(), p.unreadable), (1, 1));
    }

    #[test]
    fn other_schemas_are_errors() {
        let newer = parse(&json!({ "schema": "onslicer.link/2", "links": [] }));
        assert!(newer.unwrap_err().contains("newer"));
        assert!(parse(&json!({})).is_err());
        assert!(parse(&json!({ "schema": SCHEMA })).is_err());
    }

    /// Waits for contract 7 of the project tool. The list never starts the tool, so
    /// all that a button needs comes out of the file, the name of the object as it
    /// is now.
    #[test]
    fn a_left_part_says_why_it_is_there_and_in_which_object() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        let mut link = link_json("l_1", &source(), "e:t2", "abc");
        link["bind"]["left"] = json!([
            { "guid": "g1", "name": "a.stl", "reason": "unanswered", "by": "shape" },
            { "guid": "g2", "name": "a.stl" }]);
        let data = json!({ "schema": SCHEMA, "project_id": "p_1", "links": [link] }).to_string();
        let object = |id: u32, name: &str, guid: &str| {
            format!(
                "<object id=\"{id}\"><metadata key=\"name\" value=\"{name}\"/>\
                 <part id=\"1\" uuid=\"{guid}\"><metadata key=\"name\" value=\"a.stl\"/></part></object>"
            )
        };
        let parts = object(1, "box", "g0") + &object(2, "box &amp; lid", "g1");
        let parts = parts + &object(3, "pin", "g2");
        write_zip(
            &file,
            &[
                (LINK_ENTRY, data.as_bytes()),
                (PARTS_ENTRY, parts.as_bytes()),
            ],
        );
        let left = serde_json::to_value(&read(&file).unwrap().unwrap().links[0].left).unwrap();
        assert_eq!(left.as_array().unwrap().len(), 2);
        let of = |i: usize| ["reason", "by", "object"].map(|key| left[i][key].clone());
        assert_eq!(
            of(0),
            [json!("unanswered"), json!("shape"), json!("box & lid")]
        );
        assert_eq!(of(1), [Value::Null, Value::Null, json!("pin")]);
    }

    /// A project of entries that were written at these minutes, without any links. Plate
    /// 3 has a picture that cannot be shown.
    pub fn write_with_times(file: &Path, entries: &[(&str, u8)]) {
        write_linked(file, entries, &json!([]), "");
    }

    /// The same with these links, and this list of parts.
    pub fn write_linked(file: &Path, entries: &[(&str, u8)], links: &Value, parts: &str) {
        let links = json!({ "schema": SCHEMA, "project_id": "p_1", "links": links }).to_string();
        let mut zip = zip::ZipWriter::new(File::create(file).unwrap());
        for (name, minute) in entries.iter().chain(&[(PARTS_ENTRY, 0), (LINK_ENTRY, 59)]) {
            let at = zip::DateTime::from_date_and_time(2026, 12, 1, 9, *minute, 0).unwrap();
            let options = zip::write::SimpleFileOptions::default().last_modified_time(at);
            zip.start_file(*name, options).unwrap();
            let picture = png(if name.contains("plate_3") { 0 } else { 512 }, 512, 100);
            let bytes = match *name {
                PARTS_ENTRY => parts.as_bytes(),
                name if name.ends_with(".png") => &picture,
                _ => links.as_bytes(),
            };
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn a_picture_from_before_an_update() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        let picture = "Metadata/plate_1.png";
        let (model, last) = ("3D/Objects/object_1.model", "_rels/.rels");
        let is_old = |entries: &[(&str, u8)]| {
            write_with_times(&file, entries);
            read(&file).unwrap().unwrap().picture_old
        };
        assert!(is_old(&[(picture, 1), (model, 5), (last, 1)]));
        // A save that took minutes: the slicer writes that entry last.
        assert!(!is_old(&[(picture, 1), (model, 5), (last, 6)]));
        assert!(!is_old(&[(picture, 1), (model, 1), (last, 1)]));
        // Only the link data is newer: the parts are as they were.
        assert!(!is_old(&[(picture, 1), (last, 1)]));
        assert!(!is_old(&[(model, 5), (last, 1)]));
        assert!(!is_old(&[(picture, 1), (model, 5)]));
        // The list shows the picture of any plate.
        let second = "Metadata/plate_2.png";
        assert!(is_old(&[(second, 1), (model, 5), (last, 1)]));
        // Not shown, so nothing is to be said of it: a part is drawn in its place.
        let broken = "Metadata/plate_3.png";
        assert!(!is_old(&[(broken, 1), (model, 5), (last, 1)]));
        assert!(is_old(&[(broken, 1), (second, 1), (model, 5), (last, 1)]));
    }

    #[test]
    fn files_without_links_or_that_are_no_projects() {
        let dir = TempDir::new();
        let plain = dir.0.join("plain.3mf");
        write_zip(&plain, &[("3D/3dmodel.model", b"x")]);
        assert_eq!(read_data(&plain).unwrap(), None);
        let broken = dir.0.join("broken.3mf");
        std::fs::write(&broken, b"not a zip").unwrap();
        assert!(read_data(&broken).is_err());
        let garbled = dir.0.join("garbled.3mf");
        write_zip(&garbled, &[(LINK_ENTRY, b"{")]);
        assert!(read_data(&garbled).is_err());
    }

    /// The head of a PNG file, and `len` bytes in all.
    fn png(width: u32, height: u32, len: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.resize(len, 7);
        bytes
    }

    /// The picture of a project with these entries.
    fn thumb(entries: &[(&str, &[u8])]) -> Option<Vec<u8>> {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        write_zip(&file, entries);
        read_thumb(&file).unwrap()
    }

    #[test]
    fn a_project_shows_the_first_plate_that_has_a_picture() {
        let [one, two, ten] = [100, 101, 102].map(|len| png(512, 512, len));
        let of = |n: u32| format!("Metadata/plate_{n}.png");
        let all = [(of(10), &ten), (of(2), &two), (of(1), &one)];
        let all: Vec<_> = all.iter().map(|(n, b)| (n.as_str(), &b[..])).collect();
        assert_eq!(thumb(&all).as_ref(), Some(&one));
        assert_eq!(thumb(&all[..2]).as_ref(), Some(&two));
        // It does not look for one without end.
        let mut many: Vec<_> = (1..=MAX_PLATES as u32).map(of).collect();
        many.push(of(99));
        let mut many: Vec<_> = many.iter().map(|n| (n.as_str(), &b"none"[..])).collect();
        many[MAX_PLATES].1 = &two;
        assert_eq!(thumb(&many), None);
        assert_eq!(thumb(&many[1..]).as_ref(), Some(&two));
        // Made by the project tool, or only other pictures of a plate.
        assert_eq!(thumb(&[("3D/3dmodel.model", b"x")]), None);
        let others = ["plate_no_light_1", "plate_1_small", "top_1", "pick_1"];
        let others = others.map(|n| format!("Metadata/{n}.png"));
        let others = others.each_ref().map(|n| (n.as_str(), &one[..]));
        assert_eq!(thumb(&others), None);
    }

    /// The slicer makes a picture of a plate with nothing on it, too.
    #[test]
    fn a_project_does_not_show_an_empty_plate_beside_a_full_one() {
        let (one, two) = (png(512, 512, 100), png(512, 512, 101));
        let plate = |n: u32, on_it: &str| {
            format!("<plate>\n<metadata key=\"plater_id\" value=\"{n}\"/>\n{on_it}</plate>\n")
        };
        let part = "<model_instance><metadata key=\"object_id\" value=\"2\"/></model_instance>";
        for (plates, shown) in [
            (plate(1, "") + &plate(2, part), &two),
            (plate(1, part) + &plate(2, part), &one),
            (plate(1, "") + &plate(2, ""), &one),
            ("nobody can read this".into(), &one),
        ] {
            let seen = thumb(&[
                ("Metadata/plate_1.png", &one),
                ("Metadata/plate_2.png", &two),
                (PARTS_ENTRY, plates.as_bytes()),
            ]);
            assert_eq!(seen.as_ref(), Some(shown), "{plates}");
        }
    }

    /// A project can be from anybody. The slicer's own pictures are 512 x 512.
    #[test]
    fn a_very_large_picture_is_not_sent() {
        let max = usize::try_from(MAX_THUMB).unwrap();
        let (good, small) = (png(512, 512, max), png(128, 128, 100));
        let first = "Metadata/plate_1.png";
        let (its_small, second) = ("Metadata/plate_1_small.png", "Metadata/plate_2.png");
        assert_eq!(thumb(&[(first, &good)]).as_ref(), Some(&good));
        let largest = png(MAX_THUMB_SIDE, MAX_THUMB_SIDE, 100);
        assert_eq!(thumb(&[(first, &largest)]).as_ref(), Some(&largest));
        for bad in [
            png(512, 512, max + 1),
            png(100_000, 100_000, 100),
            png(MAX_THUMB_SIDE + 1, 512, 100),
            png(512, MAX_THUMB_SIDE + 1, 100),
            png(512, 0, 100),
            b"no picture".to_vec(),
            vec![],
        ] {
            assert_eq!(thumb(&[(first, &bad)]), None);
            let with_small = thumb(&[(first, &bad), (its_small, &small), (second, &good)]);
            assert_eq!(with_small.as_ref(), Some(&small));
            let with_next = thumb(&[(first, &bad), (second, &small)]);
            assert_eq!(with_next.as_ref(), Some(&small));
        }
    }

    #[test]
    fn a_file_that_is_missing_or_broken_has_no_picture() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        assert!(read_thumb(&file).is_err());
        std::fs::write(&file, b"not a zip").unwrap();
        assert!(read_thumb(&file).is_err());
    }

    #[test]
    fn the_mesh_that_a_project_keeps_is_the_one_of_the_link() {
        let dir = TempDir::new();
        let file = dir.0.join("p.3mf");
        let entry = |id: &str, kept: Value| json!({ "id": id, "applied": { "src_entry": kept, "sig": "e:1" } });
        let links = json!({ "schema": SCHEMA, "links": [
            entry("l_1", json!("Auxiliaries/Onshape/src/l_1.stl")),
            entry("l_2", json!("Auxiliaries/Onshape/src/l_2.stl")),
            entry("l_3", json!("Auxiliaries/Onshape/src/gone.stl")),
            entry("l_4", json!(null)),
            entry("l_5", json!("Metadata/plate_1.png")),
        ] });
        let links = links.to_string();
        write_zip(
            &file,
            &[
                (LINK_ENTRY, links.as_bytes()),
                ("Auxiliaries/Onshape/src/l_1.stl", b"one"),
                ("Auxiliaries/Onshape/src/l_2.stl", b"two"),
                ("Metadata/plate_1.png", b"png"),
            ],
        );
        let kept = |link: &str| read_kept_mesh(&file, link, Some("e:1")).unwrap();
        assert_eq!(read_kept_mesh(&file, "l_1", Some("e:2")).unwrap(), None);
        assert_eq!(kept("l_1").unwrap(), b"one");
        assert_eq!(kept("l_2").unwrap(), b"two");
        for none in ["l_3", "l_4", "l_5", "l_6"] {
            assert_eq!(kept(none), None, "{none}");
        }
        write_zip(&file, &[("x", b"")]);
        assert_eq!(read_kept_mesh(&file, "l_1", None).unwrap(), None);
        assert!(read_kept_mesh(&dir.0.join("none.3mf"), "l_1", None).is_err());
    }

    #[test]
    fn of_a_very_large_mesh_that_a_project_keeps_only_the_head_is_sent() {
        let dir = TempDir::new();
        let file = dir.0.join("p.3mf");
        let applied = json!({ "src_entry": "a.stl", "sig": "e:1" });
        let links = json!({ "schema": SCHEMA, "links": [{ "id": "l_1", "applied": applied }] });
        let links = links.to_string();
        let most = usize::try_from(MAX_PICTURED).unwrap();
        for (len, sent) in [(most, most), (most + 1, MESH_HEAD)] {
            let mesh = vec![7; len];
            write_zip(&file, &[(LINK_ENTRY, links.as_bytes()), ("a.stl", &mesh)]);
            let kept = read_kept_mesh(&file, "l_1", Some("e:1")).unwrap();
            assert!(kept.unwrap() == vec![7; sent], "{len}");
        }
    }

    #[test]
    fn an_entry_over_the_limit_is_refused() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        write_zip(&file, &[("big", &[0u8; 100])]);
        assert!(read_entry(&file, "big", 99)
            .unwrap_err()
            .contains("too large"));
        assert_eq!(read_entry(&file, "big", 100).unwrap().unwrap().len(), 100);
    }
}
