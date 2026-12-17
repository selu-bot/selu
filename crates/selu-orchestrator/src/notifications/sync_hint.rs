//! A silent hint that asks a phone to sync.
//!
//! A hint, never a promise: the phone's system lets a few through per hour
//! and drops the rest, and none arrive after the app was closed by hand. So
//! nothing depends on one arriving, and a phone is sent only a few. The
//! hint says nothing: no card, no command, no text.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;

use crate::devices::registry as devices;
use crate::notifications::outbox::{self, Attempt, CHANNEL_APNS_BACKGROUND, Queued};
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::state::AppState;

/// How long before the user's day starts a phone is asked what it sees.
const BEFORE_DAY_START_MINUTES: i64 = 15;
/// A phone that said what it sees this recently is not asked again.
const FRESH_HOURS: i64 = 6;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Hint {
    /// On its way; whether the phone wakes is up to the phone.
    Queued,
    /// This phone was sent as many as it gets in an hour.
    TooSoon,
    /// No token, phones are not to be pushed to, or the relay cannot send
    /// silent hints.
    NotPossible,
}

/// Ask one phone to sync, unless it was asked often enough already.
pub async fn request(state: &AppState, user_id: &str, device_id: &str) -> Result<Hint> {
    let limit = i64::from(state.config.push.sync_hints_per_hour);
    if limit == 0
        || state.push_relay.protocol() != Protocol::V2
        || !crate::notifications::settings::push_enabled(&state.db).await
        || devices::wake_target(&state.db, device_id).await?.is_none()
    {
        return Ok(Hint::NotPossible);
    }
    if sent_since(state, device_id, Utc::now() - Duration::hours(1)).await? >= limit {
        return Ok(Hint::TooSoon);
    }
    outbox::enqueue_other(
        state,
        &outbox::Other {
            user_id,
            device_id: Some(device_id),
            channel: CHANNEL_APNS_BACKGROUND,
            pipe_id: None,
            collapse_id: "sync",
            details: &serde_json::json!({}),
        },
    )
    .await?;
    outbox::send_soon(state);
    Ok(Hint::Queued)
}

/// Hints for this phone since `since` that were sent or are about to be.
async fn sent_since(state: &AppState, device_id: &str, since: DateTime<Utc>) -> Result<i64> {
    let since = since.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM notification_outbox
           WHERE device_id = ? AND channel = 'apns_background' AND status <> 'dropped' AND created_at >= ?"#,
        device_id,
        since
    )
    .fetch_one(&state.db)
    .await?)
}

