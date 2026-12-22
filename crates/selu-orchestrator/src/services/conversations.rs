//! Durable, client-neutral conversation state used by `/api/v1`.
//!
//! The event log only carries UI updates; it never invokes an agent.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::SqlitePool;
use tokio::sync::broadcast;

use crate::services::timestamps;

pub const EVENT_CHANNEL_CAPACITY: usize = 512;

#[derive(Clone)]
pub struct ConversationEventBus {
    sender: broadcast::Sender<ConversationEvent>,
}

impl ConversationEventBus {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self { sender }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ConversationEvent> {
        self.sender.subscribe()
    }

    pub async fn publish(
        &self,
        db: &SqlitePool,
        user_id: &str,
        thread_id: &str,
        run_id: Option<&str>,
        event_type: &str,
        entity_id: Option<&str>,
        payload: Value,
    ) -> Result<ConversationEvent> {
        let payload_json =
            serde_json::to_string(&payload).context("serialize conversation event")?;
        let result = sqlx::query(
            "INSERT INTO conversation_events (user_id, thread_id, run_id, event_type, entity_id, payload_json) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(thread_id)
        .bind(run_id)
        .bind(event_type)
        .bind(entity_id)
        .bind(&payload_json)
        .execute(db)
        .await
        .context("persist conversation event")?;

        let event = ConversationEvent {
            id: result.last_insert_rowid(),
            user_id: user_id.to_owned(),
            conversation_id: thread_id.to_owned(),
            run_id: run_id.map(str::to_owned),
            event_type: event_type.to_owned(),
            entity_id: entity_id.map(str::to_owned),
            payload,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        };
        // Persistence, not this in-process broadcast, is authoritative. A
        // reconnect replays by event id if a receiver was unavailable or slow.
        let _ = self.sender.send(event.clone());
        Ok(event)
    }

    /// Broadcast an event without journaling it. Used for facts a
    /// reconnecting client re-derives from the snapshot anyway, such as a
    /// deleted conversation whose thread row can no longer be referenced.
    pub fn publish_transient(
        &self,
        user_id: &str,
        thread_id: &str,
        event_type: &str,
        payload: Value,
    ) -> ConversationEvent {
        let event = ConversationEvent {
            id: 0,
            user_id: user_id.to_owned(),
            conversation_id: thread_id.to_owned(),
            run_id: None,
            event_type: event_type.to_owned(),
            entity_id: Some(thread_id.to_owned()),
            payload,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        };
        let _ = self.sender.send(event.clone());
        event
    }
}

/// Keyset cursor for the conversation list: the activity timestamp and thread
/// id of the last row of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListCursor {
    pub last_activity_at: String,
    pub id: String,
}

impl ListCursor {
    pub fn encode(&self) -> String {
        format!("{}|{}", self.last_activity_at, self.id)
    }

    pub fn decode(raw: &str) -> Result<Self> {
        let (last_activity_at, id) = raw
            .split_once('|')
            .filter(|(activity, id)| !activity.is_empty() && !id.is_empty())
            .context("malformed conversation list cursor")?;
        Ok(Self {
            last_activity_at: timestamps::canonical_utc(last_activity_at)?,
            id: id.to_owned(),
        })
    }
}

