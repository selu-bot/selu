//! The concept `person`, kept in `people`.
//!
//! Whoever fills the concept — a device, a skill — goes through the same
//! code: an item becomes a person or joins one that is already known by the
//! same name, and `people_links` remembers which item became which person.
//! Nothing here knows a provider; it only compares the provider id it is
//! handed with the one a person was created by.

pub mod named;

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{Datelike, NaiveDate};
use serde_json::{Map, Value, json};
use sqlx::{Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::providers::concepts::Change;
use crate::providers::contract::CompiledFeed;
use crate::providers::ingest::{
    self, ContextBatch, IngestReport, MAX_ITEMS_PER_BATCH, SignalEnvelope, clip,
};
use crate::providers::paths::scalar_text;
use crate::providers::registry::Source;
use crate::services::digest::sha256_hex;

/// The label under which a person's birthday is planned and told.
pub const BIRTHDAY: &str = "birthday";

// ── Dates without a time: birthdays, anniversaries ──────────────────────────

/// A day of the year, with the year it first happened when that is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YearlyDate {
    pub year: Option<i32>,
    pub month: u32,
    pub day: u32,
}

impl YearlyDate {
    /// Read `MM-DD`, `--MM-DD` or `YYYY-MM-DD` (a time after the date is
    /// ignored). Address books mark "no year" with 1604; that is no year.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.split(['T', ' ']).next()?;
        let text = text.strip_prefix("--").unwrap_or(text);
        let parts: Vec<&str> = text.split('-').collect();
        let number = |part: &str| part.parse::<u32>().ok();
        let (year, month, day) = match parts.as_slice() {
            [month, day] => (None, number(month)?, number(day)?),
            [year, month, day] => (
                Some(year.parse::<i32>().ok()?).filter(|year| *year > 1604),
                number(month)?,
                number(day)?,
            ),
            _ => return None,
        };
        // Without a year any day a leap year has is a day.
        NaiveDate::from_ymd_opt(year.unwrap_or(2000), month, day)?;
        Some(Self { year, month, day })
    }

    pub fn as_text(&self) -> String {
        match self.year {
            Some(year) => format!("{year:04}-{:02}-{:02}", self.month, self.day),
            None => format!("{:02}-{:02}", self.month, self.day),
        }
    }

    /// The day it is observed in `year`: 29 February falls on the 28th in a
    /// year that has none.
    fn in_year(&self, year: i32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(year, self.month, self.day).or_else(|| {
            (self.month == 2 && self.day == 29)
                .then(|| NaiveDate::from_ymd_opt(year, 2, 28))
                .flatten()
        })
    }

    /// The next time it comes round, on or after `from`.
    pub fn next_occurrence(&self, from: NaiveDate) -> Option<NaiveDate> {
        (from.year()..=from.year() + 1)
            .filter_map(|year| self.in_year(year))
            .find(|day| *day >= from)
    }

    /// Which time round it is on `occurrence`, when the first year is known.
    pub fn turns(&self, occurrence: NaiveDate) -> Option<i32> {
        self.year
            .map(|year| occurrence.year() - year)
            .filter(|turns| *turns > 0)
    }
}

// ── Reading what a provider sent ────────────────────────────────────────────

fn text_field(data: &Value, field: &str, max_chars: usize) -> Option<String> {
    data.get(field)
        .and_then(scalar_text)
        .filter(|text| !text.is_empty())
        .map(|text| clip(&text, max_chars))
}

