//! What a provider on the server may declare beyond context feeds: the kinds
//! of thing it can report (`signals`) and the tools core may call on a timer
//! to find them (`watchers`).
//!
//! Like every part of the contract this is paths and templates, no logic, and
//! every entry is validated alone. Nothing in here knows a provider: a kind's
//! name is a key and nothing else.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::providers::concepts;
use crate::providers::contract::{Label, PersonField, Problem, codes, is_valid_id};
use crate::providers::paths::{Path, Template, ValueSpec};

/// Core never polls faster than this, whatever a declaration says.
pub const MIN_INTERVAL_FLOOR_S: i64 = 60;
const DEFAULT_MIN_INTERVAL_S: i64 = 900;
const DEFAULT_MAX_INTERVAL_S: i64 = 3600;
const MAX_INTERVAL_CEILING_S: i64 = 24 * 3600;
const MAX_DESCRIPTION_CHARS: usize = 600;

pub const RISK_READ: &str = "read";

/// A tool of the provider, as far as the contract needs to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: String,
    /// `read`, `write`, `external` or `destructive`; `None` when undeclared.
    pub risk: Option<String>,
}

/// The tools a declaration may refer to. `None` for a provider that has no
/// tools on the server (a device connector's items come from the sync call).
pub type Tools<'a> = Option<&'a [ToolInfo]>;

/// A field that carries a time, and what the time means (`due`, `start`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeField {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// The provider's own view of one item, read from the item itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemHints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<String>,
}

/// How to read one item of a kind into the signal envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<PersonField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topic: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub times: Vec<TimeField>,
    #[serde(default)]
    pub hints: ItemHints,
}

/// How to fetch the whole item later: a read-only tool and its arguments,
/// filled from the item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    /// Where the tool's result says that the person has dealt with the item
    /// themselves since — answered the message, paid the bill: a path to a
    /// boolean. Having seen or read it is not having dealt with it. When
    /// every item a card came from says so, the card is put away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dealt_with: Option<String>,
}

/// One kind of thing a provider can report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalKind {
    pub kind: String,
    pub label: Label,
    /// Completes "Seen in … on 12 Dec".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_in: Option<Label>,
    /// Plain language for the model — all core knows about this kind.
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<String>,
    /// `normal` or `private`.
    pub sensitivity: String,
    #[serde(default)]
    pub may_interrupt: bool,
    /// Debounce per item id, in seconds.
    #[serde(default)]
    pub coalesce_s: i64,
    pub item: ItemSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Detail>,
    /// The title and the time say all there is to say about one of these.
    /// When a rule of the user asks to be told about them, the card is
    /// made from the signal as it is and no model is asked for words.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain_card: bool,
}

/// A tool core calls on a timer; its result holds items of one kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watcher {
    pub id: String,
    pub label: Label,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    /// Where the items are in the tool's result; `$.items` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<String>,
    pub emits: String,
    /// What to remember from one poll for the next: name → path in the result.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cursor: BTreeMap<String, String>,
    pub min_interval_s: i64,
    pub max_interval_s: i64,
}

/// A tool that stays open: core holds the call and the provider sends items
/// the moment it has them. Each chunk it sends is read like a watcher's
/// result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listener {
    pub id: String,
    pub label: Label,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    /// Where the items are in one chunk; `$.items` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<String>,
    pub emits: String,
    /// What to remember from each chunk, so a stream that is opened again
    /// can go on where the last one stopped: name → path in the chunk.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cursor: BTreeMap<String, String>,
    /// The watcher that brings the same things more slowly. While the
    /// stream is healthy that watcher rests; whenever it is not, the watcher
    /// is what core falls back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead_of: Option<String>,
}

fn problem(code: &str, at: &str) -> Problem {
    Problem {
        code: code.to_string(),
        at: at.to_string(),
    }
}

fn text<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// A kind's name: an id, with dots allowed to group kinds.
fn is_valid_kind(kind: &str) -> bool {
    !kind.starts_with('.')
        && !kind.ends_with('.')
        && kind.split('.').all(is_valid_id)
        && kind.len() <= 64
}

fn level(
    object: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
    at: &str,
) -> Result<Option<String>, Problem> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if allowed.contains(&value.trim()) => {
            Ok(Some(value.trim().to_string()))
        }
        Some(_) => Err(problem(codes::BAD_VALUE, &format!("{at}.{key}"))),
    }
}

