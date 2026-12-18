//! "Working on it" on the phone's Lock Screen while a run is under way.
//!
//! A hint, never the truth: the run and its events stay authoritative when
//! the push service is slow, the relay is down or the phone is off.
//!
//! Starting and ending go through the notification outbox like everything
//! else that is sent to a phone, so there is one sender, one retry rule and
//! one place where a dead token is noticed.
//!
//! With the signed relay the phone gives the server two kinds of token
//! (`PATCH /api/v1/devices/{id}`): one to start activities with, and one
//! per running activity to end it. Nothing the user wrote is in what is
//! sent: the activity is headed with the Selu's name, which the push
//! service is told with every notification anyway.
//!
//! Only a run somebody follows in an app is shown (`RunWatch::Live`). What
//! the Selu does of its own accord, and a reminder core tells by itself,
//! start nothing here: they have nothing to show until there is a card,
//! and the card comes as a notification.
//!
//! What is started always ends: by the end sent when the run is over, by
//! the phone itself when it sees the run finish, and — when neither gets
//! through — it is marked out of date after [`STALE_AFTER_SECONDS`], so it
//! never goes on saying "working".

use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::{Value, json};

use crate::devices::registry as devices;
use crate::notifications::outbox::{self, Attempt, CHANNEL_APNS_LIVE_ACTIVITY, Queued};
use crate::notifications::relay::{Legacy, Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::state::AppState;

/// The phone's system ends an activity by itself after eight hours and
/// takes it off the Lock Screen four hours later; its token is of no use
/// after that.
const TOKEN_LIFETIME_HOURS: i64 = 12;

/// An activity whose end never reached the phone stops saying that the
/// Selu is working after this long. The app takes one down after the same
/// time (`AgentTaskAttributes.staleAfter`).
pub const STALE_AFTER_SECONDS: i64 = 10 * 60;

/// How long "Done" stays on the Lock Screen. Without a moment to leave at,
/// the phone's system keeps an ended activity there for up to four hours.
pub const LEAVES_AFTER_SECONDS: i64 = 60;

/// A run began: show it on the user's phones.
pub async fn run_started(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    thread_id: &str,
    run_id: &str,
    text: &str,
) {
    if !crate::notifications::settings::push_enabled(&state.db).await {
        return;
    }
    let queued = match state.push_relay.protocol() {
        Protocol::V1 => {
            // The relay as it runs today puts the first words of the
            // request on the Lock Screen.
            let title: String = text.chars().take(80).collect();
            let details = json!({
                "event": "start", "pipe_id": pipe_id, "thread_id": thread_id,
                "run_id": run_id, "title": title,
            });
            match devices::push_targets(&state.db, user_id).await {
                Ok(targets) => {
                    let ids = targets.into_iter().map(|target| target.device_id).collect();
                    queue(state, user_id, ids, pipe_id, run_id, &details).await
                }
                Err(e) => Err(e),
            }
        }
        Protocol::V2 => {
            let details = json!({
                "event": "start", "pipe_id": pipe_id, "thread_id": thread_id, "run_id": run_id,
            });
            match devices::activity_starters(&state.db, user_id).await {
                Ok(starters) => {
                    let ids = starters.into_iter().map(|s| s.device_id).collect();
                    queue(state, user_id, ids, pipe_id, run_id, &details).await
                }
                Err(e) => Err(e),
            }
        }
    };
    match queued {
        Ok(0) => {}
        Ok(_) => outbox::send_soon(state),
        Err(e) => tracing::warn!(
            run_id,
            "Could not queue what the phone shows for this run: {e:#}"
        ),
    }
}

async fn queue(
    state: &AppState,
    user_id: &str,
    device_ids: Vec<String>,
    pipe_id: &str,
    run_id: &str,
    details: &Value,
) -> Result<usize> {
    for device_id in &device_ids {
        outbox::enqueue_other(
            state,
            &outbox::Other {
                user_id,
                device_id: Some(device_id),
                channel: CHANNEL_APNS_LIVE_ACTIVITY,
                pipe_id: Some(pipe_id),
                collapse_id: run_id,
                details,
            },
        )
        .await?;
    }
    Ok(device_ids.len())
}

/// The run is over: end what the phones show.
pub async fn run_finished(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    thread_id: &str,
    run_id: &str,
) {
    let result = async {
        // A start that never left would only show something that is over.
        sqlx::query!(
            "UPDATE notification_outbox SET status = 'dropped', last_error = 'run.over'
             WHERE channel = 'apns_live_activity' AND collapse_id = ? AND status = 'queued'",
            run_id
        )
        .execute(&state.db)
        .await?;
        match state.push_relay.protocol() {
            Protocol::V1 => {
                if !crate::notifications::settings::push_enabled(&state.db).await {
                    return Ok(0);
                }
                // The relay as it runs today knows which phones show the run.
                outbox::enqueue_other(
                    state,
                    &outbox::Other {
                        user_id,
                        device_id: None,
                        channel: CHANNEL_APNS_LIVE_ACTIVITY,
                        pipe_id: Some(pipe_id),
                        collapse_id: run_id,
                        details: &json!({
                            "event": "end", "pipe_id": pipe_id, "thread_id": thread_id,
                            "run_id": run_id,
                        }),
                    },
                )
                .await?;
                Ok(1)
            }
            // Ended even when phones are not to be pushed to any more:
            // what is over must not stay on a Lock Screen.
            Protocol::V2 => queue_ends(state, Some(run_id)).await,
        }
    }
    .await;
    match result {
        Ok(0) => {}
        Ok(_) => outbox::send_soon(state),
        Err(e) => tracing::warn!(
            run_id,
            "Could not queue the end of what the phone shows: {e:#}"
        ),
    }
}

/// Queue the end of every activity whose run is over. A phone may tell the
/// server about an activity after its run has ended, or the server may have
/// been restarted in between; this is what catches both. Run by the outbox
/// before each pass.
pub(crate) async fn end_finished(state: &AppState) -> Result<()> {
    if state.push_relay.protocol() != Protocol::V2 {
        return Ok(());
    }
    let too_old = (Utc::now() - Duration::hours(TOKEN_LIFETIME_HOURS))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    sqlx::query!("DELETE FROM live_activities WHERE created_at < ?", too_old)
        .execute(&state.db)
        .await?;
    queue_ends(state, None).await?;
    Ok(())
}

/// Queue an end for the activities of one run, or — with no run named — of
/// every run that is over. An activity that already has an end waiting, or
/// one that could not be sent, is left alone.
async fn queue_ends(state: &AppState, run_id: Option<&str>) -> Result<usize> {
    let rows = sqlx::query!(
        r#"SELECT a.device_id as "device_id!", a.run_id as "run_id!", d.user_id as "user_id!"
           FROM live_activities a
           JOIN devices d ON d.id = a.device_id
           LEFT JOIN conversation_runs r ON r.id = a.run_id
           WHERE (a.run_id = ?1
                  OR (?1 IS NULL
                      AND (r.id IS NULL
                           OR r.status NOT IN ('queued', 'running', 'waiting_for_approval', 'cancelling'))))
             -- What the Selu shows of its own accord ends by its own rules.
             AND NOT EXISTS (SELECT 1 FROM selu_activities s WHERE s.id = a.run_id)
             AND NOT EXISTS (
                 SELECT 1 FROM notification_outbox o
                 WHERE o.device_id = a.device_id AND o.collapse_id = a.run_id
                   AND o.channel = 'apns_live_activity'
                   AND o.status IN ('queued', 'failed') AND o.created_at >= a.created_at)"#,
        run_id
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
    Ok(rows.len())
}

/// What starts an activity on a phone, through the token the phone gave for
/// that. Field names are the ones the app's `AgentTaskAttributes` reads;
/// times are seconds since 1970.
///
/// `threadTitle` is what the activity is headed with. The conversation's
/// own name stays on the server, so it is the Selu's name; left empty, the
/// app would fill in a placeholder.
pub fn start_payload(
    selu_name: &str,
    language: &str,
    pipe_id: &str,
    thread_id: &str,
    run_id: &str,
    now: i64,
) -> Value {
    json!({
        "aps": {
            "timestamp": now,
            "event": "start",
            "content-state": {
                "status": "Running", "lastTool": null,
                "startedAt": now as f64, "completedAt": null,
            },
            // Should the end never arrive, it does not go on saying "working".
            "stale-date": now + STALE_AFTER_SECONDS,
            "attributes-type": "AgentTaskAttributes",
            "attributes": {
                "threadId": thread_id, "pipeId": pipe_id, "threadTitle": selu_name,
                "runId": run_id,
            },
            "alert": { "title": selu_name, "body": working_line(language) },
        }
    })
}

/// What ends an activity, through that activity's own token. `began` is
/// when the run started, so "Done" says how long it took; the activity
/// leaves the Lock Screen a little later by itself.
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

fn working_line(language: &str) -> &'static str {
    if language.starts_with("de") {
        "Ich bin dran"
    } else {
        "Working on it"
    }
}

fn done_line(language: &str) -> &'static str {
    if language.starts_with("de") {
        "Fertig"
    } else {
        "Done"
    }
}

