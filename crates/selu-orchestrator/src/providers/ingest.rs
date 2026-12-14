//! The one path from declared items to the context store and to signals.
//!
//! `ingest_context` takes a declared context feed and a batch of items and
//! does not know who sent them: the phone's calendar, a skill's feed and a
//! made-up provider in a test all go through the same code. `write_signal`
//! takes one envelope from anything that reports that something happened.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::providers::concepts::{self, Change, FieldKind};
use crate::providers::contract::CompiledFeed;
use crate::providers::paths::scalar_text;
use crate::providers::registry::Source;
use crate::services::digest::sha256_hex;
use crate::services::timestamps::to_rfc3339_utc;

/// At most this many items are taken from one batch; the rest wait.
pub const MAX_ITEMS_PER_BATCH: usize = 200;
const MAX_TITLE_CHARS: usize = 200;
const MAX_ID_CHARS: usize = 255;

/// One item, read through a feed's declared paths into its concept's fields.
#[derive(Debug, Clone, PartialEq)]
pub struct MappedItem {
    pub external_id: String,
    pub title: String,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub match_key: String,
    pub content_hash: String,
    /// The concept's fields, normalised. This is what the hash covers.
    pub data: Value,
}

fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Read one item. `None` when it lacks the declared id or title.
pub fn map_item(feed: &CompiledFeed, item: &Value, tz: Tz) -> Option<MappedItem> {
    let external_id = clip(&feed.item_id.text(item)?, MAX_ID_CHARS);
    let title = clip(&feed.title.text(item)?, MAX_TITLE_CHARS);

    let mut data = BTreeMap::new();
    data.insert("title".to_string(), Value::String(title.clone()));
    for (field, kind, spec) in &feed.fields {
        let Some(raw) = spec.value(item) else {
            continue;
        };
        let value = match kind {
            FieldKind::Time => {
                concepts::parse_time(&raw, tz).map(|time| json!(to_rfc3339_utc(time)))
            }
            FieldKind::Flag => concepts::parse_flag(&raw).map(Value::Bool),
            FieldKind::Text => scalar_text(&raw)
                .filter(|text| !text.is_empty())
                .map(|text| Value::String(clip(&text, 500))),
        };
        if let Some(value) = value {
            data.insert(field.clone(), value);
        }
    }

    let mut people = Vec::new();
    for person in &feed.people {
        for found in person.path.all(item) {
            let Some(value) = scalar_text(found).filter(|value| !value.is_empty()) else {
                continue;
            };
            let mut entry = serde_json::Map::new();
            entry.insert("type".into(), json!(person.kind));
            entry.insert("value".into(), json!(clip(&value, 200)));
            if let Some(name) = person
                .name
                .as_ref()
                .and_then(|path| path.first(item))
                .and_then(scalar_text)
            {
                entry.insert("name".into(), json!(clip(&name, 200)));
            }
            if let Some(role) = &person.role {
                entry.insert("role".into(), json!(role));
            }
            people.push(Value::Object(entry));
        }
    }
    if !people.is_empty() {
        data.insert("people".to_string(), Value::Array(people));
    }

    let text_of = |field: &str| data.get(field).and_then(Value::as_str).map(str::to_string);
    let starts_at = text_of("starts_at");
    let ends_at = text_of("ends_at");
    let identity = feed
        .concept
        .identity_field
        .and_then(|field| data.get(field))
        .and_then(Value::as_str);
    let match_key = concepts::match_key(feed.concept, identity, &title, starts_at.as_deref());
    let data = Value::Object(data.into_iter().collect());
    let content_hash = sha256_hex(data.to_string().as_bytes());

    Some(MappedItem {
        external_id,
        title,
        starts_at,
        ends_at,
        match_key,
        content_hash,
        data,
    })
}

