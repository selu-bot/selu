//! The phone's widgets are told to read again when what is in front of the
//! user changed.
//!
//! A hint with nothing in it: the widget asks the server for the cards
//! itself (`GET /api/v1/home?compact=true`). The phone's system only lets a
//! few of these through per day, so they are gathered: one at once, and one
//! more after a short while when more changed in between.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::devices::registry as devices;
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::state::AppState;

/// Changes within this long after a hint are gathered into one more.
const GATHER: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct Pending {
    sent_at: Instant,
    /// Something changed since, and a hint for it is already planned.
    again: bool,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static PENDING: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// What to do about a change at `now`, given what was done before.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    SendNow,
    SendAfter(Duration),
    /// A hint that will cover this change is already planned.
    Nothing,
}

fn step(entry: Option<Pending>, now: Instant) -> Step {
    match entry {
        Some(entry) if now.duration_since(entry.sent_at) < GATHER => {
            if entry.again {
                Step::Nothing
            } else {
                Step::SendAfter(GATHER - now.duration_since(entry.sent_at))
            }
        }
        _ => Step::SendNow,
    }
}

pub fn payload() -> Value {
    json!({ "aps": { "content-changed": true } })
}

/// What is in front of the user changed. Never waits and never fails: a
/// widget that was not told shows the change at its next ordinary refresh.
pub fn content_changed(state: &AppState, user_id: &str) {
    if state.push_relay.protocol() != Protocol::V2 {
        return;
    }
    let now = Instant::now();
    let wait = {
        let Ok(mut map) = pending().lock() else {
            return;
        };
        // A key per database, so that two instances in one process (tests)
        // do not gather each other's hints.
        let key = format!("{:p}:{user_id}", std::sync::Arc::as_ptr(&state.config));
        match step(map.get(&key).copied(), now) {
            Step::Nothing => return,
            Step::SendNow => {
                map.insert(
                    key,
                    Pending {
                        sent_at: now,
                        again: false,
                    },
                );
                Duration::ZERO
            }
            Step::SendAfter(wait) => {
                if let Some(entry) = map.get_mut(&key) {
                    entry.again = true;
                }
                let key = key.clone();
                let (state, user_id) = (state.clone(), user_id.to_string());
                tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    if let Ok(mut map) = pending().lock() {
                        map.insert(
                            key,
                            Pending {
                                sent_at: Instant::now(),
                                again: false,
                            },
                        );
                    }
                    send(&state, &user_id).await;
                });
                return;
            }
        }
    };
    debug_assert!(wait.is_zero());
    let (state, user_id) = (state.clone(), user_id.to_string());
    tokio::spawn(async move { send(&state, &user_id).await });
}

/// Tell every phone of the user that has widgets. Returns how many were told.
pub(crate) async fn send(state: &AppState, user_id: &str) -> usize {
    if !crate::notifications::settings::push_enabled(&state.db).await {
        return 0;
    }
    let Ok(targets) = devices::widget_targets(&state.db, user_id).await else {
        return 0;
    };
    let mut told = 0;
    for (device_id, token, environment) in targets {
        let push = Push::V2(SignedPush {
            device_token: token.clone(),
            environment,
            push_type: PushType::Widgets,
            category: None,
            interruption: None,
            collapse_id: None,
            urgent: false,
            payload: payload(),
        });
        match state.push_relay.send(&push).await {
            RelayOutcome::Delivered => told += 1,
            RelayOutcome::Unregistered => {
                let _ = devices::forget_widget_push_token(&state.db, &device_id, &token).await;
            }
            // Not worth another try: the next change sends a new one.
            RelayOutcome::Refused(code) | RelayOutcome::Failed(code) => {
                tracing::debug!(code, "The widgets could not be told to refresh");
            }
        }
    }
    told
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::proactive::test_support::test_app;

    #[test]
    fn changes_close_together_are_gathered_into_one_more_hint() {
        let start = Instant::now();
        assert_eq!(step(None, start), Step::SendNow);
        let sent = Pending {
            sent_at: start,
            again: false,
        };
        assert_eq!(
            step(Some(sent), start + Duration::from_secs(10)),
            Step::SendAfter(Duration::from_secs(50))
        );
        let planned = Pending {
            sent_at: start,
            again: true,
        };
        assert_eq!(
            step(Some(planned), start + Duration::from_secs(20)),
            Step::Nothing
        );
        assert_eq!(
            step(Some(planned), start + Duration::from_secs(61)),
            Step::SendNow
        );
    }

    #[tokio::test]
    async fn a_phone_with_widgets_is_told_with_nothing_in_the_hint_and_a_dead_token_is_forgotten() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;

        // No widget token: nobody to tell.
        assert_eq!(send(&app.state, &app.user_id).await, 0);

        let update = devices::DeviceUpdate {
            widget_push_token: Some("widget-token-1".into()),
            ..Default::default()
        };
        let device = devices::update(&app.state.db, &app.user_id, &device_id, update)
            .await
            .unwrap()
            .unwrap();
        assert!(device.has_widget_push_token);
        assert_eq!(send(&app.state, &app.user_id).await, 1);
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].body["device_token"], "widget-token-1");
        assert_eq!(accepted[0].body["push_type"], "widgets");
        assert_eq!(accepted[0].body["priority"], 5);
        assert_eq!(
            accepted[0].body["payload"],
            json!({ "aps": { "content-changed": true } })
        );

        // An empty text forgets the token; other updates leave it alone.
        let unrelated = devices::DeviceUpdate {
            name: Some("My phone".into()),
            ..Default::default()
        };
        let device = devices::update(&app.state.db, &app.user_id, &device_id, unrelated)
            .await
            .unwrap()
            .unwrap();
        assert!(device.has_widget_push_token);
        let forget = devices::DeviceUpdate {
            widget_push_token: Some(String::new()),
            ..Default::default()
        };
        let device = devices::update(&app.state.db, &app.user_id, &device_id, forget)
            .await
            .unwrap()
            .unwrap();
        assert!(!device.has_widget_push_token);
        assert_eq!(send(&app.state, &app.user_id).await, 0);
    }
}
