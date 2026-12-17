use super::*;
use crate::notifications::outbox::tests::{connect_messenger_pipe, pair_phone};
use crate::notifications::relay::tests::RecordingRelay;
use crate::proactive::cards::{self, Proposal};
use crate::proactive::deliberate::run_for_user;
use crate::proactive::test_support::{TestApp, age_signals, set_local_hour, test_app};
use crate::proactive::tools::{PROPOSE_CARD, STAY_QUIET};
use crate::proactive::{planner, triage, user_time_zone};

async fn set_persona(app: &TestApp, proactivity: &str, briefing_mode: &str) {
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &serde_json::json!({ "proactivity": proactivity, "briefing_mode": briefing_mode }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
}

async fn hold_card(app: &TestApp, title: &str) -> String {
    let proposal = Proposal {
        kind: "heads_up".into(),
        title: title.into(),
        body_md: format!("About {title}."),
        why: "It can wait.".into(),
        topic_key: title.to_lowercase(),
        importance: 50,
        urgency: "today".into(),
        actions: Vec::new(),
    };
    cards::insert(
        &app.state.db,
        &app.user_id,
        &proposal,
        "digest",
        None,
        Some("run"),
        &[],
    )
    .await
    .unwrap()
    .id
}

async fn hold_signal(app: &TestApp, title: &str) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status, tier, reason)
         VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, ?, '{}', '2026-01-01T00:00:00.000Z', 'held', 1, 'real but not urgent')",
    )
    .bind(&id)
    .bind(&app.user_id)
    .bind(&id)
    .bind(title)
    .execute(&app.state.db)
    .await
    .unwrap();
    id
}

async fn digests(app: &TestApp) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT json_extract(ref_json, '$.moment'), status, due_at FROM wakeups
         WHERE kind = 'digest' ORDER BY created_at, rowid",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

/// Bring the user's day start to this very moment and let the tick's steps
/// run up to the point where a run would start.
async fn reach_the_morning(app: &TestApp) {
    let db = &app.state.db;
    let tz = user_time_zone(db, &app.user_id).await;
    planner::refresh(db, &app.user_id, tz, Utc::now())
        .await
        .unwrap();
    sqlx::query("UPDATE wakeups SET due_at = '2000-01-01T00:00:00.000Z' WHERE kind = 'day_start'")
        .execute(db)
        .await
        .unwrap();
    planner::fire_due(db, Utc::now()).await.unwrap();
    triage::run_tier0(db, Utc::now()).await.unwrap();
    age_signals(app).await;
}

#[test]
fn each_level_of_proactivity_has_its_digest_moments() {
    assert_eq!(
        moments("quiet"),
        Moments {
            afternoon: false,
            catch_up: false
        }
    );
    assert_eq!(
        moments("balanced"),
        Moments {
            afternoon: false,
            catch_up: true
        }
    );
    assert_eq!(
        moments("eager"),
        Moments {
            afternoon: true,
            catch_up: false
        }
    );
    assert_eq!(moments("loud"), moments("balanced"));
}

#[tokio::test]
async fn an_eager_selu_plans_an_afternoon_briefing_and_loses_it_when_it_calms_down() {
    let app = test_app().await;
    let db = &app.state.db;
    sqlx::query("UPDATE users SET timezone = 'Europe/Berlin' WHERE id = ?")
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();
    let tz: Tz = "Europe/Berlin".parse().unwrap();
    let now = Utc.with_ymd_and_hms(2030, 5, 6, 8, 0, 0).unwrap();

    plan(db, &app.user_id, tz, now).await.unwrap();
    assert!(digests(&app).await.is_empty(), "balanced has no afternoon");

    set_persona(&app, "eager", "when_useful").await;
    plan(db, &app.user_id, tz, now).await.unwrap();
    plan(db, &app.user_id, tz, now).await.unwrap();
    // 15:00 in Berlin in May is 13:00 UTC — once, however often it is planned.
    assert_eq!(
        digests(&app).await,
        vec![(
            "afternoon".into(),
            "pending".into(),
            "2030-05-06T13:00:00.000Z".into()
        )]
    );

    set_persona(&app, "eager", "never").await;
    plan(db, &app.user_id, tz, now).await.unwrap();
    assert_eq!(digests(&app).await[0].1, "cancelled");

    set_persona(&app, "eager", "when_useful").await;
    plan(db, &app.user_id, tz, now).await.unwrap();
    set_persona(&app, "quiet", "when_useful").await;
    plan(db, &app.user_id, tz, now).await.unwrap();
    let all = digests(&app).await;
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|(_, status, _)| status == "cancelled"));
}

