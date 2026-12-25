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
use sqlx::SqlitePool;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::agents::thread as thread_mgr;
use crate::devices::commands;
use crate::devices::reach::CommandOffer;
use crate::devices::registry as devices;
use crate::notifications::payload;
use crate::notifications::relay::{
    DevicePush, Legacy, NOT_DELIVERED, Protocol, Push, PushType, RelayOutcome, SignedPush,
};
use crate::proactive::cards::{self, Card};
use crate::proactive::deliberate::home_pipe;
use crate::proactive::delivery::{Decision, Policy};
use crate::services::conversations::ConversationMessage;
use crate::state::AppState;

/// A notification is tried this often before it is given up.
pub const MAX_ATTEMPTS: i64 = 5;
/// The first retry waits this long; every further one twice as long.
const RETRY_BASE_SECONDS: i64 = 30;
/// A notification that could not be sent for this long is no longer news.
const MAX_AGE_MINUTES: i64 = 60;
/// The relay's v1 protocol never says that a phone's token is dead: it
/// answers "nothing delivered" for every failure. So a token is taken for
/// dead when this many notifications in a row were each given up after
/// their last attempt with that answer, nothing reached the phone in
/// between, …
pub const DEAD_AFTER_UNDELIVERED: i64 = 3;
/// … and the first of them is at least this much older than the last, so a
/// push service that is down for an evening costs nobody their token.
pub const DEAD_AFTER_HOURS: i64 = 24;
/// What the given-up rows say once their token was forgotten, so they are
/// not counted against the token the phone registers next.
const TOKEN_FORGOTTEN: &str = "device.token_forgotten";
/// The longest text a notification carries; the card itself has the rest.
pub(crate) const MAX_BODY_CHARS: usize = 240;

const CHANNEL_APNS_ALERT: &str = "apns_alert";
pub(crate) const CHANNEL_APNS_BACKGROUND: &str = "apns_background";
pub(crate) const CHANNEL_APNS_LIVE_ACTIVITY: &str = "apns_live_activity";
/// Word about a conversation: an answer is there, a question waits, or it
/// did not work (`notifications::answer`).
pub(crate) const CHANNEL_APNS_CONVERSATION: &str = "apns_conversation";

/// What a notification says. Stored encrypted.
#[derive(Debug, Serialize, Deserialize)]
struct Payload {
    title: String,
    body: String,
}

pub(crate) fn shorten(text: &str, max_chars: usize) -> String {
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
    announce_with(state, user_id, card, decision, false).await
}

/// Announce a card that is already in the chat a second time — a card that
/// comes back from being snoozed. It is not added to the chat again.
pub async fn announce_again(state: &AppState, user_id: &str, card: &Card, decision: Decision) {
    announce_again_with(state, user_id, card, decision, false).await
}

/// As `announce_again`, without a sound: on the phones only, as a passive
/// notification.
pub async fn announce_again_quietly(state: &AppState, user_id: &str, card: &Card) {
    announce_again_with(state, user_id, card, Decision::Notify, true).await
}

async fn announce_again_with(
    state: &AppState,
    user_id: &str,
    card: &Card,
    decision: Decision,
    passive: bool,
) {
    publish_card(state, user_id, "card.updated", card).await;
    if !decision.interrupts() {
        return;
    }
    match enqueue(state, user_id, card, passive).await {
        Ok(0) => debug!(card_id = %card.id, "No way to notify; the card waits to be seen"),
        Ok(_) => {
            let state = state.clone();
            tokio::spawn(async move { drain(&state).await });
        }
        Err(e) => warn!(card_id = %card.id, "Could not queue the notification: {e:#}"),
    }
}

/// As `announce`, for a card the policy wants shown without a sound: it
/// reaches the user's phones as a passive notification. A report of what
/// was done comes this way, with the way to take it back.
pub async fn announce_quietly(state: &AppState, user_id: &str, card: &Card) {
    announce_with(state, user_id, card, Decision::Notify, true).await
}

async fn announce_with(
    state: &AppState,
    user_id: &str,
    card: &Card,
    decision: Decision,
    passive: bool,
) {
    if let Err(e) = post_to_main_thread(state, user_id, card).await {
        warn!(card_id = %card.id, "Could not add the card to the chat: {e:#}");
    }
    publish_card(state, user_id, "card.created", card).await;
    if !decision.interrupts() {
        return;
    }
    match enqueue(state, user_id, card, passive).await {
        Ok(0) => debug!(card_id = %card.id, "No way to notify; the card waits to be seen"),
        Ok(_) => {
            let state = state.clone();
            tokio::spawn(async move { drain(&state).await });
        }
        Err(e) => warn!(card_id = %card.id, "Could not queue the notification: {e:#}"),
    }
}

/// The user's one `main` thread — the Selu chat — made on first use.
pub async fn main_thread(db: &SqlitePool, user_id: &str) -> Result<(String, String)> {
    let pipe_id = home_pipe(db, user_id).await?;
    let thread_id =
        thread_mgr::find_or_create_singleton_thread(db, &pipe_id, user_id, "main").await?;
    Ok((pipe_id, thread_id))
}

/// Tell every open client about a card: `card.created` or `card.updated` on
/// the events stream, on the `main` thread. This is how a browser shows a
/// card at once, with or without a phone.
pub async fn publish_card(state: &AppState, user_id: &str, event_type: &str, card: &Card) {
    let published = async {
        let (_, thread_id) = main_thread(&state.db, user_id).await?;
        state
            .conversation_events
            .publish(
                &state.db,
                user_id,
                &thread_id,
                None,
                event_type,
                Some(&card.id),
                json!({ "card": card }),
            )
            .await
    };
    if let Err(e) = published.await {
        warn!(card_id = %card.id, "Could not publish {event_type}: {e:#}");
    }
    // The phone's widgets show the same cards, and the number on the app's
    // icon counts them.
    crate::notifications::widgets::content_changed(state, user_id);
    crate::notifications::badge::changed(state, user_id);
}

/// The card as an assistant message in the user's one `main` thread.
async fn post_to_main_thread(state: &AppState, user_id: &str, card: &Card) -> Result<()> {
    let db = &state.db;
    let (pipe_id, thread_id) = main_thread(db, user_id).await?;
    let message_id = Uuid::new_v4().to_string();
    let content = format!("**{}**\n\n{}", card.title, card.body_md);
    let now = Utc::now();
    let created_at = now.format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    sqlx::query!(
        "INSERT INTO messages (id, pipe_id, thread_id, role, content, card_id, created_at)
         VALUES (?, ?, ?, 'assistant', ?, ?, ?)",
        message_id,
        pipe_id,
        thread_id,
        content,
        card.id,
        created_at
    )
    .execute(db)
    .await
    .context("store the card message")?;
    sqlx::query!(
        "UPDATE cards SET thread_message_id = ? WHERE id = ?",
        message_id,
        card.id
    )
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
            // The message as the conversation endpoints return it, so a
            // client can place the card in the chat by `message.card_id`.
            json!({
                "source": "card",
                "card_id": card.id,
                "message": ConversationMessage {
                    id: message_id,
                    role: "assistant".to_owned(),
                    content,
                    created_at: crate::services::timestamps::to_rfc3339_utc(now),
                    tool_calls: None,
                    tool_call_id: None,
                    attachments: None,
                    compacted: false,
                    card_id: Some(card.id.clone()),
                    spoken: false,
                    about_card_id: None,
                    about_card_title: None,
                    paused: false,
                    failed: false,
                },
            }),
        )
        .await?;
    Ok(())
}

