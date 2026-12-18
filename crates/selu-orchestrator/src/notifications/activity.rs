//! What is left of "working on it" on the phone's Lock Screen.
//!
//! The server no longer shows a run on a Lock Screen: nothing is started
//! when somebody asks their Selu something, and when the answer is there
//! the phone gets one notification (`notifications::answer`). What the
//! Selu shows of its own accord — when to leave, something under way — is
//! `notifications::lock_screen` and is not touched from here.
//!
//! One thing remains, for phones whose app is older than this change: such
//! an app may still show a "working on it" activity (started by the server
//! before it was updated) and tells the server the token that ends it. An
//! activity like that is ended at once through that token and the token is
//! forgotten, so no phone is left with one that never ends. Once no such
//! app is in use any more this module can go.

use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::{Value, json};

use crate::devices::registry as devices;
use crate::notifications::outbox::{self, Attempt, CHANNEL_APNS_LIVE_ACTIVITY, Queued};
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::state::AppState;

/// The phone's system ends an activity by itself after eight hours and
/// takes it off the Lock Screen four hours later; its token is of no use
/// after that.
const TOKEN_LIFETIME_HOURS: i64 = 12;

/// How long "Done" stays on the Lock Screen. Without a moment to leave at,
/// the phone's system keeps an ended activity there for up to four hours.
pub const LEAVES_AFTER_SECONDS: i64 = 60;

/// Why a row that would start or end a run's activity the old way is
/// dropped unsent.
const NOT_SHOWN_ANY_MORE: &str = "activity.not_shown_any_more";

/// Queue the end of every activity a phone shows for a run. Run by the
/// outbox before each pass: whenever an older app says what it shows, the
/// next pass ends it.
pub(crate) async fn end_left_over(state: &AppState) -> Result<()> {
    if state.push_relay.protocol() != Protocol::V2 {
        return Ok(());
    }
    let too_old = (Utc::now() - Duration::hours(TOKEN_LIFETIME_HOURS))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    sqlx::query!("DELETE FROM live_activities WHERE created_at < ?", too_old)
        .execute(&state.db)
        .await?;
    // An activity that already has an end waiting, or one whose end could
    // not be sent, is left alone until the phone names it again.
    let rows = sqlx::query!(
        r#"SELECT a.device_id as "device_id!", a.run_id as "run_id!", d.user_id as "user_id!"
           FROM live_activities a
           JOIN devices d ON d.id = a.device_id
           -- What the Selu shows of its own accord ends by its own rules.
           WHERE NOT EXISTS (SELECT 1 FROM selu_activities s WHERE s.id = a.run_id)
             AND NOT EXISTS (
                 SELECT 1 FROM notification_outbox o
                 WHERE o.device_id = a.device_id AND o.collapse_id = a.run_id
                   AND o.channel = 'apns_live_activity'
                   AND o.status IN ('queued', 'failed') AND o.created_at >= a.created_at)"#
    )
    .fetch_all(&state.db)
    .await?;
    for row in &rows {
        outbox::enqueue_other(
            state,
            &outbox::Other {
                user_id: &row.user_id,
                device_id: Some(&row.device_id),
                channel: CHANNEL_APNS_LIVE_ACTIVITY,
                pipe_id: None,
                collapse_id: &row.run_id,
                details: &json!({ "event": "end", "run_id": row.run_id }),
            },
        )
        .await?;
    }
    Ok(())
}

/// What ends an activity, through that activity's own token, in the shape
/// the older app's `AgentTaskAttributes` reads. `began` is when the run
/// started, so "Done" says how long it took; the activity leaves the Lock
/// Screen a little later by itself.
pub fn end_payload(began: i64, now: i64) -> Value {
    json!({
        "aps": {
            "timestamp": now,
            "event": "end",
            "content-state": {
                "status": "Completed", "lastTool": null,
                "startedAt": began.min(now) as f64, "completedAt": now as f64,
            },
            "dismissal-date": now + LEAVES_AFTER_SECONDS,
        }
    })
}