#[tokio::test]
async fn a_balanced_selu_catches_up_once_a_day_when_three_things_wait() {
    let app = test_app().await;
    let db = &app.state.db;
    let tz = chrono_tz::UTC;
    let noon = Utc.with_ymd_and_hms(2030, 5, 6, 12, 0, 0).unwrap();

    hold_card(&app, "One").await;
    hold_signal(&app, "Two").await;
    plan(db, &app.user_id, tz, noon).await.unwrap();
    assert!(
        digests(&app).await.is_empty(),
        "two things do not make a catch-up"
    );

    hold_card(&app, "Three").await;
    // Not in quiet hours …
    let night = Utc.with_ymd_and_hms(2030, 5, 6, 2, 0, 0).unwrap();
    plan(db, &app.user_id, tz, night).await.unwrap();
    assert!(digests(&app).await.is_empty());
    // … and not right before the morning briefing.
    sqlx::query("INSERT INTO wakeups (id, user_id, due_at, reason, kind, created_by) VALUES ('m', ?, '2030-05-06T13:30:00.000Z', 'Start of the day', 'day_start', 'planner')")
        .bind(&app.user_id).execute(db).await.unwrap();
    plan(db, &app.user_id, tz, noon).await.unwrap();
    assert!(digests(&app).await.is_empty());
    sqlx::query("DELETE FROM wakeups WHERE id = 'm'")
        .execute(db)
        .await
        .unwrap();

    plan(db, &app.user_id, tz, noon).await.unwrap();
    assert_eq!(
        digests(&app).await,
        vec![(
            "catch_up".into(),
            "pending".into(),
            "2030-05-06T12:00:00.000Z".into()
        )]
    );
    // Planned again a moment and some hours later: still the one.
    plan(db, &app.user_id, tz, noon + Duration::seconds(30))
        .await
        .unwrap();
    sqlx::query("UPDATE wakeups SET status = 'fired' WHERE kind = 'digest'")
        .execute(db)
        .await
        .unwrap();
    plan(db, &app.user_id, tz, noon + Duration::hours(6))
        .await
        .unwrap();
    assert_eq!(digests(&app).await.len(), 1);
    // The next day it may happen again.
    plan(db, &app.user_id, tz, noon + Duration::hours(25))
        .await
        .unwrap();
    assert_eq!(digests(&app).await.len(), 2);

    // A quiet Selu never catches up in between.
    let quiet = test_app().await;
    set_persona(&quiet, "quiet", "when_useful").await;
    for title in ["One", "Two", "Three", "Four"] {
        hold_card(&quiet, title).await;
    }
    plan(&quiet.state.db, &quiet.user_id, tz, noon)
        .await
        .unwrap();
    assert!(digests(&quiet).await.is_empty());
}

#[tokio::test]
async fn whether_a_moment_is_worth_a_look_follows_the_briefing_mode() {
    let app = test_app().await;
    let db = &app.state.db;
    let now = Utc::now();
    let persona = |mode: &str| Persona {
        briefing_mode: mode.to_string(),
        ..Persona::default()
    };
    let worth = |mode: &'static str, morning: bool| {
        let persona = persona(mode);
        let user_id = app.user_id.clone();
        async move {
            worth_a_look(db, &user_id, &persona, morning, now)
                .await
                .unwrap()
        }
    };
    // Nothing held, nothing today.
    assert!(!worth("when_useful", true).await);
    assert!(worth("always", true).await);
    assert!(
        !worth("always", false).await,
        "only the morning is promised"
    );
    assert!(!worth("never", true).await);

    hold_signal(&app, "Something real").await;
    assert!(worth("when_useful", true).await);
    assert!(worth("when_useful", false).await);
    assert!(!worth("never", true).await);
}