/// A batch of items for one context feed, as some transport delivered them.
#[derive(Debug, Clone)]
pub struct ContextBatch<'a> {
    pub items: &'a [Value],
    /// Ids the provider says are gone.
    pub removed_ids: &'a [String],
    /// The batch is everything the provider has (inside `window`, if given):
    /// whatever is stored and missing from it is gone.
    pub full: bool,
    pub window: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub device_id: Option<&'a str>,
    pub observed_at: DateTime<Utc>,
    /// The user's time zone, for times a provider sent without an offset.
    pub tz: Tz,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IngestReport {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub unchanged: usize,
    /// Items without the declared id or title.
    pub skipped: usize,
    /// More items arrived than one batch takes.
    pub truncated: bool,
    pub signal_ids: Vec<String>,
}

/// The envelope every signal has, whatever its origin.
#[derive(Debug, Clone)]
pub struct SignalEnvelope {
    pub kind: String,
    /// Same thing twice = same key.
    pub dedup_key: String,
    pub title: String,
    pub people: Value,
    pub refs: Value,
    pub topic: Option<String>,
    pub hint_importance: Option<String>,
    pub hint_urgency: Option<String>,
    /// The item as the provider gave it. Untrusted text.
    pub payload: Value,
    pub occurred_at: DateTime<Utc>,
    /// After this moment the signal is not worth looking at any more.
    pub expires_at: Option<String>,
}

/// Where a signal belongs: the user, and the source and provider it came
/// from. Core's own signals (time, results) have no source.
#[derive(Debug, Clone, Copy)]
pub struct SignalTarget<'a> {
    pub user_id: &'a str,
    pub source_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub sensitivity: &'a str,
}

impl Source {
    fn target(&self) -> SignalTarget<'_> {
        SignalTarget {
            user_id: &self.user_id,
            source_id: Some(&self.id),
            provider_id: &self.provider_id,
            sensitivity: &self.sensitivity,
        }
    }
}

async fn insert_signal(
    tx: &mut Transaction<'_, Sqlite>,
    target: SignalTarget<'_>,
    envelope: &SignalEnvelope,
) -> Result<Option<String>> {
    let id = Uuid::new_v4().to_string();
    let result = sqlx::query(
        "INSERT INTO signals (id, user_id, source_id, provider_id, kind, dedup_key, title, people_json, refs_json,
                              topic_text, hint_importance, hint_urgency, sensitivity, payload_json, occurred_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(user_id, dedup_key) DO NOTHING",
    )
    .bind(&id)
    .bind(target.user_id)
    .bind(target.source_id)
    .bind(target.provider_id)
    .bind(&envelope.kind)
    .bind(&envelope.dedup_key)
    .bind(clip(&envelope.title, MAX_TITLE_CHARS))
    .bind(envelope.people.to_string())
    .bind(envelope.refs.to_string())
    .bind(&envelope.topic)
    .bind(&envelope.hint_importance)
    .bind(&envelope.hint_urgency)
    .bind(target.sensitivity)
    .bind(envelope.payload.to_string())
    .bind(to_rfc3339_utc(envelope.occurred_at))
    .bind(&envelope.expires_at)
    .execute(&mut **tx)
    .await
    .context("insert signal")?;
    Ok((result.rows_affected() > 0).then_some(id))
}

