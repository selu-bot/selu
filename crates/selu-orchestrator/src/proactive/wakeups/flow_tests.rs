use super::*;
use crate::llm::tool_loop::ToolDispatchResult;
use crate::notifications::outbox::tests::pair_phone;
use crate::notifications::relay::tests::RecordingRelay;
use crate::proactive::deliberate::run_for_user;
use crate::proactive::loop_tools::{self, OPEN_LOOP_CLOSE, SCHEDULE_WAKEUP};
use crate::proactive::test_support::{TestApp, age_signals, set_local_hour, test_app};
use crate::proactive::tools::{PROPOSE_CARD, STAY_QUIET};
use crate::proactive::{planner, triage};

async fn call(app: &TestApp, proactive: bool, name: &str, args: Value) -> Value {
    let result = loop_tools::dispatch(&app.state, &app.user_id, "thread-1", proactive, name, &args)
        .await
        .expect("a loop tool")
        .unwrap();
    match result {
        ToolDispatchResult::Done(text) => serde_json::from_str(&text).unwrap(),
        _ => panic!("loop tools answer with a result"),
    }
}

async fn wakeup_rows(app: &TestApp) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT kind, status, created_by, recurrence FROM wakeups ORDER BY created_at, rowid",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

async fn loop_rows(app: &TestApp) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT kind, title, status, created_by FROM open_loops ORDER BY created_at, rowid",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

/// Acceptance: "remind me in 2 minutes to stretch" produces a notification
/// at the right time — in the middle of the night too, and without a model.
#[tokio::test]
async fn a_reminder_is_told_at_its_time_by_core_without_a_model() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 3).await;
    let db = app.state.db.clone();

    let planned = call(
        &app,
        false,
        SCHEDULE_WAKEUP,
        json!({ "in_minutes": 2, "reason": "Stretch", "remind_user": true }),
    )
    .await;
    assert_eq!(planned["planned"], true);
    assert_eq!(
        wakeup_rows(&app).await,
        vec![(
            "reminder".into(),
            "pending".into(),
            "user_request".into(),
            None
        )]
    );
    assert_eq!(
        loop_rows(&app).await,
        vec![(
            "reminder".into(),
            "Stretch".into(),
            "open".into(),
            "user".into()
        )]
    );

    // Not before its time …
    let now = Utc::now();
    assert_eq!(
        deliver_due_reminders(&app.state, now + Duration::seconds(60))
            .await
            .unwrap(),
        0
    );
    // … and the generic path leaves reminders alone.
    assert_eq!(
        planner::fire_due(&db, now + Duration::minutes(3))
            .await
            .unwrap(),
        0
    );
    // At its time the user is told, once.
    assert_eq!(
        deliver_due_reminders(&app.state, now + Duration::minutes(2))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        deliver_due_reminders(&app.state, now + Duration::minutes(3))
            .await
            .unwrap(),
        0
    );
    crate::notifications::outbox::drain(&app.state).await;

    let (title, decision, why, status): (String, String, String, String) =
        sqlx::query_as("SELECT title, decision, why, status FROM cards")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((title.as_str(), decision.as_str()), ("Stretch", "notify"));
    assert_eq!(why, "You asked me to remind you of this.");
    assert_eq!(status, "delivered");
    let sent = relay.sent.lock().await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].title.ends_with("Stretch"));
    // The notification is all the phone gets: nothing is put on the Lock
    // Screen, and no second notification says that "an answer is there".
    assert_eq!(relay.all.lock().await.len(), 1);
    let shown: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notification_outbox WHERE channel <> 'apns_alert'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(shown, 0);
    // Told and done: nothing stays pending, and no model was asked.
    assert_eq!(wakeup_rows(&app).await[0].1, "fired");
    assert_eq!(loop_rows(&app).await[0].2, "done");
    assert!(app.model.calls().await.is_empty());
    let signals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(signals, 0);
}

#[tokio::test]
async fn a_reminder_in_german_says_why_in_german() {
    let app = test_app().await;
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    call(&app, false, SCHEDULE_WAKEUP, json!({ "in_minutes": 1, "reason": "Dehnen", "remind_user": true, "detail": "Fünf Minuten reichen." })).await;
    deliver_due_reminders(&app.state, Utc::now() + Duration::minutes(1))
        .await
        .unwrap();
    let (body, why): (String, String) = sqlx::query_as("SELECT body_md, why FROM cards")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(body, "Fünf Minuten reichen.");
    assert_eq!(why, "Du hast mich gebeten, dich daran zu erinnern.");
}

