//! Durable approvals: a tool call that waits for the user's yes or no.
//!
//! The call is stored exactly as it will run. Nothing about a waiting
//! approval lives only in memory, so the answer can come hours later, from
//! any of the user's clients, and after a restart.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::SqlitePool;
use tokio::sync::{oneshot, watch};

use crate::services::timestamps::to_rfc3339_utc;

/// How long a question stays open. After that what it was about has moved
/// on, and the Selu asks again if it still matters.
pub const OPEN_FOR_DAYS: i64 = 7;

pub const PENDING: &str = "pending";
pub const APPROVED: &str = "approved";
pub const DENIED: &str = "denied";
pub const EXPIRED: &str = "expired";

/// The runs that are waiting for an answer right now, and the questions
/// that are being put to the user this moment. This is all of an approval
/// that lives in memory: a run that is still there is told the answer and
/// goes on; when none is, the stored call is carried out.
#[derive(Clone, Default)]
pub struct ApprovalHub {
    waiters: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    /// Stored, but not yet announced. An answer waits until it is.
    asking: Arc<Mutex<HashMap<String, watch::Sender<()>>>>,
}

/// A question on its way to the user. For as long as this is held no answer
/// to it is taken, so that nobody hears the answer before the question.
pub struct Asking {
    hub: ApprovalHub,
    approval_id: String,
}

impl Drop for Asking {
    fn drop(&mut self) {
        // Whatever became of the question, the answers get through now.
        self.hub
            .asking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.approval_id);
    }
}

impl ApprovalHub {
    /// Wait for the answer to an approval.
    pub fn wait_for(&self, approval_id: &str) -> oneshot::Receiver<bool> {
        let (sender, receiver) = oneshot::channel();
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(approval_id.to_string(), sender);
        receiver
    }

    /// The run that waits for this answer, when one still does. Whoever
    /// takes it tells the run; nobody else can any more.
    pub fn waiter(&self, approval_id: &str) -> Option<oneshot::Sender<bool>> {
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(approval_id)
            .filter(|waiter| !waiter.is_closed())
    }

    /// A run stopped waiting.
    pub fn forget(&self, approval_id: &str) {
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(approval_id);
    }

    /// Hold answers to a question back until it has been announced: from
    /// before it is stored until the returned value is dropped.
    pub fn asking(&self, approval_id: &str) -> Asking {
        self.asking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(approval_id.to_string(), watch::Sender::new(()));
        Asking {
            hub: self.clone(),
            approval_id: approval_id.to_string(),
        }
    }

    /// Returns once the question has been announced — at once for one that
    /// is not being asked this moment.
    pub async fn announced(&self, approval_id: &str) {
        let asking = self
            .asking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(approval_id)
            .map(watch::Sender::subscribe);
        if let Some(mut asking) = asking {
            // Nothing is ever sent: this ends when the asking is over.
            while asking.changed().await.is_ok() {}
        }
    }

    /// How many answers to a question are being held back right now.
    #[cfg(test)]
    pub fn held_back(&self, approval_id: &str) -> usize {
        self.asking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(approval_id)
            .map_or(0, watch::Sender::receiver_count)
    }
}

/// Where an answer came from.
pub const VIA: &[&str] = &["app", "notification", "web", "voice"];

/// The kind of run that asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Somebody is in a conversation and the run waits for the answer.
    Chat,
    /// The Selu was looking around on its own. The run does not wait.
    Proactive,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Proactive => "proactive",
        }
    }
}

/// A call that has to be asked for.
#[derive(Debug, Clone)]
pub struct NewApproval<'a> {
    pub user_id: &'a str,
    pub run_id: Option<&'a str>,
    pub thread_id: Option<&'a str>,
    pub pipe_id: Option<&'a str>,
    pub mode: Mode,
    pub capability_id: &'a str,
    pub tool_name: &'a str,
    /// The tool as the model called it: what is run on "yes".
    pub call_name: &'a str,
    /// The arguments exactly as they will be passed.
    pub args: &'a Value,
    /// The tool's name in the user's language.
    pub tool_label: &'a str,
    /// One plain sentence: what will happen.
    pub summary: &'a str,
    pub risk: &'a str,
}

