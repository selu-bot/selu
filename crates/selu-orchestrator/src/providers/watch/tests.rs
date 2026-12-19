//! Skills on the contract, end to end without Docker: fixture skills from
//! `tests/fixtures/skills/`, their tools answered by an in-process stand-in.
//! Every name of a fixture is read from its own files.

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::proactive::open_loops::{self, NewLoop};
use crate::proactive::test_support::{Fixture, TestApp, install_fixture, test_app};
use crate::proactive::watching::{self, SourceChange};
use crate::providers::contract::codes;

/// What the tick does for watching, without waiting for spawned polls.
async fn tick(app: &TestApp, now: DateTime<Utc>) -> Vec<PollReport> {
    reconcile(&app.state).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();
    let now_text = to_rfc3339_utc(now);
    let due: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM sources WHERE mode = 'watch' AND enabled = 1 AND stopped_by_user = 0
           AND next_poll_at IS NOT NULL AND next_poll_at <= ? ORDER BY id",
    )
    .bind(now_text)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    let mut reports = Vec::new();
    for source_id in due {
        reports.push(poll(&app.state, &source_id, now).await.unwrap());
    }
    reports
}

async fn source_field(app: &TestApp, source_id: &str, column: &str) -> Option<String> {
    // `column` is a literal of this file.
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT CAST({column} AS TEXT) FROM sources WHERE id = ?"
    )))
    .bind(source_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap()
}

fn booking(id: &str, text: &str) -> Value {
    json!({
        "booking_id": id,
        "text": text,
        "category": "household",
        "booked_at": "2026-12-01T08:00:00Z",
        "value_date": "2026-12-03",
        "invoice_no": format!("INV-{id}"),
        "weight": "high",
        "counterparty": { "name": "Mira Okafor", "email": "mira@example.org" },
    })
}

async fn ledger(app: &TestApp) -> (Fixture, String, String) {
    let fixture = install_fixture(app, "ledger").await;
    let tool = fixture.text("/watchers/0/tool");
    let watcher = fixture.text("/watchers/0/id");
    (fixture, tool, watcher)
}

#[tokio::test]
async fn a_set_up_skill_is_watched_with_no_user_action() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    let now = Utc::now();

    // Installed but not set up: known, nothing watched, nothing called.
    assert!(tick(&app, now).await.is_empty());
    assert!(fixture.source_id(&app, &watcher).await.is_none());
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    assert_eq!(listed["watching"][0]["provider"]["id"], fixture.provider_id);
    assert_eq!(listed["watching"][0]["provider"]["status"], "ok");
    assert_eq!(listed["watching"][0]["items"], json!([]));
    // What it could watch is already named, in the user's language, and the
    // one thing to say about it is a sentence.
    let provider = &listed["watching"][0]["provider"];
    assert_eq!(
        provider["declared"],
        json!([{ "id": watcher, "name": fixture.text("/watchers/0/label/en") }])
    );
    assert_eq!(provider["problem"]["code"], "not_set_up");
    assert_eq!(
        provider["problem"]["message"],
        "Not set up yet. Once it is, I can keep an eye on things here."
    );
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    let german = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    let provider = &german["watching"][0]["provider"];
    assert_eq!(
        provider["declared"][0]["name"],
        fixture.text("/watchers/0/label/de")
    );
    assert_eq!(
        provider["problem"]["message"],
        "Noch nicht eingerichtet. Danach kann ich hier für dich aufpassen."
    );
    sqlx::query("UPDATE users SET language = 'en' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();

    // Set up: watched from the next tick on, at the pace core chose. The
    // first look only takes stock: what is there already is not news.
    fixture.set_up(&app).await;
    fixture
        .fake
        .respond(
            &tool,
            json!({ "bookings": [booking("b-0", "Rent November")], "newest": "b-0" }),
        )
        .await;
    let first = now;
    let reports = tick(&app, first).await;
    assert_eq!(
        reports,
        vec![PollReport {
            items: 1,
            new: 0,
            ..PollReport::default()
        }]
    );
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    assert_eq!(
        source_field(&app, &source_id, "pace").await.unwrap(),
        "slow"
    );
    // It is kept as known and left out, with its own reason: not judged,
    // not told, and not something a briefing counts.
    let known: Vec<(String, Option<i64>, Option<String>)> =
        sqlx::query_as("SELECT status, tier, reason FROM signals WHERE source_id = ?")
            .bind(&source_id)
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        known,
        vec![(
            "dropped".to_string(),
            Some(0),
            Some(ingest::ALREADY_THERE.to_string())
        )]
    );
    crate::proactive::triage::run_tier0(&app.state.db, first)
        .await
        .unwrap();
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM signals WHERE source_id = ? AND status IN ('new', 'held', 'escalated')",
    )
    .bind(&source_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(waiting, 0);
    // Nor does the day's "looked through" line count it as having come in.
    assert!(
        !crate::activity::note_looked(&app.state, &app.user_id, chrono_tz::UTC, first)
            .await
            .unwrap()
    );

    // From the second look on, what is new is news.
    fixture
        .fake
        .respond(
            &tool,
            json!({ "bookings": [booking("b-1", "Rent December"), booking("b-2", "Water")], "newest": "b-2" }),
        )
        .await;
    let now = first + Duration::hours(2);
    let reports = tick(&app, now).await;
    assert_eq!(
        reports,
        vec![PollReport {
            items: 2,
            new: 2,
            ..PollReport::default()
        }]
    );

    // The calls ran as the user: their credentials, nothing in the cursor
    // at first, then what the first look gave.
    let calls = fixture.fake.calls_of(&tool).await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].args, json!({ "after": "b-0" }));
    assert_eq!(calls[0].args, json!({}));
    assert_eq!(
        calls[0].config[fixture.capability_id.as_str()]
            .as_object()
            .map(|c| c.len())
            .or(calls[0].config.as_object().map(|c| c.len())),
        Some(1)
    );

    // The signal carries the envelope the kind declared.
    let (kind, title, people, refs, topic, importance, payload): (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT kind, title, people_json, refs_json, topic_text, hint_importance, payload_json
             FROM signals WHERE source_id = ? AND status != 'dropped' ORDER BY title LIMIT 1",
    )
    .bind(&source_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(kind, fixture.kind(0));
    assert_eq!(title, "Mira Okafor: Rent December");
    let people: Value = serde_json::from_str(&people).unwrap();
    // Nobody the user knows: remembered as reported, not taken for firm.
    assert_eq!(people[0]["match"], "unconfirmed");
    assert_eq!(people[0]["name"], "Mira Okafor");
    assert_eq!(people[0]["role"], "from");
    assert_eq!(
        serde_json::from_str::<Value>(&refs).unwrap(),
        json!([format!("{}:INV-b-1", fixture.provider_id)])
    );
    assert_eq!(topic, "Rent December · household");
    assert_eq!(importance, "high");
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["times"][0]["role"], "due");
    assert_eq!(payload["item"]["booking_id"], "b-1");

    // The next poll hands the cursor back, and what is known is not new.
    let later = now + Duration::hours(2);
    let reports = tick(&app, later).await;
    assert_eq!(
        reports,
        vec![PollReport {
            items: 2,
            new: 0,
            ..PollReport::default()
        }]
    );
    let calls = fixture.fake.calls_of(&tool).await;
    assert_eq!(calls[2].args, json!({ "after": "b-2" }));
    let signals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals WHERE source_id = ?")
        .bind(&source_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(signals, 3);

    // Each poll is a job that finished.
    let jobs: Vec<(String,)> =
        sqlx::query_as("SELECT status FROM jobs WHERE kind = ? AND resource_id = ?")
            .bind(JOB_KIND)
            .bind(&source_id)
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(jobs.len(), 3);
    assert!(
        jobs.iter().all(|(status,)| status == "succeeded"),
        "{jobs:?}"
    );
}

