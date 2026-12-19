//! Retention: what core keeps only for a while, and what goes with a skill.
//!
//! **Items.** Signals are working material, so they go after the period
//! (30 days unless `SELU__RETENTION_DAYS` says otherwise). Items a source
//! reported as gone are removed for good a day later.
//!
//! **What was made from them.** A card, an entry of "What I did", a
//! question and a notification quote what a skill or a phone reported.
//! That text does not outlive the items (`purge_derived`):
//!
//! - a card that rests on something from outside is removed — with its
//!   place in the Selu chat, its events and what was stored to notify
//!   about it;
//! - an entry of "What I did" stays, as the record that something
//!   happened, and loses its text: it says what kind of thing it was, in
//!   the tool's own words where there are any, never what was said;
//! - a question that was answered keeps who decided what and when, and
//!   loses the call it was about;
//! - what the Selu read while it took a look (its notebook), stored
//!   notifications and the journal of events go by age.
//!
//! **A skill a person parts with** (`wipe`): everything above that rests on
//! that skill's content goes at once, whatever its age, together with the
//! skill's items and what the Selu noticed in them.
//!
//! **One card or one entry** can be removed by the person it belongs to
//! (`remove_card`, `remove_entry`).
//!
//! What "rests on" means is written down when a text is (see `origins`).

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::SqlitePool;

use super::{ASKED, DID, FAILED, HELD, STAYED_QUIET, TOLD, UNDONE, origins};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// How long what came from outside is kept when nothing else is set.
pub const DEFAULT_DAYS: i64 = 30;
const REMOVED_ITEM_HOURS: i64 = 24;
const FINISHED_POLL_HOURS: i64 = 24;

/// On the events stream: a card is gone for good, as `{ "card_id": … }`.
/// A client drops it from every list and takes its notification away.
pub const EVENT_CARD_REMOVED: &str = "card.removed";
/// On the events stream: an entry of "What I did" is gone for good, as
/// `{ "entry_id": … }`.
pub const EVENT_ENTRY_REMOVED: &str = "activity.removed";

/// The events whose payload repeats a card, an entry or a question.
const QUOTING_EVENTS: &[&str] = &[
    "card.created",
    "card.updated",
    "activity.created",
    "activity.updated",
    "approval.requested",
    "approval.decided",
];

/// How many days what came from outside is kept.
pub fn days(config: &crate::config::AppConfig) -> i64 {
    config
        .retention_days
        .filter(|days| *days >= 1)
        .unwrap_or(DEFAULT_DAYS)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Purged {
    pub signals: u64,
    pub context_items: u64,
}

/// One pass over the items. A signal nobody has judged yet is never removed
/// here: it is held or judged first, whatever its age.
pub async fn purge(db: &SqlitePool, now: DateTime<Utc>, days: i64) -> Result<Purged> {
    let signals_before = to_rfc3339_utc(now - Duration::days(days));
    let signals = sqlx::query!(
        "DELETE FROM signals
         WHERE received_at < ? AND status IN ('dropped', 'held', 'handled')",
        signals_before
    )
    .execute(db)
    .await?
    .rows_affected();
    let items_before = to_rfc3339_utc(now - Duration::hours(REMOVED_ITEM_HOURS));
    let context_items = sqlx::query!(
        "DELETE FROM context_items WHERE deleted = 1 AND observed_at < ?",
        items_before
    )
    .execute(db)
    .await?
    .rows_affected();
    // A poll is one background job; its record is of no use a day later.
    let polls_before = to_rfc3339_utc(now - Duration::hours(FINISHED_POLL_HOURS));
    sqlx::query!(
        "DELETE FROM jobs
         WHERE kind = ? AND updated_at < ?
           AND status IN ('succeeded', 'failed', 'interrupted', 'cancelled')",
        crate::providers::watch::JOB_KIND,
        polls_before
    )
    .execute(db)
    .await?;
    Ok(Purged {
        signals,
        context_items,
    })
}

/// What a pass or a wipe took away.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Removed {
    /// Cards removed for good.
    pub cards: u64,
    /// Entries of "What I did" that lost their text.
    pub entries: u64,
    /// Questions that lost the call they were about.
    pub questions: u64,
}

