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

// The queue arrives with the table; the delivery ladder and the tools that
// use it arrive with M5-S1 and M5-S2, which remove this line.
#![allow(dead_code)]

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The event on the stream that hands an open app a command.
pub const EVENT: &str = "device.command";

/// How long a command is worth doing when whoever asked for it does not say.
pub const DEFAULT_LIFETIME_HOURS: i64 = 24;

/// The error code a device reports for an action it does not know.
pub const UNSUPPORTED: &str = "unsupported";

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
    /// One plain sentence in the user's language: what it does.
    pub summary: &'a str,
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
            (id, user_id, device_id, action, args_json, summary, needs_unlock, offer_tap,
             run_id, approval_id, card_id, undo_of, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        new.user_id,
        new.device_id,
        new.action,
        args_json,
        new.summary,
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
        r#"SELECT id as "id!", user_id, device_id, action, args_json, summary, state,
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
        r#"SELECT id as "id!", user_id, device_id, action, args_json, summary, state,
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

/// Withdraw a command that has not been done. `true` when it was still open.
pub async fn cancel(db: &SqlitePool, user_id: &str, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let now_text = to_rfc3339_utc(now);
    Ok(sqlx::query!(
        "UPDATE device_commands SET state = 'cancelled', completed_at = ?
         WHERE id = ? AND user_id = ? AND state IN ('pending', 'sent', 'needs_user')",
        now_text,
        id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1)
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
        assert_eq!(failed[0].error_code.as_deref(), Some(UNSUPPORTED));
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
        assert!(cancel(&db, &user_id, &command.id, now).await.unwrap());
        assert!(!cancel(&db, &user_id, &command.id, now).await.unwrap());
    }
}
