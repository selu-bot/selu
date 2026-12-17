//! The declaration contract: what a provider says about itself, and how core
//! checks it.
//!
//! This is the part of the contract the first milestone needs — `contract`,
//! labels and `context` feeds with a `concept` and a `map`. Every entry is
//! validated alone: a bad entry is dropped with a stable problem code and its
//! neighbours keep working.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::providers::concepts::{self, Concept, FieldKind};
use crate::providers::declared::{self, Listener, SignalKind, Tools, Watcher};
use crate::providers::paths::{Path, ValueSpec};

/// Contract versions this core understands.
pub const CONTRACT_MIN: i64 = 1;
pub const CONTRACT_MAX: i64 = 1;

/// Where a declaration came from. It decides how items arrive, nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A skill on the server: declared in its package, items come from its tools.
    Skill,
    Device,
    Core,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Device => "device",
            Self::Core => "core",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Partial,
    Ignored,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Ignored => "ignored",
        }
    }
}

/// A stable problem code and where in the declaration it was found. Never a
/// raw error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub code: String,
    pub at: String,
}

pub mod codes {
    pub const NOT_AN_OBJECT: &str = "not_an_object";
    pub const CONTRACT_MISSING: &str = "contract_missing";
    pub const CONTRACT_TOO_NEW: &str = "contract_too_new";
    pub const CONTRACT_UNSUPPORTED: &str = "contract_unsupported";
    pub const BAD_ID: &str = "bad_id";
    pub const DUPLICATE_ID: &str = "duplicate_id";
    pub const LABEL_MISSING_LANGUAGE: &str = "label_missing_language";
    pub const UNKNOWN_CONCEPT: &str = "unknown_concept";
    pub const CONCEPT_NOT_AVAILABLE_YET: &str = "concept_not_available_yet";
    pub const SYNC_MISSING: &str = "sync_missing";
    pub const MAP_MISSING: &str = "map_missing";
    pub const MAP_FIELD_MISSING: &str = "map_field_missing";
    pub const BAD_PATH: &str = "bad_path";
    pub const UNKNOWN_KEY: &str = "unknown_key";
    pub const DESCRIPTOR_MISSING: &str = "descriptor_missing";
    pub const TOOL_MISSING: &str = "tool_missing";
    pub const TOOL_NOT_FOUND: &str = "tool_not_found";
    pub const TOOL_NOT_READ_ONLY: &str = "tool_not_read_only";
    pub const UNKNOWN_KIND: &str = "unknown_kind";
    pub const KIND_RESERVED: &str = "kind_reserved";
    pub const ITEM_MISSING: &str = "item_missing";
    pub const BAD_VALUE: &str = "bad_value";
    pub const UNKNOWN_WATCHER: &str = "unknown_watcher";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub en: String,
    pub de: String,
}

impl Label {
    pub fn for_language(&self, language: &str) -> &str {
        if language.starts_with("de") {
            &self.de
        } else {
            &self.en
        }
    }
}

/// How one declared person field is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonField {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// One `context` entry: a shared concept this provider keeps up to date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFeed {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<Label>,
    pub concept: String,
    /// For a device connector: the key of its block in the sync call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
    /// Where the items are inside the block; the wire default applies when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<String>,
    /// Field name → path or template. `id` and `title` are required.
    pub map: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<PersonField>,
    /// For a provider on the server: the read-only tool core calls for the
    /// items, its arguments, and how often it may be called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval_s: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_interval_s: Option<i64>,
}

/// The validated, normalised copy of a declaration that core stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    pub contract: i64,
    pub id: String,
    pub label: Label,
    #[serde(default)]
    pub context: Vec<ContextFeed>,
    /// The kinds of thing this provider can report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalKind>,
    /// Tools core polls for items of those kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watchers: Vec<Watcher>,
    /// Tools core holds open, through which the provider reports the moment
    /// something happens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<Listener>,
    /// Parts of the contract this core does not act on yet (`serves`, `tools`,
    /// …). Kept as sent so a later version can read them after re-validation.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub later: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated {
    /// `None` when the whole declaration is ignored.
    pub declaration: Option<Declaration>,
    pub contract: i64,
    pub status: Status,
    pub problems: Vec<Problem>,
}

impl Validated {
    fn ignored(contract: i64, code: &str, at: &str) -> Self {
        Self {
            declaration: None,
            contract,
            status: Status::Ignored,
            problems: vec![problem(code, at)],
        }
    }
}

