//! The notification outbox.
//!
//! A card that is to reach the user is written here first — one row per way
//! out — and sent from here, so a restart or a relay that is down for a
//! moment loses nothing. The text is encrypted at rest and only read at send
//! time.

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Row, SqlitePool};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::thread as thread_mgr;
use crate::devices::registry as devices;
use crate::notifications::relay::{DevicePush, RelayOutcome};
use crate::proactive::cards::{self, Card};
use crate::proactive::deliberate::{PROACTIVE_AGENT, home_pipe};
use crate::proactive::delivery::{Decision, POLICY};
use crate::state::AppState;

/// A notification is tried this often before it is given up.
pub const MAX_ATTEMPTS: i64 = 5;
/// The first retry waits this long; every further one twice as long.
const RETRY_BASE_SECONDS: i64 = 30;
/// A notification that could not be sent for this long is no longer news.
const MAX_AGE_MINUTES: i64 = 60;
/// The longest text a notification carries; the card itself has the rest.
const MAX_BODY_CHARS: usize = 240;

const CHANNEL_APNS_ALERT: &str = "apns_alert";

/// What a notification says. Stored encrypted.
#[derive(Debug, Serialize, Deserialize)]
struct Payload {
    title: String,
    body: String,
}

fn shorten(text: &str, max_chars: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Put a new card where the user finds it: always in their Selu chat, and —
/// when the delivery policy decided to interrupt — into the outbox.
///
/// Nothing here may fail the run that proposed the card: the card exists, so
/// problems are logged and the rest carries on.
pub async fn announce(state: &AppState, user_id: &str, card: &Card, decision: Decision) {
    if let Err(e) = post_to_main_thread(state, user_id, card).await {
        warn!(card_id = %card.id, "Could not add the card to the chat: {e:#}");
    }
    if !decision.interrupts() {
        return;
    }
    match enqueue(state, user_id, card).await {
        Ok(0) => debug!(card_id = %card.id, "No way to notify; the card waits to be seen"),
        Ok(_) => {
            let state = state.clone();
            tokio::spawn(async move { drain(&state).await });
        }
        Err(e) => warn!(card_id = %card.id, "Could not queue the notification: {e:#}"),
    }
}

/// The card as an assistant message in the user's one `main` thread.
async fn post_to_main_thread(state: &AppState, user_id: &str, card: &Card) -> Result<()> {
    let db = &state.db;
    let pipe_id = home_pipe(db, user_id).await?;
    let thread_id =
        thread_mgr::find_or_create_singleton_thread(db, &pipe_id, user_id, PROACTIVE_AGENT, "main")
            .await?;
    let session_id: String = sqlx::query_scalar("SELECT session_id FROM threads WHERE id = ?")
        .bind(&thread_id)
        .fetch_one(db)
        .await
        .context("read the main thread")?;
    let message_id = Uuid::new_v4().to_string();
    let content = format!("**{}**\n\n{}", card.title, card.body_md);
    let created_at = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    sqlx::query(
        "INSERT INTO messages (id, pipe_id, session_id, thread_id, role, content, card_id, created_at)
         VALUES (?, ?, ?, ?, 'assistant', ?, ?, ?)",
    )
    .bind(&message_id)
    .bind(&pipe_id)
    .bind(&session_id)
    .bind(&thread_id)
    .bind(&content)
    .bind(&card.id)
    .bind(&created_at)
    .execute(db)
    .await
    .context("store the card message")?;
    sqlx::query("UPDATE cards SET thread_message_id = ? WHERE id = ?")
        .bind(&message_id)
        .bind(&card.id)
        .execute(db)
        .await?;
    state
        .conversation_events
        .publish(
            db,
            user_id,
            &thread_id,
            None,
            "conversation.changed",
            Some(&thread_id),
            json!({ "source": "card", "card_id": card.id }),
        )
        .await?;
    Ok(())
}

/// Write one outbox row per way out. Returns how many were written.
async fn enqueue(state: &AppState, user_id: &str, card: &Card) -> Result<usize> {
    let db = &state.db;
    if !crate::services::system_updates::push_notifications_enabled(state).await {
        return Ok(0);
    }
    let targets = devices::push_targets(db, user_id).await?;
    if targets.is_empty() {
        return Ok(0);
    }
    let pipe_id = home_pipe(db, user_id).await?;
    let payload = serde_json::to_vec(&Payload {
        title: shorten(&card.title, 120),
        body: shorten(&card.body_md, MAX_BODY_CHARS),
    })?;
    let interruption = if card.importance >= POLICY.critical_from {
        "time-sensitive"
    } else {
        "active"
    };
    for target in &targets {
        sqlx::query(
            "INSERT INTO notification_outbox
                 (id, user_id, device_id, channel, pipe_id, card_id, category, interruption,
                  collapse_id, thread_key, payload_enc)
             VALUES (?, ?, ?, ?, ?, ?, 'SELU_CARD', ?, ?, 'cards', ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id)
        .bind(&target.device_id)
        .bind(CHANNEL_APNS_ALERT)
        .bind(&pipe_id)
        .bind(&card.id)
        .bind(interruption)
        .bind(&card.id)
        .bind(state.credentials.encrypt_raw(&payload)?)
        .execute(db)
        .await?;
    }
    Ok(targets.len())
}

/// When a queued row may be tried again.
fn due_at(created_at: DateTime<Utc>, attempts: i64) -> DateTime<Utc> {
    if attempts <= 0 {
        return created_at;
    }
    let factor = 1i64 << (attempts.min(10) - 1);
    // 30 s, 1 min, 2 min, 4 min after the previous try — counted from when
    // the row was written: 30 s, 90 s, 3.5 min, 7.5 min.
    created_at + Duration::seconds(RETRY_BASE_SECONDS * (2 * factor - 1))
}

/// What became of one attempt.
enum Attempt {
    Sent,
    /// Try again later; a stable code says why.
    Retry(&'static str),
    /// Never going to work; a stable code says why.
    GiveUp(&'static str),
}

struct Queued {
    id: String,
    user_id: String,
    device_id: Option<String>,
    channel: String,
    pipe_id: Option<String>,
    card_id: Option<String>,
    payload_enc: String,
    attempts: i64,
    created_at: String,
}

/// Send what is due. Called right after a card is queued and every 30
/// seconds from `main.rs`; one pass at a time.
pub async fn drain(state: &AppState) {
    let _guard = state.outbox_lock.lock().await;
    if let Err(e) = drain_at(state, Utc::now()).await {
        warn!("Notification outbox pass failed: {e:#}");
    }
}

async fn drain_at(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    let db = &state.db;
    let rows = sqlx::query(
        "SELECT id, user_id, device_id, channel, pipe_id, card_id, payload_enc, attempts, created_at
         FROM notification_outbox WHERE status = 'queued' ORDER BY created_at, id LIMIT 50",
    )
    .fetch_all(db)
    .await?;
    for row in rows {
        let queued = Queued {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            device_id: row.try_get("device_id")?,
            channel: row.try_get("channel")?,
            pipe_id: row.try_get("pipe_id")?,
            card_id: row.try_get("card_id")?,
            payload_enc: row.try_get("payload_enc")?,
            attempts: row.try_get("attempts")?,
            created_at: row.try_get("created_at")?,
        };
        let created_at = DateTime::parse_from_rfc3339(&queued.created_at)
            .map(|at| at.with_timezone(&Utc))
            .unwrap_or(now);
        if now - created_at > Duration::minutes(MAX_AGE_MINUTES) {
            finish(db, &queued.id, "dropped", Some("outbox.too_old")).await?;
            continue;
        }
        if due_at(created_at, queued.attempts) > now {
            continue;
        }
        match send(state, &queued).await {
            Attempt::Sent => {
                finish(db, &queued.id, "sent", None).await?;
                if let Some(card_id) = &queued.card_id {
                    cards::mark_delivered(db, card_id).await?;
                }
            }
            Attempt::GiveUp(code) => finish(db, &queued.id, "dropped", Some(code)).await?,
            Attempt::Retry(code) => {
                let attempts = queued.attempts + 1;
                let status = if attempts >= MAX_ATTEMPTS {
                    "failed"
                } else {
                    "queued"
                };
                sqlx::query(
                    "UPDATE notification_outbox SET attempts = ?, last_error = ?, status = ? WHERE id = ?",
                )
                .bind(attempts)
                .bind(code)
                .bind(status)
                .bind(&queued.id)
                .execute(db)
                .await?;
            }
        }
    }
    Ok(())
}

async fn finish(db: &SqlitePool, id: &str, status: &str, code: Option<&str>) -> Result<()> {
    sqlx::query(
        "UPDATE notification_outbox
         SET status = ?, last_error = ?,
             sent_at = CASE WHEN ? = 'sent' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE sent_at END
         WHERE id = ?",
    )
    .bind(status)
    .bind(code)
    .bind(status)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

async fn send(state: &AppState, queued: &Queued) -> Attempt {
    // The card may have been dealt with while the row waited.
    if let Some(card_id) = &queued.card_id {
        match cards::get(&state.db, &queued.user_id, card_id).await {
            Ok(Some(card)) if cards::OPEN_STATES.contains(&card.status.as_str()) => {}
            Ok(_) => return Attempt::GiveUp("card.no_longer_open"),
            Err(_) => return Attempt::Retry("outbox.storage"),
        }
    }
    let payload: Payload = match state
        .credentials
        .decrypt_raw(&queued.payload_enc)
        .ok()
        .and_then(|plain| serde_json::from_slice(&plain).ok())
    {
        Some(payload) => payload,
        None => return Attempt::GiveUp("outbox.unreadable_payload"),
    };
    match queued.channel.as_str() {
        CHANNEL_APNS_ALERT => send_push(state, queued, payload).await,
        _ => Attempt::GiveUp("outbox.unknown_channel"),
    }
}

async fn send_push(state: &AppState, queued: &Queued, payload: Payload) -> Attempt {
    let (Some(device_id), Some(card_id)) = (&queued.device_id, &queued.card_id) else {
        return Attempt::GiveUp("outbox.incomplete");
    };
    let targets = match devices::push_targets(&state.db, &queued.user_id).await {
        Ok(targets) => targets,
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let Some(target) = targets
        .into_iter()
        .find(|target| &target.device_id == device_id)
    else {
        return Attempt::GiveUp("device.cannot_be_notified");
    };
    let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
        Ok(id) => id,
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let push = DevicePush {
        instance_id,
        device_token: target.push_token,
        pipe_id: queued.pipe_id.clone().unwrap_or_default(),
        card_id: card_id.clone(),
        title: payload.title,
        body: payload.body,
    };
    match state.push_relay.push_device(&push).await {
        RelayOutcome::Delivered => Attempt::Sent,
        RelayOutcome::Failed(code) => Attempt::Retry(code),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::cards::Proposal;
    use crate::proactive::test_support::{TestApp, test_app};
    use std::sync::Arc;

    pub(crate) fn proposal(title: &str, importance: i64) -> Proposal {
        Proposal {
            kind: "heads_up".into(),
            title: title.into(),
            body_md: "Stand-up and the dentist are both at 10:30.".into(),
            why: "Two things at the same time.".into(),
            topic_key: title.to_lowercase(),
            importance,
            urgency: "now".into(),
        }
    }

    /// Switch notifications on and pair a phone that allows them.
    pub(crate) async fn pair_phone(app: &TestApp, push_token: &str) -> String {
        sqlx::query(
            "INSERT INTO system_update_settings (id, push_notifications_enabled) VALUES ('global', 1)
             ON CONFLICT(id) DO UPDATE SET push_notifications_enabled = 1",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        let device_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO devices (id, user_id, name, platform, token_hash, payload_key_enc, push_token, capabilities_json)
             VALUES (?, ?, 'Phone', 'ios', ?, 'x', ?, '{\"notifications\":\"allowed\"}')",
        )
        .bind(&device_id)
        .bind(&app.user_id)
        .bind(Uuid::new_v4().to_string())
        .bind(push_token)
        .execute(&app.state.db)
        .await
        .unwrap();
        device_id
    }

    async fn new_card(app: &TestApp, title: &str) -> Card {
        cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal(title, 80),
            "notify",
            None,
            "run",
            &[],
        )
        .await
        .unwrap()
    }

    async fn outbox_rows(db: &SqlitePool) -> Vec<(String, i64, Option<String>, String)> {
        sqlx::query("SELECT status, attempts, last_error, payload_enc FROM notification_outbox ORDER BY created_at")
            .fetch_all(db)
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.get("status"),
                    row.get("attempts"),
                    row.get("last_error"),
                    row.get("payload_enc"),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_card_reaches_the_phone_with_its_real_text_and_lands_in_the_chat() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;
        let card = new_card(&app, "Two things at 10:30").await;

        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;

        let sent = relay.sent.lock().await.clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].title, "Two things at 10:30");
        assert_eq!(sent[0].body, "Stand-up and the dentist are both at 10:30.");
        assert_eq!(sent[0].card_id, card.id);
        assert_eq!(sent[0].device_token, "push-token-1");

        let rows = outbox_rows(&app.state.db).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "sent");
        // At rest the text is not readable.
        assert!(!rows[0].3.contains("Stand-up"));

        let card = cards::get(&app.state.db, &app.user_id, &card.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.status, "delivered");
        assert!(card.delivered_at.is_some());

        // The card is an assistant message in the one main thread.
        let (content, kind): (String, String) = sqlx::query_as(
            "SELECT m.content, t.thread_kind FROM messages m JOIN threads t ON t.id = m.thread_id WHERE m.card_id = ?",
        )
        .bind(&card.id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert_eq!(kind, "main");
        assert!(content.starts_with("**Two things at 10:30**"));
        let changed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM conversation_events WHERE user_id = ? AND event_type = 'conversation.changed'",
        )
        .bind(&app.user_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert_eq!(changed, 1);
    }

    #[tokio::test]
    async fn a_held_card_is_in_the_chat_but_notifies_nobody() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;
        let card = new_card(&app, "Can wait").await;

        announce(&app.state, &app.user_id, &card, Decision::Digest).await;
        drain(&app.state).await;

        assert!(relay.sent.lock().await.is_empty());
        assert!(outbox_rows(&app.state.db).await.is_empty());
        let in_chat: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE card_id = ?")
            .bind(&card.id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(in_chat, 1);
    }

    #[tokio::test]
    async fn a_failed_send_is_retried_later_and_given_up_in_the_end() {
        let mut app = test_app().await;
        let relay: Arc<RecordingRelay> = RecordingRelay::failing(1);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;
        let card = new_card(&app, "Retry me").await;
        enqueue(&app.state, &app.user_id, &card).await.unwrap();

        let now = Utc::now() + Duration::seconds(1);
        drain_at(&app.state, now).await.unwrap();
        let rows = outbox_rows(&app.state.db).await;
        assert_eq!(
            (rows[0].0.as_str(), rows[0].1, rows[0].2.as_deref()),
            ("queued", 1, Some("relay.unreachable"))
        );

        // Not due yet: nothing happens.
        drain_at(&app.state, now + Duration::seconds(5))
            .await
            .unwrap();
        assert!(relay.sent.lock().await.is_empty());

        drain_at(&app.state, now + Duration::seconds(40))
            .await
            .unwrap();
        assert_eq!(relay.sent.lock().await.len(), 1);
        assert_eq!(outbox_rows(&app.state.db).await[0].0, "sent");

        // A relay that never answers: given up after the last attempt.
        *relay.failures_left.lock().await = 100;
        let card = new_card(&app, "Never arrives").await;
        enqueue(&app.state, &app.user_id, &card).await.unwrap();
        for minutes in [0, 1, 2, 4, 8, 16] {
            drain_at(&app.state, now + Duration::minutes(minutes))
                .await
                .unwrap();
        }
        let rows = outbox_rows(&app.state.db).await;
        assert_eq!((rows[1].0.as_str(), rows[1].1), ("failed", MAX_ATTEMPTS));

        // And what waited too long is not sent late.
        *relay.failures_left.lock().await = 0;
        let card = new_card(&app, "Old news").await;
        enqueue(&app.state, &app.user_id, &card).await.unwrap();
        drain_at(&app.state, now + Duration::minutes(MAX_AGE_MINUTES + 5))
            .await
            .unwrap();
        let rows = outbox_rows(&app.state.db).await;
        assert_eq!(
            (rows[2].0.as_str(), rows[2].2.as_deref()),
            ("dropped", Some("outbox.too_old"))
        );
        assert_eq!(relay.sent.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn a_dismissed_card_is_not_pushed_any_more() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;
        let card = new_card(&app, "Gone already").await;
        enqueue(&app.state, &app.user_id, &card).await.unwrap();
        cards::set_state(
            &app.state.db,
            &app.user_id,
            &card.id,
            cards::UserState::Dismissed,
        )
        .await
        .unwrap();
        drain(&app.state).await;
        assert!(relay.sent.lock().await.is_empty());
        assert_eq!(outbox_rows(&app.state.db).await[0].0, "dropped");
    }

    #[test]
    fn retries_wait_longer_each_time() {
        let start = Utc::now();
        assert_eq!(due_at(start, 0), start);
        assert_eq!(due_at(start, 1), start + Duration::seconds(30));
        assert_eq!(due_at(start, 2), start + Duration::seconds(90));
        assert_eq!(due_at(start, 3), start + Duration::seconds(210));
        assert_eq!(shorten("abcdef", 4), "abc…");
        assert_eq!(shorten(" ok ", 4), "ok");
    }
}
