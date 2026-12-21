//! `DOCS_IMPACT.yaml` at the root of the repository is written by hand, one
//! entry appended per change. Nothing reads it at run time, so a slip in its
//! indentation went unnoticed for forty entries. These tests read it.

use std::collections::HashSet;
use std::path::Path;

/// What every entry names (see the head of the file).
const KEYS: [&str; 10] = [
    "id",
    "date",
    "pr",
    "area",
    "type",
    "audience",
    "summary",
    "affected_files",
    "docs_sections",
    "details",
];

fn entries() -> Vec<serde_yaml::Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../DOCS_IMPACT.yaml");
    let text = std::fs::read_to_string(&path).expect("read DOCS_IMPACT.yaml");
    let file: serde_yaml::Value = serde_yaml::from_str(&text).expect(
        "DOCS_IMPACT.yaml is not valid YAML — an entry is a list item under `entries:`, \
         indented by two spaces, its keys by four",
    );
    file.get("entries")
        .and_then(|entries| entries.as_sequence())
        .expect("DOCS_IMPACT.yaml has a list under `entries:`")
        .clone()
}

#[test]
fn the_file_is_yaml_and_every_entry_has_every_key() {
    let entries = entries();
    assert!(entries.len() >= 259, "entries are never removed");
    for entry in &entries {
        let id = entry.get("id").and_then(|id| id.as_str()).unwrap_or("?");
        assert!(entry.is_mapping(), "entry {id} is not a mapping");
        for key in KEYS {
            assert!(entry.get(key).is_some(), "entry {id} has no `{key}`");
        }
    }
}

#[test]
fn no_id_is_used_twice() {
    let mut seen = HashSet::new();
    for entry in entries() {
        let id = entry
            .get("id")
            .and_then(|id| id.as_str())
            .expect("an entry's id is text")
            .to_string();
        assert!(seen.insert(id.clone()), "the id {id} is used twice");
    }
}