pub(crate) async fn send(state: &AppState, queued: &Queued) -> Attempt {
    let Some(details) = queued.details(state) else {
        return Attempt::GiveUp("outbox.unreadable_payload");
    };
    // A start that was still waiting when the server was updated, and
    // anything meant for the relay that kept its own list of activities:
    // nothing is shown for a run any more.
    if details["event"] != "end" || state.push_relay.protocol() != Protocol::V2 {
        return Attempt::GiveUp(NOT_SHOWN_ANY_MORE);
    }
    let Some(device_id) = &queued.device_id else {
        return Attempt::GiveUp("outbox.incomplete");
    };
    let run_id = details["run_id"].as_str().unwrap_or_default();
    let (token, environment) = match devices::activity_token(&state.db, device_id, run_id).await {
        Ok(Some(found)) => found,
        Ok(None) => return Attempt::GiveUp("activity.gone"),
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let now = Utc::now().timestamp();
    let began = run_began(state, run_id).await.unwrap_or(now);
    let outcome = state
        .push_relay
        .send(&Push::V2(SignedPush {
            device_token: token,
            environment,
            push_type: PushType::LiveActivity,
            category: None,
            interruption: None,
            collapse_id: None,
            urgent: false,
            payload: end_payload(began, now),
        }))
        .await;
    let attempt = match outcome {
        RelayOutcome::Delivered => Attempt::Sent,
        RelayOutcome::Unregistered => Attempt::GiveUp("device.unregistered"),
        RelayOutcome::Refused(code) => Attempt::GiveUp(code),
        RelayOutcome::Failed(code) => return Attempt::Retry(code),
    };
    // Ended, or the phone ended it itself: the token is of no further use
    // either way.
    match devices::forget_activity(&state.db, device_id, run_id).await {
        Ok(()) => attempt,
        Err(_) => Attempt::Retry("outbox.storage"),
    }
}

/// When a run started, in seconds since 1970.
async fn run_began(state: &AppState, run_id: &str) -> Option<i64> {
    let began = sqlx::query_scalar!(
        r#"SELECT COALESCE(started_at, created_at) as "began!: String"
           FROM conversation_runs WHERE id = ?"#,
        run_id
    )
    .fetch_optional(&state.db)
    .await
    .ok()??;
    crate::services::timestamps::parse_utc(&began)
        .ok()
        .map(|began| began.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{DeviceUpdate, LiveActivityToken};
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::notifications::outbox::{drain, main_thread};
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::test_support::{TestApp, test_app};

    /// A run as the journal has it.
    async fn run(app: &TestApp, run_id: &str, status: &str) {
        let (_, thread_id) = main_thread(&app.state.db, &app.user_id).await.unwrap();
        sqlx::query(
            "INSERT INTO conversation_runs (id, thread_id, user_id, client_message_id, status)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET status = excluded.status",
        )
        .bind(run_id)
        .bind(&thread_id)
        .bind(&app.user_id)
        .bind(run_id)
        .bind(status)
        .execute(&app.state.db)
        .await
        .unwrap();
    }

    /// What an app from before this change says while it shows a run.
    fn shows(run_id: &str, token: &str) -> DeviceUpdate {
        DeviceUpdate {
            live_activity: Some(LiveActivityToken {
                run_id: run_id.into(),
                token: Some(token.into()),
            }),
            ..Default::default()
        }
    }

    async fn phone_says(app: &TestApp, device_id: &str, update: DeviceUpdate) {
        devices::update(&app.state.db, &app.user_id, device_id, update)
            .await
            .unwrap()
            .expect("the device is the user's");
    }

    /// An older app still shows "working on it" for a run — one that is
    /// under way or one that is long over. Either way the server ends it
    /// as soon as it hears of it, once, and forgets the token.
    #[tokio::test]
    async fn an_activity_an_older_app_still_shows_for_a_run_is_ended_at_once() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        run(&app, "run-1", "running").await;

        phone_says(&app, &device_id, shows("run-1", "activity-token-1")).await;
        drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].body["device_token"], "activity-token-1");
        assert_eq!(accepted[0].body["push_type"], "liveactivity");
        assert_eq!(accepted[0].body["priority"], 10);
        let end = &accepted[0].body["payload"]["aps"];
        assert_eq!(end["event"], "end");
        assert_eq!(end["content-state"]["status"], "Completed");
        assert!(
            end["content-state"]["startedAt"].as_f64().unwrap()
                <= end["content-state"]["completedAt"].as_f64().unwrap()
        );
        // It leaves the Lock Screen by itself a moment later.
        assert_eq!(
            end["dismissal-date"].as_i64().unwrap() - end["timestamp"].as_i64().unwrap(),
            LEAVES_AFTER_SECONDS
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_activities")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "a token that ended its activity is forgotten");

        // Further passes send nothing; one for a run nobody knows of (the
        // server was set up anew) is ended just the same.
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        phone_says(&app, &device_id, shows("run-unknown", "activity-token-2")).await;
        drain(&app.state).await;
        drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 2, "ended once, not at every pass");
        assert_eq!(accepted[1].body["device_token"], "activity-token-2");
        assert_eq!(accepted[1].body["payload"]["aps"]["event"], "end");
    }

    /// The older app hands the token of what it still shows over again
    /// every time it comes to the front. An end that could not be sent then
    /// gets another try instead of leaving the activity on the Lock Screen.
    #[tokio::test]
    async fn an_end_that_failed_is_tried_again_when_the_phone_says_it_still_shows_the_activity() {
        let mut app = test_app().await;
        let relay = RecordingRelay::speaking(Protocol::V2, 0);
        app.state.push_relay = relay.clone();
        let device_id = pair_phone(&app, "push-token-1").await;
        run(&app, "run-1", "completed").await;
        phone_says(&app, &device_id, shows("run-1", "activity-token-1")).await;

        // The end was tried as often as anything is and given up.
        {
            let _busy = app.state.outbox_lock.lock().await;
            end_left_over(&app.state).await.unwrap();
            sqlx::query(
                "UPDATE notification_outbox SET attempts = ?, status = 'failed'
                 WHERE channel = 'apns_live_activity'",
            )
            .bind(outbox::MAX_ATTEMPTS)
            .execute(&app.state.db)
            .await
            .unwrap();
        }
        drain(&app.state).await;
        assert!(relay.all.lock().await.is_empty(), "given up, not sent");

        // Said once more a moment later, it is ended after all.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        phone_says(&app, &device_id, shows("run-1", "activity-token-1")).await;
        drain(&app.state).await;
        let all = relay.all.lock().await.clone();
        assert_eq!(all.len(), 1);
        let Push::V2(end) = &all[0] else {
            panic!("a signed push");
        };
        assert_eq!(end.device_token, "activity-token-1");
        assert_eq!(end.payload["aps"]["event"], "end");
    }

    /// What was queued before the server was updated: a start is never
    /// sent, and the relay that kept its own list is not asked for anything.
    #[tokio::test]
    async fn a_start_left_in_the_outbox_from_before_is_dropped_unsent() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        async fn queue(app: &TestApp, device_id: &str, event: &str, run_id: &str) {
            outbox::enqueue_other(
                &app.state,
                &outbox::Other {
                    user_id: &app.user_id,
                    device_id: Some(device_id),
                    channel: CHANNEL_APNS_LIVE_ACTIVITY,
                    pipe_id: Some("pipe-1"),
                    collapse_id: run_id,
                    details: &json!({
                        "event": event, "pipe_id": "pipe-1", "thread_id": "thread-1",
                        "run_id": run_id,
                    }),
                },
            )
            .await
            .unwrap();
        }
        queue(&app, &device_id, "start", "run-1").await;
        drain(&app.state).await;
        assert!(fake.accepted.lock().await.is_empty());

        // The same for a relay that speaks the first protocol.
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        queue(&app, &device_id, "start", "run-2").await;
        queue(&app, &device_id, "end", "run-2").await;
        drain(&app.state).await;
        assert!(relay.all.lock().await.is_empty());
        let dropped: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT status, last_error FROM notification_outbox
             WHERE channel = 'apns_live_activity'",
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap();
        assert_eq!(dropped.len(), 3);
        assert!(
            dropped
                .iter()
                .all(|row| row == &("dropped".to_string(), Some(NOT_SHOWN_ANY_MORE.to_string())))
        );
    }
}