pub struct ConversationPage {
    pub conversations: Vec<ConversationSummary>,
    pub next_cursor: Option<ListCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationEvent {
    pub id: i64,
    #[serde(skip_serializing)]
    pub user_id: String,
    pub conversation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationSummary {
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    /// `web` (the browser and the app) — or `closed` when the connection the
    /// conversation was held over is no longer there, as with every
    /// conversation that took place in a messenger. A closed one can be
    /// read, not written into.
    pub channel_kind: String,
    pub title: Option<String>,
    pub status: String,
    pub kind: String,
    pub created_at: String,
    pub last_activity_at: String,
    pub active_run_id: Option<String>,
    pub saved_at: Option<String>,
    pub can_save: bool,
    pub preview: Option<String>,
    pub message_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    pub tool_calls: Option<Value>,
    pub tool_call_id: Option<String>,
    pub attachments: Option<Value>,
    pub compacted: bool,
    /// The card this message shows, when the Selu put one into the chat.
    /// Always present; `null` for every ordinary message.
    pub card_id: Option<String>,
    /// The message was spoken in a voice conversation: recognised from the
    /// person's voice, or said aloud by the Selu.
    #[serde(default)]
    pub spoken: bool,
    /// The card this message is about: an answer the person typed to it, or
    /// the words of a button the Selu carried out. Not the card's own place
    /// in the chat — that is `card_id`. Always present; `null` when the
    /// message is about no card. Kept as stored after the card is gone.
    pub about_card_id: Option<String>,
    /// That card's title when the message was stored. Always present.
    pub about_card_title: Option<String>,
    /// The reply of a turn that ended before its task was done: it says how
    /// far the Selu got. The work is kept, and the person's next message
    /// ("go on") continues it; a client may offer that as a button while
    /// this is the newest message.
    #[serde(default)]
    pub paused: bool,
    /// On the result of a step (`role: tool`): the step did not work. A
    /// client that folds a turn's steps into one line keeps such a step in
    /// sight. Never set for a step the person said no to. Always present;
    /// `false` on everything stored before the server marked it.
    #[serde(default)]
    pub failed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationRun {
    pub id: String,
    pub client_message_id: String,
    pub status: String,
    pub error_code: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

fn canonical_optional(value: Option<String>) -> Result<Option<String>> {
    value.as_deref().map(timestamps::canonical_utc).transpose()
}

impl ConversationSummary {
    fn canonicalized(mut self) -> Result<Self> {
        self.created_at = timestamps::canonical_utc(&self.created_at)?;
        self.last_activity_at = timestamps::canonical_utc(&self.last_activity_at)?;
        self.saved_at = canonical_optional(self.saved_at)?;
        Ok(self)
    }
}

impl ConversationMessage {
    fn canonicalized(mut self) -> Result<Self> {
        self.created_at = timestamps::canonical_utc(&self.created_at)?;
        Ok(self)
    }
}

impl ConversationRun {
    pub fn canonicalized(mut self) -> Result<Self> {
        self.created_at = timestamps::canonical_utc(&self.created_at)?;
        self.started_at = canonical_optional(self.started_at)?;
        self.completed_at = canonical_optional(self.completed_at)?;
        Ok(self)
    }
}

impl ConversationEvent {
    fn canonicalized(mut self) -> Result<Self> {
        self.created_at = timestamps::canonical_utc(&self.created_at)?;
        Ok(self)
    }
}

/// Whether a conversation of this kind can be saved. The Selu chat (`main`)
/// and the Selu's own notebook are not conversations on the list at all.
pub fn can_be_saved(kind: &str) -> bool {
    !matches!(kind, "main" | "notebook")
}

/// Whether a conversation of this kind can be deleted. The Selu chat is the
/// one chat that is always there, and the notebook belongs to the Selu.
pub fn can_be_deleted(kind: &str) -> bool {
    !matches!(kind, "main" | "notebook")
}

pub async fn list_conversations(
    db: &SqlitePool,
    user_id: &str,
    limit: i64,
    before: Option<&ListCursor>,
    saved: Option<bool>,
) -> Result<ConversationPage> {
    let limit = limit.clamp(1, 100);
    let saved_filter = saved.map(i64::from);
    let activity_upper_bound =
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    // Fetch one extra row to learn whether an older page exists without a
    // second COUNT query. Empty conversations are provisional: they become
    // visible only after the first message is accepted.
    let rows = sqlx::query_as::<_, (String, String, String, Option<String>, String, String, String, String, Option<String>, Option<String>, Option<String>, i64, String)>(
        r#"WITH ranked AS (
               SELECT t.id, t.pipe_id, p.name, t.title, t.status, t.thread_kind, t.created_at,
                      COALESCE((SELECT m.created_at FROM messages m WHERE m.thread_id = t.id
                                ORDER BY julianday(m.created_at) DESC, m.id DESC LIMIT 1), t.created_at) AS last_activity_at,
                      (SELECT r.id FROM conversation_runs r
                       WHERE r.thread_id = t.id AND r.status IN ('queued','running','waiting_for_approval','cancelling')
                       ORDER BY julianday(r.created_at) DESC, r.id DESC LIMIT 1) AS active_run_id,
                      t.saved_at,
                      (SELECT NULLIF(TRIM(m.content), '') FROM messages m
                       WHERE m.thread_id = t.id AND m.role IN ('user','assistant') AND TRIM(m.content) <> ''
                       ORDER BY julianday(m.created_at) DESC, m.id DESC LIMIT 1) AS preview,
                      (SELECT COUNT(*) FROM messages m
                       WHERE m.thread_id = t.id AND m.role IN ('user','assistant') AND TRIM(m.content) <> '') AS message_count,
                      CASE WHEN p.active = 1 AND p.transport = 'web' THEN 'web' ELSE 'closed' END AS transport
               FROM threads t JOIN pipes p ON p.id = t.pipe_id
               WHERE t.user_id = ?
                 AND t.started_at IS NOT NULL
                 AND t.thread_kind NOT IN ('main', 'notebook')
                 AND (? IS NULL
                      OR (? = 1 AND t.saved_at IS NOT NULL)
                      OR (? = 0 AND t.saved_at IS NULL))
           )
           SELECT id, pipe_id, name, title, status, thread_kind, created_at,
                  last_activity_at, active_run_id, saved_at, preview, message_count, transport
           FROM ranked
           WHERE julianday(last_activity_at) <= julianday(?)
             AND (? IS NULL OR julianday(last_activity_at) < julianday(?)
                  OR (julianday(last_activity_at) = julianday(?) AND id < ?))
           ORDER BY julianday(last_activity_at) DESC, id DESC
           LIMIT ?"#,
    )
    .bind(user_id)
    .bind(saved_filter)
    .bind(saved_filter)
    .bind(saved_filter)
    .bind(&activity_upper_bound)
    .bind(before.map(|cursor| cursor.last_activity_at.as_str()))
    .bind(before.map(|cursor| cursor.last_activity_at.as_str()))
    .bind(before.map(|cursor| cursor.last_activity_at.as_str()))
    .bind(before.map(|cursor| cursor.id.as_str()))
    .bind(limit + 1)
    .fetch_all(db)
    .await
    .context("list conversations")?;

    let mut conversations: Vec<ConversationSummary> = rows
        .into_iter()
        .map(|r| {
            ConversationSummary {
                id: r.0,
                channel_id: r.1,
                channel_name: r.2,
                title: r.3,
                status: r.4,
                can_save: can_be_saved(&r.5),
                kind: r.5,
                created_at: r.6,
                last_activity_at: r.7,
                active_run_id: r.8,
                saved_at: r.9,
                preview: r.10,
                message_count: r.11,
                channel_kind: r.12,
            }
            .canonicalized()
        })
        .collect::<Result<Vec<_>>>()?;
    let next_cursor = if conversations.len() as i64 > limit {
        conversations.truncate(limit as usize);
        conversations.last().map(|last| ListCursor {
            last_activity_at: last.last_activity_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(ConversationPage {
        conversations,
        next_cursor,
    })
}

/// Remove a conversation and every row that references it. Returns the
/// persisted artifact files so the caller can drop them from the in-memory
/// store and disk after the transaction committed.
pub async fn delete_conversation(
    db: &SqlitePool,
    user_id: &str,
    conversation_id: &str,
) -> Result<Vec<DeletedArtifact>> {
    // The transaction reads before it writes. Taking the write lock at the
    // start makes it wait its turn; a deferred one would be refused outright
    // ("database is locked") whenever something else wrote in between — the
    // steps after a turn do exactly that.
    let mut tx = db
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("begin conversation delete")?;
    let artifacts = sqlx::query_as::<_, (String, String)>(
        "SELECT id, file_path FROM thread_artifacts WHERE thread_id = ? AND user_id = ?",
    )
    .bind(conversation_id)
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await
    .context("list conversation artifacts")?
    .into_iter()
    .map(|(artifact_id, file_path)| DeletedArtifact {
        artifact_id,
        file_path,
    })
    .collect::<Vec<_>>();

    for statement in [
        "DELETE FROM approvals WHERE thread_id = ?",
        "DELETE FROM thread_artifacts WHERE thread_id = ?",
        "DELETE FROM conversation_events WHERE thread_id = ?",
        "DELETE FROM conversation_runs WHERE thread_id = ?",
        "DELETE FROM messages WHERE thread_id = ?",
    ] {
        sqlx::query(statement)
            .bind(conversation_id)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("delete conversation dependents: {statement}"))?;
    }
    let deleted = sqlx::query("DELETE FROM threads WHERE id = ? AND user_id = ?")
        .bind(conversation_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .context("delete conversation thread")?;
    if deleted.rows_affected() == 0 {
        anyhow::bail!("conversation {conversation_id} not found for user");
    }
    tx.commit().await.context("commit conversation delete")?;
    Ok(artifacts)
}

#[derive(Debug, Clone)]
pub struct DeletedArtifact {
    pub artifact_id: String,
    pub file_path: String,
}

pub async fn conversation_owner(
    db: &SqlitePool,
    conversation_id: &str,
) -> Result<Option<(String, String)>> {
    sqlx::query_as::<_, (String, String)>("SELECT user_id, pipe_id FROM threads WHERE id = ?")
        .bind(conversation_id)
        .fetch_optional(db)
        .await
        .context("load conversation owner")
}

/// Whether the conversation on this pipe can only be read: the connection
/// it was held over is no longer there. Every conversation that took place
/// in a messenger is one of these.
pub async fn is_closed(db: &SqlitePool, pipe_id: &str) -> Result<bool> {
    let pipe: Option<(String, bool)> =
        sqlx::query_as("SELECT transport, active FROM pipes WHERE id = ?")
            .bind(pipe_id)
            .fetch_optional(db)
            .await
            .context("load the conversation's pipe")?;
    Ok(!matches!(pipe, Some((transport, true)) if transport == "web"))
}

pub async fn get_conversation(
    db: &SqlitePool,
    user_id: &str,
    conversation_id: &str,
) -> Result<Option<ConversationSummary>> {
    let row = sqlx::query_as::<_, (String, String, String, Option<String>, String, String, String, String, Option<String>, Option<String>, Option<String>, i64, String)>(
        r#"SELECT t.id, t.pipe_id, p.name, t.title, t.status, t.thread_kind, t.created_at,
                  COALESCE((SELECT m.created_at FROM messages m WHERE m.thread_id = t.id
                            ORDER BY julianday(m.created_at) DESC, m.id DESC LIMIT 1), t.created_at) AS last_activity_at,
                  (SELECT r.id FROM conversation_runs r
                   WHERE r.thread_id = t.id AND r.status IN ('queued','running','waiting_for_approval','cancelling')
                   ORDER BY julianday(r.created_at) DESC, r.id DESC LIMIT 1) AS active_run_id,
                  t.saved_at,
                  (SELECT NULLIF(TRIM(m.content), '') FROM messages m
                   WHERE m.thread_id = t.id AND m.role IN ('user','assistant') AND TRIM(m.content) <> ''
                   ORDER BY julianday(m.created_at) DESC, m.id DESC LIMIT 1) AS preview,
                  (SELECT COUNT(*) FROM messages m
                   WHERE m.thread_id = t.id AND m.role IN ('user','assistant') AND TRIM(m.content) <> '') AS message_count,
                  CASE WHEN p.active = 1 AND p.transport = 'web' THEN 'web' ELSE 'closed' END
           FROM threads t JOIN pipes p ON p.id = t.pipe_id
           WHERE t.user_id = ? AND t.id = ?"#,
    )
    .bind(user_id)
    .bind(conversation_id)
    .fetch_optional(db)
    .await
    .context("load conversation")?;
    row.map(|r| ConversationSummary {
        id: r.0,
        channel_id: r.1,
        channel_name: r.2,
        title: r.3,
        status: r.4,
        can_save: can_be_saved(&r.5),
        kind: r.5,
        created_at: r.6,
        last_activity_at: r.7,
        active_run_id: r.8,
        saved_at: r.9,
        preview: r.10,
        message_count: r.11,
        channel_kind: r.12,
    })
    .map(ConversationSummary::canonicalized)
    .transpose()
}

/// The newest `limit` messages of a conversation, oldest first.
pub async fn list_messages(
    db: &SqlitePool,
    conversation_id: &str,
    limit: i64,
) -> Result<Vec<ConversationMessage>> {
    Ok(newest_messages(db, conversation_id, limit).await?.messages)
}

/// Which part of a conversation is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagePart {
    /// The newest messages.
    Newest,
    /// The messages just older than this one, without it.
    Before(String),
    /// The messages just newer than this one, without it.
    After(String),
    /// A part with this message in it: about half older, the rest newer.
    Around(String),
    /// The same, around the place of this card in the conversation.
    AroundCard(String),
}

/// One part of a conversation, oldest first, and whether the conversation
/// has stored messages on either side of it.
#[derive(Debug, Clone, Serialize)]
pub struct MessagePage {
    pub messages: Vec<ConversationMessage>,
    pub has_older: bool,
    pub has_newer: bool,
}

/// How many messages one answer carries at most, and a page by default.
pub const MESSAGES_MAX: i64 = 200;
pub const MESSAGES_PAGE_DEFAULT: i64 = 100;

/// A message's place in its conversation: the instant it was written or
/// said, then the order it was stored in. Spoken messages carry the time
/// they were said, so the stored order alone is not the order of the
/// conversation; and two messages may share an instant.
#[derive(Debug, Clone, Copy)]
struct Place {
    instant: f64,
    rowid: i64,
}

type MessageRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    f64,
    i64,
    i64,
    i64,
);

const MESSAGE_COLUMNS: &str = "id, role, content, created_at, tool_calls_json, tool_call_id, attachments_json, compacted, card_id, spoken, about_card_id, about_card_title, julianday(created_at), rowid, paused, failed";

fn message_from_row(r: MessageRow) -> Result<(ConversationMessage, Place)> {
    let place = Place {
        instant: r.12,
        rowid: r.13,
    };
    let message = ConversationMessage {
        id: r.0,
        role: r.1,
        content: r.2,
        created_at: r.3,
        tool_calls: r.4.and_then(|v| serde_json::from_str(&v).ok()),
        tool_call_id: r.5,
        attachments: r.6.and_then(|v| serde_json::from_str(&v).ok()),
        compacted: r.7 != 0,
        card_id: r.8,
        spoken: r.9 != 0,
        about_card_id: r.10,
        about_card_title: r.11,
        paused: r.14 != 0,
        failed: r.15 != 0,
    }
    .canonicalized()?;
    Ok((message, place))
}

/// The statement behind `messages_beside`. The place is written so that
/// the index can start at it: `instant <= ?` is the range it seeks to, the
/// rest only tells messages of the same instant apart.
fn beside_sql(from_a_place: bool, older: bool) -> String {
    match (from_a_place, older) {
        (false, _) => format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE thread_id = ? \
         ORDER BY julianday(created_at) DESC, rowid DESC LIMIT ?"
        ),
        (true, true) => format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE thread_id = ? \
         AND julianday(created_at) <= ? AND (julianday(created_at) < ? OR rowid < ?) \
         ORDER BY julianday(created_at) DESC, rowid DESC LIMIT ?"
        ),
        (true, false) => format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE thread_id = ? \
         AND julianday(created_at) >= ? AND (julianday(created_at) > ? OR rowid > ?) \
         ORDER BY julianday(created_at) ASC, rowid ASC LIMIT ?"
        ),
    }
}

/// Up to `count` messages on one side of a place, nearest first, read in
/// the order of `idx_messages_thread_order` — nothing is sorted and nothing
/// before the place is walked over. `None` is the conversation's newest end
/// (for older ones only).
async fn messages_beside(
    db: &SqlitePool,
    conversation_id: &str,
    place: Option<Place>,
    older: bool,
    count: i64,
) -> Result<Vec<(ConversationMessage, Place)>> {
    if count <= 0 {
        return Ok(Vec::new());
    }
    let sql = beside_sql(place.is_some(), older);
    let mut query = sqlx::query_as::<_, MessageRow>(sqlx::AssertSqlSafe(sql)).bind(conversation_id);
    if let Some(place) = place {
        query = query
            .bind(place.instant)
            .bind(place.instant)
            .bind(place.rowid);
    }
    query
        .bind(count)
        .fetch_all(db)
        .await
        .context("list conversation messages")?
        .into_iter()
        .map(message_from_row)
        .collect()
}

async fn newest_messages(
    db: &SqlitePool,
    conversation_id: &str,
    limit: i64,
) -> Result<MessagePage> {
    let limit = limit.clamp(1, MESSAGES_MAX);
    let mut rows = messages_beside(db, conversation_id, None, true, limit + 1).await?;
    let has_older = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    Ok(MessagePage {
        messages: rows.into_iter().rev().map(|(message, _)| message).collect(),
        has_older,
        has_newer: false,
    })
}

/// The message a part is counted from, if it is in this conversation.
async fn message_at(
    db: &SqlitePool,
    conversation_id: &str,
    column: &str,
    value: &str,
) -> Result<Option<(ConversationMessage, Place)>> {
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages WHERE thread_id = ? AND {column} = ? \
         ORDER BY julianday(created_at) DESC, rowid DESC LIMIT 1"
    );
    sqlx::query_as::<_, MessageRow>(sqlx::AssertSqlSafe(sql))
        .bind(conversation_id)
        .bind(value)
        .fetch_optional(db)
        .await
        .context("find the message a page is counted from")?
        .map(message_from_row)
        .transpose()
}

