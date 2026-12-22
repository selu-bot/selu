//! Briefings: what was held back, told in one go at a few moments of the day.
//!
//! A digest moment is a wake-up like any other. The morning one is the start
//! of the user's day (`planner.rs`); this module plans the others, decides
//! whether a moment has anything in it, and collects what a briefing is made
//! from. Which moments a user gets follows from how readily their Selu speaks
//! up — there is nothing to configure:
//!
//! | `proactivity` | moments                                            |
//! |---------------|----------------------------------------------------|
//! | quiet         | morning                                            |
//! | balanced      | morning; one catch-up a day once three things wait |
//! | eager         | morning and afternoon                              |
//!
//! `briefing_mode` decides whether they happen at all: `never` — no
//! briefings; `when_useful` — only when there is something to say; `always` —
//! a morning briefing every day.

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::persona::Persona;
use crate::proactive::context_store::{self, local_time};
use crate::services::timestamps::to_rfc3339_utc;

/// The wake-up kind of a digest moment other than the morning.
pub const KIND_DIGEST: &str = "digest";
/// The signal kinds that make a run a digest run.
pub const DIGEST_SIGNAL_KINDS: &[&str] = &["time.day_start", "time.digest"];

/// When the afternoon briefing of an eager Selu is due, local time.
const AFTERNOON: (u32, u32) = (15, 0);
/// From this many held things a balanced Selu catches up once a day.
pub const CATCH_UP_FROM: i64 = 3;
/// A catch-up keeps this distance from any other briefing.
const CATCH_UP_GAP_HOURS: i64 = 3;
/// How many held things one briefing is shown.
const MAX_HELD_CARDS: i64 = 15;
const MAX_HELD_SIGNALS: i64 = 40;
const MAX_TODAY: usize = 20;
const MAX_OPEN_LOOPS: i64 = 15;

/// Which digest moments a level of proactivity has besides the morning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moments {
    pub afternoon: bool,
    pub catch_up: bool,
}

pub fn moments(proactivity: &str) -> Moments {
    match proactivity {
        "quiet" => Moments {
            afternoon: false,
            catch_up: false,
        },
        "eager" => Moments {
            afternoon: true,
            catch_up: false,
        },
        _ => Moments {
            afternoon: false,
            catch_up: true,
        },
    }
}

/// The next time the clock shows `time` where the user is.
fn next_local(now: DateTime<Utc>, tz: Tz, time: NaiveTime) -> DateTime<Utc> {
    let mut day = now.with_timezone(&tz).date_naive();
    for _ in 0..3 {
        if let Some(candidate) = tz.from_local_datetime(&day.and_time(time)).earliest() {
            if candidate.with_timezone(&Utc) > now {
                return candidate.with_timezone(&Utc);
            }
        }
        day += Duration::days(1);
    }
    now + Duration::days(1)
}

/// How many things are held back and not yet part of a briefing.
pub async fn held_count(db: &SqlitePool, user_id: &str) -> Result<i64> {
    let cards = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "held!: i64" FROM cards
           WHERE user_id = ? AND decision = 'digest' AND status = 'pending'
             AND digest_card_id IS NULL AND kind <> 'briefing'"#,
        user_id
    )
    .fetch_one(db)
    .await?;
    let signals = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "held!: i64" FROM signals
           WHERE user_id = ? AND status = 'held' AND run_id IS NULL"#,
        user_id
    )
    .fetch_one(db)
    .await?;
    Ok(cards + signals)
}

/// Whether a digest moment has anything in it. `morning` also counts what
/// the day holds.
pub async fn worth_a_look(
    db: &SqlitePool,
    user_id: &str,
    persona: &Persona,
    morning: bool,
    now: DateTime<Utc>,
) -> Result<bool> {
    match persona.briefing_mode.as_str() {
        "never" => return Ok(false),
        "always" if morning => return Ok(true),
        _ => {}
    }
    if held_count(db, user_id).await? > 0 {
        return Ok(true);
    }
    if !morning {
        return Ok(false);
    }
    let today =
        context_store::query(db, user_id, "event", now, now + Duration::hours(24), 1).await?;
    Ok(!today.is_empty())
}

async fn pending_digest(
    db: &SqlitePool,
    user_id: &str,
    moment: &str,
) -> Result<Option<(String, String)>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", due_at FROM wakeups
           WHERE user_id = ? AND kind = ? AND status = 'pending'
             AND json_extract(ref_json, '$.moment') = ?
           ORDER BY due_at LIMIT 1"#,
        user_id,
        KIND_DIGEST,
        moment
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| (row.id, row.due_at)))
}

