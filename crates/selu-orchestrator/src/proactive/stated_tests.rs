//! A rule the user states is kept: the whole way from "tell me every time
//! I arrive at or leave Home" in the chat to a notification each time, with
//! no model's opinion able to get in the way.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use crate::devices::sync::{KIND_PLACE_ARRIVED, KIND_PLACE_LEFT, SURROUNDINGS_PROVIDER};
use crate::llm::tool_loop::ToolDispatchResult;
use crate::notifications::outbox::tests::pair_phone;
use crate::notifications::relay::tests::RecordingRelay;
use crate::proactive::deliberate::{run_for_user, stated_waiting, users_ready};
use crate::proactive::delivery::STATED_HELD;
use crate::proactive::rule_tools::{ATTENTION_RULE_SET, dispatch};
use crate::proactive::rules::{self, Change, RuleError};
use crate::proactive::test_support::{TestApp, set_local_hour, test_app};
use crate::proactive::tools::{PROPOSE_CARD, STAY_QUIET};
use crate::proactive::triage::run_tier0;
use crate::providers::ingest::{self, SignalEnvelope};
use crate::services::timestamps::to_rfc3339_utc;

const WORDS: &str = "message me every time I arrive at or leave Home";

/// What the chat tool answers.
async fn tool(app: &TestApp, args: Value) -> Value {
    match dispatch(&app.state, &app.user_id, false, ATTENTION_RULE_SET, &args)
        .await
        .unwrap()
        .unwrap()
    {
        ToolDispatchResult::Done(text) => serde_json::from_str(&text).unwrap(),
        _ => panic!("the tool answers at once"),
    }
}

