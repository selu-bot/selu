//! Reads over the context store, by concept — never by provider.
//!
//! The same thing reported by two providers shares a match key and is
//! returned once, in its most recently observed form.

use anyhow::Result;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::services::timestamps::to_rfc3339_utc;

#[derive(Debug, Clone)]
pub struct ContextRow {
    pub match_key: String,
    pub title: String,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub data: Value,
    pub observed_at: String,
    pub source_name: String,
}

impl ContextRow {
    pub fn flag(&self, field: &str) -> bool {
        self.data
            .get(field)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn text(&self, field: &str) -> Option<&str> {
        self.data.get(field).and_then(Value::as_str)
    }

    /// The end of the item, or its start when it has no length.
    pub fn until(&self) -> Option<&str> {
        self.ends_at.as_deref().or(self.starts_at.as_deref())
    }

    /// What a model is shown: the concept's fields, local times, where it
    /// came from and how fresh it is.
    pub fn for_model(&self, tz: Tz) -> Value {
        let mut out = self.data.clone();
        if let Some(object) = out.as_object_mut() {
            // The item's own time: an event's start, a task's due time.
            let key = if object.contains_key("starts_at") {
                "starts_local"
            } else {
                "at_local"
            };
            if let Some(local) = self.starts_at.as_deref().and_then(|at| local_time(at, tz)) {
                object.insert(key.into(), json!(local));
            }
            if let Some(local) = self.ends_at.as_deref().and_then(|at| local_time(at, tz)) {
                object.insert("ends_local".into(), json!(local));
            }
            object.insert("source".into(), json!(self.source_name));
            object.insert("observed_at".into(), json!(self.observed_at));
        }
        out
    }
}

/// A stored timestamp in the user's local time, for people and models.
pub fn local_time(timestamp: &str, tz: Tz) -> Option<String> {
    let parsed = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(
        parsed
            .with_timezone(&tz)
            .format("%a %-d %b %Y %H:%M")
            .to_string(),
    )
}

/// Live items of a concept that touch the span `[from, until)`, one per match
/// key, earliest first.
pub async fn query(
    db: &SqlitePool,
    user_id: &str,
    concept: &str,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: usize,
) -> Result<Vec<ContextRow>> {
    let until = to_rfc3339_utc(until);
    let from = to_rfc3339_utc(from);
    let rows = sqlx::query!(
        "SELECT c.match_key, c.title, c.starts_at, c.ends_at, c.data_json, c.observed_at, s.name AS source_name
         FROM context_items c JOIN sources s ON s.id = c.source_id
         WHERE c.user_id = ? AND c.concept = ? AND c.deleted = 0
           AND s.enabled = 1 AND s.stopped_by_user = 0
           AND c.starts_at IS NOT NULL AND c.starts_at < ?
           AND COALESCE(c.ends_at, c.starts_at) >= ?
         ORDER BY c.starts_at, c.observed_at DESC",
        user_id,
        concept,
        until,
        from
    )
    .fetch_all(db)
    .await?;

    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for row in rows {
        let match_key = row.match_key.unwrap_or_default();
        if !seen.insert(match_key.clone()) {
            continue;
        }
        items.push(ContextRow {
            match_key,
            title: row.title,
            starts_at: row.starts_at,
            ends_at: row.ends_at,
            data: serde_json::from_str(&row.data_json).unwrap_or(Value::Null),
            observed_at: row.observed_at,
            source_name: row.source_name,
        });
        if items.len() >= limit {
            break;
        }
    }
    Ok(items)
}

/// The live item of a concept with this match key, as it was last observed.
pub async fn by_match_key(
    db: &SqlitePool,
    user_id: &str,
    concept: &str,
    match_key: &str,
) -> Result<Option<ContextRow>> {
    let row = sqlx::query!(
        "SELECT c.match_key, c.title, c.starts_at, c.ends_at, c.data_json, c.observed_at, s.name AS source_name
         FROM context_items c JOIN sources s ON s.id = c.source_id
         WHERE c.user_id = ? AND c.concept = ? AND c.match_key = ? AND c.deleted = 0
           AND s.enabled = 1 AND s.stopped_by_user = 0
         ORDER BY c.observed_at DESC LIMIT 1",
        user_id,
        concept,
        match_key
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| ContextRow {
        match_key: row.match_key.unwrap_or_default(),
        title: row.title,
        starts_at: row.starts_at,
        ends_at: row.ends_at,
        data: serde_json::from_str(&row.data_json).unwrap_or(Value::Null),
        observed_at: row.observed_at,
        source_name: row.source_name,
    }))
}