async fn add_digest(
    db: &SqlitePool,
    user_id: &str,
    moment: &str,
    reason: &str,
    due: DateTime<Utc>,
) -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let due_at = to_rfc3339_utc(due);
    let ref_json = json!({ "moment": moment }).to_string();
    sqlx::query!(
        "INSERT INTO wakeups (id, user_id, due_at, reason, kind, ref_json, created_by)
         VALUES (?, ?, ?, ?, ?, ?, 'planner')",
        id,
        user_id,
        due_at,
        reason,
        KIND_DIGEST,
        ref_json
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn cancel(db: &SqlitePool, wakeup_id: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE wakeups SET status = 'cancelled' WHERE id = ?",
        wakeup_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Keep a user's digest moments in line with their persona. Called from the
/// tick; never calls a model.
pub async fn plan(db: &SqlitePool, user_id: &str, tz: Tz, now: DateTime<Utc>) -> Result<()> {
    let persona = crate::persona::load_or_default(db, user_id).await;
    let wanted = moments(&persona.proactivity);
    let briefings = persona.briefing_mode != "never";
    let language = crate::i18n::user_language(db, user_id).await;

    // ── The afternoon ────────────────────────────────────────────────────
    let afternoon = pending_digest(db, user_id, "afternoon").await?;
    if wanted.afternoon && briefings {
        if afternoon.is_none() {
            let time = NaiveTime::from_hms_opt(AFTERNOON.0, AFTERNOON.1, 0).unwrap_or_default();
            add_digest(
                db,
                user_id,
                "afternoon",
                crate::i18n::t(&language, crate::i18n::wakeup::AFTERNOON),
                next_local(now, tz, time),
            )
            .await?;
        }
    } else if let Some((id, _)) = afternoon {
        cancel(db, &id).await?;
    }

    // ── One catch-up a day ───────────────────────────────────────────────
    if !(wanted.catch_up && briefings) {
        if let Some((id, _)) = pending_digest(db, user_id, "catch_up").await? {
            cancel(db, &id).await?;
        }
        return Ok(());
    }
    if held_count(db, user_id).await? < CATCH_UP_FROM {
        return Ok(());
    }
    let policy = crate::proactive::delivery::Policy::for_persona(&persona);
    let local = now.with_timezone(&tz);
    use chrono::Timelike;
    if policy.in_quiet_hours(local.hour() * 60 + local.minute()) {
        return Ok(());
    }
    // Not twice a day, and not right after (or right before) another briefing.
    let gap = Duration::hours(CATCH_UP_GAP_HOURS);
    let day_ago = to_rfc3339_utc(now - Duration::hours(24));
    let recent = to_rfc3339_utc(now - gap);
    let soon = to_rfc3339_utc(now + gap);
    let blocked = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM wakeups
           WHERE user_id = ? AND status IN ('pending', 'fired') AND (
                 (kind = 'digest' AND json_extract(ref_json, '$.moment') = 'catch_up' AND due_at >= ?)
              OR (kind IN ('digest', 'day_start') AND due_at >= ? AND due_at <= ?))"#,
        user_id,
        day_ago,
        recent,
        soon
    )
    .fetch_one(db)
    .await?;
    if blocked == 0 {
        add_digest(
            db,
            user_id,
            "catch_up",
            crate::i18n::t(&language, crate::i18n::wakeup::CATCH_UP),
            now,
        )
        .await?;
    }
    Ok(())
}

/// What a briefing is made from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Material {
    /// Cards that were held back: (title, body).
    pub held_cards: Vec<(String, String)>,
    /// Things that were kept for the briefing without a closer look.
    pub held_signals: Vec<HeldSignal>,
    /// What the next 24 hours hold, as lines.
    pub today: Vec<String>,
    /// What is pending between the user and their Selu, as lines: only what
    /// a look of the Selu's own has not been shown before
    /// (`open_loops::for_unprompted_look`).
    pub open_loops: Vec<String>,
    /// The points behind those lines, to mark them once the look is over.
    pub open_loop_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeldSignal {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub reported_by: String,
    pub reason: Option<String>,
    /// Marked private with no model on the user's own machine: counted,
    /// never shown.
    pub unread: bool,
}

impl Material {
    /// The lines of the briefing material, for inside the data fence.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.held_cards.is_empty() {
            out.push_str("\nCards that were held back and not yet announced:\n");
            for (title, body) in &self.held_cards {
                out.push_str(&format!("- {title}: {body}\n"));
            }
        }
        let (unread, readable): (Vec<&HeldSignal>, Vec<&HeldSignal>) =
            self.held_signals.iter().partition(|signal| signal.unread);
        if !unread.is_empty() {
            let mut places: Vec<(&str, usize)> = Vec::new();
            for signal in &unread {
                match places
                    .iter_mut()
                    .find(|(place, _)| *place == signal.reported_by)
                {
                    Some((_, count)) => *count += 1,
                    None => places.push((&signal.reported_by, 1)),
                }
            }
            out.push_str(
                "\nNot read by anyone — the user wants these read only by a model on their own \
                 machine, and there is none. You do not know what they say; tell the user how many \
                 came in and from where:\n",
            );
            for (place, count) in places {
                out.push_str(&format!("- {count} from {place}\n"));
            }
        }
        if !readable.is_empty() {
            out.push_str("\nKept for this briefing without a closer look:\n");
            for signal in readable {
                out.push_str(&format!(
                    "- {} · reported by {} · kind {}{}\n",
                    signal.title,
                    signal.reported_by,
                    signal.kind,
                    signal
                        .reason
                        .as_deref()
                        .map(|reason| format!(" · kept because: {reason}"))
                        .unwrap_or_default()
                ));
            }
        }
        if !self.today.is_empty() {
            out.push_str("\nThe next 24 hours:\n");
            for line in &self.today {
                out.push_str(&format!("- {line}\n"));
            }
        }
        if !self.open_loops.is_empty() {
            out.push_str("\nPending between the user and you:\n");
            for line in &self.open_loops {
                out.push_str(&format!("- {line}\n"));
            }
        }
        out
    }
}