#[tokio::test]
async fn an_open_loop_makes_it_fast_and_closing_it_lets_it_fall_back() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    let now = Utc::now();
    tick(&app, now).await;
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    let min: i64 = fixture.declared["watchers"][0]["min_interval_s"]
        .as_i64()
        .unwrap();
    let max: i64 = fixture.declared["watchers"][0]["max_interval_s"]
        .as_i64()
        .unwrap();
    assert_eq!(
        source_field(&app, &source_id, "pace").await.unwrap(),
        "slow"
    );
    assert_eq!(
        source_field(&app, &source_id, "poll_every_s")
            .await
            .unwrap(),
        max.to_string()
    );

    // The Selu is told what it can keep an eye on, and names it for a loop.
    let language = "en";
    let watchable = watching::watchable(&app.state.db, &app.user_id, language)
        .await
        .unwrap();
    assert_eq!(watchable.len(), 1);
    assert!(
        watching::watchable_lines(&watchable)
            .starts_with(&format!("- W1 · {}", fixture.text("/label/en")))
    );
    let (loop_id, _) = open_loops::add(
        &app.state.db,
        &app.user_id,
        &NewLoop {
            kind: "waiting_on".into(),
            title: "the deposit coming back".into(),
            ..NewLoop::default()
        },
    )
    .await
    .unwrap();
    let added = watching::need_for_loop(
        &app.state.db,
        &app.user_id,
        &loop_id,
        "the deposit coming back",
        &watchable,
        &["W1".to_string()],
        true,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(added, 1);

    let reports = tick(&app, now + Duration::seconds(1)).await;
    assert_eq!(
        source_field(&app, &source_id, "pace").await.unwrap(),
        "fast"
    );
    assert_eq!(
        source_field(&app, &source_id, "poll_every_s")
            .await
            .unwrap(),
        min.to_string()
    );
    // The faster pace takes effect well before the old wait is over.
    let next = source_field(&app, &source_id, "next_poll_at")
        .await
        .unwrap();
    assert!(
        next <= to_rfc3339_utc(now + Duration::seconds(min + 2)),
        "{next}"
    );
    assert!(reports.is_empty());
    // "What I watch" says why.
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    let item = &listed["watching"][0]["items"][0];
    assert_eq!(item["pace"], "fast");
    assert_eq!(item["state"], "watching");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("the deposit coming back"),
        "{item}"
    );

    // Closing the loop ends the need.
    assert!(
        open_loops::close(&app.state.db, &app.user_id, &loop_id, "done")
            .await
            .unwrap()
    );
    tick(&app, now + Duration::seconds(2)).await;
    assert_eq!(
        source_field(&app, &source_id, "pace").await.unwrap(),
        "slow"
    );
    let needs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_needs")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(needs, 0);
}

