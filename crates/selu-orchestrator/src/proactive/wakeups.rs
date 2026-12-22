//! Wake-ups: moments the Selu looks again, or tells the user what they asked
//! to be told. A wake-up is a row with a due time and a reason; nothing here
//! is a schedule the user configures. "Remind me at five" and "I'll check
//! tomorrow whether the parcel moved" are the same mechanism.
//!
//! * A **reminder** (`kind = 'reminder'`) is something the user asked to be
//!   told at a time they chose. Core tells them itself at that time, with no
//!   model in between: it is punctual, costs nothing and cannot be lost to an
//!   unreachable AI service.
//! * Every other wake-up becomes a `time.*` signal when it is due and takes
//!   the ordinary path to a look by the Selu (`planner::fire_due`).
//! * A wake-up with a `recurrence` plans its next occurrence when it fires.
//! * The floor: when nothing made the Selu look for some waking hours and
//!   something is pending or ahead, it looks around once. This is the only
//!   heartbeat, and it is internal.

use anyhow::Result;
use chrono::{DateTime, Duration, Timelike, Utc};
use chrono_tz::Tz;
use cron::Schedule as CronSchedule;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::str::FromStr;
use uuid::Uuid;

use crate::proactive::cards::{self, Proposal};
use crate::proactive::delivery::{self, Decision, Route};
use crate::proactive::{context_store, open_loops, user_time_zone};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The user asked to be told something at this time.
pub const KIND_REMINDER: &str = "reminder";
/// The Selu wants to look at something again.
pub const KIND_RECHECK: &str = "recheck";
/// Nothing made the Selu look for a while.
pub const KIND_LOOK_AROUND: &str = "look_around";

/// A phone was connected and has sent what it shares for the first time.
pub const KIND_FIRST_LOOK: &str = "first_look";

/// Hours of waking time without a look after which the Selu looks around.
/// `None`: never.
pub fn look_around_after_hours(proactivity: &str) -> Option<i64> {
    match proactivity {
        "eager" => Some(3),
        "balanced" => Some(6),
        _ => None,
    }
}

// ── Cron helpers ─────────────────────────────────────────────────────────────

/// Adjust the day-of-week field from standard cron convention (0=Sun..6=Sat)
/// to the `cron` crate's convention (1=Sun..7=Sat).
///
/// The 6-field format is: second minute hour day-of-month month day-of-week.
/// This function increments each numeric weekday value by 1 in the last field.
fn adjust_weekday_field(cron_expr: &str) -> Result<String> {
    let fields: Vec<&str> = cron_expr.split_whitespace().collect();
    if fields.len() != 6 {
        anyhow::bail!(
            "Expected 6-field cron expression, got {}: '{}'",
            fields.len(),
            cron_expr
        );
    }

    let dow = fields[5];

    // Wildcard needs no adjustment
    if dow == "*" || dow == "?" {
        return Ok(cron_expr.to_string());
    }

    // Process comma-separated parts (e.g. "1,3,5" or "1-5,0")
    let adjusted_parts: Vec<String> = dow
        .split(',')
        .map(|part| adjust_dow_part(part))
        .collect::<Result<Vec<_>>>()?;

    let adjusted_dow = adjusted_parts.join(",");
    Ok(format!(
        "{} {} {} {} {} {}",
        fields[0], fields[1], fields[2], fields[3], fields[4], adjusted_dow
    ))
}

/// Adjust a single day-of-week part: a number, range (e.g. "1-5"), or step (e.g. "*/2").
fn adjust_dow_part(part: &str) -> Result<String> {
    // Step expressions like */2 or 1-5/2
    if let Some((base, step)) = part.split_once('/') {
        let adjusted_base = if base == "*" {
            "*".to_string()
        } else {
            adjust_dow_part(base)?
        };
        return Ok(format!("{}/{}", adjusted_base, step));
    }

    // Range like 1-5
    if let Some((start, end)) = part.split_once('-') {
        let s: u8 = start
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid weekday: {}", start))?;
        let e: u8 = end
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid weekday: {}", end))?;
        return Ok(format!("{}-{}", shift_dow(s), shift_dow(e)));
    }

    // Single number
    let n: u8 = part
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid weekday: {}", part))?;
    Ok(shift_dow(n).to_string())
}

