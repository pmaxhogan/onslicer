//! What a mesh in a project was made from: the `source` and `route` of a link
//! in `link.json` (schema `onslicer.link/1`), and the `request_key` that says
//! whether two links ask Onshape for the same mesh. Field names are those of
//! the schema.

use std::collections::BTreeMap;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::configs::Configuration;
use crate::mesh::sha256_hex;
use crate::model::{check_id, Doc, Element, Part};
use crate::names;
use crate::onshape::api_url;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One solid or composite part of a part studio.
    Part,
    /// The part an assembly instance shows, in its own studio's coordinates.
    Instance,
}

/// Where the geometry comes from. For an instance the document and element are
/// those of the part, which can be in another document than the assembly.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Source {
    pub kind: Kind,
    pub document_id: String,
    #[serde(deserialize_with = "names::clean")]
    pub document_name: String,
    /// "w" follows the workspace; "v" and "m" are frozen.
    pub wvm: String,
    pub wvm_id: String,
    pub element_id: String,
    #[serde(deserialize_with = "names::clean")]
    pub element_name: String,
    pub element_type: String,
    pub part_id: String,
    #[serde(default, deserialize_with = "names::clean")]
    pub part_name: String,
    /// The name is one Onshape made up ("Part 3").
    #[serde(default)]
    pub name_default: bool,
    /// No other part of the tab had the name when the link was made.
    #[serde(default)]
    pub name_unique: bool,
    #[serde(default)]
    pub body_type: String,
    #[serde(default)]
    pub configuration: String,
    #[serde(default, deserialize_with = "names::clean")]
    pub configuration_label: String,
    /// "picked" or "assembly".
    #[serde(default)]
    pub configuration_from: String,
    #[serde(default)]
    pub assembly: Option<InAssembly>,
}

/// The assembly an instance was picked from.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct InAssembly {
    pub document_id: String,
    pub wvm: String,
    pub wvm_id: String,
    pub element_id: String,
    #[serde(deserialize_with = "names::clean")]
    pub element_name: String,
    /// Instance ids of this part as `assembly_items` lists them.
    pub instance_path: Vec<String>,
    /// How many instances of it the assembly had.
    pub count_seen: usize,
}

/// The request a mesh is exported by. Without explicit tolerances Onshape
/// picks them from the set of parts in the request, so meshes are only
/// comparable within one route.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Route {
    pub id: String,
    pub scope: String,
    /// "m": exported at a document microversion, so the same request gives the
    /// same state for good.
    pub pin: String,
    pub params: BTreeMap<String, Value>,
}

/// Bump the number when any parameter in `Route::current` changes.
const ROUTE: &str = "partstudio-stl/2";

/// The largest angle between neighboring facets, in radians: 5 degrees, what
/// Onshape picks by itself for a single small part.
const ANGLE_TOLERANCE: f64 = 0.0872665;
/// The largest distance between mesh and surface, in meters: 0.06 mm.
const CHORD_TOLERANCE: f64 = 0.00006;
const MIN_FACET_WIDTH: f64 = 0.0000254;

impl Route {
    /// The one new meshes are exported by.
    pub fn current() -> Self {
        let params = [
            ("units", json!("millimeter")),
            ("scale", json!(1)),
            ("mode", json!("binary")),
            ("grouping", json!(true)),
            ("angleTolerance", json!(ANGLE_TOLERANCE)),
            ("chordTolerance", json!(CHORD_TOLERANCE)),
            ("minFacetWidth", json!(MIN_FACET_WIDTH)),
        ];
        Self {
            id: ROUTE.into(),
            scope: "single_part".into(),
            pin: "m".into(),
            params: params.map(|(k, v)| (k.to_string(), v)).into(),
        }
    }
}

/// "default" is how an assembly names the configuration of a part studio
/// without inputs.
fn configuration_value(c: &str) -> &str {
    if c == "default" {
        ""
    } else {
        c
    }
}

/// "Part 3", "Composite part 1": a name nobody chose.
pub fn is_default_name(name: &str) -> bool {
    let Some((word, number)) = name.rsplit_once(' ') else {
        return false;
    };
    let known = [
        "part",
        "composite part",
        "surface",
        "part studio",
        "assembly",
    ];
    !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && known.contains(&word.to_ascii_lowercase().as_str())
}