pub const IMPORTANCE_LEVELS: &[&str] = &["low", "normal", "high"];
pub const URGENCY_LEVELS: &[&str] = &["now", "today", "whenever"];

/// A tool core calls on its own must exist and be declared read-only.
pub fn check_read_tool(tools: Tools<'_>, name: &str, at: &str) -> Result<(), Problem> {
    let Some(tools) = tools else {
        return Err(problem(codes::TOOL_NOT_FOUND, at));
    };
    let tool = tools
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| problem(codes::TOOL_NOT_FOUND, at))?;
    if tool.risk.as_deref() != Some(RISK_READ) {
        return Err(problem(codes::TOOL_NOT_READ_ONLY, at));
    }
    Ok(())
}

/// Every string inside declared arguments must be a readable template.
pub fn check_args(args: &Value, at: &str) -> Result<(), Problem> {
    match args {
        Value::String(text) => Template::parse(text)
            .map(|_| ())
            .map_err(|_| problem(codes::BAD_PATH, at)),
        Value::Array(entries) => entries.iter().try_for_each(|entry| check_args(entry, at)),
        Value::Object(object) => object
            .iter()
            .try_for_each(|(key, value)| check_args(value, &format!("{at}.{key}"))),
        _ => Ok(()),
    }
}

/// Fill declared arguments from `scope` (an item, or `{cursor: …}`). A string
/// that is filled with nothing is left out, so a tool sees its own default
/// instead of an empty value.
pub fn render_args(args: &Value, scope: &Value) -> Value {
    fn emptied(declared: &Value, filled: &Value) -> bool {
        declared.as_str().is_some_and(|text| text.contains("{{")) && filled.as_str() == Some("")
    }
    match args {
        Value::String(text) => match Template::parse(text) {
            Ok(template) => Value::String(template.render(scope)),
            Err(_) => Value::String(String::new()),
        },
        Value::Array(entries) => Value::Array(
            entries
                .iter()
                .map(|entry| (entry, render_args(entry, scope)))
                .filter(|(declared, filled)| !emptied(declared, filled))
                .map(|(_, filled)| filled)
                .collect(),
        ),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, declared)| (key, declared, render_args(declared, scope)))
                .filter(|(_, declared, filled)| !emptied(declared, filled))
                .map(|(key, _, filled)| (key.clone(), filled))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Read the declared polling bounds. Core's own floor always applies.
pub fn intervals(object: &Map<String, Value>) -> (i64, i64) {
    let read = |key: &str, default: i64| {
        object
            .get(key)
            .and_then(Value::as_i64)
            .filter(|seconds| *seconds > 0)
            .unwrap_or(default)
    };
    let min = read("min_interval_s", DEFAULT_MIN_INTERVAL_S)
        .clamp(MIN_INTERVAL_FLOOR_S, MAX_INTERVAL_CEILING_S);
    let max =
        read("max_interval_s", DEFAULT_MAX_INTERVAL_S.max(min)).clamp(min, MAX_INTERVAL_CEILING_S);
    (min, max)
}

fn paths(value: Option<&Value>, at: &str) -> Result<Vec<String>, Problem> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| problem(codes::BAD_PATH, at))?;
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let raw = entry
                .as_str()
                .ok_or_else(|| problem(codes::BAD_PATH, &format!("{at}[{index}]")))?;
            Path::parse(raw).map_err(|_| problem(codes::BAD_PATH, &format!("{at}[{index}]")))?;
            Ok(raw.trim().to_string())
        })
        .collect()
}

fn optional_path(
    object: &Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<Option<String>, Problem> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| problem(codes::BAD_PATH, &format!("{at}.{key}")))?;
            Path::parse(raw).map_err(|_| problem(codes::BAD_PATH, &format!("{at}.{key}")))?;
            Ok(Some(raw.trim().to_string()))
        }
    }
}