#[tokio::test]
async fn a_quiet_selu_rests_and_what_the_user_stopped_is_never_polled() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    let now = Utc::now();
    tick(&app, now).await;
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    assert_eq!(fixture.fake.calls().await.len(), 1);

    // Quiet: it rests — one look before the day starts, no interval.
    let mut persona = crate::persona::load_or_default(&app.state.db, &app.user_id).await;
    persona.proactivity = "quiet".into();
    sqlx::query(
        "INSERT INTO selu_persona (user_id, proactivity) VALUES (?, 'quiet')
         ON CONFLICT(user_id) DO UPDATE SET proactivity = 'quiet'",
    )
    .bind(&app.user_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    assert!(tick(&app, now + Duration::minutes(1)).await.is_empty());
    assert_eq!(
        source_field(&app, &source_id, "pace").await.unwrap(),
        "rest"
    );
    assert_eq!(source_field(&app, &source_id, "poll_every_s").await, None);
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    assert_eq!(listed["watching"][0]["items"][0]["state"], "resting");

    // Eager again, then stopped by the user: never polled, whatever is due.
    sqlx::query("UPDATE selu_persona SET proactivity = 'eager' WHERE user_id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    let changed = watching::change_source(
        &app.state.db,
        &app.user_id,
        &source_id,
        SourceChange {
            stopped: Some(true),
            only_on_my_machine: None,
        },
        now,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(changed["state"], "stopped");
    assert_eq!(changed["stopped_by_user"], true);
    let far = now + Duration::days(3);
    assert!(tick(&app, far).await.is_empty());
    assert_eq!(poll_due(&app.state, far).await.unwrap(), 0);
    assert_eq!(
        poll(&app.state, &source_id, far).await.unwrap(),
        PollReport::default()
    );
    assert_eq!(fixture.fake.calls().await.len(), 1);
    // Neither the Selu nor a loop can start it again.
    let watchable = watching::watchable(&app.state.db, &app.user_id, "en")
        .await
        .unwrap();
    assert!(watchable.is_empty());
    assert!(
        !watching::add_need(
            &app.state.db,
            &app.user_id,
            &watching::NewNeed {
                source_id: &source_id,
                pace: watching::Pace::Fast,
                reason: "because",
                reference: None,
                until: None,
            },
        )
        .await
        .unwrap()
    );

    // The user starts it: polled again.
    watching::change_source(
        &app.state.db,
        &app.user_id,
        &source_id,
        SourceChange {
            stopped: Some(false),
            only_on_my_machine: Some(true),
        },
        far,
    )
    .await
    .unwrap()
    .unwrap();
    let reports = tick(&app, far + Duration::days(1)).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(fixture.fake.calls().await.len(), 2);
    let listed = watching::list(&app.state.db, &app.user_id, far)
        .await
        .unwrap();
    assert_eq!(
        listed["watching"][0]["items"][0]["only_on_my_machine"],
        true
    );
    let _ = persona;
}

#[tokio::test]
async fn three_failures_in_a_row_pause_it_with_a_stable_code() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    fixture.fake.fail_next(&tool, 3).await;
    let now = Utc::now();
    reconcile(&app.state).await.unwrap();
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();

    for strike in 1..=2 {
        let report = poll(&app.state, &source_id, now).await.unwrap();
        assert_eq!(report.error, Some(errors::TOOL_FAILED));
        assert_eq!(
            source_field(&app, &source_id, "failures").await.unwrap(),
            strike.to_string()
        );
        assert_eq!(source_field(&app, &source_id, "paused_until").await, None);
    }
    poll(&app.state, &source_id, now).await.unwrap();
    assert!(
        source_field(&app, &source_id, "paused_until")
            .await
            .is_some()
    );
    assert_eq!(
        source_field(&app, &source_id, "last_error").await.unwrap(),
        errors::TOOL_FAILED
    );
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    let item = &listed["watching"][0]["items"][0];
    assert_eq!(item["state"], "paused");
    assert_eq!(item["problem"]["code"], errors::TOOL_FAILED);
    // What the user reads is a sentence, and what the tool said is not in it.
    let message = item["problem"]["message"].as_str().unwrap();
    assert!(
        !message.is_empty() && !message.contains("fake"),
        "{message}"
    );
    // Nothing is due while it is paused.
    assert!(tick(&app, now + Duration::hours(1)).await.is_empty());

    // After the pause it is tried again; working clears the strikes.
    let reports = tick(&app, now + Duration::hours(7)).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].error, None);
    assert_eq!(
        source_field(&app, &source_id, "failures").await.unwrap(),
        "0"
    );
    assert_eq!(source_field(&app, &source_id, "last_error").await, None);

    // A result that is not what was declared has its own code.
    fixture
        .fake
        .respond_once(&tool, json!({ "something": "else" }))
        .await;
    let report = poll(&app.state, &source_id, now + Duration::hours(8))
        .await
        .unwrap();
    assert_eq!(report.error, Some(errors::BAD_RESULT));
    // A tool the user blocked is not called at all.
    crate::permissions::tool_policy::set_policies(
        &app.state.db,
        &app.user_id,
        &[(
            fixture.capability_id.clone(),
            tool.clone(),
            crate::permissions::tool_policy::ToolPolicy::Block,
        )],
    )
    .await
    .unwrap();
    let before = fixture.fake.calls().await.len();
    let report = poll(&app.state, &source_id, now + Duration::hours(9))
        .await
        .unwrap();
    assert_eq!(report.error, Some(errors::BLOCKED));
    assert_eq!(fixture.fake.calls().await.len(), before);
}

