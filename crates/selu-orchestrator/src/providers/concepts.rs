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
    /// Structured data passed through as the provider sent it, clipped in
    /// size. What it means is up to whoever stores the concept.
    Json,
}

/// Where the items of a concept are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// One row per item in the context store.
    Context,
    /// The items are people: each becomes, or joins, a row in `people`.
    People,
}

/// Which changes to an item a concept announces, as the last part of the
/// signal kind (`<concept>.<this>`). `None`: that change is not announced.
#[derive(Debug, Clone, Copy)]
pub struct Announces {
    pub added: Option<&'static str>,
    pub changed: Option<&'static str>,
    pub removed: Option<&'static str>,
    /// A flag field whose turning true is announced under a name of its own,
    /// in place of `changed`. An item first seen with the flag already set is
    /// not announced: nothing was witnessed.
    pub flag_turned: Option<(&'static str, &'static str)>,
}

impl Announces {
    const NOTHING: Announces = Announces {
        added: None,
        changed: None,
        removed: None,
        flag_turned: None,
    };
}

#[derive(Debug)]
pub struct Concept {
    pub name: &'static str,
    /// Fields core understands, besides `id`, `title` and `people`.
    pub fields: &'static [(&'static str, FieldKind)],
    /// Another name a declaration may use for `title`, where the concept's
    /// one line is not usually called a title.
    pub title_alias: Option<&'static str>,
    /// The field that carries a stable identity across providers, if any.
    pub identity_field: Option<&'static str>,
    /// The field that places an item in time, if the concept is bound to
    /// time. It is what the store indexes and what `match_key` falls back to.
    pub time_field: Option<&'static str>,
    pub store: Store,
    /// What can be done with the concept. Who serves a verb is declared by
    /// providers, never coded here.
    pub verbs: &'static [&'static str],
    pub announces: Announces,
    /// How much the concept's own signals matter by default (`low`, …).
    pub signal_importance: Option<&'static str>,
    /// Nothing is announced while a source that had nothing fills up: a
    /// thousand items appearing at once are not a thousand things that happened.
    pub quiet_first_fill: bool,
    /// The days around today the planner needs of this concept, when it is
    /// bound to time: what core asks a provider to keep it supplied with.
    pub window_days: Option<(i64, i64)>,
    /// Whether providers can fill this concept through a context feed.
    pub available: bool,
}