pub(crate) async fn send(state: &AppState, queued: &Queued) -> Attempt {
    let Some(details) = queued.details(state) else {
        return Attempt::GiveUp("outbox.unreadable_payload");
    };
    let text = |key: &str| details[key].as_str().unwrap_or_default().to_string();
    let (run_id, starting) = (text("run_id"), details["event"] == "start");
    match state.push_relay.protocol() {
        Protocol::V1 => send_legacy(state, queued, &details, starting).await,
        Protocol::V2 if starting => {
            let Some(device_id) = &queued.device_id else {
                return Attempt::GiveUp("outbox.incomplete");
            };
            match run_is_over(state, &run_id).await {
                Ok(false) => {}
                Ok(true) => return Attempt::GiveUp("run.over"),
                Err(_) => return Attempt::Retry("outbox.storage"),
            }
            let starter = match devices::activity_starter(&state.db, device_id).await {
                Ok(Some(starter)) => starter,
                Ok(None) => return Attempt::GiveUp("device.cannot_show_this"),
                Err(_) => return Attempt::Retry("outbox.storage"),
            };
            let selu_name = crate::persona::load_or_default(&state.db, &queued.user_id)
                .await
                .name;
            let language = crate::i18n::user_language(&state.db, &queued.user_id).await;
            let payload = start_payload(
                &selu_name,
                &language,
                &text("pipe_id"),
                &text("thread_id"),
                &run_id,
                Utc::now().timestamp(),
            );
            match signed(state, &starter.la_start_token, starter.environment, payload).await {
                RelayOutcome::Delivered => Attempt::Sent,
                RelayOutcome::Unregistered => {
                    match devices::forget_la_start_token(
                        &state.db,
                        device_id,
                        &starter.la_start_token,
                    )
                    .await
                    {
                        Ok(()) => Attempt::GiveUp("device.unregistered"),
                        Err(_) => Attempt::Retry("outbox.storage"),
                    }
                }
                RelayOutcome::Refused(code) => Attempt::GiveUp(code),
                RelayOutcome::Failed(code) => Attempt::Retry(code),
            }
        }
        Protocol::V2 => {
            let Some(device_id) = &queued.device_id else {
                return Attempt::GiveUp("outbox.incomplete");
            };
            let (token, environment) =
                match devices::activity_token(&state.db, device_id, &run_id).await {
                    Ok(Some(found)) => found,
                    Ok(None) => return Attempt::GiveUp("activity.gone"),
                    Err(_) => return Attempt::Retry("outbox.storage"),
                };
            let now = Utc::now().timestamp();
            let began = run_began(state, &run_id).await.unwrap_or(now);
            let outcome = signed(state, &token, environment, end_payload(began, now)).await;
            let attempt = match outcome {
                RelayOutcome::Delivered => Attempt::Sent,
                RelayOutcome::Unregistered => Attempt::GiveUp("device.unregistered"),
                RelayOutcome::Refused(code) => Attempt::GiveUp(code),
                RelayOutcome::Failed(code) => return Attempt::Retry(code),
            };
            // Ended, or the phone ended it itself: the token is of no
            // further use either way.
            match devices::forget_activity(&state.db, device_id, &run_id).await {
                Ok(()) => attempt,
                Err(_) => Attempt::Retry("outbox.storage"),
            }
        }
    }
}