fn home(extra: Value) -> Value {
    let mut args = json!({
        "rule": WORDS, "effect": "always_tell", "each_time": true,
        "match": { "kinds": ["place.arrived", "place.left"], "where": { "place": "Home" } },
    });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

/// The phone says it arrived at or left a place, as `devices::sync` writes it.
async fn place(app: &TestApp, kind: &str, label: &str, at: DateTime<Utc>) -> String {
    let stamp = to_rfc3339_utc(at);
    let verb = if kind == KIND_PLACE_ARRIVED {
        "Arrived"
    } else {
        "Left"
    };
    ingest::write_core_signal(
        &app.state.db,
        &app.user_id,
        SURROUNDINGS_PROVIDER,
        &SignalEnvelope {
            kind: kind.to_string(),
            dedup_key: format!("place:phone:{kind}:{label}:{stamp}"),
            title: format!("{verb}: {label}"),
            people: json!([]),
            refs: json!([]),
            topic: None,
            // Nothing is open: by itself this would be dropped unread.
            hint_importance: Some("low".to_string()),
            hint_urgency: None,
            payload: json!({ "place": label, "at": stamp }),
            occurred_at: at,
            expires_at: Some(to_rfc3339_utc(at + Duration::hours(6))),
        },
    )
    .await
    .unwrap()
    .unwrap()
}

/// The rule tier, then every look that is due, then the notifications.
async fn pass(app: &TestApp) {
    run_tier0(&app.state.db, Utc::now()).await.unwrap();
    // Nothing waits out a debounce: what a rule asks for is looked at at once.
    while users_ready(&app.state.db, Utc::now())
        .await
        .unwrap()
        .contains(&app.user_id)
    {
        run_for_user(&app.state, &app.user_id).await.unwrap();
        if !stated_waiting(&app.state.db, &app.user_id).await.unwrap() {
            break;
        }
    }
    crate::notifications::outbox::drain(&app.state).await;
}

async fn signal(app: &TestApp, id: &str) -> (String, String, Option<String>) {
    sqlx::query_as("SELECT status, COALESCE(reason, ''), rule_id FROM signals WHERE id = ?")
        .bind(id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// Title, decision, note, urgency, importance and whether it was made under
/// a rule, oldest first.
async fn cards(app: &TestApp) -> Vec<(String, String, Option<String>, String, i64, bool)> {
    sqlx::query_as(
        "SELECT title, decision, decision_note, urgency, importance, rule_id IS NOT NULL
         FROM cards ORDER BY created_at, rowid",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

async fn interruptions(app: &TestApp) -> Vec<String> {
    sqlx::query_scalar("SELECT interruption FROM notification_outbox ORDER BY created_at, rowid")
        .fetch_all(&app.state.db)
        .await
        .unwrap()
}

async fn with_phone() -> (TestApp, std::sync::Arc<RecordingRelay>) {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 12).await;
    (app, relay)
}

fn dull_card(title: &str) -> Value {
    // What a model would say of someone coming home: nothing to it.
    json!({
        "title": title, "body_md": "You are home.", "why": "You asked.",
        "topic_key": "place:home", "importance": 5, "urgency": "whenever",
    })
}

/// A new appointment, as core raises it: a kind that is worth a look for
/// the words.
async fn appointment(app: &TestApp, title: &str, at: DateTime<Utc>) -> String {
    ingest::write_core_signal(
        &app.state.db,
        &app.user_id,
        SURROUNDINGS_PROVIDER,
        &SignalEnvelope {
            kind: "event.added".to_string(),
            dedup_key: format!("event:{title}:{}", to_rfc3339_utc(at)),
            title: title.to_string(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: Some("low".to_string()),
            hint_urgency: None,
            payload: json!({}),
            occurred_at: at,
            expires_at: None,
        },
    )
    .await
    .unwrap()
    .unwrap()
}

const APPOINTMENT_WORDS: &str = "tell me about every new appointment";

fn appointments() -> Value {
    json!({
        "rule": APPOINTMENT_WORDS, "effect": "always_tell", "each_time": true,
        "match": { "kinds": ["event.added"] },
    })
}

#[tokio::test]
async fn every_arrival_and_departure_is_told_each_time_and_another_place_is_not() {
    let (app, relay) = with_phone().await;
    let said = tool(&app, home(json!({}))).await;
    assert_eq!(
        said["it_will"],
        "Every time: Arriving at a place, Leaving a place · Place: Home · During quiet hours it waits for the morning"
    );
    assert!(said["note"].as_str().unwrap().contains("one sentence"));
    let rule_id = said["written_down"]["id"].as_str().unwrap().to_string();

    let now = Utc::now();
    // Arriving. Where and when is all there is to say: the card is made
    // from the signal, and no model is asked for anything.
    let arrived = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        now - Duration::minutes(50),
    )
    .await;
    pass(&app).await;
    assert_eq!(
        signal(&app, &arrived).await,
        (
            "handled".to_string(),
            "told you: Arrived: Home".to_string(),
            Some(rule_id.clone())
        )
    );
    assert_eq!(relay.sent.lock().await.len(), 1);

    // Leaving half an hour later: the same day — and its own card and its
    // own notification all the same.
    let left = place(&app, KIND_PLACE_LEFT, "Home", now - Duration::minutes(20)).await;
    pass(&app).await;
    assert_eq!(signal(&app, &left).await.0, "handled");
    assert_eq!(
        cards(&app).await,
        vec![
            (
                "Arrived: Home".into(),
                "notify".into(),
                None,
                "now".into(),
                65,
                true
            ),
            (
                "Left: Home".into(),
                "notify".into(),
                None,
                "now".into(),
                65,
                true
            ),
        ]
    );
    assert_eq!(relay.sent.lock().await.len(), 2);
    assert_eq!(interruptions(&app).await, vec!["active", "active"]);
    let made: (String, String) =
        sqlx::query_as("SELECT body_md, why FROM cards ORDER BY created_at, rowid LIMIT 1")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(made.0.contains(&format!("“{WORDS}”")), "{}", made.0);
    assert_eq!(made.1, "You asked to be told about this.");

    // Another place is nobody's rule: dropped unread, as before.
    let work = place(&app, KIND_PLACE_ARRIVED, "Work", now - Duration::minutes(5)).await;
    pass(&app).await;
    assert_eq!(
        signal(&app, &work).await,
        (
            "dropped".to_string(),
            "its source marked it as unimportant".to_string(),
            None
        )
    );
    assert_eq!(cards(&app).await.len(), 2);
    // Not one model call in all of this.
    assert!(app.model.calls().await.is_empty());
}

#[tokio::test]
async fn a_kind_that_needs_words_gets_a_look_and_a_plain_kind_gets_none() {
    assert!(
        crate::proactive::matching::plain_card_says_all(
            &test_app().await.state.db,
            KIND_PLACE_LEFT
        )
        .await
        .unwrap()
    );
    let (app, relay) = with_phone().await;
    assert!(
        !crate::proactive::matching::plain_card_says_all(&app.state.db, "event.added")
            .await
            .unwrap()
    );
    let said = tool(&app, appointments()).await;
    let rule_id = said["written_down"]["id"].as_str().unwrap().to_string();
    // The model finds it trivial and for whenever. It is told, in the
    // model's words.
    let added = appointment(&app, "Dentist", Utc::now() - Duration::minutes(3)).await;
    app.model
        .push_tool_call(PROPOSE_CARD, dull_card("Dentist on Friday at nine"))
        .await;
    pass(&app).await;
    assert_eq!(
        signal(&app, &added).await,
        (
            "handled".to_string(),
            "told you: Dentist on Friday at nine".to_string(),
            Some(rule_id)
        )
    );
    assert_eq!(
        cards(&app).await,
        vec![(
            "Dentist on Friday at nine".into(),
            "notify".into(),
            None,
            "now".into(),
            65,
            true
        )]
    );
    assert_eq!(relay.sent.lock().await.len(), 1);
    // The look was told that the user asked, in their words.
    let shown = app.model.calls().await.last().unwrap().text();
    assert!(shown.contains(APPOINTMENT_WORDS), "{shown}");
    assert!(shown.contains("They are told in any case"));
}

#[tokio::test]
async fn a_look_that_fails_or_says_nothing_still_tells_from_the_signal_alone() {
    // The AI service is down for the look and its one retry.
    let (app, relay) = with_phone().await;
    tool(&app, appointments()).await;
    let added = appointment(&app, "Dentist", Utc::now() - Duration::minutes(3)).await;
    app.model.fail_next(5).await;
    pass(&app).await;
    assert_eq!(signal(&app, &added).await.0, "handled");
    assert_eq!(
        signal(&app, &added).await.1,
        "told you: New appointment: Dentist"
    );
    let made: (String, String, String, String) =
        sqlx::query_as("SELECT title, body_md, why, decision FROM cards")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(made.0, "New appointment: Dentist");
    assert!(
        made.1.contains(&format!("“{APPOINTMENT_WORDS}”")),
        "{}",
        made.1
    );
    assert_eq!(made.2, "You asked to be told about this.");
    assert_eq!(made.3, "notify");
    assert_eq!(relay.sent.lock().await.len(), 1);
    let run: (String, Option<String>) =
        sqlx::query_as("SELECT status, error_code FROM conversation_runs")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        run.0, "failed",
        "the look itself is still on record as failed"
    );

    // The look runs and finds nothing worth saying. That is not its call.
    let (app, relay) = with_phone().await;
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    tool(&app, appointments()).await;
    appointment(&app, "Zahnarzt", Utc::now() - Duration::minutes(3)).await;
    app.model
        .push_tool_call(STAY_QUIET, json!({ "reason": "Routine." }))
        .await;
    pass(&app).await;
    let made = cards(&app).await;
    assert_eq!(made.len(), 1);
    assert_eq!(
        (made[0].0.as_str(), made[0].1.as_str(), made[0].5),
        ("Neuer Termin: Zahnarzt", "notify", true)
    );
    assert_eq!(relay.sent.lock().await.len(), 1);

    // A plain kind in German: the headline is core's, in their language.
    tool(&app, home(json!({}))).await;
    place(
        &app,
        KIND_PLACE_LEFT,
        "Home",
        Utc::now() - Duration::minutes(2),
    )
    .await;
    pass(&app).await;
    assert_eq!(cards(&app).await[1].0, "Verlassen: Home");
}

#[tokio::test]
async fn in_quiet_hours_it_waits_for_the_morning_unless_the_rule_says_even_at_night() {
    // By default: kept, not pushed, and in what the morning summary is made of.
    let (app, relay) = with_phone().await;
    set_local_hour(&app, 2).await;
    tool(&app, home(json!({}))).await;
    place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        Utc::now() - Duration::minutes(3),
    )
    .await;
    app.model.fail_next(5).await;
    pass(&app).await;
    assert_eq!(
        cards(&app).await,
        vec![(
            "Arrived: Home".into(),
            "digest".into(),
            Some(STATED_HELD.into()),
            // Kept for the day, not gone by the morning.
            "today".into(),
            65,
            true
        )]
    );
    assert!(relay.sent.lock().await.is_empty());
    assert_eq!(
        crate::proactive::digest::held_count(&app.state.db, &app.user_id)
            .await
            .unwrap(),
        1
    );

    // "Even at night": told at once, marked as something that may break through.
    let (app, relay) = with_phone().await;
    set_local_hour(&app, 2).await;
    let said = tool(&app, home(json!({ "even_in_quiet_hours": true }))).await;
    assert!(
        said["it_will"]
            .as_str()
            .unwrap()
            .ends_with("At once, during quiet hours too")
    );
    place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        Utc::now() - Duration::minutes(3),
    )
    .await;
    app.model.fail_next(5).await;
    pass(&app).await;
    let made = cards(&app).await;
    assert_eq!(
        (made[0].1.as_str(), made[0].3.as_str(), made[0].4),
        ("notify", "now", 90)
    );
    assert_eq!(relay.sent.lock().await.len(), 1);
    assert_eq!(interruptions(&app).await, vec!["time-sensitive"]);
}

#[tokio::test]
async fn every_time_has_a_floor_and_without_every_time_the_same_thing_is_merged() {
    // A phone at the edge of a place: the same arrival three times.
    let (app, relay) = with_phone().await;
    tool(&app, home(json!({}))).await;
    let start = Utc::now() - Duration::minutes(30);
    app.model.fail_next(50).await;
    let first = place(&app, KIND_PLACE_ARRIVED, "Home", start).await;
    pass(&app).await;
    let again = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        start + Duration::seconds(40),
    )
    .await;
    pass(&app).await;
    let later = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        start + Duration::minutes(5),
    )
    .await;
    pass(&app).await;
    assert_eq!(signal(&app, &first).await.0, "handled");
    assert_eq!(
        signal(&app, &again).await,
        (
            "dropped".to_string(),
            "the same thing was told a moment ago".to_string(),
            None
        )
    );
    assert_eq!(signal(&app, &later).await.0, "handled");
    assert_eq!(cards(&app).await.len(), 2);
    assert_eq!(relay.sent.lock().await.len(), 2);

    // The rule does not say "every time": the same thing again that day
    // brings the card up to date and nobody is told twice.
    let (app, relay) = with_phone().await;
    tool(&app, home(json!({ "each_time": false }))).await;
    app.model.fail_next(50).await;
    place(&app, KIND_PLACE_ARRIVED, "Home", start).await;
    pass(&app).await;
    let second = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        start + Duration::minutes(10),
    )
    .await;
    pass(&app).await;
    assert_eq!(signal(&app, &second).await.0, "handled");
    assert_eq!(cards(&app).await.len(), 1);
    assert_eq!(relay.sent.lock().await.len(), 1);
    // Leaving is another thing and is told.
    place(&app, KIND_PLACE_LEFT, "Home", start + Duration::minutes(20)).await;
    pass(&app).await;
    assert_eq!(cards(&app).await.len(), 2);
    assert_eq!(relay.sent.lock().await.len(), 2);
}