impl Removed {
    pub fn anything(&self) -> bool {
        self.cards + self.entries + self.questions > 0
    }
}

// ── One card ─────────────────────────────────────────────────────────────────

/// Remove one card for good: the card, its place in the Selu chat, the
/// events that repeated it, and what was stored to notify about it. A
/// question that waited on it runs out; the questions on it lose their
/// call; entries of "What I did" about it stay and lose their text. Tells
/// every open client (`card.removed`). Returns `false` when the person has
/// no such card.
pub async fn remove_card(state: &AppState, user_id: &str, card_id: &str) -> Result<bool> {
    let removed = take_card(state, user_id, card_id, true).await?;
    if removed {
        // What counts as waiting, and what the widgets show, changed.
        crate::notifications::widgets::content_changed(state, user_id);
        crate::notifications::badge::changed(state, user_id);
    }
    Ok(removed)
}

async fn take_card(state: &AppState, user_id: &str, card_id: &str, announce: bool) -> Result<bool> {
    let db = &state.db;
    let Some(signal_ids) = sqlx::query_scalar!(
        "SELECT signal_ids FROM cards WHERE id = ? AND user_id = ?",
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(false);
    };
    let now = to_rfc3339_utc(Utc::now());

    // A question that still waits on it can no longer be answered.
    sqlx::query!(
        "UPDATE approvals SET expires_at = ? WHERE user_id = ? AND card_id = ? AND status = 'pending'",
        now,
        user_id,
        card_id
    )
    .execute(db)
    .await?;
    crate::services::approvals::expire_due(state, Utc::now()).await?;
    let questions: Vec<String> = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM approvals WHERE user_id = ? AND card_id = ?"#,
        user_id,
        card_id
    )
    .fetch_all(db)
    .await?;
    strip_questions(db, user_id, &questions).await?;
    let entries: Vec<String> = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM activity_log
           WHERE user_id = ? AND card_id = ? AND text_removed_at IS NULL"#,
        user_id,
        card_id
    )
    .fetch_all(db)
    .await?;
    // They no longer lead to it either: there is nothing to show.
    sqlx::query!(
        "UPDATE activity_log SET card_id = NULL WHERE user_id = ? AND card_id = ?",
        user_id,
        card_id
    )
    .execute(db)
    .await?;
    strip_entries(state, user_id, &entries, announce).await?;

    let mut tx = db.begin().await?;
    sqlx::query!("DELETE FROM messages WHERE card_id = ?", card_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query!(
        "DELETE FROM conversation_events
         WHERE user_id = ?1
           AND ((event_type IN ('card.created', 'card.updated') AND entity_id = ?2)
             OR (event_type = 'conversation.changed'
                 AND json_extract(payload_json, '$.card_id') = ?2))",
        user_id,
        card_id
    )
    .execute(&mut *tx)
    .await?;
    // Nothing is sent about it any more, and what was sent is not kept.
    sqlx::query!(
        "UPDATE notification_outbox
         SET payload_enc = '',
             status = CASE status WHEN 'queued' THEN 'dropped' ELSE status END,
             last_error = CASE status WHEN 'queued' THEN 'card.removed' ELSE last_error END
         WHERE user_id = ? AND card_id = ?",
        user_id,
        card_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "UPDATE cards SET digest_card_id = NULL WHERE digest_card_id = ?",
        card_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM recall_index WHERE item_type = 'card' AND item_id = ? AND user_id = ?",
        card_id,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    // What its items say became of them names the card; and what core
    // reported about it afterwards (what became of its question) repeats it.
    sqlx::query!(
        "UPDATE signals SET reason = NULL, recall_json = NULL
         WHERE user_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        user_id,
        signal_ids
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM signals
         WHERE user_id = ?1 AND status IN ('dropped', 'held', 'handled')
           AND json_extract(payload_json, '$.card_id') = ?2",
        user_id,
        card_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM content_origins WHERE what = 'card' AND row_id = ?",
        card_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM cards WHERE id = ? AND user_id = ?",
        card_id,
        user_id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // Every client drops it, and a phone takes its notification away.
    let published = async {
        let (_, thread_id) = crate::notifications::outbox::main_thread(db, user_id).await?;
        state
            .conversation_events
            .publish(
                db,
                user_id,
                &thread_id,
                None,
                EVENT_CARD_REMOVED,
                Some(card_id),
                json!({ "card_id": card_id }),
            )
            .await
    };
    if let Err(error) = published.await {
        tracing::warn!(card_id, "Could not say that a card is gone: {error:#}");
    }
    Ok(true)
}

// ── Entries of "What I did" ──────────────────────────────────────────────────

/// What an entry says once its text is gone: what kind of thing happened,
/// with what was done in the tool's own words where the entry has them.
fn stripped(kind: &str, plain: Option<&str>, de: bool) -> Option<String> {
    let what = plain.unwrap_or(if de { "etwas" } else { "something" });
    Some(match (kind, de) {
        (TOLD, false) => "Told you something".to_string(),
        (TOLD, true) => "Dir etwas erzählt".to_string(),
        (HELD, false) => "Kept something for your next briefing".to_string(),
        (HELD, true) => "Etwas für deinen nächsten Überblick aufgehoben".to_string(),
        (STAYED_QUIET, false) => {
            "Looked at something and saw nothing you needed to know".to_string()
        }
        (STAYED_QUIET, true) => {
            "Etwas angesehen und nichts gefunden, das du wissen musstest".to_string()
        }
        // The same openings entries about actions have always had, so that
        // whatever is said about them later ("Taken back: …") still reads.
        (DID, false) => format!("Done: {what}"),
        (DID, true) => format!("Erledigt: {what}"),
        (ASKED, false) => format!("Asked you: {what}"),
        (ASKED, true) => format!("Dich gefragt: {what}"),
        (UNDONE, false) => format!("Taken back: {what}"),
        (UNDONE, true) => format!("Rückgängig gemacht: {what}"),
        (FAILED, false) => format!("Didn't work: {what}"),
        (FAILED, true) => format!("Hat nicht geklappt: {what}"),
        // Everything else is in core's own words already; only its reason
        // may quote something.
        _ => return None,
    })
}

/// Entries stay as the record that something happened and lose what they
/// quoted: the summary says what kind of thing it was, the reason goes, and
/// so does the way to take it back — it holds what the skill handed over,
/// and it is not offered for something nobody can read any more. Returns
/// how many entries that were.
async fn strip_entries(
    state: &AppState,
    user_id: &str,
    entry_ids: &[String],
    announce: bool,
) -> Result<u64> {
    if entry_ids.is_empty() {
        return Ok(0);
    }
    let db = &state.db;
    let de = crate::i18n::user_language(db, user_id)
        .await
        .starts_with("de");
    let now = to_rfc3339_utc(Utc::now());
    let mut done = 0;
    for entry_id in entry_ids {
        let Some(row) = sqlx::query!(
            "SELECT kind, plain FROM activity_log
             WHERE id = ? AND user_id = ? AND text_removed_at IS NULL",
            entry_id,
            user_id
        )
        .fetch_optional(db)
        .await?
        else {
            continue;
        };
        let summary = stripped(&row.kind, row.plain.as_deref(), de);
        sqlx::query!(
            "UPDATE activity_log
             SET summary = COALESCE(?, summary), why = NULL, undo_json = NULL, text_removed_at = ?
             WHERE id = ? AND user_id = ?",
            summary,
            now,
            entry_id,
            user_id
        )
        .execute(db)
        .await?;
        sqlx::query!(
            "DELETE FROM conversation_events
             WHERE user_id = ? AND event_type IN ('activity.created', 'activity.updated')
               AND entity_id = ?",
            user_id,
            entry_id
        )
        .execute(db)
        .await?;
        if announce {
            super::announce(state, user_id, entry_id, super::EVENT_UPDATED).await;
        }
        done += 1;
    }
    Ok(done)
}

/// Remove one entry of "What I did" for good, because the person it
/// belongs to said so. Tells every open client (`activity.removed`).
/// Returns `false` when they have no such entry.
pub async fn remove_entry(state: &AppState, user_id: &str, entry_id: &str) -> Result<bool> {
    let db = &state.db;
    let mut tx = db.begin().await?;
    let removed = sqlx::query!(
        "DELETE FROM activity_log WHERE id = ? AND user_id = ?",
        entry_id,
        user_id
    )
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !removed {
        return Ok(false);
    }
    sqlx::query!(
        "DELETE FROM conversation_events
         WHERE user_id = ? AND event_type IN ('activity.created', 'activity.updated')
           AND entity_id = ?",
        user_id,
        entry_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM content_origins WHERE what = 'activity' AND row_id = ?",
        entry_id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let published = async {
        let (_, thread_id) = crate::notifications::outbox::main_thread(db, user_id).await?;
        state
            .conversation_events
            .publish(
                db,
                user_id,
                &thread_id,
                None,
                EVENT_ENTRY_REMOVED,
                Some(entry_id),
                json!({ "entry_id": entry_id }),
            )
            .await
    };
    if let Err(error) = published.await {
        tracing::warn!(entry_id, "Could not say that an entry is gone: {error:#}");
    }
    Ok(true)
}

// ── Questions ────────────────────────────────────────────────────────────────

/// Questions that were answered keep who decided what and when — that is
/// what "just do it" is counted from — and lose the call they were about:
/// its arguments, the draft and what it answered, whom it reached, and
/// what the tool said. One that still waits is left alone. Returns how
/// many that were.
async fn strip_questions(db: &SqlitePool, user_id: &str, approval_ids: &[String]) -> Result<u64> {
    let now = to_rfc3339_utc(Utc::now());
    let mut done = 0;
    for approval_id in approval_ids {
        let stripped = sqlx::query!(
            "UPDATE approvals
             SET args_json = '{}', summary = tool_label, result_json = NULL,
                 draft_field = NULL, draft_answers = NULL, draft_max_chars = NULL,
                 recipient_key = NULL, recipient_name = NULL, text_removed_at = ?
             WHERE id = ? AND user_id = ? AND status <> 'pending' AND text_removed_at IS NULL",
            now,
            approval_id,
            user_id
        )
        .execute(db)
        .await?
        .rows_affected();
        if stripped == 0 {
            continue;
        }
        done += 1;
        sqlx::query!(
            "DELETE FROM conversation_events
             WHERE user_id = ? AND event_type IN ('approval.requested', 'approval.decided')
               AND entity_id = ?",
            user_id,
            approval_id
        )
        .execute(db)
        .await?;
        // The notification that asked carried the question in words.
        sqlx::query!(
            "UPDATE notification_outbox
             SET payload_enc = '',
                 status = CASE status WHEN 'queued' THEN 'dropped' ELSE status END
             WHERE user_id = ? AND collapse_id = ?",
            user_id,
            approval_id
        )
        .execute(db)
        .await?;
    }
    Ok(done)
}

// ── A skill a person parts with ──────────────────────────────────────────────

/// A person disconnected a skill, lost it, or it was uninstalled: what its
/// content left behind for them goes at once. `provider_id` is the skill's
/// provider (`skill:<capability id>`).
///
/// Cards that rest on it are removed, entries of "What I did" that rest on
/// it lose their text, questions about it run out and lose their call. Its
/// items, what the Selu knows from them and noticed in them, and what the
/// Selu read on its own looks go too. Nobody else's is touched.
pub async fn wipe(state: &AppState, user_id: &str, provider_id: &str) -> Result<Removed> {
    let db = &state.db;
    let now = Utc::now();
    let now_text = to_rfc3339_utc(now);
    let mut removed = Removed::default();

    // Questions about it that still wait run out now.
    sqlx::query!(
        "UPDATE approvals SET expires_at = ?1
         WHERE user_id = ?2 AND status = 'pending' AND id IN (
             SELECT row_id FROM content_origins
             WHERE user_id = ?2 AND what = 'approval' AND provider_id = ?3)",
        now_text,
        user_id,
        provider_id
    )
    .execute(db)
    .await?;
    crate::services::approvals::expire_due(state, now).await?;

    for card_id in resting_on(db, user_id, origins::CARD, provider_id).await? {
        if take_card(state, user_id, &card_id, true).await? {
            removed.cards += 1;
        }
    }
    let entries = resting_on(db, user_id, origins::ACTIVITY, provider_id).await?;
    removed.entries = strip_entries(state, user_id, &entries, true).await?;
    let questions = resting_on(db, user_id, origins::APPROVAL, provider_id).await?;
    removed.questions = strip_questions(db, user_id, &questions).await?;

    // Its items, what is known from them, and what was noticed in them.
    sqlx::query!(
        "DELETE FROM signals WHERE user_id = ? AND provider_id = ?",
        user_id,
        provider_id
    )
    .execute(db)
    .await?;
    sqlx::query!(
        "DELETE FROM context_items
         WHERE user_id = ?1 AND source_id IN (
             SELECT id FROM sources WHERE user_id = ?1 AND provider_id = ?2)",
        user_id,
        provider_id
    )
    .execute(db)
    .await?;
    sqlx::query!(
        "DELETE FROM agent_memories
         WHERE user_id = ? AND source = 'observed'
           AND json_extract(origin_json, '$.provider_id') = ?",
        user_id,
        provider_id
    )
    .execute(db)
    .await?;
    // What the Selu read on its own looks holds the items in full; which
    // look read what is not kept apart, so all of it goes.
    sqlx::query!(
        "DELETE FROM messages WHERE thread_id IN (
             SELECT id FROM threads WHERE user_id = ? AND thread_kind = 'notebook')",
        user_id
    )
    .execute(db)
    .await?;
    sqlx::query!(
        "DELETE FROM content_origins
         WHERE user_id = ? AND provider_id = ? AND what = 'run'",
        user_id,
        provider_id
    )
    .execute(db)
    .await?;

    if removed.cards > 0 {
        crate::notifications::widgets::content_changed(state, user_id);
        crate::notifications::badge::changed(state, user_id);
        wake_phones(state, user_id).await;
    }
    tracing::info!(
        user_id,
        provider_id,
        cards = removed.cards,
        entries = removed.entries,
        questions = removed.questions,
        "Removed what a skill's content left behind"
    );
    Ok(removed)
}

/// `wipe` for everyone: the skill is gone from this Selu.
pub async fn wipe_for_everyone(state: &AppState, provider_id: &str) -> Result<()> {
    let people: Vec<String> = sqlx::query_scalar!(
        r#"SELECT DISTINCT user_id as "user_id!" FROM (
               SELECT user_id FROM content_origins WHERE provider_id = ?1
               UNION SELECT user_id FROM signals WHERE provider_id = ?1)"#,
        provider_id
    )
    .fetch_all(&state.db)
    .await?;
    for user_id in people {
        wipe(state, &user_id, provider_id).await?;
    }
    Ok(())
}

async fn resting_on(
    db: &SqlitePool,
    user_id: &str,
    what: &str,
    provider_id: &str,
) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT row_id as "row_id!" FROM content_origins
           WHERE user_id = ? AND what = ? AND provider_id = ?"#,
        user_id,
        what,
        provider_id
    )
    .fetch_all(db)
    .await?)
}