/// Write one outbox row per way out: every paired phone that allows
/// notifications. Returns how many were written; none means the card waits
/// to be seen in the web and the app, where it already is.
async fn enqueue(state: &AppState, user_id: &str, card: &Card, passive: bool) -> Result<usize> {
    let db = &state.db;
    let persona = crate::persona::load_or_default(db, user_id).await;
    // The relay as it runs today rings for everything it forwards. A report
    // of what was done must never ring, so it only goes out through the
    // relay that can deliver without a sound.
    let would_ring = card.kind == "done" && state.push_relay.protocol() != Protocol::V2;
    let phones = if !would_ring && crate::notifications::settings::push_enabled(&state.db).await {
        devices::push_targets(db, user_id).await?
    } else {
        Vec::new()
    };
    let category = payload::category_for(&card.kind);
    let policy = Policy::for_persona(&persona);
    let critical = card.importance >= policy.critical_from;
    // Something the Selu needs an answer to is always delivered, also at
    // night. There it is on the phone without a sound, like the question a
    // conversation stops for — unless it is important enough to get through.
    let asks_at_night = matches!(card.kind.as_str(), "approval" | "question")
        && !critical
        && quiet_now(state, user_id, &policy).await;
    let interruption = payload::interruption_for(&card.kind, critical, passive || asks_at_night);
    // Cards about one matter are grouped on the phone, under a key that
    // does not say what the matter is.
    let topic_key = cards::topic_key(db, &card.id).await?.unwrap_or_default();
    let thread_key = payload::thread_key(user_id, &topic_key);
    let labels = RowLabels {
        category,
        interruption,
        thread_key: &thread_key,
    };
    let mut written = 0;
    if !phones.is_empty() {
        let pipe_id = home_pipe(db, user_id).await?;
        let payload = Payload {
            title: shorten(&card.title, 120),
            body: shorten(&card.body_md, MAX_BODY_CHARS),
        };
        for phone in &phones {
            insert_row(
                state,
                user_id,
                Some(&phone.device_id),
                CHANNEL_APNS_ALERT,
                &pipe_id,
                card,
                &labels,
                &payload,
            )
            .await?;
        }
        written += phones.len();
    }
    Ok(written)
}

/// Whether it is the person's quiet hours at this moment.
pub(crate) async fn quiet_now(state: &AppState, user_id: &str, policy: &Policy) -> bool {
    use chrono::Timelike;
    let tz = crate::proactive::user_time_zone(&state.db, user_id).await;
    let local = state.proactive.now().with_timezone(&tz).time();
    policy.in_quiet_hours(local.hour() * 60 + local.minute())
}

/// How a notification on a phone is headed: the Selu's name, then the
/// card's own title. The name is read when the notification is sent, so a
/// renamed Selu signs with its new name at once.
fn signed_title(selu_name: &str, title: &str) -> String {
    format!("{selu_name}: {title}")
}

/// How a row is marked for the phone: which kind of notification, how much
/// it may interrupt, and what it is grouped with.
struct RowLabels<'a> {
    category: &'a str,
    interruption: &'a str,
    thread_key: &'a str,
}