/// One part of a conversation. `None` when the message or card the part is
/// counted from is not in this conversation. `limit` is clamped to 1..=200.
pub async fn page_messages(
    db: &SqlitePool,
    conversation_id: &str,
    part: &MessagePart,
    limit: i64,
) -> Result<Option<MessagePage>> {
    let limit = limit.clamp(1, MESSAGES_MAX);
    let (column, value, around) = match part {
        MessagePart::Newest => return newest_messages(db, conversation_id, limit).await.map(Some),
        MessagePart::Before(id) | MessagePart::After(id) => ("id", id, false),
        MessagePart::Around(id) => ("id", id, true),
        MessagePart::AroundCard(card_id) => ("card_id", card_id, true),
    };
    let Some((message, place)) = message_at(db, conversation_id, column, value).await? else {
        return Ok(None);
    };

    if !around {
        // One more than asked for says whether the conversation goes on
        // beyond this page; on the other side there is the message itself.
        let older = matches!(part, MessagePart::Before(_));
        let mut rows = messages_beside(db, conversation_id, Some(place), older, limit + 1).await?;
        let more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        if older {
            rows.reverse();
        }
        return Ok(Some(MessagePage {
            messages: rows.into_iter().map(|(message, _)| message).collect(),
            has_older: if older { more } else { true },
            has_newer: if older { true } else { more },
        }));
    }

    // About half older, the message, the rest newer; where one side has
    // fewer than its share, the other side gets what is left.
    let beside = limit - 1;
    let mut older = messages_beside(db, conversation_id, Some(place), true, beside / 2 + 1).await?;
    let mut has_older = older.len() as i64 > beside / 2;
    older.truncate((beside / 2) as usize);
    let wanted_newer = beside - older.len() as i64;
    let mut newer =
        messages_beside(db, conversation_id, Some(place), false, wanted_newer + 1).await?;
    let has_newer = newer.len() as i64 > wanted_newer;
    newer.truncate(wanted_newer as usize);
    let left = wanted_newer - newer.len() as i64;
    if left > 0 && has_older {
        let from = older.last().map_or(place, |(_, place)| *place);
        let mut more = messages_beside(db, conversation_id, Some(from), true, left + 1).await?;
        has_older = more.len() as i64 > left;
        more.truncate(left as usize);
        older.extend(more);
    }
    let messages = older
        .into_iter()
        .rev()
        .chain(std::iter::once((message, place)))
        .chain(newer)
        .map(|(message, _)| message)
        .collect();
    Ok(Some(MessagePage {
        messages,
        has_older,
        has_newer,
    }))
}

