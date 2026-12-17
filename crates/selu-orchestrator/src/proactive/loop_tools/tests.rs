use super::*;
use crate::proactive::cards::{self, Proposal};
use crate::proactive::test_support::{TestApp, test_app};

/// A morning some days ahead, as a model would write it.
fn day(ahead: i64) -> String {
    (Utc::now() + Duration::days(ahead))
        .format("%Y-%m-%dT09:30")
        .to_string()
}

async fn call(app: &TestApp, name: &str, args: Value) -> Value {
    match dispatch(&app.state, &app.user_id, "thread-1", false, name, &args)
        .await
        .expect("a loop tool")
        .unwrap()
    {
        ToolDispatchResult::Done(text) => serde_json::from_str(&text).unwrap(),
        _ => panic!("loop tools answer with a result"),
    }
}

#[tokio::test]
async fn every_run_has_the_notebook_tools_and_only_a_conversation_can_set_a_rule() {
    for proactive in [false, true] {
        let names: Vec<String> = tool_specs(proactive)
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        let mut expected = vec![
            SCHEDULE_WAKEUP,
            OPEN_LOOP_ADD,
            OPEN_LOOP_CLOSE,
            OPEN_LOOP_LIST,
            WATCH_SET,
            CARDS_RECENT,
            crate::proactive::watch_tools::WATCH_ADD,
            crate::proactive::watch_tools::WATCH_REMOVE,
            crate::proactive::lock_screen_tools::LIVE_ACTIVITY_START,
            crate::proactive::lock_screen_tools::LIVE_ACTIVITY_UPDATE,
        ];
        // What the user wants to be told is theirs to say: only a
        // conversation can write it down.
        if !proactive {
            expected.push(crate::proactive::rule_tools::ATTENTION_RULE_SET);
        }
        assert_eq!(names, expected);
        assert!(names.iter().all(|name| is_loop_tool(name)));
    }
    assert!(!is_loop_tool("memory_remember"));
    let app = test_app().await;
    assert!(
        dispatch(
            &app.state,
            &app.user_id,
            "t",
            false,
            "memory_remember",
            &json!({})
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn what_is_pending_is_written_listed_with_its_next_moment_and_closed() {
    let app = test_app().await;
    let added = call(
        &app,
        OPEN_LOOP_ADD,
        json!({ "kind": "waiting_on", "title": "Quote from the roofer", "keywords": "roof quote", "people": ["Dave"] }),
    )
    .await;
    let loop_id = added["open_loop_id"].as_str().unwrap().to_string();
    assert_eq!(added["note"], "written down");
    let again = call(
        &app,
        OPEN_LOOP_ADD,
        json!({ "kind": "waiting_on", "title": "Quote from the roofer" }),
    )
    .await;
    assert_eq!(again["note"], "this was already pending");
    // A reminder is planned with its time, not written down like this.
    let refused = call(
        &app,
        OPEN_LOOP_ADD,
        json!({ "kind": "reminder", "title": "Stretch" }),
    )
    .await;
    assert!(refused["error"].is_string());

    call(
        &app,
        SCHEDULE_WAKEUP,
        json!({ "when": day(30), "reason": "Call the dentist", "remind_user": true }),
    )
    .await;
    // Planning the same thing again moves it.
    call(
        &app,
        SCHEDULE_WAKEUP,
        json!({ "when": day(31), "reason": "Call the dentist", "remind_user": true }),
    )
    .await;

    let listed = call(&app, OPEN_LOOP_LIST, json!({})).await;
    let loops = listed["open_loops"].as_array().unwrap();
    assert_eq!(loops.len(), 2);
    // What is due comes first.
    assert_eq!(loops[0]["title"], "Call the dentist");
    assert_eq!(loops[0]["kind"], "reminder");
    let moment = loops[0]["next_moment"].as_str().unwrap();
    let expected = (Utc::now() + Duration::days(31))
        .format("%-d %b %Y 09:30")
        .to_string();
    assert!(moment.ends_with(&expected), "{moment}");
    assert_eq!(loops[0]["then"], "the user is reminded");
    assert_eq!(loops[1]["title"], "Quote from the roofer");
    assert!(loops[1].get("next_moment").is_none());
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM wakeups WHERE status = 'pending'")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(pending, 1);

    let closed = call(&app, OPEN_LOOP_CLOSE, json!({ "id": loop_id })).await;
    assert_eq!(closed["closed"], true);
    let unknown = call(&app, OPEN_LOOP_CLOSE, json!({ "id": "nope" })).await;
    assert_eq!(unknown["closed"], false);
    assert_eq!(
        call(&app, OPEN_LOOP_LIST, json!({})).await["open_loops"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn recent_cards_say_what_the_user_was_told_and_what_was_held() {
    let app = test_app().await;
    let db = &app.state.db;
    let proposal = |title: &str| Proposal {
        kind: "heads_up".into(),
        title: title.into(),
        body_md: format!("About {title}."),
        why: "Why.".into(),
        topic_key: title.to_lowercase(),
        importance: 70,
        urgency: "now".into(),
        actions: Vec::new(),
    };
    cards::insert(
        db,
        &app.user_id,
        &proposal("Told"),
        "notify",
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    cards::insert(
        db,
        &app.user_id,
        &proposal("Held"),
        "digest",
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let old = cards::insert(
        db,
        &app.user_id,
        &proposal("Long ago"),
        "notify",
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cards SET created_at = '2001-01-01T00:00:00.000Z' WHERE id = ?")
        .bind(&old.id)
        .execute(db)
        .await
        .unwrap();

    let recent = call(&app, CARDS_RECENT, json!({})).await;
    let cards = recent["cards"].as_array().unwrap();
    let told: Vec<(&str, &str)> = cards
        .iter()
        .map(|card| {
            (
                card["title"].as_str().unwrap(),
                card["told"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(told.len(), 2);
    assert!(told.contains(&("Told", "the user was notified")));
    assert!(told.contains(&("Held", "held for a briefing")));
    assert_eq!(recent["since_days"], 2);
}

/// The Selu is shown what it can keep an eye on and may ask for a pace —
/// but never restarts what the user stopped.
#[tokio::test]
async fn the_selu_can_look_at_something_more_often_but_not_restart_what_was_stopped() {
    use crate::proactive::test_support::install_fixture;
    use crate::proactive::watching::{self, SourceChange};

    let app = test_app().await;
    let nothing = call(&app, WATCH_SET, json!({})).await;
    assert_eq!(nothing["you_can_watch"], "");

    let fixture = install_fixture(&app, "ledger").await;
    fixture.set_up(&app).await;
    crate::providers::watch::reconcile(&app.state)
        .await
        .unwrap();
    let source_id = fixture
        .source_id(&app, &fixture.text("/watchers/0/id"))
        .await
        .unwrap();

    let offered = call(&app, WATCH_SET, json!({})).await;
    assert!(
        offered["you_can_watch"]
            .as_str()
            .unwrap()
            .starts_with("- W1 · "),
        "{offered}"
    );
    let refused = call(&app, WATCH_SET, json!({ "source": "W1", "pace": "rest" })).await;
    assert!(refused["error"].is_string());
    let set = call(
        &app,
        WATCH_SET,
        json!({ "source": "W1", "pace": "fast", "reason": "because the refund is due this week" }),
    )
    .await;
    assert_eq!(set["pace"], "fast");
    assert_eq!(set["note"], "done");
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap();
    let listed = watching::list(&app.state.db, &app.user_id, Utc::now())
        .await
        .unwrap();
    let item = &listed["watching"][0]["items"][0];
    assert_eq!(item["pace"], "fast");
    // The model wrote a clause; the user reads one finished sentence.
    assert_eq!(
        item["reason"],
        "I look more often because the refund is due this week."
    );

    // Opening a loop names what could answer it.
    let opened = call(
        &app,
        OPEN_LOOP_ADD,
        json!({ "title": "the refund", "kind": "waiting_on", "watch": ["W1"] }),
    )
    .await;
    assert_eq!(opened["looking_more_often_at"], 1, "{opened}");
    let needs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM watch_needs WHERE json_extract(ref_json, '$.open_loop_id') IS NOT NULL",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(needs, 1);

    watching::change_source(
        &app.state.db,
        &app.user_id,
        &source_id,
        SourceChange {
            stopped: Some(true),
            only_on_my_machine: None,
        },
        Utc::now(),
    )
    .await
    .unwrap();
    let after = call(
        &app,
        WATCH_SET,
        json!({ "source": source_id, "pace": "fast" }),
    )
    .await;
    assert!(after["error"].is_string(), "{after}");
}
