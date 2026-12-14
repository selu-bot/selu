//! Planner-made wake-ups: the moments at which the Selu wants to look again.
//!
//! The planner reads the context store by concept and keeps `wakeups` in
//! sync. It never asks which provider an item came from, never calls a model,
//! and works with no phone at all.

use std::collections::HashSet;

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::proactive::{context_store, digest, wakeups};
use crate::providers::ingest::{SignalEnvelope, write_core_signal};
use crate::services::timestamps::to_rfc3339_utc;

/// How long before an event the Selu takes a look.
pub const EVENT_LEAD_MINUTES: i64 = 45;
/// How far ahead events get a lead wake-up.
const PLANNING_HORIZON_DAYS: i64 = 14;
/// The provider id of signals that time itself raises.
pub const TIME_PROVIDER: &str = "core:time";

const KIND_EVENT_LEAD: &str = "event_lead";
const KIND_DAY_START: &str = "day_start";

fn wakeup_key(reference: &Value) -> Option<(String, String)> {
    Some((
        reference.get("match_key")?.as_str()?.to_string(),
        reference.get("starts_at")?.as_str()?.to_string(),
    ))
}

/// The next start of the user's day: `day_start` in their local time — their
/// own day start when the persona has one, otherwise the end of quiet hours.
pub fn next_day_start(now: DateTime<Utc>, tz: Tz, day_start: NaiveTime) -> DateTime<Utc> {
    let local_now = now.with_timezone(&tz);
    let start_time = day_start;
    let mut day = local_now.date_naive();
    for _ in 0..3 {
        if let Some(candidate) = tz.from_local_datetime(&day.and_time(start_time)).earliest() {
            if candidate.with_timezone(&Utc) > now {
                return candidate.with_timezone(&Utc);
            }
        }
        day += Duration::days(1);
    }
    now + Duration::days(1)
}

/// Bring a user's wake-ups in line with what the context store holds now.
pub async fn refresh(db: &SqlitePool, user_id: &str, tz: Tz, now: DateTime<Utc>) -> Result<()> {
    // ── A look before each event ─────────────────────────────────────────
    let events = context_store::query(
        db,
        user_id,
        "event",
        now,
        now + Duration::days(PLANNING_HORIZON_DAYS),
        500,
    )
    .await?;
    let now_text = to_rfc3339_utc(now);
    let mut wanted = Vec::new();
    for event in &events {
        let Some(starts_at) = event.starts_at.as_deref() else {
            continue;
        };
        let cancelled = event.text("status").is_some_and(|status| {
            matches!(
                status.to_ascii_lowercase().as_str(),
                "cancelled" | "canceled" | "declined"
            )
        });
        // Only what has not begun, takes place at a time of day and is still on.
        if starts_at <= now_text.as_str() || event.flag("all_day") || cancelled {
            continue;
        }
        let Ok(start) = DateTime::parse_from_rfc3339(starts_at) else {
            continue;
        };
        let due = (start.with_timezone(&Utc) - Duration::minutes(EVENT_LEAD_MINUTES)).max(now);
        wanted.push((
            event.match_key.clone(),
            starts_at.to_string(),
            due,
            event.title.clone(),
        ));
    }

    let rows = sqlx::query!(
        r#"SELECT id as "id!", status, ref_json FROM wakeups
           WHERE user_id = ? AND kind = ? AND status IN ('pending', 'fired')"#,
        user_id,
        KIND_EVENT_LEAD
    )
    .fetch_all(db)
    .await?;
    let wanted_keys: HashSet<(String, String)> = wanted
        .iter()
        .map(|(match_key, starts_at, _, _)| (match_key.clone(), starts_at.clone()))
        .collect();
    let mut known = HashSet::new();
    for row in rows {
        let reference: Value =
            serde_json::from_str(&row.ref_json.unwrap_or_default()).unwrap_or(Value::Null);
        let key = wakeup_key(&reference);
        let pending = row.status == "pending";
        match key {
            Some(key) if wanted_keys.contains(&key) => {
                known.insert(key);
            }
            // The event moved, was cancelled or is gone: the look is off.
            _ if pending => {
                sqlx::query!(
                    "UPDATE wakeups SET status = 'cancelled' WHERE id = ?",
                    row.id
                )
                .execute(db)
                .await?;
            }
            _ => {}
        }
    }
    for (match_key, starts_at, due, title) in wanted {
        if known.contains(&(match_key.clone(), starts_at.clone())) {
            continue;
        }
        let id = Uuid::new_v4().to_string();
        let due_at = to_rfc3339_utc(due);
        let reason = format!("Coming up: {title}");
        let ref_json =
            json!({ "concept": "event", "match_key": match_key, "starts_at": starts_at })
                .to_string();
        sqlx::query!(
            "INSERT INTO wakeups (id, user_id, due_at, reason, kind, ref_json, created_by)
             VALUES (?, ?, ?, ?, ?, ?, 'planner')",
            id,
            user_id,
            due_at,
            reason,
            KIND_EVENT_LEAD,
            ref_json
        )
        .execute(db)
        .await?;
    }

    // ── The start of the day ─────────────────────────────────────────────
    let day_start = crate::persona::load_or_default(db, user_id)
        .await
        .day_start();
    let due_at = to_rfc3339_utc(next_day_start(now, tz, day_start));
    let planned = sqlx::query!(
        r#"SELECT id as "id!", due_at FROM wakeups
           WHERE user_id = ? AND kind = ? AND status = 'pending' ORDER BY due_at LIMIT 1"#,
        user_id,
        KIND_DAY_START
    )
    .fetch_optional(db)
    .await?;
    match planned {
        None => {
            let id = Uuid::new_v4().to_string();
            sqlx::query!(
                "INSERT INTO wakeups (id, user_id, due_at, reason, kind, created_by)
                 VALUES (?, ?, ?, 'Start of the day', ?, 'planner')",
                id,
                user_id,
                due_at,
                KIND_DAY_START
            )
            .execute(db)
            .await?;
        }
        // The user moved the start of their day: the look that is still
        // ahead moves with it. One that is already due is left to fire.
        Some(planned) if planned.due_at > now_text && planned.due_at != due_at => {
            sqlx::query!(
                "UPDATE wakeups SET due_at = ? WHERE id = ?",
                due_at,
                planned.id
            )
            .execute(db)
            .await?;
        }
        Some(_) => {}
    }
    Ok(())
}