pub async fn list_runs(db: &SqlitePool, conversation_id: &str) -> Result<Vec<ConversationRun>> {
    let rows = sqlx::query_as::<_, (String, String, String, Option<String>, String, Option<String>, Option<String>)>(
        "SELECT id, client_message_id, status, error_code, created_at, started_at, completed_at FROM conversation_runs WHERE thread_id = ? ORDER BY julianday(created_at) DESC, id DESC LIMIT 20",
    )
    .bind(conversation_id)
    .fetch_all(db)
    .await
    .context("list conversation runs")?;
    rows.into_iter()
        .map(|r| {
            ConversationRun {
                id: r.0,
                client_message_id: r.1,
                status: r.2,
                error_code: r.3,
                created_at: r.4,
                started_at: r.5,
                completed_at: r.6,
            }
            .canonicalized()
        })
        .collect()
}

pub async fn list_events(
    db: &SqlitePool,
    user_id: &str,
    after: i64,
    conversation_id: Option<&str>,
) -> Result<Vec<ConversationEvent>> {
    let rows = if let Some(conversation_id) = conversation_id {
        sqlx::query_as::<_, (i64, String, String, Option<String>, String, Option<String>, String, String)>(
            "SELECT id, user_id, thread_id, run_id, event_type, entity_id, payload_json, created_at FROM conversation_events WHERE user_id = ? AND thread_id = ? AND id > ? ORDER BY id ASC LIMIT 500",
        ).bind(user_id).bind(conversation_id).bind(after).fetch_all(db).await?
    } else {
        sqlx::query_as::<_, (i64, String, String, Option<String>, String, Option<String>, String, String)>(
            "SELECT id, user_id, thread_id, run_id, event_type, entity_id, payload_json, created_at FROM conversation_events WHERE user_id = ? AND id > ? ORDER BY id ASC LIMIT 500",
        ).bind(user_id).bind(after).fetch_all(db).await?
    };
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let Ok(payload) = serde_json::from_str::<Value>(&row.6) else {
            continue;
        };
        events.push(
            ConversationEvent {
                id: row.0,
                user_id: row.1,
                conversation_id: row.2,
                run_id: row.3,
                event_type: row.4,
                entity_id: row.5,
                payload,
                created_at: row.7,
            }
            .canonicalized()?,
        );
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn setup_db() -> SqlitePool {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        db
    }

    async fn seed_user_and_pipe(db: &SqlitePool) -> (String, String) {
        let user_id = uuid::Uuid::new_v4().to_string();
        let pipe_id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash) VALUES (?, ?, 'Test', 'x')")
            .bind(&user_id).bind(&user_id).execute(db).await.unwrap();
        sqlx::query("INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url) VALUES (?, ?, 'Web', 'web', 't', '')")
            .bind(&pipe_id).bind(&user_id).execute(db).await.unwrap();
        (user_id, pipe_id)
    }

    async fn seed_thread(
        db: &SqlitePool,
        user_id: &str,
        pipe_id: &str,
        created_at: &str,
        kind: &str,
    ) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO threads (id, pipe_id, user_id, status, thread_kind, created_at, started_at) VALUES (?, ?, ?, 'active', ?, ?, ?)")
            .bind(&id).bind(pipe_id).bind(user_id).bind(kind).bind(created_at).bind(created_at).execute(db).await.unwrap();
        id
    }

    #[test]
    fn cursor_round_trips_and_rejects_garbage() {
        let cursor = ListCursor {
            last_activity_at: "2026-09-04T07:16:46.906Z".into(),
            id: "abc".into(),
        };
        assert_eq!(ListCursor::decode(&cursor.encode()).unwrap(), cursor);
        let legacy = ListCursor::decode("2026-09-04 07:16:46|legacy").unwrap();
        assert_eq!(legacy.last_activity_at, "2026-09-04T07:16:46.000Z");
        assert!(ListCursor::decode("").is_err());
        assert!(ListCursor::decode("no-separator").is_err());
        assert!(ListCursor::decode("|missing-activity").is_err());
    }

    #[tokio::test]
    async fn mixed_timestamp_formats_are_canonical_and_paginate_by_instant() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let oldest = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08 21:30:00",
            "conversation",
        )
        .await;
        let middle = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08T23:45:00+02:00",
            "conversation",
        )
        .await;
        let newest = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08T21:50:00.000Z",
            "conversation",
        )
        .await;

        let first = list_conversations(&db, &user_id, 2, None, None)
            .await
            .unwrap();
        assert_eq!(
            first
                .conversations
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec![newest.as_str(), middle.as_str()]
        );
        assert!(
            first
                .conversations
                .iter()
                .all(|item| item.created_at.ends_with('Z'))
        );

        let second = list_conversations(&db, &user_id, 2, first.next_cursor.as_ref(), None)
            .await
            .unwrap();
        assert_eq!(second.conversations.len(), 1);
        assert_eq!(second.conversations[0].id, oldest);
        assert!(second.next_cursor.is_none());
    }

    #[tokio::test]
    async fn future_activity_is_filtered_before_keyset_pagination() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let older = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08T08:00:00Z",
            "conversation",
        )
        .await;
        let newer = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08T09:00:00Z",
            "conversation",
        )
        .await;
        for hour in 0..3 {
            seed_thread(
                &db,
                &user_id,
                &pipe_id,
                &format!("2099-01-01T0{hour}:00:00Z"),
                "conversation",
            )
            .await;
        }

        let first = list_conversations(&db, &user_id, 1, None, None)
            .await
            .unwrap();
        assert_eq!(first.conversations.len(), 1);
        assert_eq!(first.conversations[0].id, newer);
        assert!(first.conversations[0].last_activity_at.ends_with('Z'));

        let second = list_conversations(&db, &user_id, 1, first.next_cursor.as_ref(), None)
            .await
            .unwrap();
        assert_eq!(second.conversations.len(), 1);
        assert_eq!(second.conversations[0].id, older);
        assert!(second.next_cursor.is_none());
    }

    #[tokio::test]
    async fn list_pages_through_every_conversation_exactly_once() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let mut expected = Vec::new();
        for day in 1..=5 {
            expected.push(
                seed_thread(
                    &db,
                    &user_id,
                    &pipe_id,
                    &format!("2026-09-0{day} 10:00:00"),
                    "conversation",
                )
                .await,
            );
        }
        // Two threads share an activity timestamp so the id tie-breaker is exercised.
        expected.push(
            seed_thread(
                &db,
                &user_id,
                &pipe_id,
                "2026-09-05 10:00:00",
                "conversation",
            )
            .await,
        );

        let mut seen = Vec::new();
        let mut cursor = None;
        let mut pages = 0;
        loop {
            let page = list_conversations(&db, &user_id, 2, cursor.as_ref(), None)
                .await
                .unwrap();
            assert!(page.conversations.len() <= 2);
            seen.extend(page.conversations.iter().map(|c| c.id.clone()));
            pages += 1;
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(seen.len(), expected.len());
        let mut unique = seen.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            expected.len(),
            "no conversation may repeat across pages"
        );
        // Newest activity first.
        let first_two: Vec<_> = seen.iter().take(2).collect();
        assert!(first_two.contains(&&expected[4]) && first_two.contains(&&expected[5]));
        assert_eq!(seen.last().unwrap(), &expected[0]);
    }

    #[tokio::test]
    async fn provisional_conversation_is_hidden_until_started() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let thread_id = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08 10:00:00",
            "conversation",
        )
        .await;
        sqlx::query("UPDATE threads SET started_at = NULL WHERE id = ?")
            .bind(&thread_id)
            .execute(&db)
            .await
            .unwrap();

        let hidden = list_conversations(&db, &user_id, 20, None, None)
            .await
            .unwrap();
        assert!(!hidden.conversations.iter().any(|item| item.id == thread_id));

        sqlx::query("UPDATE threads SET started_at = created_at WHERE id = ?")
            .bind(&thread_id)
            .execute(&db)
            .await
            .unwrap();
        let visible = list_conversations(&db, &user_id, 20, None, None)
            .await
            .unwrap();
        assert!(
            visible
                .conversations
                .iter()
                .any(|item| item.id == thread_id)
        );
    }

    #[tokio::test]
    async fn the_saved_filter_is_stable_and_every_listed_conversation_can_be_saved() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let normal = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08 10:00:00",
            "conversation",
        )
        .await;
        let unsaved = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-08 11:00:00",
            "conversation",
        )
        .await;
        sqlx::query("UPDATE threads SET saved_at = '2026-09-08 12:00:00' WHERE id = ?")
            .bind(&normal)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES ('preview', ?, ?, 'assistant', 'Latest useful reply', '2026-09-08 12:00:00')")
            .bind(&pipe_id)
            .bind(&normal)
            .execute(&db)
            .await
            .unwrap();

        let saved = list_conversations(&db, &user_id, 20, None, Some(true))
            .await
            .unwrap();
        assert_eq!(saved.conversations.len(), 1);
        assert_eq!(saved.conversations[0].id, normal);
        assert_eq!(
            saved.conversations[0].preview.as_deref(),
            Some("Latest useful reply")
        );
        assert!(saved.conversations[0].can_save);

        let all = list_conversations(&db, &user_id, 20, None, None)
            .await
            .unwrap();
        assert_eq!(all.conversations.len(), 2);
        assert!(all.conversations.iter().any(|item| item.id == unsaved));
        // There is one kind of conversation on the list, and it can be saved.
        for item in &all.conversations {
            assert_eq!(item.kind, "conversation");
            assert!(item.can_save);
        }

        // The Selu chat and the notebook are not on the list — not even when
        // a `saved_at` found its way onto them — and cannot be saved.
        let main = seed_thread(&db, &user_id, &pipe_id, "2026-09-08 09:00:00", "main").await;
        let notebook =
            seed_thread(&db, &user_id, &pipe_id, "2026-09-08 09:30:00", "notebook").await;
        sqlx::query("UPDATE threads SET saved_at = '2026-09-08 12:00:00' WHERE id IN (?, ?)")
            .bind(&main)
            .bind(&notebook)
            .execute(&db)
            .await
            .unwrap();
        for filter in [None, Some(true), Some(false)] {
            let page = list_conversations(&db, &user_id, 20, None, filter)
                .await
                .unwrap();
            assert!(
                page.conversations
                    .iter()
                    .all(|item| item.id != main && item.id != notebook)
            );
        }
        let fetched = get_conversation(&db, &user_id, &main)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.kind, "main");
        assert!(!fetched.can_save);
        assert!(can_be_saved("conversation"));
        assert!(!can_be_saved("notebook"));
    }

    #[tokio::test]
    async fn delete_removes_thread_and_dependents() {
        let db = setup_db().await;
        let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
        let thread_id = seed_thread(
            &db,
            &user_id,
            &pipe_id,
            "2026-09-01 10:00:00",
            "conversation",
        )
        .await;
        sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content) VALUES ('m1', ?, ?, 'user', 'hi')")
            .bind(&pipe_id).bind(&thread_id).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO conversation_runs (id, thread_id, user_id, client_message_id, status) VALUES ('r1', ?, ?, 'c1', 'completed')")
            .bind(&thread_id).bind(&user_id).execute(&db).await.unwrap();
        let bus = ConversationEventBus::new();
        bus.publish(
            &db,
            &user_id,
            &thread_id,
            Some("r1"),
            "run.created",
            None,
            serde_json::json!({}),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO thread_artifacts (id, thread_id, user_id, filename, mime_type, size_bytes, file_path) VALUES ('a1', ?, ?, 'f.txt', 'text/plain', 1, '/nonexistent/f.txt')")
            .bind(&thread_id).bind(&user_id).execute(&db).await.unwrap();

        // Another user's id must not be able to delete it.
        assert!(
            delete_conversation(&db, "someone-else", &thread_id)
                .await
                .is_err()
        );
        assert!(
            get_conversation(&db, &user_id, &thread_id)
                .await
                .unwrap()
                .is_some()
        );

        let artifacts = delete_conversation(&db, &user_id, &thread_id)
            .await
            .unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].artifact_id, "a1");
        assert!(
            get_conversation(&db, &user_id, &thread_id)
                .await
                .unwrap()
                .is_none()
        );
        for (table, statement) in [
            (
                "messages",
                "SELECT COUNT(*) FROM messages WHERE thread_id = ?",
            ),
            (
                "conversation_runs",
                "SELECT COUNT(*) FROM conversation_runs WHERE thread_id = ?",
            ),
            (
                "conversation_events",
                "SELECT COUNT(*) FROM conversation_events WHERE thread_id = ?",
            ),
            (
                "thread_artifacts",
                "SELECT COUNT(*) FROM thread_artifacts WHERE thread_id = ?",
            ),
        ] {
            let count: i64 = sqlx::query_scalar(statement)
                .bind(&thread_id)
                .fetch_one(&db)
                .await
                .unwrap();
            assert_eq!(count, 0, "{table} still references the deleted thread");
        }
    }

    // ── Reading a conversation part by part ──────────────────────────────

    async fn seed_message(db: &SqlitePool, pipe_id: &str, thread_id: &str, id: &str, at: &str) {
        sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, 'user', ?, ?)")
            .bind(id).bind(pipe_id).bind(thread_id).bind(format!("says {id}")).bind(at)
            .execute(db).await.unwrap();
    }

    fn ids(page: &MessagePage) -> Vec<&str> {
        page.messages.iter().map(|m| m.id.as_str()).collect()
    }

    async fn page(db: &SqlitePool, thread: &str, part: MessagePart, limit: i64) -> MessagePage {
        page_messages(db, thread, &part, limit)
            .await
            .unwrap()
            .expect("the part is counted from a message of this conversation")
    }

    /// Six messages whose order is not the order they were stored in:
    /// `e` was spoken and stored last with the time it was said, `b` and
    /// `c` share an instant, and `f` came in the old format without a `T`.
    /// The conversation reads a e b c f d.
    async fn small_conversation(db: &SqlitePool) -> (String, String) {
        let (user_id, pipe_id) = seed_user_and_pipe(db).await;
        let thread = seed_thread(db, &user_id, &pipe_id, "2026-12-01T09:00:00.000Z", "main").await;
        let other = seed_thread(db, &user_id, &pipe_id, "2026-12-01T09:00:00.000Z", "chat").await;
        for (id, at) in [
            ("a", "2026-12-01T10:00:00.000Z"),
            ("b", "2026-12-01T10:00:01.000Z"),
            ("c", "2026-12-01T10:00:01.000Z"),
            ("d", "2026-12-01T10:00:05.000Z"),
            ("f", "2026-12-01 10:00:03"),
            ("e", "2026-12-01T10:00:00.500Z"),
        ] {
            seed_message(db, &pipe_id, &thread, id, at).await;
            // Another conversation's messages lie between them.
            seed_message(db, &pipe_id, &other, &format!("other-{id}"), at).await;
        }
        sqlx::query("UPDATE messages SET spoken = 1 WHERE id = 'e'")
            .execute(db)
            .await
            .unwrap();
        (thread, other)
    }

    #[tokio::test]
    async fn a_page_follows_the_conversations_order_not_the_stored_one() {
        let db = setup_db().await;
        let (thread, other) = small_conversation(&db).await;
        use MessagePart::*;

        let all = page(&db, &thread, Newest, 200).await;
        assert_eq!(ids(&all), ["a", "e", "b", "c", "f", "d"]);
        assert!(!all.has_older && !all.has_newer);
        assert!(all.messages[1].spoken);
        assert_eq!(all.messages[4].created_at, "2026-12-01T10:00:03.000Z");
        // `list_messages` is the same reading.
        let listed = list_messages(&db, &thread, 200).await.unwrap();
        assert_eq!(listed.len(), 6);
        assert_eq!(listed[1].id, "e");

        // Backwards, two at a time.
        let newest = page(&db, &thread, Newest, 2).await;
        assert_eq!(ids(&newest), ["f", "d"]);
        assert!(newest.has_older && !newest.has_newer);
        let middle = page(&db, &thread, Before("f".into()), 2).await;
        assert_eq!(ids(&middle), ["b", "c"]);
        assert!(middle.has_older && middle.has_newer);
        let oldest = page(&db, &thread, Before("b".into()), 2).await;
        assert_eq!(ids(&oldest), ["a", "e"]);
        assert!(!oldest.has_older && oldest.has_newer);
        // Between two of the same instant the stored order decides.
        let tie = page(&db, &thread, Before("c".into()), 1).await;
        assert_eq!(ids(&tie), ["b"]);
        let nothing = page(&db, &thread, Before("a".into()), 2).await;
        assert!(nothing.messages.is_empty());
        assert!(!nothing.has_older && nothing.has_newer);

        // Forwards.
        let next = page(&db, &thread, After("e".into()), 2).await;
        assert_eq!(ids(&next), ["b", "c"]);
        assert!(next.has_older && next.has_newer);
        let tie = page(&db, &thread, After("b".into()), 1).await;
        assert_eq!(ids(&tie), ["c"]);
        let last = page(&db, &thread, After("c".into()), 2).await;
        assert_eq!(ids(&last), ["f", "d"]);
        assert!(last.has_older && !last.has_newer);
        let nothing = page(&db, &thread, After("d".into()), 2).await;
        assert!(nothing.messages.is_empty());
        assert!(nothing.has_older && !nothing.has_newer);

        // Around a message: half older, the message, the rest newer — and
        // at an end the other side gets what is left.
        let around = page(&db, &thread, Around("c".into()), 3).await;
        assert_eq!(ids(&around), ["b", "c", "f"]);
        assert!(around.has_older && around.has_newer);
        let around = page(&db, &thread, Around("c".into()), 4).await;
        assert_eq!(ids(&around), ["b", "c", "f", "d"]);
        assert!(around.has_older && !around.has_newer);
        let at_the_start = page(&db, &thread, Around("a".into()), 3).await;
        assert_eq!(ids(&at_the_start), ["a", "e", "b"]);
        assert!(!at_the_start.has_older && at_the_start.has_newer);
        let at_the_end = page(&db, &thread, Around("d".into()), 3).await;
        assert_eq!(ids(&at_the_end), ["c", "f", "d"]);
        assert!(at_the_end.has_older && !at_the_end.has_newer);
        let alone = page(&db, &thread, Around("c".into()), 1).await;
        assert_eq!(ids(&alone), ["c"]);
        assert!(alone.has_older && alone.has_newer);
        let everything = page(&db, &thread, Around("e".into()), 200).await;
        assert_eq!(ids(&everything), ["a", "e", "b", "c", "f", "d"]);
        assert!(!everything.has_older && !everything.has_newer);

        // Around a card's place; of several the newest in the conversation.
        sqlx::query("UPDATE messages SET card_id = 'card-1' WHERE id IN ('e', 'c')")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET card_id = 'card-2' WHERE id = 'other-a'")
            .execute(&db)
            .await
            .unwrap();
        let card = page(&db, &thread, AroundCard("card-1".into()), 3).await;
        assert_eq!(ids(&card), ["b", "c", "f"]);
        assert_eq!(card.messages[1].card_id.as_deref(), Some("card-1"));

        // What names nothing in this conversation: an unknown id, a message
        // or a card of another conversation, a card id where a message id
        // is asked for.
        for part in [
            Before("nothing".into()),
            After("nothing".into()),
            Around("nothing".into()),
            AroundCard("nothing".into()),
            Before("other-a".into()),
            After("other-a".into()),
            Around("other-a".into()),
            AroundCard("card-2".into()),
            Around("card-1".into()),
        ] {
            assert!(
                page_messages(&db, &thread, &part, 10)
                    .await
                    .unwrap()
                    .is_none(),
                "{part:?}"
            );
        }
        let theirs = page(&db, &other, Around("other-a".into()), 1).await;
        assert_eq!(ids(&theirs), ["other-a"]);

        // An empty conversation has a newest part: nothing.
        let empty = page(&db, "no-such-conversation", Newest, 10).await;
        assert!(empty.messages.is_empty() && !empty.has_older && !empty.has_newer);
    }

    /// 457 messages with ties and spoken ones stored out of order, between
    /// the messages of another conversation.
    async fn long_conversation(db: &SqlitePool) -> (String, Vec<String>) {
        let (user_id, pipe_id) = seed_user_and_pipe(db).await;
        let thread = seed_thread(db, &user_id, &pipe_id, "2026-12-01T09:00:00.000Z", "main").await;
        let other = seed_thread(db, &user_id, &pipe_id, "2026-12-01T09:00:00.000Z", "chat").await;
        let at = |second: i64, milli: i64| {
            format!(
                "2026-12-01T{:02}:{:02}:{:02}.{milli:03}Z",
                10 + second / 3600,
                second / 60 % 60,
                second % 60
            )
        };
        // (instant, stored order, id): what the order must come out as.
        let mut expected: Vec<(i64, usize, String)> = Vec::new();
        for i in 0..457usize {
            let id = format!("m{i:03}");
            // Three in a row share an instant; every 11th was spoken, and
            // is stored now with a time 40 seconds back.
            let milli = if i % 11 == 10 {
                ((i / 3) as i64 * 2 - 40) * 1000 + 500
            } else {
                (i / 3) as i64 * 2000
            };
            let milli = milli.max(0);
            seed_message(db, &pipe_id, &thread, &id, &at(milli / 1000, milli % 1000)).await;
            seed_message(
                db,
                &pipe_id,
                &other,
                &format!("o{i:03}"),
                &at(milli / 1000, 0),
            )
            .await;
            expected.push((milli, i, id));
        }
        expected.sort();
        (thread, expected.into_iter().map(|(_, _, id)| id).collect())
    }

    #[tokio::test]
    async fn walking_a_long_conversation_meets_every_message_exactly_once() {
        let db = setup_db().await;
        let (thread, expected) = long_conversation(&db).await;
        use MessagePart::*;
        assert_ne!(
            expected,
            {
                let mut stored = expected.clone();
                stored.sort();
                stored
            },
            "the conversation's order differs from the stored one"
        );

        // Backwards from the newest.
        let mut seen: Vec<String> = Vec::new();
        let mut current = page(&db, &thread, Newest, 50).await;
        assert!(!current.has_newer);
        let mut pages = 1;
        loop {
            assert!(current.messages.len() <= 50);
            let first = current.messages[0].id.clone();
            seen.splice(0..0, current.messages.iter().map(|m| m.id.clone()));
            if !current.has_older {
                break;
            }
            assert_eq!(current.messages.len(), 50);
            current = page(&db, &thread, Before(first), 50).await;
            assert!(current.has_newer);
            pages += 1;
        }
        assert_eq!(seen, expected);
        assert_eq!(pages, 10);

        // Forwards from the oldest.
        let mut seen = vec![expected[0].clone()];
        let mut pages = 0;
        loop {
            let current = page(&db, &thread, After(seen.last().unwrap().clone()), 50).await;
            assert!(current.has_older);
            seen.extend(current.messages.iter().map(|m| m.id.clone()));
            pages += 1;
            if !current.has_newer {
                break;
            }
            assert_eq!(current.messages.len(), 50);
        }
        assert_eq!(seen, expected);
        assert_eq!(pages, 10);

        // A page that ends exactly at an end says so.
        let exact = page(&db, &thread, Before(expected[50].clone()), 50).await;
        assert_eq!(exact.messages.len(), 50);
        assert!(!exact.has_older && exact.has_newer);
        let exact = page(&db, &thread, After(expected[406].clone()), 50).await;
        assert_eq!(exact.messages.len(), 50);
        assert!(exact.has_older && !exact.has_newer);

        // Around, in the middle, at every place in the conversation.
        for (index, id) in expected.iter().enumerate().step_by(7) {
            let around = page(&db, &thread, Around(id.clone()), 21).await;
            let start = index.saturating_sub(10).min(expected.len() - 21);
            assert_eq!(ids(&around), &expected[start..start + 21], "around {id}");
            assert_eq!(around.has_older, start > 0, "around {id}");
            assert_eq!(around.has_newer, start + 21 < expected.len(), "around {id}");
        }

        // The limit: 100 is not the service's business, 1..=200 is.
        for (asked, got) in [(-5, 1), (0, 1), (1, 1), (200, 200), (201, 200), (9999, 200)] {
            let newest = page(&db, &thread, Newest, asked).await;
            assert_eq!(newest.messages.len(), got, "limit {asked}");
            assert_eq!(ids(&newest), &expected[457 - got..], "limit {asked}");
            assert!(newest.has_older);
            let around = page(&db, &thread, Around(expected[230].clone()), asked).await;
            assert_eq!(around.messages.len(), got, "limit {asked}");
            let before = page(&db, &thread, Before(expected[456].clone()), asked).await;
            assert_eq!(ids(&before), &expected[456 - got..456], "limit {asked}");
        }
    }

    /// Every statement a page is read with walks the index in order: none
    /// sorts, and none reads the conversation from its end to the place.
    #[tokio::test]
    async fn pages_are_read_off_the_index_in_both_directions() {
        let db = setup_db().await;
        let (thread, _) = long_conversation(&db).await;
        for (from_a_place, older, seek) in [
            (false, true, "(thread_id=?)"),
            (true, true, "(thread_id=? AND <expr><?)"),
            (true, false, "(thread_id=? AND <expr>>?)"),
        ] {
            let sql = format!("EXPLAIN QUERY PLAN {}", beside_sql(from_a_place, older));
            let mut query = sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(sql))
                .bind(&thread);
            if from_a_place {
                query = query.bind(2461000.5_f64).bind(2461000.5_f64).bind(1_i64);
            }
            let plan: Vec<String> = query
                .bind(10_i64)
                .fetch_all(&db)
                .await
                .unwrap()
                .into_iter()
                .map(|step| step.3)
                .collect();
            assert_eq!(
                plan,
                [format!(
                    "SEARCH messages USING INDEX idx_messages_thread_order {seek}"
                )],
                "from a place: {from_a_place}, older: {older}"
            );
        }
    }

    /// How long a conversation takes to read, before and after the index
    /// of migration 0138, and how large the answers are. Not a test of
    /// anything — run it by hand:
    ///
    /// `cargo test -p selu-orchestrator --bin selu-orchestrator measure_reading_a_long_conversation -- --ignored --nocapture`
    ///
    /// It writes one scratch database per size under `target/test-scratch`
    /// and removes it again.
    #[tokio::test]
    #[ignore = "a measurement, run by hand"]
    async fn measure_reading_a_long_conversation() {
        use std::time::{Duration, Instant};

        const OLD_SQL: &str = "SELECT id, role, content, created_at, tool_calls_json, tool_call_id, attachments_json, compacted, card_id, spoken, about_card_id, about_card_title FROM messages WHERE thread_id = ? ORDER BY julianday(created_at) DESC, rowid DESC LIMIT ?";
        type OldRow = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
            i64,
            Option<String>,
            Option<String>,
        );
        const INDEX: &str =
            "CREATE INDEX idx_messages_thread_order ON messages(thread_id, julianday(created_at))";
        const ROUNDS: usize = 21;

        fn median(mut times: Vec<Duration>) -> f64 {
            times.sort();
            times[times.len() / 2].as_secs_f64() * 1000.0
        }
        // A small generator of its own, so every run seeds the same rows.
        struct Dice(u64);
        impl Dice {
            fn roll(&mut self, below: u64) -> u64 {
                self.0 = self
                    .0
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (self.0 >> 33) % below
            }
        }
        fn markdown(dice: &mut Dice) -> String {
            let length = 1000 + dice.roll(3000) as usize;
            let mut text = String::from("## What I found\n\n");
            while text.len() < length {
                text.push_str("- **A point** with `some code`, a [link](https://example.com/a/b) and a sentence that goes on for a while.\n");
                if dice.roll(4) == 0 {
                    text.push_str(
                        "\n| When | What |\n| --- | --- |\n| Tuesday | The roofer comes |\n\n",
                    );
                }
            }
            text
        }

        println!(
            "\n| messages | snapshot query before (no index) | now (index) | `before` page deep, no index | `before` page deep, index | JSON newest 200 | JSON newest 60 | JSON page of 100 | database |"
        );
        println!("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
        for size in [500usize, 5_000, 50_000] {
            let scratch = crate::test_scratch::Scratch::new("conversation-paging-measurement");
            let file = scratch.path().join("selu.db");
            let db =
                crate::persistence::db::connect(&format!("sqlite://{}?mode=rwc", file.display()))
                    .await
                    .unwrap();
            let (user_id, pipe_id) = seed_user_and_pipe(&db).await;
            let thread =
                seed_thread(&db, &user_id, &pipe_id, "2026-01-01T00:00:00.000Z", "main").await;

            let mut dice = Dice(size as u64);
            let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T08:00:00Z").unwrap();
            let mut tx = db.begin().await.unwrap();
            for i in 0..size {
                // One message every 90 seconds; a spoken one carries the
                // time it was said, some seconds before it was stored.
                let spoken = dice.roll(10) == 0;
                let mut millis = i as i64 * 90_000 + dice.roll(1000) as i64;
                if spoken {
                    millis -= 100_000 + dice.roll(200_000) as i64;
                }
                let at = (start + chrono::Duration::milliseconds(millis.max(0)))
                    .to_utc()
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string();
                let (role, content, tool_calls, tool_call_id): (
                    &str,
                    String,
                    Option<String>,
                    Option<String>,
                ) = match i % 10 {
                    0 | 3 | 6 | 8 => (
                        "user",
                        format!("Can you look at number {i} for me?"),
                        None,
                        None,
                    ),
                    1 | 4 | 9 => ("assistant", markdown(&mut dice), None, None),
                    2 | 5 => (
                        "assistant",
                        String::new(),
                        Some(format!(
                            r#"[{{"id":"call-{i}","name":"calendar__list_events","arguments":{{"from":"2026-03-01","to":"2026-03-08","query":"roofer"}}}}]"#
                        )),
                        None,
                    ),
                    _ => (
                        "tool",
                        format!(
                            r#"{{"events":[{{"title":"Roofer","start":"2026-03-03T09:00:00Z","place":"At home"}}],"count":1,"note":"{}"}}"#,
                            "x".repeat(dice.roll(600) as usize)
                        ),
                        None,
                        Some(format!("call-{}", i - 1)),
                    ),
                };
                let card_id = (i % 50 == 49).then(|| format!("card-{i}"));
                let attachments = (i % 40 == 0).then(|| {
                    format!(r#"[{{"artifact_id":"artifact-{i}","filename":"photo-{i}.jpg","mime_type":"image/jpeg","size_bytes":482113}}]"#)
                });
                let about = (i % 70 == 6).then(|| format!("card-{}", i.saturating_sub(7)));
                sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at, tool_calls_json, tool_call_id, attachments_json, card_id, spoken, about_card_id, about_card_title) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(uuid::Uuid::new_v4().to_string())
                    .bind(&pipe_id)
                    .bind(&thread)
                    .bind(role)
                    .bind(content)
                    .bind(at)
                    .bind(tool_calls)
                    .bind(tool_call_id)
                    .bind(attachments)
                    .bind(card_id)
                    .bind(spoken)
                    .bind(&about)
                    .bind(about.as_ref().map(|_| "The roofer wrote"))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();

            // The message a tenth of the way in: a page before it is deep
            // in the history.
            let deep: String = sqlx::query_scalar(
                "SELECT id FROM messages WHERE thread_id = ? ORDER BY julianday(created_at), rowid LIMIT 1 OFFSET ?",
            )
            .bind(&thread)
            .bind((size / 10).max(150) as i64)
            .fetch_one(&db)
            .await
            .unwrap();
            let deep = MessagePart::Before(deep);

            let mut old_without = Vec::new();
            let mut deep_without = Vec::new();
            sqlx::query("DROP INDEX idx_messages_thread_order")
                .execute(&db)
                .await
                .unwrap();
            for _ in 0..ROUNDS {
                let begun = Instant::now();
                let rows = sqlx::query_as::<_, OldRow>(OLD_SQL)
                    .bind(&thread)
                    .bind(200_i64)
                    .fetch_all(&db)
                    .await
                    .unwrap();
                old_without.push(begun.elapsed());
                assert_eq!(rows.len(), 200.min(size));
                let begun = Instant::now();
                let page = page_messages(&db, &thread, &deep, 100)
                    .await
                    .unwrap()
                    .unwrap();
                deep_without.push(begun.elapsed());
                assert_eq!(page.messages.len(), 100);
            }
            sqlx::query(INDEX).execute(&db).await.unwrap();
            let mut now = Vec::new();
            let mut deep_with = Vec::new();
            for _ in 0..ROUNDS {
                let begun = Instant::now();
                let page = page_messages(&db, &thread, &MessagePart::Newest, 200)
                    .await
                    .unwrap()
                    .unwrap();
                now.push(begun.elapsed());
                assert_eq!(page.messages.len(), 200.min(size));
                let begun = Instant::now();
                let page = page_messages(&db, &thread, &deep, 100)
                    .await
                    .unwrap()
                    .unwrap();
                deep_with.push(begun.elapsed());
                assert_eq!(page.messages.len(), 100);
            }

            let json = |page: &MessagePage| serde_json::to_vec(page).unwrap().len();
            let newest_200 = page(&db, &thread, MessagePart::Newest, 200).await;
            let newest_60 = page(&db, &thread, MessagePart::Newest, 60).await;
            let one_page = page(&db, &thread, deep.clone(), 100).await;
            db.close().await;
            let on_disk = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            println!(
                "| {size} | {:.2} ms | {:.2} ms | {:.2} ms | {:.2} ms | {} B | {} B | {} B | {:.1} MB |",
                median(old_without),
                median(now),
                median(deep_without),
                median(deep_with),
                json(&newest_200),
                json(&newest_60),
                json(&one_page),
                on_disk as f64 / 1_048_576.0,
            );
        }
    }
}