/// Bodies a slicer can print; sheets and wires have no volume.
fn printable(p: &Part) -> bool {
    !matches!(p.body_type.as_str(), "sheet" | "wire" | "point")
}

/// One source per printable part among `picked`. `listed` are all parts of the
/// tab (or instances of the assembly) in `configuration`, to tell whether a
/// name is unique. Instances of the same part in the same configuration become
/// one source that counts them.
pub fn part_sources(
    doc: &Doc,
    el: &Element,
    configuration: &Configuration,
    listed: &[Part],
    picked: &[Part],
) -> Result<Vec<Source>, String> {
    let ws = crate::data::workspace(doc)?;
    let mut out: Vec<Source> = vec![];
    for p in picked.iter().filter(|p| printable(p)) {
        let source = match &p.source {
            None => Source {
                kind: Kind::Part,
                document_id: doc.id.clone(),
                document_name: doc.name.clone(),
                wvm: "w".into(),
                wvm_id: ws.into(),
                element_id: el.id.clone(),
                element_name: el.name.clone(),
                element_type: el.element_type.clone(),
                part_id: p.part_id.clone(),
                part_name: p.name.clone(),
                name_default: is_default_name(&p.name),
                name_unique: listed.iter().filter(|o| o.name == p.name).count() <= 1,
                body_type: p.body_type.clone(),
                configuration: configuration.value.clone(),
                configuration_label: configuration.label.clone(),
                configuration_from: "picked".into(),
                assembly: None,
            },
            Some(s) => {
                let name = instance_part_name(&p.name);
                Source {
                    kind: Kind::Instance,
                    document_id: s.document_id.clone(),
                    // Another document's name is not in the assembly's answer.
                    document_name: if s.document_id == doc.id {
                        doc.name.clone()
                    } else {
                        String::new()
                    },
                    wvm: s.wvm.clone(),
                    wvm_id: s.wvm_id.clone(),
                    element_id: s.element_id.clone(),
                    element_name: String::new(),
                    element_type: "PARTSTUDIO".into(),
                    part_id: s.part_id.clone(),
                    name_default: is_default_name(name),
                    // Unique among the parts used, not among their instances.
                    name_unique: !listed.iter().any(|o| {
                        instance_part_name(&o.name) == name
                            && o.source.as_ref().is_some_and(|other| {
                                (&other.element_id, &other.part_id) != (&s.element_id, &s.part_id)
                            })
                    }),
                    part_name: name.to_string(),
                    body_type: p.body_type.clone(),
                    configuration: configuration_value(&s.configuration).into(),
                    configuration_label: s.config_label.clone(),
                    configuration_from: "assembly".into(),
                    assembly: Some(InAssembly {
                        document_id: doc.id.clone(),
                        wvm: "w".into(),
                        wvm_id: ws.into(),
                        element_id: el.id.clone(),
                        element_name: el.name.clone(),
                        instance_path: vec![p.part_id.clone()],
                        count_seen: 1,
                    }),
                }
            }
        };
        let same = out
            .iter_mut()
            .find(|o| o.assembly.is_some() && o.same_geometry(&source));
        match (same.and_then(|o| o.assembly.as_mut()), &source.assembly) {
            (Some(kept), Some(more)) => {
                kept.instance_path.extend(more.instance_path.clone());
                kept.count_seen += 1;
            }
            _ => out.push(source),
        }
    }
    Ok(out)
}

/// "group <1> / pin <2>" -> "pin"
fn instance_part_name(name: &str) -> &str {
    let last = name.rsplit(" / ").next().unwrap_or(name);
    match last.rsplit_once(" <") {
        Some((stem, n)) if n.ends_with('>') => stem,
        _ => last,
    }
}

impl Source {
    /// The fields that decide which geometry Onshape returns, without the
    /// names and labels.
    fn geometry(&self) -> Value {
        json!([
            self.document_id,
            self.wvm,
            // A link that follows a workspace keeps its key when the workspace
            // is replaced by another one of the same document.
            if self.wvm == "w" { "" } else { &self.wvm_id },
            self.element_id,
            self.part_id,
            self.configuration,
        ])
    }

    fn same_geometry(&self, other: &Self) -> bool {
        self.geometry() == other.geometry()
    }

