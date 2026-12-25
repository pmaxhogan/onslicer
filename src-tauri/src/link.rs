//! Reading `Auxiliaries/Onshape/link.json` (schema `onslicer.link/1`) out of a
//! project file. A link this version cannot read is reported, not dropped: the
//! file may come from a newer version.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::names::{clean_link, cleaned};
use crate::source::Source;

pub const SCHEMA: &str = "onslicer.link/1";
pub const LINK_ENTRY: &str = "Auxiliaries/Onshape/link.json";
const SCHEMA_NAME: &str = "onslicer.link/";
const PARTS_ENTRY: &str = "Metadata/model_settings.config";
const MAX_LINK_DATA: u64 = 32 << 20;
const MAX_THUMB: u64 = 8 << 20;
const MAX_PARTS: u64 = 64 << 20;

/// What the library needs to know about a project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedProject {
    pub project_id: String,
    pub links: Vec<Link>,
    /// Links that could not be read.
    pub unreadable: usize,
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
    /// The user said that the part with its name is another one, and no other
    /// part belongs to it. Nothing to update before it is sent again.
    pub no_part: bool,
    /// The same, but in its file there are parts with that name. Those belong to
    /// it for the tool. A slicer that has the project open does not know of the
    /// no, so there it still counts as `no_part`.
    #[serde(default)]
    pub only_named: bool,
    /// Parts that stayed old when the rest of the link was updated, since
    /// nothing says which body of the new mesh they are.
    #[serde(default)]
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
    let some = |list: &Value| list.as_array().is_some_and(|l| !l.is_empty());
    Some(Link {
        id: text(&v["id"])?,
        source: serde_json::from_value(v["source"].clone()).ok()?,
        request_key: text(&v["request_key"])?,
        mesh_file: text(&v["mesh_file"])?,
        sig: text(&applied["sig"]),
        fp_cad: text(&applied["fp"]["cad"]),
        modified_at: text(&applied["doc_modified_at"]),
        exported_at: text(&applied["exported_at"]),
        pieces: v["bind"]["pieces"].as_array().map_or(0, Vec::len),
        detached: v["detached"].as_bool().unwrap_or(false),
        no_part: some(&bind["not_this"]) && !some(&bind["guids"]) && !some(&bind["pieces"]),
        only_named: false,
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
                link.no_part |= without_part.contains(&link.id);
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
        link.no_part |= link.only_named;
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
    })
}