/// The closed list.
const CONCEPTS: &[Concept] = &[
    Concept {
        name: "event",
        fields: &[
            ("starts_at", FieldKind::Time),
            ("ends_at", FieldKind::Time),
            ("all_day", FieldKind::Flag),
            ("location", FieldKind::Text),
            ("status", FieldKind::Text),
            ("uid", FieldKind::Text),
        ],
        title_alias: None,
        identity_field: Some("uid"),
        time_field: Some("starts_at"),
        store: Store::Context,
        verbs: &["find", "create", "update", "delete"],
        announces: Announces {
            added: Some("added"),
            changed: Some("changed"),
            removed: Some("removed"),
            flag_turned: None,
        },
        signal_importance: None,
        quiet_first_fill: false,
        window_days: Some((-1, 14)),
        available: true,
    },
    Concept {
        name: "task",
        fields: &[
            ("due_at", FieldKind::Time),
            ("done", FieldKind::Flag),
            ("list", FieldKind::Text),
        ],
        title_alias: None,
        identity_field: None,
        time_field: Some("due_at"),
        store: Store::Context,
        verbs: &["find", "create", "complete", "update", "delete"],
        // Other edits and removals of a task are nobody's news.
        announces: Announces {
            added: Some("added"),
            changed: None,
            removed: None,
            flag_turned: Some(("done", "completed")),
        },
        signal_importance: None,
        quiet_first_fill: false,
        window_days: None,
        available: true,
    },
    Concept {
        name: "person",
        fields: &[
            ("nickname", FieldKind::Text),
            ("relation", FieldKind::Text),
            ("birthday", FieldKind::Text),
            ("relations", FieldKind::Json),
            ("dates", FieldKind::Json),
            ("identifiers", FieldKind::Json),
        ],
        title_alias: Some("name"),
        identity_field: None,
        time_field: None,
        store: Store::People,
        verbs: &["find", "contact_details"],
        announces: Announces {
            added: Some("added"),
            changed: Some("changed"),
            removed: None,
            flag_turned: None,
        },
        signal_importance: Some("low"),
        quiet_first_fill: true,
        window_days: None,
        available: true,
    },
    Concept {
        name: "thing",
        fields: &[
            ("room", FieldKind::Text),
            ("class", FieldKind::Text),
            ("state", FieldKind::Json),
            ("secures", FieldKind::Flag),
        ],
        title_alias: Some("name"),
        identity_field: None,
        time_field: None,
        store: Store::Context,
        verbs: &["list", "set", "run_scene"],
        announces: Announces {
            added: None,
            changed: Some("changed"),
            removed: None,
            flag_turned: None,
        },
        signal_importance: None,
        quiet_first_fill: false,
        window_days: None,
        available: true,
    },
    // Known, but not a feed: where the user is arrives as a plain block.
    Concept {
        name: "place",
        fields: &[("label", FieldKind::Text), ("since", FieldKind::Time)],
        title_alias: Some("label"),
        identity_field: None,
        time_field: None,
        store: Store::Context,
        verbs: &[],
        announces: Announces::NOTHING,
        signal_importance: None,
        quiet_first_fill: false,
        window_days: None,
        available: false,
    },
    Concept {
        name: "media",
        fields: &[("artist", FieldKind::Text), ("state", FieldKind::Text)],
        title_alias: None,
        identity_field: None,
        time_field: None,
        store: Store::Context,
        verbs: &["play", "pause", "queue", "now_playing"],
        // Something starting to play is a change like any other.
        announces: Announces {
            added: Some("changed"),
            changed: Some("changed"),
            removed: None,
            flag_turned: None,
        },
        signal_importance: Some("low"),
        quiet_first_fill: false,
        window_days: None,
        available: true,
    },
];

pub fn find(name: &str) -> Option<&'static Concept> {
    CONCEPTS.iter().find(|concept| concept.name == name)
}

/// Every concept, for whoever needs the whole list.
pub fn all() -> &'static [Concept] {
    CONCEPTS
}

impl Concept {
    pub fn field(&self, name: &str) -> Option<FieldKind> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, kind)| *kind)
    }

    pub fn has_verb(&self, verb: &str) -> bool {
        self.verbs.contains(&verb)
    }

    /// How old what is stored of this concept may be before a provider on
    /// the server is asked again when somebody reads it. What changes by
    /// the minute is asked for sooner than what is planned in days.
    pub fn fresh_for_s(&self) -> i64 {
        if self.time_field.is_some() { 900 } else { 60 }
    }

    /// The signal kind for a change to an item of this concept, or `None`
    /// when the concept does not announce it. `previous` is the item as it
    /// was stored before (for a change), `item` as it is now. These kinds
    /// belong to the concept, not to the provider that reported the item.
    pub fn signal_kind(
        &self,
        change: Change,
        previous: Option<&Value>,
        item: &Value,
    ) -> Option<String> {
        let flag = |value: Option<&Value>, field: &str| {
            value
                .and_then(|value| value.get(field))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let part = match (change, self.announces.flag_turned) {
            (Change::Added, Some((field, _))) if flag(Some(item), field) => None,
            (Change::Changed, Some((field, turned)))
                if flag(Some(item), field) && !flag(previous, field) =>
            {
                Some(turned)
            }
            (Change::Added, _) => self.announces.added,
            (Change::Changed, _) => self.announces.changed,
            (Change::Removed, _) => self.announces.removed,
        }?;
        Some(format!("{}.{}", self.name, part))
    }
}