/// Map standard weekday (0/7=Sun, 1=Mon..6=Sat) to crate weekday (1=Sun..7=Sat).
fn shift_dow(n: u8) -> u8 {
    match n {
        0 | 7 => 1, // Sunday
        1..=6 => n + 1,
        _ => n + 1, // let the crate reject out-of-range values
    }
}

/// Parse a cron expression, accepting either the familiar five-field format
/// (minute hour day-of-month month day-of-week) or the scheduler's native
/// six-field format with seconds. Five-field input runs at second zero.
fn parse_cron(cron_expr: &str) -> Result<CronSchedule> {
    let fields: Vec<&str> = cron_expr.split_whitespace().collect();
    let normalized = if fields.len() == 5 {
        format!("0 {}", fields.join(" "))
    } else {
        fields.join(" ")
    };
    let adjusted = adjust_weekday_field(&normalized)?;
    CronSchedule::from_str(&adjusted)
        .map_err(|e| anyhow::anyhow!("Invalid cron expression '{}': {}", cron_expr, e))
}

/// Compute the next run time for a cron expression in the schedule's timezone,
/// returning the result as UTC. Nonexistent spring-forward wall times are
/// skipped by the cron iterator. During fall-back, wall times that have already
/// occurred are skipped so an ambiguous local occurrence runs only once.
pub fn compute_next_run(
    cron_expr: &str,
    timezone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    let tz: chrono_tz::Tz = timezone
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid timezone: {}", timezone))?;
    let schedule = parse_cron(cron_expr)?;
    let local_after = after.with_timezone(&tz);
    let local_wall_after = local_after.naive_local();

    let next_local = schedule
        .after(&local_after)
        .find(|candidate| candidate.naive_local() > local_wall_after)
        .ok_or_else(|| anyhow::anyhow!("No future occurrence for cron '{}'", cron_expr))?;

    Ok(next_local.with_timezone(&Utc))
}

/// Validate that a cron expression is parseable.
pub fn validate_cron(cron_expr: &str) -> Result<()> {
    parse_cron(cron_expr)?;
    Ok(())
}

// ── Planning ─────────────────────────────────────────────────────────────────

/// A wake-up to plan.
#[derive(Debug, Clone)]
pub struct NewWakeup<'a> {
    pub due: DateTime<Utc>,
    /// What to look at — or, for a reminder, the words the user is told.
    pub reason: &'a str,
    pub kind: &'a str,
    /// A cron expression in the user's local time, for something that repeats.
    pub recurrence: Option<&'a str>,
    /// `planner`, `selu` or `user_request`.
    pub created_by: &'a str,
    /// The open loop this wake-up belongs to.
    pub loop_id: Option<&'a str>,
    /// More words for a reminder's card.
    pub detail: Option<&'a str>,
}

pub async fn schedule(db: &SqlitePool, user_id: &str, wakeup: &NewWakeup<'_>) -> Result<String> {
    if let Some(recurrence) = wakeup.recurrence {
        validate_cron(recurrence)?;
    }
    let id = Uuid::new_v4().to_string();
    let due_at = to_rfc3339_utc(wakeup.due);
    let reason: String = wakeup.reason.trim().chars().take(300).collect();
    let ref_json = json!({
        "loop_id": wakeup.loop_id,
        "detail": wakeup.detail.map(|detail| detail.trim().chars().take(1000).collect::<String>()),
    })
    .to_string();
    sqlx::query!(
        "INSERT INTO wakeups (id, user_id, due_at, reason, kind, ref_json, recurrence, created_by)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        due_at,
        reason,
        wakeup.kind,
        ref_json,
        wakeup.recurrence,
        wakeup.created_by
    )
    .execute(db)
    .await?;
    Ok(id)
}

