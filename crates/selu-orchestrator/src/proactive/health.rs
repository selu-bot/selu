//! Making silence visible.
//!
//! A Selu that stays quiet because nothing is worth telling and one that
//! stays quiet because it stopped seeing anything look the same from the
//! outside. This module finds the second kind and says so, once, in plain
//! words, on a card (and so on the phone): something it watches cannot be
//! read for hours, something it watches is not being looked at any more,
//! what came in waits because nothing can judge it, or the looking itself
//! has stopped.
//!
//! It runs in a task of its own, apart from the engine's tick, so that a
//! tick that hangs is one of the things it can notice. A link that ended
//! is not its business: `providers/connection.rs` tells that the moment it
//! happens.

use anyhow::Result;
use chrono::{DateTime, Duration, Timelike, Utc};
use sqlx::SqlitePool;

use crate::notifications::outbox;
use crate::proactive::cards::{self, OPEN_STATES, Proposal};
use crate::proactive::delivery::{Decision, Policy};
use crate::proactive::user_time_zone;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// How long something may fail to be read before the person is told.
pub const FAILING_HOURS: i64 = 6;
/// How far behind its planned look a watch may fall.
pub const OVERDUE_HOURS: i64 = 3;
/// How long something may wait to be judged.
pub const WAITING_HOURS: i64 = 2;
/// How long the engine may go without a pass.
pub const STILL_MINUTES: i64 = 15;
/// The same trouble is not told again within this many days.
pub const TELL_AGAIN_DAYS: i64 = 7;

const BEAT_KEY: &str = "proactive_tick_at";

/// One thing that keeps the Selu from seeing or judging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// Something watched could not be read for [`FAILING_HOURS`].
    CannotRead { source_id: String, name: String },
    /// Something watched was not looked at although its time came.
    NotLookedAt { source_id: String, name: String },
    /// Things that came in wait because nothing judged them.
    CannotJudge { waiting: i64 },
    /// The engine made no pass for [`STILL_MINUTES`].
    Stopped,
}

impl Trouble {
    /// The topic of its card: one card per trouble, however long it lasts.
    pub fn topic(&self) -> String {
        match self {
            Self::CannotRead { source_id, .. } => format!("health:read:{source_id}"),
            Self::NotLookedAt { source_id, .. } => format!("health:look:{source_id}"),
            Self::CannotJudge { .. } => "health:judge".to_string(),
            Self::Stopped => "health:stopped".to_string(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::CannotRead { .. } => "health.cannot_read",
            Self::NotLookedAt { .. } => "health.not_looked_at",
            Self::CannotJudge { .. } => "health.cannot_judge",
            Self::Stopped => "health.stopped",
        }
    }

    /// Title, body and why, in the person's language.
    pub fn words(&self, language: &str) -> (String, String, String) {
        let name = match self {
            Self::CannotRead { name, .. } | Self::NotLookedAt { name, .. } => name.as_str(),
            _ => "",
        };
        let waiting = match self {
            Self::CannotJudge { waiting } => waiting.to_string(),
            _ => String::new(),
        };
        let fill = |part: &str| {
            crate::i18n::t_fill(
                language,
                &format!("{}.{part}", self.key()),
                &[("name", name), ("count", &waiting)],
            )
        };
        (
            fill("title"),
            fill("body"),
            crate::i18n::t(language, "health.why").to_string(),
        )
    }
}

/// The engine says it made a pass. Called from its tick.
pub async fn beat(db: &SqlitePool, now: DateTime<Utc>) {
    let at = to_rfc3339_utc(now);
    if let Err(error) = sqlx::query!(
        "INSERT OR REPLACE INTO instance_meta (key, value) VALUES (?, ?)",
        BEAT_KEY,
        at
    )
    .execute(db)
    .await
    {
        tracing::warn!("Could not note the engine's pass: {error:#}");
    }
}

/// What is wrong for one person right now. Pure reading.
pub async fn find(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<Vec<Trouble>> {
    let mut found = Vec::new();
    let now_text = to_rfc3339_utc(now);

    let failing_since = to_rfc3339_utc(now - Duration::hours(FAILING_HOURS));
    let failing = sqlx::query!(
        r#"SELECT id as "id!", name FROM sources
           WHERE user_id = ? AND mode IN ('watch', 'listen') AND enabled = 1 AND stopped_by_user = 0
             AND first_failed_at IS NOT NULL AND first_failed_at <= ?
           ORDER BY first_failed_at"#,
        user_id,
        failing_since
    )
    .fetch_all(db)
    .await?;
    for row in failing {
        found.push(Trouble::CannotRead {
            source_id: row.id,
            name: row.name,
        });
    }

    // A watch whose time came long ago and that neither failed nor rests:
    // nobody is looking at it.
    let overdue_since = to_rfc3339_utc(now - Duration::hours(OVERDUE_HOURS));
    let overdue = sqlx::query!(
        r#"SELECT id as "id!", name FROM sources
           WHERE user_id = ? AND mode = 'watch' AND enabled = 1 AND stopped_by_user = 0
             AND pace <> 'rest' AND first_failed_at IS NULL
             AND (paused_until IS NULL OR paused_until <= ?)
             AND next_poll_at IS NOT NULL AND next_poll_at <= ?
           ORDER BY next_poll_at"#,
        user_id,
        now_text,
        overdue_since
    )
    .fetch_all(db)
    .await?;
    for row in overdue {
        found.push(Trouble::NotLookedAt {
            source_id: row.id,
            name: row.name,
        });
    }

    let waiting_since = to_rfc3339_utc(now - Duration::hours(WAITING_HOURS));
    let waiting = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM signals
           WHERE user_id = ? AND status = 'new' AND received_at <= ?"#,
        user_id,
        waiting_since
    )
    .fetch_one(db)
    .await?;
    if waiting > 0 {
        found.push(Trouble::CannotJudge { waiting });
    }

    let beat: Option<String> =
        sqlx::query_scalar!("SELECT value FROM instance_meta WHERE key = ?", BEAT_KEY)
            .fetch_optional(db)
            .await?;
    let still_since = to_rfc3339_utc(now - Duration::minutes(STILL_MINUTES));
    // No beat at all is a server that has only just started.
    if beat.is_some_and(|beat| beat <= still_since) {
        // One sentence says it all then: the rest follows from it.
        return Ok(vec![Trouble::Stopped]);
    }
    Ok(found)
}

async fn open_card(db: &SqlitePool, user_id: &str, topic: &str) -> Result<Option<String>> {
    let open = serde_json::to_string(OPEN_STATES)?;
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM cards
           WHERE user_id = ? AND topic_key = ? AND status IN (SELECT value FROM json_each(?))
           ORDER BY created_at DESC LIMIT 1"#,
        user_id,
        topic,
        open
    )
    .fetch_optional(db)
    .await?)
}

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub told: usize,
    pub put_away: usize,
}

