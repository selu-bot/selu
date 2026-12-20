//! A card that stops waiting takes its notification along — as far as a
//! phone lets it.
//!
//! The Selu cannot call back a notification a phone has shown; only the
//! app can remove its own, and only while it runs. So when a card a phone
//! was notified about stops waiting — put away by the person or by the
//! Selu, used, put off, run out, removed — the phone is sent a silent push
//! that wakes the app in the background and names the cards.
//!
//! It is a push of its own, next to the one that carries the number for
//! the icon (`badge.rs`). The push service's rules (checked 20 Dec 2026,
//! "Pushing background updates to your App" and "Sending notification
//! requests to APNs"): a push that wakes the app is of the type
//! `background`, at priority 5, and its `aps` holds `content-available`
//! and nothing a person would notice — no number. A number belongs to the
//! type `alert`. So the two cannot be one push.
//!
//! A hint, never a promise: the phone's system lets a few of these through
//! per hour, holds only the newest one back for later, and delivers none
//! to an app that was closed by hand until it is opened again. So a phone
//! is sent only a few (`sync_hints_per_hour`, counted apart from the sync
//! hints), each one names everything that is still to be taken down, and
//! the app tidies for itself whenever it runs.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use crate::devices::registry as devices;
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// A newer one replaces an older one for a phone that is switched off.
const COLLAPSE_ID: &str = "cards";

/// How many cards one push names. The rest follow with the next.
const NAMED_AT_ONCE: i64 = 20;

/// A notification older than this is left to the app.
const LOOK_BACK_DAYS: i64 = 30;

/// The push: wake up, and these cards wait for nothing any more. `as_of`
/// is the moment that was true, in seconds since 1970: a card that came
/// back and was told again after it keeps its notification.
pub fn payload(cards: &[String], as_of: DateTime<Utc>) -> Value {
    json!({
        "aps": { "content-available": 1 },
        "selu": { "settled": { "cards": cards, "as_of": as_of.timestamp() } },
    })
}