#[test]
fn a_failed_call_is_told_apart_by_where_it_stopped_never_by_its_text() {
    use crate::capabilities::failure::{CallStage, at};
    let said = || anyhow::anyhow!("the tool quoted a private letter");
    for (stage, cause) in [
        (CallStage::Start, "start_failed"),
        (CallStage::Busy, "busy"),
        (CallStage::ToolError, "tool_error"),
        (CallStage::NotText, "not_json"),
        (
            CallStage::Transport(tonic::Code::Unavailable),
            "call_failed.unavailable",
        ),
        (
            CallStage::Transport(tonic::Code::DeadlineExceeded),
            "call_failed.deadline_exceeded",
        ),
    ] {
        let found = cause_of_call(&at(stage, said()));
        assert_eq!(found, cause);
        assert!(!found.contains("letter"));
    }
    // An error nobody marked stopped before a container was asked for.
    assert_eq!(cause_of_call(&said()), causes::START_FAILED);
    // Core's own watches have their cases too.
    use crate::providers::core::{CoreError, fetch::FetchError};
    assert_eq!(
        core_failure(CoreError::Fetch(FetchError::Unreachable)),
        Failure::new(errors::TOOL_FAILED, causes::UNREACHABLE)
    );
    assert_eq!(
        core_failure(CoreError::NotReadable),
        Failure::new(errors::BAD_RESULT, causes::NOT_READABLE)
    );
    // What needs the user is its own case and cannot be cured by a look.
    assert!(!can_try_again(errors::NOT_SET_UP) && !can_try_again(errors::BLOCKED));
    assert!(can_try_again(errors::TOOL_FAILED) && can_try_again(errors::NOT_INSTALLED));
}