async fn signed(
    state: &AppState,
    token: &str,
    environment: String,
    payload: Value,
) -> RelayOutcome {
    state
        .push_relay
        .send(&Push::V2(SignedPush {
            device_token: token.to_string(),
            environment,
            push_type: PushType::LiveActivity,
            category: None,
            interruption: None,
            collapse_id: None,
            urgent: false,
            payload,
        }))
        .await
}

async fn send_legacy(
    state: &AppState,
    queued: &Queued,
    details: &Value,
    starting: bool,
) -> Attempt {
    let text = |key: &str| details[key].as_str().unwrap_or_default().to_string();
    let Ok(instance_id) = crate::persistence::db::get_instance_id(&state.db).await else {
        return Attempt::Retry("outbox.storage");
    };
    let push = if starting {
        let Some(device_id) = &queued.device_id else {
            return Attempt::GiveUp("outbox.incomplete");
        };
        let target = match devices::push_targets(&state.db, &queued.user_id).await {
            Ok(targets) => targets.into_iter().find(|t| &t.device_id == device_id),
            Err(_) => return Attempt::Retry("outbox.storage"),
        };
        let Some(target) = target else {
            return Attempt::GiveUp("device.cannot_be_notified");
        };
        Legacy::ActivityStart {
            instance_id,
            device_token: target.push_token,
            pipe_id: text("pipe_id"),
            thread_id: text("thread_id"),
            run_id: text("run_id"),
            title: text("title"),
        }
    } else {
        let language = crate::i18n::user_language(&state.db, &queued.user_id).await;
        Legacy::ActivityEnd {
            instance_id,
            pipe_id: text("pipe_id"),
            thread_id: text("thread_id"),
            run_id: text("run_id"),
            body: done_line(&language).to_string(),
        }
    };
    match state.push_relay.send(&Push::V1(push)).await {
        RelayOutcome::Delivered => Attempt::Sent,
        RelayOutcome::Unregistered => Attempt::GiveUp("device.unregistered"),
        RelayOutcome::Refused(code) => Attempt::GiveUp(code),
        RelayOutcome::Failed(code) => Attempt::Retry(code),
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

async fn run_is_over(state: &AppState, run_id: &str) -> Result<bool> {
    let status = sqlx::query_scalar!("SELECT status FROM conversation_runs WHERE id = ?", run_id)
        .fetch_optional(&state.db)
        .await?;
    Ok(!matches!(
        status.as_deref(),
        Some("queued" | "running" | "waiting_for_approval" | "cancelling")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{DeviceUpdate, LiveActivityToken};
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::notifications::outbox::{drain, main_thread};
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::test_support::{TestApp, test_app};

    #[tokio::test]
    async fn a_run_is_shown_and_ended_through_the_relay_and_only_when_phones_may_be_notified() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token-1").await;
        let instance_id = crate::persistence::db::get_instance_id(&app.state.db)
            .await
            .unwrap();

        run_started(
            &app.state,
            &app.user_id,
            "pipe-1",
            "thread-1",
            "run-1",
            "Plan the trip",
        )
        .await;
        drain(&app.state).await;
        run_finished(&app.state, &app.user_id, "pipe-1", "thread-1", "run-1").await;
        drain(&app.state).await;
        assert_eq!(
            *relay.all.lock().await,
            vec![
                Push::V1(Legacy::ActivityStart {
                    instance_id: instance_id.clone(),
                    device_token: "push-token-1".into(),
                    pipe_id: "pipe-1".into(),
                    thread_id: "thread-1".into(),
                    run_id: "run-1".into(),
                    title: "Plan the trip".into(),
                }),
                Push::V1(Legacy::ActivityEnd {
                    instance_id,
                    pipe_id: "pipe-1".into(),
                    thread_id: "thread-1".into(),
                    run_id: "run-1".into(),
                    body: "Done".into(),
                }),
            ]
        );

        crate::notifications::settings::set_push_enabled(&app.state.db, false)
            .await
            .unwrap();
        run_started(
            &app.state,
            &app.user_id,
            "pipe-1",
            "thread-1",
            "run-2",
            "Again",
        )
        .await;
        run_finished(&app.state, &app.user_id, "pipe-1", "thread-1", "run-2").await;
        drain(&app.state).await;
        assert_eq!(relay.all.lock().await.len(), 2);
    }

    /// A run as the journal has it, so the server can tell whether it is over.
    async fn run(app: &TestApp, run_id: &str, status: &str) -> (String, String) {
        let (pipe_id, thread_id) = main_thread(&app.state.db, &app.user_id).await.unwrap();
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
        (pipe_id, thread_id)
    }

    async fn phone_says(app: &TestApp, device_id: &str, update: DeviceUpdate) {
        devices::update(&app.state.db, &app.user_id, device_id, update)
            .await
            .unwrap()
            .expect("the device is the user's");
    }

    #[tokio::test]
    async fn with_the_signed_relay_the_phones_own_tokens_start_and_end_what_it_shows() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        phone_says(
            &app,
            &device_id,
            DeviceUpdate {
                la_start_token: Some("start-token-1".into()),
                ..Default::default()
            },
        )
        .await;

        let (pipe_id, thread_id) = run(&app, "run-1", "running").await;
        run_started(
            &app.state,
            &app.user_id,
            &pipe_id,
            &thread_id,
            "run-1",
            "Plan the trip to Lisbon",
        )
        .await;
        drain(&app.state).await;

        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1);
        let (raw, body) = (&accepted[0].raw, &accepted[0].body);
        let selu_name = crate::persona::load_or_default(&app.state.db, &app.user_id)
            .await
            .name;
        assert_eq!(body["device_token"], "start-token-1");
        assert_eq!(body["push_type"], "liveactivity");
        assert_eq!(body["priority"], 10);
        let aps = &body["payload"]["aps"];
        assert_eq!(aps["event"], "start");
        assert_eq!(aps["attributes-type"], "AgentTaskAttributes");
        assert_eq!(
            aps["attributes"],
            json!({ "threadId": thread_id, "pipeId": pipe_id, "threadTitle": selu_name, "runId": "run-1" })
        );
        // Headed with the Selu's name, never with a placeholder.
        assert!(!selu_name.is_empty());
        // Should its end never arrive, it stops saying "working" by itself.
        assert_eq!(
            aps["stale-date"].as_i64().unwrap() - aps["timestamp"].as_i64().unwrap(),
            STALE_AFTER_SECONDS
        );
        assert_eq!(aps["content-state"]["status"], "Running");
        assert_eq!(aps["alert"]["body"], "Working on it");
        // Nothing the user wrote leaves the server.
        assert!(!raw.contains("Lisbon") && !raw.contains("trip"), "{raw}");

        // The phone shows it and says which token ends it. The run is still
        // under way, so nothing more is sent.
        let shows = |token: &str| DeviceUpdate {
            live_activity: Some(LiveActivityToken {
                run_id: "run-1".into(),
                token: Some(token.into()),
            }),
            ..Default::default()
        };
        phone_says(&app, &device_id, shows("activity-token-1")).await;
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);

        run(&app, "run-1", "completed").await;
        run_finished(&app.state, &app.user_id, &pipe_id, &thread_id, "run-1").await;
        drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 2);
        assert_eq!(accepted[1].body["device_token"], "activity-token-1");
        assert_eq!(accepted[1].body["push_type"], "liveactivity");
        assert_eq!(accepted[1].body["payload"]["aps"]["event"], "end");
        assert_eq!(accepted[1].body["priority"], 10);
        let end = &accepted[1].body["payload"]["aps"];
        assert_eq!(end["content-state"]["status"], "Completed");
        // "Done" says how long it took and leaves the Lock Screen by itself.
        assert!(
            end["content-state"]["startedAt"].as_f64().unwrap()
                <= end["content-state"]["completedAt"].as_f64().unwrap()
        );
        assert_eq!(
            end["dismissal-date"].as_i64().unwrap() - end["timestamp"].as_i64().unwrap(),
            LEAVES_AFTER_SECONDS
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_activities")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "a token that ended its activity is forgotten");

        // A phone that only now says what it shows for a run that is over
        // is told to end it at the next pass.
        phone_says(&app, &device_id, shows("activity-token-2")).await;
        drain(&app.state).await;
        drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 3, "ended once, not at every pass");
        assert_eq!(accepted[2].body["device_token"], "activity-token-2");
        assert_eq!(accepted[2].body["payload"]["aps"]["event"], "end");
    }

    /// The phone hands the token of what it still shows over again every
    /// time the app comes to the front. An end that could not be sent then
    /// gets another try instead of leaving the activity on the Lock Screen.
    #[tokio::test]
    async fn an_end_that_failed_is_tried_again_when_the_phone_says_it_still_shows_the_activity() {
        let mut app = test_app().await;
        let relay = RecordingRelay::speaking(Protocol::V2, 0);
        app.state.push_relay = relay.clone();
        let device_id = pair_phone(&app, "push-token-1").await;
        let (pipe_id, thread_id) = run(&app, "run-1", "completed").await;
        let shows = || DeviceUpdate {
            live_activity: Some(LiveActivityToken {
                run_id: "run-1".into(),
                token: Some("activity-token-1".into()),
            }),
            ..Default::default()
        };
        phone_says(&app, &device_id, shows()).await;

        // The end was tried as often as anything is and given up.
        {
            let _busy = app.state.outbox_lock.lock().await;
            run_finished(&app.state, &app.user_id, &pipe_id, &thread_id, "run-1").await;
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
        phone_says(&app, &device_id, shows()).await;
        drain(&app.state).await;
        let all = relay.all.lock().await.clone();
        assert_eq!(all.len(), 1);
        let Push::V2(end) = &all[0] else {
            panic!("a signed push");
        };
        assert_eq!(end.device_token, "activity-token-1");
        assert_eq!(end.payload["aps"]["event"], "end");
    }

    #[tokio::test]
    async fn a_start_that_never_left_is_not_sent_after_the_run_and_a_dead_token_is_forgotten() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        // The fake relay answers "gone" for this token, as the push service
        // does for one it no longer knows.
        phone_says(
            &app,
            &device_id,
            DeviceUpdate {
                la_start_token: Some("dead".into()),
                ..Default::default()
            },
        )
        .await;

        let (pipe_id, thread_id) = run(&app, "run-1", "running").await;
        run_started(
            &app.state,
            &app.user_id,
            &pipe_id,
            &thread_id,
            "run-1",
            "Hi",
        )
        .await;
        drain(&app.state).await;
        let device = devices::get(&app.state.db, &app.user_id, &device_id)
            .await
            .unwrap()
            .unwrap();
        assert!(!device.has_la_start_token);
        assert!(device.has_push_token, "only the token that died is cleared");

        // Without a token to start with there is nothing to queue.
        run(&app, "run-2", "running").await;
        run_started(
            &app.state,
            &app.user_id,
            &pipe_id,
            &thread_id,
            "run-2",
            "Hi",
        )
        .await;
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM notification_outbox WHERE status = 'queued'")
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(queued, 0);

        // A start that is still waiting when the run ends is dropped.
        phone_says(
            &app,
            &device_id,
            DeviceUpdate {
                la_start_token: Some("start-token-2".into()),
                ..Default::default()
            },
        )
        .await;
        run(&app, "run-3", "running").await;
        {
            let _busy = app.state.outbox_lock.lock().await;
            run_started(
                &app.state,
                &app.user_id,
                &pipe_id,
                &thread_id,
                "run-3",
                "Hi",
            )
            .await;
            run(&app, "run-3", "completed").await;
            run_finished(&app.state, &app.user_id, &pipe_id, &thread_id, "run-3").await;
        }
        drain(&app.state).await;
        assert!(fake.accepted.lock().await.is_empty());
        let dropped: Option<String> = sqlx::query_scalar(
            "SELECT last_error FROM notification_outbox WHERE collapse_id = 'run-3'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert_eq!(dropped.as_deref(), Some("run.over"));
    }
}