/// Turn every wake-up that came due into a signal. A wake-up is a signal
/// like any other: same envelope, same path.
pub async fn fire_due(db: &SqlitePool, now: DateTime<Utc>) -> Result<usize> {
    let due_until = to_rfc3339_utc(now);
    let rows = sqlx::query!(
        r#"SELECT id as "id!", user_id, reason, kind, ref_json, recurrence, created_by FROM wakeups
           WHERE status = 'pending' AND due_at <= ? AND kind <> ? ORDER BY due_at LIMIT 200"#,
        due_until,
        wakeups::KIND_REMINDER
    )
    .fetch_all(db)
    .await?;
    let mut count = 0;
    for row in rows {
        let id = row.id;
        let user_id = row.user_id;
        let kind = row.kind;
        let reason = row.reason;
        let reference: Value = row
            .ref_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or(Value::Null);
        let fired = wakeups::FiredWakeup {
            reason: reason.clone(),
            kind: kind.clone(),
            ref_json: row.ref_json,
            recurrence: row.recurrence,
            created_by: row.created_by,
        };

        // `asked_by_user`: the user asked for this look at this time. Set
        // here, from who planned the wake-up — never from what a model says.
        let mut payload = json!({
            "wakeup": kind,
            "ref": reference,
            "asked_by_user": fired.created_by == "user_request",
        });
        let mut expires_at = Some(to_rfc3339_utc(now + Duration::hours(6)));
        if kind == KIND_EVENT_LEAD {
            // Hand over the item as it is stored now, not as it was when the
            // wake-up was planned.
            if let Some((match_key, starts_at)) = wakeup_key(&reference) {
                if let Ok(start) = DateTime::parse_from_rfc3339(&starts_at) {
                    let start = start.with_timezone(&Utc);
                    let item = context_store::query(
                        db,
                        &user_id,
                        "event",
                        start,
                        start + Duration::minutes(1),
                        50,
                    )
                    .await?
                    .into_iter()
                    .find(|row| row.match_key == match_key);
                    if let Some(item) = item {
                        payload["concept"] = json!("event");
                        payload["match_key"] = json!(item.match_key);
                        payload["item"] = item.data.clone();
                    }
                }
                // Once the event has begun, a heads-up is of no use.
                expires_at = Some(starts_at);
            }
        } else if kind == KIND_DAY_START || kind == digest::KIND_DIGEST {
            // A digest moment with nothing in it needs no look — and none
            // happens at all when the user wants no briefings.
            let morning = kind == KIND_DAY_START;
            let persona = crate::persona::load_or_default(db, &user_id).await;
            if !digest::worth_a_look(db, &user_id, &persona, morning, now).await? {
                payload["nothing_to_look_at"] = json!(true);
            }
            payload["moment"] = json!(if morning {
                "morning"
            } else {
                digest::moment_of(&reference)
            });
        }
        write_core_signal(
            db,
            &user_id,
            TIME_PROVIDER,
            &SignalEnvelope {
                kind: format!("time.{kind}"),
                dedup_key: format!("wakeup:{id}"),
                title: reason,
                people: json!([]),
                refs: json!([]),
                topic: None,
                hint_importance: None,
                hint_urgency: None,
                payload,
                occurred_at: now,
                expires_at,
            },
        )
        .await?;
        sqlx::query!("UPDATE wakeups SET status = 'fired' WHERE id = ?", id)
            .execute(db)
            .await?;
        wakeups::plan_next_occurrence(db, &user_id, &fired, now).await?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::proactive::context_store::tests::ingest;
    use crate::providers::contract::tests::{made_up_descriptor, phone_descriptor};
    use crate::providers::ingest::tests::seeded_source;
    use sqlx::Row;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 5, 6, 6, 0, 0).unwrap()
    }

    async fn wakeups(db: &SqlitePool, kind: &str) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT reason, due_at, status FROM wakeups WHERE kind = ? ORDER BY due_at, reason",
        )
        .bind(kind)
        .fetch_all(db)
        .await
        .unwrap()
    }

    #[test]
    fn the_day_starts_when_quiet_hours_end_in_the_users_zone() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let seven = crate::persona::Persona::default().day_start();
        // 06:00 UTC on 6 May is 08:00 in Berlin: today's start has passed.
        assert_eq!(
            next_day_start(now(), berlin, seven).to_rfc3339(),
            "2030-05-07T05:00:00+00:00"
        );
        let early = Utc.with_ymd_and_hms(2030, 5, 6, 3, 0, 0).unwrap();
        assert_eq!(
            next_day_start(early, berlin, seven).to_rfc3339(),
            "2030-05-06T05:00:00+00:00"
        );
        // A user whose quiet hours end at 08:30 starts the day then …
        let late_riser = crate::persona::Persona {
            quiet_end_local: "08:30".into(),
            ..Default::default()
        };
        assert_eq!(
            next_day_start(now(), berlin, late_riser.day_start()).to_rfc3339(),
            "2030-05-06T06:30:00+00:00"
        );
        // … unless their day has a start of its own.
        let early_bird = crate::persona::Persona {
            day_start_local: Some("06:15".into()),
            ..late_riser
        };
        assert_eq!(
            next_day_start(early, berlin, early_bird.day_start()).to_rfc3339(),
            "2030-05-06T04:15:00+00:00"
        );
    }

    #[tokio::test]
    async fn the_day_start_look_follows_the_persona() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let user = &source.user_id;
        let early = Utc.with_ymd_and_hms(2030, 5, 6, 3, 0, 0).unwrap();
        let due = |rows: Vec<(String, String, String)>| -> Vec<String> {
            rows.into_iter().map(|(_, due_at, _)| due_at).collect()
        };

        // Nothing set: quiet hours end at 07:00.
        refresh(&db, user, chrono_tz::UTC, early).await.unwrap();
        assert_eq!(
            due(wakeups(&db, "day_start").await),
            vec!["2030-05-06T07:00:00.000Z"]
        );

        // "Don't wake me before eight": the look that is ahead moves.
        crate::persona::update(
            &db,
            user,
            &json!({ "quiet_end_local": "08:00" }),
            crate::persona::Scope::Chat,
        )
        .await
        .unwrap();
        refresh(&db, user, chrono_tz::UTC, early).await.unwrap();
        assert_eq!(
            due(wakeups(&db, "day_start").await),
            vec!["2030-05-06T08:00:00.000Z"]
        );

        // Once it is due it is left alone, so it still fires.
        let after_eight = Utc.with_ymd_and_hms(2030, 5, 6, 8, 0, 20).unwrap();
        refresh(&db, user, chrono_tz::UTC, after_eight)
            .await
            .unwrap();
        assert_eq!(
            due(wakeups(&db, "day_start").await),
            vec!["2030-05-06T08:00:00.000Z"]
        );
    }

    #[tokio::test]
    async fn every_timed_event_gets_one_look_before_it_starts() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        ingest(&db, &source, &phone_descriptor(), &[
            json!({ "id": "1", "title": "Dentist", "start": "2030-05-06T09:00:00Z", "end": "2030-05-06T10:00:00Z", "location": "Main St 4" }),
            json!({ "id": "2", "title": "Birthday", "start": "2030-05-07", "end": "2030-05-08", "all_day": true }),
            json!({ "id": "3", "title": "Called off", "start": "2030-05-06T12:00:00Z", "end": "2030-05-06T13:00:00Z", "status": "cancelled" }),
            json!({ "id": "4", "title": "Earlier today", "start": "2030-05-06T05:00:00Z", "end": "2030-05-06T05:30:00Z" }),
            json!({ "id": "5", "title": "Far away", "start": "2030-07-01T09:00:00Z", "end": "2030-07-01T10:00:00Z" }),
            json!({ "id": "6", "title": "In ten minutes", "start": "2030-05-06T06:10:00Z", "end": "2030-05-06T06:30:00Z" }),
        ]).await;

        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        assert_eq!(
            wakeups(&db, "event_lead").await,
            vec![
                // Less than the lead time away: look now.
                (
                    "Coming up: In ten minutes".to_string(),
                    "2030-05-06T06:00:00.000Z".to_string(),
                    "pending".to_string()
                ),
                (
                    "Coming up: Dentist".to_string(),
                    "2030-05-06T08:15:00.000Z".to_string(),
                    "pending".to_string()
                ),
            ]
        );
        assert_eq!(wakeups(&db, "day_start").await.len(), 1);
    }

    #[tokio::test]
    async fn a_moved_event_moves_its_look_and_a_removed_one_loses_it() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        let dentist = json!({ "id": "1", "title": "Dentist", "start": "2030-05-06T09:00:00Z", "end": "2030-05-06T10:00:00Z" });
        ingest(&db, &source, &phone_descriptor(), &[dentist.clone()]).await;
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();

        let mut moved = dentist.clone();
        moved["start"] = json!("2030-05-06T11:00:00Z");
        moved["end"] = json!("2030-05-06T12:00:00Z");
        ingest(&db, &source, &phone_descriptor(), &[moved]).await;
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        assert_eq!(
            wakeups(&db, "event_lead").await,
            vec![
                (
                    "Coming up: Dentist".to_string(),
                    "2030-05-06T08:15:00.000Z".to_string(),
                    "cancelled".to_string()
                ),
                (
                    "Coming up: Dentist".to_string(),
                    "2030-05-06T10:15:00.000Z".to_string(),
                    "pending".to_string()
                ),
            ]
        );

        sqlx::query("UPDATE context_items SET deleted = 1")
            .execute(&db)
            .await
            .unwrap();
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        assert!(
            wakeups(&db, "event_lead")
                .await
                .iter()
                .all(|(_, _, status)| status == "cancelled")
        );
    }

    #[tokio::test]
    async fn a_due_wakeup_becomes_one_signal_and_is_not_planned_again() {
        let db = fixtures::test_db().await;
        // The planner does not care who filled the concept: a provider core
        // has never heard of, and no phone anywhere.
        let source = seeded_source(&db, &made_up_descriptor()).await;
        ingest(&db, &source, &made_up_descriptor(), &[
            json!({ "ref": "1", "what": "High water", "window": { "from": "2030-05-06T09:00:00Z", "until": "2030-05-06T10:00:00Z" }, "harbour": "Pier 3" }),
        ]).await;
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();

        assert_eq!(fire_due(&db, now()).await.unwrap(), 0);
        let lead_time = Utc.with_ymd_and_hms(2030, 5, 6, 8, 15, 0).unwrap();
        // The look before the event and the start of the day both came due.
        assert_eq!(fire_due(&db, lead_time).await.unwrap(), 2);
        assert_eq!(fire_due(&db, lead_time).await.unwrap(), 0);

        let row = sqlx::query("SELECT kind, provider_id, title, payload_json, expires_at, source_id FROM signals WHERE kind = 'time.event_lead'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("kind"), "time.event_lead");
        assert_eq!(row.get::<String, _>("provider_id"), "core:time");
        assert_eq!(row.get::<String, _>("title"), "Coming up: High water");
        assert_eq!(
            row.get::<String, _>("expires_at"),
            "2030-05-06T09:00:00.000Z"
        );
        assert!(row.get::<Option<String>, _>("source_id").is_none());
        let payload: Value = serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap();
        assert_eq!(payload["item"]["location"], "Pier 3");

        // The fired wake-up stays on record, so the look is not planned twice.
        refresh(&db, &source.user_id, chrono_tz::UTC, lead_time)
            .await
            .unwrap();
        let leads = wakeups(&db, "event_lead").await;
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].2, "fired");
    }
}