#[tokio::test]
async fn a_failed_poll_records_which_case_it_was_since_when_and_how_often() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    let now = Utc::now();
    reconcile(&app.state).await.unwrap();
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();

    // The tool answers with an error.
    fixture.fake.fail_next(&tool, 1).await;
    let report = poll(&app.state, &source_id, now).await.unwrap();
    assert_eq!(report.error, Some(errors::TOOL_FAILED));
    assert_eq!(report.cause.as_deref(), Some(causes::TOOL_ERROR));
    let first = source_field(&app, &source_id, "first_failed_at")
        .await
        .unwrap();
    assert_eq!(first, to_rfc3339_utc(now));

    // The answer has no list where the declaration says the items are.
    fixture
        .fake
        .respond_once(&tool, json!({ "something": "else" }))
        .await;
    let later = now + Duration::minutes(40);
    let report = poll(&app.state, &source_id, later).await.unwrap();
    assert_eq!(report.error, Some(errors::BAD_RESULT));
    assert_eq!(report.cause.as_deref(), Some(causes::ITEMS_MISSING));
    assert_eq!(
        source_field(&app, &source_id, "last_error_cause")
            .await
            .unwrap(),
        causes::ITEMS_MISSING
    );
    // Since when stays the first time; the last time and the count move on.
    assert_eq!(
        source_field(&app, &source_id, "first_failed_at")
            .await
            .unwrap(),
        first
    );
    assert_eq!(
        source_field(&app, &source_id, "last_failed_at")
            .await
            .unwrap(),
        to_rfc3339_utc(later)
    );
    assert_eq!(
        source_field(&app, &source_id, "failed_polls")
            .await
            .unwrap(),
        "2"
    );

    // Whoever looks after this Selu finds it, with the case and no text.
    let checks = watching::failing_checks(&app.state.db, "en", later)
        .await
        .unwrap();
    let check = &checks["checks"][0];
    assert_eq!(checks["checks"].as_array().unwrap().len(), 1);
    assert_eq!(check["id"], source_id);
    assert_eq!(check["code"], errors::BAD_RESULT);
    assert_eq!(check["cause"], causes::ITEMS_MISSING);
    assert_eq!(check["tool"], tool);
    assert_eq!(check["watch"], watcher);
    assert_eq!(check["provider"]["id"], fixture.provider_id);
    assert_eq!(check["failed_count"], 2);
    assert_eq!(check["in_a_row"], 2);
    assert_eq!(check["first_failed_at"], first);
    // What the tool said is nowhere: not on the row, not in the job.
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT COALESCE(error_json, '') FROM jobs WHERE kind = 'watch_poll' AND status = 'failed'",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(kept.len(), 2);
    assert!(kept[0].contains("\"cause\"") && kept[0].contains("duration_ms"));
    let everything = format!("{checks} {kept:?}");
    assert!(!everything.contains("told to fail"), "{everything}");

    // A look that works forgets all of it.
    let report = poll(&app.state, &source_id, later + Duration::minutes(40))
        .await
        .unwrap();
    assert_eq!(report.error, None);
    for column in ["last_error_cause", "first_failed_at", "last_failed_at"] {
        assert_eq!(source_field(&app, &source_id, column).await, None);
    }
    assert_eq!(
        source_field(&app, &source_id, "failed_polls")
            .await
            .unwrap(),
        "0"
    );
    let checks = watching::failing_checks(&app.state.db, "en", later)
        .await
        .unwrap();
    assert!(checks["checks"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn trying_again_ends_the_rest_and_looks_once_now() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    let now = Utc::now();
    reconcile(&app.state).await.unwrap();
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();
    let wait = std::time::Duration::from_secs(20);
    let row = || async {
        watching::item(&app.state.db, &source_id, "en", Utc::now())
            .await
            .unwrap()
            .unwrap()
    };
    let rest = || async {
        fixture.fake.fail_next(&tool, 3).await;
        for _ in 0..3 {
            poll(&app.state, &source_id, Utc::now()).await.unwrap();
        }
        let item = row().await;
        assert_eq!(item["state"], "paused");
        item
    };

    // Nothing is wrong: asking is harmless and looks once.
    let calls = fixture.fake.calls().await.len();
    assert_eq!(
        try_again(&app.state, &app.user_id, &source_id, wait)
            .await
            .unwrap(),
        TryAgain::Looked
    );
    assert_eq!(fixture.fake.calls().await.len(), calls + 1);
    assert!(row().await["problem"].is_null());

    // It rests after three failures, and the row says what can be done.
    let item = rest().await;
    assert_eq!(item["problem"]["can_retry"], true);
    assert_eq!(item["problem"]["retrying"], false);
    let since = item["problem"]["since"].as_str().unwrap().to_string();
    let next_try = item["problem"]["next_try_at"].as_str().unwrap();
    assert_eq!(
        Some(next_try.to_string()),
        source_field(&app, &source_id, "paused_until").await
    );

    // Somebody else's row is not theirs to try.
    assert_eq!(
        try_again(&app.state, "someone-else", &source_id, wait)
            .await
            .unwrap(),
        TryAgain::Gone
    );
    assert_eq!(row().await["state"], "paused");

    // Trying again looks now; it works, and the sentence is gone.
    assert_eq!(
        try_again(&app.state, &app.user_id, &source_id, wait)
            .await
            .unwrap(),
        TryAgain::Looked
    );
    let item = row().await;
    assert!(item["problem"].is_null(), "{item}");
    assert_ne!(item["state"], "paused");
    assert_eq!(source_field(&app, &source_id, "paused_until").await, None);

    // The cause is still there: the sentence stays, since when it failed
    // too, and it backs off instead of resting for hours again.
    let item = rest().await;
    let since_again = item["problem"]["since"].as_str().unwrap().to_string();
    assert_ne!(since_again, since);
    fixture.fake.fail_next(&tool, 1).await;
    try_again(&app.state, &app.user_id, &source_id, wait)
        .await
        .unwrap();
    let item = row().await;
    assert_eq!(item["problem"]["code"], errors::TOOL_FAILED);
    assert_eq!(item["problem"]["since"], since_again);
    assert_eq!(item["problem"]["retrying"], false);
    assert_ne!(item["state"], "paused");
    assert_eq!(
        source_field(&app, &source_id, "failures").await.unwrap(),
        "1"
    );
    assert_eq!(
        source_field(&app, &source_id, "failed_polls")
            .await
            .unwrap(),
        "4"
    );

    // A look that is running shows on the row, and is not started twice.
    let job = JobService::new(app.state.db.clone());
    let actor = JobActor::new(&app.user_id, false);
    let running = job
        .create(
            actor,
            NewJob {
                owner_user_id: Some(&app.user_id),
                kind: JOB_KIND,
                resource_id: &source_id,
                idempotency_key: None,
                message_code: None,
            },
        )
        .await
        .unwrap()
        .job
        .id;
    job.update(
        actor,
        &running,
        JobUpdate {
            status: JobStatus::Running,
            message_code: None,
        },
    )
    .await
    .unwrap();
    let item = row().await;
    assert_eq!(item["problem"]["retrying"], true);
    assert!(item["problem"]["next_try_at"].is_null());
    let calls = fixture.fake.calls().await.len();
    try_again(
        &app.state,
        &app.user_id,
        &source_id,
        std::time::Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert_eq!(fixture.fake.calls().await.len(), calls);
    job.fail(actor, &running, json!({ "code": "tool_failed" }))
        .await
        .unwrap();

    // What the user has to put right first is not cured by a look.
    crate::permissions::tool_policy::set_policies(
        &app.state.db,
        &app.user_id,
        &[(
            fixture.capability_id.clone(),
            tool.clone(),
            crate::permissions::tool_policy::ToolPolicy::Block,
        )],
    )
    .await
    .unwrap();
    poll(&app.state, &source_id, Utc::now()).await.unwrap();
    let item = row().await;
    assert_eq!(item["problem"]["code"], errors::BLOCKED);
    assert_eq!(item["problem"]["can_retry"], false);
    assert!(item["problem"]["next_try_at"].is_null());
    assert_eq!(
        try_again(&app.state, &app.user_id, &source_id, wait)
            .await
            .unwrap(),
        TryAgain::NotPossible
    );

    // Nor is something the user stopped.
    watching::change_source(
        &app.state.db,
        &app.user_id,
        &source_id,
        SourceChange {
            stopped: Some(true),
            ..SourceChange::default()
        },
        Utc::now(),
    )
    .await
    .unwrap();
    assert_eq!(
        try_again(&app.state, &app.user_id, &source_id, wait)
            .await
            .unwrap(),
        TryAgain::NotPossible
    );
}

#[tokio::test]
async fn a_source_that_floods_is_held_for_the_briefing() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.looked_before(&app).await;
    let many: Vec<Value> = (0..HOURLY_CEILING + 15)
        .map(|n| booking(&format!("b-{n}"), "Coffee"))
        .collect();
    fixture
        .fake
        .respond(&tool, json!({ "bookings": many }))
        .await;
    let now = Utc::now();
    let reports = tick(&app, now).await;
    assert_eq!(reports[0].new as i64, HOURLY_CEILING + 15);
    assert_eq!(reports[0].held_back, 15);
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    let held: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM signals WHERE source_id = ? AND status = 'held' AND tier = 0",
    )
    .bind(&source_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(held, 15);
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    assert_eq!(listed["watching"][0]["items"][0]["state"], "busy");
    assert_eq!(listed["watching"][0]["items"][0]["very_busy"], true);
}

#[tokio::test]
async fn a_contract_from_the_future_installs_and_its_tools_keep_working() {
    let app = test_app().await;
    let fixture = install_fixture(&app, "from-the-future").await;
    let now = Utc::now();
    assert!(tick(&app, now).await.is_empty());

    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    let provider = &listed["watching"][0]["provider"];
    assert_eq!(provider["id"], fixture.provider_id);
    assert_eq!(provider["status"], "ignored");
    assert_eq!(provider["needs_newer_selu"], true);
    assert_eq!(provider["problem"]["code"], "needs_newer_selu");
    assert_eq!(
        provider["problem"]["message"],
        "Needs a newer Selu to watch things for you."
    );
    assert_eq!(
        provider["problems"][0]["message"],
        "This was made for a newer Selu."
    );
    assert_eq!(provider["declared"], json!([]));
    assert_eq!(listed["watching"][0]["items"], json!([]));
    let sources: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sources WHERE provider_id = ?")
        .bind(&fixture.provider_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(sources, 0);

    // The skill itself is untouched: its tool answers as in any chat.
    let skills = app.state.skills.load_full();
    let manifests = skills[&fixture.skill_id].capability_manifests.clone();
    let tool = manifests[&fixture.capability_id].tools[0].name.clone();
    fixture
        .fake
        .respond(&tool, json!({ "lines": ["all quiet"] }))
        .await;
    let answer = app
        .state
        .capabilities
        .invoke(
            &manifests,
            &format!("{}__{tool}", fixture.capability_id),
            json!({}),
            "thread-1",
            &app.user_id,
            &fixture.skill_id,
            &app.state.credentials,
            &app.state.db,
        )
        .await
        .unwrap();
    assert!(answer.contains("all quiet"));
}

#[tokio::test]
async fn one_malformed_watcher_is_dropped_while_the_other_keeps_running() {
    let app = test_app().await;
    let fixture = install_fixture(&app, "half-right").await;
    fixture.set_up(&app).await;
    fixture.looked_before(&app).await;
    let good = fixture.text("/watchers/0/id");
    let tool = fixture.text("/watchers/0/tool");
    fixture
        .fake
        .respond(
            &tool,
            json!({ "items": [{ "slip_id": "s-1", "words": "milk" }, { "words": "no id" }] }),
        )
        .await;
    let now = Utc::now();
    let reports = tick(&app, now).await;
    assert_eq!(
        reports,
        vec![PollReport {
            items: 2,
            new: 1,
            skipped: 1,
            ..PollReport::default()
        }]
    );

    // Only the good watcher became something that is watched.
    let declared: Vec<String> =
        sqlx::query_scalar("SELECT decl_id FROM sources WHERE provider_id = ? ORDER BY decl_id")
            .bind(&fixture.provider_id)
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(declared, vec![good.clone()]);

    // Each dropped entry is named with a stable code.
    let listed = watching::list(&app.state.db, &app.user_id, now)
        .await
        .unwrap();
    let provider = &listed["watching"][0]["provider"];
    assert_eq!(provider["status"], "partial");
    assert_eq!(provider["needs_newer_selu"], false);
    assert_eq!(provider["problem"]["code"], "partial");
    // Every problem says what is wrong in plain words: no code, no place in
    // the declaration.
    for problem in provider["problems"].as_array().unwrap() {
        let message = problem["message"].as_str().unwrap();
        assert!(message.ends_with('.'), "{problem}");
        assert!(!message.contains(problem["code"].as_str().unwrap()));
        assert!(
            !message.contains('[') && !message.contains('_'),
            "{problem}"
        );
    }
    // Only what could be used is offered as something to watch.
    assert_eq!(
        provider["declared"]
            .as_array()
            .unwrap()
            .iter()
            .map(|thing| thing["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![good.as_str()]
    );
    let problems: Vec<(String, String)> = provider["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|problem| {
            (
                problem["at"].as_str().unwrap().to_string(),
                problem["code"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let code_at = |index: usize| {
        problems
            .iter()
            .find(|(at, _)| at.starts_with(&format!("watchers[{index}]")))
            .map(|(_, code)| code.as_str())
    };
    assert_eq!(code_at(0), None);
    assert_eq!(code_at(1), Some(codes::BAD_PATH), "{problems:?}");
    assert_eq!(code_at(2), Some(codes::TOOL_NOT_READ_ONLY));
    assert_eq!(code_at(3), Some(codes::TOOL_NOT_READ_ONLY));
    assert_eq!(code_at(4), Some(codes::UNKNOWN_KIND));
    // The tools that are not read-only were never called.
    assert!(
        fixture
            .fake
            .calls()
            .await
            .iter()
            .all(|call| call.tool == tool)
    );
}

#[tokio::test]
async fn removing_the_skill_takes_what_it_let_the_selu_watch_with_it() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
    tick(&app, Utc::now()).await;
    assert!(fixture.source_id(&app, &watcher).await.is_some());

    let mut skills = (**app.state.skills.load()).clone();
    skills.remove(&fixture.skill_id);
    app.state.skills.store(std::sync::Arc::new(skills));
    tick(&app, Utc::now()).await;
    assert!(fixture.source_id(&app, &watcher).await.is_none());
    let providers: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM providers WHERE id = ?")
        .bind(&fixture.provider_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(providers, 0);
}

// ── Core's own watches ───────────────────────────────────────────────────────

/// A source for one of core's own watches, as adding one stores it.
async fn own_watch(app: &TestApp, provider_id: &str, decl_id: &str, url: &str) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, target, config_json, created_by)
         VALUES (?, ?, ?, ?, 'watch', 'Something to watch', ?, ?, 'selu')",
    )
    .bind(&id)
    .bind(&app.user_id)
    .bind(provider_id)
    .bind(decl_id)
    .bind(url)
    .bind(json!({ "url": url }).to_string())
    .execute(&app.state.db)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn cores_own_watches_are_polled_paced_and_listed_like_a_skills() {
    use crate::providers::core::fetch::tests::{Page, StandInSite};
    use crate::providers::core::{self, feed, web_watch};

    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve("/feed.xml", Page::xml(feed::tests::RSS)).await;
    site.serve(
        "/tickets",
        Page::html("<title>Summer concert</title><p>Tickets are not on sale yet.</p>"),
    )
    .await;
    let now = Utc::now();
    reconcile(&app.state).await.unwrap();
    let feed_id = own_watch(
        &app,
        &core::feed_provider_id(),
        feed::WATCHER,
        &site.url("/feed.xml"),
    )
    .await;
    let page_id = own_watch(
        &app,
        &core::page_provider_id(),
        web_watch::WATCHER,
        &site.url("/tickets"),
    )
    .await;

    // The first look is taken at once and only remembers what is there.
    let reports = tick(&app, now).await;
    assert_eq!(reports.len(), 2);
    assert!(
        reports
            .iter()
            .all(|report| *report == PollReport::default())
    );
    let signals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(signals, 0);
    // Core set the pace from the bounds core's declaration gives, like for any watcher.
    assert_eq!(source_field(&app, &feed_id, "pace").await.unwrap(), "slow");
    assert_eq!(
        source_field(&app, &feed_id, "poll_every_s").await.unwrap(),
        "21600"
    );

    // Something new in both.
    let more = feed::tests::RSS.replacen(
        "<item>",
        "<item><title>Storm warning for tonight</title><guid>post-42</guid>\
         <link>https://news.example/storm</link><description>Stay in port.</description></item><item>",
        1,
    );
    site.serve("/feed.xml", Page::xml(&more)).await;
    site.serve(
        "/tickets",
        Page::html("<title>Summer concert</title><p>Tickets are on sale now!</p>"),
    )
    .await;
    let later = now + Duration::hours(7);
    let feed_report = poll(&app.state, &feed_id, later).await.unwrap();
    let page_report = poll(&app.state, &page_id, later).await.unwrap();
    assert_eq!((feed_report.items, feed_report.new), (1, 1));
    assert_eq!((page_report.items, page_report.new), (1, 1));

    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT provider_id, kind, title, refs_json, COALESCE(topic_text, '') FROM signals ORDER BY provider_id",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, core::feed_provider_id());
    assert_eq!(rows[0].1, format!("{}.entry", core::feed_provider_id()));
    assert_eq!(rows[0].2, "Harbour & Tide News: Storm warning for tonight");
    assert!(rows[0].3.contains("https://news.example/storm"));
    assert_eq!(rows[1].1, format!("{}.change", core::page_provider_id()));
    assert_eq!(rows[1].2, "Summer concert");
    assert!(rows[1].4.contains("Tickets are on sale now!"));

    // Looking again finds nothing new and reports nothing twice.
    let again = poll(&app.state, &page_id, later + Duration::hours(1))
        .await
        .unwrap();
    assert_eq!((again.items, again.new, again.error), (0, 0, None));

    // Both are in "What I watch", under core's own labels.
    let listed = watching::list(&app.state.db, &app.user_id, later)
        .await
        .unwrap();
    let groups = listed["watching"].as_array().unwrap();
    let ids: Vec<&str> = groups
        .iter()
        .filter_map(|group| group["provider"]["id"].as_str())
        .collect();
    assert!(ids.contains(&core::feed_provider_id().as_str()));
    assert!(ids.contains(&core::page_provider_id().as_str()));
    let feeds = groups
        .iter()
        .find(|group| group["provider"]["id"] == core::feed_provider_id().as_str())
        .unwrap();
    assert_eq!(feeds["provider"]["origin"], "core");
    assert_eq!(feeds["items"][0]["id"], feed_id.as_str());
    assert_eq!(feeds["items"][0]["arrives"], "polled");

    // A page that stops answering is a problem with a stable code, and
    // something that is not a feed is said to be unreadable.
    site.serve(
        "/tickets",
        Page {
            status: 500,
            ..Page::default()
        },
    )
    .await;
    let failed = poll(&app.state, &page_id, later + Duration::hours(2))
        .await
        .unwrap();
    assert_eq!(failed.error, Some(errors::TOOL_FAILED));
    site.serve("/feed.xml", Page::html("<p>Moved</p>")).await;
    let unreadable = poll(&app.state, &feed_id, later + Duration::hours(2))
        .await
        .unwrap();
    assert_eq!(unreadable.error, Some(errors::BAD_RESULT));
    assert_eq!(
        source_field(&app, &feed_id, "last_error").await.unwrap(),
        errors::BAD_RESULT
    );
}

/// A rule the user states can be about a kind core has never heard of: what
/// can be matched is read from what the skill declared.
#[tokio::test]
async fn a_stated_rule_can_be_about_a_skills_own_kind_one_watch_and_one_person() {
    use crate::proactive::matching;
    use crate::proactive::rules;
    let app = test_app().await;
    let db = &app.state.db;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    fixture.looked_before(&app).await;
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    let kind = fixture.kind(0);

    // The Selu is shown the kind in the skill's own words, and that it can
    // be narrowed to a person and to one watched thing.
    let shown = matching::what_can_be_matched(db, &app.user_id, "en")
        .await
        .unwrap();
    let listed = shown["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == kind.as_str())
        .expect("the skill's kind can be matched");
    assert_eq!(listed["label"], fixture.text("/signals/0/label/en"));
    assert_eq!(listed["can_be_narrowed_to"], json!(["person", "watch"]));
    assert!(
        listed.get("where").is_none(),
        "it declares no fields to ask a value of"
    );
    assert_eq!(shown["watches"][0]["id"], source_id.as_str());

    // "Tell me every time something comes in there."
    let stated = matching::read(
        db,
        &app.user_id,
        "en",
        &json!({ "kinds": [kind], "watch": source_id }),
        true,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    let rule = rules::state_rule(
        db,
        &app.user_id,
        "always_tell",
        "every booking",
        Some(&stated),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(rule.matches.as_ref().unwrap().summary.starts_with(&format!(
        "Every time: {}",
        fixture.text("/signals/0/label/en")
    )));
    // And one that fits nobody who is there: narrowed to another person.
    sqlx::query("INSERT INTO people (id, user_id, name, source) VALUES ('p-else', ?, 'Somebody Else', 'test')")
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();
    let other = matching::read(
        db,
        &app.user_id,
        "en",
        &json!({ "kinds": [fixture.kind(0)], "person": "somebody else" }),
        false,
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(other.person_id.as_deref(), Some("p-else"));
    rules::state_rule(
        db,
        &app.user_id,
        "never_tell",
        "nothing from them",
        Some(&other),
    )
    .await
    .unwrap()
    .unwrap();

    fixture
        .fake
        .respond(
            &tool,
            json!({ "bookings": [booking("b-1", "Rent December")], "newest": "b-1" }),
        )
        .await;
    let later = Utc::now() + Duration::days(2);
    assert_eq!(
        tick(&app, later)
            .await
            .iter()
            .map(|report| report.new)
            .sum::<usize>(),
        1
    );
    crate::proactive::triage::run_tier0(db, later)
        .await
        .unwrap();
    let passed_on: (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, reason, rule_id FROM signals WHERE source_id = ? AND title LIKE '%Rent December%'")
            .bind(&source_id)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(
        passed_on,
        (
            "escalated".to_string(),
            Some("you asked to be told: every booking".to_string()),
            Some(rule.id)
        )
    );
}

#[tokio::test]
async fn a_skill_without_a_connect_step_cannot_say_its_link_is_gone() {
    let app = test_app().await;
    let (fixture, tool, watcher) = ledger(&app).await;
    fixture.set_up(&app).await;
    // The reserved key means something only where core knows of a link.
    fixture
        .fake
        .respond(
            &tool,
            json!({
                "needs_connecting": { "reason": "logged_out" },
                "bookings": [booking("b-0", "Rent November")],
                "newest": "b-0",
            }),
        )
        .await;
    let reports = tick(&app, Utc::now()).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].items, 1);
    let source_id = fixture.source_id(&app, &watcher).await.unwrap();
    // Read like any other answer: nothing failed, and it is still watched.
    assert_eq!(source_field(&app, &source_id, "last_error").await, None);
    assert_eq!(
        source_field(&app, &source_id, "enabled").await.as_deref(),
        Some("1")
    );
}
