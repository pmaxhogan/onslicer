//! Names from Onshape (documents, tabs, folders, parts, configurations). Every
//! one is one line of plain text: control characters and line separators are
//! replaced where it enters. So every field that holds one is read with
//! [`clean`], [`maybe`] or [`list`], also from our caches, the page and projects
//! that somebody else made.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// In bytes; the host takes no longer ones.
const MAX: usize = 200;

/// Without control characters, so also without line breaks.
fn plain(c: char) -> char {
    match c {
        '\u{2028}' | '\u{2029}' => ' ',
        c if c.is_control() => ' ',
        c => c,
    }
}

/// On one line, and not endless.
pub fn cleaned(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().map(plain) {
        if out.len() + c.len_utf8() > MAX {
            break;
        }
        out.push(c);
    }
    out
}

pub fn clean<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    String::deserialize(d).map(|s| cleaned(&s))
}

pub fn maybe<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d).map(|s| s.map(|s| cleaned(&s)))
}

pub fn list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Vec::<String>::deserialize(d).map(|l| l.iter().map(|s| cleaned(s)).collect())
}

/// All texts of a raw link: it may come from somebody else's project, and the
/// host takes none with a control character. Only the configuration stays, as
/// another one can be another shape: `source::check_configuration` refuses it.
pub fn clean_link(link: &mut Value) {
    let raw = link.pointer("/source/configuration").cloned();
    fn walk(v: &mut Value) {
        match v {
            Value::String(s) if s.chars().any(|c| plain(c) != c) => {
                *s = s.chars().map(plain).collect();
            }
            Value::Array(all) => all.iter_mut().for_each(walk),
            Value::Object(all) => all.values_mut().for_each(walk),
            _ => {}
        }
    }
    walk(link);
    if let Some(source) = link.get_mut("source") {
        clean_source(source);
        if let Some(raw) = raw {
            source["configuration"] = raw;
        }
    }
}

/// The names in the raw `source` of a link, see `source::Source`.
fn clean_source(source: &mut Value) {
    const NAMES: [&str; 4] = [
        "document_name",
        "element_name",
        "part_name",
        "configuration_label",
    ];
    for key in NAMES {
        if let Some(Value::String(name)) = source.get_mut(key) {
            *name = cleaned(name);
        }
    }
    if let Some(assembly) = source.get_mut("assembly") {
        clean_source(assembly);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::configs::{Configuration, RawConfiguration};
    use crate::model::{assembly_items, tab_tree, AssemblyDef, Doc, Element, Part, RawTabGroup};
    use crate::source::Source;

    const BAD: &str = "Bracket\nsecond\r\n;\u{0}\u{7f}\u{85}\u{2028}\u{2029}x";
    const GOOD: &str = "Bracket second  ;     x";

    #[test]
    fn a_name_is_one_line() {
        assert_eq!(cleaned(BAD), GOOD);
        assert_eq!(
            cleaned("Geh\u{e4}use \"5 mm\" <1>"),
            "Geh\u{e4}use \"5 mm\" <1>"
        );
        // Two bytes each, after one of one.
        let long = cleaned(&format!("a{}", "\u{e4}".repeat(5000)));
        assert_eq!(long.len(), MAX - 1);
    }

    fn read<T: serde::de::DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn every_name_is_cleaned_where_it_is_read() {
        let doc: Doc = read(json!({ "id": "d", "name": BAD }));
        let el: Element = read(json!({ "id": "e", "name": BAD }));
        let part: Part = read(json!({ "partId": "p", "name": BAD, "source": {
            "documentId": "d", "wvm": "w", "wvmId": "w", "elementId": "e", "partId": "p",
            "configuration": "", "configLabel": BAD, "designator": BAD } }));
        let from = part.source.unwrap();
        let conf: Configuration = read(json!({ "value": "", "label": BAD }));
        let raw = json!({
            "kind": "part", "document_id": "d", "document_name": BAD, "wvm": "w", "wvm_id": "w",
            "element_id": "e", "element_name": BAD, "element_type": "", "part_id": "p",
            "part_name": BAD, "configuration": "t=a\nb", "configuration_label": BAD,
            "assembly": { "document_id": "d", "wvm": "w", "wvm_id": "w", "element_id": "e",
                "element_name": BAD, "instance_path": [], "count_seen": 1 },
        });
        let source: Source = read(raw.clone());
        for name in [
            doc.name,
            el.name,
            part.name,
            from.config_label,
            from.designator,
            conf.label,
            source.document_name.clone(),
            source.element_name.clone(),
            source.part_name.clone(),
            source.configuration_label.clone(),
            source.assembly.clone().unwrap().element_name,
        ] {
            assert_eq!(name, GOOD);
        }
        let mut link = json!({ "source": raw, "history": [{ "event": "a\nb" }] });
        clean_link(&mut link);
        assert_eq!(link["history"][0]["event"], "a b");
        assert_eq!(link["source"]["configuration"], "t=a\nb", "goes to Onshape");
        assert_eq!(read::<Source>(link["source"].take()), source);
    }

    #[test]
    fn names_in_onshapes_own_answers_are_cleaned() {
        let folders: RawTabGroup = read(json!({ "groups": [{ "nodeId": "f", "groupName": BAD }] }));
        let configuration: RawConfiguration = read(json!({ "configurationParameters": [
            { "btType": "BTMConfigurationParameterEnum-105", "parameterId": "a",
              "parameterName": BAD, "defaultValue": "x",
              "options": [{ "option": "x", "optionName": BAD }] },
            { "btType": "new", "parameterId": "b", "parameterName": BAD },
        ] }));
        let assembly: AssemblyDef = read(json!({ "rootAssembly": { "instances": [
            { "id": "i", "type": "Part", "name": BAD, "designator": format!("a{BAD}"),
              "documentId": "d", "elementId": "e", "partId": "p",
              "fullConfiguration": "t=a\nb" },
            { "id": "j", "type": "Part", "name": BAD, "documentId": "d", "elementId": "e",
              "partId": "p", "fullConfiguration": "t=c" },
        ] } }));
        for text in [
            serde_json::to_string(&tab_tree(folders)).unwrap(),
            serde_json::to_string(&configuration.inputs()).unwrap(),
            serde_json::to_string(&assembly_items(&assembly, "d", "w")).unwrap(),
        ] {
            assert!(text.contains(GOOD), "{text}");
            assert!(!text.contains("\\n") && !text.contains("\\u"), "{text}");
        }
    }
}