/// Collect what a briefing is made from right now.
pub async fn material(
    db: &SqlitePool,
    user_id: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> Result<Material> {
    let held_cards = sqlx::query!(
        "SELECT title, body_md FROM cards
         WHERE user_id = ? AND decision = 'digest' AND status = 'pending'
           AND digest_card_id IS NULL AND kind <> 'briefing'
         ORDER BY importance DESC, created_at DESC LIMIT ?",
        user_id,
        MAX_HELD_CARDS
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|row| (row.title, row.body_md))
    .collect();

    let held_signals = sqlx::query!(
        r#"SELECT g.id as "id!", g.kind, g.title, g.provider_id, g.reason, g.sensitivity,
                  s.name AS "source_name?"
           FROM signals g LEFT JOIN sources s ON s.id = g.source_id
           WHERE g.user_id = ? AND g.status = 'held' AND g.run_id IS NULL
           ORDER BY COALESCE(g.score, 0) DESC, g.received_at DESC LIMIT ?"#,
        user_id,
        MAX_HELD_SIGNALS
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .collect::<Vec<_>>();
    let may_read_private = held_signals.iter().all(|row| row.sensitivity != "private")
        || crate::proactive::triage::private_readable(db).await;
    let held_signals = held_signals
        .into_iter()
        .map(|row| {
            let unread = row.sensitivity == "private" && !may_read_private;
            HeldSignal {
                id: row.id,
                kind: row.kind,
                // What nobody may read is not carried around either.
                title: if unread { String::new() } else { row.title },
                reported_by: row.source_name.unwrap_or(row.provider_id),
                reason: row.reason,
                unread,
            }
        })
        .collect();

    let around = surroundings(db, user_id, tz, now).await?;
    Ok(Material {
        held_cards,
        held_signals,
        ..around
    })
}

/// What lies ahead and what is pending — a look around without anything
/// that was held back.
pub async fn surroundings(
    db: &SqlitePool,
    user_id: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> Result<Material> {
    let today = context_store::query(
        db,
        user_id,
        "event",
        now,
        now + Duration::hours(24),
        MAX_TODAY,
    )
    .await?
    .into_iter()
    .map(|item| {
        let when = item
            .starts_at
            .as_deref()
            .and_then(|at| local_time(at, tz))
            .unwrap_or_default();
        format!("{when} · {} (reported by {})", item.title, item.source_name)
    })
    .collect();

    // Each pending point is put before a look of the Selu's own once.
    let pending =
        crate::proactive::open_loops::for_unprompted_look(db, user_id, now, MAX_OPEN_LOOPS).await?;
    let open_loop_ids = pending.iter().map(|point| point.id.clone()).collect();
    let open_loops = pending
        .into_iter()
        .map(|point| {
            let due = point
                .due_at
                .as_deref()
                .and_then(|at| local_time(at, tz))
                .map(|at| format!(" · due {at}"))
                .unwrap_or_default();
            format!("{} · {}{due}", point.kind, point.title)
        })
        .collect();

    Ok(Material {
        today,
        open_loops,
        open_loop_ids,
        ..Material::default()
    })
}

/// A digest run looked at these held signals: they are not kept any longer.
pub async fn close_signals(
    db: &SqlitePool,
    run_id: &str,
    signals: &[HeldSignal],
    reason: &str,
) -> Result<()> {
    for signal in signals {
        sqlx::query!(
            "UPDATE signals SET status = 'handled', run_id = ?, reason = ?
             WHERE id = ? AND status = 'held' AND run_id IS NULL",
            run_id,
            reason,
            signal.id
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

/// What a wake-up's payload says about its digest moment.
pub fn moment_of(reference: &Value) -> &str {
    reference
        .get("moment")
        .and_then(Value::as_str)
        .unwrap_or("morning")
}

#[cfg(test)]
mod tests;