/// Acceptance: with three held cards the morning briefing arrives at day
/// start, and with none it does not.
#[tokio::test]
async fn with_three_held_cards_the_morning_briefing_arrives_at_day_start() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 9).await;
    let db = app.state.db.clone();
    for title in [
        "Parcel delayed",
        "Invoice from the roofer",
        "Library book due",
    ] {
        hold_card(&app, title).await;
    }
    let kept = hold_signal(&app, "Standing order: rent").await;
    sqlx::query("INSERT INTO open_loops (id, user_id, kind, title, created_by) VALUES ('l1', ?, 'waiting_on', 'Answer from the landlord', 'user')")
        .bind(&app.user_id).execute(&db).await.unwrap();

    reach_the_morning(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            serde_json::json!({
                "kind": "briefing", "title": "Good morning",
                "body_md": "Three things waited overnight: a delayed parcel, the roofer's invoice and a library book.",
                "why": "Your morning briefing.", "importance": 40, "urgency": "today"
            }),
        )
        .await;
    let run_id = run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;

    // The run was shown everything a briefing is made from, as data.
    let calls = app.model.calls().await;
    let prompt = calls[0].text();
    for expected in [
        "Parcel delayed: About Parcel delayed.",
        "Standing order: rent · reported by skill:ledger · kind skill:ledger.entry · kept because: real but not urgent",
        "waiting_on · Answer from the landlord",
        "It is the start of the user's day.",
        "stay quiet",
    ] {
        assert!(prompt.contains(expected), "missing: {expected}");
    }
    let open = prompt.rfind("<provider_data>").unwrap();
    let close = prompt.rfind("</provider_data>").unwrap();
    let held = prompt.rfind("Parcel delayed").unwrap();
    assert!(open < held && held < close);

    // One briefing, announced aloud although the model called it unimportant.
    let (kind, decision, status, briefing_id): (String, String, String, String) =
        sqlx::query_as("SELECT kind, decision, status, id FROM cards WHERE kind = 'briefing'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), decision.as_str(), status.as_str()),
        ("briefing", "notify", "delivered")
    );
    assert_eq!(relay.sent.lock().await.len(), 1);
    assert!(relay.sent.lock().await[0].title.ends_with("Good morning"));
    // What was held is part of it and will not be brought up again.
    let folded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cards WHERE digest_card_id = ?")
        .bind(&briefing_id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(folded, 3);
    let (status, run): (String, Option<String>) =
        sqlx::query_as("SELECT status, run_id FROM signals WHERE id = ?")
            .bind(&kept)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        (status.as_str(), run.as_deref()),
        ("handled", Some(run_id.as_str()))
    );
    assert_eq!(held_count(&db, &app.user_id).await.unwrap(), 0);
    let trigger: String =
        sqlx::query_scalar(r#"SELECT "trigger" FROM conversation_runs WHERE id = ?"#)
            .bind(&run_id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(trigger, "digest");
}

#[tokio::test]
async fn with_nothing_held_and_nothing_today_there_is_no_morning_briefing_and_no_model_call() {
    let app = test_app().await;
    reach_the_morning(&app).await;
    let (status, reason): (String, Option<String>) =
        sqlx::query_as("SELECT status, reason FROM signals WHERE kind = 'time.day_start'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(status, "dropped");
    assert_eq!(reason.as_deref(), Some("there was nothing to look at"));
    assert!(
        run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(app.model.calls().await.is_empty());

    // The same with things waiting, for someone who wants no briefings.
    let never = test_app().await;
    set_persona(&never, "balanced", "never").await;
    for title in ["One", "Two", "Three"] {
        hold_card(&never, title).await;
    }
    reach_the_morning(&never).await;
    assert!(
        run_for_user(&never.state, &never.user_id)
            .await
            .unwrap()
            .is_none()
    );
    let tz = user_time_zone(&never.state.db, &never.user_id).await;
    plan(&never.state.db, &never.user_id, tz, Utc::now())
        .await
        .unwrap();
    assert!(digests(&never).await.is_empty());
}

#[tokio::test]
async fn a_morning_briefing_every_day_is_asked_for_even_on_an_empty_day() {
    let app = test_app().await;
    set_persona(&app, "balanced", "always").await;
    set_local_hour(&app, 9).await;
    reach_the_morning(&app).await;
    app.model
        .push_tool_call(
            STAY_QUIET,
            serde_json::json!({ "reason": "nothing at all today" }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let prompt = app.model.calls().await[0].text();
    assert!(prompt.contains("The user wants a briefing every morning"));
}

#[tokio::test]
async fn a_card_called_a_briefing_outside_a_digest_run_is_an_ordinary_card() {
    let app = test_app().await;
    set_local_hour(&app, 9).await;
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status, tier)
         VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, 'An entry', '{}', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(&id).bind(&app.user_id).bind(&id).execute(&app.state.db).await.unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            serde_json::json!({
                "kind": "briefing", "title": "Listen!", "body_md": "An entry.",
                "why": "Because.", "importance": 30, "urgency": "today"
            }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let (kind, decision): (String, String) = sqlx::query_as("SELECT kind, decision FROM cards")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!((kind.as_str(), decision.as_str()), ("heads_up", "digest"));
}

/// The Focus state only ever comes from a device; with it, an urgent card
/// reaches the phone without a sound and no messenger.
#[tokio::test]
async fn while_a_device_reports_do_not_disturb_an_urgent_card_arrives_quietly() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    let device = pair_phone(&app, "push-token").await;
    // The user chose to be reached on a messenger as well.
    let (pipe_id, messenger) = connect_messenger_pipe(&app, "telegram").await;
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &serde_json::json!({ "reach_pipe_id": pipe_id }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
    set_local_hour(&app, 14).await;
    let db = app.state.db.clone();
    let propose = |title: &'static str| {
        let app = &app;
        async move {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status, tier)
                 VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, ?, '{}', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
            )
            .bind(&id).bind(&app.user_id).bind(&id).bind(title).execute(&app.state.db).await.unwrap();
            age_signals(app).await;
            app.model
                .push_tool_call(
                    PROPOSE_CARD,
                    serde_json::json!({
                        "title": title, "body_md": "Body.", "why": "Why.",
                        "importance": 80, "urgency": "now"
                    }),
                )
                .await;
            run_for_user(&app.state, &app.user_id)
                .await
                .unwrap()
                .unwrap();
            crate::notifications::outbox::drain(&app.state).await;
        }
    };
    let interruptions = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT interruption || ':' || channel FROM notification_outbox ORDER BY created_at, rowid",
        )
        .fetch_all(&db).await.unwrap()
    };

    // The device says: do not disturb.
    let focus_at = to_rfc3339_utc(Utc::now());
    sqlx::query("UPDATE devices SET focus_json = '{\"active\":true}', focus_at = ? WHERE id = ?")
        .bind(&focus_at)
        .bind(&device)
        .execute(&db)
        .await
        .unwrap();
    propose("During focus").await;
    assert_eq!(interruptions().await, vec!["passive:apns_alert"]);
    assert!(messenger.said.lock().await.is_empty());
    let note: Option<String> =
        sqlx::query_scalar("SELECT decision_note FROM cards WHERE title = 'During focus'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(note.unwrap().contains("without a sound"));

    // A report that old is not believed any more.
    let stale = to_rfc3339_utc(Utc::now() - Duration::hours(13));
    sqlx::query("UPDATE devices SET focus_at = ? WHERE id = ?")
        .bind(&stale)
        .bind(&device)
        .execute(&db)
        .await
        .unwrap();
    propose("After focus").await;
    let all = interruptions().await;
    assert_eq!(all.len(), 3);
    assert!(all[1..].iter().all(|row| row.starts_with("active:")));
    assert_eq!(messenger.said.lock().await.len(), 1);
}

/// One look that ends by saying what it did.
async fn report_done(app: &TestApp, title: &str) {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status, tier)
         VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, ?, '{}', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(&id).bind(&app.user_id).bind(&id).bind(title).execute(&app.state.db).await.unwrap();
    age_signals(app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            serde_json::json!({
                "kind": "done", "title": title, "body_md": "It is done.", "why": "You allowed it.",
                "importance": 99, "urgency": "now"
            }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;
}

/// What the Selu did is shown, not announced: the card is `silent`, a phone
/// lists it without a sound (with Undo), no messenger hears of it, and in
/// quiet hours or through a relay that can only ring nothing is sent at all.
#[tokio::test]
async fn what_the_selu_did_reaches_the_phone_without_a_sound_and_only_in_the_daytime() {
    let mut app = test_app().await;
    let fake = crate::notifications::outbox::tests::with_relay_v2(&mut app).await;
    pair_phone(&app, "push-token").await;
    // The user chose to be reached on a messenger as well.
    let (pipe_id, messenger) = connect_messenger_pipe(&app, "telegram").await;
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &serde_json::json!({ "reach_pipe_id": pipe_id }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
    let db = app.state.db.clone();
    let sent = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT category || ':' || interruption || ':' || channel || ':' || status
             FROM notification_outbox ORDER BY created_at, rowid",
        )
        .fetch_all(&db)
        .await
        .unwrap()
    };
    let decisions = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT title || ':' || kind || ':' || decision FROM cards ORDER BY created_at, rowid",
        )
        .fetch_all(&db)
        .await
        .unwrap()
    };

    // In the daytime: one notification, the quietest kind, on the phone.
    set_local_hour(&app, 14).await;
    report_done(&app, "Moved the gym session").await;
    assert_eq!(sent().await, vec!["SELU_DONE:passive:apns_alert:sent"]);
    let accepted = fake.accepted.lock().await.clone();
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].body["category"], "SELU_DONE");
    assert_eq!(accepted[0].body["interruption_level"], "passive");
    assert!(messenger.said.lock().await.is_empty());

    // In quiet hours: the card is there, nothing is sent.
    set_local_hour(&app, 3).await;
    report_done(&app, "Set a reminder").await;
    assert_eq!(sent().await.len(), 1);

    // Through the relay that rings for everything: nothing is sent either.
    let ringing = RecordingRelay::failing(0);
    app.state.push_relay = ringing.clone();
    set_local_hour(&app, 14).await;
    report_done(&app, "Added milk to the list").await;
    assert_eq!(sent().await.len(), 1);
    assert!(ringing.all.lock().await.is_empty());

    assert_eq!(
        decisions().await,
        vec![
            "Moved the gym session:done:silent",
            "Set a reminder:done:silent",
            "Added milk to the list:done:silent",
        ]
    );
    assert!(messenger.said.lock().await.is_empty());
}
