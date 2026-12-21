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
use sqlx::{Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::providers::concepts::{self, Change, FieldKind, Store};
use crate::providers::contract::CompiledFeed;
use crate::providers::paths::scalar_text;
use crate::providers::people;
use crate::providers::registry::Source;
use crate::services::digest::sha256_hex;
use crate::services::timestamps::to_rfc3339_utc;

/// A guard against a broken sender, far above what any provider holds — not
/// a limit on how much a user may have. More than this in one batch is cut.
pub const MAX_ITEMS_PER_BATCH: usize = 20_000;
const MAX_TITLE_CHARS: usize = 200;
const MAX_ID_CHARS: usize = 255;
/// How much structured data one pass-through field may carry.
const MAX_JSON_FIELD_BYTES: usize = 4_000;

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

pub(crate) fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Structured data as the provider sent it, if it is small enough. A list
/// that is too long keeps its leading entries; anything else is left out.
fn clip_json(value: &Value) -> Option<Value> {
    if value.to_string().len() <= MAX_JSON_FIELD_BYTES {
        return Some(value.clone());
    }
    let entries = value.as_array()?;
    let mut kept = Vec::new();
    let mut size = 2;
    for entry in entries {
        size += entry.to_string().len() + 1;
        if size > MAX_JSON_FIELD_BYTES {
            break;
        }
        kept.push(entry.clone());
    }
    Some(Value::Array(kept))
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
            FieldKind::Json => clip_json(&raw),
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
    // The same people in another order are the same item: a phone lists the
    // attendees of an event in whatever order it reads them, and that alone
    // must not look like a change.
    people.sort_by_cached_key(|entry: &Value| entry.to_string());
    people.dedup();
    if !people.is_empty() {
        data.insert("people".to_string(), Value::Array(people));
    }

    let text_of = |field: &str| data.get(field).and_then(Value::as_str).map(str::to_string);
    // The concept's own time places the item: an event's start, a task's
    // due time.
    let starts_at = feed.concept.time_field.and_then(text_of);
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
    pub(crate) fn target(&self) -> SignalTarget<'_> {
        SignalTarget {
            user_id: &self.user_id,
            source_id: Some(&self.id),
            provider_id: &self.provider_id,
            sensitivity: &self.sensitivity,
        }
    }
}

pub(crate) async fn insert_signal(
    tx: &mut Transaction<'_, Sqlite>,
    target: SignalTarget<'_>,
    envelope: &SignalEnvelope,
) -> Result<Option<String>> {
    let id = Uuid::new_v4().to_string();
    // "Only a model on my own machine": everything that comes from something
    // watched is private then, whatever its source says. What core raises
    // itself (a moment that came due, something the user handed over) is not
    // from a source. Decided inside the one statement that writes: a read
    // first would make this transaction a reader that has to become a
    // writer, which fails when another signal is written in between.
    let from_a_source = target.source_id.is_some();
    let title = clip(&envelope.title, MAX_TITLE_CHARS);
    let people_json = envelope.people.to_string();
    let refs_json = envelope.refs.to_string();
    let payload_json = envelope.payload.to_string();
    let occurred_at = to_rfc3339_utc(envelope.occurred_at);
    let result = sqlx::query!(
        "INSERT INTO signals (id, user_id, source_id, provider_id, kind, dedup_key, title, people_json, refs_json,
                              topic_text, hint_importance, hint_urgency, sensitivity, payload_json, occurred_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                 CASE WHEN ?17 AND COALESCE((SELECT private_mode FROM selu_persona WHERE user_id = ?2), 0) <> 0
                      THEN 'private' ELSE ?13 END,
                 ?14, ?15, ?16)
         ON CONFLICT(user_id, dedup_key) DO NOTHING",
        id,
        target.user_id,
        target.source_id,
        target.provider_id,
        envelope.kind,
        envelope.dedup_key,
        title,
        people_json,
        refs_json,
        envelope.topic,
        envelope.hint_importance,
        envelope.hint_urgency,
        target.sensitivity,
        payload_json,
        occurred_at,
        envelope.expires_at,
        from_a_source
    )
    .execute(&mut **tx)
    .await
    .context("insert signal")?;
    Ok((result.rows_affected() > 0).then_some(id))
}