#[tokio::test]
async fn a_never_rule_holds_without_a_model_and_a_rule_taken_back_no_longer_decides() {
    let (app, relay) = with_phone().await;
    // Something is open, so arriving would otherwise go to the cheap model.
    let said = tool(
        &app,
        json!({
            "rule": "nothing about leaving Work", "effect": "never_tell",
            "match": { "kinds": ["place.left"], "where": { "place": "Work" } },
        }),
    )
    .await;
    assert_eq!(said["it_will"], "Never: Leaving a place · Place: Work");
    let mut left_work = place(
        &app,
        KIND_PLACE_LEFT,
        "Work",
        Utc::now() - Duration::minutes(3),
    )
    .await;
    sqlx::query("UPDATE signals SET hint_importance = NULL WHERE id = ?")
        .bind(&left_work)
        .execute(&app.state.db)
        .await
        .unwrap();
    pass(&app).await;
    assert_eq!(
        signal(&app, &left_work).await,
        (
            "dropped".to_string(),
            "you asked not to hear about this".to_string(),
            None
        )
    );
    // The same from another place is left to the usual way.
    left_work = place(
        &app,
        KIND_PLACE_LEFT,
        "Gym",
        Utc::now() - Duration::minutes(2),
    )
    .await;
    sqlx::query("UPDATE signals SET hint_importance = NULL WHERE id = ?")
        .bind(&left_work)
        .execute(&app.state.db)
        .await
        .unwrap();
    run_tier0(&app.state.db, Utc::now()).await.unwrap();
    assert_eq!(signal(&app, &left_work).await.0, "new");
    assert!(app.model.calls().await.is_empty());

    // A tell-rule switched off after it passed something on: the look goes
    // the usual way, and its silence stands.
    let said = tool(&app, home(json!({}))).await;
    let rule_id = said["written_down"]["id"].as_str().unwrap();
    let arrived = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        Utc::now() - Duration::minutes(1),
    )
    .await;
    run_tier0(&app.state.db, Utc::now()).await.unwrap();
    assert_eq!(signal(&app, &arrived).await.2.as_deref(), Some(rule_id));
    tool(&app, json!({ "id": rule_id, "on": false })).await;
    app.model
        .push_tool_call(STAY_QUIET, json!({ "reason": "Routine." }))
        .await;
    run_for_user(&app.state, &app.user_id).await.unwrap();
    assert_eq!(signal(&app, &arrived).await.1, "stayed quiet: Routine.");
    assert!(cards(&app).await.is_empty());
    assert!(relay.sent.lock().await.is_empty());
}