/// `[{label, name}]`: who a person is related to, in the provider's words.
fn relations_of(data: &Value) -> Vec<Value> {
    data.get("relations")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let name = text_field(entry, "name", 100)?;
                    Some(match text_field(entry, "label", 60) {
                        Some(label) => json!({ "label": label, "name": name }),
                        None => json!({ "name": name }),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `[{label, date}]`: days that come round every year, besides the birthday.
fn dates_of(data: &Value) -> Vec<Value> {
    data.get("dates")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let label = text_field(entry, "label", 60)?;
                    let date = YearlyDate::parse(&text_field(entry, "date", 40)?)?;
                    Some(json!({ "label": label, "date": date.as_text() }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One way to reach or recognise a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identifier {
    pub kind: String,
    pub value: String,
}

fn normalise_identifier(kind: &str, value: &str) -> Option<Identifier> {
    let kind: String = kind
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .take(32)
        .collect();
    let kind = match kind.as_str() {
        "" => return None,
        "mail" | "e_mail" => "email".to_string(),
        "tel" | "telephone" | "mobile" => "phone".to_string(),
        _ => kind,
    };
    let value = value.trim();
    let value: String = match kind.as_str() {
        "email" => value.to_lowercase(),
        "phone" => {
            let digits: String = value.chars().filter(char::is_ascii_digit).collect();
            if digits.is_empty() {
                return None;
            }
            if value.starts_with('+') {
                format!("+{digits}")
            } else {
                digits
            }
        }
        _ => value.to_string(),
    };
    (!value.is_empty()).then(|| Identifier {
        kind,
        value: clip(&value, 200),
    })
}

/// Identifiers on an item: `[{type, value}]`, or plain strings — one with an
/// `@` is an e-mail address, anything else a phone number.
pub fn identifiers_of(data: &Value) -> Vec<Identifier> {
    let mut found: Vec<Identifier> = Vec::new();
    for entry in data
        .get("identifiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let identifier = match entry {
            Value::String(text) => {
                normalise_identifier(if text.contains('@') { "email" } else { "phone" }, text)
            }
            Value::Object(object) => {
                let value = object.get("value").and_then(scalar_text);
                let kind = object.get("type").and_then(Value::as_str);
                match (kind, value) {
                    (Some(kind), Some(value)) => normalise_identifier(kind, &value),
                    (None, Some(value)) => normalise_identifier(
                        if value.contains('@') {
                            "email"
                        } else {
                            "phone"
                        },
                        &value,
                    ),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(identifier) = identifier {
            if !found.contains(&identifier) {
                found.push(identifier);
            }
        }
    }
    found
}

/// Add identifiers a provider confirmed to the stored list. The same type
/// and value is one entry. Returns `None` when nothing changes.
fn merge_identifiers(stored: &str, new: &[Identifier], provider_id: &str) -> Option<String> {
    let mut entries: Vec<Value> = serde_json::from_str(stored).unwrap_or_default();
    let mut changed = false;
    for identifier in new {
        let confirmed = json!({
            "type": identifier.kind,
            "value": identifier.value,
            "provider_id": provider_id,
            "confirmed": true,
        });
        let position = entries.iter().position(|entry| {
            let field = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
            normalise_identifier(field("type"), field("value")).as_ref() == Some(identifier)
        });
        match position {
            Some(position) if entries[position] == confirmed => {}
            Some(position) => {
                entries[position] = confirmed;
                changed = true;
            }
            None => {
                entries.push(confirmed);
                changed = true;
            }
        }
    }
    changed.then(|| Value::Array(entries).to_string())
}

/// What one item says about a person, ready to store.
struct PersonItem {
    external_id: String,
    name: String,
    nickname: Option<String>,
    relation: Option<String>,
    birthday: Option<String>,
    details_json: String,
    has_details: bool,
    identifiers: Vec<Identifier>,
    content_hash: String,
    /// What a signal about the person carries: never the identifiers.
    shown: Value,
}

fn person_item(feed: &CompiledFeed, item: &Value, batch: &ContextBatch<'_>) -> Option<PersonItem> {
    let mapped = ingest::map_item(feed, item, batch.tz)?;
    let data = &mapped.data;
    let nickname = text_field(data, "nickname", 100);
    let relation = text_field(data, "relation", 100);
    let birthday = text_field(data, "birthday", 40)
        .and_then(|text| YearlyDate::parse(&text))
        .map(|date| date.as_text());
    let relations = relations_of(data);
    let dates = dates_of(data);
    let has_details = !relations.is_empty() || !dates.is_empty();
    let mut details = Map::new();
    if !relations.is_empty() {
        details.insert("relations".into(), Value::Array(relations.clone()));
    }
    if !dates.is_empty() {
        details.insert("dates".into(), Value::Array(dates.clone()));
    }
    let shown = json!({
        "name": mapped.title,
        "nickname": nickname,
        "relation": relation,
        "birthday": birthday,
        "relations": relations,
        "dates": dates,
    });
    // Identifiers arrive only when they were asked for: they are no change
    // to the person and stay out of the hash.
    let content_hash = sha256_hex(shown.to_string().as_bytes());
    Some(PersonItem {
        external_id: mapped.external_id,
        name: mapped.title,
        nickname,
        relation,
        birthday,
        details_json: Value::Object(details).to_string(),
        has_details,
        identifiers: identifiers_of(data),
        content_hash,
        shown,
    })
}

/// Names are the same when they differ only in case and spacing.
pub fn normalise_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

struct Link {
    person_id: String,
    content_hash: String,
    device_id: Option<String>,
}

struct KnownPerson {
    name_key: String,
    source: String,
}

// ── The diff ────────────────────────────────────────────────────────────────

/// Take a batch for a feed whose concept is kept in `people`.
pub(crate) async fn ingest(
    tx: &mut Transaction<'_, Sqlite>,
    source: &Source,
    feed: &CompiledFeed,
    batch: &ContextBatch<'_>,
    report: &mut IngestReport,
) -> Result<()> {
    let user_id = source.user_id.as_str();
    let provider_id = source.provider_id.as_str();

    let mut links: HashMap<String, Link> = HashMap::new();
    for row in sqlx::query!(
        "SELECT external_id, person_id, content_hash, device_id FROM people_links
         WHERE user_id = ? AND source_id = ?",
        user_id,
        source.id
    )
    .fetch_all(&mut **tx)
    .await?
    {
        links.insert(
            row.external_id,
            Link {
                person_id: row.person_id,
                content_hash: row.content_hash,
                device_id: row.device_id,
            },
        );
    }
    // A source that had nothing is filling up: that is not news.
    let quiet = feed.concept.quiet_first_fill && links.is_empty();

    let mut people: HashMap<String, KnownPerson> = HashMap::new();
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    for row in sqlx::query!(
        r#"SELECT id as "id!", name, source FROM people WHERE user_id = ?"#,
        user_id
    )
    .fetch_all(&mut **tx)
    .await?
    {
        let name_key = normalise_name(&row.name);
        by_name
            .entry(name_key.clone())
            .or_default()
            .push(row.id.clone());
        people.insert(
            row.id,
            KnownPerson {
                name_key,
                source: row.source,
            },
        );
    }

    let mut seen = HashSet::new();
    for raw in batch.items.iter().take(MAX_ITEMS_PER_BATCH) {
        let Some(item) = person_item(feed, raw, batch) else {
            report.skipped += 1;
            continue;
        };
        if !seen.insert(item.external_id.clone()) {
            continue;
        }
        let name_key = normalise_name(&item.name);
        let link = links.get(&item.external_id);

        let (person_id, change) = match link {
            Some(link) if link.content_hash == item.content_hash => {
                if link.device_id.as_deref() != batch.device_id {
                    sqlx::query!(
                        "UPDATE people_links SET device_id = ?
                         WHERE user_id = ? AND source_id = ? AND external_id = ?",
                        batch.device_id,
                        user_id,
                        source.id,
                        item.external_id
                    )
                    .execute(&mut **tx)
                    .await?;
                }
                (link.person_id.clone(), None)
            }
            Some(link) => (link.person_id.clone(), Some(Change::Changed)),
            None => {
                // Someone already known by exactly this name is the same
                // person; otherwise this is someone new.
                let same_name = by_name.get(&name_key).filter(|ids| ids.len() == 1);
                match same_name {
                    Some(ids) => (ids[0].clone(), Some(Change::Changed)),
                    None => {
                        let id = Uuid::new_v4().to_string();
                        sqlx::query!(
                            "INSERT INTO people (id, user_id, name, relation, nickname, birthday, details_json, source)
                             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                            id,
                            user_id,
                            item.name,
                            item.relation,
                            item.nickname,
                            item.birthday,
                            item.details_json,
                            provider_id
                        )
                        .execute(&mut **tx)
                        .await
                        .context("create person")?;
                        by_name
                            .entry(name_key.clone())
                            .or_default()
                            .push(id.clone());
                        people.insert(
                            id.clone(),
                            KnownPerson {
                                name_key: name_key.clone(),
                                source: provider_id.to_string(),
                            },
                        );
                        (id, Some(Change::Added))
                    }
                }
            }
        };

        if change == Some(Change::Changed) {
            // The provider's word counts for what it supplies. It may empty a
            // field only on a person it brought itself, renames only those,
            // and never touches a relation once there is one — nor importance
            // or notes at all.
            sqlx::query!(
                "UPDATE people SET
                    name = CASE WHEN source = ?1 THEN ?2 ELSE name END,
                    nickname = CASE WHEN source = ?1 THEN ?3 ELSE COALESCE(?3, nickname) END,
                    birthday = CASE WHEN source = ?1 THEN ?4 ELSE COALESCE(?4, birthday) END,
                    relation = COALESCE(relation, ?5),
                    details_json = CASE WHEN source = ?1 OR ?6 THEN ?7 ELSE details_json END
                 WHERE id = ?8 AND user_id = ?9",
                provider_id,
                item.name,
                item.nickname,
                item.birthday,
                item.relation,
                item.has_details,
                item.details_json,
                person_id,
                user_id
            )
            .execute(&mut **tx)
            .await
            .context("update person")?;
            if let Some(known) = people.get_mut(&person_id) {
                if known.source == provider_id && known.name_key != name_key {
                    if let Some(ids) = by_name.get_mut(&known.name_key) {
                        ids.retain(|id| id != &person_id);
                    }
                    by_name
                        .entry(name_key.clone())
                        .or_default()
                        .push(person_id.clone());
                    known.name_key = name_key.clone();
                }
            }
        }
        if change.is_some() {
            sqlx::query!(
                "INSERT INTO people_links (user_id, source_id, external_id, person_id, content_hash, device_id)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT(user_id, source_id, external_id) DO UPDATE SET
                    person_id = excluded.person_id, content_hash = excluded.content_hash,
                    device_id = excluded.device_id",
                user_id,
                source.id,
                item.external_id,
                person_id,
                item.content_hash,
                batch.device_id
            )
            .execute(&mut **tx)
            .await
            .context("link person")?;
        }

        if !item.identifiers.is_empty() {
            let stored = sqlx::query_scalar!(
                "SELECT identifiers_json FROM people WHERE id = ? AND user_id = ?",
                person_id,
                user_id
            )
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(merged) =
                stored.and_then(|stored| merge_identifiers(&stored, &item.identifiers, provider_id))
            {
                sqlx::query!(
                    "UPDATE people SET identifiers_json = ? WHERE id = ? AND user_id = ?",
                    merged,
                    person_id,
                    user_id
                )
                .execute(&mut **tx)
                .await?;
            }
        }

        let Some(change) = change else {
            report.unchanged += 1;
            continue;
        };
        match change {
            Change::Added => report.added += 1,
            _ => report.changed += 1,
        }
        if quiet {
            continue;
        }
        let Some(kind) = feed.concept.signal_kind(change, None, &item.shown) else {
            continue;
        };
        let envelope = SignalEnvelope {
            kind,
            dedup_key: ingest::change_dedup_key(
                source,
                &item.external_id,
                change,
                &item.content_hash,
            ),
            title: item.name.clone(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: feed.concept.signal_importance.map(str::to_string),
            hint_urgency: None,
            payload: json!({
                "concept": feed.concept.name,
                "external_id": item.external_id,
                "person_id": person_id,
                "item": item.shown,
            }),
            occurred_at: batch.observed_at,
            expires_at: None,
        };
        if let Some(id) = ingest::insert_signal(tx, source.target(), &envelope).await? {
            report.signal_ids.push(id);
        }
    }

    // What is gone: named by the provider, or — for a complete batch — linked
    // and no longer in it. A cut batch proves nothing about absence.
    let mut gone: Vec<&String> = batch
        .removed_ids
        .iter()
        .filter(|id| !seen.contains(*id) && links.contains_key(*id))
        .collect();
    if batch.full && !report.truncated {
        for external_id in links.keys() {
            if !seen.contains(external_id) && !gone.contains(&external_id) {
                gone.push(external_id);
            }
        }
    }
    for external_id in gone {
        let Some(link) = links.get(external_id) else {
            continue;
        };
        sqlx::query!(
            "DELETE FROM people_links WHERE user_id = ? AND source_id = ? AND external_id = ?",
            user_id,
            source.id,
            external_id
        )
        .execute(&mut **tx)
        .await?;
        let_go(tx, user_id, &link.person_id, provider_id, &source.id).await?;
        report.removed += 1;
    }
    Ok(())
}

/// A link to a person was removed. The person goes too when this provider
/// brought them and nothing else points at them; someone who stays loses
/// the identifiers this provider gave. Returns whether the person is gone.
async fn let_go(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: &str,
    person_id: &str,
    provider_id: &str,
    source_id: &str,
) -> Result<bool> {
    let remaining = sqlx::query!(
        r#"SELECT COUNT(*) as "any!: i64", COALESCE(SUM(source_id = ?1), 0) as "own!: i64"
           FROM people_links WHERE person_id = ?2"#,
        source_id,
        person_id
    )
    .fetch_one(&mut **tx)
    .await?;
    if remaining.own > 0 {
        return Ok(false);
    }
    let Some(person) = sqlx::query!(
        "SELECT source, identifiers_json FROM people WHERE id = ? AND user_id = ?",
        person_id,
        user_id
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(false);
    };
    if person.source == provider_id && remaining.any == 0 {
        sqlx::query!(
            "DELETE FROM people WHERE id = ? AND user_id = ?",
            person_id,
            user_id
        )
        .execute(&mut **tx)
        .await?;
        return Ok(true);
    }
    let entries: Vec<Value> = serde_json::from_str(&person.identifiers_json).unwrap_or_default();
    let kept: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry.get("provider_id").and_then(Value::as_str) != Some(provider_id))
        .collect();
    if kept.len() != entries.len() {
        let identifiers_json = serde_json::to_string(&kept)?;
        sqlx::query!(
            "UPDATE people SET identifiers_json = ? WHERE id = ? AND user_id = ?",
            identifiers_json,
            person_id,
            user_id
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(false)
}

/// Forget the people one device shared: its links go, with the people only
/// their provider brought, and signals about them that are still waiting are
/// dropped. With `source_id` only that source is forgotten.
pub(crate) async fn forget_device(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: &str,
    device_id: &str,
    source_id: Option<&str>,
) -> Result<u64> {
    sqlx::query!(
        "UPDATE signals SET status = 'dropped', reason = 'it is no longer shared'
         WHERE user_id = ?1
           AND (status IN ('new', 'held') OR (status = 'escalated' AND run_id IS NULL))
           AND EXISTS (
             SELECT 1 FROM people_links l
             WHERE l.user_id = ?1 AND l.device_id = ?2
               AND l.source_id = signals.source_id
               AND (?3 IS NULL OR l.source_id = ?3)
               AND l.external_id = json_extract(signals.payload_json, '$.external_id'))",
        user_id,
        device_id,
        source_id
    )
    .execute(&mut **tx)
    .await
    .context("drop signals of forgotten people")?;
    let linked = sqlx::query!(
        r#"SELECT DISTINCT l.person_id, l.source_id, s.provider_id
           FROM people_links l JOIN sources s ON s.id = l.source_id
           WHERE l.user_id = ?1 AND l.device_id = ?2 AND (?3 IS NULL OR l.source_id = ?3)"#,
        user_id,
        device_id,
        source_id
    )
    .fetch_all(&mut **tx)
    .await?;
    let removed = sqlx::query!(
        "DELETE FROM people_links
         WHERE user_id = ?1 AND device_id = ?2 AND (?3 IS NULL OR source_id = ?3)",
        user_id,
        device_id,
        source_id
    )
    .execute(&mut **tx)
    .await
    .context("delete forgotten people links")?
    .rows_affected();
    for link in linked {
        let_go(
            tx,
            user_id,
            &link.person_id,
            &link.provider_id,
            &link.source_id,
        )
        .await?;
    }
    Ok(removed)
}

// ── Reading people ──────────────────────────────────────────────────────────

/// Lower case, without the marks on letters: "Jose" finds "José".
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.to_lowercase().chars() {
        match ch {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'ď' | 'đ' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ğ' => out.push('g'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ı' => out.push('i'),
            'ł' | 'ľ' => out.push('l'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'ř' => out.push('r'),
            'ś' | 'š' | 'ş' | 'ș' => out.push('s'),
            'ť' | 'ț' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            // Combining marks left by a decomposed spelling.
            '\u{0300}'..='\u{036f}' => {}
            other => out.push(other),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn details_list(details: &Value, key: &str) -> Vec<Value> {
    details
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// People whose name, nickname or relation contains `query`, the most
/// important first. Returns what a model is shown and whether more matched
/// than `limit`.
pub async fn search(
    db: &SqlitePool,
    user_id: &str,
    query: &str,
    limit: usize,
) -> Result<(Vec<Value>, bool)> {
    let needle = fold(query);
    let rows = sqlx::query!(
        "SELECT name, nickname, relation, importance, birthday, details_json, identifiers_json
         FROM people WHERE user_id = ? ORDER BY importance DESC, name",
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut found = Vec::new();
    let mut more = false;
    for row in rows {
        let matches = [
            Some(row.name.as_str()),
            row.nickname.as_deref(),
            row.relation.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|text| fold(text).contains(&needle));
        if !matches {
            continue;
        }
        if found.len() >= limit {
            more = true;
            break;
        }
        let details: Value = serde_json::from_str(&row.details_json).unwrap_or(Value::Null);
        let identifiers: Vec<Value> = serde_json::from_str::<Vec<Value>>(&row.identifiers_json)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| {
                Some(json!({
                    "type": entry.get("type")?.as_str()?,
                    "value": entry.get("value")?.as_str()?,
                }))
            })
            .collect();
        let mut person = Map::new();
        person.insert("name".into(), json!(row.name));
        person.insert("importance".into(), json!(row.importance));
        let mut put = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                person.insert(key.into(), json!(value));
            }
        };
        put("nickname", row.nickname);
        put("relation", row.relation);
        put("birthday", row.birthday);
        for (key, list) in [
            ("dates", details_list(&details, "dates")),
            ("relations", details_list(&details, "relations")),
            ("identifiers", identifiers),
        ] {
            if !list.is_empty() {
                person.insert(key.into(), Value::Array(list));
            }
        }
        found.push(Value::Object(person));
    }
    Ok((found, more))
}

/// A person and the days of theirs that come round every year.
#[derive(Debug, Clone)]
pub struct DatedPerson {
    pub id: String,
    pub name: String,
    /// `(label, date)`; the birthday's label is [`BIRTHDAY`].
    pub dates: Vec<(String, YearlyDate)>,
}

/// Everyone who matters at least a little and has a birthday or another
/// yearly date — whoever told the Selu about them.
pub async fn with_yearly_dates(db: &SqlitePool, user_id: &str) -> Result<Vec<DatedPerson>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", name, birthday, details_json FROM people
           WHERE user_id = ? AND importance >= 1
             AND (birthday IS NOT NULL OR details_json <> '{}')"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut people = Vec::new();
    for row in rows {
        let mut dates = Vec::new();
        if let Some(date) = row.birthday.as_deref().and_then(YearlyDate::parse) {
            dates.push((BIRTHDAY.to_string(), date));
        }
        let details: Value = serde_json::from_str(&row.details_json).unwrap_or(Value::Null);
        for entry in details_list(&details, "dates") {
            let label = entry.get("label").and_then(Value::as_str);
            let date = entry
                .get("date")
                .and_then(Value::as_str)
                .and_then(YearlyDate::parse);
            if let (Some(label), Some(date)) = (label, date) {
                if !dates.iter().any(|(known, _)| known == label) {
                    dates.push((label.to_string(), date));
                }
            }
        }
        if !dates.is_empty() {
            people.push(DatedPerson {
                id: row.id,
                name: row.name,
                dates,
            });
        }
    }
    Ok(people)
}

#[cfg(test)]
mod tests;
