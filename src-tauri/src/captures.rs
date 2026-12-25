//! Runs the parsers over real answers of Onshape, when there are any:
//! `ONSLICER_CAPTURES=<folder> cargo test captures -- --ignored`. The files are
//! private (they name a user and documents) and must stay out of this repo.
//! They are of a made-up document: a configured block, three bodies, and an
//! assembly of two blocks, a body and a subassembly.

use serde_json::Value;

use crate::configs::{InputKind, RawConfiguration};
use crate::model::{assembly_items, tab_tree, AssemblyDef, RawTabGroup, TabNode};

fn file(start: &str) -> Value {
    let dir = std::env::var("ONSLICER_CAPTURES").unwrap();
    let path = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with(start) && name.ends_with(".body.json")
        })
        .unwrap();
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
#[ignore = "needs captured answers"]
fn a_list_input() {
    let raw: RawConfiguration = serde_json::from_value(file("01-")).unwrap();
    let inputs = raw.inputs();
    assert!(inputs.unknown.is_empty());
    let InputKind::List { default, options } = &inputs.items[0].kind else {
        panic!("{:?}", inputs.items[0].kind);
    };
    assert_eq!(options.len(), 2);
    assert!(options.iter().any(|o| o.value == *default));
    // What this app builds itself is what Onshape would have answered.
    let encoded = file("14-")["encodedId"].as_str().unwrap().to_string();
    let own = options
        .iter()
        .map(|o| format!("{}={}", inputs.items[0].id, o.value));
    assert!(own.collect::<Vec<_>>().contains(&encoded));
}

#[test]
#[ignore = "needs captured answers"]
fn a_tab_has_one_microversion_in_both_answers() {
    let of = |v: Value| -> Vec<_> {
        let tabs = v.as_array().unwrap().iter();
        tabs.map(|t| (t["id"].clone(), t["microversionId"].clone()))
            .collect()
    };
    let at_microversion = of(file("03-"));
    assert!(at_microversion
        .iter()
        .all(|t| t.0.is_string() && t.1.is_string()));
    assert_eq!(at_microversion, of(file("04-")));
}

#[test]
#[ignore = "needs captured answers"]
fn an_assembly() {
    let raw = file("10-");
    let doc = raw["rootAssembly"]["documentId"]
        .as_str()
        .unwrap()
        .to_string();
    let def: AssemblyDef = serde_json::from_value(raw).unwrap();
    let items = assembly_items(&def, &doc, "w1");
    assert_eq!(items.len(), 4, "the subassembly's part too: {items:?}");
    for i in &items {
        assert_eq!(i.body_type, "solid");
        assert!(!i.name.is_empty());
        assert_eq!(i.source.as_ref().unwrap().document_id, doc);
    }
    let sources: Vec<_> = items.iter().filter_map(|i| i.source.as_ref()).collect();
    assert_eq!(
        sources
            .iter()
            .filter(|s| s.configuration != "default")
            .count(),
        2
    );
}

#[test]
#[ignore = "needs captured answers"]
fn tabs_without_folders() {
    let root: RawTabGroup = serde_json::from_value(file("12-")["folders"].clone()).unwrap();
    let tree = tab_tree(root);
    assert!(!tree.is_empty());
    assert!(tree.iter().all(|n| matches!(n, TabNode::Tab { .. })));
}