    /// Every id that goes into a URL. `source` comes from the UI or out of a
    /// project file, so none is trusted.
    fn check(&self) -> Result<(), String> {
        check_id("document", &self.document_id)?;
        check_id("element", &self.element_id)?;
        check_id("workspace or version", &self.wvm_id)?;
        if !matches!(self.wvm.as_str(), "w" | "v" | "m") {
            return Err(format!("bad workspace kind {:?}", self.wvm));
        }
        check_configuration(&self.configuration)?;
        check_id("part", &self.part_id)
    }

    /// The state to export: the snapshot's microversion for a source that
    /// follows a workspace, else the one it is frozen at.
    pub fn stl_url(&self, route: &Route, mid: Option<&str>) -> Result<Url, String> {
        self.check()?;
        let (wvm, id) = match (self.wvm.as_str(), mid) {
            ("w", Some(mid)) => {
                check_id("microversion", mid)?;
                ("m", mid)
            }
            ("w", None) => return Err("no microversion to export at".into()),
            (frozen, _) => (frozen, self.wvm_id.as_str()),
        };
        let mut url = api_url(&format!(
            "/api/v10/partstudios/d/{}/{wvm}/{id}/e/{}/stl",
            self.document_id, self.element_id
        ))?;
        {
            let mut query = url.query_pairs_mut();
            for (name, value) in &route.params {
                match value {
                    Value::String(s) => query.append_pair(name, s),
                    other => query.append_pair(name, &other.to_string()),
                };
            }
            query.append_pair("partIds", &self.part_id);
            if !self.configuration.is_empty() {
                query.append_pair("configuration", &self.configuration);
            }
        }
        Ok(url)
    }
}

/// It is part of the link, where the host takes no control characters, and
/// without them it would be another one.
pub fn check_configuration(value: &str) -> Result<(), String> {
    match value.chars().any(char::is_control) {
        true => {
            Err("a text in its configuration has a line break, which a link cannot hold".into())
        }
        false => Ok(()),
    }
}

/// `rk_` and 32 hex digits: the same for every link that wants the same mesh
/// of the same thing, whatever its revision.
pub fn request_key(source: &Source, route: &Route) -> String {
    let canonical = json!([source.geometry(), route.id, route.scope, route.params]);
    format!("rk_{}", sha256_hex(canonical.to_string().as_bytes(), 32))
}

/// First 16 hex digits of a signature's hash; stamped into mesh files.
pub fn sig16(sig: &str) -> String {
    sha256_hex(sig.as_bytes(), 16)
}

/// Stands for a tab that is no longer in its document.
const GONE: &str = "GONE";

/// The revision of everything a link depends on. `tab` answers the current
/// microversion of (document, tab): None when it is not known, Some(None) when
/// the tab is gone. None when any of it is unknown.
pub fn signature(
    source: &Source,
    tab: impl Fn(&str, &str) -> Option<Option<String>>,
) -> Option<String> {
    let at = |doc: &str, el: &str| Some(tab(doc, el)?.unwrap_or_else(|| GONE.into()));
    let mut sig = match source.wvm.as_str() {
        "w" => format!("e:{}", at(&source.document_id, &source.element_id)?),
        frozen => format!("{frozen}:{}", source.wvm_id),
    };
    if let Some(a) = source.assembly.as_ref().filter(|a| a.wvm == "w") {
        sig.push_str(&format!("|a:{}", at(&a.document_id, &a.element_id)?));
    }
    Some(sig)
}

/// The part of a signature that decides the mesh: moving an instance changes
/// the assembly, not the part.
pub fn mesh_signature(sig: &str) -> &str {
    sig.split('|').next().unwrap_or(sig)
}

