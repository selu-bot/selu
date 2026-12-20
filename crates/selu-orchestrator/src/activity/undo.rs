//! Undo: taking back what an activity entry says was done.
//!
//! An entry can be taken back when whoever did the thing said how. A device
//! returns an undo descriptor with its result, and that descriptor is a
//! command for the same connector. A skill's tool returns `undo` in its
//! result, naming another of its own tools and the arguments for it. Core
//! does not know what the reverse of anything is — it only runs what the
//! provider handed back, and only for the provider that handed it back.
//!
//! One thing core does itself and so takes back itself: putting a card away
//! because what it needed is dealt with (see `proactive::settling`).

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
    #[error("it could not be taken back")]
    Failed,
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

/// The descriptor for something a skill's tool did, read from the tool's
/// own result: `"undo": { "tool": "<one of its tools>", "args": { … } }`.
/// The tool named is always one of the same capability.
pub fn tool_descriptor(capability_id: &str, result: &str) -> Option<Value> {
    let result: Value = serde_json::from_str(result).ok()?;
    let undo = result.get("undo")?;
    let tool = undo
        .get("tool")
        .and_then(Value::as_str)
        .filter(|tool| !tool.is_empty() && !tool.contains("__"))?;
    let args = match undo.get("args") {
        Some(args) if args.is_object() => args.clone(),
        None => json!({}),
        Some(_) => return None,
    };
    Some(json!({
        "tool": { "capability_id": capability_id, "name": tool, "args": args }
    }))
}

