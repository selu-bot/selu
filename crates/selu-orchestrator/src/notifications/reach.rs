//! Reaching a phone that is not listening, for the command queue.
//!
//! The two rungs of the ladder in `devices::commands` that need the push
//! side: a silent hint to sync, and a notification that carries the command
//! so a tap can do it. Both go through the outbox like every other push, so
//! they are sent by the one sender, sealed for the one phone, and never sent
//! twice.

use async_trait::async_trait;
use tracing::warn;

use crate::devices::reach::{CommandOffer, PhoneReach};
use crate::devices::registry as devices;
use crate::notifications::outbox;
use crate::notifications::sync_hint::{self, Hint};
use crate::state::AppState;

/// The push side of the command queue.
pub struct ThroughOutbox;

#[async_trait]
impl PhoneReach for ThroughOutbox {
    /// A phone is only sent a few hints an hour (`sync_hint::request`); one
    /// that had its share is not sent another for a command either.
    async fn hint(&self, state: &AppState, user_id: &str, device_id: Option<&str>) -> bool {
        let phones = match device_id {
            Some(device_id) => vec![device_id.to_string()],
            None => match devices::wakeable(&state.db, user_id).await {
                Ok(phones) => phones,
                Err(error) => {
                    warn!("Could not read which phones to wake: {error:#}");
                    return false;
                }
            },
        };
        let mut hinted = false;
        for device_id in phones {
            match sync_hint::request(state, user_id, &device_id).await {
                Ok(Hint::Queued) => hinted = true,
                Ok(Hint::TooSoon | Hint::NotPossible) => {}
                Err(error) => warn!(device_id, "Could not queue a hint to sync: {error:#}"),
            }
        }
        hinted
    }

