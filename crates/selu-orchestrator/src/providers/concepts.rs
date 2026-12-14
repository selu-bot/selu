//! Shared concepts — core knows concepts, not providers.
//!
//! A concept is a kind of thing the planner must reason about in time,
//! whoever supplied it. The list is closed and owned by core: adding one is a
//! deliberate core change, never something a provider can do.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use crate::services::digest::sha256_hex;

/// How core reads one field of a concept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Time,
    Flag,
}

#[derive(Debug)]
pub struct Concept {
    pub name: &'static str,
    /// Fields core understands, besides `id`, `title` and `people`.
    pub fields: &'static [(&'static str, FieldKind)],
    /// The field that carries a stable identity across providers, if any.
    pub identity_field: Option<&'static str>,
    /// The days around today the planner needs of this concept, when it is
    /// bound to time: what core asks a provider to keep it supplied with.
    pub window_days: Option<(i64, i64)>,
    /// Whether the engine can already work with this concept.
    pub available: bool,
}

const EVENT: Concept = Concept {
    name: "event",
    fields: &[
        ("starts_at", FieldKind::Time),
        ("ends_at", FieldKind::Time),
        ("all_day", FieldKind::Flag),
        ("location", FieldKind::Text),
        ("status", FieldKind::Text),
        ("uid", FieldKind::Text),
    ],
    identity_field: Some("uid"),
    window_days: Some((-1, 14)),
    available: true,
};

/// The closed list. Concepts other than `event` are known — a declaration
/// naming them is well-formed — but the engine does not handle them yet.
const CONCEPTS: &[Concept] = &[
    EVENT,
    Concept {
        name: "task",
        fields: &[],
        identity_field: None,
        window_days: None,
        available: false,
    },
    Concept {
        name: "person",
        fields: &[],
        identity_field: None,
        window_days: None,
        available: false,
    },
    Concept {
        name: "thing",
        fields: &[],
        identity_field: None,
        window_days: None,
        available: false,
    },
    Concept {
        name: "place",
        fields: &[],
        identity_field: None,
        window_days: None,
        available: false,
    },
    Concept {
        name: "media",
        fields: &[],
        identity_field: None,
        window_days: None,
        available: false,
    },
];

pub fn find(name: &str) -> Option<&'static Concept> {
    CONCEPTS.iter().find(|concept| concept.name == name)
}

impl Concept {
    pub fn field(&self, name: &str) -> Option<FieldKind> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, kind)| *kind)
    }

    /// Signal kind for a change to an item of this concept. These kinds
    /// belong to the concept, not to the provider that reported the item.
    pub fn signal_kind(&self, change: Change) -> String {
        format!("{}.{}", self.name, change.as_str())
    }
}

/// Kind prefixes core owns. A provider cannot declare or post a kind that
/// starts with one of them.
#[allow(dead_code)] // used by the inbound door (M1-S6)
pub const CORE_KIND_PREFIXES: &[&str] = &[
    "event.", "task.", "thing.", "person.", "media.", "place.", "focus.", "device.", "time.",
    "loop.", "share.",
];

#[allow(dead_code)] // used by the inbound door (M1-S6)
pub fn is_core_kind(kind: &str) -> bool {
    CORE_KIND_PREFIXES
        .iter()
        .any(|prefix| kind.starts_with(prefix))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Changed,
    Removed,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Removed => "removed",
        }
    }
}

/// Read a time a provider sent. Offsets are honoured; a time without one is
/// local to the user, and a bare date is the start of that day for them.
pub fn parse_time(value: &Value, tz: Tz) -> Option<DateTime<Utc>> {
    if let Some(seconds) = value.as_i64() {
        return Utc.timestamp_opt(seconds, 0).single();
    }
    let text = value.as_str()?.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return local_to_utc(naive, tz);
        }
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    local_to_utc(date.and_hms_opt(0, 0, 0)?, tz)
}

fn local_to_utc(naive: NaiveDateTime, tz: Tz) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&naive)
        .earliest()
        .map(|local| local.with_timezone(&Utc))
}

pub fn parse_flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number.as_i64().map(|number| number != 0),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn normalise_words(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Concept-level fingerprint so the same thing from two providers is seen as
/// one: the declared identity when there is one, else the normalised title
/// and start.
pub fn match_key(
    concept: &Concept,
    identity: Option<&str>,
    title: &str,
    starts_at: Option<&str>,
) -> String {
    match identity
        .map(str::trim)
        .filter(|identity| !identity.is_empty())
    {
        Some(identity) => format!("{}:id:{}", concept.name, identity),
        None => format!(
            "{}:{}",
            concept.name,
            &sha256_hex(
                format!(
                    "{}|{}",
                    normalise_words(title),
                    starts_at.unwrap_or_default()
                )
                .as_bytes()
            )[..24]
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn times_honour_offsets_and_fall_back_to_the_users_zone() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let with_offset = parse_time(&json!("2026-12-15T09:00:00+01:00"), berlin).unwrap();
        let utc = parse_time(&json!("2026-12-15T08:00:00Z"), berlin).unwrap();
        let floating = parse_time(&json!("2026-12-15T09:00:00"), berlin).unwrap();
        let day = parse_time(&json!("2026-12-15"), berlin).unwrap();
        assert_eq!(with_offset, utc);
        assert_eq!(floating, utc);
        assert_eq!(day.to_rfc3339(), "2026-12-14T23:00:00+00:00");
        assert!(parse_time(&json!("next tuesday"), berlin).is_none());
    }

    #[test]
    fn match_key_prefers_identity_and_ignores_title_spacing() {
        let event = find("event").unwrap();
        assert_eq!(
            match_key(event, Some("abc"), "Dentist", None),
            "event:id:abc"
        );
        let first = match_key(
            event,
            None,
            "Dentist  appointment",
            Some("2026-12-15T08:00:00.000Z"),
        );
        let second = match_key(
            event,
            None,
            "dentist appointment",
            Some("2026-12-15T08:00:00.000Z"),
        );
        let moved = match_key(
            event,
            None,
            "dentist appointment",
            Some("2026-12-16T08:00:00.000Z"),
        );
        assert_eq!(first, second);
        assert_ne!(first, moved);
    }

    #[test]
    fn core_kinds_are_reserved_and_the_concept_list_is_closed() {
        assert!(is_core_kind("event.added"));
        assert!(is_core_kind("time.event_lead"));
        assert!(!is_core_kind("appliance.finished"));
        assert!(find("event").unwrap().available);
        assert!(!find("task").unwrap().available);
        assert!(find("booking").is_none());
        assert_eq!(
            find("event").unwrap().signal_kind(Change::Changed),
            "event.changed"
        );
    }
}