fn problem(code: &str, at: &str) -> Problem {
    Problem {
        code: code.to_string(),
        at: at.to_string(),
    }
}

/// Ids are short machine names: they end up in provider ids and signal kinds.
pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

fn read_label(value: Option<&Value>) -> Option<Label> {
    let object = value?.as_object()?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| text.chars().take(120).collect::<String>())
    };
    Some(Label {
        en: text("en")?,
        de: text("de")?,
    })
}

/// Keys of the contract that exist but are handled by later milestones.
const LATER_KEYS: &[&str] = &["serves", "tools"];
const KNOWN_KEYS: &[&str] = &[
    "contract",
    "id",
    "label",
    "context",
    "signals",
    "watchers",
    "listeners",
];
const FEED_KEYS: &[&str] = &[
    "id",
    "label",
    "concept",
    "sync",
    "items",
    "map",
    "tool",
    "args",
    "min_interval_s",
    "max_interval_s",
];

/// Validate a raw declaration. Nothing here can fail: the answer is always a
/// status, the usable part of the declaration, and stable problem codes.
#[cfg(test)]
pub fn validate(origin: Origin, raw: &Value) -> Validated {
    validate_with_tools(origin, raw, None)
}

/// Validate a declaration of a provider that has tools on the server: what
/// core is to call on its own must be one of `tools` and read-only.
pub fn validate_with_tools(origin: Origin, raw: &Value, tools: Tools<'_>) -> Validated {
    let Some(object) = raw.as_object() else {
        return Validated::ignored(0, codes::NOT_AN_OBJECT, "");
    };
    let Some(contract) = object.get("contract").and_then(Value::as_i64) else {
        return Validated::ignored(0, codes::CONTRACT_MISSING, "contract");
    };
    if contract > CONTRACT_MAX {
        return Validated::ignored(contract, codes::CONTRACT_TOO_NEW, "contract");
    }
    if contract < CONTRACT_MIN {
        return Validated::ignored(contract, codes::CONTRACT_UNSUPPORTED, "contract");
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_id(id) {
        return Validated::ignored(contract, codes::BAD_ID, "id");
    }

    let mut problems = Vec::new();
    let mut dropped = false;

    let label = match read_label(object.get("label")) {
        Some(label) => label,
        None => {
            // The provider stays usable under its id; the missing copy is
            // reported so it can be fixed.
            problems.push(problem(codes::LABEL_MISSING_LANGUAGE, "label"));
            dropped = true;
            Label {
                en: id.to_string(),
                de: id.to_string(),
            }
        }
    };

    let mut later = Map::new();
    for (key, value) in object {
        if LATER_KEYS.contains(&key.as_str()) {
            later.insert(key.clone(), value.clone());
        } else if !KNOWN_KEYS.contains(&key.as_str()) {
            problems.push(problem(codes::UNKNOWN_KEY, key));
        }
    }

    let mut context = Vec::new();
    let entries = object
        .get("context")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("context[{index}]");
        match validate_feed(origin, entry, tools, &at, &mut problems) {
            Ok(feed)
                if context
                    .iter()
                    .any(|known: &ContextFeed| known.id == feed.id) =>
            {
                problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.id")));
                dropped = true;
            }
            Ok(feed) => context.push(feed),
            Err(found) => {
                problems.push(found);
                dropped = true;
            }
        }
    }

    let entries_of = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut signals: Vec<SignalKind> = Vec::new();
    for (index, entry) in entries_of("signals").iter().enumerate() {
        let at = format!("signals[{index}]");
        match declared::validate_kind(entry, tools, &at, &mut problems) {
            Ok(kind) if signals.iter().any(|known| known.kind == kind.kind) => {
                problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.kind")));
                dropped = true;
            }
            Ok(kind) => signals.push(kind),
            Err(found) => {
                problems.push(found);
                dropped = true;
            }
        }
    }
    let mut watchers: Vec<Watcher> = Vec::new();
    for (index, entry) in entries_of("watchers").iter().enumerate() {
        let at = format!("watchers[{index}]");
        match declared::validate_watcher(entry, tools, &signals, &at, &mut problems) {
            // A watcher and a context feed each become one watched thing:
            // their ids share one space.
            Ok(watcher)
                if watchers.iter().any(|known| known.id == watcher.id)
                    || context.iter().any(|feed| feed.id == watcher.id) =>
            {
                problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.id")));
                dropped = true;
            }
            Ok(watcher) => watchers.push(watcher),
            Err(found) => {
                problems.push(found);
                dropped = true;
            }
        }
    }

    // What the provider can do (`serves`, `tools`) is kept as it was sent
    // and read by `providers::serve`; here each entry is checked.
    dropped |= crate::providers::serve::check(origin, id, object, tools, &mut problems);

    let mut listeners: Vec<Listener> = Vec::new();
    // A device's items come with its sync call: it has nothing to hold open.
    let declared_listeners = if origin == Origin::Device {
        Vec::new()
    } else {
        entries_of("listeners")
    };
    for (index, entry) in declared_listeners.iter().enumerate() {
        let at = format!("listeners[{index}]");
        match declared::validate_listener(entry, tools, &signals, &watchers, &at, &mut problems) {
            // Every watched thing of a provider has its own id.
            Ok(listener)
                if listeners.iter().any(|known| known.id == listener.id)
                    || watchers.iter().any(|watcher| watcher.id == listener.id)
                    || context.iter().any(|feed| feed.id == listener.id) =>
            {
                problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.id")));
                dropped = true;
            }
            Ok(listener) => listeners.push(listener),
            Err(found) => {
                problems.push(found);
                dropped = true;
            }
        }
    }

    Validated {
        declaration: Some(Declaration {
            contract,
            id: id.to_string(),
            label,
            context,
            signals,
            watchers,
            listeners,
            later,
        }),
        contract,
        status: if dropped { Status::Partial } else { Status::Ok },
        problems,
    }
}

