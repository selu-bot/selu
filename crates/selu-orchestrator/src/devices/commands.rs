//! Device commands: things a paired device is asked to do.
//!
//! The table is the queue. A command waits there until a device reports what
//! became of it — in the same session when the app is open, at its next sync
//! otherwise. The id is the idempotency key: a device may be handed the same
//! command more than once and reports one result; a result reported twice is
//! taken once.
//!
//! Nothing here knows a connector. An action is `<connector id>.<verb>` as
//! the connector's descriptor declared it, and the arguments are passed on
//! as they are.

//!
//! # The ladder
//!
//! [`deliver`] tries, in this order, to get a command done:
//!
//! 1. an app that is open is handed it on the event stream;
//! 2. no app is listening: a silent hint asks the phone to sync;
//! 3. no result after [`CommandHub::wait`]: the caller is told `Queued` and
//!    goes on — the command stays in the queue for any later sync;
//! 4. when it is worth a tap, the user is offered a notification that
//!    carries the command;
//! 5. when it runs out, it is marked `expired`.
//!
//! A result nobody waited for any more, and an expiry, become a signal the
//! Selu looks at, so it can follow up or say that it did not happen. Rungs 2
//! and 4 go through `devices::reach`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::devices::reach::{CommandOffer, PhoneReach};
use crate::providers::contract::Origin;
use crate::providers::ingest::{SignalEnvelope, write_core_signal};
use crate::services::conversations::ConversationEventBus;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The event on the stream that hands an open app a command.
pub const EVENT: &str = "device.command";

/// How long a command is worth doing when whoever asked for it does not say.
pub const DEFAULT_LIFETIME_HOURS: i64 = 24;

pub const PENDING: &str = "pending";
pub const SENT: &str = "sent";
pub const DONE: &str = "done";
pub const FAILED: &str = "failed";
pub const EXPIRED: &str = "expired";
pub const CANCELLED: &str = "cancelled";
pub const NEEDS_USER: &str = "needs_user";

/// A command to put in the queue.
#[derive(Debug, Clone)]
pub struct NewCommand<'a> {
    pub user_id: &'a str,
    /// `None`: any of the user's devices that offers the connector.
    pub device_id: Option<&'a str>,
    /// `<connector id>.<verb>`.
    pub action: &'a str,
    pub args: &'a Value,
    /// What it does, in the user's language, as it is asked for.
    pub summary: &'a str,
    /// The same once it is done, as the record says it.
    pub done: Option<&'a str>,
    pub needs_unlock: bool,
    /// Worth a notification the user can tap when the device stays silent.
    pub offer_tap: bool,
    pub run_id: Option<&'a str>,
    pub approval_id: Option<&'a str>,
    pub card_id: Option<&'a str>,
    /// The activity entry this command takes back.
    pub undo_of: Option<&'a str>,
    pub lifetime: Duration,
}