fn validate_item(value: Option<&Value>, at: &str) -> Result<ItemSpec, Problem> {
    let object = value
        .and_then(Value::as_object)
        .ok_or_else(|| problem(codes::ITEM_MISSING, at))?;
    let spec = |key: &str| -> Result<String, Problem> {
        let raw = text(object, key)
            .ok_or_else(|| problem(codes::MAP_FIELD_MISSING, &format!("{at}.{key}")))?;
        ValueSpec::parse(raw).map_err(|_| problem(codes::BAD_PATH, &format!("{at}.{key}")))?;
        Ok(raw.to_string())
    };
    let people = match object.get("people") {
        None => Vec::new(),
        Some(value) => {
            let people_at = format!("{at}.people");
            let entries = value
                .as_array()
                .ok_or_else(|| problem(codes::BAD_PATH, &people_at))?;
            let mut people = Vec::new();
            for (index, entry) in entries.iter().enumerate() {
                let entry_at = format!("{people_at}[{index}]");
                let field: PersonField = serde_json::from_value(entry.clone())
                    .map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
                Path::parse(&field.path).map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
                if let Some(name) = &field.name {
                    Path::parse(name).map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
                }
                people.push(field);
            }
            people
        }
    };
    let times = match object.get("times") {
        None => Vec::new(),
        Some(value) => {
            let times_at = format!("{at}.times");
            let entries = value
                .as_array()
                .ok_or_else(|| problem(codes::BAD_PATH, &times_at))?;
            let mut times = Vec::new();
            for (index, entry) in entries.iter().enumerate() {
                let entry_at = format!("{times_at}[{index}]");
                let field: TimeField = serde_json::from_value(entry.clone())
                    .map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
                Path::parse(&field.path).map_err(|_| problem(codes::BAD_PATH, &entry_at))?;
                times.push(field);
            }
            times
        }
    };
    let hints_at = format!("{at}.hints");
    let hints = match object.get("hints").and_then(Value::as_object) {
        None => ItemHints::default(),
        Some(hints) => ItemHints {
            importance: optional_path(hints, "importance", &hints_at)?,
            urgency: optional_path(hints, "urgency", &hints_at)?,
        },
    };
    Ok(ItemSpec {
        id: spec("id")?,
        title: spec("title")?,
        occurred_at: optional_path(object, "occurred_at", at)?,
        people,
        topic: paths(object.get("topic"), &format!("{at}.topic"))?,
        refs: paths(object.get("refs"), &format!("{at}.refs"))?,
        times,
        hints,
    })
}

const KIND_KEYS: &[&str] = &[
    "kind",
    "label",
    "seen_in",
    "description",
    "importance",
    "urgency",
    "sensitivity",
    "may_interrupt",
    "coalesce_s",
    "item",
    "detail",
    "plain_card",
];
const WATCHER_KEYS: &[&str] = &[
    "id",
    "label",
    "tool",
    "args",
    "items",
    "emits",
    "cursor",
    "min_interval_s",
    "max_interval_s",
];

const LISTENER_KEYS: &[&str] = &[
    "id",
    "label",
    "tool",
    "args",
    "items",
    "emits",
    "cursor",
    "instead_of",
];

fn note_unknown_keys(
    object: &Map<String, Value>,
    known: &[&str],
    at: &str,
    notes: &mut Vec<Problem>,
) {
    for key in object.keys() {
        if !known.contains(&key.as_str()) {
            notes.push(problem(codes::UNKNOWN_KEY, &format!("{at}.{key}")));
        }
    }
}

fn read_label(value: Option<&Value>) -> Option<Label> {
    let object = value?.as_object()?;
    let part = |key: &str| text(object, key).map(|text| text.chars().take(120).collect::<String>());
    Some(Label {
        en: part("en")?,
        de: part("de")?,
    })
}