/// Write one signal. Returns `None` when the same thing was already reported
/// (same `dedup_key`) or the source is not being watched.
#[allow(dead_code)] // used by the inbound door (M1-S6)
pub async fn write_signal(
    db: &SqlitePool,
    source: &Source,
    envelope: &SignalEnvelope,
) -> Result<Option<String>> {
    if !source.is_watched() {
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    let id = insert_signal(&mut tx, source.target(), envelope).await?;
    tx.commit().await?;
    Ok(id)
}

/// Write a signal core raises itself (a wake-up that came due, a result).
/// It has the same envelope and goes down the same path as any other.
pub async fn write_core_signal(
    db: &SqlitePool,
    user_id: &str,
    provider_id: &str,
    envelope: &SignalEnvelope,
) -> Result<Option<String>> {
    let mut tx = db.begin().await?;
    let id = insert_signal(
        &mut tx,
        SignalTarget {
            user_id,
            source_id: None,
            provider_id,
            sensitivity: "normal",
        },
        envelope,
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

struct Stored {
    content_hash: String,
    deleted: bool,
    title: String,
    starts_at: Option<String>,
    ends_at: Option<String>,
    data: Value,
}

fn change_signal(
    feed: &CompiledFeed,
    source: &Source,
    change: Change,
    external_id: &str,
    match_key: &str,
    title: &str,
    content_hash: &str,
    item: &Value,
    previous: Option<&Value>,
    until: Option<&str>,
    observed_at: DateTime<Utc>,
) -> SignalEnvelope {
    let mut payload = json!({
        "concept": feed.concept.name,
        "external_id": external_id,
        "match_key": match_key,
        "item": item,
    });
    if let Some(previous) = previous {
        payload["previous"] = previous.clone();
    }
    SignalEnvelope {
        kind: feed.concept.signal_kind(change),
        dedup_key: format!(
            "ctx:{}:{}:{}:{}",
            source.id,
            sha256_hex(external_id.as_bytes())[..16].to_string(),
            change.as_str(),
            &content_hash[..16.min(content_hash.len())]
        ),
        title: title.to_string(),
        people: json!([]),
        refs: json!([]),
        topic: None,
        hint_importance: None,
        hint_urgency: None,
        payload,
        occurred_at: observed_at,
        expires_at: until.map(str::to_string),
    }
}

/// Take a batch for one context feed: upsert the concept store, mark what is
/// gone, and write the concept's own signals for real changes.
pub async fn ingest_context(
    db: &SqlitePool,
    source: &Source,
    feed: &CompiledFeed,
    batch: &ContextBatch<'_>,
) -> Result<IngestReport> {
    let mut report = IngestReport::default();
    if !source.is_watched() {
        return Ok(report);
    }
    let concept = feed.concept.name;
    let observed_at = to_rfc3339_utc(batch.observed_at);
    report.truncated = batch.items.len() > MAX_ITEMS_PER_BATCH;

    let mut tx = db.begin().await?;
    let rows = sqlx::query(
        "SELECT external_id, content_hash, deleted, title, starts_at, ends_at, data_json
         FROM context_items WHERE user_id = ? AND source_id = ? AND concept = ?",
    )
    .bind(&source.user_id)
    .bind(&source.id)
    .bind(concept)
    .fetch_all(&mut *tx)
    .await?;
    let mut stored: HashMap<String, Stored> = HashMap::new();
    for row in rows {
        stored.insert(
            row.try_get("external_id")?,
            Stored {
                content_hash: row.try_get("content_hash")?,
                deleted: row.try_get::<i64, _>("deleted")? != 0,
                title: row.try_get("title")?,
                starts_at: row.try_get("starts_at")?,
                ends_at: row.try_get("ends_at")?,
                data: serde_json::from_str(&row.try_get::<String, _>("data_json")?)
                    .unwrap_or(Value::Null),
            },
        );
    }

    let mut seen = HashSet::new();
    for item in batch.items.iter().take(MAX_ITEMS_PER_BATCH) {
        let Some(mapped) = map_item(feed, item, batch.tz) else {
            report.skipped += 1;
            continue;
        };
        if !seen.insert(mapped.external_id.clone()) {
            continue;
        }
        let known = stored.get(&mapped.external_id);
        let change = match known {
            Some(known) if !known.deleted && known.content_hash == mapped.content_hash => None,
            Some(known) if !known.deleted => Some(Change::Changed),
            _ => Some(Change::Added),
        };
        sqlx::query(
            "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, device_id,
                                        data_json, starts_at, ends_at, content_hash, observed_at, deleted)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)
             ON CONFLICT(user_id, source_id, concept, external_id) DO UPDATE SET
                match_key = excluded.match_key, title = excluded.title, device_id = excluded.device_id,
                data_json = excluded.data_json, starts_at = excluded.starts_at, ends_at = excluded.ends_at,
                content_hash = excluded.content_hash, observed_at = excluded.observed_at, deleted = 0",
        )
        .bind(&source.user_id)
        .bind(&source.id)
        .bind(concept)
        .bind(&mapped.external_id)
        .bind(&mapped.match_key)
        .bind(&mapped.title)
        .bind(batch.device_id)
        .bind(mapped.data.to_string())
        .bind(&mapped.starts_at)
        .bind(&mapped.ends_at)
        .bind(&mapped.content_hash)
        .bind(&observed_at)
        .execute(&mut *tx)
        .await
        .context("upsert context item")?;

        let Some(change) = change else {
            report.unchanged += 1;
            continue;
        };
        match change {
            Change::Added => report.added += 1,
            _ => report.changed += 1,
        }
        let previous = known
            .filter(|_| change == Change::Changed)
            .map(|known| &known.data);
        let envelope = change_signal(
            feed,
            source,
            change,
            &mapped.external_id,
            &mapped.match_key,
            &mapped.title,
            &mapped.content_hash,
            &mapped.data,
            previous,
            mapped.ends_at.as_deref().or(mapped.starts_at.as_deref()),
            batch.observed_at,
        );
        if let Some(id) = insert_signal(&mut tx, source.target(), &envelope).await? {
            report.signal_ids.push(id);
        }
    }

    // What is gone: named by the provider, or — for a complete batch — stored
    // and no longer in it. A truncated batch proves nothing about absence.
    let mut gone: Vec<String> = batch
        .removed_ids
        .iter()
        .filter(|id| !seen.contains(*id))
        .cloned()
        .collect();
    if batch.full && !report.truncated {
        let (from, until) = match batch.window {
            Some((from, until)) => (Some(to_rfc3339_utc(from)), Some(to_rfc3339_utc(until))),
            None => (None, None),
        };
        for (external_id, known) in &stored {
            if known.deleted || seen.contains(external_id) || gone.contains(external_id) {
                continue;
            }
            let inside_window = match (&from, &until, &known.starts_at) {
                (Some(from), Some(until), Some(starts_at)) => {
                    starts_at.as_str() >= from.as_str() && starts_at.as_str() < until.as_str()
                }
                // An item without a time cannot be placed in a window.
                (Some(_), Some(_), None) => false,
                _ => true,
            };
            if inside_window {
                gone.push(external_id.clone());
            }
        }
    }
    for external_id in gone {
        let Some(known) = stored.get(&external_id).filter(|known| !known.deleted) else {
            continue;
        };
        sqlx::query(
            "UPDATE context_items SET deleted = 1, observed_at = ?
             WHERE user_id = ? AND source_id = ? AND concept = ? AND external_id = ?",
        )
        .bind(&observed_at)
        .bind(&source.user_id)
        .bind(&source.id)
        .bind(concept)
        .bind(&external_id)
        .execute(&mut *tx)
        .await?;
        report.removed += 1;
        let match_key = concepts::match_key(
            feed.concept,
            feed.concept
                .identity_field
                .and_then(|field| known.data.get(field))
                .and_then(Value::as_str),
            &known.title,
            known.starts_at.as_deref(),
        );
        let envelope = change_signal(
            feed,
            source,
            Change::Removed,
            &external_id,
            &match_key,
            &known.title,
            &known.content_hash,
            &known.data,
            None,
            known.ends_at.as_deref().or(known.starts_at.as_deref()),
            batch.observed_at,
        );
        if let Some(id) = insert_signal(&mut tx, source.target(), &envelope).await? {
            report.signal_ids.push(id);
        }
    }

    sqlx::query("UPDATE sources SET last_ok_at = ?, last_error = NULL WHERE id = ?")
        .bind(&observed_at)
        .bind(&source.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(report)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::providers::contract::tests::{made_up_descriptor, phone_descriptor};
    use crate::providers::contract::{Origin, validate};
    use crate::providers::registry;
    use chrono::TimeZone;

    fn compiled(descriptor: &Value) -> CompiledFeed {
        validate(Origin::Device, descriptor)
            .declaration
            .unwrap()
            .context[0]
            .compile()
            .unwrap()
    }

    fn observed() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 14, 8, 0, 0).unwrap()
    }

    fn batch<'a>(items: &'a [Value], removed: &'a [String], full: bool) -> ContextBatch<'a> {
        ContextBatch {
            items,
            removed_ids: removed,
            full,
            window: None,
            device_id: None,
            observed_at: observed(),
            tz: chrono_tz::UTC,
        }
    }

    pub(crate) async fn seeded_source(db: &SqlitePool, descriptor: &Value) -> Source {
        let user = fixtures::seed_user(db).await;
        let (provider_id, validated) = registry::store_declaration(db, Origin::Device, descriptor)
            .await
            .unwrap()
            .unwrap();
        let declaration = validated.declaration.unwrap();
        registry::ensure_declared_source(
            db,
            &user,
            &provider_id,
            &declaration.id,
            "sync",
            &declaration.label.en,
        )
        .await
        .unwrap()
    }

    /// What a run of the ingest left behind, without the provider-specific
    /// parts (source ids): kind, title, the concept's fields.
    async fn signal_shapes(db: &SqlitePool, source: &Source) -> Vec<(String, String, Value)> {
        let rows = sqlx::query(
            "SELECT kind, title, payload_json FROM signals WHERE source_id = ? ORDER BY kind, title",
        )
        .bind(&source.id)
        .fetch_all(db)
        .await
        .unwrap();
        rows.iter()
            .map(|row| {
                let payload: Value =
                    serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap();
                (
                    row.get::<String, _>("kind"),
                    row.get::<String, _>("title"),
                    payload["item"].clone(),
                )
            })
            .collect()
    }

    #[test]
    fn mapping_reads_the_declared_paths_into_concept_fields() {
        let feed = compiled(&phone_descriptor());
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let item = json!({
            "id": "ev-1", "calendar": "Work", "title": "  Dentist ", "start": "2026-12-15T09:00:00+01:00",
            "end": "2026-12-15T10:00:00+01:00", "all_day": false, "location": "Main St 4",
            "attendees": ["Anna", "Ben"], "status": "confirmed", "hash": "phone-side"
        });
        let mapped = map_item(&feed, &item, berlin).unwrap();
        assert_eq!(mapped.external_id, "ev-1");
        assert_eq!(mapped.title, "Dentist");
        assert_eq!(
            mapped.starts_at.as_deref(),
            Some("2026-12-15T08:00:00.000Z")
        );
        assert_eq!(mapped.ends_at.as_deref(), Some("2026-12-15T09:00:00.000Z"));
        assert_eq!(mapped.data["location"], "Main St 4");
        assert_eq!(mapped.data["all_day"], false);
        assert_eq!(mapped.data["people"][1]["value"], "Ben");
        assert_eq!(mapped.data["people"][0]["type"], "name");
        // Fields the map does not name never reach the store or the hash.
        assert!(mapped.data.get("calendar").is_none());
        assert!(mapped.data.get("hash").is_none());

        let mut renamed = item.clone();
        renamed["hash"] = json!("another");
        assert_eq!(
            map_item(&feed, &renamed, berlin).unwrap().content_hash,
            mapped.content_hash
        );
        let mut moved = item.clone();
        moved["start"] = json!("2026-12-15T09:30:00+01:00");
        let moved = map_item(&feed, &moved, berlin).unwrap();
        assert_ne!(moved.content_hash, mapped.content_hash);
        assert_ne!(moved.match_key, mapped.match_key);
    }

    #[test]
    fn items_without_the_declared_id_or_title_are_not_mapped() {
        let feed = compiled(&phone_descriptor());
        assert!(map_item(&feed, &json!({ "title": "No id" }), chrono_tz::UTC).is_none());
        assert!(map_item(&feed, &json!({ "id": "x", "title": "  " }), chrono_tz::UTC).is_none());
        assert!(map_item(&feed, &json!("not an object"), chrono_tz::UTC).is_none());
    }

    #[tokio::test]
    async fn the_diff_reports_added_changed_and_removed_exactly_once() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let feed = compiled(&phone_descriptor());
        let dentist = json!({ "id": "a", "title": "Dentist", "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T10:00:00Z" });
        let standup = json!({ "id": "b", "title": "Stand-up", "start": "2026-12-15T09:30:00Z", "end": "2026-12-15T09:45:00Z" });

        let items = [
            dentist.clone(),
            standup.clone(),
            json!({ "title": "no id" }),
        ];
        let first = ingest_context(&db, &source, &feed, &batch(&items, &[], true))
            .await
            .unwrap();
        assert_eq!(
            (first.added, first.changed, first.removed, first.skipped),
            (2, 0, 0, 1)
        );
        assert_eq!(first.signal_ids.len(), 2);

        // The same upload again changes nothing and reports nothing.
        let again = ingest_context(&db, &source, &feed, &batch(&items, &[], true))
            .await
            .unwrap();
        assert_eq!((again.added, again.changed, again.unchanged), (0, 0, 2));
        assert!(again.signal_ids.is_empty());

        // One event moves, the other is named as deleted.
        let mut moved = dentist.clone();
        moved["start"] = json!("2026-12-15T11:00:00Z");
        moved["end"] = json!("2026-12-15T12:00:00Z");
        let delta = [moved];
        let removed = ["b".to_string()];
        let third = ingest_context(&db, &source, &feed, &batch(&delta, &removed, false))
            .await
            .unwrap();
        assert_eq!((third.added, third.changed, third.removed), (0, 1, 1));

        let kinds: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM signals WHERE source_id = ? ORDER BY received_at, kind",
        )
        .bind(&source.id)
        .fetch_all(&db)
        .await
        .unwrap();
        let mut sorted = kinds.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            vec![
                "event.added",
                "event.added",
                "event.changed",
                "event.removed"
            ]
        );

        let changed: String = sqlx::query_scalar(
            "SELECT payload_json FROM signals WHERE source_id = ? AND kind = 'event.changed'",
        )
        .bind(&source.id)
        .fetch_one(&db)
        .await
        .unwrap();
        let changed: Value = serde_json::from_str(&changed).unwrap();
        assert_eq!(changed["previous"]["starts_at"], "2026-12-15T09:00:00.000Z");
        assert_eq!(changed["item"]["starts_at"], "2026-12-15T11:00:00.000Z");

        let (live, deleted): (i64, i64) = sqlx::query_as(
            "SELECT SUM(deleted = 0), SUM(deleted = 1) FROM context_items WHERE source_id = ?",
        )
        .bind(&source.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!((live, deleted), (1, 1));

        // A deleted event that comes back is new again.
        let back = [standup];
        let fourth = ingest_context(&db, &source, &feed, &batch(&back, &[], false))
            .await
            .unwrap();
        assert_eq!(fourth.added, 1);
    }

    #[tokio::test]
    async fn a_full_batch_removes_only_what_lies_inside_its_window() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let feed = compiled(&phone_descriptor());
        let items = [
            json!({ "id": "old", "title": "Last week", "start": "2026-12-01T09:00:00Z", "end": "2026-12-01T10:00:00Z" }),
            json!({ "id": "soon", "title": "Tomorrow", "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T10:00:00Z" }),
        ];
        ingest_context(&db, &source, &feed, &batch(&items, &[], true))
            .await
            .unwrap();

        let mut windowed = batch(&[], &[], true);
        windowed.window = Some((
            Utc.with_ymd_and_hms(2026, 12, 13, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 28, 0, 0, 0).unwrap(),
        ));
        let report = ingest_context(&db, &source, &feed, &windowed)
            .await
            .unwrap();
        assert_eq!(report.removed, 1);
        let still_there: i64 = sqlx::query_scalar(
            "SELECT deleted FROM context_items WHERE source_id = ? AND external_id = 'old'",
        )
        .bind(&source.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(still_there, 0);
    }

    #[tokio::test]
    async fn a_source_the_user_stopped_stores_nothing() {
        let db = fixtures::test_db().await;
        let mut source = seeded_source(&db, &phone_descriptor()).await;
        source.stopped_by_user = true;
        let feed = compiled(&phone_descriptor());
        let items = [json!({ "id": "a", "title": "Dentist", "start": "2026-12-15T09:00:00Z" })];
        let report = ingest_context(&db, &source, &feed, &batch(&items, &[], true))
            .await
            .unwrap();
        assert_eq!(report, IngestReport::default());
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(stored, 0);
    }

    /// Acceptance 7: the ingest has no idea what a calendar is. A provider it
    /// has never heard of — another id, the concept `event`, entirely
    /// different field names — yields the same signals as the phone's
    /// calendar descriptor does for the same events.
    #[tokio::test]
    async fn a_made_up_descriptor_yields_the_same_signals_as_the_phones_calendar() {
        let db = fixtures::test_db().await;

        let phone = seeded_source(&db, &phone_descriptor()).await;
        let phone_feed = compiled(&phone_descriptor());
        let phone_items = [
            json!({ "id": "1", "title": "Dentist", "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T10:00:00Z",
                    "location": "Main St 4", "attendees": ["Anna"] }),
            json!({ "id": "2", "title": "Stand-up", "start": "2026-12-15T09:30:00Z", "end": "2026-12-15T09:45:00Z" }),
        ];
        ingest_context(&db, &phone, &phone_feed, &batch(&phone_items, &[], true))
            .await
            .unwrap();
        let mut phone_moved = phone_items[1].clone();
        phone_moved["start"] = json!("2026-12-15T10:30:00Z");
        phone_moved["end"] = json!("2026-12-15T10:45:00Z");
        ingest_context(
            &db,
            &phone,
            &phone_feed,
            &batch(&[phone_moved], &["1".to_string()], false),
        )
        .await
        .unwrap();

        let made_up = seeded_source(&db, &made_up_descriptor()).await;
        let made_up_feed = compiled(&made_up_descriptor());
        let made_up_items = [
            json!({ "ref": "1", "what": "Dentist", "window": { "from": "2026-12-15T09:00:00Z", "until": "2026-12-15T10:00:00Z" },
                    "harbour": "Main St 4", "crew": [ { "nick": "Anna" } ] }),
            json!({ "ref": "2", "what": "Stand-up", "window": { "from": "2026-12-15T09:30:00Z", "until": "2026-12-15T09:45:00Z" } }),
        ];
        ingest_context(
            &db,
            &made_up,
            &made_up_feed,
            &batch(&made_up_items, &[], true),
        )
        .await
        .unwrap();
        let mut made_up_moved = made_up_items[1].clone();
        made_up_moved["window"] =
            json!({ "from": "2026-12-15T10:30:00Z", "until": "2026-12-15T10:45:00Z" });
        ingest_context(
            &db,
            &made_up,
            &made_up_feed,
            &batch(&[made_up_moved], &["1".to_string()], false),
        )
        .await
        .unwrap();

        let from_phone = signal_shapes(&db, &phone).await;
        let from_made_up = signal_shapes(&db, &made_up).await;
        assert_eq!(from_phone.len(), 4);
        assert_eq!(from_phone, from_made_up);
        assert_eq!(made_up.provider_id, "device:tide-table");

        // The same events from two providers share their match keys.
        let keys = |source: &Source| {
            let db = db.clone();
            let id = source.id.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT match_key FROM context_items WHERE source_id = ? ORDER BY match_key",
                )
                .bind(id)
                .fetch_all(&db)
                .await
                .unwrap()
            }
        };
        assert_eq!(keys(&phone).await, keys(&made_up).await);
    }

    #[tokio::test]
    async fn the_same_signal_twice_is_written_once() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let envelope = SignalEnvelope {
            kind: "core:inbound.note".into(),
            dedup_key: "k-1".into(),
            title: "The washing machine has finished".into(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: None,
            hint_urgency: None,
            payload: json!({}),
            occurred_at: observed(),
            expires_at: None,
        };
        assert!(
            write_signal(&db, &source, &envelope)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            write_signal(&db, &source, &envelope)
                .await
                .unwrap()
                .is_none()
        );
    }
}