/// Whether a signature says that the thing itself is gone.
pub fn is_gone(sig: &str) -> bool {
    sig.split('|')
        .any(|p| p == format!("e:{GONE}") || p == format!("a:{GONE}"))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::model::ItemSource;

    pub fn doc() -> Doc {
        Doc {
            id: "doc1".into(),
            name: "sample".into(),
            modified_at: Some("2026-12-01T00:00:00Z".into()),
            workspace_id: Some("ws1".into()),
            thumb_href: None,
        }
    }

    pub fn el(id: &str, element_type: &str) -> Element {
        Element {
            id: id.into(),
            name: format!("tab {id}"),
            element_type: element_type.into(),
            data_type: None,
            microversion_id: Some("mv1".into()),
            printable: true,
            thumb_href: None,
        }
    }

    pub fn part(id: &str, name: &str) -> Part {
        Part {
            part_id: id.into(),
            name: name.into(),
            body_type: "solid".into(),
            is_mesh: false,
            thumb_href: None,
            one_shape: false,
            source: None,
        }
    }

    pub fn instance(id: &str, name: &str, part_id: &str, configuration: &str) -> Part {
        Part {
            source: Some(ItemSource {
                document_id: "doc1".into(),
                wvm: "w".into(),
                wvm_id: "ws1".into(),
                element_id: "e1".into(),
                part_id: part_id.into(),
                configuration: configuration.into(),
                config_label: String::new(),
                designator: String::new(),
            }),
            ..part(id, name)
        }
    }

    fn sources(el: &Element, configuration: &str, parts: &[Part]) -> Vec<Source> {
        let c = Configuration {
            value: configuration.into(),
            label: String::new(),
        };
        part_sources(&doc(), el, &c, parts, parts).unwrap()
    }

    fn key(s: &Source) -> String {
        request_key(s, &Route::current())
    }

    #[test]
    fn a_whole_studio_becomes_one_source_per_printable_part() {
        let mut sheet = part("JFD", "Surface 1");
        sheet.body_type = "sheet".into();
        let parts = [part("JHD", "Part 1"), part("JKD", "cap"), sheet];
        let s = sources(&el("e1", "PARTSTUDIO"), "a=1", &parts);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].kind, Kind::Part);
        assert!(s[0].name_default && !s[1].name_default);
        assert_eq!(s[1].part_name, "cap");
        assert_eq!(s[1].configuration, "a=1");
        assert_ne!(key(&s[0]), key(&s[1]));
    }

    #[test]
    fn same_names_are_noticed() {
        let parts = [part("JHD", "cap"), part("JKD", "cap"), part("JMD", "x")];
        let s = sources(&el("e1", "PARTSTUDIO"), "", &parts);
        assert_eq!(
            s.iter().map(|s| s.name_unique).collect::<Vec<_>>(),
            [false, false, true]
        );
    }

    #[test]
    fn repeated_instances_are_one_counted_source() {
        let parts = [
            instance("i1", "pin <1>", "JHD", "default"),
            instance("i2", "group <1> / pin <2>", "JHD", "default"),
            instance("i3", "pin <3>", "JHD", "a=2"),
        ];
        let s = sources(&el("asm", "ASSEMBLY"), "", &parts);
        assert_eq!(s.len(), 2);
        let a = s[0].assembly.as_ref().unwrap();
        assert_eq!((a.count_seen, a.instance_path.len()), (2, 2));
        assert_eq!(s[0].part_name, "pin");
        assert!(s[0].name_unique, "instances of one part share their name");
        assert_eq!(s[1].configuration, "a=2");
    }

    #[test]
    fn a_part_and_its_instance_ask_for_the_same_mesh() {
        let picked = sources(&el("e1", "PARTSTUDIO"), "", &[part("JHD", "pin")]);
        let taken = sources(
            &el("asm", "ASSEMBLY"),
            "",
            &[instance("i1", "pin <1>", "JHD", "default")],
        );
        assert_eq!(key(&picked[0]), key(&taken[0]));
    }

    #[test]
    fn the_request_key_ignores_names_and_the_workspace_id_only() {
        let s = &sources(&el("e1", "PARTSTUDIO"), "", &[part("JHD", "pin")])[0];
        let changed = |f: &dyn Fn(&mut Source)| {
            let mut c = s.clone();
            f(&mut c);
            key(&c)
        };
        assert_eq!(changed(&|c| c.part_name = "other".into()), key(s));
        assert_eq!(changed(&|c| c.wvm_id = "ws2".into()), key(s));
        assert_ne!(changed(&|c| c.configuration = "a=1".into()), key(s));
        assert_ne!(changed(&|c| c.part_id = "JKD".into()), key(s));
        let v1 = changed(&|c| (c.wvm, c.wvm_id) = ("v".into(), "v1".into()));
        let v2 = changed(&|c| (c.wvm, c.wvm_id) = ("v".into(), "v2".into()));
        assert_ne!(v1, v2);
        let mut coarse = Route::current();
        coarse.params.insert("angleTolerance".into(), json!(0.2));
        assert_ne!(request_key(s, &coarse), key(s));
        assert!(key(s).starts_with("rk_") && key(s).len() == 35);
    }

    /// A changed key orphans every cached export and every link made before,
    /// so this may only change together with the route's number.
    #[test]
    fn the_request_key_is_stable_across_builds() {
        let s = &sources(&el("e1", "PARTSTUDIO"), "a=1", &[part("JHD", "pin")])[0];
        assert_eq!(key(s), "rk_239990e6c6f45bec0c2fa3544ec9d5a2");
    }

    #[test]
    fn the_export_url_is_pinned_and_explicit() {
        let s = &sources(
            &el("e1", "PARTSTUDIO"),
            "a=0.1+meter;b=x",
            &[part("JHD", "pin")],
        )[0];
        let route = Route::current();
        assert_eq!(
            s.stl_url(&route, Some("mid9")).unwrap().as_str(),
            "https://cad.onshape.com/api/v10/partstudios/d/doc1/m/mid9/e/e1/stl\
             ?angleTolerance=0.0872665&chordTolerance=0.00006&grouping=true\
             &minFacetWidth=0.0000254&mode=binary&scale=1&units=millimeter\
             &partIds=JHD&configuration=a%3D0.1%2Bmeter%3Bb%3Dx"
        );
        assert!(s.stl_url(&route, None).is_err());
        let mut frozen = s.clone();
        (frozen.wvm, frozen.wvm_id) = ("v".into(), "v7".into());
        let url = frozen.stl_url(&route, Some("mid9")).unwrap();
        assert!(url.path().contains("/v/v7/"), "{url}");
    }

    #[test]
    fn a_configuration_with_a_line_break_is_not_asked_for() {
        let get = |c: &str| {
            let s = &sources(&el("e1", "PARTSTUDIO"), c, &[part("JHD", "pin")])[0];
            s.stl_url(&Route::current(), Some("mid9"))
        };
        assert!(get("t=a b").is_ok());
        assert!(get("t=a\nb").unwrap_err().contains("line break"));
    }

    #[test]
    fn ids_out_of_a_file_cannot_change_the_url() {
        let s = &sources(&el("e1", "PARTSTUDIO"), "", &[part("JHD", "pin")])[0];
        let route = Route::current();
        for bad in ["../x", "a/b", "", "a?b"] {
            let mut c = s.clone();
            c.element_id = bad.into();
            assert!(c.stl_url(&route, Some("m")).is_err(), "{bad:?}");
        }
        let mut c = s.clone();
        c.part_id = String::new();
        assert!(c.stl_url(&route, Some("m")).is_err());
    }

    #[test]
    fn signatures_follow_the_tab_and_the_assembly() {
        let tabs = |doc: &str, el: &str| match (doc, el) {
            ("doc1", "e1") => Some(Some("m1".to_string())),
            ("doc1", "asm") => Some(Some("m2".to_string())),
            ("doc1", _) => Some(None),
            _ => None,
        };
        let p = &sources(&el("e1", "PARTSTUDIO"), "", &[part("JHD", "pin")])[0];
        assert_eq!(signature(p, tabs).unwrap(), "e:m1");
        let i = &sources(
            &el("asm", "ASSEMBLY"),
            "",
            &[instance("i1", "pin <1>", "JHD", "default")],
        )[0];
        assert_eq!(signature(i, tabs).unwrap(), "e:m1|a:m2");
        assert_eq!(mesh_signature("e:m1|a:m2"), "e:m1");
        let mut lost = p.clone();
        lost.element_id = "old".into();
        assert!(is_gone(&signature(&lost, tabs).unwrap()));
        let mut elsewhere = p.clone();
        elsewhere.document_id = "doc2".into();
        assert_eq!(signature(&elsewhere, tabs), None);
        (elsewhere.wvm, elsewhere.wvm_id) = ("v".into(), "v7".into());
        assert_eq!(signature(&elsewhere, tabs).unwrap(), "v:v7");
    }

    #[test]
    fn default_names() {
        for n in ["Part 1", "Composite part 12", "Part Studio 1"] {
            assert!(is_default_name(n), "{n}");
        }
        for n in ["pin", "Part", "Part A", "leg 2", "Part "] {
            assert!(!is_default_name(n), "{n}");
        }
    }
}