/// A stored approval, with everything needed to run it.
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    pub id: String,
    pub user_id: String,
    pub run_id: Option<String>,
    pub thread_id: Option<String>,
    /// The title of the conversation it was asked in, when it has one.
    pub thread_title: Option<String>,
    pub pipe_id: Option<String>,
    pub mode: String,
    pub capability_id: String,
    pub tool_name: String,
    pub call_name: String,
    pub args: Value,
    pub tool_label: String,
    pub summary: String,
    pub risk: String,
    pub status: String,
    pub decided_via: Option<String>,
    pub card_id: Option<String>,
    pub result: Option<Value>,
    pub error_code: Option<String>,
    pub executed_at: Option<String>,
    pub expires_at: String,
    pub created_at: String,
    pub decided_at: Option<String>,
    /// What the tool declared about the call: a text the person may change,
    /// and who it reaches.
    pub notes: CallNotes,
    /// The person changed the text before they allowed it.
    pub draft_edited: bool,
}

/// What a skill's tool declares about a call that has to be asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallNotes {
    pub draft: Option<DraftNote>,
    pub recipient: Option<RecipientNote>,
    /// The tool says whom it reaches (`recipient` in its manifest), so it
    /// is allowed per recipient and never as a whole — also for a call
    /// that did not say whom it reaches.
    pub per_recipient: bool,
}

/// A text in the call that the person may change before they allow it.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftNote {
    /// The argument that holds the text.
    pub field: String,
    /// What the text answers, shown above it.
    pub answers: Option<String>,
    pub max_chars: i64,
}

/// Who the call reaches.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipientNote {
    /// What the skill tells recipients apart by. Never shown.
    pub key: String,
    /// The name a person knows them by.
    pub name: Option<String>,
    /// "Just do it" can never be offered for this one.
    pub never: bool,
}

/// The longest text shown as what a draft answers.
pub const MAX_ANSWERS_CHARS: usize = 2000;

impl CallNotes {
    /// What a tool's declaration says about one call of it.
    pub fn of(tool: &crate::capabilities::manifest::ToolDefinition, args: &Value) -> Self {
        let text = |name: &str| {
            args.get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let draft = tool.draft.as_ref().and_then(|draft| {
            // Only a text that is there can be changed.
            args.get(&draft.field).and_then(Value::as_str)?;
            Some(DraftNote {
                field: draft.field.clone(),
                answers: draft
                    .answers
                    .as_deref()
                    .and_then(text)
                    .map(|answers| answers.chars().take(MAX_ANSWERS_CHARS).collect()),
                max_chars: draft.max_chars as i64,
            })
        });
        let recipient = tool.recipient.as_ref().and_then(|recipient| {
            let key = text(&recipient.key)?;
            Some(RecipientNote {
                key: key.chars().take(300).collect(),
                name: recipient
                    .name
                    .as_deref()
                    .and_then(text)
                    .map(|name| name.chars().take(120).collect()),
                never: recipient.never_for(key),
            })
        });
        Self {
            draft,
            recipient,
            per_recipient: tool.recipient.is_some(),
        }
    }
}

/// The text of a call that the person may change, as clients are shown it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DraftView {
    /// The text as it will be used.
    pub text: String,
    /// What it answers, when the skill said.
    pub answers: Option<String>,
    /// The longest it may be.
    pub max_chars: i64,
    /// The person changed it.
    pub edited: bool,
}

/// Who a call reaches, as clients are shown it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RecipientView {
    pub name: String,
}

/// An approval as clients are shown it. The arguments are the ones the user
/// is asked about; the internal name of the tool stays on the server.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ApprovalView {
    pub id: String,
    /// `pending`, `approved`, `denied` or `expired`.
    pub status: String,
    /// `chat`: asked in a conversation. `proactive`: the Selu asks on its own.
    pub mode: String,
    /// The tool's name in the user's language.
    pub tool_name: String,
    /// One plain sentence: what will happen.
    pub summary: String,
    /// `read`, `write`, `external` or `destructive`.
    pub risk: String,
    pub arguments: Value,
    /// The conversation it was asked in, when there is one.
    pub conversation_id: Option<String>,
    /// That conversation's title, when it has one: what the question is
    /// shown under.
    pub conversation_title: Option<String>,
    pub run_id: Option<String>,
    /// The card it waits on, when the Selu asked on its own.
    pub card_id: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    /// `app`, `notification`, `web` or `channel`.
    pub decided_via: Option<String>,
    /// How running it went, once it ran: `done` or `failed`.
    pub outcome: Option<String>,
    /// A text the person may change before they allow it. With it, clients
    /// offer Send, Edit and Not now.
    pub draft: Option<DraftView>,
    /// Who it reaches, when the skill said.
    pub recipient: Option<RecipientView>,
}