/// One entry of a zip file; None when there is none of that name.
fn read_entry(file: &Path, name: &str, max: u64) -> Result<Option<Vec<u8>>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("cannot read the project file: {e}");
    let reader = BufReader::new(File::open(file).map_err(|e| bad(&e))?);
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| bad(&e))?;
    let entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(bad(&e)),
    };
    // The size in the file's directory is only a claim.
    let mut bytes = vec![];
    entry
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| bad(&e))?;
    if bytes.len() as u64 > max {
        return Err(bad(&format!("{name} is too large")));
    }
    Ok(Some(bytes))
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
    let Some(data) = read_data(file)? else {
        return Ok(None);
    };
    let mut project = parse(&data)?;
    if project
        .links
        .iter()
        .any(|l| l.no_part || !l.left.is_empty())
    {
        // Without that list a part too many is the safe answer: an update that
        // is offered in vain says so, one that is not offered does not. The same
        // goes for parts that were left.
        let parts = read_entry(file, PARTS_ENTRY, MAX_PARTS).ok().flatten();
        let parts = parts.unwrap_or_default();
        let parts = String::from_utf8_lossy(&parts);
        for link in project.links.iter_mut().filter(|l| l.no_part) {
            let raw = data["links"].as_array().into_iter().flatten();
            let mut raw = raw.filter(|l| l["id"] == link.id.as_str());
            let others = raw.next().map(|l| &l["bind"]["not_this"]);
            link.only_named = parts.is_empty() || has_named(&parts, &link.mesh_file, others);
            link.no_part = !link.only_named;
        }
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

/// Whether a part has the name `mesh_file`, or that of a piece of it, and is
/// none of `others`. A cut without a record leaves nothing else to go by. Only
/// roughly the tool's own rule, which is asked before anything is done.
fn has_named(parts: &str, mesh_file: &str, others: Option<&Value>) -> bool {
    let name = mesh_file.to_lowercase();
    let others: Vec<_> = others
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let is_other = |guid: &str| {
        let mut others = others.iter().filter_map(|g| g.as_str());
        others.any(|g| g.eq_ignore_ascii_case(guid))
    };
    parts.split("<part ").skip(1).any(|part| {
        let part = part.split("</part>").next().unwrap_or_default();
        let named = values(part, "value").iter().any(|value| {
            let file = value.rsplit(['/', '\\']).next().unwrap_or_default();
            file.to_lowercase().starts_with(&name)
        });
        named && !guids(part).iter().any(|g| is_other(g))
    })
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

/// The picture of the first plate, which the slicer writes when it saves.
pub fn read_thumb(file: &Path) -> Result<Option<Vec<u8>>, String> {
    read_entry(file, "Metadata/plate_1.png", MAX_THUMB)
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

    /// A copy of a project with other link data.
    pub fn with_data(from: &Path, to: &Path, data: &Value) {
        let mut zip = zip::ZipArchive::new(File::open(from).unwrap()).unwrap();
        let mut entries = vec![(LINK_ENTRY.to_string(), data.to_string().into_bytes())];
        for at in 0..zip.len() {
            let mut entry = zip.by_index(at).unwrap();
            let name = entry.name().unwrap().into_owned();
            if name != LINK_ENTRY {
                let mut bytes = vec![];
                entry.read_to_end(&mut bytes).unwrap();
                entries.push((name, bytes));
            }
        }
        let entries: Vec<_> = entries.iter().map(|(n, b)| (n.as_str(), &b[..])).collect();
        write_zip(to, &entries);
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

    /// The pieces of a cut without a record are known by their names only.
    #[test]
    fn a_no_beside_pieces_that_only_have_names_leaves_a_link_with_parts() {
        let dir = TempDir::new();
        let file = dir.0.join("a.3mf");
        let part = |guid: &str, name: &str| {
            format!(
                r#"<object id="1"><metadata key="name" value="x"/><part id="1" uuid="{guid}">
                <metadata key="name" value="{name}"/></part></object>"#
            )
        };
        for (parts, no_part) in [
            (part("G1", "JHD &amp; 2.stl"), true),
            (part("g1", "JHD &amp; 2.stl") + &part("g2", "lid.stl"), true),
            (
                part("g1", "JHD &amp; 2.stl") + &part("g2", "JHD &amp; 2.stl"),
                false,
            ),
            (
                part("g1", "JHD &amp; 2.stl") + &part("g2", "jhd &amp; 2.stl_A"),
                false,
            ),
            (
                part("g1", "JHD &amp; 2.stl") + &part("", "JHD &amp; 2.stl_3"),
                false,
            ),
        ] {
            let mut link = link_json("l_1", &source(), "e:t1", "abc");
            link["mesh_file"] = "JHD & 2.stl".into();
            link["bind"] = json!({ "guids": [], "pieces": [], "not_this": ["g1"] });
            let data = json!({ "schema": SCHEMA, "project_id": "p_1", "links": [link] });
            let data = data.to_string();
            let entries = [
                (LINK_ENTRY, data.as_bytes()),
                (PARTS_ENTRY, parts.as_bytes()),
            ];
            write_zip(&file, &entries);
            let read = read(&file).unwrap().unwrap();
            assert_eq!(read.links[0].no_part, no_part, "{parts}");

            // Not in an open project, whatever it says, or when it says nothing.
            let mut links = read.links.clone();
            assert!(put_open(&mut links, &InOpen::default()).is_empty());
            assert!(links[0].no_part);
            for without in [BTreeSet::new(), BTreeSet::from(["l_1".to_string()])] {
                let mut links = read.links.clone();
                let raw: Value = serde_json::from_str(&data).unwrap();
                let told = raw["links"].as_array().unwrap().clone();
                put_open(&mut links, &InOpen::Told(told, without.clone()));
                assert!(links[0].no_part);
            }
        }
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

    #[test]
    fn a_no_to_the_only_part_leaves_a_link_without_one() {
        for (bind, no_part) in [
            (json!({}), false),
            (json!({ "guids": [], "pieces": [] }), false),
            (
                json!({ "guids": [], "pieces": [], "not_this": ["g1"] }),
                true,
            ),
            (
                json!({ "guids": ["g2"], "pieces": [], "not_this": ["g1"] }),
                false,
            ),
            (
                json!({ "guids": [], "pieces": [{ "guid": "g3" }], "not_this": ["g1"] }),
                false,
            ),
        ] {
            let mut link = link_json("l_1", &source(), "e:t1", "abc");
            link["bind"] = bind;
            let read = parse_link(&link).unwrap();
            assert_eq!(read.no_part, no_part, "{}", link["bind"]);
            assert_eq!(read.followed(), !no_part);
        }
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

    #[test]
    fn files_without_links_or_that_are_no_projects() {
        let dir = TempDir::new();
        let plain = dir.0.join("plain.3mf");
        write_zip(
            &plain,
            &[("3D/3dmodel.model", b"x"), ("Metadata/plate_1.png", b"png")],
        );
        assert_eq!(read_data(&plain).unwrap(), None);
        assert_eq!(read_thumb(&plain).unwrap().as_deref(), Some(&b"png"[..]));
        let broken = dir.0.join("broken.3mf");
        std::fs::write(&broken, b"not a zip").unwrap();
        assert!(read_data(&broken).is_err());
        let garbled = dir.0.join("garbled.3mf");
        write_zip(&garbled, &[(LINK_ENTRY, b"{")]);
        assert!(read_data(&garbled).is_err());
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