/// The cards this phone was notified about that no longer wait and whose
/// notification it was not asked to take down yet, newest first. A card
/// that is gone altogether is among them: what was sent about it keeps its
/// id.
async fn to_take_down(
    state: &AppState,
    device_id: &str,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<String>> {
    let since = to_rfc3339_utc(now - Duration::days(LOOK_BACK_DAYS));
    let now = to_rfc3339_utc(now);
    sqlx::query_scalar!(
        r#"SELECT o.card_id as "card_id!" FROM notification_outbox o
           WHERE o.device_id = ? AND o.channel = 'apns_alert' AND o.status = 'sent'
             AND o.card_id IS NOT NULL AND o.taken_down_at IS NULL AND o.sent_at >= ?
             AND NOT EXISTS (
               SELECT 1 FROM cards c
               WHERE c.id = o.card_id
                 AND c.status IN ('pending', 'delivered', 'seen', 'opened')
                 AND (c.expires_at IS NULL OR c.expires_at > ?))
           GROUP BY o.card_id
           ORDER BY MAX(o.sent_at) DESC, o.card_id
           LIMIT ?"#,
        device_id,
        since,
        now,
        NAMED_AT_ONCE
    )
    .fetch_all(&state.db)
    .await
}

/// The phone was asked: these are not asked about again.
async fn asked(state: &AppState, device_id: &str, cards: &[String]) -> sqlx::Result<()> {
    let cards = serde_json::to_string(cards).unwrap_or_else(|_| "[]".into());
    sqlx::query!(
        "UPDATE notification_outbox
         SET taken_down_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE device_id = ? AND taken_down_at IS NULL
           AND card_id IN (SELECT value FROM json_each(?))",
        device_id,
        cards
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Ask every phone of the user to take down the notifications of cards
/// that stopped waiting. Returns how many phones were asked. A phone that
/// was sent as many as it gets in an hour is asked by a later round, with
/// everything that has gathered by then.
pub(crate) async fn tell(state: &AppState, user_id: &str) -> usize {
    let limit = state.config.push.sync_hints_per_hour as usize;
    if limit == 0
        || state.push_relay.protocol() != Protocol::V2
        || !crate::notifications::settings::push_enabled(&state.db).await
    {
        return 0;
    }
    // Only a phone that shows notifications has one to take down.
    let Ok(targets) = devices::push_targets(&state.db, user_id).await else {
        return 0;
    };
    let now = state.proactive.now();
    let mut told = 0;
    for target in targets {
        let cards = match to_take_down(state, &target.device_id, now).await {
            Ok(cards) if !cards.is_empty() => cards,
            Ok(_) => continue,
            Err(error) => {
                tracing::debug!("Could not read which notifications to take down: {error:#}");
                continue;
            }
        };
        if !state.badge.may_wake(&target.push_token, now, limit) {
            continue;
        }
        let push = Push::V2(SignedPush {
            device_token: target.push_token.clone(),
            environment: target.environment,
            push_type: PushType::Background,
            category: None,
            interruption: None,
            collapse_id: Some(COLLAPSE_ID.to_string()),
            urgent: false,
            payload: payload(&cards, now),
        });
        match state.push_relay.send(&push).await {
            RelayOutcome::Delivered => {
                state.badge.woke(&target.push_token, now);
                if let Err(error) = asked(state, &target.device_id, &cards).await {
                    tracing::debug!(
                        "Could not note which notifications were asked about: {error:#}"
                    );
                }
                told += 1;
            }
            RelayOutcome::Unregistered => {
                let _ =
                    devices::forget_push_token(&state.db, &target.device_id, &target.push_token)
                        .await;
            }
            // Not worth a queue: the next round asks again.
            RelayOutcome::Refused(code) | RelayOutcome::Failed(code) => {
                tracing::debug!(
                    code,
                    "A phone could not be asked to take notifications down"
                );
            }
        }
    }
    told
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::notifications::outbox::tests::{pair_phone, proposal, with_relay_v2};
    use crate::notifications::outbox::{announce, drain};
    use crate::notifications::relay::tests::FakeRelayV2;
    use crate::notifications::{badge, relay::tests::RecordingRelay};
    use crate::proactive::cards::{self, Card, UserState};
    use crate::proactive::delivery::Decision;
    use crate::proactive::settling::Because;
    use crate::proactive::test_support::{TestApp, test_app};
    use crate::services::cards as card_service;
    use std::sync::Arc;

    /// A card the person's phones were notified about.
    async fn notified_about(app: &TestApp, title: &str, topic: Option<&str>) -> Card {
        let mut proposal = proposal(title, 80);
        if let Some(topic) = topic {
            proposal.topic_key = topic.to_string();
        }
        let card = cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal,
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap();
        announce(&app.state, &app.user_id, &card, Decision::Notify).await;
        drain(&app.state).await;
        card
    }

    async fn notified(app: &TestApp, title: &str) -> Card {
        notified_about(app, title, None).await
    }

    /// The silent pushes the relay took, as it was handed them.
    pub(crate) async fn silent(fake: &FakeRelayV2) -> Vec<Value> {
        let accepted = fake.accepted.lock().await;
        accepted
            .iter()
            .filter(|request| request.body["push_type"] == "background")
            .map(|request| request.body.clone())
            .collect()
    }

    /// The cards the last silent push named.
    async fn named(fake: &FakeRelayV2) -> Vec<String> {
        let last = silent(fake).await.pop().expect("a silent push");
        last["payload"]["selu"]["settled"]["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_string())
            .collect()
    }

    /// What happened was reported on the one path every change takes
    /// (`badge::changed`), and telling asks the phone about exactly `card`.
    async fn the_phone_is_asked_about(app: &TestApp, fake: &FakeRelayV2, card: &Card, said: usize) {
        assert!(
            app.state.badge.asked(&app.user_id) > said,
            "nothing reported that “{}” stopped waiting",
            card.title
        );
        assert_eq!(tell(&app.state, &app.user_id).await, 1, "{}", card.title);
        assert_eq!(named(fake).await, vec![card.id.clone()], "{}", card.title);
        // Once: the same card is not asked about again.
        assert_eq!(tell(&app.state, &app.user_id).await, 0, "{}", card.title);
    }

    async fn dismiss(app: &TestApp, card: &Card) {
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .unwrap();
    }

    fn many_an_hour(app: &mut TestApp) {
        Arc::make_mut(&mut app.state.config)
            .push
            .sync_hints_per_hour = 100;
    }

    #[tokio::test]
    async fn the_push_wakes_the_app_and_names_the_cards_and_the_number_stays_a_push_of_its_own() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let now = app.state.proactive.now();
        app.state.proactive.fix_now(now);
        let first = notified(&app, "Two things at 10:30").await;
        let second = notified(&app, "The parcel is at the door").await;
        badge::tell(&app.state, &app.user_id).await;

        // Both wait: there is nothing to take down.
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        assert!(silent(&fake).await.is_empty());

        card_service::set_state(&app.state, &app.user_id, &first.id, UserState::Dismissed)
            .await
            .unwrap();
        card_service::set_state(&app.state, &app.user_id, &second.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(badge::tell(&app.state, &app.user_id).await, 1);
        assert_eq!(tell(&app.state, &app.user_id).await, 1);

        let accepted = fake.accepted.lock().await.clone();
        let (number, wake) = (
            &accepted[accepted.len() - 2].body,
            &accepted[accepted.len() - 1].body,
        );
        // The number: as before, something the person can see, and nothing
        // that wakes the app.
        assert_eq!(number["push_type"], "alert");
        assert_eq!(number["priority"], 10);
        assert_eq!(number["collapse_id"], "badge");
        assert_eq!(number["payload"], json!({ "aps": { "badge": 0 } }));
        // The wake-up: silent, when convenient, and in `aps` nothing but
        // the request to wake — no number, no text, no sound.
        assert_eq!(wake["device_token"], "push-token-1");
        assert_eq!(wake["push_type"], "background");
        assert_eq!(wake["priority"], 5);
        assert_eq!(wake["collapse_id"], "cards");
        assert!(wake.get("category").is_none_or(Value::is_null));
        assert_eq!(
            wake["payload"]["aps"],
            json!({ "content-available": 1 }),
            "nothing a person would notice may ride along"
        );
        let settled = &wake["payload"]["selu"]["settled"];
        assert_eq!(settled["as_of"], now.timestamp());
        let mut cards: Vec<_> = settled["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        cards.sort_unstable();
        let mut expected = vec![first.id.as_str(), second.id.as_str()];
        expected.sort_unstable();
        assert_eq!(cards, expected);
        // Ids and a moment: nothing a card says.
        assert_eq!(wake["payload"].as_object().unwrap().len(), 2);
        assert!(!accepted.last().unwrap().raw.contains("10:30"));
    }

    #[tokio::test]
    async fn every_way_a_card_stops_waiting_asks_the_phone() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        many_an_hour(&mut app);
        let said = || app.state.badge.asked(&app.user_id);

        // Dismissed — on the web or on another device.
        let card = notified(&app, "Dismissed").await;
        let before = said();
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .unwrap();
        the_phone_is_asked_about(&app, &fake, &card, before).await;

        // Looked at is not dealt with.
        let card = notified(&app, "Only looked at").await;
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Opened)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // The Selu puts it away: after a reply that was carried out or that
        // said it needs nothing (the tool), or because the person dealt
        // with it elsewhere (the re-check). All three are this one call.
        let before = said();
        card_service::put_away(
            &app.state,
            &app.user_id,
            &card.id,
            Because::CarriedOut,
            Some("you answered her."),
            None,
        )
        .await
        .unwrap()
        .expect("put away");
        the_phone_is_asked_about(&app, &fake, &card, before).await;
        for because in [Because::NotNeeded, Because::DealtWithElsewhere] {
            let card = notified(&app, &format!("Put away: {}", because.code())).await;
            let before = said();
            card_service::put_away(&app.state, &app.user_id, &card.id, because, None, None)
                .await
                .unwrap()
                .expect("put away");
            the_phone_is_asked_about(&app, &fake, &card, before).await;
        }

        // Done: what the card was about is dealt with.
        let card = notified_about(&app, "The link is gone", Some("connection:fixture-cap")).await;
        let before = said();
        crate::providers::connection::settle_card(&app.state, &app.user_id, "fixture-cap").await;
        assert_eq!(
            cards::get(&app.state.db, &app.user_id, &card.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "acted"
        );
        the_phone_is_asked_about(&app, &fake, &card, before).await;

        // Put off until later.
        let card = notified(&app, "Later").await;
        let before = said();
        let now = chrono::Utc::now();
        card_service::snooze(
            &app.state,
            &app.user_id,
            &card.id,
            Some(now + Duration::hours(3)),
            now,
        )
        .await
        .map_err(|_| "not put off")
        .unwrap();
        the_phone_is_asked_about(&app, &fake, &card, before).await;

        // Its time passed, and the sweep closed it.
        let card = notified(&app, "Leave at 7:40").await;
        let soon = to_rfc3339_utc(now + Duration::minutes(5));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(&soon)
            .bind(&card.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let before = said();
        let later = now + Duration::minutes(6);
        app.state.proactive.fix_now(later);
        assert_eq!(
            card_service::expire_due(&app.state, later).await.unwrap(),
            1
        );
        the_phone_is_asked_about(&app, &fake, &card, before).await;

        // Removed for good: the card is gone, what was sent about it still
        // knows which one it was.
        let card = notified(&app, "Removed").await;
        let before = said();
        assert!(
            crate::activity::retention::remove_card(&app.state, &app.user_id, &card.id)
                .await
                .unwrap()
        );
        the_phone_is_asked_about(&app, &fake, &card, before).await;
    }

    #[tokio::test]
    async fn a_card_whose_time_passed_before_the_sweep_is_caught_by_the_round() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let now = chrono::Utc::now();
        let card = notified(&app, "Leave at 7:40").await;
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(to_rfc3339_utc(now + Duration::minutes(5)))
            .bind(&card.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        badge::tell_everyone(&app.state).await;
        assert!(silent(&fake).await.is_empty());

        // Nobody closed it and nothing was said: the round asks all the same.
        app.state.proactive.fix_now(now + Duration::minutes(6));
        badge::tell_everyone(&app.state).await;
        assert_eq!(named(&fake).await, vec![card.id.clone()]);
        badge::tell_everyone(&app.state).await;
        assert_eq!(silent(&fake).await.len(), 1);
    }

    #[tokio::test]
    async fn a_card_that_was_brought_back_is_not_named_and_is_asked_about_when_told_again() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        many_an_hour(&mut app);
        let card = notified(&app, "Karin: are you coming on Saturday?").await;
        let other = notified(&app, "Read the meter").await;

        // Put away and taken back before the phone was asked: the card
        // waits again, and nothing is said about its notification.
        card_service::put_away(
            &app.state,
            &app.user_id,
            &card.id,
            Because::CarriedOut,
            None,
            None,
        )
        .await
        .unwrap()
        .expect("put away");
        let before = app.state.badge.asked(&app.user_id);
        card_service::bring_back(&app.state, &app.user_id, &card.id)
            .await
            .unwrap()
            .expect("brought back");
        // The number goes up again on the same path.
        assert!(app.state.badge.asked(&app.user_id) > before);
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // Another card goes: the one that is back is not named with it.
        card_service::set_state(&app.state, &app.user_id, &other.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(named(&fake).await, vec![other.id.clone()]);

        // Put away once the phone was asked, then taken back: the phone
        // took the notification down, there is none to speak of — bringing
        // a card back shows nothing new on the phone.
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        sqlx::query("UPDATE cards SET status = 'opened' WHERE id = ?")
            .bind(&card.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        sqlx::query("UPDATE cards SET status = 'dismissed' WHERE id = ?")
            .bind(&card.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // Told again (it came back from being put off): that notification
        // is a new one, and is taken down when the card goes again.
        sqlx::query("UPDATE cards SET status = 'pending' WHERE id = ?")
            .bind(&card.id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let card = cards::get(&app.state.db, &app.user_id, &card.id)
            .await
            .unwrap()
            .unwrap();
        crate::notifications::outbox::announce_again(
            &app.state,
            &app.user_id,
            &card,
            Decision::Notify,
        )
        .await;
        drain(&app.state).await;
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        assert_eq!(named(&fake).await, vec![card.id.clone()]);
    }

    #[tokio::test]
    async fn a_phone_is_woken_only_a_few_times_an_hour_and_then_hears_all_that_gathered() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        pair_phone(&app, "push-token-1").await;
        let start = chrono::Utc::now();
        app.state.proactive.fix_now(start);
        let mut gone = Vec::new();
        for title in ["One", "Two", "Three", "Four"] {
            gone.push(notified(&app, title).await);
        }
        // The default is two an hour.
        dismiss(&app, &gone[0]).await;
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        dismiss(&app, &gone[1]).await;
        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        dismiss(&app, &gone[2]).await;
        dismiss(&app, &gone[3]).await;
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        assert_eq!(silent(&fake).await.len(), 2);

        // An hour later the round asks, about both that waited.
        app.state.proactive.fix_now(start + Duration::minutes(61));
        badge::tell_everyone(&app.state).await;
        assert_eq!(silent(&fake).await.len(), 3);
        let mut cards = named(&fake).await;
        cards.sort_unstable();
        let mut expected = vec![gone[2].id.clone(), gone[3].id.clone()];
        expected.sort_unstable();
        assert_eq!(cards, expected);

        // None at all is a choice too.
        let last = notified(&app, "Five").await;
        Arc::make_mut(&mut app.state.config)
            .push
            .sync_hints_per_hour = 0;
        dismiss(&app, &last).await;
        app.state.proactive.fix_now(start + Duration::hours(3));
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        assert_eq!(silent(&fake).await.len(), 3);
    }

    #[tokio::test]
    async fn only_a_phone_that_showed_the_notification_is_asked() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;

        // A card nobody was notified about: no phone, then a phone that
        // was paired after it.
        let quiet = cards::insert(
            &app.state.db,
            &app.user_id,
            &proposal("Nobody was told", 50),
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap();
        pair_phone(&app, "push-token-1").await;
        card_service::set_state(&app.state, &app.user_id, &quiet.id, UserState::Dismissed)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);

        // Two phones were told; one has since stopped allowing
        // notifications and has none to take down.
        let second = pair_phone(&app, "push-token-2").await;
        let card = notified(&app, "Two things at 10:30").await;
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE devices SET capabilities_json = '{\"notifications\":\"denied\"}' WHERE id = ?",
        )
        .bind(&second)
        .execute(&app.state.db)
        .await
        .unwrap();

        // Notifications switched off for this Selu: nobody is asked.
        crate::notifications::settings::set_push_enabled(&app.state.db, false)
            .await
            .unwrap();
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        crate::notifications::settings::set_push_enabled(&app.state.db, true)
            .await
            .unwrap();

        // Today's relay has no way to send a silent push.
        let signed = app.state.push_relay.clone();
        app.state.push_relay = RecordingRelay::failing(0);
        assert_eq!(tell(&app.state, &app.user_id).await, 0);
        app.state.push_relay = signed;

        assert_eq!(tell(&app.state, &app.user_id).await, 1);
        let pushes = silent(&fake).await;
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0]["device_token"], "push-token-1");
    }
}