/// Arguments whose names start with an underscore are notes the model wrote
/// for the question itself; they are not part of what is run or shown.
pub fn public_args(args: &Value) -> Value {
    match args {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !key.starts_with('_'))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Approval {
    pub fn view(&self) -> ApprovalView {
        ApprovalView {
            id: self.id.clone(),
            status: self.status.clone(),
            mode: self.mode.clone(),
            tool_name: self.tool_label.clone(),
            summary: self.summary.clone(),
            risk: self.risk.clone(),
            arguments: public_args(&self.args),
            conversation_id: self.thread_id.clone(),
            conversation_title: self.thread_title.clone(),
            run_id: self.run_id.clone(),
            card_id: self.card_id.clone(),
            created_at: self.created_at.clone(),
            expires_at: self.expires_at.clone(),
            decided_at: self.decided_at.clone(),
            decided_via: self.decided_via.clone(),
            outcome: self.executed_at.as_ref().map(|_| {
                if self.error_code.is_some() {
                    "failed".to_string()
                } else {
                    "done".to_string()
                }
            }),
            draft: self.draft(),
            recipient: self
                .notes
                .recipient
                .as_ref()
                .and_then(|recipient| recipient.name.clone())
                .map(|name| RecipientView { name }),
        }
    }

    /// The text of this call the person may change, when there is one.
    pub fn draft(&self) -> Option<DraftView> {
        let draft = self.notes.draft.as_ref()?;
        Some(DraftView {
            text: self.args.get(&draft.field)?.as_str()?.to_string(),
            answers: draft.answers.clone(),
            max_chars: draft.max_chars,
            edited: self.draft_edited,
        })
    }

    pub fn is_pending(&self) -> bool {
        self.status == PENDING
    }
}

struct Row {
    id: String,
    user_id: String,
    run_id: Option<String>,
    thread_id: Option<String>,
    thread_title: Option<String>,
    pipe_id: Option<String>,
    mode: String,
    capability_id: String,
    tool_name: String,
    call_name: String,
    args_json: String,
    tool_label: String,
    summary: String,
    risk: String,
    status: String,
    decided_via: Option<String>,
    card_id: Option<String>,
    result_json: Option<String>,
    error_code: Option<String>,
    executed_at: Option<String>,
    expires_at: String,
    created_at: String,
    decided_at: Option<String>,
    draft_field: Option<String>,
    draft_answers: Option<String>,
    draft_max_chars: Option<i64>,
    draft_edited: bool,
    recipient_key: Option<String>,
    recipient_name: Option<String>,
    recipient_never: bool,
    per_recipient: bool,
}

impl From<Row> for Approval {
    fn from(row: Row) -> Self {
        Approval {
            id: row.id,
            user_id: row.user_id,
            run_id: row.run_id,
            thread_id: row.thread_id,
            thread_title: row
                .thread_title
                .map(|title| title.trim().to_string())
                .filter(|title| !title.is_empty()),
            pipe_id: row.pipe_id,
            mode: row.mode,
            capability_id: row.capability_id,
            tool_name: row.tool_name,
            call_name: row.call_name,
            args: serde_json::from_str(&row.args_json).unwrap_or(Value::Null),
            tool_label: row.tool_label,
            summary: row.summary,
            risk: row.risk,
            status: row.status,
            decided_via: row.decided_via,
            card_id: row.card_id,
            result: row
                .result_json
                .and_then(|json| serde_json::from_str(&json).ok()),
            error_code: row.error_code,
            executed_at: row.executed_at,
            expires_at: row.expires_at,
            created_at: row.created_at,
            decided_at: row.decided_at,
            notes: CallNotes {
                draft: row.draft_field.map(|field| DraftNote {
                    field,
                    answers: row.draft_answers,
                    max_chars: row
                        .draft_max_chars
                        .unwrap_or(crate::capabilities::manifest::DRAFT_MAX_CHARS as i64),
                }),
                recipient: row.recipient_key.map(|key| RecipientNote {
                    key,
                    name: row.recipient_name,
                    never: row.recipient_never,
                }),
                per_recipient: row.per_recipient,
            },
            draft_edited: row.draft_edited,
        }
    }
}

/// Store a call that waits for an answer, with nobody asked and no run
/// listening: for tests that start from a stored question. Everything else
/// asks through `services::approvals::ask`.
#[cfg(test)]
pub async fn create(
    db: &SqlitePool,
    new: &NewApproval<'_>,
    now: DateTime<Utc>,
) -> Result<Approval> {
    create_as(db, &uuid::Uuid::new_v4().to_string(), new, now).await
}

/// Store a call that waits for an answer under an id chosen beforehand, so
/// that whoever asks can listen for the answer before the question exists.
#[cfg(test)]
pub async fn create_as(
    db: &SqlitePool,
    id: &str,
    new: &NewApproval<'_>,
    now: DateTime<Utc>,
) -> Result<Approval> {
    create_with_notes(db, id, new, &CallNotes::default(), now).await
}

/// As [`create_as`], with what the tool declared about the call.
pub async fn create_with_notes(
    db: &SqlitePool,
    id: &str,
    new: &NewApproval<'_>,
    notes: &CallNotes,
    now: DateTime<Utc>,
) -> Result<Approval> {
    let (draft_field, draft_answers, draft_max_chars) = match &notes.draft {
        Some(draft) => (
            Some(draft.field.as_str()),
            draft.answers.as_deref(),
            Some(draft.max_chars),
        ),
        None => (None, None, None),
    };
    let (recipient_key, recipient_name, recipient_never) = match &notes.recipient {
        Some(recipient) => (
            Some(recipient.key.as_str()),
            recipient.name.as_deref(),
            recipient.never,
        ),
        None => (None, None, false),
    };
    let args_json = serde_json::to_string(new.args).context("serialize the stored call")?;
    let mode = new.mode.as_str();
    let created_at = to_rfc3339_utc(now);
    let expires_at = to_rfc3339_utc(now + Duration::days(OPEN_FOR_DAYS));
    sqlx::query!(
        "INSERT INTO approvals
            (id, user_id, run_id, thread_id, pipe_id, mode, capability_id, tool_name, call_name,
             args_json, tool_label, summary, risk, status, expires_at, created_at,
             draft_field, draft_answers, draft_max_chars,
             recipient_key, recipient_name, recipient_never, per_recipient)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        new.user_id,
        new.run_id,
        new.thread_id,
        new.pipe_id,
        mode,
        new.capability_id,
        new.tool_name,
        new.call_name,
        args_json,
        new.tool_label,
        new.summary,
        new.risk,
        expires_at,
        created_at,
        draft_field,
        draft_answers,
        draft_max_chars,
        recipient_key,
        recipient_name,
        recipient_never,
        notes.per_recipient
    )
    .execute(db)
    .await
    .context("store an approval")?;
    // Where the call's text came from: the tool's own skill or device, and
    // what the look that wants to make it was shown.
    use crate::activity::origins;
    if new.capability_id != crate::permissions::tool_policy::BUILTIN_CAPABILITY_ID {
        origins::tag(
            db,
            new.user_id,
            origins::APPROVAL,
            id,
            &[origins::of_capability(new.capability_id)],
        )
        .await?;
    }
    if let Some(run_id) = new.run_id {
        origins::inherit(
            db,
            new.user_id,
            (origins::RUN, run_id),
            (origins::APPROVAL, id),
        )
        .await?;
    }
    get(db, new.user_id, id)
        .await?
        .context("the approval vanished after it was stored")
}

pub async fn get(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<Approval>> {
    let row = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, run_id, thread_id,
                  (SELECT title FROM threads WHERE threads.id = approvals.thread_id) as "thread_title?: String",
                  pipe_id, mode, capability_id, tool_name,
                  call_name, args_json, tool_label, summary, risk, status, decided_via, card_id,
                  result_json, error_code, executed_at, expires_at, created_at, decided_at,
                  draft_field, draft_answers, draft_max_chars, draft_edited as "draft_edited: bool",
                  recipient_key, recipient_name, recipient_never as "recipient_never: bool",
                  per_recipient as "per_recipient: bool"
           FROM approvals WHERE id = ? AND user_id = ?"#,
        id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(Approval::from))
}

/// The user's approvals with one of `statuses`, oldest first — the order
/// they were asked in.
pub async fn list(db: &SqlitePool, user_id: &str, statuses: &[&str]) -> Result<Vec<Approval>> {
    let statuses = serde_json::to_string(statuses)?;
    let rows = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, run_id, thread_id,
                  (SELECT title FROM threads WHERE threads.id = approvals.thread_id) as "thread_title?: String",
                  pipe_id, mode, capability_id, tool_name,
                  call_name, args_json, tool_label, summary, risk, status, decided_via, card_id,
                  result_json, error_code, executed_at, expires_at, created_at, decided_at,
                  draft_field, draft_answers, draft_max_chars, draft_edited as "draft_edited: bool",
                  recipient_key, recipient_name, recipient_never as "recipient_never: bool",
                  per_recipient as "per_recipient: bool"
           FROM approvals
           WHERE user_id = ? AND status IN (SELECT value FROM json_each(?))
           ORDER BY created_at, id LIMIT 200"#,
        user_id,
        statuses
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Approval::from).collect())
}