/// Call off every wake-up that is still ahead for an open loop.
pub async fn cancel_for_loop(db: &SqlitePool, user_id: &str, loop_id: &str) -> Result<u64> {
    let cancelled = sqlx::query!(
        "UPDATE wakeups SET status = 'cancelled'
         WHERE user_id = ? AND status = 'pending' AND json_extract(ref_json, '$.loop_id') = ?",
        user_id,
        loop_id
    )
    .execute(db)
    .await?
    .rows_affected();
    Ok(cancelled)
}

/// A wake-up that repeats fired: plan the next time. Returns whether one
/// was planned.
pub async fn plan_next_occurrence(
    db: &SqlitePool,
    user_id: &str,
    fired: &FiredWakeup,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(recurrence) = fired.recurrence.as_deref() else {
        return Ok(false);
    };
    let tz = user_time_zone(db, user_id).await;
    let next = match compute_next_run(recurrence, tz.name(), now) {
        Ok(next) => next,
        Err(error) => {
            tracing::warn!(
                user_id,
                "A repeating wake-up could not be planned again: {error:#}"
            );
            return Ok(false);
        }
    };
    let id = Uuid::new_v4().to_string();
    let due_at = to_rfc3339_utc(next);
    sqlx::query!(
        "INSERT INTO wakeups (id, user_id, due_at, reason, kind, ref_json, recurrence, created_by)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        due_at,
        fired.reason,
        fired.kind,
        fired.ref_json,
        fired.recurrence,
        fired.created_by
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// What is needed of a wake-up that fired to plan its next occurrence.
#[derive(Debug, Clone)]
pub struct FiredWakeup {
    pub reason: String,
    pub kind: String,
    pub ref_json: Option<String>,
    pub recurrence: Option<String>,
    pub created_by: String,
}

// ── Reminders: told by core, at the time the user chose ─────────────────────

fn reminder_why(language: &str) -> &'static str {
    if language.starts_with("de") {
        "Du hast mich gebeten, dich daran zu erinnern."
    } else {
        "You asked me to remind you of this."
    }
}

/// Tell the user every reminder that is due. No model is involved.
pub async fn deliver_due_reminders(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let db = &state.db;
    let due_until = to_rfc3339_utc(now);
    let rows = sqlx::query!(
        r#"SELECT id as "id!", user_id, reason, kind, ref_json, recurrence, created_by FROM wakeups
           WHERE status = 'pending' AND kind = ? AND due_at <= ? ORDER BY due_at LIMIT 100"#,
        KIND_REMINDER,
        due_until
    )
    .fetch_all(db)
    .await?;
    let mut told = 0;
    for row in rows {
        // Claimed first, so a reminder is never told twice.
        let claimed = sqlx::query!(
            "UPDATE wakeups SET status = 'fired' WHERE id = ? AND status = 'pending'",
            row.id
        )
        .execute(db)
        .await?
        .rows_affected();
        if claimed == 0 {
            continue;
        }
        let user_id = row.user_id;
        let reference: Value = row
            .ref_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or(Value::Null);
        let language = crate::i18n::user_language(db, &user_id).await;
        let title: String = row.reason.chars().take(120).collect();
        let proposal = Proposal {
            kind: "heads_up".to_string(),
            body_md: reference
                .get("detail")
                .and_then(Value::as_str)
                .filter(|detail| !detail.trim().is_empty())
                .unwrap_or(&row.reason)
                .to_string(),
            title,
            why: reminder_why(&language).to_string(),
            topic_key: format!("reminder:{}", row.id),
            importance: 90,
            urgency: "now".to_string(),
            actions: Vec::new(),
        };
        // The policy is asked like for any card; it lets through what the
        // user asked for at a time they chose.
        let policy = delivery::Policy::for_user(db, &user_id).await;
        let moment = delivery::DeliveryState {
            user_request: true,
            ..delivery::DeliveryState::default()
        };
        let Route::Card { decision, .. } = delivery::route(&proposal, &moment, &policy) else {
            continue;
        };
        let card =
            cards::insert(db, &user_id, &proposal, decision.as_str(), None, None, &[]).await?;
        crate::activity::card_decided(state, &user_id, &card, None, None, false).await;
        crate::notifications::outbox::announce(state, &user_id, &card, decision).await;
        debug_assert_eq!(decision, Decision::Notify);

        let fired = FiredWakeup {
            reason: row.reason,
            kind: row.kind,
            ref_json: row.ref_json,
            recurrence: row.recurrence,
            created_by: row.created_by,
        };
        let repeats = plan_next_occurrence(db, &user_id, &fired, now).await?;
        // A one-off reminder that was told is no longer pending.
        if let (false, Some(loop_id)) = (repeats, reference.get("loop_id").and_then(Value::as_str))
        {
            open_loops::close(db, &user_id, loop_id, "done").await?;
        }
        told += 1;
    }
    Ok(told)
}

// ── The floor ────────────────────────────────────────────────────────────────

/// Plan a look around when nothing made the Selu look for some waking hours
/// and there is something pending or ahead. Returns whether one was planned.
pub async fn plan_look_around(
    db: &SqlitePool,
    user_id: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> Result<bool> {
    let persona = crate::persona::load_or_default(db, user_id).await;
    let Some(hours) = look_around_after_hours(&persona.proactivity) else {
        return Ok(false);
    };
    let local = now.with_timezone(&tz);
    if delivery::Policy::for_persona(&persona).in_quiet_hours(local.hour() * 60 + local.minute()) {
        return Ok(false);
    }
    let since = to_rfc3339_utc(now - Duration::hours(hours));
    let looked = sqlx::query_scalar!(
        r#"SELECT (SELECT COUNT(*) FROM conversation_runs
                    WHERE user_id = ? AND mode = 'proactive' AND created_at >= ?)
                + (SELECT COUNT(*) FROM wakeups
                    WHERE user_id = ? AND kind IN (?, ?) AND status IN ('pending', 'fired') AND due_at >= ?)
                  as "looked!: i64""#,
        user_id,
        since,
        user_id,
        KIND_LOOK_AROUND,
        KIND_FIRST_LOOK,
        since
    )
    .fetch_one(db)
    .await?;
    if looked > 0 {
        return Ok(false);
    }
    // With nothing pending and nothing ahead there is nothing to look around at.
    // Pending is what such a look has not been shown yet: each point once.
    let pending = open_loops::for_unprompted_look(db, user_id, now, 1).await?;
    if pending.is_empty()
        && context_store::query(db, user_id, "event", now, now + Duration::hours(24), 1)
            .await?
            .is_empty()
    {
        return Ok(false);
    }
    schedule(
        db,
        user_id,
        &NewWakeup {
            due: now,
            reason: crate::i18n::t(
                &crate::i18n::user_language(db, user_id).await,
                crate::i18n::wakeup::LOOKING_AROUND,
            ),
            kind: KIND_LOOK_AROUND,
            recurrence: None,
            created_by: "planner",
            loop_id: None,
            detail: None,
        },
    )
    .await?;
    Ok(true)
}

/// Plan the first look after a phone was connected: once per device, when
/// it has sent what it shares in full for the first time. The look takes the
/// normal path — it is a wake-up like any other, and whether the user is
/// told anything is decided as always. Returns whether one was planned.
pub async fn plan_first_look(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let now_text = to_rfc3339_utc(now);
    let first = sqlx::query!(
        "UPDATE devices SET first_look_at = ?
         WHERE id = ? AND user_id = ? AND first_look_at IS NULL",
        now_text,
        device_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    schedule(
        db,
        user_id,
        &NewWakeup {
            due: now,
            reason: crate::i18n::t(&language, crate::i18n::wakeup::FIRST_LOOK),
            kind: KIND_FIRST_LOOK,
            recurrence: None,
            created_by: "planner",
            loop_id: None,
            detail: None,
        },
    )
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_next_run_utc() {
        // "Every day at 06:45" in UTC
        let cron = "0 45 6 * * *";
        let after = chrono::NaiveDate::from_ymd_opt(2026, 3, 3)
            .unwrap()
            .and_hms_opt(7, 0, 0)
            .unwrap()
            .and_utc();

        let next = compute_next_run(cron, "UTC", after).unwrap();
        // Should be 2026-03-04 06:45:00 UTC (next day since 07:00 > 06:45)
        assert_eq!(
            next.format("%Y-%m-%d %H:%M").to_string(),
            "2026-03-04 06:45"
        );
    }

    #[test]
    fn test_compute_next_run_with_timezone() {
        // "Every day at 06:45" in Europe/Berlin (UTC+1 in winter)
        let cron = "0 45 6 * * *";
        let after = chrono::NaiveDate::from_ymd_opt(2026, 1, 15)
            .unwrap()
            .and_hms_opt(4, 0, 0)
            .unwrap()
            .and_utc(); // 04:00 UTC = 05:00 Berlin

        let next = compute_next_run(cron, "Europe/Berlin", after).unwrap();
        // 06:45 Berlin = 05:45 UTC in winter (CET = UTC+1)
        assert_eq!(
            next.format("%Y-%m-%d %H:%M").to_string(),
            "2026-01-15 05:45"
        );
    }

    #[test]
    fn test_validate_cron_valid() {
        assert!(validate_cron("45 6 * * 1-5").is_ok());
        assert!(validate_cron("0 45 6 * * 1-5").is_ok());
        assert!(validate_cron("0 0 */2 * * *").is_ok());
    }

    #[test]
    fn test_five_field_cron_matches_six_field_cron() {
        let after = chrono::NaiveDate::from_ymd_opt(2026, 4, 17)
            .unwrap()
            .and_hms_opt(22, 0, 0)
            .unwrap()
            .and_utc();
        assert_eq!(
            compute_next_run("0 21 * * 1-5", "UTC", after).unwrap(),
            compute_next_run("0 0 21 * * 1-5", "UTC", after).unwrap(),
        );
    }

    #[test]
    fn test_validate_cron_invalid() {
        assert!(validate_cron("not a cron").is_err());
        assert!(validate_cron("").is_err());
    }

    #[test]
    fn test_compute_next_run_skips_dst_gap() {
        let after = DateTime::parse_from_rfc3339("2026-03-07T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = compute_next_run("0 30 2 * * *", "America/New_York", after).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-03-09T06:30:00+00:00");
    }

    #[test]
    fn test_compute_next_run_does_not_repeat_dst_overlap() {
        let first_occurrence = DateTime::parse_from_rfc3339("2026-11-01T05:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = compute_next_run("0 30 1 * * *", "America/New_York", first_occurrence).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-11-02T06:30:00+00:00");
    }

    #[test]
    fn test_weekday_cron_1_to_5_means_monday_to_friday() {
        // 0 0 21 * * 1-5 = weekdays at 21:00
        // After Friday 2026-04-17 22:00 UTC, next should be Monday 2026-04-20
        let cron = "0 0 21 * * 1-5";
        let after = chrono::NaiveDate::from_ymd_opt(2026, 4, 17)
            .unwrap()
            .and_hms_opt(22, 0, 0)
            .unwrap()
            .and_utc();

        let next = compute_next_run(cron, "UTC", after).unwrap();
        // Must be Monday 2026-04-20, NOT Sunday 2026-04-19
        assert_eq!(
            next.format("%Y-%m-%d %H:%M %A").to_string(),
            "2026-04-20 21:00 Monday"
        );
    }
}

#[cfg(test)]
mod flow_tests;