#[tokio::test]
async fn what_only_the_users_own_machine_may_read_is_told_without_any_model_reading_it() {
    let (app, relay) = with_phone().await;
    tool(&app, home(json!({}))).await;
    let arrived = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        Utc::now() - Duration::minutes(3),
    )
    .await;
    sqlx::query("UPDATE signals SET sensitivity = 'private' WHERE id = ?")
        .bind(&arrived)
        .execute(&app.state.db)
        .await
        .unwrap();
    pass(&app).await;
    assert_eq!(signal(&app, &arrived).await.1, "told you: Arrived: Home");
    assert_eq!(cards(&app).await.len(), 1);
    assert_eq!(relay.sent.lock().await.len(), 1);
    assert!(
        app.model.calls().await.is_empty(),
        "no model on someone else's servers was shown it"
    );
}

#[tokio::test]
async fn a_wish_that_cannot_be_matched_is_not_written_down_as_a_promise() {
    let app = test_app().await;
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM attention_rules")
            .fetch_one(&app.state.db)
            .await
            .unwrap()
    };

    // Words alone, for a promise: refused, with what to do instead.
    for effect in ["always_tell", "never_tell"] {
        let said = tool(
            &app,
            json!({ "rule": "whenever it rains in Lisbon", "effect": effect }),
        )
        .await;
        assert_eq!(said["written_down"], false);
        let why = said["error"].as_str().unwrap();
        assert!(why.contains("cannot promise"), "{why}");
        assert!(why.contains("lookup"), "{why}");
    }
    // A match made of something that is not declared: refused as well.
    let said = tool(
        &app,
        json!({
            "rule": "whenever it rains in Lisbon", "effect": "always_tell",
            "match": { "kinds": ["weather.rain"], "where": { "city": "Lisbon" } },
        }),
    )
    .await;
    assert_eq!(said["written_down"], false);
    assert!(
        said["error"]
            .as_str()
            .unwrap()
            .contains("not a kind that can be matched")
    );
    assert_eq!(count().await, 0);

    // What can be matched is there to be looked up.
    let options = tool(&app, json!({ "lookup": true })).await;
    let kinds: Vec<&str> = options["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|kind| kind["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"place.arrived") && kinds.contains(&"place.left"));
    assert_eq!(count().await, 0, "looking up writes nothing");

    // The user was told and still wants it kept as a wish: words only, and
    // the answer says it is no promise.
    let said = tool(
        &app,
        json!({ "rule": "whenever it rains in Lisbon", "effect": "always_tell", "words_only": true }),
    )
    .await;
    assert!(
        said["written_down"]["kept"]
            .as_str()
            .unwrap()
            .starts_with("words only")
    );
    assert!(
        said["note"]
            .as_str()
            .unwrap()
            .contains("nothing guarantees it")
    );
    // "More of that" was never a promise and needs no match.
    let said = tool(&app, json!({ "rule": "recipes", "effect": "boost" })).await;
    assert!(said["note"].as_str().unwrap().starts_with("It applies"));
    assert_eq!(count().await, 2);
}