/// Every call that waits on one card, in the order they were asked.
pub async fn on_card(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<Vec<Approval>> {
    let rows = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, run_id, thread_id,
                  (SELECT title FROM threads WHERE threads.id = approvals.thread_id) as "thread_title?: String",
                  pipe_id, mode, capability_id, tool_name,
                  call_name, args_json, tool_label, summary, risk, status, decided_via, card_id,
                  result_json, error_code, executed_at, expires_at, created_at, decided_at,
                  draft_field, draft_answers, draft_max_chars, draft_edited as "draft_edited: bool",
                  recipient_key, recipient_name, recipient_never as "recipient_never: bool",
                  per_recipient as "per_recipient: bool"
           FROM approvals WHERE user_id = ? AND card_id = ?
           ORDER BY created_at, id"#,
        user_id,
        card_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Approval::from).collect())
}

/// What a run asked for and has not put on a card yet.
pub async fn of_run_without_card(
    db: &SqlitePool,
    user_id: &str,
    run_id: &str,
) -> Result<Vec<Approval>> {
    let rows = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, run_id, thread_id,
                  (SELECT title FROM threads WHERE threads.id = approvals.thread_id) as "thread_title?: String",
                  pipe_id, mode, capability_id, tool_name,
                  call_name, args_json, tool_label, summary, risk, status, decided_via, card_id,
                  result_json, error_code, executed_at, expires_at, created_at, decided_at,
                  draft_field, draft_answers, draft_max_chars, draft_edited as "draft_edited: bool",
                  recipient_key, recipient_name, recipient_never as "recipient_never: bool",
                  per_recipient as "per_recipient: bool"
           FROM approvals
           WHERE user_id = ? AND run_id = ? AND card_id IS NULL AND status = 'pending'
           ORDER BY created_at, id"#,
        user_id,
        run_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Approval::from).collect())
}