/// Look at every person who has something watched; tell each new trouble
/// once and put the card of a trouble that is over away.
pub async fn run(state: &AppState, now: DateTime<Utc>) -> Result<Report> {
    let db = &state.db;
    let users: Vec<String> = sqlx::query_scalar!(
        r#"SELECT DISTINCT user_id as "user_id!" FROM sources WHERE mode IN ('watch', 'listen')"#
    )
    .fetch_all(db)
    .await?;
    let mut report = Report::default();
    for user_id in users {
        let troubles = find(db, &user_id, now).await?;
        let topics: Vec<String> = troubles.iter().map(Trouble::topic).collect();

        // What is over needs no card any more.
        let open = serde_json::to_string(OPEN_STATES)?;
        let stale = sqlx::query!(
            r#"SELECT id as "id!", topic_key FROM cards
               WHERE user_id = ? AND topic_key LIKE 'health:%'
                 AND status IN (SELECT value FROM json_each(?))"#,
            user_id,
            open
        )
        .fetch_all(db)
        .await?;
        for card in stale {
            if topics.contains(&card.topic_key) {
                continue;
            }
            if cards::mark_acted(db, &user_id, &card.id).await? {
                report.put_away += 1;
                if let Some(card) = cards::get(db, &user_id, &card.id).await? {
                    outbox::publish_card(state, &user_id, "card.updated", &card).await;
                }
            }
        }

        if troubles.is_empty() {
            continue;
        }
        // Not at night: it is told when the person's day begins.
        let tz = user_time_zone(db, &user_id).await;
        let local = now.with_timezone(&tz);
        if Policy::for_user(db, &user_id)
            .await
            .in_quiet_hours(local.hour() * 60 + local.minute())
        {
            continue;
        }
        let language: String =
            sqlx::query_scalar!("SELECT language FROM users WHERE id = ?", user_id)
                .fetch_optional(db)
                .await?
                .unwrap_or_else(|| "en".to_string());
        let told_since = to_rfc3339_utc(now - Duration::days(TELL_AGAIN_DAYS));
        for trouble in troubles {
            let topic = trouble.topic();
            let told_lately = sqlx::query_scalar!(
                r#"SELECT COUNT(*) as "n!: i64" FROM cards
                   WHERE user_id = ? AND topic_key = ? AND created_at >= ?"#,
                user_id,
                topic,
                told_since
            )
            .fetch_one(db)
            .await?;
            if told_lately > 0 || open_card(db, &user_id, &topic).await?.is_some() {
                continue;
            }
            let (title, body_md, why) = trouble.words(&language);
            let proposal = Proposal {
                kind: "heads_up".to_string(),
                title,
                body_md,
                why,
                topic_key: topic,
                importance: 85,
                urgency: "today".to_string(),
                actions: Vec::new(),
            };
            let card = cards::insert(
                db,
                &user_id,
                &proposal,
                Decision::Notify.as_str(),
                None,
                None,
                &[],
            )
            .await?;
            // Which trouble, never what it is called: the log is read by
            // whoever runs the server.
            tracing::warn!(user_id = %user_id, trouble = trouble.key(), "Told the person that something is not working");
            outbox::announce(state, &user_id, &card, Decision::Notify).await;
            report.told += 1;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