#[tokio::test]
async fn how_i_decide_lists_what_a_rule_matches_and_words_only_rules_as_before() {
    let app = test_app().await;
    let db = &app.state.db;
    // A rule from before, in words only, and one added on the screen.
    sqlx::query(
        "INSERT INTO attention_rules (id, user_id, effect, rule_text, origin, created_at)
         VALUES ('old', ?, 'always_tell', 'anything from school', 'stated', '2026-01-01T00:00:00.000Z')",
    )
    .bind(&app.user_id)
    .execute(db)
    .await
    .unwrap();
    let said = tool(&app, home(json!({}))).await;
    let id = said["written_down"]["id"].as_str().unwrap().to_string();

    let listed = rules::list(db, &app.user_id).await.unwrap();
    assert_eq!(listed.len(), 2);
    let shown = serde_json::to_value(&listed).unwrap();
    assert_eq!(shown[0]["id"], id.as_str());
    assert_eq!(shown[0]["text"], WORDS);
    assert_eq!(
        shown[0]["match"],
        json!({
            "summary": "Every time: Arriving at a place, Leaving a place · Place: Home · During quiet hours it waits for the morning",
            "each_time": true,
            "even_in_quiet_hours": false,
            "no_longer_there": false,
        })
    );
    // Untouched: no match was guessed for it.
    assert_eq!(shown[1]["id"], "old");
    assert_eq!(shown[1]["match"], Value::Null);
    let kept: Option<String> =
        sqlx::query_scalar("SELECT match_json FROM attention_rules WHERE id = 'old'")
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(kept, None);

    // The switch and Remove work as for any rule; other words do not.
    let off = Change {
        on: Some(false),
        ..Change::default()
    };
    let switched = rules::change(db, &app.user_id, &id, &off)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(switched.state, "off");
    assert!(switched.matches.is_some());
    let reword = Change {
        text: Some("something else entirely"),
        ..Change::default()
    };
    assert_eq!(
        rules::change(db, &app.user_id, &id, &reword)
            .await
            .unwrap()
            .unwrap_err(),
        RuleError::HasMatch
    );
    // Switched off, it decides nothing.
    let arrived = place(
        &app,
        KIND_PLACE_ARRIVED,
        "Home",
        Utc::now() - Duration::minutes(3),
    )
    .await;
    run_tier0(db, Utc::now()).await.unwrap();
    assert_eq!(signal(&app, &arrived).await.0, "dropped");
    assert!(rules::remove(db, &app.user_id, &id).await.unwrap());
    assert_eq!(rules::list(db, &app.user_id).await.unwrap().len(), 1);
}