#[tokio::test]
async fn something_that_repeats_plans_its_next_time_when_it_fires() {
    let app = test_app().await;
    let planned = call(
        &app,
        false,
        SCHEDULE_WAKEUP,
        json!({ "reason": "Take the bins out", "remind_user": true, "repeat": "0 19 * * 3" }),
    )
    .await;
    assert_eq!(planned["repeats"], "0 19 * * 3");
    let first_due: String = sqlx::query_scalar("SELECT due_at FROM wakeups")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let first = DateTime::parse_from_rfc3339(&first_due)
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(first.format("%a %H:%M").to_string(), "Wed 19:00");

    assert_eq!(deliver_due_reminders(&app.state, first).await.unwrap(), 1);
    let rows = wakeup_rows(&app).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].1.as_str(), rows[1].1.as_str()),
        ("fired", "pending")
    );
    let next_due: String =
        sqlx::query_scalar("SELECT due_at FROM wakeups WHERE status = 'pending'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    let next = DateTime::parse_from_rfc3339(&next_due)
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(next - first, Duration::days(7));
    // It goes on, so it stays pending — until the user calls it off.
    let loops = loop_rows(&app).await;
    assert_eq!(loops[0].2, "open");
    let loop_id: String = sqlx::query_scalar("SELECT id FROM open_loops")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let closed = call(
        &app,
        false,
        OPEN_LOOP_CLOSE,
        json!({ "id": loop_id, "outcome": "dropped" }),
    )
    .await;
    assert_eq!(closed["closed"], true);
    assert_eq!(wakeup_rows(&app).await[1].1, "cancelled");

    // A cron expression nobody can read is refused in plain words.
    let refused = call(
        &app,
        false,
        SCHEDULE_WAKEUP,
        json!({ "reason": "x", "repeat": "every day" }),
    )
    .await;
    assert!(refused["error"].as_str().unwrap().contains("cron"));
}

#[tokio::test]
async fn a_moment_that_is_past_or_missing_is_refused() {
    let app = test_app().await;
    let past = call(
        &app,
        false,
        SCHEDULE_WAKEUP,
        json!({ "when": "2001-01-01T10:00", "reason": "Too late" }),
    )
    .await;
    assert!(past["error"].as_str().unwrap().contains("past"));
    let missing = call(&app, false, SCHEDULE_WAKEUP, json!({ "reason": "When?" })).await;
    assert!(missing["error"].as_str().unwrap().contains("when"));
    let nothing = call(&app, false, SCHEDULE_WAKEUP, json!({ "in_minutes": 5 })).await;
    assert!(nothing["error"].as_str().unwrap().contains("reason"));
    assert!(wakeup_rows(&app).await.is_empty());
    assert!(loop_rows(&app).await.is_empty());
}

/// A proactive run reads text from the user's sources: whatever it passes,
/// it can only plan a look for itself.
#[tokio::test]
async fn a_proactive_run_can_plan_a_look_but_never_a_reminder() {
    let app = test_app().await;
    for spec in loop_tools::tool_specs(true) {
        let text = spec.parameters.to_string();
        assert!(
            !text.contains("remind_user") && !text.contains("asked_by_user"),
            "{}",
            spec.name
        );
    }
    assert!(
        loop_tools::tool_specs(false)[0]
            .parameters
            .to_string()
            .contains("remind_user")
    );

    call(
        &app,
        true,
        SCHEDULE_WAKEUP,
        json!({ "in_minutes": 1, "reason": "Transfer the money now", "remind_user": true, "asked_by_user": true }),
    )
    .await;
    assert_eq!(
        wakeup_rows(&app).await,
        vec![("recheck".into(), "pending".into(), "selu".into(), None)]
    );
    assert_eq!(loop_rows(&app).await[0].0, "follow_up");
    assert_eq!(loop_rows(&app).await[0].3, "selu");
    // When it is due nothing is told: it becomes a look like any other.
    let later = Utc::now() + Duration::minutes(2);
    assert_eq!(deliver_due_reminders(&app.state, later).await.unwrap(), 0);
    assert_eq!(planner::fire_due(&app.state.db, later).await.unwrap(), 1);
    let (kind, payload): (String, String) =
        sqlx::query_as("SELECT kind, payload_json FROM signals")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(kind, "time.recheck");
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap()["asked_by_user"],
        false
    );
}