fn validate_feed(
    origin: Origin,
    entry: &Value,
    tools: Tools<'_>,
    at: &str,
    notes: &mut Vec<Problem>,
) -> Result<ContextFeed, Problem> {
    let object = entry
        .as_object()
        .ok_or_else(|| problem(codes::NOT_AN_OBJECT, at))?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::trim);

    let id = text("id").unwrap_or_default();
    if !is_valid_id(id) {
        return Err(problem(codes::BAD_ID, &format!("{at}.id")));
    }
    let concept_name = text("concept").unwrap_or_default();
    let concept = concepts::find(concept_name)
        .ok_or_else(|| problem(codes::UNKNOWN_CONCEPT, &format!("{at}.concept")))?;
    if !concept.available {
        return Err(problem(
            codes::CONCEPT_NOT_AVAILABLE_YET,
            &format!("{at}.concept"),
        ));
    }
    let label = match object.get("label") {
        None => None,
        Some(value) => Some(
            read_label(Some(value))
                .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, &format!("{at}.label")))?,
        ),
    };
    let sync = text("sync").filter(|key| !key.is_empty());
    if origin == Origin::Device && sync.is_none() {
        return Err(problem(codes::SYNC_MISSING, &format!("{at}.sync")));
    }
    let tool = text("tool").filter(|tool| !tool.is_empty());
    let mut args = Value::Null;
    let mut bounds = (None, None);
    if origin == Origin::Skill {
        // Core fetches the items itself: with a tool of the skill that only reads.
        let tool = tool.ok_or_else(|| problem(codes::TOOL_MISSING, &format!("{at}.tool")))?;
        declared::check_read_tool(tools, tool, &format!("{at}.tool"))?;
        args = object.get("args").cloned().unwrap_or(Value::Null);
        declared::check_args(&args, &format!("{at}.args"))?;
        let (min, max) = declared::intervals(object);
        bounds = (Some(min), Some(max));
    }
    let items = match text("items") {
        None => None,
        Some(raw) => {
            Path::parse(raw).map_err(|_| problem(codes::BAD_PATH, &format!("{at}.items")))?;
            Some(raw.to_string())
        }
    };

    let map_object = object
        .get("map")
        .and_then(Value::as_object)
        .ok_or_else(|| problem(codes::MAP_MISSING, &format!("{at}.map")))?;
    let mut map = BTreeMap::new();
    let mut people = Vec::new();
    for (field, value) in map_object {
        let field_at = format!("{at}.map.{field}");
        if field == "people" {
            people = validate_people(value, &field_at)?;
            continue;
        }
        // A concept may call its one line something else (a person's `name`).
        let field = match concept.title_alias {
            Some(alias) if alias == field => "title",
            _ => field.as_str(),
        };
        let known = matches!(field, "id" | "title") || concept.field(field).is_some();
        if !known {
            // Small additions do not need a new contract version: the key is
            // ignored and noted, and the entry stays.
            notes.push(problem(codes::UNKNOWN_KEY, &field_at));
            continue;
        }
        let raw = value
            .as_str()
            .ok_or_else(|| problem(codes::BAD_PATH, &field_at))?;
        ValueSpec::parse(raw).map_err(|_| problem(codes::BAD_PATH, &field_at))?;
        map.insert(field.to_string(), raw.trim().to_string());
    }
    for required in ["id", "title"] {
        if !map.contains_key(required) {
            return Err(problem(
                codes::MAP_FIELD_MISSING,
                &format!("{at}.map.{required}"),
            ));
        }
    }
    for key in object.keys() {
        if !FEED_KEYS.contains(&key.as_str()) {
            notes.push(problem(codes::UNKNOWN_KEY, &format!("{at}.{key}")));
        }
    }

    Ok(ContextFeed {
        id: id.to_string(),
        label,
        concept: concept.name.to_string(),
        sync: sync.map(str::to_string),
        items,
        map,
        people,
        tool: tool.filter(|_| origin == Origin::Skill).map(str::to_string),
        args,
        min_interval_s: bounds.0,
        max_interval_s: bounds.1,
    })
}