fn undo_summary(language: &str, summary: &str) -> String {
    let action = activity::action_of(summary);
    if language.starts_with("de") {
        format!("Rückgängig machen: {action}")
    } else {
        format!("Take back: {action}")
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

    if let Some(tool) = descriptor.get("tool") {
        return take_back_with_tool(state, user_id, entry_id, &row.summary, tool).await;
    }
    if let Some(card) = descriptor.get("card") {
        return bring_card_back(state, user_id, entry_id, &row.summary, card).await;
    }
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
    // The entry now says that it is being taken back, wherever it is shown.
    activity::announce(state, user_id, entry_id, activity::EVENT_UPDATED).await;

    let entry = activity::get(db, user_id, entry_id)
        .await?
        .ok_or(UndoError::NotFound)?;
    Ok(Undo {
        status: "queued",
        entry,
    })
}

/// Take something back with the tool its skill named. The entry is claimed
/// first, so two taps make one call; when the tool fails the entry can be
/// taken back again, and the failure is written down.
async fn take_back_with_tool(
    state: &AppState,
    user_id: &str,
    entry_id: &str,
    summary: &str,
    tool: &Value,
) -> Result<Undo, UndoError> {
    let db = &state.db;
    let text = |key: &str| tool.get(key).and_then(Value::as_str);
    let (Some(capability_id), Some(name)) = (text("capability_id"), text("name")) else {
        return Err(UndoError::NothingToUndo);
    };
    let undone_at = to_rfc3339_utc(state.proactive.now());
    let claimed = sqlx::query!(
        "UPDATE activity_log SET undone_at = ? WHERE id = ? AND user_id = ? AND undone_at IS NULL",
        undone_at,
        entry_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Err(UndoError::AlreadyUndone);
    }
    let (pipe_id, thread_id) = crate::notifications::outbox::main_thread(db, user_id).await?;
    let outcome = crate::agents::engine::run_tool_for_user(
        state,
        user_id,
        crate::agents::engine::StoredTool {
            thread_id: Some(thread_id),
            pipe_id: Some(pipe_id),
            run_id: None,
            name: format!("{capability_id}__{name}"),
            args: tool.get("args").cloned().unwrap_or_else(|| json!({})),
            approval_id: None,
            takes_back: true,
        },
    )
    .await;
    let about = activity::About::default();
    if let Err(error) = outcome {
        tracing::warn!(entry_id, "A take-back failed: {error:#}");
        sqlx::query!(
            "UPDATE activity_log SET undone_at = NULL WHERE id = ? AND user_id = ?",
            entry_id,
            user_id
        )
        .execute(db)
        .await?;
        let failed = activity::take_back_failed(state, user_id, summary, about).await;
        activity::follows(db, user_id, failed.as_deref(), entry_id).await;
        return Err(UndoError::Failed);
    }
    activity::announce(state, user_id, entry_id, activity::EVENT_UPDATED).await;
    let undone = activity::acted(state, user_id, activity::UNDONE, summary, None, about).await;
    activity::follows(db, user_id, undone.as_deref(), entry_id).await;
    let entry = activity::get(db, user_id, entry_id)
        .await?
        .ok_or(UndoError::NotFound)?;
    Ok(Undo {
        status: "done",
        entry,
    })
}

/// Take back that the Selu put a card away: core did that itself, so core
/// reverses it. The card is in front of the person again as it was, and is
/// not put away for the same reason a second time. The entry is claimed
/// first, so two taps bring it back once.
async fn bring_card_back(
    state: &AppState,
    user_id: &str,
    entry_id: &str,
    summary: &str,
    card: &Value,
) -> Result<Undo, UndoError> {
    let db = &state.db;
    let Some(card_id) = card.get("id").and_then(Value::as_str) else {
        return Err(UndoError::NothingToUndo);
    };
    let undone_at = to_rfc3339_utc(state.proactive.now());
    let claimed = sqlx::query!(
        "UPDATE activity_log SET undone_at = ? WHERE id = ? AND user_id = ? AND undone_at IS NULL",
        undone_at,
        entry_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Err(UndoError::AlreadyUndone);
    }
    let back = crate::services::cards::bring_back(state, user_id, card_id).await;
    if !matches!(back, Ok(Some(_))) {
        // The card is gone, or the person has dealt with it since: there is
        // nothing to bring back, and the entry says what it said.
        sqlx::query!(
            "UPDATE activity_log SET undone_at = NULL WHERE id = ? AND user_id = ?",
            entry_id,
            user_id
        )
        .execute(db)
        .await?;
        back?;
        return Err(UndoError::NothingToUndo);
    }
    activity::announce(state, user_id, entry_id, activity::EVENT_UPDATED).await;
    let undone = activity::acted(
        state,
        user_id,
        activity::UNDONE,
        summary,
        None,
        activity::About::default(),
    )
    .await;
    activity::follows(db, user_id, undone.as_deref(), entry_id).await;
    let entry = activity::get(db, user_id, entry_id)
        .await?
        .ok_or(UndoError::NotFound)?;
    Ok(Undo {
        status: "done",
        entry,
    })
}

/// A device said what became of a command: that goes into the activity
/// log. Something it did is written down as done, with how to take it back
/// when the device said how; a command that takes something back marks the
/// entry it belongs to; what failed or ran out is written down as that.
pub async fn command_reported(log: activity::Log<'_>, command: &DeviceCommand, now: DateTime<Utc>) {
    let db = log.db;
    let language = crate::i18n::user_language(db, &command.user_id).await;
    let done = command.state == commands::DONE;
    let about = activity::About {
        run_id: command.run_id.as_deref(),
        command_id: Some(&command.id),
        approval_id: command.approval_id.as_deref(),
        ..Default::default()
    };
    if let Some(entry_id) = command.undo_of.as_deref() {
        let settled = command_settled(db, command, now).await;
        // The command's own words are "Take back: …"; the record says what
        // was taken back, or could not be.
        let what = activity::get(db, &command.user_id, entry_id)
            .await
            .ok()
            .flatten()
            .map_or_else(|| command.summary.clone(), |entry| entry.summary);
        // Taken back, or no longer being taken back: the entry reads
        // differently now either way.
        activity::announce(log, &command.user_id, entry_id, activity::EVENT_UPDATED).await;
        match settled {
            Ok(Some(_)) => {
                let undone =
                    activity::acted(log, &command.user_id, activity::UNDONE, &what, None, about)
                        .await;
                activity::follows(db, &command.user_id, undone.as_deref(), entry_id).await;
            }
            Ok(None) if !done => {
                let failed = activity::take_back_failed(log, &command.user_id, &what, about).await;
                activity::follows(db, &command.user_id, failed.as_deref(), entry_id).await;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::error!(command_id = %command.id, "Could not note an undo: {error:#}")
            }
        }
        return;
    }
    // The yes behind it: the one it was carried out for, or the one the
    // run that made the call had waited for.
    let approval_id = match (&command.approval_id, &command.run_id) {
        (Some(id), _) => Some(id.clone()),
        (None, Some(run_id)) => {
            let (connector, verb) = command
                .action
                .split_once('.')
                .unwrap_or((command.action.as_str(), ""));
            let provider_id = format!(
                "{}:{connector}",
                crate::providers::contract::Origin::Device.as_str()
            );
            crate::permissions::approvals::allowed_in_run(
                db,
                &command.user_id,
                run_id,
                &provider_id,
                verb,
            )
            .await
            .unwrap_or(None)
        }
        (None, None) => None,
    };
    let why = approval_id
        .is_some()
        .then(|| activity::because_allowed(&language));
    let undo = done.then(|| command_descriptor(command)).flatten();
    // Done reads as what happened; anything else as what was to happen.
    let action = match (&command.done_summary, done) {
        (Some(said), true) => said.clone(),
        (None, true) => activity::done_unworded(&language, &command.summary),
        (_, false) => command.summary.clone(),
    };
    activity::acted(
        log,
        &command.user_id,
        if done {
            activity::DID
        } else {
            activity::FAILED
        },
        &action,
        why,
        activity::About {
            approval_id: approval_id.as_deref(),
            undo: undo.as_ref(),
            ..about
        },
    )
    .await;
}

/// A command that takes something back was settled by a device: when it was
/// done, the entry it belongs to is taken back. Returns that entry's id.
async fn command_settled(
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
        let device_id = crate::devices::commands::tests::pair_phone(
            db,
            &app.user_id,
            json!({ "notes": "full" }),
        )
        .await;
        let mut events = app.state.conversation_events.subscribe();

        let plain = activity::write(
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
        let entry_id = activity::write(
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
        // The entry itself says that it is being taken back — also to a
        // client that reads the list afresh — and offers no second Undo.
        assert_eq!(started.entry.undo.as_deref(), Some("underway"));
        assert!(!started.entry.can_undo && started.entry.undone_at.is_none());
        let listed = activity::list(db, &app.user_id, None, 10).await.unwrap();
        let listed = listed.iter().find(|entry| entry.id == entry_id).unwrap();
        assert_eq!(listed, &started.entry);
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

        // Every open client is told that the entry reads differently now.
        let event = events.recv().await.unwrap();
        assert_eq!(event.event_type, activity::EVENT_UPDATED);
        assert!(event.id > 0, "kept for a client that reconnects");
        assert_eq!(event.entity_id.as_deref(), Some(entry_id.as_str()));
        assert_eq!(
            event.payload,
            json!({ "entry": serde_json::to_value(&started.entry).unwrap() })
        );

        // A second tap does not queue a second command.
        assert!(matches!(
            start(&app.state, &app.user_id, &entry_id).await,
            Err(UndoError::Underway)
        ));

        // The device did it: the entry is taken back, and stays so. The
        // stream says both: the entry changed, and a new one says what
        // was taken back.
        let done = json!({ "command_id": id, "state": "done", "result": {} });
        for _ in 0..2 {
            commands::results_arrived(
                db,
                &app.state.commands,
                &app.user_id,
                &device_id,
                std::slice::from_ref(&done),
                Utc::now(),
            )
            .await
            .unwrap();
        }
        let event = events.recv().await.unwrap();
        assert_eq!(event.event_type, activity::EVENT_UPDATED);
        let entry = &event.payload["entry"];
        assert_eq!(entry["id"], json!(entry_id));
        assert_eq!(entry["undo"], Value::Null);
        assert_eq!(entry["can_undo"], false);
        assert!(entry["undone_at"].is_string());
        let event = events.recv().await.unwrap();
        assert_eq!(event.event_type, activity::EVENT_CREATED);
        assert_eq!(event.payload["entry"]["kind"], "undone");
        assert_eq!(
            event.payload["entry"]["summary"],
            "Taken back: Wrote down: Milk"
        );
        assert!(
            events.try_recv().is_err(),
            "a result that comes twice is one"
        );
        assert!(matches!(
            start(&app.state, &app.user_id, &entry_id).await,
            Err(UndoError::AlreadyUndone)
        ));
    }

    #[tokio::test]
    async fn an_undo_the_device_could_not_do_is_offered_again_and_every_client_hears_it() {
        let app = test_app().await;
        let db = &app.state.db;
        let device_id = crate::devices::commands::tests::pair_phone(
            db,
            &app.user_id,
            json!({ "notes": "full" }),
        )
        .await;
        let descriptor =
            json!({ "command": { "action": "notes.delete", "args": { "identifier": "n1" } } });
        // Written the way everything is: the new entry is on the stream.
        let mut events = app.state.conversation_events.subscribe();
        let entry_id = activity::acted(
            &app.state,
            &app.user_id,
            activity::DID,
            "Wrote down: Milk",
            None,
            activity::About {
                undo: Some(&descriptor),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let event = events.recv().await.unwrap();
        assert_eq!(event.event_type, activity::EVENT_CREATED);
        assert_eq!(
            event.payload["entry"],
            json!({
                "id": entry_id, "kind": "did", "summary": "Wrote down: Milk", "why": null,
                "run_id": null, "card_id": null, "command_id": null, "approval_id": null,
                "can_undo": true, "undo": null, "undone_at": null, "text_removed": false,
                "created_at": event.payload["entry"]["created_at"],
            })
        );
        let (_, main) = crate::notifications::outbox::main_thread(db, &app.user_id)
            .await
            .unwrap();
        assert_eq!(event.conversation_id, main);

        start(&app.state, &app.user_id, &entry_id).await.unwrap();
        let command_id: String =
            sqlx::query_scalar("SELECT id FROM device_commands WHERE undo_of = ?")
                .bind(&entry_id)
                .fetch_one(db)
                .await
                .unwrap();
        commands::results_arrived(
            db,
            &app.state.commands,
            &app.user_id,
            &device_id,
            &[json!({ "command_id": command_id, "state": "failed", "error_code": "not_found" })],
            Utc::now(),
        )
        .await
        .unwrap();

        // It is no longer being taken back, and can be asked for again.
        let entry = activity::get(db, &app.user_id, &entry_id)
            .await
            .unwrap()
            .unwrap();
        assert!(entry.can_undo && entry.undo.is_none() && entry.undone_at.is_none());
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            if event.event_type.starts_with("activity.") {
                seen.push((
                    event.event_type.clone(),
                    event.payload["entry"]["kind"].as_str().unwrap().to_string(),
                    event.payload["entry"]["undo"].clone(),
                ));
            }
        }
        assert_eq!(
            seen,
            vec![
                (
                    "activity.updated".to_string(),
                    "did".to_string(),
                    json!("underway")
                ),
                (
                    "activity.updated".to_string(),
                    "did".to_string(),
                    Value::Null
                ),
                (
                    "activity.created".to_string(),
                    "failed".to_string(),
                    Value::Null
                ),
            ]
        );
    }

    async fn entries(app: &crate::proactive::test_support::TestApp) -> Vec<Entry> {
        let mut entries = activity::list(&app.state.db, &app.user_id, None, 50)
            .await
            .unwrap();
        entries.reverse();
        entries
    }

    async fn eventually<F, Fut>(what: &str, check: F)
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        for _ in 0..250 {
            if check().await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("never happened: {what}");
    }

    #[tokio::test]
    async fn undo_removes_what_the_selu_created_on_the_phone() {
        use crate::llm::provider::LlmResponse;
        use crate::providers::tools::tests::{app_with_phone, open_phone};
        let (app, device_id) = app_with_phone().await;
        let (phone, handed) = open_phone(&app, &device_id);
        app.model
            .push_tool_call(
                "calendar_create_event",
                json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
            )
            .await;
        app.model
            .push(LlmResponse::Text("It is in your calendar.".into()))
            .await;
        crate::proactive::test_support::chat(&app, "Put the dentist in my calendar").await;
        assert_eq!(phone.things.lock().await.len(), 1);

        // What it did is in the log, and can be taken back.
        let log = entries(&app).await;
        assert_eq!(log.len(), 1);
        let did = &log[0];
        assert_eq!(did.kind, "did");
        assert_eq!(did.summary, "Added “Dentist” to your calendar");
        assert!(did.can_undo && did.command_id.is_some());

        // Taking it back hands the phone the reverse it named itself, and
        // what was created is gone.
        let started = start(&app.state, &app.user_id, &did.id).await.unwrap();
        assert_eq!(started.status, "queued");
        eventually("the phone removed it", || async {
            phone.things.lock().await.is_empty()
        })
        .await;
        eventually("the entry is taken back", || async {
            entries(&app).await.len() == 2
        })
        .await;
        let handed = handed.lock().await.clone();
        assert_eq!(handed.len(), 2);
        assert_eq!(handed[1]["action"], "almanac.delete");
        assert_eq!(handed[1]["args"], json!({ "identifier": "made-1" }));
        let log = entries(&app).await;
        assert!(!log[0].can_undo && log[0].undone_at.is_some());
        assert_eq!(
            (log[1].kind.as_str(), log[1].summary.as_str()),
            ("undone", "Taken back: Added “Dentist” to your calendar")
        );
        // The take-back is not something to take back, and not done twice.
        assert!(!log[1].can_undo);
        assert!(matches!(
            start(&app.state, &app.user_id, &did.id).await,
            Err(UndoError::AlreadyUndone)
        ));
        // Nothing is left for the Selu to follow up on: the log says it all.
        let signals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(signals, 0);
    }

    #[tokio::test]
    async fn what_a_skills_tool_did_is_taken_back_with_the_tool_it_named() {
        use crate::llm::provider::LlmResponse;
        use crate::providers::tools::tests::install_diary;
        let app = test_app().await;
        let fixture = install_diary(&app, json!([])).await;
        let add = fixture.text("/serves/0/tool");
        let change = fixture.text("/serves/1/tool");
        let reverse = json!({ "entry": "e-1", "remove": true });
        fixture
            .fake
            .respond(
                &add,
                json!({ "ok": true, "undo": { "tool": change, "args": reverse } }),
            )
            .await;
        fixture.fake.respond(&change, json!({ "ok": true })).await;
        for title in ["Dentist", "Haircut"] {
            app.model
                .push_tool_call(
                    "calendar_create_event",
                    json!({ "title": title, "starts_at": "2031-03-04T09:30:00Z" }),
                )
                .await;
            app.model.push(LlmResponse::Text("Done.".into())).await;
            crate::proactive::test_support::chat(&app, "Put it in my calendar").await;
        }
        let log = entries(&app).await;
        assert_eq!(log.len(), 2);
        assert!(
            log.iter()
                .all(|entry| entry.kind == "did" && entry.can_undo)
        );

        let started = start(&app.state, &app.user_id, &log[0].id).await.unwrap();
        assert_eq!(started.status, "done");
        assert!(!started.entry.can_undo && started.entry.undone_at.is_some());
        let ran = fixture.fake.calls_of(&change).await;
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].args, reverse);
        // The take-back is written down once, as that — not as something
        // else the Selu did.
        let log = entries(&app).await;
        assert_eq!(
            log.iter()
                .map(|entry| entry.kind.as_str())
                .collect::<Vec<_>>(),
            ["did", "did", "undone"]
        );
        assert!(matches!(
            start(&app.state, &app.user_id, &log[0].id).await,
            Err(UndoError::AlreadyUndone)
        ));

        // A take-back that fails is said, written down, and can be tried again.
        fixture.fake.fail_next(&change, 1).await;
        assert!(matches!(
            start(&app.state, &app.user_id, &log[1].id).await,
            Err(UndoError::Failed)
        ));
        let log = entries(&app).await;
        assert!(log[1].can_undo);
        assert_eq!(log[3].kind, "failed");
        assert!(
            log[3].summary.starts_with("Couldn't take back: "),
            "{}",
            log[3].summary
        );
        let started = start(&app.state, &app.user_id, &log[1].id).await.unwrap();
        assert_eq!(started.status, "done");
    }

    #[test]
    fn a_tool_can_only_name_one_of_its_own_tools_to_take_something_back() {
        assert_eq!(
            tool_descriptor("cap", r#"{"undo":{"tool":"remove","args":{"id":"7"}}}"#),
            Some(
                json!({ "tool": { "capability_id": "cap", "name": "remove", "args": { "id": "7" } } })
            )
        );
        assert_eq!(
            tool_descriptor("cap", r#"{"undo":{"tool":"remove"}}"#),
            Some(json!({ "tool": { "capability_id": "cap", "name": "remove", "args": {} } }))
        );
        for result in [
            r#"{"ok":true}"#,
            "plain text",
            r#"{"undo":{"tool":"other__remove"}}"#,
            r#"{"undo":{"tool":"remove","args":"all"}}"#,
            r#"{"undo":{"args":{}}}"#,
        ] {
            assert_eq!(tool_descriptor("cap", result), None, "{result}");
        }
    }

    #[tokio::test]
    async fn what_a_device_could_not_do_or_did_not_do_in_time_is_written_down_as_failed() {
        let app = test_app().await;
        let db = &app.state.db;
        let device_id = crate::devices::commands::tests::pair_phone(
            db,
            &app.user_id,
            json!({ "notes": "full" }),
        )
        .await;
        let args = json!({ "text": "Milk" });
        let mut new = NewCommand::new(&app.user_id, "notes.add", &args, "Write down: Milk");
        new.run_id = Some("run-1");
        let refused = commands::dispatch(&app.state, &new).await.unwrap().unwrap();
        let late = commands::dispatch(&app.state, &new).await.unwrap().unwrap();
        commands::results_arrived(
            db,
            &app.state.commands,
            &app.user_id,
            &device_id,
            &[json!({ "command_id": refused.id, "state": "failed", "error_code": "not_permitted" })],
            Utc::now(),
        )
        .await
        .unwrap();
        commands::expire_due(
            db,
            &app.state.commands,
            Utc::now() + chrono::Duration::days(3),
        )
        .await
        .unwrap();
        let log = entries(&app).await;
        assert_eq!(log.len(), 2);
        for entry in &log {
            assert_eq!(entry.kind, "failed");
            assert_eq!(entry.summary, "Didn't work: Write down: Milk");
            assert!(!entry.can_undo);
        }
        assert_eq!(log[0].command_id.as_deref(), Some(refused.id.as_str()));
        assert_eq!(log[1].command_id.as_deref(), Some(late.id.as_str()));
    }
}