/// Validate one declared kind.
pub fn validate_kind(
    entry: &Value,
    tools: Tools<'_>,
    at: &str,
    notes: &mut Vec<Problem>,
) -> Result<SignalKind, Problem> {
    let object = entry
        .as_object()
        .ok_or_else(|| problem(codes::NOT_AN_OBJECT, at))?;
    let kind = text(object, "kind").unwrap_or_default();
    if !is_valid_kind(kind) {
        return Err(problem(codes::BAD_ID, &format!("{at}.kind")));
    }
    // Kinds core raises itself belong to core: a provider cannot declare one.
    if concepts::is_core_kind(kind) || concepts::is_core_kind(&format!("{kind}.")) {
        return Err(problem(codes::KIND_RESERVED, &format!("{at}.kind")));
    }
    let label = read_label(object.get("label"))
        .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, &format!("{at}.label")))?;
    let seen_in = match object.get("seen_in") {
        None => None,
        Some(value) => Some(
            read_label(Some(value))
                .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, &format!("{at}.seen_in")))?,
        ),
    };
    let sensitivity = level(object, "sensitivity", &["normal", "private"], at)?
        .unwrap_or_else(|| "normal".to_string());
    let detail = match object.get("detail") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let detail_at = format!("{at}.detail");
            let detail = value
                .as_object()
                .ok_or_else(|| problem(codes::NOT_AN_OBJECT, &detail_at))?;
            let tool = text(detail, "tool")
                .ok_or_else(|| problem(codes::TOOL_NOT_FOUND, &format!("{detail_at}.tool")))?;
            check_read_tool(tools, tool, &format!("{detail_at}.tool"))?;
            let args = detail.get("args").cloned().unwrap_or(Value::Null);
            check_args(&args, &format!("{detail_at}.args"))?;
            let dealt_with = match detail.get("dealt_with") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .filter(|path| Path::parse(path).is_ok())
                        .ok_or_else(|| {
                            problem(codes::BAD_PATH, &format!("{detail_at}.dealt_with"))
                        })?
                        .trim()
                        .to_string(),
                ),
            };
            Some(Detail {
                tool: tool.to_string(),
                args,
                dealt_with,
            })
        }
    };
    note_unknown_keys(object, KIND_KEYS, at, notes);
    Ok(SignalKind {
        kind: kind.to_string(),
        label,
        seen_in,
        description: text(object, "description")
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect(),
        importance: level(object, "importance", IMPORTANCE_LEVELS, at)?,
        urgency: level(object, "urgency", URGENCY_LEVELS, at)?,
        sensitivity,
        may_interrupt: object.get("may_interrupt").and_then(Value::as_bool) == Some(true),
        coalesce_s: object
            .get("coalesce_s")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .clamp(0, 24 * 3600),
        item: validate_item(object.get("item"), &format!("{at}.item"))?,
        detail,
        plain_card: object.get("plain_card").and_then(Value::as_bool) == Some(true),
    })
}

/// Validate one declared watcher against the kinds that passed.
pub fn validate_watcher(
    entry: &Value,
    tools: Tools<'_>,
    kinds: &[SignalKind],
    at: &str,
    notes: &mut Vec<Problem>,
) -> Result<Watcher, Problem> {
    let object = entry
        .as_object()
        .ok_or_else(|| problem(codes::NOT_AN_OBJECT, at))?;
    let id = text(object, "id").unwrap_or_default();
    if !is_valid_id(id) {
        return Err(problem(codes::BAD_ID, &format!("{at}.id")));
    }
    let label = read_label(object.get("label"))
        .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, &format!("{at}.label")))?;
    let tool = text(object, "tool")
        .ok_or_else(|| problem(codes::TOOL_NOT_FOUND, &format!("{at}.tool")))?;
    check_read_tool(tools, tool, &format!("{at}.tool"))?;
    let args = object.get("args").cloned().unwrap_or(Value::Null);
    check_args(&args, &format!("{at}.args"))?;
    let items = optional_path(object, "items", at)?;
    let emits = text(object, "emits").unwrap_or_default();
    if !kinds.iter().any(|kind| kind.kind == emits) {
        return Err(problem(codes::UNKNOWN_KIND, &format!("{at}.emits")));
    }
    let cursor = read_cursor(object, at)?;
    let (min_interval_s, max_interval_s) = intervals(object);
    note_unknown_keys(object, WATCHER_KEYS, at, notes);
    Ok(Watcher {
        id: id.to_string(),
        label,
        tool: tool.to_string(),
        args,
        items,
        emits: emits.to_string(),
        cursor,
        min_interval_s,
        max_interval_s,
    })
}

fn read_cursor(object: &Map<String, Value>, at: &str) -> Result<BTreeMap<String, String>, Problem> {
    let mut cursor = BTreeMap::new();
    if let Some(declared) = object.get("cursor") {
        let cursor_at = format!("{at}.cursor");
        let declared = declared
            .as_object()
            .ok_or_else(|| problem(codes::BAD_PATH, &cursor_at))?;
        for (name, path) in declared {
            let raw = path
                .as_str()
                .ok_or_else(|| problem(codes::BAD_PATH, &format!("{cursor_at}.{name}")))?;
            Path::parse(raw)
                .map_err(|_| problem(codes::BAD_PATH, &format!("{cursor_at}.{name}")))?;
            cursor.insert(name.clone(), raw.trim().to_string());
        }
    }
    Ok(cursor)
}