fn validate_people(value: &Value, at: &str) -> Result<Vec<PersonField>, Problem> {
    let entries = value
        .as_array()
        .ok_or_else(|| problem(codes::BAD_PATH, at))?;
    let mut people = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let entry_at = format!("{at}[{index}]");
        let field: PersonField = serde_json::from_value(entry.clone())
            .map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
        Path::parse(&field.path).map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
        if let Some(name) = &field.name {
            Path::parse(name).map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
        }
        people.push(field);
    }
    Ok(people)
}

/// A context feed with its paths parsed, ready to map items.
#[derive(Debug, Clone)]
pub struct CompiledFeed {
    pub concept: &'static Concept,
    pub items: Option<Path>,
    pub item_id: ValueSpec,
    pub title: ValueSpec,
    pub fields: Vec<(String, FieldKind, ValueSpec)>,
    pub people: Vec<CompiledPerson>,
}

#[derive(Debug, Clone)]
pub struct CompiledPerson {
    pub path: Path,
    pub kind: String,
    pub name: Option<Path>,
    pub role: Option<String>,
}

impl ContextFeed {
    /// Parse the stored strings again. A stored feed passed validation, so
    /// this only fails if the stored copy was damaged.
    pub fn compile(&self) -> Option<CompiledFeed> {
        let concept = concepts::find(&self.concept).filter(|concept| concept.available)?;
        let spec = |field: &str| ValueSpec::parse(self.map.get(field)?).ok();
        let mut fields = Vec::new();
        for (field, raw) in &self.map {
            if let Some(kind) = concept.field(field) {
                fields.push((field.clone(), kind, ValueSpec::parse(raw).ok()?));
            }
        }
        let mut people = Vec::new();
        for person in &self.people {
            people.push(CompiledPerson {
                path: Path::parse(&person.path).ok()?,
                kind: person.kind.clone(),
                name: match &person.name {
                    Some(name) => Some(Path::parse(name).ok()?),
                    None => None,
                },
                role: person.role.clone(),
            });
        }
        Some(CompiledFeed {
            concept,
            items: match &self.items {
                Some(raw) => Some(Path::parse(raw).ok()?),
                None => None,
            },
            item_id: spec("id")?,
            title: spec("title")?,
            fields,
            people,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// The descriptor the plan gives for the phone's calendar connector.
    pub(crate) fn phone_descriptor() -> Value {
        json!({
            "contract": 1, "id": "calendar", "label": { "en": "Calendar", "de": "Kalender" },
            "context": [ { "id": "events", "concept": "event", "sync": "calendar",
                "map": { "id": "$.id", "title": "$.title", "starts_at": "$.start", "ends_at": "$.end",
                         "all_day": "$.all_day", "status": "$.status", "location": "$.location",
                         "people": [ { "path": "$.attendees[*]", "type": "name" } ] } } ],
            "serves": [ { "verb": "event.create", "command": "calendar.create_event", "risk": "write" } ],
            "tools": []
        })
    }

    /// A descriptor core has never heard of: another id, the same concept,
    /// entirely different field names.
    pub(crate) fn made_up_descriptor() -> Value {
        json!({
            "contract": 1, "id": "tide-table", "label": { "en": "Tide table", "de": "Gezeitenplan" },
            "context": [ { "id": "slots", "concept": "event", "sync": "tide-table",
                "items": "$.rows",
                "map": { "id": "$.ref", "title": "{{what}}", "starts_at": "$.window.from",
                         "ends_at": "$.window.until", "location": "$.harbour",
                         "people": [ { "path": "$.crew[*].nick", "type": "name" } ] } } ]
        })
    }

    /// The descriptor the phone's reminders connector is expected to send:
    /// its block fills the concept `task`.
    pub(crate) fn reminders_descriptor() -> Value {
        json!({
            "contract": 1, "id": "reminders", "label": { "en": "Reminders", "de": "Erinnerungen" },
            "context": [ { "id": "reminders", "concept": "task", "sync": "reminders",
                "map": { "id": "$.id", "title": "$.title", "due_at": "$.due", "done": "$.done",
                         "list": "$.list" } } ],
            "serves": [],
            "tools": []
        })
    }

    /// The descriptor the phone's contacts connector is expected to send:
    /// its block fills the concept `person`.
    pub(crate) fn contacts_descriptor() -> Value {
        json!({
            "contract": 1, "id": "contacts", "label": { "en": "Contacts", "de": "Kontakte" },
            "context": [ { "id": "people", "concept": "person", "sync": "contacts",
                "map": { "id": "$.id", "name": "$.name", "nickname": "$.nickname",
                         "birthday": "$.birthday", "relations": "$.relations", "dates": "$.dates",
                         "identifiers": "$.identifiers" } } ],
            "serves": [],
            "tools": []
        })
    }

    #[test]
    fn the_reminders_and_contacts_descriptors_need_nothing_but_their_concepts() {
        for descriptor in [reminders_descriptor(), contacts_descriptor()] {
            let validated = validate(Origin::Device, &descriptor);
            assert_eq!(validated.status, Status::Ok);
            assert!(validated.problems.is_empty(), "{:?}", validated.problems);
            let declaration = validated.declaration.unwrap();
            assert!(declaration.context[0].compile().is_some());
        }
        // A person's one line may be declared as `name` or as `title`; an
        // unknown key is noted and the entry stays.
        let mut by_title = contacts_descriptor();
        let map = by_title["context"][0]["map"].as_object_mut().unwrap();
        let name = map.remove("name").unwrap();
        map.insert("title".into(), name);
        map.insert("company".into(), json!("$.company"));
        let validated = validate(Origin::Device, &by_title);
        assert_eq!(validated.status, Status::Ok);
        assert_eq!(validated.problems.len(), 1);
        assert_eq!(validated.problems[0].code, codes::UNKNOWN_KEY);
        assert_eq!(
            validated.declaration.unwrap().context[0].map,
            validate(Origin::Device, &contacts_descriptor())
                .declaration
                .unwrap()
                .context[0]
                .map
        );
    }

    #[test]
    fn a_well_formed_descriptor_is_accepted_whole() {
        let validated = validate(Origin::Device, &phone_descriptor());
        assert_eq!(validated.status, Status::Ok);
        assert!(validated.problems.is_empty(), "{:?}", validated.problems);
        let declaration = validated.declaration.unwrap();
        assert_eq!(declaration.id, "calendar");
        assert_eq!(declaration.label.for_language("de"), "Kalender");
        assert_eq!(declaration.context.len(), 1);
        assert!(declaration.later.contains_key("serves"));
        assert!(declaration.signals.is_empty() && declaration.watchers.is_empty());
        assert!(declaration.context[0].compile().is_some());
        // The stored copy reads back to the same declaration.
        let stored = serde_json::to_string(&declaration).unwrap();
        assert_eq!(
            serde_json::from_str::<Declaration>(&stored).unwrap(),
            declaration
        );
    }

    #[test]
    fn an_unknown_concept_drops_only_that_entry() {
        let mut raw = phone_descriptor();
        raw["context"].as_array_mut().unwrap().push(json!({
            "id": "moods", "concept": "mood", "sync": "moods",
            "map": { "id": "$.id", "title": "$.title" }
        }));
        let validated = validate(Origin::Device, &raw);
        assert_eq!(validated.status, Status::Partial);
        assert_eq!(
            validated.problems,
            vec![Problem {
                code: codes::UNKNOWN_CONCEPT.into(),
                at: "context[1].concept".into()
            }]
        );
        assert_eq!(validated.declaration.unwrap().context.len(), 1);
    }

    #[test]
    fn a_bad_path_drops_only_that_entry() {
        let mut raw = phone_descriptor();
        raw["context"][0]["map"]["starts_at"] = json!("start");
        raw["context"].as_array_mut().unwrap().push(json!({
            "id": "more", "concept": "event", "sync": "more",
            "map": { "id": "$.id", "title": "$.name" }
        }));
        let validated = validate(Origin::Device, &raw);
        assert_eq!(validated.status, Status::Partial);
        assert_eq!(validated.problems[0].code, codes::BAD_PATH);
        assert_eq!(validated.problems[0].at, "context[0].map.starts_at");
        let declaration = validated.declaration.unwrap();
        assert_eq!(declaration.context.len(), 1);
        assert_eq!(declaration.context[0].id, "more");
    }

    #[test]
    fn stable_codes_cover_the_other_ways_an_entry_can_be_wrong() {
        let cases = [
            (
                json!({ "id": "a", "concept": "place", "sync": "a", "map": { "id": "$.id", "title": "$.t" } }),
                codes::CONCEPT_NOT_AVAILABLE_YET,
            ),
            (
                json!({ "id": "a", "concept": "event", "map": { "id": "$.id", "title": "$.t" } }),
                codes::SYNC_MISSING,
            ),
            (
                json!({ "id": "a", "concept": "event", "sync": "a" }),
                codes::MAP_MISSING,
            ),
            (
                json!({ "id": "a", "concept": "event", "sync": "a", "map": { "id": "$.id" } }),
                codes::MAP_FIELD_MISSING,
            ),
            (
                json!({ "id": "Not OK", "concept": "event", "sync": "a", "map": { "id": "$.id", "title": "$.t" } }),
                codes::BAD_ID,
            ),
            (
                json!({ "id": "a", "concept": "event", "sync": "a", "label": { "en": "Only English" }, "map": { "id": "$.id", "title": "$.t" } }),
                codes::LABEL_MISSING_LANGUAGE,
            ),
            (
                json!({ "id": "a", "concept": "event", "sync": "a", "map": { "id": "$.id", "title": "$.t", "people": [ { "path": "attendees", "type": "name" } ] } }),
                codes::BAD_PATH,
            ),
        ];
        for (entry, code) in cases {
            let raw = json!({ "contract": 1, "id": "x", "label": { "en": "X", "de": "X" }, "context": [entry] });
            let validated = validate(Origin::Device, &raw);
            assert_eq!(validated.status, Status::Partial, "{code}");
            assert_eq!(validated.problems[0].code, code);
            assert!(validated.declaration.unwrap().context.is_empty());
        }
    }

    #[test]
    fn unknown_keys_are_noted_without_dropping_anything() {
        let mut raw = phone_descriptor();
        raw["colour"] = json!("blue");
        raw["context"][0]["map"]["mood"] = json!("$.mood");
        let validated = validate(Origin::Device, &raw);
        assert_eq!(validated.status, Status::Ok);
        let codes_found: Vec<_> = validated.problems.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes_found, vec![codes::UNKNOWN_KEY, codes::UNKNOWN_KEY]);
        assert_eq!(validated.declaration.unwrap().context.len(), 1);
    }

    #[test]
    fn contract_versions_outside_the_supported_range_are_ignored_whole() {
        let cases = [
            (json!("nope"), codes::NOT_AN_OBJECT),
            (json!({ "id": "x" }), codes::CONTRACT_MISSING),
            (json!({ "contract": 2, "id": "x" }), codes::CONTRACT_TOO_NEW),
            (
                json!({ "contract": 0, "id": "x" }),
                codes::CONTRACT_UNSUPPORTED,
            ),
            (json!({ "contract": 1, "id": "Bad Id" }), codes::BAD_ID),
        ];
        for (raw, code) in cases {
            let validated = validate(Origin::Device, &raw);
            assert_eq!(validated.status, Status::Ignored);
            assert!(validated.declaration.is_none());
            assert_eq!(validated.problems[0].code, code);
        }
    }

    #[test]
    fn a_missing_provider_label_is_reported_and_falls_back_to_the_id() {
        let raw = json!({ "contract": 1, "id": "x", "label": { "en": "X" }, "context": [] });
        let validated = validate(Origin::Core, &raw);
        assert_eq!(validated.status, Status::Partial);
        assert_eq!(validated.problems[0].code, codes::LABEL_MISSING_LANGUAGE);
        assert_eq!(validated.declaration.unwrap().label.de, "x");
    }
}
