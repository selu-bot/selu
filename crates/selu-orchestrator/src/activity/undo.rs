//! Undo: taking back what an activity entry says was done.
//!
//! An entry can be taken back when whoever did the thing said how: a device
//! returns an undo descriptor with its result, and that descriptor is a
//! command for the same connector. Core does not know what the reverse of
//! anything is — it only runs what the provider handed back.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::activity::{self, Entry};
use crate::devices::commands::{self, DeviceCommand, NewCommand};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

#[derive(Debug, thiserror::Error)]
pub enum UndoError {
    #[error("no such entry")]
    NotFound,
    #[error("the entry has nothing to take back")]
    NothingToUndo,
    #[error("already taken back")]
    AlreadyUndone,
    #[error("taking it back is under way")]
    Underway,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for UndoError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

/// What asking for an undo led to.
#[derive(Debug, serde::Serialize)]
pub struct Undo {
    /// `done`: it is taken back. `queued`: it will be as soon as the device
    /// that has to do it can be reached.
    pub status: &'static str,
    pub entry: Entry,
}

/// The descriptor for something a device did: the command that reverses it,
/// for the device that did it.
#[allow(dead_code)] // written by M5-S5, which removes this line
pub fn command_descriptor(command: &DeviceCommand) -> Option<Value> {
    let undo = command.undo.as_ref()?;
    Some(json!({
        "command": {
            "action": undo.get("action")?,
            "args": undo.get("args").cloned().unwrap_or_else(|| json!({})),
            "device_id": command.device_id,
        }
    }))
}

fn undo_summary(language: &str, summary: &str) -> String {
    if language.starts_with("de") {
        format!("Rückgängig machen: {summary}")
    } else {
        format!("Take back: {summary}")
    }
}

/// Take back what an entry says was done.
pub async fn start(state: &AppState, user_id: &str, entry_id: &str) -> Result<Undo, UndoError> {
    let db = &state.db;
    let row = sqlx::query!(
        "SELECT summary, undo_json, undone_at FROM activity_log WHERE id = ? AND user_id = ?",
        entry_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    .ok_or(UndoError::NotFound)?;
    if row.undone_at.is_some() {
        return Err(UndoError::AlreadyUndone);
    }
    let descriptor: Value = row
        .undo_json
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .ok_or(UndoError::NothingToUndo)?;

    let Some(reverse) = descriptor.get("command") else {
        return Err(UndoError::NothingToUndo);
    };
    let action = reverse
        .get("action")
        .and_then(Value::as_str)
        .ok_or(UndoError::NothingToUndo)?;
    // One reverse command per entry: a second tap finds the first.
    let underway = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM device_commands
           WHERE user_id = ? AND undo_of = ? AND state IN ('pending', 'sent', 'needs_user')"#,
        user_id,
        entry_id
    )
    .fetch_one(db)
    .await?;
    if underway > 0 {
        return Err(UndoError::Underway);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let args = reverse.get("args").cloned().unwrap_or_else(|| json!({}));
    let summary = undo_summary(&language, &row.summary);
    let mut new = NewCommand::new(user_id, action, &args, &summary);
    new.device_id = reverse.get("device_id").and_then(Value::as_str);
    new.undo_of = Some(entry_id);
    // The user asked for it just now: worth a tap if the device stays silent.
    new.offer_tap = true;
    // No device that could do it is left: it cannot be taken back.
    if commands::dispatch(state, &new).await?.is_none() {
        return Err(UndoError::NothingToUndo);
    }

    let entry = activity::get(db, user_id, entry_id)
        .await?
        .ok_or(UndoError::NotFound)?;
    Ok(Undo {
        status: "queued",
        entry,
    })
}

/// A command that takes something back was settled by a device: when it was
/// done, the entry it belongs to is taken back. Returns that entry's id.
pub async fn command_settled(
    db: &SqlitePool,
    command: &DeviceCommand,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let Some(entry_id) = command.undo_of.as_deref() else {
        return Ok(None);
    };
    if command.state != commands::DONE {
        return Ok(None);
    }
    let undone_at = to_rfc3339_utc(now);
    let marked = sqlx::query!(
        "UPDATE activity_log SET undone_at = ? WHERE id = ? AND user_id = ? AND undone_at IS NULL",
        undone_at,
        entry_id,
        command.user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    Ok(marked.then(|| entry_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::NewEntry;
    use crate::proactive::test_support::test_app;

    #[tokio::test]
    async fn undo_queues_the_reverse_command_once_and_hands_it_to_an_open_app() {
        let app = test_app().await;
        let db = &app.state.db;
        crate::devices::commands::tests::pair_phone(db, &app.user_id, json!({ "notes": "full" }))
            .await;
        let mut events = app.state.conversation_events.subscribe();

        let plain = activity::record(
            db,
            &app.user_id,
            &NewEntry {
                kind: "told",
                summary: "Told you about the dentist",
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            start(&app.state, &app.user_id, &plain).await,
            Err(UndoError::NothingToUndo)
        ));
        assert!(matches!(
            start(&app.state, &app.user_id, "no-such-entry").await,
            Err(UndoError::NotFound)
        ));

        let descriptor =
            json!({ "command": { "action": "notes.delete", "args": { "identifier": "n1" } } });
        let entry_id = activity::record(
            db,
            &app.user_id,
            &NewEntry {
                kind: "did",
                summary: "Wrote down: Milk",
                undo: Some(&descriptor),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            start(&app.state, "someone-else", &entry_id).await,
            Err(UndoError::NotFound)
        ));

        let started = start(&app.state, &app.user_id, &entry_id).await.unwrap();
        assert_eq!(started.status, "queued");
        assert!(started.entry.can_undo && started.entry.undone_at.is_none());
        let (id, action, summary): (String, String, String) =
            sqlx::query_as("SELECT id, action, summary FROM device_commands WHERE undo_of = ?")
                .bind(&entry_id)
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(action, "notes.delete");
        assert_eq!(summary, "Take back: Wrote down: Milk");

        // An open app is handed the command on the stream, not journaled.
        let event = events.recv().await.unwrap();
        assert_eq!(event.event_type, commands::EVENT);
        assert_eq!(event.id, 0);
        assert_eq!(event.payload["command"]["id"], id);
        assert_eq!(event.payload["command"]["action"], "notes.delete");
        assert_eq!(
            event.payload["command"]["args"],
            json!({ "identifier": "n1" })
        );

        // A second tap does not queue a second command.
        assert!(matches!(
            start(&app.state, &app.user_id, &entry_id).await,
            Err(UndoError::Underway)
        ));

        // The device did it: the entry is taken back, and stays so.
        let mut command = commands::get(db, &app.user_id, &id).await.unwrap().unwrap();
        command.state = commands::DONE.to_string();
        assert_eq!(
            command_settled(db, &command, Utc::now()).await.unwrap(),
            Some(entry_id.clone())
        );
        assert_eq!(
            command_settled(db, &command, Utc::now()).await.unwrap(),
            None
        );
        sqlx::query("UPDATE device_commands SET state = 'done' WHERE id = ?")
            .bind(&id)
            .execute(db)
            .await
            .unwrap();
        assert!(matches!(
            start(&app.state, &app.user_id, &entry_id).await,
            Err(UndoError::AlreadyUndone)
        ));
    }
}