/// Put calls on the card that asks for them.
pub async fn attach_card(db: &SqlitePool, ids: &[String], card_id: &str) -> Result<()> {
    for id in ids {
        sqlx::query!("UPDATE approvals SET card_id = ? WHERE id = ?", card_id, id)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Record the user's answer. Only a pending approval can be answered, and
/// only once: of two answers arriving together one wins. Returns the
/// approval as it is now when this call was the one that settled it.
pub async fn settle(
    db: &SqlitePool,
    user_id: &str,
    id: &str,
    approved: bool,
    via: &str,
    now: DateTime<Utc>,
) -> Result<Option<Approval>> {
    let status = if approved { APPROVED } else { DENIED };
    let via = if VIA.contains(&via) { via } else { "app" };
    let decided_at = to_rfc3339_utc(now);
    let settled = sqlx::query!(
        "UPDATE approvals SET status = ?, decided_via = ?, decided_at = ?
         WHERE id = ? AND user_id = ? AND status = 'pending' AND expires_at > ?",
        status,
        via,
        decided_at,
        id,
        user_id,
        decided_at
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !settled {
        return Ok(None);
    }
    get(db, user_id, id).await
}

/// Why a changed text was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftRefused {
    /// The question has no text to change, or is not open any more.
    NotEditable,
    Empty,
    TooLong,
}

/// Put the person's own wording into a stored call that still waits. The
/// stored call is what runs, so from here on this text is what the tool
/// gets — whoever carries it out, and whenever. Returns whether the text
/// is different from what was there.
pub async fn edit_draft(
    db: &SqlitePool,
    user_id: &str,
    id: &str,
    text: &str,
) -> Result<Result<bool, DraftRefused>> {
    let Some(approval) = get(db, user_id, id).await? else {
        return Ok(Err(DraftRefused::NotEditable));
    };
    let (draft, current, text) = match draft_as_it_would_be(&approval, text) {
        Ok(checked) => checked,
        Err(refused) => return Ok(Err(refused)),
    };
    if text == current {
        return Ok(Ok(false));
    }
    let mut args = approval.args.clone();
    let Some(object) = args.as_object_mut() else {
        return Ok(Err(DraftRefused::NotEditable));
    };
    object.insert(draft.field.clone(), Value::String(text.to_string()));
    let args_json = serde_json::to_string(&args).context("serialize the stored call")?;
    let changed = sqlx::query!(
        "UPDATE approvals SET args_json = ?, draft_edited = 1
         WHERE id = ? AND user_id = ? AND status = 'pending'",
        args_json,
        id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    Ok(if changed {
        Ok(true)
    } else {
        Err(DraftRefused::NotEditable)
    })
}

/// Whether the person's wording could replace the draft of this question,
/// without changing anything: the draft's declaration, the text as it
/// stands, and theirs as it would be stored.
fn draft_as_it_would_be<'a>(
    approval: &'a Approval,
    text: &'a str,
) -> Result<(&'a DraftNote, String, &'a str), DraftRefused> {
    let (true, Some(draft), Some(current)) = (
        approval.is_pending(),
        &approval.notes.draft,
        approval.draft(),
    ) else {
        return Err(DraftRefused::NotEditable);
    };
    let text = text.trim();
    if text.is_empty() {
        return Err(DraftRefused::Empty);
    }
    if text.chars().count() as i64 > draft.max_chars {
        return Err(DraftRefused::TooLong);
    }
    Ok((draft, current.text, text))
}

/// Check the person's wording for a question without changing anything:
/// what [`edit_draft`] would refuse, it refuses.
pub async fn check_draft(
    db: &SqlitePool,
    user_id: &str,
    id: &str,
    text: &str,
) -> Result<Result<(), DraftRefused>> {
    let Some(approval) = get(db, user_id, id).await? else {
        return Ok(Err(DraftRefused::NotEditable));
    };
    Ok(draft_as_it_would_be(&approval, text).map(|_| ()))
}

/// What the skill itself said about who a call reached, once it ran: the
/// name it knows them by, and whether "just do it" can never be offered
/// for them.
pub async fn confirm_recipient(
    db: &SqlitePool,
    id: &str,
    name: Option<&str>,
    never: bool,
) -> Result<()> {
    sqlx::query!(
        "UPDATE approvals SET recipient_name = COALESCE(?1, recipient_name),
                recipient_confirmed = MAX(recipient_confirmed, ?1 IS NOT NULL),
                recipient_never = MAX(recipient_never, ?2)
         WHERE id = ?3 AND recipient_key IS NOT NULL",
        name,
        never,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The name the skill itself last gave this recipient in an answer — what
/// the tool knows them by, where the Selu's own wording of a call may have
/// been off.
pub async fn confirmed_recipient_name(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    recipient_key: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT recipient_name FROM approvals
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND recipient_key = ?
             AND recipient_confirmed = 1 AND recipient_name IS NOT NULL
           ORDER BY executed_at DESC, created_at DESC, id DESC LIMIT 1"#,
        user_id,
        capability_id,
        tool_name,
        recipient_key
    )
    .fetch_optional(db)
    .await?
    .flatten())
}

/// How often the user has said yes to this tool for this recipient.
pub async fn times_approved_for(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    recipient_key: &str,
    since: Option<&str>,
) -> Result<i64> {
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM approvals
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND recipient_key = ?
             AND status = 'approved' AND recipient_never = 0
             AND (?5 IS NULL OR decided_at >= ?5)"#,
        user_id,
        capability_id,
        tool_name,
        recipient_key,
        since
    )
    .fetch_one(db)
    .await?)
}