/// Shortly before the user's day starts, ask the phones that have been
/// quiet for a while what they see, so the morning starts from today's
/// calendar and not yesterday's. Once per phone and morning.
pub async fn before_day_start(
    state: &AppState,
    user_id: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> Result<()> {
    let persona = crate::persona::load_or_default(&state.db, user_id).await;
    let day_start = crate::proactive::planner::next_day_start(now, tz, persona.day_start());
    let window = Duration::minutes(BEFORE_DAY_START_MINUTES);
    if day_start - now > window {
        return Ok(());
    }
    let quiet_since = (now - Duration::hours(FRESH_HOURS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    for device_id in devices::quiet_since(&state.db, user_id, &quiet_since).await? {
        if sent_since(state, &device_id, now - window).await? == 0 {
            request(state, user_id, &device_id).await?;
        }
    }
    Ok(())
}

/// What a hint is on the wire: nothing but the request to wake.
pub fn payload() -> serde_json::Value {
    serde_json::json!({ "aps": { "content-available": 1 }, "selu": { "sync": true } })
}

pub(crate) async fn send(state: &AppState, queued: &Queued) -> Attempt {
    let Some(device_id) = &queued.device_id else {
        return Attempt::GiveUp("outbox.incomplete");
    };
    let target = match devices::wake_target(&state.db, device_id).await {
        Ok(Some(target)) => target,
        Ok(None) => return Attempt::GiveUp("device.cannot_be_notified"),
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let push = Push::V2(SignedPush {
        device_token: target.push_token.clone(),
        environment: target.environment,
        push_type: PushType::Background,
        category: None,
        interruption: None,
        collapse_id: queued.collapse_id.clone(),
        urgent: false,
        payload: payload(),
    });
    match state.push_relay.send(&push).await {
        RelayOutcome::Delivered => Attempt::Sent,
        RelayOutcome::Unregistered => {
            if devices::forget_push_token(&state.db, device_id, &target.push_token)
                .await
                .is_err()
            {
                return Attempt::Retry("outbox.storage");
            }
            Attempt::GiveUp("device.unregistered")
        }
        RelayOutcome::Refused(code) => Attempt::GiveUp(code),
        // A hint that could not be sent is not worth sending late.
        RelayOutcome::Failed(code) => Attempt::GiveUp(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::outbox::drain;
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::test_support::test_app;
    use std::sync::Arc;

    #[tokio::test]
    async fn a_phone_is_sent_a_hint_that_says_nothing_and_only_a_few_an_hour() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        // A silent hint needs no permission to show notifications.
        sqlx::query("UPDATE devices SET capabilities_json = '{}'")
            .execute(&app.state.db)
            .await
            .unwrap();

        for _ in 0..2 {
            let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
            assert_eq!(hint, Hint::Queued);
        }
        // The default is two an hour.
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::TooSoon);
        drain(&app.state).await;

        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 2);
        let body = &accepted[0].body;
        assert_eq!(body["device_token"], "push-token-1");
        assert_eq!(body["push_type"], "background");
        assert_eq!(body["priority"], 5);
        assert_eq!(body["collapse_id"], "sync");
        assert_eq!(
            body["payload"],
            serde_json::json!({ "aps": { "content-available": 1 }, "selu": { "sync": true } })
        );

        // An hour later the phone may be asked again.
        sqlx::query(
            "UPDATE notification_outbox
             SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-61 minutes')",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::Queued);

        // The limit is one setting; none at all is a choice too.
        Arc::make_mut(&mut app.state.config)
            .push
            .sync_hints_per_hour = 0;
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::NotPossible);
    }

    #[tokio::test]
    async fn no_hint_without_a_token_with_pushes_off_or_through_the_relay_of_today() {
        let mut app = test_app().await;
        let device_id = pair_phone(&app, "push-token-1").await;

        // Today's relay has no way to send one.
        app.state.push_relay = RecordingRelay::failing(0);
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::NotPossible);

        let fake = with_relay_v2(&mut app).await;
        crate::notifications::settings::set_push_enabled(&app.state.db, false)
            .await
            .unwrap();
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::NotPossible);

        crate::notifications::settings::set_push_enabled(&app.state.db, true)
            .await
            .unwrap();
        sqlx::query("UPDATE devices SET push_token = NULL")
            .execute(&app.state.db)
            .await
            .unwrap();
        let hint = request(&app.state, &app.user_id, &device_id).await.unwrap();
        assert_eq!(hint, Hint::NotPossible);

        drain(&app.state).await;
        assert!(fake.accepted.lock().await.is_empty());
    }

    #[tokio::test]
    async fn a_quiet_phone_is_asked_shortly_before_the_day_starts_and_a_fresh_one_is_not() {
        let mut app = test_app().await;
        let _fake = with_relay_v2(&mut app).await;
        let quiet = pair_phone(&app, "push-token-1").await;
        let fresh = pair_phone(&app, "push-token-2").await;
        sqlx::query("UPDATE devices SET last_context_at = datetime('now') WHERE id = ?")
            .bind(&fresh)
            .execute(&app.state.db)
            .await
            .unwrap();
        let persona = crate::persona::load_or_default(&app.state.db, &app.user_id).await;
        let tz = chrono_tz::UTC;
        // The next start of the day that is at least half an hour away, so
        // "now" below never lies in the past.
        let day_start = crate::proactive::planner::next_day_start(
            Utc::now() + Duration::minutes(30),
            tz,
            persona.day_start(),
        );
        let hinted = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT device_id FROM notification_outbox WHERE channel = 'apns_background'",
            )
            .fetch_all(&app.state.db)
            .await
            .unwrap()
        };

        before_day_start(&app.state, &app.user_id, tz, day_start - Duration::hours(2))
            .await
            .unwrap();
        assert!(hinted().await.is_empty(), "too early");

        // "Fresh" is measured from the moment asked about.
        let soon = day_start - Duration::minutes(10);
        sqlx::query("UPDATE devices SET last_context_at = ? WHERE id = ?")
            .bind(
                (soon - Duration::hours(1))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            )
            .bind(&fresh)
            .execute(&app.state.db)
            .await
            .unwrap();
        before_day_start(&app.state, &app.user_id, tz, soon)
            .await
            .unwrap();
        assert_eq!(hinted().await, vec![quiet]);
    }
}