/// Ask the person's phones to come and see what changed: an app that is
/// not open learns that cards are gone, and takes their notifications
/// away. Whether a phone wakes is up to the phone.
async fn wake_phones(state: &AppState, user_id: &str) {
    let phones = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND push_token IS NOT NULL AND push_token <> ''"#,
        user_id
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    for device_id in phones {
        if let Err(error) =
            crate::notifications::sync_hint::request(state, user_id, &device_id).await
        {
            tracing::warn!(device_id, "Could not ask a phone to sync: {error:#}");
        }
    }
}

// ── By age ───────────────────────────────────────────────────────────────────

/// One pass over what was made from items: whatever is older than the
/// period loses what it quoted (see the module's head). Nothing is said to
/// open clients about entries — a list read again shows them as they are
/// now — but every removed card is announced, so that phones drop it.
pub async fn purge_derived(state: &AppState, now: DateTime<Utc>) -> Result<Removed> {
    let db = &state.db;
    let before = to_rfc3339_utc(now - Duration::days(days(&state.config)));
    let mut removed = Removed::default();

    let cards = sqlx::query!(
        r#"SELECT c.id as "id!", c.user_id FROM cards c
           WHERE c.created_at < ?
             AND EXISTS (SELECT 1 FROM content_origins o WHERE o.what = 'card' AND o.row_id = c.id)
           ORDER BY c.created_at"#,
        before
    )
    .fetch_all(db)
    .await?;
    let mut people: Vec<String> = Vec::new();
    for card in cards {
        if take_card(state, &card.user_id, &card.id, false).await? {
            removed.cards += 1;
            if !people.contains(&card.user_id) {
                people.push(card.user_id);
            }
        }
    }
    for user_id in &people {
        crate::notifications::widgets::content_changed(state, user_id);
        crate::notifications::badge::changed(state, user_id);
    }

    let entries = sqlx::query!(
        r#"SELECT e.id as "id!", e.user_id FROM activity_log e
           WHERE e.created_at < ? AND e.text_removed_at IS NULL
             AND EXISTS (SELECT 1 FROM content_origins o
                         WHERE o.what = 'activity' AND o.row_id = e.id)
           ORDER BY e.user_id"#,
        before
    )
    .fetch_all(db)
    .await?;
    for entry in entries {
        removed.entries += strip_entries(state, &entry.user_id, &[entry.id], false).await?;
    }

    // Every question that was answered: the call it was about is content,
    // whoever's tool it was.
    let questions = sqlx::query!(
        r#"SELECT id as "id!", user_id FROM approvals
           WHERE created_at < ? AND status <> 'pending' AND text_removed_at IS NULL"#,
        before
    )
    .fetch_all(db)
    .await?;
    for question in questions {
        removed.questions += strip_questions(db, &question.user_id, &[question.id]).await?;
    }

    // What was stored to notify, once it is no longer waiting to be sent.
    sqlx::query!(
        "UPDATE notification_outbox SET payload_enc = ''
         WHERE created_at < ? AND status <> 'queued' AND payload_enc <> ''",
        before
    )
    .execute(db)
    .await?;
    // The journal of events repeats cards, entries and questions in full.
    let quoting = serde_json::to_string(QUOTING_EVENTS)?;
    sqlx::query!(
        "DELETE FROM conversation_events
         WHERE created_at < ?1
           AND (event_type IN (SELECT value FROM json_each(?2))
             OR (event_type = 'conversation.changed'
                 AND json_extract(payload_json, '$.source') = 'card'))",
        before,
        quoting
    )
    .execute(db)
    .await?;
    // What the Selu read on its own looks: the items in full.
    sqlx::query!(
        "DELETE FROM messages
         WHERE datetime(created_at) < datetime(?)
           AND thread_id IN (SELECT id FROM threads WHERE thread_kind = 'notebook')",
        before
    )
    .execute(db)
    .await?;
    // What a phone was asked to do, once it is settled.
    sqlx::query!(
        "UPDATE device_commands
         SET args_json = '{}', summary = '', result_json = NULL, undo_json = NULL
         WHERE created_at < ? AND state IN ('done', 'failed', 'expired', 'cancelled')
           AND args_json <> '{}'",
        before
    )
    .execute(db)
    .await?;
    // A look that left nothing behind needs no record of what it rested on.
    sqlx::query!(
        "DELETE FROM content_origins
         WHERE what = 'run' AND row_id IN (
             SELECT id FROM conversation_runs WHERE created_at < ?)",
        before
    )
    .execute(db)
    .await?;
    Ok(removed)
}

#[cfg(test)]
mod tests;
