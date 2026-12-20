//! The number on the app's icon follows what waits under "For you" — also
//! when it gets smaller.
//!
//! A notification carries the number (sealed, `payload.rs`), but one is only
//! sent when there is something new to say. When a card runs out, or is
//! answered or put away in the browser, nothing new is said: the phone kept
//! the old number until the app was opened. So every time the number is not
//! the one a phone was last told, the phone is told — with a push that is
//! nothing but the number. It shows nothing, makes no sound and needs
//! neither the app nor its extension to run.
//!
//! The notification of a card that stopped waiting is another matter: only
//! the app can take it down. The phone is asked to with a push of its own
//! (`withdraw.rs`), sent from here, at the same moments.
//!
//! The number is `cards::count_waiting`, the same one the sealed part of a
//! notification carries and the app counts when it is open.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::devices::registry as devices;
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::state::AppState;

/// What changes together (a card closes, its question is answered) is told
/// once, with the number it ends at.
const SETTLE: Duration = Duration::from_secs(2);

/// One number replaces the one before it for a phone that is switched off.
const COLLAPSE_ID: &str = "badge";

#[derive(Default)]
struct Memory {
    /// Users for whom telling is already planned.
    planned: HashSet<String>,
    /// The number each phone was last told, by its token.
    told: HashMap<String, i64>,
    /// When each phone was last woken to take notifications down
    /// (`withdraw.rs`), by its token: only so many an hour.
    woken: HashMap<String, Vec<DateTime<Utc>>>,
    /// How often a change was reported (`changed`), by user.
    #[cfg(test)]
    asked: HashMap<String, usize>,
}

/// What one Selu remembers about the numbers it told. It belongs to the
/// running instance (`AppState::badge`), so that two instances in one
/// process (tests) never share it.
#[derive(Clone, Default)]
pub struct Remembered(Arc<Mutex<Memory>>);

impl Remembered {
    /// Whether this phone may be woken once more within the hour.
    pub(crate) fn may_wake(&self, phone: &str, now: DateTime<Utc>, limit: usize) -> bool {
        let Ok(mut memory) = self.0.lock() else {
            return false;
        };
        let Some(woken) = memory.woken.get_mut(phone) else {
            return limit > 0;
        };
        // A clock that went back (a replay) forgets nothing it should keep.
        woken.retain(|at| (now - *at).abs() < chrono::Duration::hours(1));
        woken.len() < limit
    }

    pub(crate) fn woke(&self, phone: &str, now: DateTime<Utc>) {
        if let Ok(mut memory) = self.0.lock() {
            memory.woken.entry(phone.to_string()).or_default().push(now);
        }
    }

    /// How often `changed` was called for this user. The tests tell for
    /// themselves; this is how they see that a path asked for it.
    #[cfg(test)]
    pub(crate) fn asked(&self, user_id: &str) -> usize {
        let memory = self.0.lock().unwrap();
        memory.asked.get(user_id).copied().unwrap_or(0)
    }
}

/// The push: nothing but the number.
pub fn payload(waiting: i64) -> Value {
    json!({ "aps": { "badge": waiting.max(0) } })
}

/// Something came to or left what waits for this user. Never waits and
/// never fails: a phone that was not told is told by the next round
/// (`tell_everyone`), and counts for itself when the app is opened.
pub fn changed(state: &AppState, user_id: &str) {
    #[cfg(test)]
    if let Ok(mut memory) = state.badge.0.lock() {
        *memory.asked.entry(user_id.to_string()).or_default() += 1;
    }
    // The tests tell when they mean to (`tell`), so that a push that comes
    // a moment later is not found among the ones they look at.
    if cfg!(test) || state.push_relay.protocol() != Protocol::V2 {
        return;
    }
    let planned = user_id.to_string();
    {
        let Ok(mut memory) = state.badge.0.lock() else {
            return;
        };
        if !memory.planned.insert(planned.clone()) {
            return;
        }
    }
    let (state, user_id) = (state.clone(), user_id.to_string());
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE).await;
        if let Ok(mut memory) = state.badge.0.lock() {
            memory.planned.remove(&planned);
        }
        tell(&state, &user_id).await;
        crate::notifications::withdraw::tell(&state, &user_id).await;
    });
}

/// Tell every phone of the user whose number is no longer true. Returns how
/// many were told.
pub(crate) async fn tell(state: &AppState, user_id: &str) -> usize {
    if state.push_relay.protocol() != Protocol::V2
        || !crate::notifications::settings::push_enabled(&state.db).await
    {
        return 0;
    }
    let Ok(targets) = devices::push_targets(&state.db, user_id).await else {
        return 0;
    };
    if targets.is_empty() {
        return 0;
    }
    let Ok(waiting) =
        crate::proactive::cards::count_waiting(&state.db, user_id, state.proactive.now()).await
    else {
        return 0;
    };
    let mut told = 0;
    for target in targets {
        let phone = target.push_token.clone();
        let known = state
            .badge
            .0
            .lock()
            .ok()
            .and_then(|memory| memory.told.get(&phone).copied());
        if known == Some(waiting) {
            continue;
        }
        let push = Push::V2(SignedPush {
            device_token: target.push_token.clone(),
            environment: target.environment,
            push_type: PushType::Alert,
            category: None,
            interruption: None,
            collapse_id: Some(COLLAPSE_ID.to_string()),
            urgent: false,
            payload: payload(waiting),
        });
        match state.push_relay.send(&push).await {
            RelayOutcome::Delivered => {
                if let Ok(mut memory) = state.badge.0.lock() {
                    memory.told.insert(phone, waiting);
                }
                told += 1;
            }
            RelayOutcome::Unregistered => {
                let _ =
                    devices::forget_push_token(&state.db, &target.device_id, &target.push_token)
                        .await;
            }
            // Not worth a queue: the next round tells it.
            RelayOutcome::Refused(code) | RelayOutcome::Failed(code) => {
                tracing::debug!(code, "A phone could not be told the number on its icon");
            }
        }
    }
    told
}