/// Keep "Arrived: Home" back at two in the night; returns the moment.
async fn kept_overnight(app: &TestApp) -> DateTime<Utc> {
    set_local_hour(app, 2).await;
    tool(app, home(json!({}))).await;
    let now = Utc::now();
    place(app, KIND_PLACE_ARRIVED, "Home", now - Duration::minutes(3)).await;
    app.model.fail_next(5).await;
    pass(app).await;
    assert_eq!(cards(app).await[0].1, "digest");
    assert!(interruptions(app).await.is_empty());
    now
}

async fn briefings(app: &TestApp, mode: &str) {
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &json!({ "briefing_mode": mode }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
}

/// The look at the start of the day, as it is left when it is over.
async fn day_started(app: &TestApp, at: DateTime<Utc>, status: &str) {
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, status)
         VALUES (?, ?, 'core:time', 'time.day_start', ?, 'Morning', '{}', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&app.user_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(to_rfc3339_utc(at))
    .bind(status)
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn told_after_quiet(app: &TestApp, at: DateTime<Utc>) -> usize {
    crate::services::cards::announce_held_under_rules(&app.state, at)
        .await
        .unwrap()
}

#[tokio::test]
async fn kept_overnight_it_is_told_when_quiet_hours_end_if_no_summary_is_wanted() {
    let (app, _relay) = with_phone().await;
    briefings(&app, "never").await;
    let night = kept_overnight(&app).await;

    // Still night: it waits.
    assert_eq!(told_after_quiet(&app, night + Duration::hours(1)).await, 0);
    assert!(interruptions(&app).await.is_empty());
    // Eight in the morning: told, once.
    let morning = night + Duration::hours(6);
    assert_eq!(told_after_quiet(&app, morning).await, 1);
    assert_eq!(interruptions(&app).await, vec!["active"]);
    let told = &cards(&app).await[0];
    assert_eq!(told.1, "notify");
    assert_eq!(
        told.2.as_deref(),
        Some(crate::proactive::delivery::STATED_TOLD_AFTER_QUIET)
    );
    assert_eq!(
        told_after_quiet(&app, morning + Duration::minutes(1)).await,
        0
    );
    assert_eq!(interruptions(&app).await.len(), 1);
    // No longer waiting for a summary.
    assert_eq!(
        crate::proactive::digest::held_count(&app.state.db, &app.user_id)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn kept_overnight_it_waits_for_the_summary_and_is_told_only_if_none_went_out() {
    // A summary may still come: nothing is told before the start of the
    // day has been looked at.
    let (app, _relay) = with_phone().await;
    let night = kept_overnight(&app).await;
    let morning = night + Duration::hours(6);
    assert_eq!(told_after_quiet(&app, morning).await, 0);
    // The look is under way.
    day_started(&app, morning, "escalated").await;
    assert_eq!(
        told_after_quiet(&app, morning + Duration::minutes(1)).await,
        0
    );
    // It ended without a summary: told now.
    sqlx::query("UPDATE signals SET status = 'handled' WHERE kind = 'time.day_start'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        told_after_quiet(&app, morning + Duration::minutes(2)).await,
        1
    );
    assert_eq!(interruptions(&app).await, vec!["active"]);

    // The summary went out with the card in it: no second notification.
    let (app, _relay) = with_phone().await;
    let night = kept_overnight(&app).await;
    let morning = night + Duration::hours(6);
    sqlx::query(
        "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                            decision, status, signal_ids)
         VALUES ('briefing-1', ?, 'briefing', 'Good morning', '', '', 'briefing', 50, 'today',
                 'notify', 'delivered', '[]')",
    )
    .bind(&app.user_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    sqlx::query("UPDATE cards SET digest_card_id = 'briefing-1' WHERE rule_id IS NOT NULL")
        .execute(&app.state.db)
        .await
        .unwrap();
    day_started(&app, morning, "handled").await;
    assert_eq!(
        told_after_quiet(&app, morning + Duration::minutes(2)).await,
        0
    );
    assert!(interruptions(&app).await.is_empty());

    // Seen in the app before the morning: nothing left to tell.
    let (app, _relay) = with_phone().await;
    briefings(&app, "never").await;
    let night = kept_overnight(&app).await;
    sqlx::query("UPDATE cards SET status = 'seen'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(told_after_quiet(&app, night + Duration::hours(6)).await, 0);
}