/// Claim the right to run an approved call. `true` exactly once per
/// approval, so a call is never run twice — whoever asks second gets `false`.
pub async fn claim_execution(db: &SqlitePool, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let executed_at = to_rfc3339_utc(now);
    Ok(sqlx::query!(
        "UPDATE approvals SET executed_at = ?
         WHERE id = ? AND status = 'approved' AND executed_at IS NULL",
        executed_at,
        id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1)
}

/// Whether a run still has a question open.
pub async fn run_still_asks(db: &SqlitePool, run_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM approvals WHERE run_id = ? AND status = 'pending'"#,
        run_id
    )
    .fetch_one(db)
    .await?
        > 0)
}

/// Keep what running the call answered.
pub async fn record_outcome(
    db: &SqlitePool,
    id: &str,
    result: Option<&Value>,
    error_code: Option<&str>,
) -> Result<()> {
    let result_json = result.map(Value::to_string);
    sqlx::query!(
        "UPDATE approvals SET result_json = ?, error_code = ? WHERE id = ?",
        result_json,
        error_code,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Close questions nobody answered in time. Returns the ones closed now.
pub async fn expire_due(db: &SqlitePool, now: DateTime<Utc>) -> Result<Vec<Approval>> {
    let now_text = to_rfc3339_utc(now);
    let due = sqlx::query!(
        r#"SELECT id as "id!", user_id FROM approvals WHERE status = 'pending' AND expires_at <= ?"#,
        now_text
    )
    .fetch_all(db)
    .await?;
    let mut expired = Vec::new();
    for row in due {
        let closed = sqlx::query!(
            "UPDATE approvals SET status = 'expired', decided_at = ?
             WHERE id = ? AND status = 'pending'",
            now_text,
            row.id
        )
        .execute(db)
        .await?
        .rows_affected()
            == 1;
        if closed {
            if let Some(approval) = get(db, &row.user_id, &row.id).await? {
                expired.push(approval);
            }
        }
    }
    Ok(expired)
}

/// The yes behind a call a run makes: the newest approval of that run for
/// that tool that was allowed.
pub async fn allowed_in_run(
    db: &SqlitePool,
    user_id: &str,
    run_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM approvals
           WHERE user_id = ? AND run_id = ? AND capability_id = ? AND tool_name = ?
             AND status = 'approved'
           ORDER BY decided_at DESC, id LIMIT 1"#,
        user_id,
        run_id,
        capability_id,
        tool_name
    )
    .fetch_optional(db)
    .await?)
}