impl<'a> NewCommand<'a> {
    pub fn new(user_id: &'a str, action: &'a str, args: &'a Value, summary: &'a str) -> Self {
        Self {
            user_id,
            device_id: None,
            action,
            args,
            summary,
            done: None,
            needs_unlock: false,
            offer_tap: false,
            run_id: None,
            approval_id: None,
            card_id: None,
            undo_of: None,
            lifetime: Duration::hours(DEFAULT_LIFETIME_HOURS),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCommand {
    pub id: String,
    pub user_id: String,
    pub device_id: Option<String>,
    pub action: String,
    pub args: Value,
    pub summary: String,
    /// What it reads as once it is done, when whoever queued it said so.
    pub done_summary: Option<String>,
    pub state: String,
    pub needs_unlock: bool,
    pub offer_tap: bool,
    pub run_id: Option<String>,
    pub approval_id: Option<String>,
    pub card_id: Option<String>,
    pub undo_of: Option<String>,
    pub result: Option<Value>,
    pub error_code: Option<String>,
    /// How to take it back: a command for the same connector.
    pub undo: Option<Value>,
    pub attempts: i64,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub expires_at: String,
}

impl DeviceCommand {
    /// The command as a device is handed it, in the sync response and on the
    /// event stream alike.
    pub fn wire(&self) -> Value {
        json!({
            "id": self.id,
            "action": self.action,
            "args": self.args,
            "expires_at": self.expires_at,
            "needs_unlock": self.needs_unlock,
        })
    }

    /// The connector an action belongs to: what stands before the first dot.
    pub fn connector(&self) -> &str {
        connector_of(&self.action)
    }

    pub fn is_settled(&self) -> bool {
        matches!(self.state.as_str(), DONE | FAILED | EXPIRED | CANCELLED)
    }
}

pub fn connector_of(action: &str) -> &str {
    action
        .split_once('.')
        .map_or(action, |(connector, _)| connector)
}

struct Row {
    id: String,
    user_id: String,
    device_id: Option<String>,
    action: String,
    args_json: String,
    summary: String,
    done_summary: Option<String>,
    state: String,
    needs_unlock: i64,
    offer_tap: i64,
    run_id: Option<String>,
    approval_id: Option<String>,
    card_id: Option<String>,
    undo_of: Option<String>,
    result_json: Option<String>,
    error_code: Option<String>,
    undo_json: Option<String>,
    attempts: i64,
    created_at: String,
    completed_at: Option<String>,
    expires_at: String,
}

impl From<Row> for DeviceCommand {
    fn from(row: Row) -> Self {
        let parse = |json: Option<String>| json.and_then(|json| serde_json::from_str(&json).ok());
        DeviceCommand {
            id: row.id,
            user_id: row.user_id,
            device_id: row.device_id,
            action: row.action,
            args: serde_json::from_str(&row.args_json).unwrap_or(Value::Null),
            summary: row.summary,
            done_summary: row.done_summary,
            state: row.state,
            needs_unlock: row.needs_unlock != 0,
            offer_tap: row.offer_tap != 0,
            run_id: row.run_id,
            approval_id: row.approval_id,
            card_id: row.card_id,
            undo_of: row.undo_of,
            result: parse(row.result_json),
            error_code: row.error_code,
            undo: parse(row.undo_json),
            attempts: row.attempts,
            created_at: row.created_at,
            completed_at: row.completed_at,
            expires_at: row.expires_at,
        }
    }
}

/// Put a command in the queue.
pub async fn enqueue(
    db: &SqlitePool,
    new: &NewCommand<'_>,
    now: DateTime<Utc>,
) -> Result<DeviceCommand> {
    let id = Uuid::new_v4().to_string();
    let args_json = serde_json::to_string(new.args).context("serialize a command's arguments")?;
    let created_at = to_rfc3339_utc(now);
    let expires_at = to_rfc3339_utc(now + new.lifetime);
    sqlx::query!(
        "INSERT INTO device_commands
            (id, user_id, device_id, action, args_json, summary, done_summary, needs_unlock,
             offer_tap, run_id, approval_id, card_id, undo_of, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        new.user_id,
        new.device_id,
        new.action,
        args_json,
        new.summary,
        new.done,
        new.needs_unlock,
        new.offer_tap,
        new.run_id,
        new.approval_id,
        new.card_id,
        new.undo_of,
        created_at,
        expires_at
    )
    .execute(db)
    .await
    .context("queue a device command")?;
    get(db, new.user_id, &id)
        .await?
        .context("the command vanished after it was queued")
}

pub async fn get(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<DeviceCommand>> {
    let row = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, device_id, action, args_json, summary, done_summary, state,
                  needs_unlock, offer_tap, run_id, approval_id, card_id, undo_of, result_json,
                  error_code, undo_json, attempts, created_at, completed_at, expires_at
           FROM device_commands WHERE id = ? AND user_id = ?"#,
        id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(DeviceCommand::from))
}

/// Hand an open app a command at once: `device.command` on the event stream.
/// The event is not journaled — the queue is what lasts, and a device that
/// was not listening gets the command at its next sync.
pub async fn publish(state: &AppState, command: &DeviceCommand) {
    let thread_id = match crate::notifications::outbox::main_thread(&state.db, &command.user_id)
        .await
    {
        Ok((_, thread_id)) => thread_id,
        Err(error) => {
            tracing::warn!(command_id = %command.id, "Could not hand a command to the open app: {error:#}");
            return;
        }
    };
    state.conversation_events.publish_transient(
        &command.user_id,
        &thread_id,
        EVENT,
        json!({ "command": command.wire(), "device_id": command.device_id }),
    );
}

/// The commands a device is handed when it syncs: everything that still
/// waits for it — or for any device, when this one offers the connector —
/// and has not run out. Handing a command over again is harmless: the device
/// knows the id and answers with what it stored.
pub async fn take_for_device(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<DeviceCommand>> {
    let now_text = to_rfc3339_utc(now);
    let rows = sqlx::query_as!(
        Row,
        r#"SELECT id as "id!", user_id, device_id, action, args_json, summary, done_summary, state,
                  needs_unlock, offer_tap, run_id, approval_id, card_id, undo_of, result_json,
                  error_code, undo_json, attempts, created_at, completed_at, expires_at
           FROM device_commands
           WHERE user_id = ? AND state IN ('pending', 'sent', 'needs_user') AND expires_at > ?
             AND (device_id = ? OR device_id IS NULL)
           ORDER BY created_at, id LIMIT 100"#,
        user_id,
        now_text,
        device_id
    )
    .fetch_all(db)
    .await?;
    let capabilities: Value = sqlx::query_scalar!(
        "SELECT capabilities_json FROM devices WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
        device_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    .and_then(|json| serde_json::from_str(&json).ok())
    .unwrap_or(Value::Null);

    let mut handed = Vec::new();
    for row in rows {
        let mut command = DeviceCommand::from(row);
        // A command for "any device" goes to one that offers the connector.
        if command.device_id.is_none() && !offers(&capabilities, command.connector()) {
            continue;
        }
        sqlx::query!(
            "UPDATE device_commands
             SET state = CASE WHEN state = 'pending' THEN 'sent' ELSE state END,
                 attempts = attempts + 1, sent_at = ?
             WHERE id = ?",
            now_text,
            command.id
        )
        .execute(db)
        .await?;
        if command.state == PENDING {
            command.state = SENT.to_string();
        }
        command.attempts += 1;
        handed.push(command);
    }
    Ok(handed)
}

/// Whether a device's reported capabilities say it offers a connector.
pub fn offers(capabilities: &Value, connector: &str) -> bool {
    capabilities
        .get(connector)
        .and_then(Value::as_str)
        .is_some_and(|state| {
            !crate::devices::registry::capability_refused(state)
                && !matches!(state, "not_asked" | "not_determined")
        })
}

/// One entry of `results` in a sync request.
#[derive(Debug, Clone, Deserialize)]
pub struct ReportedResult {
    pub command_id: String,
    /// `done`, `failed` or `needs_user`.
    pub state: String,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error_code: Option<String>,
    /// How to take it back: `{ "action": "<connector>.<verb>", "args": {…} }`.
    #[serde(default)]
    pub undo: Option<Value>,
}

/// An undo descriptor a device may send: a command for the same connector.
fn valid_undo(command: &DeviceCommand, undo: &Value) -> bool {
    undo.get("action")
        .and_then(Value::as_str)
        .is_some_and(|action| connector_of(action) == command.connector() && action.contains('.'))
        && undo.get("args").is_none_or(Value::is_object)
}

fn clip_code(code: &str) -> String {
    code.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .take(64)
        .collect()
}

/// Take what a device reports about its commands. Returns the commands that
/// were settled by this report — a result that arrives a second time, or for
/// a command of somebody else, settles nothing and is not returned.
pub async fn record_results(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    results: &[Value],
    now: DateTime<Utc>,
) -> Result<Vec<DeviceCommand>> {
    let now_text = to_rfc3339_utc(now);
    let mut settled = Vec::new();
    for raw in results.iter().take(200) {
        let Ok(report) = serde_json::from_value::<ReportedResult>(raw.clone()) else {
            continue;
        };
        let Some(command) = get(db, user_id, &report.command_id).await? else {
            continue;
        };
        // A command for one device is not another device's to answer.
        if command
            .device_id
            .as_deref()
            .is_some_and(|id| id != device_id)
        {
            continue;
        }
        match report.state.as_str() {
            DONE | FAILED => {
                let result_json = report.result.as_ref().map(Value::to_string);
                let error_code = (report.state == FAILED).then(|| {
                    report
                        .error_code
                        .as_deref()
                        .map(clip_code)
                        .filter(|code| !code.is_empty())
                        .unwrap_or_else(|| "failed".to_string())
                });
                let undo_json = report
                    .undo
                    .as_ref()
                    .filter(|undo| report.state == DONE && valid_undo(&command, undo))
                    .map(Value::to_string);
                // Whatever the queue thought in the meantime, what the
                // device did is what happened. Only a result already taken
                // stays as it is.
                let taken = sqlx::query!(
                    "UPDATE device_commands
                     SET state = ?, result_json = ?, error_code = ?, undo_json = ?,
                         completed_at = ?, device_id = COALESCE(device_id, ?)
                     WHERE id = ? AND user_id = ? AND state NOT IN ('done', 'failed')",
                    report.state,
                    result_json,
                    error_code,
                    undo_json,
                    now_text,
                    device_id,
                    command.id,
                    user_id
                )
                .execute(db)
                .await?
                .rows_affected()
                    == 1;
                if taken {
                    if let Some(command) = get(db, user_id, &command.id).await? {
                        settled.push(command);
                    }
                }
            }
            NEEDS_USER => {
                // The device has it and waits for the user (an unlock, a
                // permission): it stays open.
                sqlx::query!(
                    "UPDATE device_commands SET state = 'needs_user', device_id = COALESCE(device_id, ?)
                     WHERE id = ? AND user_id = ? AND state IN ('pending', 'sent')",
                    device_id,
                    command.id,
                    user_id
                )
                .execute(db)
                .await?;
            }
            _ => {}
        }
    }
    Ok(settled)
}

// ── The ladder ───────────────────────────────────────────────────────────────

/// How long a tool call waits for a device before it goes on without it.
pub const WAIT_SECS: u64 = 30;

/// The name core's own provider for what became of commands goes by.
const PROVIDER_NAME: &str = "hands";

/// The kinds of signal a command leaves behind.
pub const KIND_DONE: &str = "device.command_done";
pub const KIND_FAILED: &str = "device.command_failed";
pub const KIND_EXPIRED: &str = "device.command_expired";

/// Whether a signal says what became of a command.
pub fn is_result_kind(kind: &str) -> bool {
    matches!(kind, KIND_DONE | KIND_FAILED | KIND_EXPIRED)
}

/// What lives in memory around the queue: who waits for a result, which
/// devices are listening on the event stream, and the way to a phone that
/// is not. Nothing here is needed after a restart — the queue is the table.
#[derive(Clone)]
pub struct CommandHub {
    waiters: Arc<Mutex<HashMap<String, oneshot::Sender<DeviceCommand>>>>,
    listening: Arc<Mutex<HashMap<String, usize>>>,
    reach: Arc<dyn PhoneReach>,
    /// The stream open clients listen on: what a device reports changes the
    /// activity log, and they are told.
    events: ConversationEventBus,
    /// How long [`deliver`] waits for a result.
    pub wait: std::time::Duration,
}

impl Default for CommandHub {
    fn default() -> Self {
        Self::new(
            Arc::new(crate::devices::reach::NotConnected),
            ConversationEventBus::new(),
        )
    }
}

/// Held for as long as a device is connected to the event stream.
pub struct Listening {
    listening: Arc<Mutex<HashMap<String, usize>>>,
    device_id: String,
}

impl Drop for Listening {
    fn drop(&mut self) {
        let mut listening = self.listening.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = listening.get_mut(&self.device_id) {
            *count -= 1;
            if *count == 0 {
                listening.remove(&self.device_id);
            }
        }
    }
}

impl CommandHub {
    pub fn new(reach: Arc<dyn PhoneReach>, events: ConversationEventBus) -> Self {
        Self {
            waiters: Arc::default(),
            listening: Arc::default(),
            reach,
            events,
            wait: std::time::Duration::from_secs(WAIT_SECS),
        }
    }

    /// A device opened the event stream. It counts as listening until what
    /// is returned is dropped.
    pub fn listen(&self, device_id: &str) -> Listening {
        *self
            .listening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(device_id.to_string())
            .or_insert(0) += 1;
        Listening {
            listening: self.listening.clone(),
            device_id: device_id.to_string(),
        }
    }

    pub fn is_listening(&self, device_id: &str) -> bool {
        self.listening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(device_id)
    }

    fn wait_for(&self, command_id: &str) -> oneshot::Receiver<DeviceCommand> {
        let (sender, receiver) = oneshot::channel();
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(command_id.to_string(), sender);
        receiver
    }

    fn stop_waiting(&self, command_id: &str) {
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(command_id);
    }

    /// A command came to its end — done, failed or run out. Whoever still
    /// waits for it is told. When nobody does, the Selu is: with a signal it
    /// looks at like at anything else that happens.
    pub async fn settled(&self, db: &SqlitePool, command: &DeviceCommand, now: DateTime<Utc>) {
        let log = crate::activity::Log {
            db,
            events: &self.events,
        };
        crate::activity::undo::command_reported(log, command, now).await;
        let waiter = self
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&command.id);
        if waiter.is_some_and(|waiter| waiter.send(command.clone()).is_ok()) {
            return;
        }
        // Only what somebody asked for is worth a follow-up.
        let asked_for =
            command.run_id.is_some() || command.approval_id.is_some() || command.undo_of.is_some();
        // A take-back that worked shows in the activity log; that is enough.
        let quiet = command.undo_of.is_some() && command.state == DONE;
        if asked_for && !quiet {
            if let Err(error) = write_result_signal(db, command, now).await {
                tracing::error!(command_id = %command.id, "Could not note what became of a command: {error:#}");
            }
        }
    }
}

/// Core's own provider for what became of things the Selu set in motion:
/// the signals about them come from it.
pub(crate) async fn hands_provider(db: &SqlitePool) -> Result<String> {
    let declaration = json!({
        "contract": 1,
        "id": PROVIDER_NAME,
        "label": { "en": "What your Selu did", "de": "Was dein Selu getan hat" },
        "context": [],
    });
    let (provider_id, _) =
        crate::providers::registry::store_declaration(db, Origin::Core, &declaration)
            .await?
            .context("the provider for results could not be declared")?;
    Ok(provider_id)
}

/// What became of a command, as the Selu is told when nobody waited.
async fn write_result_signal(
    db: &SqlitePool,
    command: &DeviceCommand,
    now: DateTime<Utc>,
) -> Result<()> {
    let kind = match command.state.as_str() {
        DONE => KIND_DONE,
        FAILED => KIND_FAILED,
        EXPIRED => KIND_EXPIRED,
        _ => return Ok(()),
    };
    let provider_id = hands_provider(db).await?;
    let outcome = match kind {
        KIND_DONE => "It was done on the device.",
        KIND_FAILED => "The device could not do it.",
        _ => "No device did it in time. It will not be done any more.",
    };
    write_core_signal(
        db,
        &command.user_id,
        &provider_id,
        &SignalEnvelope {
            kind: kind.to_string(),
            dedup_key: format!("command:{}:{}", command.id, command.state),
            // What happened, in the words the record uses for it; what was
            // only asked for stays in the words it was asked in.
            title: match (&command.done_summary, kind) {
                (Some(done), KIND_DONE) => done.clone(),
                _ => command.summary.clone(),
            },
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: None,
            hint_urgency: None,
            payload: json!({
                "command_id": command.id,
                "action": command.action,
                "what_was_asked": command.summary,
                "what_was_done": command.done_summary.as_deref().filter(|_| kind == KIND_DONE),
                "outcome": outcome,
                "result": command.result,
                "error_code": command.error_code,
                "asked_in_run": command.run_id,
                "was_taking_back": command.undo_of.is_some(),
            }),
            occurred_at: now,
            expires_at: None,
        },
    )
    .await?;
    Ok(())
}

/// The user's devices that could do a command: the one it names, or every
/// one that offers the connector.
pub async fn devices_for(
    db: &SqlitePool,
    user_id: &str,
    device_id: Option<&str>,
    connector: &str,
) -> Result<Vec<String>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", capabilities_json FROM devices
           WHERE user_id = ? AND revoked_at IS NULL"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|row| device_id.is_none_or(|id| id == row.id))
        .filter(|row| {
            serde_json::from_str::<Value>(&row.capabilities_json)
                .is_ok_and(|capabilities| offers(&capabilities, connector))
        })
        .map(|row| row.id)
        .collect())
}

/// Rungs one and two: queue a command and let a device know. `None` when
/// the user has no device that could do it — then nothing is queued.
///
/// Nobody waits here. A command worth a tap is offered to the user when no
/// device has answered after the usual wait.
pub async fn dispatch(state: &AppState, new: &NewCommand<'_>) -> Result<Option<DeviceCommand>> {
    let Some((command, _)) = send(state, new, false).await? else {
        return Ok(None);
    };
    if command.offer_tap || command.needs_unlock {
        let state = state.clone();
        let (user_id, id) = (command.user_id.clone(), command.id.clone());
        tokio::spawn(async move {
            tokio::time::sleep(state.commands.wait).await;
            let offered = match get(&state.db, &user_id, &id).await {
                Ok(Some(command)) if !command.is_settled() => offer(&state, &command).await,
                Ok(_) => Ok(false),
                Err(error) => Err(error),
            };
            if let Err(error) = offered {
                tracing::error!(command_id = %id, "Could not offer a command: {error:#}");
            }
        });
    }
    Ok(Some(command))
}

type Waiter = oneshot::Receiver<DeviceCommand>;

async fn send(
    state: &AppState,
    new: &NewCommand<'_>,
    wait: bool,
) -> Result<Option<(DeviceCommand, Option<Waiter>)>> {
    let db = &state.db;
    let hub = &state.commands;
    let devices = devices_for(db, new.user_id, new.device_id, connector_of(new.action)).await?;
    if devices.is_empty() {
        return Ok(None);
    }
    let command = enqueue(db, new, Utc::now()).await?;
    // Whoever settles the command must find the waiter, so it is there
    // before a device is told. (A sync that runs between the two lines and
    // answers at once is caught by `deliver`, which reads the row again.)
    let waiter = wait.then(|| hub.wait_for(&command.id));
    // An open app is handed it at once …
    publish(state, &command).await;
    // … and when none is listening, the phone is asked to come and get it.
    if !devices.iter().any(|id| hub.is_listening(id))
        && hub
            .reach
            .hint(state, &command.user_id, command.device_id.as_deref())
            .await
    {
        let now = to_rfc3339_utc(Utc::now());
        sqlx::query!(
            "UPDATE device_commands SET hinted_at = ? WHERE id = ?",
            now,
            command.id
        )
        .execute(db)
        .await?;
    }
    Ok(Some((command, waiter)))
}

/// How an attempt to get a command done ended, as far as the caller waits.
#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    /// A device answered in time: done or failed (or it ran out meanwhile).
    Settled(DeviceCommand),
    /// No answer yet. It stays in the queue and will be done at a later
    /// sync or tap; `offered` says the user was shown a notification for it.
    Queued {
        command: DeviceCommand,
        offered: bool,
    },
    /// The user has no device that could do it.
    NoDevice,
}

/// The whole ladder for one command, as far as a tool call waits for it.
pub async fn deliver(state: &AppState, new: &NewCommand<'_>) -> Result<Delivery> {
    let hub = &state.commands;
    let Some((command, Some(mut waiter))) = send(state, new, true).await? else {
        return Ok(Delivery::NoDevice);
    };
    if let Ok(Ok(settled)) = tokio::time::timeout(hub.wait, &mut waiter).await {
        return Ok(Delivery::Settled(settled));
    }
    // Stop waiting; a result that slipped in just now is still taken.
    waiter.close();
    hub.stop_waiting(&command.id);
    if let Ok(settled) = waiter.try_recv() {
        return Ok(Delivery::Settled(settled));
    }
    let command = get(&state.db, &command.user_id, &command.id)
        .await?
        .unwrap_or(command);
    if command.is_settled() {
        return Ok(Delivery::Settled(command));
    }
    let offered = (command.offer_tap || command.needs_unlock) && offer(state, &command).await?;
    Ok(Delivery::Queued { command, offered })
}

/// Rung four: a notification the user can tap, with the command inside.
/// `true` when one was sent. A command is offered once.
pub async fn offer(state: &AppState, command: &DeviceCommand) -> Result<bool> {
    let now = to_rfc3339_utc(Utc::now());
    let first = sqlx::query!(
        "UPDATE device_commands SET offered_at = ?
         WHERE id = ? AND offered_at IS NULL AND state IN ('pending', 'sent', 'needs_user')",
        now,
        command.id
    )
    .execute(&state.db)
    .await?
    .rows_affected()
        == 1;
    if !first {
        return Ok(false);
    }
    let sent = state
        .commands
        .reach
        .offer(
            state,
            &CommandOffer {
                user_id: command.user_id.clone(),
                device_id: command.device_id.clone(),
                command: command.wire(),
                summary: command.summary.clone(),
                needs_unlock: command.needs_unlock,
            },
        )
        .await;
    if !sent {
        // Nothing went out: it may be offered when there is a way.
        sqlx::query!(
            "UPDATE device_commands SET offered_at = NULL WHERE id = ?",
            command.id
        )
        .execute(&state.db)
        .await?;
    }
    Ok(sent)
}

/// What a device reported, taken and passed on: the queue is brought up to
/// date and whoever waits — a tool call, or the Selu — hears of it.
pub async fn results_arrived(
    db: &SqlitePool,
    hub: &CommandHub,
    user_id: &str,
    device_id: &str,
    results: &[Value],
    now: DateTime<Utc>,
) -> Result<Vec<DeviceCommand>> {
    let settled = record_results(db, user_id, device_id, results, now).await?;
    for command in &settled {
        hub.settled(db, command, now).await;
    }
    Ok(settled)
}

/// Rung five: what has run out is marked so, and said.
pub async fn expire_due(
    db: &SqlitePool,
    hub: &CommandHub,
    now: DateTime<Utc>,
) -> Result<Vec<DeviceCommand>> {
    let now_text = to_rfc3339_utc(now);
    let due = sqlx::query!(
        r#"SELECT id as "id!", user_id FROM device_commands
           WHERE state IN ('pending', 'sent', 'needs_user') AND expires_at <= ?
           ORDER BY expires_at LIMIT 200"#,
        now_text
    )
    .fetch_all(db)
    .await?;
    let mut expired = Vec::new();
    for row in due {
        let marked = sqlx::query!(
            "UPDATE device_commands SET state = 'expired', completed_at = ?
             WHERE id = ? AND state IN ('pending', 'sent', 'needs_user')",
            now_text,
            row.id
        )
        .execute(db)
        .await?
        .rows_affected()
            == 1;
        if !marked {
            continue;
        }
        if let Some(command) = get(db, &row.user_id, &row.id).await? {
            hub.settled(db, &command, now).await;
            expired.push(command);
        }
    }
    Ok(expired)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::registry::tests::{seed_user, test_credentials, test_db};
    use crate::devices::registry::{self, NewDevice};

    /// A user with one paired phone that offers the made-up connector `notes`.
    pub(crate) async fn user_with_phone(db: &SqlitePool) -> (String, String) {
        let user_id = seed_user(db).await;
        let device_id = pair_phone(db, &user_id, json!({ "notes": "full" })).await;
        (user_id, device_id)
    }

    pub(crate) async fn pair_phone(db: &SqlitePool, user_id: &str, capabilities: Value) -> String {
        let registered = registry::register(
            db,
            &test_credentials(db),
            user_id,
            NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        let capabilities = capabilities.to_string();
        sqlx::query("UPDATE devices SET capabilities_json = ? WHERE id = ?")
            .bind(capabilities)
            .bind(&registered.device_id)
            .execute(db)
            .await
            .unwrap();
        registered.device_id
    }

    fn done(command_id: &str) -> Value {
        json!({
            "command_id": command_id, "state": "done",
            "result": { "identifier": "note-7" },
            "undo": { "action": "notes.delete", "args": { "identifier": "note-7" } }
        })
    }

    #[tokio::test]
    async fn a_command_waits_in_the_queue_until_a_device_that_offers_it_syncs() {
        let db = test_db().await;
        let (user_id, phone) = user_with_phone(&db).await;
        let tablet = pair_phone(&db, &user_id, json!({ "notes": "denied" })).await;
        let now = Utc::now();
        let args = json!({ "title": "Milk" });
        let command = enqueue(
            &db,
            &NewCommand::new(&user_id, "notes.create", &args, "Write down: Milk"),
            now,
        )
        .await
        .unwrap();
        assert_eq!(command.state, PENDING);
        assert_eq!(command.connector(), "notes");

        assert!(
            take_for_device(&db, &user_id, &tablet, now)
                .await
                .unwrap()
                .is_empty(),
            "a device that does not offer the connector is not handed the command"
        );
        let handed = take_for_device(&db, &user_id, &phone, now).await.unwrap();
        assert_eq!(handed.len(), 1);
        assert_eq!(
            handed[0].wire(),
            json!({
                "id": command.id, "action": "notes.create", "args": { "title": "Milk" },
                "expires_at": command.expires_at, "needs_unlock": false
            })
        );
        assert_eq!(handed[0].state, SENT);

        // Until a result arrives the command is handed over at every sync.
        let again = take_for_device(&db, &user_id, &phone, now).await.unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].attempts, 2);

        // Once it has run out nobody is handed it.
        let late = now + Duration::hours(DEFAULT_LIFETIME_HOURS + 1);
        assert!(
            take_for_device(&db, &user_id, &phone, late)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_same_result_reported_twice_is_taken_once() {
        let db = test_db().await;
        let (user_id, phone) = user_with_phone(&db).await;
        let now = Utc::now();
        let args = json!({ "title": "Milk" });
        let command = enqueue(
            &db,
            &NewCommand::new(&user_id, "notes.create", &args, "Write down: Milk"),
            now,
        )
        .await
        .unwrap();
        // Delivered twice: at two syncs.
        take_for_device(&db, &user_id, &phone, now).await.unwrap();
        take_for_device(&db, &user_id, &phone, now).await.unwrap();

        let first = record_results(&db, &user_id, &phone, &[done(&command.id)], now)
            .await
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].state, DONE);
        assert_eq!(first[0].result, Some(json!({ "identifier": "note-7" })));
        assert_eq!(
            first[0].undo,
            Some(json!({ "action": "notes.delete", "args": { "identifier": "note-7" } }))
        );
        assert_eq!(first[0].device_id.as_deref(), Some(phone.as_str()));

        // The device answers the second delivery with the result it stored.
        let second = record_results(
            &db,
            &user_id,
            &phone,
            &[json!({ "command_id": command.id, "state": "failed", "error_code": "boom" })],
            now,
        )
        .await
        .unwrap();
        assert!(second.is_empty(), "one command, one result");
        let stored = get(&db, &user_id, &command.id).await.unwrap().unwrap();
        assert_eq!(stored.state, DONE);
        assert!(
            take_for_device(&db, &user_id, &phone, now)
                .await
                .unwrap()
                .is_empty(),
            "a command that is done is not handed over again"
        );
    }

    #[tokio::test]
    async fn results_are_only_taken_from_whose_command_it_is() {
        let db = test_db().await;
        let (user_id, phone) = user_with_phone(&db).await;
        let other_phone = pair_phone(&db, &user_id, json!({ "notes": "full" })).await;
        let stranger = seed_user(&db).await;
        let strangers_phone = pair_phone(&db, &stranger, json!({ "notes": "full" })).await;
        let now = Utc::now();
        let args = json!({});
        let mut new = NewCommand::new(&user_id, "notes.create", &args, "Write it down");
        new.device_id = Some(&phone);
        let command = enqueue(&db, &new, now).await.unwrap();

        for (user, device) in [(&stranger, &strangers_phone), (&user_id, &other_phone)] {
            assert!(
                record_results(&db, user, device, &[done(&command.id)], now)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            get(&db, &user_id, &command.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            PENDING
        );
        // An undo for another connector is not kept; a failure carries a code.
        let failed = record_results(
            &db,
            &user_id,
            &phone,
            &[
                json!({ "command_id": command.id, "state": "failed", "error_code": "unsupported",
                      "undo": { "action": "other.delete", "args": {} } }),
            ],
            now,
        )
        .await
        .unwrap();
        assert_eq!(failed[0].state, FAILED);
        assert_eq!(failed[0].error_code.as_deref(), Some("unsupported"));
        assert_eq!(failed[0].undo, None);
    }

    #[tokio::test]
    async fn a_command_the_device_holds_for_the_user_stays_open() {
        let db = test_db().await;
        let (user_id, phone) = user_with_phone(&db).await;
        let now = Utc::now();
        let args = json!({});
        let command = enqueue(
            &db,
            &NewCommand::new(&user_id, "notes.create", &args, "Write it down"),
            now,
        )
        .await
        .unwrap();
        let settled = record_results(
            &db,
            &user_id,
            &phone,
            &[json!({ "command_id": command.id, "state": "needs_user" })],
            now,
        )
        .await
        .unwrap();
        assert!(settled.is_empty());
        let stored = get(&db, &user_id, &command.id).await.unwrap().unwrap();
        assert_eq!(stored.state, NEEDS_USER);
        assert!(!stored.is_settled());
        assert_eq!(
            take_for_device(&db, &user_id, &phone, now)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    // ── The ladder ──────────────────────────────────────────────────────────

    use crate::devices::reach::Recording;
    use crate::proactive::test_support::{TestApp, test_app};

    /// A server whose user has a phone that offers `notes`, with a recording
    /// stand-in for the push side and a short wait.
    async fn app_with_phone() -> (TestApp, String, Arc<Recording>) {
        let mut app = test_app().await;
        let reach = Arc::new(Recording::default());
        app.state.commands = CommandHub::new(reach.clone(), app.state.conversation_events.clone());
        app.state.commands.wait = std::time::Duration::from_millis(150);
        let device_id = pair_phone(&app.state.db, &app.user_id, json!({ "notes": "full" })).await;
        (app, device_id, reach)
    }

    async fn result_signals(db: &SqlitePool) -> Vec<(String, String, Value)> {
        sqlx::query_as::<_, (String, String, String)>(
            "SELECT kind, title, payload_json FROM signals WHERE kind LIKE 'device.command_%' ORDER BY received_at",
        )
        .fetch_all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|(kind, title, payload)| (kind, title, serde_json::from_str(&payload).unwrap()))
        .collect()
    }

    #[tokio::test]
    async fn an_open_app_is_handed_the_command_and_its_answer_ends_the_wait() {
        let (mut app, device_id, reach) = app_with_phone().await;
        app.state.commands.wait = std::time::Duration::from_secs(20);
        let state = app.state.clone();
        let _stream = state.commands.listen(&device_id);
        let mut events = state.conversation_events.subscribe();

        // The app: answers what it is handed on the stream.
        let phone = {
            let (state, user_id, device_id) =
                (state.clone(), app.user_id.clone(), device_id.clone());
            tokio::spawn(async move {
                let event = events.recv().await.unwrap();
                assert_eq!(event.event_type, EVENT);
                let id = event.payload["command"]["id"].as_str().unwrap().to_string();
                results_arrived(
                    &state.db,
                    &state.commands,
                    &user_id,
                    &device_id,
                    &[done(&id)],
                    Utc::now(),
                )
                .await
                .unwrap();
            })
        };

        let args = json!({ "title": "Milk" });
        let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
        new.run_id = Some("run-1");
        new.offer_tap = true;
        let started = std::time::Instant::now();
        let delivery = deliver(&state, &new).await.unwrap();
        phone.await.unwrap();
        let Delivery::Settled(command) = delivery else {
            panic!("the app answered: {delivery:?}");
        };
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert_eq!(command.state, DONE);
        assert_eq!(command.result, Some(json!({ "identifier": "note-7" })));
        assert!(command.undo.is_some());
        // Nothing was pushed, and the Selu is not told a second time.
        assert!(reach.hints.lock().unwrap().is_empty());
        assert!(reach.offers.lock().unwrap().is_empty());
        assert!(result_signals(&state.db).await.is_empty());
    }

    #[tokio::test]
    async fn a_silent_phone_is_hinted_then_offered_a_tap_and_the_late_result_becomes_one_signal() {
        let (app, device_id, reach) = app_with_phone().await;
        let state = &app.state;
        let args = json!({ "title": "Milk" });
        let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
        new.run_id = Some("run-1");
        new.offer_tap = true;

        let Delivery::Queued { command, offered } = deliver(state, &new).await.unwrap() else {
            panic!("nobody answered");
        };
        assert!(offered);
        assert_eq!(
            *reach.hints.lock().unwrap(),
            vec![(app.user_id.clone(), None)]
        );
        let offers = reach.offers.lock().unwrap().clone();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].command, command.wire());
        assert_eq!(offers[0].summary, "Write down: Milk");
        // It is offered once.
        assert!(!offer(state, &command).await.unwrap());

        // The tap: the phone did it from the notification and says so at
        // its next sync — twice, because the first answer got lost.
        for _ in 0..2 {
            results_arrived(
                &state.db,
                &state.commands,
                &app.user_id,
                &device_id,
                &[done(&command.id)],
                Utc::now(),
            )
            .await
            .unwrap();
        }
        let signals = result_signals(&state.db).await;
        assert_eq!(signals.len(), 1, "one result, one signal");
        let (kind, title, payload) = &signals[0];
        assert_eq!(kind, KIND_DONE);
        assert_eq!(title, "Write down: Milk");
        assert_eq!(payload["command_id"], command.id.as_str());
        assert_eq!(payload["asked_in_run"], "run-1");
        assert_eq!(payload["result"], json!({ "identifier": "note-7" }));

        // The Selu looks at it without anyone having to judge it first, in
        // a run that says why it started.
        crate::proactive::triage::run_tier0(&state.db, Utc::now())
            .await
            .unwrap();
        let (status, reason): (String, String) =
            sqlx::query_as("SELECT status, reason FROM signals WHERE kind = ?")
                .bind(KIND_DONE)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(status, "escalated");
        assert_eq!(reason, "something it had asked a device to do came back");
        crate::proactive::test_support::age_signals(&app).await;
        app.model
            .push_tool_call("stay_quiet", json!({ "reason": "Already said." }))
            .await;
        let run_id = crate::proactive::deliberate::run_for_user(state, &app.user_id)
            .await
            .unwrap()
            .unwrap();
        let trigger: String =
            sqlx::query_scalar("SELECT trigger FROM conversation_runs WHERE id = ?")
                .bind(&run_id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(trigger, "device_result");
    }

    #[tokio::test]
    async fn a_command_without_a_tap_is_only_queued_and_one_nobody_can_do_is_not_queued_at_all() {
        let (app, _, reach) = app_with_phone().await;
        let args = json!({});
        let new = NewCommand::new(
            &app.user_id,
            "notes.refresh",
            &args,
            "Look at the notes again",
        );
        let Delivery::Queued { offered, .. } = deliver(&app.state, &new).await.unwrap() else {
            panic!("nobody answered");
        };
        assert!(!offered);
        assert!(reach.offers.lock().unwrap().is_empty());

        // No device offers this connector.
        let new = NewCommand::new(&app.user_id, "lights.set", &args, "Switch the light on");
        assert_eq!(deliver(&app.state, &new).await.unwrap(), Delivery::NoDevice);
        assert!(dispatch(&app.state, &new).await.unwrap().is_none());
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM device_commands WHERE action = 'lights.set'")
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(queued, 0);
    }

    #[tokio::test]
    async fn a_command_nobody_waits_on_is_offered_after_the_wait_when_it_is_worth_a_tap() {
        let (app, _, reach) = app_with_phone().await;
        let args = json!({ "identifier": "note-7" });
        let mut new = NewCommand::new(&app.user_id, "notes.delete", &args, "Take back: Milk");
        new.offer_tap = true;
        let command = dispatch(&app.state, &new).await.unwrap().unwrap();
        assert_eq!(reach.hints.lock().unwrap().len(), 1);
        assert!(reach.offers.lock().unwrap().is_empty());
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let offers = reach.offers.lock().unwrap().clone();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].command["id"], command.id.as_str());
    }

    #[tokio::test]
    async fn what_runs_out_is_marked_expired_and_the_selu_is_told_once() {
        let (app, device_id, _) = app_with_phone().await;
        let db = &app.state.db;
        let args = json!({ "title": "Milk" });
        let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
        new.run_id = Some("run-1");
        new.lifetime = Duration::minutes(5);
        let Delivery::Queued { command, .. } = deliver(&app.state, &new).await.unwrap() else {
            panic!("nobody answered");
        };
        // Something nobody asked for runs out without a word.
        let silent = NewCommand {
            lifetime: Duration::minutes(5),
            ..NewCommand::new(&app.user_id, "notes.refresh", &args, "Look again")
        };
        dispatch(&app.state, &silent).await.unwrap().unwrap();

        let hub = &app.state.commands;
        assert!(expire_due(db, hub, Utc::now()).await.unwrap().is_empty());
        let later = Utc::now() + Duration::minutes(6);
        let expired = expire_due(db, hub, later).await.unwrap();
        assert_eq!(expired.len(), 2);
        assert!(expired.iter().all(|command| command.state == EXPIRED));
        assert!(expire_due(db, hub, later).await.unwrap().is_empty());
        // An expired command is not handed out any more.
        assert!(
            take_for_device(db, &app.user_id, &device_id, later)
                .await
                .unwrap()
                .is_empty()
        );
        let signals = result_signals(db).await;
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].0, KIND_EXPIRED);
        assert_eq!(signals[0].2["command_id"], command.id.as_str());
    }

    #[tokio::test]
    async fn a_device_counts_as_listening_for_as_long_as_its_stream_is_open() {
        let hub = CommandHub::default();
        assert!(!hub.is_listening("phone"));
        let first = hub.listen("phone");
        let second = hub.listen("phone");
        drop(first);
        assert!(hub.is_listening("phone"));
        drop(second);
        assert!(!hub.is_listening("phone"));
        // With no push side connected, nothing is sent and that is said.
        let app = test_app().await;
        let reach = crate::devices::reach::NotConnected;
        assert!(!PhoneReach::hint(&reach, &app.state, "user", None).await);
    }
}