#[allow(clippy::too_many_arguments)]
async fn insert_row(
    state: &AppState,
    user_id: &str,
    device_id: Option<&str>,
    channel: &str,
    pipe_id: &str,
    card: &Card,
    labels: &RowLabels<'_>,
    payload: &Payload,
) -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let payload_enc = state
        .credentials
        .encrypt_raw(&serde_json::to_vec(payload)?)?;
    sqlx::query!(
        "INSERT INTO notification_outbox
             (id, user_id, device_id, channel, pipe_id, card_id, category, interruption,
              collapse_id, thread_key, payload_enc)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        device_id,
        channel,
        pipe_id,
        card.id,
        labels.category,
        labels.interruption,
        card.id,
        labels.thread_key,
        payload_enc
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Offer a command to the user: one outbox row per phone that could do it
/// and may show notifications. Returns how many were written; none means
/// the command waits for the next sync.
///
/// Only the relay that forwards sealed notifications can carry a command:
/// what a tap will do never leaves this server in words anyone can read.
pub async fn enqueue_offer(state: &AppState, offer: &CommandOffer) -> Result<usize> {
    let db = &state.db;
    let (Some(command_id), Some(action)) = (
        offer.command["id"].as_str(),
        offer.command["action"].as_str(),
    ) else {
        return Ok(0);
    };
    if state.push_relay.protocol() != Protocol::V2
        || !crate::notifications::settings::push_enabled(db).await
    {
        return Ok(0);
    }
    let able = commands::devices_for(
        db,
        &offer.user_id,
        offer.device_id.as_deref(),
        commands::connector_of(action),
    )
    .await?;
    let phones: Vec<_> = devices::push_targets(db, &offer.user_id)
        .await?
        .into_iter()
        .filter(|phone| able.contains(&phone.device_id))
        .collect();
    if phones.is_empty() {
        return Ok(0);
    }
    let language = crate::i18n::user_language(db, &offer.user_id).await;
    let title = crate::i18n::t(
        &language,
        if offer.needs_unlock {
            "command.offer_title_unlock"
        } else {
            "command.offer_title"
        },
    );
    let payload_enc = state
        .credentials
        .encrypt_raw(&serde_json::to_vec(&Payload {
            title: title.to_string(),
            body: shorten(&offer.summary, MAX_BODY_CHARS),
        })?)?;
    // Grouped by itself, under a key that says nothing.
    let thread_key = payload::thread_key(&offer.user_id, &format!("command\n{command_id}"));
    // In the person's quiet hours it is there when they look, without a sound.
    let policy = Policy::for_user(db, &offer.user_id).await;
    let interruption = if quiet_now(state, &offer.user_id, &policy).await {
        "passive"
    } else {
        "active"
    };
    for phone in &phones {
        let id = Uuid::new_v4().to_string();
        sqlx::query!(
            "INSERT INTO notification_outbox
                 (id, user_id, device_id, channel, command_id, category, interruption,
                  collapse_id, thread_key, payload_enc)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            id,
            offer.user_id,
            phone.device_id,
            CHANNEL_APNS_ALERT,
            command_id,
            payload::CATEGORY_DO,
            interruption,
            command_id,
            thread_key,
            payload_enc
        )
        .execute(db)
        .await?;
    }
    send_soon(state);
    Ok(phones.len())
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
pub(crate) enum Attempt {
    Sent,
    /// Try again later; a stable code says why.
    Retry(&'static str),
    /// Never going to work; a stable code says why.
    GiveUp(&'static str),
}

pub(crate) struct Queued {
    pub(crate) id: String,
    pub(crate) user_id: String,
    pub(crate) device_id: Option<String>,
    channel: String,
    pub(crate) pipe_id: Option<String>,
    card_id: Option<String>,
    /// The command a row offers to do, when it is not about a card.
    command_id: Option<String>,
    category: Option<String>,
    interruption: Option<String>,
    pub(crate) collapse_id: Option<String>,
    thread_key: Option<String>,
    payload_enc: String,
    attempts: i64,
    created_at: String,
}

/// Something for a phone that is not a card: a hint to sync, the word that
/// an answer is there, or the end of what an older app still shows on the
/// Lock Screen for a run. Queued like everything else, so it is sent
/// by the one sender, retried, and never sent twice.
pub(crate) struct Other<'a> {
    pub user_id: &'a str,
    pub device_id: Option<&'a str>,
    pub channel: &'a str,
    pub pipe_id: Option<&'a str>,
    /// What rows that belong together share: a run's id, or `sync`.
    pub collapse_id: &'a str,
    /// What the sender needs at send time. Stored encrypted.
    pub details: &'a serde_json::Value,
}

pub(crate) async fn enqueue_other(state: &AppState, row: &Other<'_>) -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let payload_enc = state
        .credentials
        .encrypt_raw(&serde_json::to_vec(row.details)?)?;
    sqlx::query!(
        "INSERT INTO notification_outbox (id, user_id, device_id, channel, pipe_id, collapse_id, payload_enc)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        id,
        row.user_id,
        row.device_id,
        row.channel,
        row.pipe_id,
        row.collapse_id,
        payload_enc
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Send what was just queued without waiting for the next pass.
pub(crate) fn send_soon(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move { drain(&state).await });
}

impl Queued {
    /// What was stored with a row that is not a card.
    pub(crate) fn details(&self, state: &AppState) -> Option<serde_json::Value> {
        state
            .credentials
            .decrypt_raw(&self.payload_enc)
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok())
    }
}

/// Send what is due. Called right after a card is queued and every 30
/// seconds from `main.rs`; one pass at a time.
pub async fn drain(state: &AppState) {
    let _guard = state.outbox_lock.lock().await;
    // "Working on it" that an older app still shows must not stay on a
    // Lock Screen.
    if let Err(e) = crate::notifications::activity::end_left_over(state).await {
        warn!("Could not queue the end of left-over activities: {e:#}");
    }
    if let Err(e) = drain_at(state, Utc::now()).await {
        warn!("Notification outbox pass failed: {e:#}");
    }
}

async fn drain_at(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    let db = &state.db;
    let rows = sqlx::query_as!(
        Queued,
        r#"SELECT id as "id!", user_id, device_id, channel, pipe_id, card_id, command_id, category,
                  interruption, collapse_id, thread_key, payload_enc, attempts, created_at
           FROM notification_outbox WHERE status = 'queued' ORDER BY created_at, id LIMIT 50"#
    )
    .fetch_all(db)
    .await?;
    for queued in rows {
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
                // When it left, so that "it came late" can be told apart:
                // late from here, or late on its way to the phone.
                info!(
                    channel = %queued.channel,
                    attempts = queued.attempts + 1,
                    waited_ms = (Utc::now() - created_at).num_milliseconds(),
                    "A notification was handed over"
                );
                if let Some(card_id) = &queued.card_id {
                    cards::mark_delivered(db, card_id).await?;
                    if let Some(card) = cards::get(db, &queued.user_id, card_id).await? {
                        publish_card(state, &queued.user_id, "card.updated", &card).await;
                    }
                }
            }
            Attempt::GiveUp(code) => {
                finish(db, &queued.id, "dropped", Some(code)).await?;
                say_the_relay_did_not_take_it(&queued, code);
            }
            Attempt::Retry(code) => {
                let attempts = queued.attempts + 1;
                let status = if attempts >= MAX_ATTEMPTS {
                    "failed"
                } else {
                    "queued"
                };
                sqlx::query!(
                    "UPDATE notification_outbox SET attempts = ?, last_error = ?, status = ? WHERE id = ?",
                    attempts,
                    code,
                    status,
                    queued.id
                )
                .execute(db)
                .await?;
                if status == "queued" {
                    warn!(
                        channel = %queued.channel,
                        code,
                        attempts,
                        "A notification could not be handed over; it is tried again"
                    );
                }
                if status == "failed" {
                    say_the_relay_did_not_take_it(&queued, code);
                }
                if status == "failed" && code == NOT_DELIVERED {
                    forget_token_nothing_reaches(state, &queued).await?;
                }
            }
        }
    }
    Ok(())
}

/// A notification that was given up because of the relay is said in the
/// log, so pushes never stop without a word: which phone, and the stable
/// code of the reason — never the token and never what the card says.
fn say_the_relay_did_not_take_it(given_up: &Queued, code: &str) {
    if !code.starts_with("relay.") {
        return;
    }
    let device_id = given_up.device_id.as_deref().unwrap_or("-");
    let hint = match code {
        "relay.signature_rejected" => {
            "the relay does not accept this Selu's signature; it knows this installation under another key, or this machine's clock is off"
        }
        "relay.rejected" => {
            "the relay did not accept the request; a relay without v2 needs SELU__PUSH__RELAY_PROTOCOL=v1"
        }
        "relay.unreachable" => "the relay could not be reached",
        "relay.refused" => "the relay or the push service will not deliver this one notification",
        _ => "see SETUP.md, Notifications",
    };
    warn!(
        device_id,
        channel = %given_up.channel,
        code,
        "A notification for a phone was given up: {hint}"
    );
}

/// Whether the last notification for one of this person's phones that came
/// to an end was given up because of the relay. Shown where the web app
/// says how notifications travel; one that arrives clears it.
pub async fn last_push_not_taken(db: &SqlitePool, user_id: &str) -> Result<bool> {
    let last = sqlx::query_scalar!(
        r#"SELECT status as "status!" FROM notification_outbox
           WHERE user_id = ? AND channel IN (?, ?)
             AND (status = 'sent' OR (status IN ('failed', 'dropped') AND last_error LIKE 'relay.%'))
           ORDER BY created_at DESC, rowid DESC LIMIT 1"#,
        user_id,
        CHANNEL_APNS_ALERT,
        CHANNEL_APNS_CONVERSATION
    )
    .fetch_optional(db)
    .await?;
    Ok(last.is_some_and(|status| status != "sent"))
}

/// A notification for a phone was given up because the relay kept saying
/// nothing was delivered. When that has gone on for long enough (see
/// `DEAD_AFTER_UNDELIVERED` and `DEAD_AFTER_HOURS`) the phone's token is
/// forgotten: the device stays paired, later cards stop trying it, and the
/// app registers a token again the next time it is opened.
async fn forget_token_nothing_reaches(state: &AppState, given_up: &Queued) -> Result<()> {
    let db = &state.db;
    let Some(device_id) = &given_up.device_id else {
        return Ok(());
    };
    let row = sqlx::query!(
        r#"SELECT COUNT(*) as "given_up!: i64", MIN(created_at) as "first: String"
           FROM notification_outbox
           WHERE device_id = ?1 AND channel IN (?2, ?4) AND status = 'failed' AND last_error = ?3
             AND created_at > COALESCE(
                 (SELECT MAX(created_at) FROM notification_outbox
                  WHERE device_id = ?1 AND channel IN (?2, ?4) AND status = 'sent'), '')"#,
        device_id,
        CHANNEL_APNS_ALERT,
        NOT_DELIVERED,
        CHANNEL_APNS_CONVERSATION
    )
    .fetch_one(db)
    .await?;
    let at = |text: &str| {
        DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|at| at.with_timezone(&Utc))
    };
    let (Some(first), Some(last)) = (row.first.as_deref().and_then(at), at(&given_up.created_at))
    else {
        return Ok(());
    };
    if row.given_up < DEAD_AFTER_UNDELIVERED || last - first < Duration::hours(DEAD_AFTER_HOURS) {
        return Ok(());
    }
    if let Some(target) = devices::wake_target(db, device_id).await? {
        devices::forget_push_token(db, device_id, &target.push_token).await?;
        // Never the token itself: only which device.
        info!(
            device_id,
            "Nothing has reached this phone for a while; its push token was forgotten"
        );
    }
    sqlx::query!(
        "UPDATE notification_outbox SET last_error = ?
         WHERE device_id = ? AND channel IN (?, ?) AND status = 'failed' AND last_error = ?",
        TOKEN_FORGOTTEN,
        device_id,
        CHANNEL_APNS_ALERT,
        CHANNEL_APNS_CONVERSATION,
        NOT_DELIVERED
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn finish(db: &SqlitePool, id: &str, status: &str, code: Option<&str>) -> Result<()> {
    sqlx::query!(
        "UPDATE notification_outbox
         SET status = ?, last_error = ?,
             sent_at = CASE WHEN ? = 'sent' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE sent_at END
         WHERE id = ?",
        status,
        code,
        status,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn send(state: &AppState, queued: &Queued) -> Attempt {
    match queued.channel.as_str() {
        CHANNEL_APNS_BACKGROUND => {
            return crate::notifications::sync_hint::send(state, queued).await;
        }
        CHANNEL_APNS_LIVE_ACTIVITY => {
            return crate::notifications::activity::send(state, queued).await;
        }
        CHANNEL_APNS_CONVERSATION => {
            return crate::notifications::answer::send(state, queued).await;
        }
        _ => {}
    }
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
        CHANNEL_APNS_ALERT if queued.command_id.is_some() => {
            send_offer(state, queued, payload).await
        }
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
    let selu_name = crate::persona::load_or_default(&state.db, &queued.user_id)
        .await
        .name;
    let push = match state.push_relay.protocol() {
        // The relay as it runs today builds the notification itself and has
        // to be told what it says.
        Protocol::V1 => {
            let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
                Ok(id) => id,
                Err(_) => return Attempt::Retry("outbox.storage"),
            };
            Push::V1(Legacy::Card(DevicePush {
                instance_id,
                device_token: target.push_token.clone(),
                pipe_id: queued.pipe_id.clone().unwrap_or_default(),
                card_id: card_id.clone(),
                title: signed_title(&selu_name, &payload.title),
                body: payload.body,
            }))
        }
        // The stateless relay forwards a finished notification. What the
        // card says is sealed for this one phone; the relay and the push
        // service see the Selu's name and a line that fits any card.
        Protocol::V2 => {
            let language = crate::i18n::user_language(&state.db, &queued.user_id).await;
            let card = match cards::get(&state.db, &queued.user_id, card_id).await {
                Ok(Some(card)) => card,
                Ok(None) => return Attempt::GiveUp("card.no_longer_open"),
                Err(_) => return Attempt::Retry("outbox.storage"),
            };
            let (Ok((_, conversation_id)), Ok(badge)) = (
                main_thread(&state.db, &queued.user_id).await,
                cards::count_waiting(&state.db, &queued.user_id, state.proactive.now()).await,
            ) else {
                return Attempt::Retry("outbox.storage");
            };
            // A phone whose key cannot be read still hears that there is
            // something, in the words anyone may read.
            let key =
                crate::notifications::crypto::device_key(&state.db, &state.credentials, device_id)
                    .await
                    .inspect_err(|e| warn!(device_id, "Sending without the sealed part: {e:#}"))
                    .ok();
            let category = queued
                .category
                .clone()
                .unwrap_or_else(|| payload::category_for(&card.kind).to_string());
            let interruption = queued
                .interruption
                .clone()
                .unwrap_or_else(|| "active".into());
            let thread_key = queued.thread_key.clone().unwrap_or_default();
            // A card that says what was done can take it back.
            let undo_entry = if card.kind == "done" {
                match crate::activity::undoable_for_card(&state.db, &queued.user_id, card_id).await
                {
                    Ok(entry) => entry,
                    Err(_) => return Attempt::Retry("outbox.storage"),
                }
            } else {
                None
            };
            let notice = payload::Notice {
                selu_name: &selu_name,
                language: &language,
                category: &category,
                interruption: &interruption,
                thread_key: &thread_key,
                title: &payload.title,
                body: &payload.body,
                card: &card,
                conversation_id: &conversation_id,
                badge,
                undo_entry: undo_entry.as_deref(),
            };
            let Ok(body) = payload::build(&notice, key.as_ref()) else {
                return Attempt::GiveUp("outbox.unsendable");
            };
            Push::V2(SignedPush {
                device_token: target.push_token.clone(),
                environment: target.environment.clone(),
                push_type: PushType::Alert,
                category: Some(category),
                interruption: Some(interruption),
                collapse_id: queued.collapse_id.clone(),
                urgent: false,
                payload: body,
            })
        }
    };
    hand_to_relay(state, device_id, &target.push_token, &push).await
}

/// Send one notification for one phone and say what became of it. A token
/// the push service no longer knows is forgotten.
pub(crate) async fn hand_to_relay(
    state: &AppState,
    device_id: &str,
    push_token: &str,
    push: &Push,
) -> Attempt {
    match state.push_relay.send(push).await {
        RelayOutcome::Delivered => Attempt::Sent,
        RelayOutcome::Unregistered => {
            if devices::forget_push_token(&state.db, device_id, push_token)
                .await
                .is_err()
            {
                return Attempt::Retry("outbox.storage");
            }
            Attempt::GiveUp("device.unregistered")
        }
        RelayOutcome::Refused(code) => Attempt::GiveUp(code),
        RelayOutcome::Failed(code) => Attempt::Retry(code),
    }
}

/// A command offered to one phone: what a tap will do and the command
/// itself, sealed for that phone.
async fn send_offer(state: &AppState, queued: &Queued, payload: Payload) -> Attempt {
    let (Some(device_id), Some(command_id)) = (&queued.device_id, &queued.command_id) else {
        return Attempt::GiveUp("outbox.incomplete");
    };
    if state.push_relay.protocol() != Protocol::V2 {
        return Attempt::GiveUp("relay.cannot_offer");
    }
    // A device may have done it while the row waited.
    let command = match commands::get(&state.db, &queued.user_id, command_id).await {
        Ok(Some(command)) if !command.is_settled() => command,
        Ok(_) => return Attempt::GiveUp("command.no_longer_open"),
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let target = match devices::push_targets(&state.db, &queued.user_id).await {
        Ok(targets) => targets
            .into_iter()
            .find(|target| &target.device_id == device_id),
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let Some(target) = target else {
        return Attempt::GiveUp("device.cannot_be_notified");
    };
    let selu_name = crate::persona::load_or_default(&state.db, &queued.user_id)
        .await
        .name;
    let language = crate::i18n::user_language(&state.db, &queued.user_id).await;
    let (Ok((_, conversation_id)), Ok(badge)) = (
        main_thread(&state.db, &queued.user_id).await,
        cards::count_waiting(&state.db, &queued.user_id, state.proactive.now()).await,
    ) else {
        return Attempt::Retry("outbox.storage");
    };
    let key = crate::notifications::crypto::device_key(&state.db, &state.credentials, device_id)
        .await
        .inspect_err(|e| warn!(device_id, "Sending without the sealed part: {e:#}"))
        .ok();
    let interruption = queued
        .interruption
        .clone()
        .unwrap_or_else(|| "active".into());
    let thread_key = queued.thread_key.clone().unwrap_or_default();
    let offer = payload::Offer {
        selu_name: &selu_name,
        language: &language,
        interruption: &interruption,
        thread_key: &thread_key,
        title: &payload.title,
        body: &payload.body,
        command: &command.wire(),
        conversation_id: &conversation_id,
        badge,
    };
    let Ok(body) = payload::build_offer(&offer, key.as_ref()) else {
        return Attempt::GiveUp("outbox.unsendable");
    };
    let push = Push::V2(SignedPush {
        device_token: target.push_token.clone(),
        environment: target.environment.clone(),
        push_type: PushType::Alert,
        category: Some(payload::CATEGORY_DO.to_string()),
        interruption: Some(interruption),
        collapse_id: queued.collapse_id.clone(),
        urgent: false,
        payload: body,
    });
    hand_to_relay(state, device_id, &target.push_token, &push).await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::cards::Proposal;
    use crate::proactive::test_support::{TestApp, test_app};
    use serde_json::Value;
    use sqlx::Row;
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
            actions: Vec::new(),
        }
    }

    /// The key every phone paired in these tests holds: base64 of 32 bytes.
    pub(crate) const TEST_PAYLOAD_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

    /// Switch notifications on and pair a phone that allows them.
    pub(crate) async fn pair_phone(app: &TestApp, push_token: &str) -> String {
        sqlx::query(
            "INSERT INTO instance_meta (key, value) VALUES ('push_enabled', '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        let device_id = Uuid::new_v4().to_string();
        // The key as a paired phone holds it: base64 of 32 bytes.
        let payload_key_enc = app
            .state
            .credentials
            .encrypt_raw(TEST_PAYLOAD_KEY.as_bytes())
            .unwrap();
        sqlx::query(
            "INSERT INTO devices (id, user_id, name, platform, token_hash, payload_key_enc, push_token, capabilities_json)
             VALUES (?, ?, 'Phone', 'ios', ?, ?, ?, '{\"notifications\":\"allowed\"}')",
        )
        .bind(&device_id)
        .bind(&app.user_id)
        .bind(Uuid::new_v4().to_string())
        .bind(payload_key_enc)
        .bind(push_token)
        .execute(&app.state.db)
        .await
        .unwrap();
        device_id
    }

    pub(crate) async fn card_events(app: &TestApp) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT e.event_type, t.thread_kind FROM conversation_events e
             JOIN threads t ON t.id = e.thread_id
             WHERE e.user_id = ? AND e.event_type LIKE 'card.%' ORDER BY e.id",
        )
        .bind(&app.user_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn with_no_phone_the_card_is_on_the_stream_and_waits_to_be_seen() {
        let app = test_app().await;
        let mut stream = app.state.conversation_events.subscribe();
        let card = new_card(&app, "Two things at 10:30").await;

        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;

        // An open browser or app hears about it at once …
        let mut heard = Vec::new();
        while let Ok(event) = stream.try_recv() {
            heard.push((event.event_type.clone(), event.payload.clone()));
        }
        let created = heard
            .iter()
            .find(|(kind, _)| kind == "card.created")
            .expect("card.created on the stream");
        assert_eq!(created.1["card"]["title"], "Two things at 10:30");
        assert_eq!(created.1["card"]["id"], card.id.as_str());
        // … nothing is sent anywhere, and the card stays open until it is
        // seen.
        assert!(outbox_rows(&app.state.db).await.is_empty());
        assert_eq!(
            card_events(&app).await,
            vec![("card.created".to_string(), "main".to_string())]
        );
        let open = cards::list(&app.state.db, &app.user_id, cards::OPEN_STATES, 10)
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].status, "pending");
    }

    /// Somebody who was reached on a messenger still has its pipe, switched
    /// off, for the conversations held there. It is no way out: their cards
    /// are in the chat like everybody's, and on their phone once one is
    /// paired.
    #[tokio::test]
    async fn a_pipe_left_over_from_a_messenger_is_not_a_way_out() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        sqlx::query(
            "INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url, active)
             VALUES ('old-telegram', ?, 'Telegram: Home', 'telegram', '', '', 0)",
        )
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();

        let card = new_card(&app, "Only in the chat").await;
        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;
        assert!(outbox_rows(&app.state.db).await.is_empty());
        assert_eq!(card_events(&app).await.len(), 1);

        pair_phone(&app, "push-token-1").await;
        let card = new_card(&app, "On the phone too").await;
        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(relay.sent.lock().await.len(), 1);
        let channels: Vec<String> = sqlx::query_scalar("SELECT channel FROM notification_outbox")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
        assert_eq!(channels, vec!["apns_alert".to_string()]);
    }

    #[tokio::test]
    async fn notifications_are_signed_with_the_selus_name_as_it_is_when_they_are_sent() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;

        // Queued while it was still called Selu, sent after the rename.
        let card = new_card(&app, "Renamed in between").await;
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
        crate::persona::update(
            &app.state.db,
            &app.user_id,
            &json!({ "name": "Mira" }),
            crate::persona::Scope::Chat,
        )
        .await
        .unwrap();
        drain(&app.state).await;

        assert_eq!(relay.sent.lock().await[0].title, "Mira: Renamed in between");
    }

    #[tokio::test]
    async fn how_urgent_a_push_is_marked_follows_the_proactivity_level() {
        let mut app = test_app().await;
        app.state.push_relay = RecordingRelay::failing(0);
        pair_phone(&app, "push-token-1").await;
        let interruptions = |app: &TestApp| {
            let db = app.state.db.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT interruption FROM notification_outbox ORDER BY created_at, rowid",
                )
                .fetch_all(&db)
                .await
                .unwrap()
            }
        };
        // Importance 87 is under the balanced critical threshold (90) …
        let card = cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal("Fairly important", 87),
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap();
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
        // … and over the eager one (85).
        crate::persona::update(
            &app.state.db,
            &app.user_id,
            &json!({ "proactivity": "eager" }),
            crate::persona::Scope::Chat,
        )
        .await
        .unwrap();
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
        assert_eq!(interruptions(&app).await, vec!["active", "time-sensitive"]);
    }

    async fn new_card(app: &TestApp, title: &str) -> Card {
        cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal(title, 80),
            "notify",
            None,
            Some("run"),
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
        // The Selu's name, then the card's real title.
        assert_eq!(sent[0].title, "Selu: Two things at 10:30");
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

    /// Clients place a card in the Selu chat by `card_id` on the message,
    /// not by comparing texts: every message carries the field, in the
    /// conversation snapshot and on the events stream.
    #[tokio::test]
    async fn the_card_message_carries_its_card_id_and_ordinary_messages_null() {
        let app = test_app().await;
        let card = new_card(&app, "Two things at 10:30").await;
        announce(&app.state, &app.user_id, &card, Decision::Digest).await;
        let (pipe_id, thread_id) = main_thread(&app.state.db, &app.user_id).await.unwrap();
        sqlx::query(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at)
             VALUES ('plain', ?, ?, 'user', 'Thanks', '2099-01-01T00:00:00.000')",
        )
        .bind(&pipe_id)
        .bind(&thread_id)
        .execute(&app.state.db)
        .await
        .unwrap();

        let messages = crate::services::conversations::list_messages(&app.state.db, &thread_id, 50)
            .await
            .unwrap();
        let listed = serde_json::to_value(&messages).unwrap();
        assert_eq!(listed[0]["card_id"], json!(card.id));
        assert_eq!(listed[1]["id"], "plain");
        assert!(listed[1].as_object().unwrap().contains_key("card_id"));
        assert_eq!(listed[1]["card_id"], Value::Null);

        let events = crate::services::conversations::list_events(
            &app.state.db,
            &app.user_id,
            0,
            Some(&thread_id),
        )
        .await
        .unwrap();
        let changed = events
            .iter()
            .find(|event| event.event_type == "conversation.changed")
            .expect("the card message is announced on the stream");
        assert_eq!(changed.payload["card_id"], json!(card.id));
        assert_eq!(changed.payload["message"]["card_id"], json!(card.id));
        assert_eq!(changed.payload["message"]["id"], listed[0]["id"]);
        assert_eq!(
            changed.payload["message"]["created_at"],
            listed[0]["created_at"]
        );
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
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();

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
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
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
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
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
        enqueue(&app.state, &app.user_id, &card, false)
            .await
            .unwrap();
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

    /// Speak v2 to a stand-in relay that checks signatures.
    pub(crate) async fn with_relay_v2(
        app: &mut TestApp,
    ) -> Arc<crate::notifications::relay::tests::FakeRelayV2> {
        let (fake, url) = crate::notifications::relay::tests::FakeRelayV2::start().await;
        app.state.push_relay = Arc::new(crate::notifications::relay::SignedRelay::new(
            &url,
            app.state.db.clone(),
            app.state.credentials.clone(),
        ));
        fake
    }

    #[tokio::test]
    async fn a_captured_relay_request_contains_no_card_text() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        sqlx::query("UPDATE devices SET push_env = 'sandbox'")
            .execute(&app.state.db)
            .await
            .unwrap();
        let card = new_card(&app, "Two things at 10:30").await;

        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;

        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1, "the relay took the signed request");
        let (raw, body) = (&accepted[0].raw, &accepted[0].body);
        // Nothing the card says, in any part of the request.
        for text in [
            "Two things",
            "10:30",
            "Stand-up",
            "dentist",
            "same time",
            &card.title.to_lowercase(),
        ] {
            assert!(!raw.contains(text), "{text} in {raw}");
        }
        // What it does say: whom to reach, how, and a line that fits any card.
        assert_eq!(body["device_token"], "push-token-1");
        assert_eq!(body["environment"], "sandbox");
        assert_eq!(body["push_type"], "alert");
        assert_eq!(body["category"], "SELU_HEADSUP");
        assert_eq!(body["interruption_level"], "active");
        assert_eq!(body["collapse_id"], card.id.as_str());
        let payload = &body["payload"];
        assert_eq!(payload["aps"]["alert"]["title"], "Selu");
        assert_eq!(payload["aps"]["alert"]["body"], "Something new for you");
        assert_eq!(payload["aps"]["mutable-content"], 1);
        assert_eq!(payload["aps"]["category"], "SELU_HEADSUP");
        assert_eq!(payload["card_id"], card.id.as_str());
        let group = payload["aps"]["thread-id"].as_str().unwrap();
        assert!(group.starts_with("t-"), "{group}");
        assert_eq!(outbox_rows(&app.state.db).await[0].0, "sent");

        // The phone, and only the phone, reads the rest with its key.
        use base64::{Engine, engine::general_purpose::STANDARD};
        let key: [u8; 32] = STANDARD
            .decode(TEST_PAYLOAD_KEY)
            .unwrap()
            .try_into()
            .unwrap();
        let sealed: Value = serde_json::from_slice(
            &crate::notifications::crypto::open(&key, payload["enc"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(sealed["title"], "Two things at 10:30");
        assert_eq!(
            sealed["body"],
            "Stand-up and the dentist are both at 10:30."
        );
        assert_eq!(sealed["card_id"], card.id.as_str());
        assert_eq!(sealed["card"]["id"], card.id.as_str());
        assert_eq!(sealed["card"]["why"], "Two things at the same time.");
        assert_eq!(sealed["badge"], 1);
        let (_, main) = main_thread(&app.state.db, &app.user_id).await.unwrap();
        assert_eq!(sealed["conversation_id"], main.as_str());
        assert_eq!(
            sealed["on"]["useful"]["path"],
            format!("/api/v1/cards/{}/feedback", card.id)
        );

        // A second card about the same matter is grouped with the first; a
        // phone whose key cannot be read still hears that there is something.
        sqlx::query("UPDATE devices SET payload_key_enc = 'x'")
            .execute(&app.state.db)
            .await
            .unwrap();
        let again = new_card(&app, "Two things at 10:30").await;
        announce(&app.state, &app.user_id, &again, Decision::Notify).await;
        drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 2);
        let second = &accepted[1].body["payload"];
        assert_eq!(second["aps"]["thread-id"], group);
        assert!(second.get("enc").is_none());
        assert!(!accepted[1].raw.contains("Two things"));
    }

    /// The number a push sets on the app's icon is counted when the push is
    /// sent: a card that was put away since is not in it.
    #[tokio::test]
    async fn the_number_on_the_icon_goes_down_with_what_was_put_away() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let first = new_card(&app, "First").await;
        announce(&app.state, &app.user_id, &first, Decision::Notify).await;
        drain(&app.state).await;
        let second = new_card(&app, "Second").await;
        announce(&app.state, &app.user_id, &second, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(sealed_of_the_last(&fake).await.1["badge"], 2);

        // Both are put away; the next thing is the only one that waits.
        for card in [&first, &second] {
            cards::set_state(
                &app.state.db,
                &app.user_id,
                &card.id,
                cards::UserState::Dismissed,
            )
            .await
            .unwrap();
        }
        let third = new_card(&app, "Third").await;
        announce(&app.state, &app.user_id, &third, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(sealed_of_the_last(&fake).await.1["badge"], 1);

        // One that has run out but was not swept yet is not counted.
        let past = crate::services::timestamps::to_rfc3339_utc(Utc::now() - Duration::minutes(5));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(&past)
            .bind(&third.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let fourth = new_card(&app, "Fourth").await;
        announce(&app.state, &app.user_id, &fourth, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(sealed_of_the_last(&fake).await.1["badge"], 1);
    }

    /// What the phone reads in the one notification the relay was given.
    pub(crate) async fn sealed_of_the_last(
        fake: &crate::notifications::relay::tests::FakeRelayV2,
    ) -> (Value, Value) {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let accepted = fake.accepted.lock().await.clone();
        let body = accepted.last().expect("a notification").body.clone();
        let key: [u8; 32] = STANDARD
            .decode(TEST_PAYLOAD_KEY)
            .unwrap()
            .try_into()
            .unwrap();
        let sealed = serde_json::from_slice(
            &crate::notifications::crypto::open(&key, body["payload"]["enc"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap();
        (body, sealed)
    }

    /// In the daytime the question rings; in the person's quiet hours it is
    /// on the phone without a sound. What it offers is the same.
    #[tokio::test]
    async fn a_question_goes_out_with_allow_and_not_now_and_what_was_done_with_undo() {
        a_question_and_what_was_done(12, "active").await;
    }

    #[tokio::test]
    async fn at_night_the_question_and_what_was_done_go_out_the_same_without_a_sound() {
        a_question_and_what_was_done(23, "passive").await;
    }

    async fn a_question_and_what_was_done(local_hour: u32, the_question_goes_out: &str) {
        use crate::permissions::approvals::{self, Mode, NewApproval};
        use crate::proactive::test_support::set_local_hour;
        let mut app = test_app().await;
        set_local_hour(&app, local_hour).await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let db = &app.state.db;

        // A look of its own wanted to change something: one card asks.
        let args = json!({ "to": "anna@example.test" });
        let approval = approvals::create(
            db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: None,
                pipe_id: None,
                mode: Mode::Proactive,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            Utc::now(),
        )
        .await
        .unwrap();
        let asks = crate::services::approvals::card_for_run(&app.state, &app.user_id, "run-1", &[])
            .await
            .unwrap()
            .expect("a card that asks");
        drain(&app.state).await;
        let (body, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(body["category"], "SELU_APPROVAL");
        assert_eq!(body["payload"]["aps"]["category"], "SELU_APPROVAL");
        assert_eq!(body["interruption_level"], the_question_goes_out);
        assert!(!fake.accepted.lock().await[0].raw.contains("Anna"));
        assert_eq!(sealed["title"], "Send the offer to Anna");
        assert_eq!(sealed["body"], "May I do this?");
        assert_eq!(sealed["card"]["kind"], "approval");
        let actions = format!("/api/v1/cards/{}/actions", asks.id);
        assert_eq!(
            sealed["on"],
            json!({
                "allow": { "method": "POST", "path": format!("{actions}/a1"), "body": { "via": "notification" }, "label": "Allow" },
                "not_now": { "method": "POST", "path": format!("{actions}/a2"), "body": { "via": "notification" }, "label": "Not now" },
            })
        );

        // It was done, and how to take it back was written down. The card
        // of the look that follows says so and can take it back.
        let undo =
            json!({ "tool": { "capability_id": "fixture-cap", "name": "unsend", "args": {} } });
        let entry_id = crate::activity::acted(
            &app.state,
            &app.user_id,
            crate::activity::DID,
            "Send the offer to Anna",
            None,
            crate::activity::About {
                run_id: Some("run-1"),
                approval_id: Some(&approval.id),
                undo: Some(&undo),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let provider_id = crate::devices::commands::hands_provider(db).await.unwrap();
        crate::providers::ingest::write_core_signal(
            db,
            &app.user_id,
            &provider_id,
            &crate::providers::ingest::SignalEnvelope {
                kind: crate::services::approvals::KIND_DONE.to_string(),
                dedup_key: "approval:1".to_string(),
                title: "Send the offer to Anna".into(),
                people: json!([]),
                refs: json!([]),
                topic: None,
                hint_importance: None,
                hint_urgency: None,
                payload: json!({ "the_user_allowed": [{ "approval_id": approval.id }] }),
                occurred_at: Utc::now(),
                expires_at: None,
            },
        )
        .await
        .unwrap();
        let signal_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM signals")
            .fetch_all(db)
            .await
            .unwrap();
        let mut said = proposal("Sent the offer to Anna", 60);
        said.kind = "done".into();
        let did = cards::insert(
            db,
            &app.user_id,
            &said,
            "notify",
            None,
            Some("run-2"),
            &signal_ids,
        )
        .await
        .unwrap();
        announce(&app.state, &app.user_id, &did, Decision::Notify).await;
        drain(&app.state).await;
        let (body, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(body["category"], "SELU_DONE");
        assert_eq!(body["interruption_level"], "passive");
        assert_eq!(
            sealed["on"],
            json!({ "undo": { "method": "POST", "path": format!("/api/v1/activity/{entry_id}/undo"), "body": {} } })
        );

        // Somebody else's result, or one that is already taken back, is
        // not offered to be taken back.
        assert_eq!(
            crate::activity::undoable_for_card(db, "someone-else", &did.id)
                .await
                .unwrap(),
            None
        );
        let plain = new_card(&app, "Nothing was done here").await;
        assert_eq!(
            crate::activity::undoable_for_card(db, &app.user_id, &plain.id)
                .await
                .unwrap(),
            None
        );
        sqlx::query("UPDATE activity_log SET undone_at = created_at WHERE id = ?")
            .bind(&entry_id)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(
            crate::activity::undoable_for_card(db, &app.user_id, &did.id)
                .await
                .unwrap(),
            None
        );
    }

    /// The relay answers 422 when Apple calls a token bad. That is about
    /// this one push: it is given up at once, and the token is kept.
    #[tokio::test]
    async fn a_push_the_relay_calls_undeliverable_is_given_up_and_the_token_stays() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "bad").await;
        let card = new_card(&app, "Not this one").await;
        assert!(
            !last_push_not_taken(&app.state.db, &app.user_id)
                .await
                .unwrap()
        );

        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;

        assert!(fake.accepted.lock().await.is_empty());
        let rows = outbox_rows(&app.state.db).await;
        assert_eq!(
            (rows[0].0.as_str(), rows[0].1, rows[0].2.as_deref()),
            ("dropped", 0, Some("relay.refused")),
            "given up without a second try"
        );
        let token: Option<String> =
            sqlx::query_scalar("SELECT push_token FROM devices WHERE id = ?")
                .bind(&device_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(token.as_deref(), Some("bad"));
        // The page that says how notifications travel says so …
        assert!(
            last_push_not_taken(&app.state.db, &app.user_id)
                .await
                .unwrap()
        );

        // … until one arrives: the phone registers a token Apple takes.
        sqlx::query("UPDATE devices SET push_token = 'good' WHERE id = ?")
            .bind(&device_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let next = new_card(&app, "This one").await;
        announce(&app.state, &app.user_id, &next, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert!(
            !last_push_not_taken(&app.state.db, &app.user_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_token_the_push_service_no_longer_knows_is_cleared() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "dead").await;
        let card = new_card(&app, "Nobody there").await;

        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;

        assert!(fake.accepted.lock().await.is_empty());
        let rows = outbox_rows(&app.state.db).await;
        assert_eq!(rows[0].0, "dropped");
        assert_eq!(rows[0].2.as_deref(), Some("device.unregistered"));
        let token: Option<String> =
            sqlx::query_scalar("SELECT push_token FROM devices WHERE id = ?")
                .bind(&device_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(token, None);
        // The device stays paired, and the next card does not try it again.
        assert!(
            devices::get(&app.state.db, &app.user_id, &device_id)
                .await
                .unwrap()
                .is_some()
        );
        let next = new_card(&app, "Another one").await;
        announce(&app.state, &app.user_id, &next, Decision::Notify).await;
        drain(&app.state).await;
        assert_eq!(outbox_rows(&app.state.db).await.len(), 1);
    }

    /// The relay's v1 protocol answers "nothing delivered" for a token that
    /// is dead and for a push service that is having a bad hour alike.
    #[tokio::test]
    async fn a_phone_nothing_reaches_for_a_day_and_three_cards_loses_its_token() {
        let mut app = test_app().await;
        let relay: Arc<RecordingRelay> = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        let device_id = pair_phone(&app, "dead").await;
        relay.undelivered.lock().await.push("dead".into());
        let db = app.state.db.clone();
        let token = || async {
            sqlx::query_scalar::<_, Option<String>>("SELECT push_token FROM devices WHERE id = ?")
                .bind(&device_id)
                .fetch_one(&db)
                .await
                .unwrap()
        };
        // One card, written `hours_ago`, tried until it is given up.
        let give_up_on = |title: &'static str, hours_ago: i64| {
            let app = &app;
            async move {
                let card = new_card(app, title).await;
                enqueue(&app.state, &app.user_id, &card, false)
                    .await
                    .unwrap();
                let written = Utc::now() - Duration::hours(hours_ago);
                sqlx::query("UPDATE notification_outbox SET created_at = ? WHERE card_id = ?")
                    .bind(crate::services::timestamps::to_rfc3339_utc(written))
                    .bind(&card.id)
                    .execute(&app.state.db)
                    .await
                    .unwrap();
                for minutes in [0, 1, 2, 4, 8] {
                    drain_at(&app.state, written + Duration::minutes(minutes))
                        .await
                        .unwrap();
                }
            }
        };
        let errors = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT status || ':' || attempts || ':' || last_error FROM notification_outbox ORDER BY created_at",
            )
            .fetch_all(&db)
            .await
            .unwrap()
        };

        // Each notification is tried five times and then given up: no
        // notification is retried for ever.
        give_up_on("Two days ago", 48).await;
        assert_eq!(errors().await, vec!["failed:5:relay.not_delivered"]);
        // Three in a row, but all within an hour: a bad hour, not a dead
        // phone.
        give_up_on("Two days ago, again", 48).await;
        give_up_on("Still two days ago", 47).await;
        assert_eq!(token().await.as_deref(), Some("dead"));
        // The fourth, a day later: the token is forgotten, the device stays.
        give_up_on("Yesterday", 23).await;
        assert_eq!(token().await, None);
        assert!(
            devices::get(&db, &app.user_id, &device_id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            errors().await,
            vec!["failed:5:device.token_forgotten"; 4],
            "what was counted is not counted again"
        );
        // The next card does not try the phone.
        let next = new_card(&app, "Nobody to push to").await;
        assert_eq!(
            enqueue(&app.state, &app.user_id, &next, false)
                .await
                .unwrap(),
            0
        );

        // The app registers again. One notification that is not delivered
        // does not cost the new token: the count starts over.
        sqlx::query("UPDATE devices SET push_token = 'fresh' WHERE id = ?")
            .bind(&device_id)
            .execute(&db)
            .await
            .unwrap();
        relay.undelivered.lock().await.push("fresh".into());
        give_up_on("A bad moment", 1).await;
        assert_eq!(token().await.as_deref(), Some("fresh"));
    }

    /// A notification that arrives in between proves the phone is there.
    #[tokio::test]
    async fn a_notification_that_arrives_starts_the_count_of_undelivered_ones_again() {
        let mut app = test_app().await;
        let relay: Arc<RecordingRelay> = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        let device_id = pair_phone(&app, "alive").await;
        let db = app.state.db.clone();
        let send = |title: &'static str, hours_ago: i64, delivered: bool| {
            let app = &app;
            let relay = relay.clone();
            async move {
                *relay.undelivered.lock().await = if delivered {
                    Vec::new()
                } else {
                    vec!["alive".to_string()]
                };
                let card = new_card(app, title).await;
                enqueue(&app.state, &app.user_id, &card, false)
                    .await
                    .unwrap();
                let written = Utc::now() - Duration::hours(hours_ago);
                sqlx::query("UPDATE notification_outbox SET created_at = ? WHERE card_id = ?")
                    .bind(crate::services::timestamps::to_rfc3339_utc(written))
                    .bind(&card.id)
                    .execute(&app.state.db)
                    .await
                    .unwrap();
                for minutes in [0, 1, 2, 4, 8] {
                    drain_at(&app.state, written + Duration::minutes(minutes))
                        .await
                        .unwrap();
                }
            }
        };
        send("Lost", 72, false).await;
        send("Lost too", 60, false).await;
        send("Arrived", 40, true).await;
        send("Lost again", 30, false).await;
        send("And again", 2, false).await;
        let token: Option<String> =
            sqlx::query_scalar("SELECT push_token FROM devices WHERE id = ?")
                .bind(&device_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(token.as_deref(), Some("alive"));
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

    async fn card_of(app: &TestApp, kind: &str, title: &str, importance: i64) -> Card {
        let mut proposal = proposal(title, importance);
        proposal.kind = kind.into();
        cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal,
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap()
    }

    /// Quiet hours are the person's own evening and night, by the clock where
    /// they are — whatever the hour or the date is in UTC at that moment.
    #[tokio::test]
    async fn quiet_hours_follow_the_persons_own_clock_through_midnight_and_the_change_of_date() {
        let app = test_app().await;
        let db = &app.state.db;
        // As it comes: from 22:00 to 07:00.
        let policy = Policy::for_user(db, &app.user_id).await;
        assert_eq!(
            (policy.quiet_start_minute, policy.quiet_end_minute),
            (22 * 60, 7 * 60)
        );
        for (zone, at, quiet) in [
            // Where the clock reads as UTC does.
            ("UTC", "2026-12-19T21:59:59Z", false),
            ("UTC", "2026-12-19T22:00:00Z", true),
            ("UTC", "2026-12-19T22:30:00Z", true),
            ("UTC", "2026-12-19T23:59:59Z", true),
            ("UTC", "2026-12-20T00:00:00Z", true),
            ("UTC", "2026-12-20T06:59:59Z", true),
            ("UTC", "2026-12-20T07:00:00Z", false),
            ("UTC", "2026-12-20T12:00:00Z", false),
            // Berlin in winter, an hour ahead: its evening starts at 21:00
            // UTC, and from 23:00 UTC it is already the next day there.
            ("Europe/Berlin", "2026-12-19T20:59:59Z", false),
            ("Europe/Berlin", "2026-12-19T21:00:00Z", true),
            ("Europe/Berlin", "2026-12-19T22:59:59Z", true),
            ("Europe/Berlin", "2026-12-19T23:00:00Z", true),
            ("Europe/Berlin", "2026-12-20T05:59:59Z", true),
            ("Europe/Berlin", "2026-12-20T06:00:00Z", false),
            ("Europe/Berlin", "2026-12-20T06:30:00Z", false),
            // And in summer, two hours ahead.
            ("Europe/Berlin", "2026-06-19T19:59:59Z", false),
            ("Europe/Berlin", "2026-06-19T20:00:00Z", true),
            ("Europe/Berlin", "2026-06-20T04:59:59Z", true),
            ("Europe/Berlin", "2026-06-20T05:00:00Z", false),
            // Los Angeles: the UTC evening is the afternoon there, and the
            // UTC morning is the night.
            ("America/Los_Angeles", "2026-12-19T22:30:00Z", false),
            ("America/Los_Angeles", "2026-12-20T05:59:59Z", false),
            ("America/Los_Angeles", "2026-12-20T06:00:00Z", true),
            ("America/Los_Angeles", "2026-12-20T12:00:00Z", true),
            ("America/Los_Angeles", "2026-12-20T15:00:00Z", false),
            // Tokyo: the UTC afternoon is the night there.
            ("Asia/Tokyo", "2026-12-19T12:59:59Z", false),
            ("Asia/Tokyo", "2026-12-19T13:00:00Z", true),
            ("Asia/Tokyo", "2026-12-19T22:30:00Z", false),
        ] {
            sqlx::query("UPDATE users SET timezone = ? WHERE id = ?")
                .bind(zone)
                .bind(&app.user_id)
                .execute(db)
                .await
                .unwrap();
            app.state.proactive.fix_now(at.parse().unwrap());
            assert_eq!(
                quiet_now(&app.state, &app.user_id, &policy).await,
                quiet,
                "{zone} at {at}"
            );
        }
    }

    /// A notification about a card rings exactly when it may interrupt:
    /// in the daytime, and at night only what gets through.
    #[tokio::test]
    async fn a_card_rings_when_it_may_interrupt_and_is_silent_when_it_is_only_shown() {
        use crate::proactive::test_support::set_local_hour;
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        // The level and the sound of the notification that left last.
        let last = || async {
            drain(&app.state).await;
            let aps = sealed_of_the_last(&fake).await.0["payload"]["aps"].clone();
            (
                aps["interruption-level"].as_str().unwrap().to_string(),
                aps["sound"].as_str().map(str::to_string),
            )
        };
        let rings = |level: &str| (level.to_string(), Some("default".to_string()));
        let silent = ("passive".to_string(), None);

        set_local_hour(&app, 12).await;
        let nudge = card_of(&app, "heads_up", "A nudge", 80).await;
        announce(&app.state, &app.user_id, &nudge, Decision::Notify).await;
        assert_eq!(last().await, rings("active"));
        let asks = card_of(&app, "approval", "A yes or no", 80).await;
        announce(&app.state, &app.user_id, &asks, Decision::Ask).await;
        assert_eq!(last().await, rings("active"));
        let question = card_of(&app, "question", "A question", 80).await;
        announce(&app.state, &app.user_id, &question, Decision::Ask).await;
        assert_eq!(last().await, rings("active"));
        // Shown without a sound: what the policy wants quiet, what was
        // done, and a briefing.
        let quiet = card_of(&app, "heads_up", "For today", 80).await;
        announce_quietly(&app.state, &app.user_id, &quiet).await;
        assert_eq!(last().await, silent);
        let did = card_of(&app, "done", "Done", 80).await;
        announce_quietly(&app.state, &app.user_id, &did).await;
        assert_eq!(last().await, silent);
        let briefing = card_of(&app, "briefing", "Your morning", 80).await;
        announce(&app.state, &app.user_id, &briefing, Decision::Notify).await;
        assert_eq!(last().await, silent);

        // In the quiet hours a question is on the phone without a sound …
        set_local_hour(&app, 23).await;
        let asks = card_of(&app, "approval", "A yes or no at night", 80).await;
        announce(&app.state, &app.user_id, &asks, Decision::Ask).await;
        assert_eq!(last().await, silent);
        let question = card_of(&app, "question", "A question at night", 80).await;
        announce(&app.state, &app.user_id, &question, Decision::Ask).await;
        assert_eq!(last().await, silent);
        // … unless it is important enough to get through,
        let urgent = card_of(&app, "approval", "It cannot wait", 95).await;
        announce(&app.state, &app.user_id, &urgent, Decision::Ask).await;
        assert_eq!(last().await, rings("time-sensitive"));
        // and what the policy lets through at night — a reminder at the
        // time the person chose — rings as in the daytime.
        let reminder = card_of(&app, "heads_up", "Take the pill", 80).await;
        announce(&app.state, &app.user_id, &reminder, Decision::Notify).await;
        assert_eq!(last().await, rings("active"));
        assert_eq!(fake.accepted.lock().await.len(), 10);
    }
}