/// The round that catches what no event said: a card whose time passed
/// before the sweep closed it, a number that could not be sent, a server
/// that was started again and no longer knows what it told.
pub async fn tell_everyone(state: &AppState) {
    let Ok(users) = devices::users_with_a_phone_to_notify(&state.db).await else {
        return;
    };
    for user_id in users {
        tell(state, &user_id).await;
        crate::notifications::withdraw::tell(state, &user_id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::permissions::approvals::{self, Mode, NewApproval};
    use crate::proactive::cards::{self, UserState};
    use crate::proactive::test_support::{TestApp, test_app};

    async fn card(app: &TestApp, title: &str) -> cards::Card {
        cards::insert(
            &app.state.db,
            &app.user_id,
            &crate::notifications::outbox::tests::proposal(title, 50),
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap()
    }

    async fn last_number(fake: &crate::notifications::relay::tests::FakeRelayV2) -> Value {
        let accepted = fake.accepted.lock().await;
        accepted.last().expect("a push").body["payload"].clone()
    }

    #[tokio::test]
    async fn the_phone_is_told_the_number_when_it_changes_and_only_then() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;

        // Nothing waits: the phone hears it once — a number left over from
        // before goes — and not again.
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 0 } }));
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        let first = card(&app, "Two things at 10:30").await;
        let second = card(&app, "The parcel is at the door").await;
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 2 } }));

        // The push is nothing but the number: no text, no sound, nothing
        // that wakes the app or its extension.
        let accepted = fake.accepted.lock().await.clone();
        let push = &accepted.last().unwrap().body;
        assert_eq!(push["device_token"], "push-token-1");
        assert_eq!(push["push_type"], "alert");
        assert_eq!(push["collapse_id"], "badge");
        assert_eq!(push["payload"]["aps"].as_object().unwrap().len(), 1);
        assert!(push["payload"].get("enc").is_none());
        drop(accepted);

        // Put away somewhere else — in the browser: the number goes down
        // without anything new to announce.
        cards::set_state(&app.state.db, &app.user_id, &first.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 1 } }));

        // Looked at is not dealt with: it still waits, and nothing is sent.
        cards::set_state(&app.state.db, &app.user_id, &second.id, UserState::Seen)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // The last one goes: the number goes with it.
        cards::set_state(
            &app.state.db,
            &app.user_id,
            &second.id,
            UserState::Dismissed,
        )
        .await
        .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 0 } }));
    }

    #[tokio::test]
    async fn a_card_that_ran_out_and_a_question_answered_elsewhere_take_their_number_along() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let now = app.state.proactive.now();

        let leaving = card(&app, "Leave at 7:40").await;
        let soon = crate::services::timestamps::to_rfc3339_utc(now + chrono::Duration::minutes(5));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(&soon)
            .bind(&leaving.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let args = json!({});
        let question = approvals::create(
            &app.state.db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: None,
                pipe_id: None,
                mode: Mode::Chat,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "May I send it?",
                risk: "external",
            },
            Utc::now(),
        )
        .await
        .unwrap();
        tell_everyone(&app.state).await;
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 2 } }));

        // Answered in the browser.
        approvals::settle(
            &app.state.db,
            &app.user_id,
            &question.id,
            true,
            "web",
            Utc::now(),
        )
        .await
        .unwrap()
        .expect("settled");
        tell_everyone(&app.state).await;
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 1 } }));

        // The card's time passes. Nobody closed it yet, and nothing was
        // said about it: the round tells the phone all the same.
        app.state
            .proactive
            .fix_now(now + chrono::Duration::minutes(6));
        tell_everyone(&app.state).await;
        assert_eq!(last_number(&fake).await, json!({ "aps": { "badge": 0 } }));
        assert_eq!(fake.accepted.lock().await.len(), 3);
    }

    #[tokio::test]
    async fn nobody_is_told_without_a_phone_that_takes_notifications() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;

        // No phone.
        card(&app, "Two things at 10:30").await;
        tell_everyone(&app.state).await;
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // A phone that does not allow notifications cannot show a number.
        pair_phone(&app, "push-token-1").await;
        sqlx::query("UPDATE devices SET capabilities_json = '{\"notifications\":\"denied\"}'")
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // Notifications switched off for this Selu.
        sqlx::query("UPDATE devices SET capabilities_json = '{\"notifications\":\"allowed\"}'")
            .execute(&app.state.db)
            .await
            .unwrap();
        crate::notifications::settings::set_push_enabled(&app.state.db, false)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        assert!(fake.accepted.lock().await.is_empty());
    }
}
