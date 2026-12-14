//! Planner-made wake-ups: the moments at which the Selu wants to look again.
//!
//! The planner reads the context store by concept and keeps `wakeups` in
//! sync. It never asks which provider an item came from, never calls a model,
//! and works with no phone at all.

use std::collections::HashSet;

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::i18n;
use crate::proactive::{context_store, digest, wakeups};
use crate::providers::ingest::{SignalEnvelope, write_core_signal};
use crate::providers::people;
use crate::services::timestamps::to_rfc3339_utc;

/// How long before an event the Selu takes a look.
pub const EVENT_LEAD_MINUTES: i64 = 45;
/// How far ahead events get a lead wake-up.
const PLANNING_HORIZON_DAYS: i64 = 14;
/// How many days before a birthday or another yearly date the Selu looks.
pub const DATE_LEAD_DAYS: i64 = 3;
/// A task whose due time passed while nothing was listening (the provider
/// was out of reach) is still looked at when it passed this recently.
const TASK_DUE_LOOKBACK_HOURS: i64 = 24;
/// The provider id of signals that time itself raises.
pub const TIME_PROVIDER: &str = "core:time";

const KIND_EVENT_LEAD: &str = "event_lead";
const KIND_TASK_DUE: &str = "task_due";
const KIND_DATE_AHEAD: &str = "date_ahead";
const KIND_DAY_START: &str = "day_start";

/// The kind of the signal a wake-up becomes. A wake-up about an item of a
/// concept speaks with the concept's voice; every other one is `time.*`.
fn signal_kind(wakeup_kind: &str) -> String {
    if wakeup_kind == KIND_TASK_DUE {
        "task.overdue".to_string()
    } else {
        format!("time.{wakeup_kind}")
    }
}

fn wakeup_key(reference: &Value) -> Option<(String, String)> {
    Some((
        reference.get("match_key")?.as_str()?.to_string(),
        reference.get("starts_at")?.as_str()?.to_string(),
    ))
}

/// A look the planner wants to exist.
struct Wanted {
    /// What makes this look this look: planned once, never again while a
    /// wake-up with the same key is pending or has fired.
    key: String,
    due: DateTime<Utc>,
    reason: String,
    /// What the wake-up is about. `key` is added to it.
    reference: Value,
}