/// Kind prefixes core owns. A provider cannot declare or post a kind that
/// starts with one of them.
pub const CORE_KIND_PREFIXES: &[&str] = &[
    "event.", "task.", "thing.", "person.", "media.", "place.", "focus.", "device.", "time.",
    "loop.", "share.",
];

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
/// and the concept's time (an event's start, a task's due time).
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
        assert!(find("task").unwrap().available);
        assert!(!find("place").unwrap().available);
        assert!(find("booking").is_none());
        let names: Vec<_> = all().iter().map(|concept| concept.name).collect();
        assert_eq!(
            names,
            vec!["event", "task", "person", "thing", "place", "media"]
        );
        // Every signal a concept can raise carries a prefix core owns.
        for concept in all() {
            assert!(is_core_kind(&format!("{}.x", concept.name)));
        }
    }

    #[test]
    fn each_concept_announces_its_own_changes_and_no_others() {
        let kind = |concept: &str, change: Change, previous: Option<Value>, item: Value| {
            find(concept)
                .unwrap()
                .signal_kind(change, previous.as_ref(), &item)
        };
        let plain = json!({ "title": "x" });
        assert_eq!(
            kind("event", Change::Added, None, plain.clone()).as_deref(),
            Some("event.added")
        );
        assert_eq!(
            kind("event", Change::Changed, Some(plain.clone()), plain.clone()).as_deref(),
            Some("event.changed")
        );
        assert_eq!(
            kind("event", Change::Removed, None, plain.clone()).as_deref(),
            Some("event.removed")
        );

        // A task: new, and done — nothing for other edits or its removal.
        let open = json!({ "title": "Call the roofer", "done": false });
        let done = json!({ "title": "Call the roofer", "done": true });
        assert_eq!(
            kind("task", Change::Added, None, open.clone()).as_deref(),
            Some("task.added")
        );
        assert_eq!(
            kind("task", Change::Changed, Some(open.clone()), done.clone()).as_deref(),
            Some("task.completed")
        );
        assert_eq!(
            kind("task", Change::Changed, Some(open.clone()), open.clone()),
            None
        );
        assert_eq!(
            kind("task", Change::Changed, Some(done.clone()), done.clone()),
            None
        );
        assert_eq!(kind("task", Change::Removed, None, open.clone()), None);
        // First seen when it was already done: nothing was witnessed.
        assert_eq!(kind("task", Change::Added, None, done), None);

        assert_eq!(
            kind("person", Change::Added, None, plain.clone()).as_deref(),
            Some("person.added")
        );
        assert_eq!(kind("person", Change::Removed, None, plain.clone()), None);
        assert_eq!(kind("thing", Change::Added, None, plain.clone()), None);
        assert_eq!(
            kind("thing", Change::Changed, Some(plain.clone()), plain.clone()).as_deref(),
            Some("thing.changed")
        );
        assert_eq!(
            kind("media", Change::Added, None, plain.clone()).as_deref(),
            Some("media.changed")
        );
        assert_eq!(find("media").unwrap().signal_importance, Some("low"));
        assert_eq!(find("person").unwrap().signal_importance, Some("low"));
        assert_eq!(find("event").unwrap().signal_importance, None);
    }

    #[test]
    fn verbs_time_and_storage_are_part_of_the_concept() {
        let verbs = |name: &str| find(name).unwrap().verbs.to_vec();
        assert_eq!(verbs("event"), vec!["find", "create", "update", "delete"]);
        assert_eq!(
            verbs("task"),
            vec!["find", "create", "complete", "update", "delete"]
        );
        assert_eq!(verbs("person"), vec!["find", "contact_details"]);
        assert_eq!(verbs("thing"), vec!["list", "set", "run_scene"]);
        assert_eq!(
            verbs("media"),
            vec!["play", "pause", "queue", "now_playing"]
        );
        assert!(verbs("place").is_empty());
        assert_eq!(find("event").unwrap().time_field, Some("starts_at"));
        assert_eq!(find("task").unwrap().time_field, Some("due_at"));
        assert_eq!(find("person").unwrap().store, Store::People);
        assert_eq!(find("task").unwrap().store, Store::Context);
        assert_eq!(
            find("person").unwrap().field("dates"),
            Some(FieldKind::Json)
        );

        // A task is the same task when title and due time agree.
        let task = find("task").unwrap();
        assert_eq!(
            match_key(
                task,
                None,
                "Call  the roofer",
                Some("2026-12-18T09:00:00.000Z")
            ),
            match_key(
                task,
                None,
                "call the roofer",
                Some("2026-12-18T09:00:00.000Z")
            )
        );
    }
}