    async fn offer(&self, state: &AppState, offer: &CommandOffer) -> bool {
        match outbox::enqueue_offer(state, offer).await {
            Ok(written) => written > 0,
            Err(error) => {
                warn!("Could not queue the offer of a command: {error:#}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::commands::{self, Delivery, NewCommand};
    use crate::notifications::outbox::drain;
    use crate::notifications::outbox::tests::{TEST_PAYLOAD_KEY, pair_phone, with_relay_v2};
    use crate::notifications::relay::tests::{Accepted, RecordingRelay};
    use crate::proactive::test_support::{TestApp, test_app};
    use serde_json::{Value, json};

    /// A server that speaks to the signed relay, whose user has a phone that
    /// allows notifications and offers the made-up connector `notes`.
    async fn app_with_phone() -> (
        TestApp,
        String,
        std::sync::Arc<crate::notifications::relay::tests::FakeRelayV2>,
    ) {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        app.state.commands.wait = std::time::Duration::from_millis(100);
        let device_id = pair_phone(&app, "push-token-1").await;
        sqlx::query(
            "UPDATE devices SET capabilities_json = '{\"notifications\":\"allowed\",\"notes\":\"full\"}'",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        (app, device_id, fake)
    }

    fn of_type(accepted: &[Accepted], push_type: &str) -> Vec<Accepted> {
        accepted
            .iter()
            .filter(|request| request.body["push_type"] == push_type)
            .cloned()
            .collect()
    }

    fn opened(payload: &Value) -> Value {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let key: [u8; 32] = STANDARD
            .decode(TEST_PAYLOAD_KEY)
            .unwrap()
            .try_into()
            .unwrap();
        serde_json::from_slice(
            &crate::notifications::crypto::open(&key, payload["enc"].as_str().unwrap()).unwrap(),
        )
        .unwrap()
    }

    async fn outbox(app: &TestApp) -> Vec<(String, Option<String>, String, Option<String>)> {
        sqlx::query_as(
            "SELECT channel, command_id, status, last_error FROM notification_outbox
             ORDER BY created_at, rowid",
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_offered_command_reaches_the_phone_sealed_with_nothing_readable_outside() {
        let (app, _, fake) = app_with_phone().await;
        // In the daytime, whenever this runs.
        crate::proactive::test_support::set_local_hour(&app, 12).await;
        let state = &app.state;
        let args = json!({ "title": "Milk for Saturday" });
        let mut new = NewCommand::new(
            &app.user_id,
            "notes.create",
            &args,
            "Write down: Milk for Saturday",
        );
        new.offer_tap = true;

        // No app is open and none answers: the user is offered a tap.
        let Delivery::Queued { command, offered } = commands::deliver(state, &new).await.unwrap()
        else {
            panic!("nobody answered");
        };
        assert!(offered);
        drain(state).await;

        let accepted = fake.accepted.lock().await.clone();
        let offers = of_type(&accepted, "alert");
        assert_eq!(offers.len(), 1, "the relay took the signed offer");
        let (raw, body) = (&offers[0].raw, &offers[0].body);
        // Nothing of what will be done, in any part of the request.
        for text in [
            "Milk",
            "Saturday",
            "Write down",
            "notes",
            "create",
            "Tap to do",
            "expires_at",
        ] {
            assert!(!raw.contains(text), "{text} in {raw}");
        }
        assert_eq!(body["device_token"], "push-token-1");
        assert_eq!(body["category"], "SELU_DO");
        assert_eq!(body["interruption_level"], "active");
        assert_eq!(body["collapse_id"], command.id.as_str());
        let payload = &body["payload"];
        let group = payload["aps"]["thread-id"].as_str().unwrap().to_string();
        assert!(group.starts_with("t-"), "{group}");
        let mut clear = payload.clone();
        let enc = clear.as_object_mut().unwrap().remove("enc");
        assert!(enc.is_some_and(|enc| enc.is_string()));
        assert_eq!(
            clear,
            json!({
                "aps": {
                    "alert": { "title": "Selu", "body": "Something new for you" },
                    "mutable-content": 1,
                    "category": "SELU_DO",
                    "interruption-level": "active",
                    "thread-id": group,
                    "sound": "default",
                },
                "command_id": command.id,
                "v": 1,
            })
        );

        // The phone, and only the phone, reads what a tap does — and has
        // the command right there, to do it without reaching this server.
        let (_, conversation_id) =
            crate::notifications::outbox::main_thread(&state.db, &app.user_id)
                .await
                .unwrap();
        assert_eq!(
            opened(payload),
            json!({
                "v": 1,
                "command_id": command.id,
                "title": "Tap to do this",
                "body": "Write down: Milk for Saturday",
                "conversation_id": conversation_id,
                "badge": 0,
                "on": { "do_it": { "command": {
                    "id": command.id,
                    "action": "notes.create",
                    "args": { "title": "Milk for Saturday" },
                    "expires_at": command.expires_at,
                    "needs_unlock": false,
                } } },
            })
        );
        assert_eq!(opened(payload)["on"]["do_it"]["command"], command.wire());

        // It is offered once, and its row is the command's own.
        assert!(!commands::offer(state, &command).await.unwrap());
        let rows = outbox(&app).await;
        let offered: Vec<_> = rows
            .iter()
            .filter(|(_, command_id, _, _)| command_id.is_some())
            .collect();
        assert_eq!(offered.len(), 1);
        assert_eq!(
            (
                offered[0].0.as_str(),
                offered[0].1.as_deref(),
                offered[0].2.as_str()
            ),
            ("apns_alert", Some(command.id.as_str()), "sent")
        );
    }

    #[tokio::test]
    async fn an_offer_that_does_not_fit_is_fetched_and_a_done_command_is_not_offered_late() {
        let (app, device_id, fake) = app_with_phone().await;
        let state = &app.state;

        // Too big to carry: the phone syncs and is handed it.
        let args = json!({ "text": "A long note. ".repeat(400) });
        let mut new = NewCommand::new(
            &app.user_id,
            "notes.create",
            &args,
            "Write down a long note",
        );
        new.offer_tap = true;
        new.needs_unlock = true;
        let Delivery::Queued { command, offered } = commands::deliver(state, &new).await.unwrap()
        else {
            panic!("nobody answered");
        };
        assert!(offered);
        drain(state).await;
        let offers = of_type(&fake.accepted.lock().await, "alert");
        assert_eq!(offers.len(), 1);
        let payload = &offers[0].body["payload"];
        assert!(
            serde_json::to_vec(payload).unwrap().len()
                <= crate::notifications::payload::MAX_PAYLOAD_BYTES
        );
        let sealed = opened(payload);
        assert_eq!(sealed["fetch"], true);
        assert_eq!(sealed["on"], json!({}));
        assert_eq!(sealed["command_id"], command.id.as_str());
        assert_eq!(sealed["title"], "Unlock your phone to do this");
        assert_eq!(sealed["body"], "Write down a long note");

        // A command the phone did before its offer left is not offered late.
        let args = json!({ "title": "Eggs" });
        let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Eggs");
        new.offer_tap = true;
        let command = commands::enqueue(&state.db, &new, chrono::Utc::now())
            .await
            .unwrap();
        let _guard = state.outbox_lock.lock().await;
        assert!(commands::offer(state, &command).await.unwrap());
        commands::results_arrived(
            &state.db,
            &state.commands,
            &app.user_id,
            &device_id,
            &[json!({ "command_id": command.id, "state": "done", "result": {} })],
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        drop(_guard);
        drain(state).await;
        assert_eq!(of_type(&fake.accepted.lock().await, "alert").len(), 1);
        let rows = outbox(&app).await;
        let late = rows
            .iter()
            .find(|(_, command_id, _, _)| command_id.as_deref() == Some(command.id.as_str()))
            .unwrap();
        assert_eq!(
            (late.2.as_str(), late.3.as_deref()),
            ("dropped", Some("command.no_longer_open"))
        );
    }

    #[tokio::test]
    async fn only_a_phone_that_can_do_it_and_may_notify_is_offered_and_never_in_the_clear() {
        let (mut app, device_id, fake) = app_with_phone().await;
        let args = json!({ "title": "Milk" });
        let offer = |device_id: Option<String>| CommandOffer {
            user_id: app.user_id.clone(),
            device_id,
            command: json!({ "id": "command-1", "action": "notes.create", "args": args }),
            summary: "Write down: Milk".into(),
            needs_unlock: false,
        };
        // A second phone that does not offer the connector gets nothing.
        let other = pair_phone(&app, "push-token-2").await;
        assert!(ThroughOutbox.offer(&app.state, &offer(None)).await);
        let to: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT device_id FROM notification_outbox WHERE command_id = 'command-1'",
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap();
        assert_eq!(to, vec![Some(device_id.clone())]);
        assert!(!ThroughOutbox.offer(&app.state, &offer(Some(other))).await);

        // A phone that may not show notifications is not offered anything.
        sqlx::query(
            "UPDATE devices SET capabilities_json = '{\"notifications\":\"denied\",\"notes\":\"full\"}'",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        assert!(!ThroughOutbox.offer(&app.state, &offer(None)).await);
        sqlx::query(
            "UPDATE devices SET capabilities_json = '{\"notifications\":\"allowed\",\"notes\":\"full\"}'",
        )
        .execute(&app.state.db)
        .await
        .unwrap();

        // Today's relay would have to be told what the notification says:
        // nothing is offered through it, and the command waits for a sync.
        let legacy = RecordingRelay::failing(0);
        app.state.push_relay = legacy.clone();
        let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
        new.offer_tap = true;
        let Delivery::Queued { command, offered } =
            commands::deliver(&app.state, &new).await.unwrap()
        else {
            panic!("nobody answered");
        };
        assert!(!offered);
        drain(&app.state).await;
        assert!(legacy.all.lock().await.is_empty());
        let offered_at: Option<String> =
            sqlx::query_scalar("SELECT offered_at FROM device_commands WHERE id = ?")
                .bind(&command.id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(offered_at, None, "it may be offered when there is a way");
        // The unknown command of the first offers was never sent either.
        drain(&app.state).await;
        assert!(of_type(&fake.accepted.lock().await, "alert").is_empty());
    }

    #[tokio::test]
    async fn a_command_queued_for_a_phone_that_is_not_listening_sends_a_hint_and_only_a_few() {
        let (app, device_id, fake) = app_with_phone().await;
        let state = &app.state;
        let args = json!({ "title": "Milk" });
        let new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
        let hinted_at = |id: String| {
            let db = state.db.clone();
            async move {
                sqlx::query_scalar::<_, Option<String>>(
                    "SELECT hinted_at FROM device_commands WHERE id = ?",
                )
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };

        // Nobody listens: the phone is asked to come and get it.
        let first = commands::dispatch(state, &new).await.unwrap().unwrap();
        drain(state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1);
        let body = &accepted[0].body;
        assert_eq!(body["device_token"], "push-token-1");
        assert_eq!(body["push_type"], "background");
        assert_eq!(body["collapse_id"], "sync");
        // The hint says nothing: not the command, not what it is about.
        assert_eq!(
            body["payload"],
            json!({ "aps": { "content-available": 1 }, "selu": { "sync": true } })
        );
        assert!(!accepted[0].raw.contains("Milk"));
        assert!(!accepted[0].raw.contains(&first.id));
        assert!(hinted_at(first.id.clone()).await.is_some());
        // The sync that follows hands the command over.
        let handed =
            commands::take_for_device(&state.db, &app.user_id, &device_id, chrono::Utc::now())
                .await
                .unwrap();
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].id, first.id);

        // An app that is open is handed it on the stream: no hint.
        let listening = state.commands.listen(&device_id);
        let second = commands::dispatch(state, &new).await.unwrap().unwrap();
        drain(state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert_eq!(hinted_at(second.id.clone()).await, None);
        drop(listening);

        // A phone gets two hints an hour; the third command just waits.
        let third = commands::dispatch(state, &new).await.unwrap().unwrap();
        let fourth = commands::dispatch(state, &new).await.unwrap().unwrap();
        drain(state).await;
        assert_eq!(fake.accepted.lock().await.len(), 2);
        assert!(hinted_at(third.id.clone()).await.is_some());
        assert_eq!(hinted_at(fourth.id.clone()).await, None);
    }

    /// An offer rings in the daytime and is there without a sound in the
    /// person's quiet hours.
    #[tokio::test]
    async fn an_offer_rings_in_the_daytime_and_not_in_the_quiet_hours() {
        use crate::proactive::test_support::set_local_hour;
        let (app, _, fake) = app_with_phone().await;
        let state = &app.state;
        for (hour, level, sound) in [
            (12, "active", json!("default")),
            (23, "passive", Value::Null),
        ] {
            set_local_hour(&app, hour).await;
            let args = json!({ "title": format!("Milk at {hour}") });
            let mut new = NewCommand::new(&app.user_id, "notes.create", &args, "Write down: Milk");
            new.offer_tap = true;
            let Delivery::Queued { offered, .. } = commands::deliver(state, &new).await.unwrap()
            else {
                panic!("nobody answered");
            };
            assert!(offered);
            drain(state).await;
            let offers = of_type(&fake.accepted.lock().await, "alert");
            let body = &offers.last().expect("an offer").body;
            assert_eq!(body["interruption_level"], level);
            assert_eq!(body["payload"]["aps"]["interruption-level"], level);
            assert_eq!(body["payload"]["aps"]["sound"], sound, "at {hour}");
        }
        assert_eq!(of_type(&fake.accepted.lock().await, "alert").len(), 2);
    }
}