/// Bring the wake-ups of one kind in line with what is wanted: plan what is
/// missing, call off what is still ahead and no longer wanted, and leave
/// alone what has fired.
async fn sync_wakeups(
    db: &SqlitePool,
    user_id: &str,
    kind: &str,
    wanted: Vec<Wanted>,
) -> Result<()> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", status, ref_json FROM wakeups
           WHERE user_id = ? AND kind = ? AND status IN ('pending', 'fired')"#,
        user_id,
        kind
    )
    .fetch_all(db)
    .await?;
    let wanted_keys: HashSet<&str> = wanted.iter().map(|wanted| wanted.key.as_str()).collect();
    let mut known = HashSet::new();
    for row in rows {
        let key = row
            .ref_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|reference| Some(reference.get("key")?.as_str()?.to_string()));
        match key {
            Some(key) if wanted_keys.contains(key.as_str()) => {
                known.insert(key);
            }
            // What it was about moved, was done or is gone: the look is off.
            _ if row.status == "pending" => {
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
    for wanted in wanted {
        // The same thing wanted twice (or known already) is planned once.
        if !known.insert(wanted.key.clone()) {
            continue;
        }
        let id = Uuid::new_v4().to_string();
        let due_at = to_rfc3339_utc(wanted.due);
        let mut reference = wanted.reference;
        reference["key"] = json!(wanted.key);
        let ref_json = reference.to_string();
        sqlx::query!(
            "INSERT INTO wakeups (id, user_id, due_at, reason, kind, ref_json, created_by)
             VALUES (?, ?, ?, ?, ?, ?, 'planner')",
            id,
            user_id,
            due_at,
            wanted.reason,
            kind,
            ref_json
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

/// The moment `time` comes on `day` where the user is.
fn local_moment(day: NaiveDate, time: NaiveTime, tz: Tz) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&day.and_time(time))
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
}

/// The looks ahead of the yearly dates of people: a few days before each
/// birthday and each other date, at the start of the user's day.
fn date_looks(
    people: &[people::DatedPerson],
    tz: Tz,
    day_start: NaiveTime,
    now: DateTime<Utc>,
    language: &str,
) -> Vec<Wanted> {
    let today = now.with_timezone(&tz).date_naive();
    let last = today + Duration::days(DATE_LEAD_DAYS + PLANNING_HORIZON_DAYS);
    let mut wanted = Vec::new();
    for person in people {
        for (label, date) in &person.dates {
            let Some(occurrence) = date.next_occurrence(today).filter(|day| *day <= last) else {
                continue;
            };
            let due = local_moment(occurrence - Duration::days(DATE_LEAD_DAYS), day_start, tz)
                .unwrap_or(now)
                .max(now);
            let on = occurrence.format("%Y-%m-%d").to_string();
            let mut reference = json!({
                "concept": "person",
                "person_id": person.id,
                "label": label,
                "date": on,
            });
            if let Some(turns) = date.turns(occurrence) {
                reference["turns"] = json!(turns);
            }
            wanted.push(Wanted {
                // One look per person, date and year.
                key: format!("{}|{}|{}", person.id, label, on),
                due,
                reason: i18n::t_fill(
                    language,
                    i18n::wakeup::COMING_UP_DATE,
                    &[
                        ("name", &person.name),
                        // The birthday is core's own word; any other label
                        // is the provider's.
                        (
                            "label",
                            if label == people::BIRTHDAY {
                                i18n::t(language, i18n::wakeup::BIRTHDAY)
                            } else {
                                label
                            },
                        ),
                        ("date", &i18n::day_and_month(occurrence, language)),
                    ],
                ),
                reference,
            });
        }
    }
    wanted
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
    // What a look is called is read by the user, in their language.
    let language = i18n::user_language(db, user_id).await;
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
    // One row per match key: the same event from two providers is one look.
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
        wanted.push(Wanted {
            key: format!("{}|{}", event.match_key, starts_at),
            due: (start.with_timezone(&Utc) - Duration::minutes(EVENT_LEAD_MINUTES)).max(now),
            reason: i18n::t_fill(
                &language,
                i18n::wakeup::COMING_UP,
                &[("title", &event.title)],
            ),
            reference: json!({ "concept": "event", "match_key": event.match_key, "starts_at": starts_at }),
        });
    }
    sync_wakeups(db, user_id, KIND_EVENT_LEAD, wanted).await?;

    // ── A look when a task passes its due time ───────────────────────────
    let tasks = context_store::query(
        db,
        user_id,
        "task",
        now - Duration::hours(TASK_DUE_LOOKBACK_HOURS),
        now + Duration::days(PLANNING_HORIZON_DAYS),
        500,
    )
    .await?;
    let mut wanted = Vec::new();
    for task in &tasks {
        let Some(due_at) = task.starts_at.as_deref() else {
            continue;
        };
        if task.flag("done") {
            continue;
        }
        let Ok(due) = DateTime::parse_from_rfc3339(due_at) else {
            continue;
        };
        wanted.push(Wanted {
            // The key holds the due time: a task that moves gets a new look.
            key: task.match_key.clone(),
            due: due.with_timezone(&Utc).max(now),
            reason: i18n::t_fill(&language, i18n::wakeup::DUE, &[("title", &task.title)]),
            reference: json!({ "concept": "task", "match_key": task.match_key, "due_at": due_at }),
        });
    }
    sync_wakeups(db, user_id, KIND_TASK_DUE, wanted).await?;

    // ── A look a few days before a birthday or another yearly date ───────
    let day_start = crate::persona::load_or_default(db, user_id)
        .await
        .day_start();
    let dated = people::with_yearly_dates(db, user_id).await?;
    sync_wakeups(
        db,
        user_id,
        KIND_DATE_AHEAD,
        date_looks(&dated, tz, day_start, now, &language),
    )
    .await?;

    // ── The start of the day ─────────────────────────────────────────────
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
            let reason = i18n::t(&language, i18n::wakeup::DAY_START);
            sqlx::query!(
                "INSERT INTO wakeups (id, user_id, due_at, reason, kind, created_by)
                 VALUES (?, ?, ?, ?, ?, 'planner')",
                id,
                user_id,
                due_at,
                reason,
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
        } else if kind == KIND_TASK_DUE {
            // The task as it is stored now. One that was done or is gone in
            // the meantime needs no look.
            let match_key = reference
                .get("match_key")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let item = context_store::by_match_key(db, &user_id, "task", match_key)
                .await?
                .filter(|item| !item.flag("done"));
            let Some(item) = item else {
                sqlx::query!("UPDATE wakeups SET status = 'cancelled' WHERE id = ?", id)
                    .execute(db)
                    .await?;
                continue;
            };
            payload["concept"] = json!("task");
            payload["match_key"] = json!(item.match_key);
            payload["item"] = item.data.clone();
            expires_at = Some(to_rfc3339_utc(now + Duration::hours(24)));
        } else if kind == KIND_DATE_AHEAD {
            // The person as they are known now; someone who is no longer
            // known needs no look.
            let person_id = reference
                .get("person_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let person = sqlx::query!(
                "SELECT name, relation, nickname FROM people WHERE id = ? AND user_id = ?",
                person_id,
                user_id
            )
            .fetch_optional(db)
            .await?;
            let Some(person) = person else {
                sqlx::query!("UPDATE wakeups SET status = 'cancelled' WHERE id = ?", id)
                    .execute(db)
                    .await?;
                continue;
            };
            payload["person_id"] = json!(person_id);
            payload["name"] = json!(person.name);
            payload["nickname"] = json!(person.nickname);
            payload["relation"] = json!(person.relation);
            for field in ["label", "date", "turns"] {
                if let Some(value) = reference.get(field) {
                    payload[field] = value.clone();
                }
            }
            // Worth a look until the day itself is over.
            let day = reference
                .get("date")
                .and_then(Value::as_str)
                .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok());
            if let Some(day) = day {
                let tz = crate::proactive::user_time_zone(db, &user_id).await;
                let midnight = NaiveTime::from_hms_opt(0, 0, 0).unwrap_or_default();
                expires_at = local_moment(day + Duration::days(1), midnight, tz)
                    .map(to_rfc3339_utc)
                    .or(expires_at);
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
                kind: signal_kind(&kind),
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
    use crate::providers::contract::tests::{
        contacts_descriptor, made_up_descriptor, phone_descriptor, reminders_descriptor,
    };
    use crate::providers::ingest::tests::seeded_source;
    use crate::providers::registry;
    use sqlx::Row;

    /// A second provider for the same user.
    async fn another_source(
        db: &SqlitePool,
        user_id: &str,
        descriptor: &Value,
    ) -> registry::Source {
        let (provider_id, validated) =
            registry::store_declaration(db, crate::providers::contract::Origin::Device, descriptor)
                .await
                .unwrap()
                .unwrap();
        let declaration = validated.declaration.unwrap();
        registry::ensure_declared_source(
            db,
            user_id,
            &provider_id,
            &declaration.id,
            "sync",
            &declaration.label.en,
        )
        .await
        .unwrap()
    }

    async fn signals_of(db: &SqlitePool, kind: &str) -> Vec<(String, String, Value)> {
        sqlx::query(
            "SELECT provider_id, title, payload_json FROM signals WHERE kind = ? ORDER BY title",
        )
        .bind(kind)
        .fetch_all(db)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("provider_id"),
                row.get::<String, _>("title"),
                serde_json::from_str(&row.get::<String, _>("payload_json")).unwrap(),
            )
        })
        .collect()
    }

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

    /// The planner works on distinct match keys: the same event from the
    /// phone and from a provider core has never heard of is one look.
    #[tokio::test]
    async fn one_event_from_two_providers_gets_one_look() {
        let db = fixtures::test_db().await;
        let phone = seeded_source(&db, &phone_descriptor()).await;
        let other = another_source(&db, &phone.user_id, &made_up_descriptor()).await;
        ingest(&db, &phone, &phone_descriptor(), &[
            json!({ "id": "1", "title": "Dentist", "start": "2030-05-06T09:00:00Z", "end": "2030-05-06T10:00:00Z" }),
        ]).await;
        ingest(&db, &other, &made_up_descriptor(), &[
            json!({ "ref": "x", "what": "dentist", "window": { "from": "2030-05-06T09:00:00Z", "until": "2030-05-06T10:00:00Z" } }),
            json!({ "ref": "y", "what": "High water", "window": { "from": "2030-05-06T12:00:00Z", "until": "2030-05-06T13:00:00Z" } }),
        ]).await;
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(stored, 3);

        refresh(&db, &phone.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        refresh(&db, &phone.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        let leads = wakeups(&db, "event_lead").await;
        assert_eq!(leads.len(), 2, "{leads:?}");
        assert_eq!(
            leads
                .iter()
                .filter(|(reason, _, _)| reason.to_lowercase().contains("dentist"))
                .count(),
            1
        );

        // One of the two providers loses it: the look stays, as the other
        // still reports the event.
        sqlx::query(
            "UPDATE context_items SET deleted = 1 WHERE source_id = ? AND external_id = '1'",
        )
        .bind(&phone.id)
        .execute(&db)
        .await
        .unwrap();
        refresh(&db, &phone.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        let leads = wakeups(&db, "event_lead").await;
        assert_eq!(leads.len(), 2);
        assert!(leads.iter().all(|(_, _, status)| status == "pending"));
    }

    #[tokio::test]
    async fn a_task_gets_a_look_when_it_passes_its_due_time_unless_it_is_done_by_then() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &reminders_descriptor()).await;
        let user = source.user_id.clone();
        let roofer = json!({ "id": "r1", "list": "Home", "title": "Call the roofer", "due": "2030-05-06T09:00:00Z", "done": false });
        let tulips = json!({ "id": "r2", "list": "Home", "title": "Buy tulips", "due": "2030-05-06T10:00:00Z", "done": false });
        ingest(&db, &source, &reminders_descriptor(), &[
            roofer.clone(),
            tulips.clone(),
            json!({ "id": "r3", "title": "No due time", "done": false }),
            json!({ "id": "r4", "title": "Done already", "due": "2030-05-06T08:00:00Z", "done": true }),
            json!({ "id": "r5", "title": "Missed while away", "due": "2030-05-06T01:00:00Z", "done": false }),
            json!({ "id": "r6", "title": "Overdue for weeks", "due": "2030-04-01T09:00:00Z", "done": false }),
        ]).await;
        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        assert_eq!(
            wakeups(&db, "task_due").await,
            vec![
                // Passed a few hours ago with nobody listening: looked at now.
                (
                    "Due: Missed while away".to_string(),
                    "2030-05-06T06:00:00.000Z".to_string(),
                    "pending".to_string()
                ),
                (
                    "Due: Call the roofer".to_string(),
                    "2030-05-06T09:00:00.000Z".to_string(),
                    "pending".to_string()
                ),
                (
                    "Due: Buy tulips".to_string(),
                    "2030-05-06T10:00:00.000Z".to_string(),
                    "pending".to_string()
                ),
            ]
        );

        // The roofer is called in time; the tulips move to the evening.
        let mut called = roofer.clone();
        called["done"] = json!(true);
        let mut moved = tulips.clone();
        moved["due"] = json!("2030-05-06T18:00:00Z");
        ingest(&db, &source, &reminders_descriptor(), &[called, moved]).await;
        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        let planned = wakeups(&db, "task_due").await;
        let state = |reason: &str, due: &str| {
            planned
                .iter()
                .find(|(found, due_at, _)| found == reason && due_at.starts_with(due))
                .map(|(_, _, status)| status.as_str())
        };
        assert_eq!(
            state("Due: Call the roofer", "2030-05-06T09"),
            Some("cancelled")
        );
        assert_eq!(state("Due: Buy tulips", "2030-05-06T10"), Some("cancelled"));
        assert_eq!(state("Due: Buy tulips", "2030-05-06T18"), Some("pending"));

        // The due time passes: the look is a signal of the concept, raised
        // by time, carrying the task as it is stored now.
        let evening = Utc.with_ymd_and_hms(2030, 5, 6, 18, 0, 0).unwrap();
        fire_due(&db, evening).await.unwrap();
        let overdue = signals_of(&db, "task.overdue").await;
        let titles: Vec<&str> = overdue.iter().map(|(_, title, _)| title.as_str()).collect();
        assert_eq!(titles, vec!["Due: Buy tulips", "Due: Missed while away"]);
        let (provider, _, payload) = &overdue[0];
        assert_eq!(provider, "core:time");
        assert_eq!(payload["concept"], "task");
        assert_eq!(payload["item"]["title"], "Buy tulips");
        assert_eq!(payload["item"]["due_at"], "2030-05-06T18:00:00.000Z");
        assert_eq!(payload["item"]["list"], "Home");
        assert_eq!(payload["item"]["done"], false);
        // Still overdue at the next pass: not planned a second time.
        refresh(&db, &user, chrono_tz::UTC, evening).await.unwrap();
        fire_due(&db, evening + Duration::minutes(1)).await.unwrap();
        assert_eq!(signals_of(&db, "task.overdue").await.len(), 2);
    }

    #[tokio::test]
    async fn a_task_done_between_planning_and_its_due_time_raises_nothing() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &reminders_descriptor()).await;
        let task = json!({ "id": "r1", "title": "Call the roofer", "due": "2030-05-06T09:00:00Z", "done": false });
        ingest(&db, &source, &reminders_descriptor(), &[task.clone()]).await;
        refresh(&db, &source.user_id, chrono_tz::UTC, now())
            .await
            .unwrap();
        let mut done = task;
        done["done"] = json!(true);
        ingest(&db, &source, &reminders_descriptor(), &[done]).await;
        // No planning pass in between: the wake-up is still pending.
        fire_due(&db, Utc.with_ymd_and_hms(2030, 5, 6, 9, 0, 0).unwrap())
            .await
            .unwrap();
        assert!(signals_of(&db, "task.overdue").await.is_empty());
        assert_eq!(wakeups(&db, "task_due").await[0].2, "cancelled");
    }

    fn person(id: &str, name: &str, dates: &[(&str, &str)]) -> people::DatedPerson {
        people::DatedPerson {
            id: id.to_string(),
            name: name.to_string(),
            dates: dates
                .iter()
                .map(|(label, date)| (label.to_string(), people::YearlyDate::parse(date).unwrap()))
                .collect(),
        }
    }

    /// What a look is called is read by the user: it is in their language.
    #[tokio::test]
    async fn the_titles_of_planned_looks_are_in_the_users_language() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let seven = NaiveTime::from_hms_opt(7, 0, 0).unwrap();
        let anna = person(
            "p1",
            "Anna Weber",
            &[("birthday", "05-09"), ("Hochzeitstag", "2015-05-20")],
        );
        let titles = |language: &str| -> Vec<String> {
            date_looks(&[anna.clone()], berlin, seven, now(), language)
                .into_iter()
                .map(|wanted| wanted.reason)
                .collect()
        };
        assert_eq!(
            titles("en"),
            vec![
                "Coming up: Anna Weber — birthday on 9 May",
                // A label that is not core's own stays as the provider wrote it.
                "Coming up: Anna Weber — Hochzeitstag on 20 May",
            ]
        );
        assert_eq!(
            titles("de"),
            vec![
                "Steht an: Anna Weber – Geburtstag am 9. Mai",
                "Steht an: Anna Weber – Hochzeitstag am 20. Mai",
            ]
        );

        // Through the planner, for someone who reads German.
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &reminders_descriptor()).await;
        let user = source.user_id.clone();
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&user)
            .execute(&db)
            .await
            .unwrap();
        ingest(
            &db,
            &source,
            &reminders_descriptor(),
            &[json!({ "id": "r1", "title": "Dachdecker anrufen", "due": "2030-05-06T09:00:00Z", "done": false })],
        )
        .await;
        let calendar = another_source(&db, &user, &phone_descriptor()).await;
        ingest(
            &db,
            &calendar,
            &phone_descriptor(),
            &[json!({ "id": "e1", "title": "Zahnarzt", "start": "2030-05-06T11:00:00Z", "end": "2030-05-06T12:00:00Z" })],
        )
        .await;
        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        let reasons: Vec<String> =
            sqlx::query_scalar("SELECT reason FROM wakeups WHERE user_id = ? ORDER BY reason")
                .bind(&user)
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            reasons,
            vec![
                "Fällig: Dachdecker anrufen",
                "Start in den Tag",
                "Steht an: Zahnarzt",
            ]
        );
        for key in [
            i18n::wakeup::FIRST_LOOK,
            i18n::wakeup::LOOKING_AROUND,
            i18n::wakeup::AFTERNOON,
            i18n::wakeup::CATCH_UP,
        ] {
            assert_ne!(i18n::t("en", key), key, "{key} has no English");
            assert_ne!(
                i18n::t("de", key),
                i18n::t("en", key),
                "{key} has no German"
            );
        }
    }

    /// The birthday planner on its own: which looks it wants, and when.
    #[test]
    fn birthdays_and_other_dates_get_a_look_a_few_days_ahead() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let seven = NaiveTime::from_hms_opt(7, 0, 0).unwrap();
        // Monday 6 May 2030, 08:00 in Berlin.
        let looks =
            |people: &[people::DatedPerson], at: DateTime<Utc>| -> Vec<(String, String, Value)> {
                date_looks(people, berlin, seven, at, "en")
                    .into_iter()
                    .map(|wanted| (wanted.key, to_rfc3339_utc(wanted.due), wanted.reference))
                    .collect()
            };

        // Year unknown: a look three days ahead at the start of the day, no age.
        let anna = person(
            "p1",
            "Anna",
            &[("birthday", "05-12"), ("anniversary", "2015-05-20")],
        );
        let found = looks(&[anna.clone()], now());
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "p1|birthday|2030-05-12");
        assert_eq!(found[0].1, "2030-05-09T05:00:00.000Z");
        assert_eq!(found[0].2["date"], "2030-05-12");
        assert!(found[0].2.get("turns").is_none());
        // Year known: which time round it is.
        assert_eq!(found[1].0, "p1|anniversary|2030-05-20");
        assert_eq!(found[1].1, "2030-05-17T05:00:00.000Z");
        assert_eq!(found[1].2["turns"], 15);

        // Less than three days away — or today: looked at now, once.
        let soon = person("p2", "Ben", &[("birthday", "1990-05-07")]);
        let found = looks(&[soon.clone()], now());
        assert_eq!(found[0].1, to_rfc3339_utc(now()));
        assert_eq!(found[0].2["turns"], 40);
        let today = person("p3", "Carla", &[("birthday", "05-06")]);
        assert_eq!(looks(&[today], now())[0].0, "p3|birthday|2030-05-06");
        // Yesterday's birthday is next year's, and that is too far to plan.
        let passed = person("p4", "Dora", &[("birthday", "05-05")]);
        assert!(looks(&[passed], now()).is_empty());
        let far = person("p5", "Emil", &[("birthday", "09-01")]);
        assert!(looks(&[far], now()).is_empty());

        // 29 February: the 28th in a year without one …
        let leap = person("p6", "Finn", &[("birthday", "2000-02-29")]);
        let february_2030 = Utc.with_ymd_and_hms(2030, 2, 20, 12, 0, 0).unwrap();
        let found = looks(&[leap.clone()], february_2030);
        assert_eq!(found[0].0, "p6|birthday|2030-02-28");
        assert_eq!(found[0].1, "2030-02-25T06:00:00.000Z");
        assert_eq!(found[0].2["turns"], 30);
        // … and the 29th in a leap year.
        let february_2032 = Utc.with_ymd_and_hms(2032, 2, 20, 12, 0, 0).unwrap();
        let found = looks(&[leap], february_2032);
        assert_eq!(found[0].0, "p6|birthday|2032-02-29");
        assert_eq!(found[0].1, "2032-02-26T06:00:00.000Z");
        assert_eq!(found[0].2["turns"], 32);

        // A new year is a new key: no look is planned twice, none is skipped.
        let next_year = Utc.with_ymd_and_hms(2031, 5, 6, 6, 0, 0).unwrap();
        assert_eq!(looks(&[anna], next_year)[0].0, "p1|birthday|2031-05-12");
    }

    #[tokio::test]
    async fn a_birthday_in_three_days_produces_one_wakeup_and_one_signal() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &contacts_descriptor()).await;
        let user = source.user_id.clone();
        ingest(&db, &source, &contacts_descriptor(), &[
            json!({ "id": "c1", "name": "Anna Weber", "nickname": "Anni", "birthday": "1990-05-09",
                    "dates": [ { "label": "anniversary", "date": "06-02" } ] }),
            json!({ "id": "c2", "name": "Ben Okafor", "birthday": "05-10" }),
            json!({ "id": "c3", "name": "Carla Diaz" }),
        ]).await;
        // Ben does not matter to the user at all: no look for him.
        sqlx::query("UPDATE people SET importance = 0 WHERE name = 'Ben Okafor'")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE people SET relation = 'sister' WHERE name = 'Anna Weber'")
            .execute(&db)
            .await
            .unwrap();

        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        refresh(&db, &user, chrono_tz::UTC, now()).await.unwrap();
        // Day start is 07:00; it is 06:00 on the day three days ahead.
        assert_eq!(
            wakeups(&db, "date_ahead").await,
            vec![(
                "Coming up: Anna Weber — birthday on 9 May".to_string(),
                "2030-05-06T07:00:00.000Z".to_string(),
                "pending".to_string()
            )]
        );

        let seven = Utc.with_ymd_and_hms(2030, 5, 6, 7, 0, 0).unwrap();
        fire_due(&db, seven).await.unwrap();
        let ahead = signals_of(&db, "time.date_ahead").await;
        assert_eq!(ahead.len(), 1);
        let (provider, title, payload) = &ahead[0];
        assert_eq!(provider, "core:time");
        assert_eq!(title, "Coming up: Anna Weber — birthday on 9 May");
        assert_eq!(payload["name"], "Anna Weber");
        assert_eq!(payload["relation"], "sister");
        assert_eq!(payload["label"], "birthday");
        assert_eq!(payload["date"], "2030-05-09");
        assert_eq!(payload["turns"], 40);
        let expires: String =
            sqlx::query_scalar("SELECT expires_at FROM signals WHERE kind = 'time.date_ahead'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(expires, "2030-05-10T00:00:00.000Z");

        // Planned once: the days until the birthday bring no second look.
        for day in 6..=9 {
            let at = Utc.with_ymd_and_hms(2030, 5, day, 12, 0, 0).unwrap();
            refresh(&db, &user, chrono_tz::UTC, at).await.unwrap();
            fire_due(&db, at).await.unwrap();
        }
        assert_eq!(signals_of(&db, "time.date_ahead").await.len(), 1);
        assert_eq!(wakeups(&db, "date_ahead").await.len(), 1);

        // Someone who is no longer known loses the looks still ahead.
        let june = Utc.with_ymd_and_hms(2030, 5, 20, 12, 0, 0).unwrap();
        refresh(&db, &user, chrono_tz::UTC, june).await.unwrap();
        assert_eq!(
            wakeups(&db, "date_ahead")
                .await
                .iter()
                .filter(|(_, _, status)| status == "pending")
                .count(),
            1
        );
        sqlx::query("DELETE FROM people WHERE name = 'Anna Weber'")
            .execute(&db)
            .await
            .unwrap();
        refresh(&db, &user, chrono_tz::UTC, june).await.unwrap();
        assert!(
            wakeups(&db, "date_ahead")
                .await
                .iter()
                .all(|(_, _, status)| status != "pending")
        );
    }
}