/// Other things of the same concept that take place during `[from, until)`.
/// Whole-day items and the item itself are left out: a birthday does not
/// clash with a meeting.
pub async fn overlapping(
    db: &SqlitePool,
    user_id: &str,
    concept: &str,
    own_match_key: &str,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<ContextRow>> {
    let from_text = to_rfc3339_utc(from);
    Ok(query(db, user_id, concept, from, until, 50)
        .await?
        .into_iter()
        .filter(|row| row.match_key != own_match_key && !row.flag("all_day"))
        // Touching ends are not an overlap: 9–10 and 10–11 both happen.
        .filter(|row| row.until().is_some_and(|end| end > from_text.as_str()))
        .filter(|row| row.ends_at.is_some())
        .take(5)
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::providers::contract::tests::{made_up_descriptor, phone_descriptor};
    use crate::providers::contract::{Origin, validate};
    use crate::providers::ingest::{ContextBatch, ingest_context, tests::seeded_source};
    use crate::providers::registry::{self, Source};
    use chrono::TimeZone;

    /// Put items into a source through the real ingest.
    pub(crate) async fn ingest(
        db: &SqlitePool,
        source: &Source,
        descriptor: &Value,
        items: &[Value],
    ) {
        let feed = validate(Origin::Device, descriptor)
            .declaration
            .unwrap()
            .context[0]
            .compile()
            .unwrap();
        ingest_context(
            db,
            source,
            &feed,
            &ContextBatch {
                items,
                removed_ids: &[],
                full: false,
                window: None,
                device_id: None,
                observed_at: Utc::now(),
                tz: chrono_tz::UTC,
            },
        )
        .await
        .unwrap();
    }

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 5, 6, hour, minute, 0).unwrap()
    }

    #[tokio::test]
    async fn overlaps_are_found_by_concept_across_providers() {
        let db = fixtures::test_db().await;
        let phone = seeded_source(&db, &phone_descriptor()).await;
        // A second provider for the same user, filling the same concept.
        let (provider_id, _) =
            registry::store_declaration(&db, Origin::Device, &made_up_descriptor())
                .await
                .unwrap()
                .unwrap();
        let other = registry::ensure_declared_source(
            &db,
            &phone.user_id,
            &provider_id,
            "tide-table",
            "sync",
            "Tide table",
        )
        .await
        .unwrap();

        ingest(&db, &phone, &phone_descriptor(), &[
            json!({ "id": "1", "title": "Dentist", "start": "2030-05-06T09:00:00Z", "end": "2030-05-06T10:00:00Z" }),
            json!({ "id": "2", "title": "Right after", "start": "2030-05-06T10:00:00Z", "end": "2030-05-06T11:00:00Z" }),
            json!({ "id": "3", "title": "Birthday", "start": "2030-05-06", "end": "2030-05-07", "all_day": true }),
        ]).await;
        ingest(&db, &other, &made_up_descriptor(), &[
            json!({ "ref": "x", "what": "High water", "window": { "from": "2030-05-06T09:30:00Z", "until": "2030-05-06T09:45:00Z" } }),
            // The same dentist appointment, reported by the second provider.
            json!({ "ref": "y", "what": "Dentist", "window": { "from": "2030-05-06T09:00:00Z", "until": "2030-05-06T10:00:00Z" } }),
        ]).await;

        let dentist = query(&db, &phone.user_id, "event", at(9, 0), at(10, 0), 50)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.title == "Dentist")
            .unwrap();
        let clashes = overlapping(
            &db,
            &phone.user_id,
            "event",
            &dentist.match_key,
            at(9, 0),
            at(10, 0),
        )
        .await
        .unwrap();
        let titles: Vec<_> = clashes.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, vec!["High water"]);
        assert_eq!(clashes[0].source_name, "Tide table");

        // One row per match key, although two providers reported the dentist.
        let day = query(&db, &phone.user_id, "event", at(0, 0), at(23, 59), 50)
            .await
            .unwrap();
        assert_eq!(day.iter().filter(|row| row.title == "Dentist").count(), 1);

        let shown = clashes[0].for_model("Europe/Berlin".parse().unwrap());
        assert_eq!(shown["starts_local"], "Mon 6 May 2030 11:30");
        assert!(shown["observed_at"].is_string());
    }
}