/// How often the user has said yes to this tool. What was approved a few
/// times is what the Selu may be trusted with.
pub async fn times_approved(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<i64> {
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM approvals
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND status = 'approved'"#,
        user_id,
        capability_id,
        tool_name
    )
    .fetch_one(db)
    .await?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) async fn db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES ('u1', 'u1', 'U', 'x'), ('u2', 'u2', 'U', 'x')",
        )
        .execute(&db)
        .await
        .unwrap();
        db
    }

    pub(crate) fn asked<'a>(user_id: &'a str, args: &'a Value) -> NewApproval<'a> {
        NewApproval {
            user_id,
            run_id: Some("run-1"),
            thread_id: Some("thread-1"),
            pipe_id: None,
            mode: Mode::Chat,
            capability_id: "fixture-cap",
            tool_name: "do_thing",
            call_name: "fixture-cap__do_thing",
            args,
            tool_label: "Do the thing",
            summary: "Do the thing with care",
            risk: "write",
        }
    }

    #[tokio::test]
    async fn an_answer_waits_until_the_question_has_been_announced() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let hub = ApprovalHub::default();
        let mut context = Context::from_waker(Waker::noop());

        // Nothing is being asked: an answer goes straight through.
        let mut free = std::pin::pin!(hub.announced("a1"));
        assert_eq!(free.as_mut().poll(&mut context), Poll::Ready(()));

        let asking = hub.asking("a1");
        let mut held = std::pin::pin!(hub.announced("a1"));
        let mut other = std::pin::pin!(hub.announced("a2"));
        assert_eq!(held.as_mut().poll(&mut context), Poll::Pending);
        assert_eq!(held.as_mut().poll(&mut context), Poll::Pending);
        assert_eq!((hub.held_back("a1"), hub.held_back("a2")), (1, 0));
        assert_eq!(
            other.as_mut().poll(&mut context),
            Poll::Ready(()),
            "only the question being asked holds its answers back"
        );

        // Announced — or given up on: either way the answers get through.
        drop(asking);
        assert_eq!(held.as_mut().poll(&mut context), Poll::Ready(()));
        let mut later = std::pin::pin!(hub.announced("a1"));
        assert_eq!(later.as_mut().poll(&mut context), Poll::Ready(()));
    }

    #[test]
    fn a_run_that_stopped_waiting_is_not_told() {
        let hub = ApprovalHub::default();
        let listening = hub.wait_for("a1");
        assert!(hub.waiter("a1").is_some());
        assert!(hub.waiter("a1").is_none(), "one answer reaches the run");

        drop(hub.wait_for("a2"));
        assert!(hub.waiter("a2").is_none(), "the run is gone");
        hub.forget("a3");
        drop(listening);
    }

    #[tokio::test]
    async fn an_approval_is_answered_once_and_only_by_its_owner() {
        let db = db().await;
        let now = Utc::now();
        let args = json!({ "what": "milk", "_approval_message": "May I?" });
        let approval = create(&db, &asked("u1", &args), now).await.unwrap();
        assert!(approval.is_pending());
        assert_eq!(approval.args, args, "the call is stored as it will run");
        assert_eq!(
            approval.view().arguments,
            json!({ "what": "milk" }),
            "notes for the question are not shown as arguments"
        );

        assert!(
            settle(&db, "u2", &approval.id, true, "web", now)
                .await
                .unwrap()
                .is_none(),
            "somebody else cannot answer"
        );
        let settled = settle(&db, "u1", &approval.id, true, "web", now)
            .await
            .unwrap()
            .expect("the owner's answer settles it");
        assert_eq!(settled.status, APPROVED);
        assert_eq!(settled.decided_via.as_deref(), Some("web"));
        assert!(
            settle(&db, "u1", &approval.id, false, "app", now)
                .await
                .unwrap()
                .is_none(),
            "a second answer changes nothing"
        );
        assert_eq!(
            get(&db, "u1", &approval.id).await.unwrap().unwrap().status,
            APPROVED
        );

        assert!(claim_execution(&db, &approval.id, now).await.unwrap());
        assert!(
            !claim_execution(&db, &approval.id, now).await.unwrap(),
            "an approved call is run once"
        );
        assert_eq!(
            times_approved(&db, "u1", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn a_question_nobody_answered_closes_and_cannot_be_answered_later() {
        let db = db().await;
        let asked_at = Utc::now() - Duration::days(OPEN_FOR_DAYS + 1);
        let args = json!({});
        let old = create(&db, &asked("u1", &args), asked_at).await.unwrap();
        let fresh = create(&db, &asked("u1", &args), Utc::now()).await.unwrap();

        assert!(
            settle(&db, "u1", &old.id, true, "web", Utc::now())
                .await
                .unwrap()
                .is_none(),
            "too late even before the sweep has run"
        );
        let expired = expire_due(&db, Utc::now()).await.unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, old.id);
        assert_eq!(expired[0].status, EXPIRED);
        let pending = list(&db, "u1", &[PENDING]).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, fresh.id);
        assert!(!claim_execution(&db, &old.id, Utc::now()).await.unwrap());
    }

    #[tokio::test]
    async fn several_calls_wait_on_one_card() {
        let db = db().await;
        let now = Utc::now();
        let first = create(&db, &asked("u1", &json!({ "n": 1 })), now)
            .await
            .unwrap();
        let second = create(
            &db,
            &asked("u1", &json!({ "n": 2 })),
            now + Duration::seconds(1),
        )
        .await
        .unwrap();
        assert_eq!(
            of_run_without_card(&db, "u1", "run-1").await.unwrap().len(),
            2
        );
        attach_card(&db, &[first.id.clone(), second.id.clone()], "card-1")
            .await
            .unwrap();
        assert!(
            of_run_without_card(&db, "u1", "run-1")
                .await
                .unwrap()
                .is_empty()
        );
        let on_card = on_card(&db, "u1", "card-1").await.unwrap();
        assert_eq!(
            on_card
                .iter()
                .map(|approval| approval.id.as_str())
                .collect::<Vec<_>>(),
            [first.id.as_str(), second.id.as_str()]
        );
    }
}