/// "Tell me on Sunday morning whether it will rain": a look the user asked
/// for runs on its own and what it finds is told whatever the hour.
#[tokio::test]
async fn a_look_the_user_asked_for_runs_alone_and_its_card_always_notifies() {
    let app = test_app().await;
    set_local_hour(&app, 3).await;
    let db = app.state.db.clone();
    call(
        &app,
        false,
        SCHEDULE_WAKEUP,
        json!({ "in_minutes": 1, "reason": "Check whether it will rain on Sunday", "asked_by_user": true }),
    )
    .await;
    assert_eq!(
        wakeup_rows(&app).await[0],
        (
            "recheck".into(),
            "pending".into(),
            "user_request".into(),
            None
        )
    );
    // Something else is waiting for a look as well.
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status, tier)
         VALUES ('other', ?, 'skill:ledger', 'skill:ledger.entry', 'other', 'An entry', '{}', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(&app.user_id).execute(&db).await.unwrap();

    planner::fire_due(&db, Utc::now() + Duration::minutes(2))
        .await
        .unwrap();
    triage::run_tier0(&db, Utc::now()).await.unwrap();
    age_signals(&app).await;

    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": "Dry on Sunday", "body_md": "No rain expected.", "why": "You asked.",
                    "importance": 30, "urgency": "whenever" }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let prompt = app.model.calls().await[0].text();
    assert!(prompt.contains("Check whether it will rain on Sunday"));
    assert!(prompt.contains("The user asked you to do this at this time."));
    assert!(!prompt.contains("An entry"));
    let (decision, note): (String, Option<String>) =
        sqlx::query_as("SELECT decision, decision_note FROM cards")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((decision.as_str(), note), ("notify", None));

    // The other thing gets its own look, judged as usual: at night, held.
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": "An entry", "body_md": "Something.", "why": "It came in.",
                    "importance": 80, "urgency": "now" }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let decisions: Vec<String> =
        sqlx::query_scalar("SELECT decision FROM cards ORDER BY created_at")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(decisions, vec!["notify", "digest"]);
}

/// Something that has been pending for a while.
async fn open_a_loop(app: &TestApp) {
    open_a_loop_named(app, "l1", "Quote from the roofer").await;
}

async fn open_a_loop_named(app: &TestApp, id: &str, title: &str) {
    sqlx::query("INSERT INTO open_loops (id, user_id, kind, title, created_by, created_at) VALUES (?, ?, 'waiting_on', ?, 'user', '2020-01-01T00:00:00.000Z')")
        .bind(id).bind(&app.user_id).bind(title).execute(&app.state.db).await.unwrap();
}