/// Validate one declared listener against the kinds and watchers that passed.
pub fn validate_listener(
    entry: &Value,
    tools: Tools<'_>,
    kinds: &[SignalKind],
    watchers: &[Watcher],
    at: &str,
    notes: &mut Vec<Problem>,
) -> Result<Listener, Problem> {
    let object = entry
        .as_object()
        .ok_or_else(|| problem(codes::NOT_AN_OBJECT, at))?;
    let id = text(object, "id").unwrap_or_default();
    if !is_valid_id(id) {
        return Err(problem(codes::BAD_ID, &format!("{at}.id")));
    }
    let label = read_label(object.get("label"))
        .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, &format!("{at}.label")))?;
    let tool = text(object, "tool")
        .ok_or_else(|| problem(codes::TOOL_NOT_FOUND, &format!("{at}.tool")))?;
    check_read_tool(tools, tool, &format!("{at}.tool"))?;
    let args = object.get("args").cloned().unwrap_or(Value::Null);
    check_args(&args, &format!("{at}.args"))?;
    let items = optional_path(object, "items", at)?;
    let emits = text(object, "emits").unwrap_or_default();
    if !kinds.iter().any(|kind| kind.kind == emits) {
        return Err(problem(codes::UNKNOWN_KIND, &format!("{at}.emits")));
    }
    let cursor = read_cursor(object, at)?;
    let instead_of = match object.get("instead_of") {
        None | Some(Value::Null) => None,
        Some(value) => {
            // It must name a watcher of this declaration that brings the
            // same kind: that is what core falls back to.
            let named = value.as_str().map(str::trim).unwrap_or_default();
            if !watchers
                .iter()
                .any(|watcher| watcher.id == named && watcher.emits == emits)
            {
                return Err(problem(codes::UNKNOWN_WATCHER, &format!("{at}.instead_of")));
            }
            Some(named.to_string())
        }
    };
    note_unknown_keys(object, LISTENER_KEYS, at, notes);
    Ok(Listener {
        id: id.to_string(),
        label,
        tool: tool.to_string(),
        args,
        items,
        emits: emits.to_string(),
        cursor,
        instead_of,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_kind_can_say_that_a_plain_card_is_all_there_is_to_say() {
        let label = json!({ "en": "A", "de": "A" });
        let read = |extra: Value| {
            let mut entry = json!({ "kind": "door.opened", "label": label, "item": { "id": "$.id", "title": "$.t" } });
            if !extra.is_null() {
                entry["plain_card"] = extra;
            }
            let mut notes = Vec::new();
            let kind = validate_kind(&entry, None, "signals[0]", &mut notes).unwrap();
            assert!(notes.is_empty(), "`plain_card` is a known key");
            kind
        };
        assert!(read(json!(true)).plain_card);
        assert!(!read(json!(false)).plain_card);
        assert!(!read(Value::Null).plain_card);
        // Kept when the declaration is stored, left out when it is not set.
        let stored = serde_json::to_value(read(json!(true))).unwrap();
        assert_eq!(stored["plain_card"], true);
        let stored = serde_json::to_value(read(Value::Null)).unwrap();
        assert!(stored.get("plain_card").is_none());
    }

    #[test]
    fn a_listener_names_a_read_tool_a_declared_kind_and_a_watcher_of_that_kind() {
        let tools = [
            ToolInfo {
                name: "follow".into(),
                risk: Some(RISK_READ.into()),
            },
            ToolInfo {
                name: "list".into(),
                risk: Some(RISK_READ.into()),
            },
            ToolInfo {
                name: "send".into(),
                risk: Some("external".into()),
            },
        ];
        let label = json!({ "en": "A", "de": "A" });
        let mut notes = Vec::new();
        let kind = |name: &str| {
            validate_kind(
                &json!({ "kind": name, "label": label, "item": { "id": "$.id", "title": "$.t" } }),
                Some(&tools),
                "signals[0]",
                &mut Vec::new(),
            )
            .unwrap()
        };
        let kinds = [kind("ping"), kind("pong")];
        let watchers = [validate_watcher(
            &json!({ "id": "slow", "label": label, "tool": "list", "emits": "ping" }),
            Some(&tools),
            &kinds,
            "watchers[0]",
            &mut notes,
        )
        .unwrap()];
        let check = |entry: Value| {
            validate_listener(
                &entry,
                Some(&tools),
                &kinds,
                &watchers,
                "listeners[0]",
                &mut Vec::new(),
            )
        };
        let good = check(json!({
            "id": "live", "label": label, "tool": "follow", "emits": "ping", "instead_of": "slow",
            "args": { "after": "{{cursor.after}}" }, "items": "$.events", "cursor": { "after": "$.last" }
        }))
        .unwrap();
        assert_eq!(good.instead_of.as_deref(), Some("slow"));
        assert_eq!(good.cursor["after"], "$.last");
        // On its own, with nothing declared beside the tool and the kind.
        let alone =
            check(json!({ "id": "live", "label": label, "tool": "follow", "emits": "pong" }))
                .unwrap();
        assert!(alone.instead_of.is_none() && alone.items.is_none());

        let cases = [
            (
                json!({ "id": "live", "label": label, "tool": "send", "emits": "ping" }),
                codes::TOOL_NOT_READ_ONLY,
                "listeners[0].tool",
            ),
            (
                json!({ "id": "live", "label": label, "tool": "gone", "emits": "ping" }),
                codes::TOOL_NOT_FOUND,
                "listeners[0].tool",
            ),
            (
                json!({ "id": "live", "label": label, "tool": "follow", "emits": "peng" }),
                codes::UNKNOWN_KIND,
                "listeners[0].emits",
            ),
            (
                json!({ "id": "live", "label": label, "tool": "follow", "emits": "ping", "instead_of": "nope" }),
                codes::UNKNOWN_WATCHER,
                "listeners[0].instead_of",
            ),
            // The watcher it would stand in for brings another kind.
            (
                json!({ "id": "live", "label": label, "tool": "follow", "emits": "pong", "instead_of": "slow" }),
                codes::UNKNOWN_WATCHER,
                "listeners[0].instead_of",
            ),
            (
                json!({ "id": "live", "label": { "en": "A" }, "tool": "follow", "emits": "ping" }),
                codes::LABEL_MISSING_LANGUAGE,
                "listeners[0].label",
            ),
            (
                json!({ "id": "live", "label": label, "tool": "follow", "emits": "ping", "cursor": { "a": "last" } }),
                codes::BAD_PATH,
                "listeners[0].cursor.a",
            ),
        ];
        for (entry, code, at) in cases {
            let found = check(entry).unwrap_err();
            assert_eq!((found.code.as_str(), found.at.as_str()), (code, at));
        }
    }

    #[test]
    fn arguments_are_filled_and_empty_ones_left_out() {
        let args = json!({ "folder": "INBOX", "limit": 20, "since": "{{cursor.since}}", "tags": ["{{cursor.tag}}", "x"] });
        assert_eq!(
            render_args(&args, &json!({ "cursor": { "since": "2026-12-14" } })),
            json!({ "folder": "INBOX", "limit": 20, "since": "2026-12-14", "tags": ["x"] })
        );
        assert_eq!(
            render_args(&args, &json!({})),
            json!({ "folder": "INBOX", "limit": 20, "tags": ["x"] })
        );
        assert!(check_args(&args, "args").is_ok());
        assert_eq!(
            check_args(&json!({ "a": "{{" }), "args").unwrap_err().at,
            "args.a"
        );
    }

    #[test]
    fn polling_bounds_never_go_below_cores_floor() {
        let bounds = |value: Value| intervals(value.as_object().unwrap());
        assert_eq!(bounds(json!({})), (900, 3600));
        assert_eq!(
            bounds(json!({ "min_interval_s": 5, "max_interval_s": 30 })),
            (60, 60)
        );
        assert_eq!(
            bounds(json!({ "min_interval_s": 120, "max_interval_s": 1800 })),
            (120, 1800)
        );
        assert_eq!(bounds(json!({ "min_interval_s": 7200 })), (7200, 7200));
    }

    #[test]
    fn kind_names_may_group_with_dots_but_never_take_cores() {
        assert!(is_valid_kind("booking"));
        assert!(is_valid_kind("order.open"));
        assert!(!is_valid_kind(".x"));
        assert!(!is_valid_kind("Not OK"));
        let entry = |kind: &str| json!({ "kind": kind, "label": { "en": "A", "de": "A" }, "item": { "id": "$.id", "title": "$.t" } });
        let mut notes = Vec::new();
        assert!(validate_kind(&entry("booking"), None, "signals[0]", &mut notes).is_ok());
        for reserved in ["event.added", "time.anything", "task"] {
            assert_eq!(
                validate_kind(&entry(reserved), None, "signals[0]", &mut notes)
                    .unwrap_err()
                    .code,
                codes::KIND_RESERVED,
                "{reserved}"
            );
        }
    }
}
