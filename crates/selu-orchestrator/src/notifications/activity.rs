//! "Working on it" on the phone's Lock Screen while a run is under way.
//!
//! A hint, never the truth: the run and its events stay authoritative when
//! the push service is slow, the relay is down or the phone is off.

use crate::notifications::relay::{Legacy, Protocol, Push, RelayOutcome};
use crate::state::AppState;

/// A run began: show it on the user's phones.
pub async fn run_started(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    thread_id: &str,
    run_id: &str,
    text: &str,
) {
    if state.push_relay.protocol() != Protocol::V1
        || !crate::notifications::settings::push_enabled(&state.db).await
    {
        return;
    }
    let Ok(instance_id) = crate::persistence::db::get_instance_id(&state.db).await else {
        return;
    };
    let Ok(tokens) = crate::devices::registry::push_tokens(&state.db, user_id).await else {
        return;
    };
    let title: String = text.chars().take(80).collect();
    for device_token in tokens {
        let push = Push::V1(Legacy::ActivityStart {
            instance_id: instance_id.clone(),
            device_token,
            pipe_id: pipe_id.to_string(),
            thread_id: thread_id.to_string(),
            run_id: run_id.to_string(),
            title: title.clone(),
        });
        report(run_id, state.push_relay.send(&push).await);
    }
}

/// The run is over: end what the phones show.
pub async fn run_finished(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    thread_id: &str,
    run_id: &str,
) {
    if state.push_relay.protocol() != Protocol::V1
        || !crate::notifications::settings::push_enabled(&state.db).await
    {
        return;
    }
    let Ok(instance_id) = crate::persistence::db::get_instance_id(&state.db).await else {
        return;
    };
    let language = crate::i18n::user_language(&state.db, user_id).await;
    let body = if language.starts_with("de") {
        "Fertig"
    } else {
        "Done"
    };
    let push = Push::V1(Legacy::ActivityEnd {
        instance_id,
        pipe_id: pipe_id.to_string(),
        thread_id: thread_id.to_string(),
        run_id: run_id.to_string(),
        body: body.to_string(),
    });
    report(run_id, state.push_relay.send(&push).await);
}

fn report(run_id: &str, outcome: RelayOutcome) {
    match outcome {
        RelayOutcome::Delivered => {}
        RelayOutcome::Unregistered => {
            tracing::debug!(run_id, "The phone no longer takes this")
        }
        RelayOutcome::Refused(code) | RelayOutcome::Failed(code) => {
            tracing::warn!(
                run_id,
                code,
                "Could not update what the phone shows for this run"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::outbox::tests::pair_phone;
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::test_support::test_app;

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
        run_finished(&app.state, &app.user_id, "pipe-1", "thread-1", "run-1").await;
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
        assert_eq!(relay.all.lock().await.len(), 2);
    }
}