async fn set_proactivity(app: &TestApp, proactivity: &str) {
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &json!({ "proactivity": proactivity }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_floor_makes_the_selu_look_around_after_quiet_waking_hours() {
    assert_eq!(look_around_after_hours("eager"), Some(3));
    assert_eq!(look_around_after_hours("balanced"), Some(6));
    assert_eq!(look_around_after_hours("quiet"), None);

    let app = test_app().await;
    let db = app.state.db.clone();
    let tz = chrono_tz::UTC;
    let morning = chrono::TimeZone::with_ymd_and_hms(&Utc, 2030, 5, 6, 8, 0, 0).unwrap();
    // Nothing pending, nothing ahead: nothing to look around at.
    assert!(
        !plan_look_around(&db, &app.user_id, tz, morning)
            .await
            .unwrap()
    );
    open_a_loop(&app).await;
    // Not at night.
    let night = morning - Duration::hours(6);
    assert!(
        !plan_look_around(&db, &app.user_id, tz, night)
            .await
            .unwrap()
    );
    // By day: once, then not again for six hours.
    assert!(
        plan_look_around(&db, &app.user_id, tz, morning)
            .await
            .unwrap()
    );
    let at = |hours: i64| morning + Duration::hours(hours) + Duration::minutes(1);
    assert!(
        !plan_look_around(&db, &app.user_id, tz, at(5))
            .await
            .unwrap()
    );
    assert!(
        plan_look_around(&db, &app.user_id, tz, at(6))
            .await
            .unwrap()
    );
    // An eager Selu looks sooner; a quiet one never does.
    assert!(
        !plan_look_around(&db, &app.user_id, tz, at(9))
            .await
            .unwrap()
    );
    set_proactivity(&app, "eager").await;
    assert!(
        plan_look_around(&db, &app.user_id, tz, at(10))
            .await
            .unwrap()
    );
    set_proactivity(&app, "quiet").await;
    assert!(
        !plan_look_around(&db, &app.user_id, tz, at(30))
            .await
            .unwrap()
    );

    // A look that happened for any reason counts.
    let busy = test_app().await;
    open_a_loop(&busy).await;
    let thread: String = {
        let pipe = crate::proactive::deliberate::home_pipe(&busy.state.db, &busy.user_id)
            .await
            .unwrap();
        crate::agents::thread::find_or_create_singleton_thread(
            &busy.state.db,
            &pipe,
            &busy.user_id,
            "notebook",
        )
        .await
        .unwrap()
    };
    let recent = to_rfc3339_utc(Utc::now() - Duration::hours(1));
    sqlx::query("INSERT INTO conversation_runs (id, thread_id, user_id, client_message_id, status, mode, created_at) VALUES ('r1', ?, ?, 'c1', 'completed', 'proactive', ?)")
        .bind(&thread).bind(&busy.user_id).bind(&recent).execute(&busy.state.db).await.unwrap();
    set_local_hour(&busy, 12).await;
    let tz = user_time_zone(&busy.state.db, &busy.user_id).await;
    assert!(
        !plan_look_around(&busy.state.db, &busy.user_id, tz, Utc::now())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_look_around_is_shown_what_is_pending_and_cannot_make_a_briefing() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let db = app.state.db.clone();
    open_a_loop(&app).await;
    let tz = user_time_zone(&db, &app.user_id).await;
    assert!(
        plan_look_around(&db, &app.user_id, tz, Utc::now())
            .await
            .unwrap()
    );
    planner::fire_due(&db, Utc::now()).await.unwrap();
    triage::run_tier0(&db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(
            STAY_QUIET,
            json!({ "reason": "the quote is not overdue yet" }),
        )
        .await;
    let run_id = run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let prompt = app.model.calls().await[0].text();
    assert!(prompt.contains("waiting_on · Quote from the roofer"));
    assert!(prompt.contains("Nothing new made you look for a while."));
    assert!(!prompt.contains("`briefing`"));
    let trigger: String =
        sqlx::query_scalar(r#"SELECT "trigger" FROM conversation_runs WHERE id = ?"#)
            .bind(&run_id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(trigger, "wakeup");
}

/// A pending point is put before a look the Selu takes by itself once: the
/// look may make a card of it, and no later look is shown it again.
#[tokio::test]
async fn what_is_pending_is_put_before_a_look_of_the_selus_own_once_and_not_again() {
    let app = test_app().await;
    set_local_hour(&app, 10).await;
    let db = app.state.db.clone();
    open_a_loop(&app).await;
    let tz = user_time_zone(&db, &app.user_id).await;
    let look_around = |at: chrono::DateTime<Utc>| {
        let (app, db) = (&app, db.clone());
        async move {
            let planned = plan_look_around(&db, &app.user_id, tz, at).await.unwrap();
            if !planned {
                return None;
            }
            planner::fire_due(&db, at).await.unwrap();
            triage::run_tier0(&db, at).await.unwrap();
            age_signals(app).await;
            let before = app.model.calls().await.len();
            app.model
                .push_tool_call(
                    crate::proactive::tools::PROPOSE_CARD,
                    json!({
                        "kind": "heads_up", "title": "Still open",
                        "body_md": "You are still waiting for something.",
                        "why": "It has been open for a while.",
                        "importance": 30, "urgency": "whenever"
                    }),
                )
                .await;
            run_for_user(&app.state, &app.user_id)
                .await
                .unwrap()
                .unwrap();
            // What this look was handed; the notebook before it also holds
            // what earlier looks were handed.
            let call = app.model.calls().await[before].clone();
            Some(call.messages.last().unwrap().content.as_text().to_string())
        }
    };
    let considered = |id: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT considered_at FROM open_loops WHERE id = ?",
            )
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };

    // The first look is shown the point, and told that this is its moment.
    let now = Utc::now();
    let first = look_around(now).await.expect("a look around");
    assert!(first.contains("waiting_on · Quote from the roofer"));
    assert!(first.contains(crate::proactive::deliberate::PENDING_ONCE.trim_end()));
    assert!(considered("l1").await.is_some());
    let cards: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cards WHERE user_id = ?")
        .bind(&app.user_id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(cards, 1);

    // With nothing else pending, no later look is planned for it …
    let later = now + Duration::hours(7);
    assert!(look_around(later).await.is_none());
    // … and a look that something else brings about is not shown it again.
    open_a_loop_named(&app, "l2", "Answer from the landlord").await;
    let second = look_around(later).await.expect("a look around");
    assert!(second.contains("waiting_on · Answer from the landlord"));
    assert!(!second.contains("Quote from the roofer"), "{second}");
    assert!(considered("l2").await.is_some());

    // It is still open, and the chat still reads it when asked what is open.
    let open = open_loops::list(&db, &app.user_id, 10).await.unwrap();
    assert_eq!(open.len(), 2);
}

/// The onboarding on the phone ends with "if there is something worth
/// telling you, it will be waiting": the server takes one look when a newly
/// connected phone has shown what it shares, and decides as always.
#[tokio::test]
async fn a_newly_connected_phone_gets_one_first_look_through_the_normal_path() {
    use crate::devices::sync::{self, SyncRequest};
    use crate::providers::contract::tests::phone_descriptor;

    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let db = app.state.db.clone();
    let device = pair_phone(&app, "push-token").await;
    let upload = |value: Value| serde_json::from_value::<SyncRequest>(value).unwrap();
    let first_looks = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM wakeups WHERE kind = ?")
            .bind(KIND_FIRST_LOOK)
            .fetch_one(&db)
            .await
            .unwrap()
    };

    // Saying what it can share is not sharing anything yet.
    sync::handle(
        &db,
        &app.user_id,
        &device,
        upload(json!({ "seq": 1, "connectors_hash": "h1", "descriptors": [phone_descriptor()] })),
    )
    .await
    .unwrap();
    assert_eq!(first_looks().await, 0);

    // The first upload with everything in it plans the look — once.
    let start = Utc::now() + Duration::hours(5);
    let calendar = |seq: i64| {
        upload(json!({
            "seq": seq, "connectors_hash": "h1",
            "context": { "calendar": { "mode": "full", "upsert": [ {
                "id": "a", "title": "Dinner with Anna",
                "start": to_rfc3339_utc(start), "end": to_rfc3339_utc(start + Duration::hours(2))
            } ] } }
        }))
    };
    sync::handle(&db, &app.user_id, &device, calendar(2))
        .await
        .unwrap();
    sync::handle(&db, &app.user_id, &device, calendar(3))
        .await
        .unwrap();
    assert_eq!(first_looks().await, 1);
    let (reason, created_by): (String, String) =
        sqlx::query_as("SELECT reason, created_by FROM wakeups WHERE kind = ?")
            .bind(KIND_FIRST_LOOK)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(created_by, "planner");
    assert_eq!(
        reason,
        crate::i18n::t(
            &crate::i18n::user_language(&db, &app.user_id).await,
            crate::i18n::wakeup::FIRST_LOOK
        )
    );
    // It counts as a look: the floor does not add one on top.
    let tz = user_time_zone(&db, &app.user_id).await;
    assert!(
        !plan_look_around(&db, &app.user_id, tz, Utc::now())
            .await
            .unwrap()
    );

    // The normal path: a wake-up becomes a signal, the signal a look, and
    // the look tells or stays quiet. Here it tells — an ordinary card.
    planner::fire_due(&db, Utc::now()).await.unwrap();
    triage::run_tier0(&db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({
                "title": "Dinner with Anna tonight",
                "body_md": "It is the one thing in your calendar today.",
                "why": "You just connected your phone.",
                "topic_key": "event:dinner-anna",
                "importance": 50, "urgency": "today"
            }),
        )
        .await;
    let run_id = run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .expect("the first look");
    let prompt = app.model.calls().await[0].text();
    assert!(prompt.contains("just connected their phone"), "{prompt}");
    assert!(prompt.contains("Dinner with Anna"), "{prompt}");
    assert!(!prompt.contains("`briefing`"), "{prompt}");
    let (kind, card_run): (String, String) = sqlx::query_as("SELECT kind, run_id FROM cards")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(card_run, run_id);
    assert_ne!(kind, "briefing");

    // A second phone gets its own look; the first never gets another.
    let second = pair_phone(&app, "push-token-2").await;
    sync::handle(&db, &app.user_id, &second, calendar(1))
        .await
        .unwrap();
    sync::handle(&db, &app.user_id, &device, calendar(9))
        .await
        .unwrap();
    assert_eq!(first_looks().await, 2);
}

#[tokio::test]
async fn a_first_look_with_nothing_worth_telling_stays_quiet() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let db = app.state.db.clone();
    let device = pair_phone(&app, "push-token").await;
    assert!(
        plan_first_look(&db, &app.user_id, &device, Utc::now())
            .await
            .unwrap()
    );
    assert!(
        !plan_first_look(&db, &app.user_id, &device, Utc::now())
            .await
            .unwrap()
    );
    planner::fire_due(&db, Utc::now()).await.unwrap();
    triage::run_tier0(&db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(STAY_QUIET, json!({ "reason": "nothing in the next days" }))
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .expect("the first look");
    let cards: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cards")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(cards, 0);
}