/// Write one signal. Returns `None` when the same thing was already reported
/// (same `dedup_key`) or the source is not being watched.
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

/// What a kind *declared* private is marked with: a wish, not a ban. Core
/// reads it with a model on the user's machine when there is one and with
/// the chosen AI service when there is not. Only the user's own choices —
/// "Only on my machine" on a watch, or for everything — are strict, and
/// those are `private`.
pub const PREFERS_LOCAL: &str = "prefers_local";

/// Why something that was there on the first look is not passed on.
pub const ALREADY_THERE: &str = "it was already there when watching began";

/// What happens to a declared signal the moment it is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled<'a> {
    /// It goes on to triage like anything new.
    No,
    /// It waits for the next briefing without any model being asked (a
    /// source that is very busy right now).
    Held(&'a str),
    /// It is only remembered as known: never judged, never in a briefing.
    Dropped(&'a str),
}

/// Write a signal a provider's declared kind reported. `prefers_local`
/// says the kind was declared private (see [`PREFERS_LOCAL`]); a source the
/// user marked "Only on my machine" stays strictly private either way.
pub async fn write_declared_signal(
    db: &SqlitePool,
    source: &Source,
    envelope: &SignalEnvelope,
    prefers_local: bool,
    settled: Settled<'_>,
) -> Result<Option<String>> {
    if !source.is_watched() {
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    let mut target = source.target();
    if prefers_local && target.sensitivity != "private" {
        target.sensitivity = PREFERS_LOCAL;
    }
    let id = insert_signal(&mut tx, target, envelope).await?;
    let outcome = match settled {
        Settled::No => None,
        Settled::Held(reason) => Some(("held", reason)),
        Settled::Dropped(reason) => Some(("dropped", reason)),
    };
    if let (Some(id), Some((status, reason))) = (&id, outcome) {
        sqlx::query!(
            "UPDATE signals SET status = ?, tier = 0, reason = ? WHERE id = ?",
            status,
            reason,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

/// What became of one item a watcher returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemOutcome {
    /// A new signal. `held_back`: its source is very busy right now, so it
    /// waits for the briefing instead of the cheap model.
    New { held_back: bool },
    /// The same thing was already reported.
    Known,
    /// The item lacks the declared id or title.
    Unreadable,
    /// It was there on the first look: remembered as known, not passed on.
    AlreadyThere,
}

/// Whether an item arrived while the Selu was watching, or was simply there
/// when it first looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// The first successful look of a watch: what it finds is the starting
    /// point, not news. Nobody is told about fifty old things at once.
    First,
    Later,
}

/// Take one item of a declared kind: read it into the envelope by the kind's
/// `item` block and write the signal. Whoever returned the item, this is the
/// only way it becomes a signal.
pub async fn ingest_item(
    db: &SqlitePool,
    source: &Source,
    kind: &crate::providers::envelope::CompiledKind,
    item: &Value,
    tz: Tz,
    now: DateTime<Utc>,
    look: Look,
) -> Result<ItemOutcome> {
    let Some(mut envelope) = kind.read(&source.provider_id, &source.id, item, tz, now) else {
        return Ok(ItemOutcome::Unreadable);
    };
    // A kind that declares a debounce may report the same item again — but
    // only once per window, however often it flaps inside it.
    if kind.declared.coalesce_s > 0 {
        let window = now.timestamp() / kind.declared.coalesce_s;
        envelope.dedup_key = format!("{}:{window}", envelope.dedup_key);
    }
    // Known already: nothing to resolve, nothing to write.
    let known = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM signals WHERE user_id = ? AND dedup_key = ?",
        source.user_id,
        envelope.dedup_key
    )
    .fetch_one(db)
    .await?;
    if known > 0 {
        return Ok(ItemOutcome::Known);
    }
    envelope.people = crate::providers::people::named::resolve(
        db,
        &source.user_id,
        &source.provider_id,
        &envelope.people,
    )
    .await?;
    let prefers_local = kind.declared.sensitivity == "private";
    if look == Look::First {
        let written = write_declared_signal(
            db,
            source,
            &envelope,
            prefers_local,
            Settled::Dropped(ALREADY_THERE),
        )
        .await?;
        return Ok(match written {
            Some(_) => ItemOutcome::AlreadyThere,
            None => ItemOutcome::Known,
        });
    }
    let very_busy = crate::providers::watch::is_very_busy(db, &source.id, now).await?;
    let held_back = very_busy && !kind.declared.may_interrupt;
    let settled = if held_back {
        Settled::Held("a lot is coming in from there right now")
    } else {
        Settled::No
    };
    let written = write_declared_signal(db, source, &envelope, prefers_local, settled).await?;
    Ok(match written {
        Some(_) => ItemOutcome::New { held_back },
        None => ItemOutcome::Known,
    })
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

/// Forget what one device shared: its context items are deleted (not marked
/// gone — nothing is announced), so are the links to people it shared and
/// the people only it brought, and signals about them that are still
/// waiting are dropped. With `source_id` only that source is forgotten;
/// without, everything the device ever shared.
///
/// Used when the user disconnects something on the phone (the capability
/// becomes `off` and no block is sent any more) and when a device is removed.
pub async fn forget_device_context(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    source_id: Option<&str>,
) -> Result<u64> {
    let mut tx = db.begin().await?;
    sqlx::query!(
        "UPDATE signals SET status = 'dropped', reason = 'it is no longer shared'
         WHERE user_id = ?1
           AND (status IN ('new', 'held') OR (status = 'escalated' AND run_id IS NULL))
           AND EXISTS (
             SELECT 1 FROM context_items c
             WHERE c.user_id = ?1 AND c.device_id = ?2
               AND c.source_id = signals.source_id
               AND (?3 IS NULL OR c.source_id = ?3)
               AND c.external_id = json_extract(signals.payload_json, '$.external_id'))",
        user_id,
        device_id,
        source_id
    )
    .execute(&mut *tx)
    .await
    .context("drop signals of forgotten context")?;
    let removed = sqlx::query!(
        "DELETE FROM context_items
         WHERE user_id = ?1 AND device_id = ?2 AND (?3 IS NULL OR source_id = ?3)",
        user_id,
        device_id,
        source_id
    )
    .execute(&mut *tx)
    .await
    .context("delete forgotten context")?
    .rows_affected();
    let removed = removed + people::forget_device(&mut tx, user_id, device_id, source_id).await?;
    tx.commit().await?;
    Ok(removed)
}

struct Stored {
    content_hash: String,
    deleted: bool,
    title: String,
    starts_at: Option<String>,
    ends_at: Option<String>,
    data: Value,
}

/// The signal for a change the concept announces; `None` when it does not.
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
) -> Option<SignalEnvelope> {
    let kind = feed.concept.signal_kind(change, previous, item)?;
    let mut payload = json!({
        "concept": feed.concept.name,
        "external_id": external_id,
        "match_key": match_key,
        "item": item,
    });
    if let Some(previous) = previous {
        payload["previous"] = previous.clone();
    }
    Some(SignalEnvelope {
        kind,
        dedup_key: change_dedup_key(source, external_id, change, content_hash),
        title: title.to_string(),
        people: json!([]),
        refs: json!([]),
        topic: None,
        hint_importance: feed.concept.signal_importance.map(str::to_string),
        hint_urgency: None,
        payload,
        occurred_at: observed_at,
        expires_at: until.map(str::to_string),
    })
}

/// The same change to the same item of the same source is one signal.
pub(crate) fn change_dedup_key(
    source: &Source,
    external_id: &str,
    change: Change,
    content_hash: &str,
) -> String {
    format!(
        "ctx:{}:{}:{}:{}",
        source.id,
        &sha256_hex(external_id.as_bytes())[..16],
        change.as_str(),
        &content_hash[..16.min(content_hash.len())]
    )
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
    // Where the concept is kept is the only thing that differs.
    if feed.concept.store == Store::People {
        people::ingest(&mut tx, source, feed, batch, &mut report).await?;
        sqlx::query!(
            "UPDATE sources SET last_ok_at = ?, last_error = NULL WHERE id = ?",
            observed_at,
            source.id
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(report);
    }
    let rows = sqlx::query!(
        r#"SELECT external_id, content_hash, deleted as "deleted: bool", title, starts_at, ends_at, data_json
           FROM context_items WHERE user_id = ? AND source_id = ? AND concept = ?"#,
        source.user_id,
        source.id,
        concept
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut stored: HashMap<String, Stored> = HashMap::new();
    for row in rows {
        stored.insert(
            row.external_id,
            Stored {
                content_hash: row.content_hash,
                deleted: row.deleted,
                title: row.title,
                starts_at: row.starts_at,
                ends_at: row.ends_at,
                data: serde_json::from_str(&row.data_json).unwrap_or(Value::Null),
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
        let data_json = mapped.data.to_string();
        sqlx::query!(
            "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, device_id,
                                        data_json, starts_at, ends_at, content_hash, observed_at, deleted)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)
             ON CONFLICT(user_id, source_id, concept, external_id) DO UPDATE SET
                match_key = excluded.match_key, title = excluded.title, device_id = excluded.device_id,
                data_json = excluded.data_json, starts_at = excluded.starts_at, ends_at = excluded.ends_at,
                content_hash = excluded.content_hash, observed_at = excluded.observed_at, deleted = 0",
            source.user_id,
            source.id,
            concept,
            mapped.external_id,
            mapped.match_key,
            mapped.title,
            batch.device_id,
            data_json,
            mapped.starts_at,
            mapped.ends_at,
            mapped.content_hash,
            observed_at
        )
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
        if let Some(envelope) = envelope {
            if let Some(id) = insert_signal(&mut tx, source.target(), &envelope).await? {
                report.signal_ids.push(id);
            }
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
        sqlx::query!(
            "UPDATE context_items SET deleted = 1, observed_at = ?
             WHERE user_id = ? AND source_id = ? AND concept = ? AND external_id = ?",
            observed_at,
            source.user_id,
            source.id,
            concept,
            external_id
        )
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
        if let Some(envelope) = envelope {
            if let Some(id) = insert_signal(&mut tx, source.target(), &envelope).await? {
                report.signal_ids.push(id);
            }
        }
    }

    sqlx::query!(
        "UPDATE sources SET last_ok_at = ?, last_error = NULL WHERE id = ?",
        observed_at,
        source.id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(report)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::providers::contract::tests::{
        made_up_descriptor, phone_descriptor, reminders_descriptor,
    };
    use crate::providers::contract::{Origin, validate};
    use crate::providers::registry;
    use chrono::TimeZone;
    use sqlx::Row;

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
    fn the_same_people_in_another_order_are_not_a_change() {
        let feed = compiled(&phone_descriptor());
        let item = |attendees: Value| {
            json!({
                "id": "ev-1", "title": "Out of office", "start": "2026-12-15T09:00:00+01:00",
                "end": "2026-12-15T10:00:00+01:00", "attendees": attendees
            })
        };
        let first = map_item(&feed, &item(json!(["Anna", "Ben", "Cleo"])), chrono_tz::UTC).unwrap();
        let shuffled = map_item(
            &feed,
            &item(json!(["Cleo", "Anna", "Ben", "Anna"])),
            chrono_tz::UTC,
        )
        .unwrap();
        assert_eq!(shuffled.content_hash, first.content_hash);
        assert_eq!(shuffled.data, first.data);
        // Someone more or fewer still is one.
        let fewer = map_item(&feed, &item(json!(["Anna", "Ben"])), chrono_tz::UTC).unwrap();
        assert_ne!(fewer.content_hash, first.content_hash);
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
    async fn in_private_mode_everything_watched_is_private_and_what_core_raises_itself_is_not() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let envelope = |key: &str| SignalEnvelope {
            kind: "core:inbound.note".into(),
            dedup_key: key.into(),
            title: "A letter arrived".into(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: None,
            hint_urgency: None,
            payload: json!({}),
            occurred_at: observed(),
            expires_at: None,
        };
        let sensitivity = |id: String| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT sensitivity FROM signals WHERE id = ?")
                    .bind(id)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let before = write_signal(&db, &source, &envelope("a"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sensitivity(before).await, "normal");
        // A kind its skill declared private: a wish for a local model.
        let wished = write_declared_signal(&db, &source, &envelope("wished"), true, Settled::No)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sensitivity(wished).await, PREFERS_LOCAL);

        sqlx::query("INSERT INTO selu_persona (user_id, private_mode) VALUES (?, 1)")
            .bind(&source.user_id)
            .execute(&db)
            .await
            .unwrap();
        let watched = write_signal(&db, &source, &envelope("b"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sensitivity(watched).await, "private");
        // The user's own choice is the strict one, whatever the skill said.
        let strict = write_declared_signal(&db, &source, &envelope("strict"), true, Settled::No)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sensitivity(strict).await, "private");
        let own = write_core_signal(&db, &source.user_id, "core:time", &envelope("c"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sensitivity(own).await, "normal");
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

    #[tokio::test]
    async fn a_task_announces_that_it_is_new_and_that_it_is_done_and_nothing_else() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &reminders_descriptor()).await;
        let feed = compiled(&reminders_descriptor());
        let roofer = json!({ "id": "r1", "list": "Home", "title": "Call the roofer", "due": "2026-12-18T09:00:00Z", "done": false, "hash": "a" });
        let offer = json!({ "id": "r2", "list": "Work", "title": "Send the offer", "done": true, "hash": "b" });

        let first = ingest_context(
            &db,
            &source,
            &feed,
            &batch(&[roofer.clone(), offer], &[], true),
        )
        .await
        .unwrap();
        assert_eq!(first.added, 2);
        // The one that was done before it was ever seen is not news.
        assert_eq!(first.signal_ids.len(), 1);

        // Moved to another day and another list: stored, not announced.
        let mut moved = roofer.clone();
        moved["due"] = json!("2026-12-19T09:00:00Z");
        moved["list"] = json!("Garden");
        let second = ingest_context(&db, &source, &feed, &batch(&[moved.clone()], &[], false))
            .await
            .unwrap();
        assert_eq!(second.changed, 1);
        assert!(second.signal_ids.is_empty());
        let row = sqlx::query(
            "SELECT starts_at, match_key, data_json FROM context_items WHERE external_id = 'r1'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        // A task's time is its due time, and its key is title and due time.
        assert_eq!(
            row.get::<String, _>("starts_at"),
            "2026-12-19T09:00:00.000Z"
        );
        assert_eq!(
            row.get::<String, _>("match_key"),
            concepts::match_key(
                feed.concept,
                None,
                "call the roofer",
                Some("2026-12-19T09:00:00.000Z")
            )
        );

        // Ticked off: told. Removed afterwards: not told.
        let mut done = moved;
        done["done"] = json!(true);
        let third = ingest_context(&db, &source, &feed, &batch(&[done], &[], false))
            .await
            .unwrap();
        assert_eq!(third.signal_ids.len(), 1);
        let fourth = ingest_context(&db, &source, &feed, &batch(&[], &[], true))
            .await
            .unwrap();
        assert_eq!(fourth.removed, 2);
        assert!(fourth.signal_ids.is_empty());

        let kinds: Vec<String> =
            sqlx::query_scalar("SELECT kind FROM signals WHERE source_id = ? ORDER BY kind")
                .bind(&source.id)
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(kinds, vec!["task.added", "task.completed"]);
    }

    #[test]
    fn structured_fields_pass_through_and_are_clipped_in_size() {
        let small = json!([{ "label": "sister", "name": "Maria" }]);
        assert_eq!(clip_json(&small), Some(small));
        let long: Vec<Value> = (0..500)
            .map(|index| json!({ "label": "friend", "name": format!("Person {index}") }))
            .collect();
        let clipped = clip_json(&Value::Array(long)).unwrap();
        let kept = clipped.as_array().unwrap().len();
        assert!(kept > 0 && kept < 500);
        assert!(clipped.to_string().len() <= MAX_JSON_FIELD_BYTES);
        assert_eq!(
            clip_json(&json!("x".repeat(MAX_JSON_FIELD_BYTES + 1))),
            None
        );
    }
}
