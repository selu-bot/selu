use super::*;
use crate::llm::provider::LlmResponse;
use crate::notifications::outbox::tests::pair_phone;
use crate::notifications::relay::tests::RecordingRelay;
use crate::proactive::deliberate::run_for_user;
use crate::proactive::test_support::{TestApp, set_local_hour, test_app};
use crate::proactive::tools::PROPOSE_CARD;
use crate::services::home;
use serde_json::{Value, json};

/// A signal of a kind core has never heard of, waiting for a closer look.
async fn waiting_signal(app: &TestApp, id: &str) {
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, received_at, status, tier)
         VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, 'An entry', '{}',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(id)
    .bind(&app.user_id)
    .bind(id)
    .execute(&app.state.db)
    .await
    .unwrap();
}

/// A card as a proactive run makes it, with whatever is added to the proposal.
async fn card_from_a_look(app: &TestApp, title: &str, extra: Value) -> Card {
    waiting_signal(app, &format!("signal-{title}")).await;
    let mut args = json!({ "title": title, "body_md": "Details.", "why": "It matters this week.",
                           "topic_key": format!("topic:{title}"), "importance": 85, "urgency": "now" });
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    app.model.push_tool_call(PROPOSE_CARD, args).await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM cards WHERE title = ?")
        .bind(title)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    cards::get(&app.state.db, &app.user_id, &id)
        .await
        .unwrap()
        .unwrap()
}

type Stats = (String, i64, i64, i64, i64, i64, i64);

async fn stats(app: &TestApp) -> Vec<Stats> {
    sqlx::query_as(
        "SELECT topic_key, delivered, opened, acted, dismissed, useful, not_useful
         FROM attention_stats WHERE user_id = ? ORDER BY topic_key",
    )
    .bind(&app.user_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

async fn rules(app: &TestApp) -> Vec<(String, String, i64)> {
    sqlx::query_as("SELECT effect, rule_text, active FROM attention_rules WHERE user_id = ? ORDER BY created_at, rowid")
        .bind(&app.user_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
}

/// What the user does with cards is counted under the card's topic and under
/// the kind of thing it came from — whatever kind that is.
#[tokio::test]
async fn what_the_user_does_with_cards_is_counted_for_the_cheap_tier() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let first = card_from_a_look(&app, "Invoice", json!({})).await;
    let second = card_from_a_look(&app, "Receipt", json!({})).await;
    let row = |key: &str, d, o, a, x, u, n| (key.to_string(), d, o, a, x, u, n);
    assert_eq!(
        stats(&app).await,
        vec![
            row("skill:ledger.entry", 2, 0, 0, 0, 0, 0),
            row("topic:invoice", 1, 0, 0, 0, 0, 0),
            row("topic:receipt", 1, 0, 0, 0, 0, 0),
        ]
    );

    // Seen counts for nothing; opened and dismissed count once each.
    set_state(&app.state, &app.user_id, &first.id, UserState::Seen)
        .await
        .unwrap();
    set_state(&app.state, &app.user_id, &first.id, UserState::Opened)
        .await
        .unwrap();
    set_state(&app.state, &app.user_id, &first.id, UserState::Opened)
        .await
        .unwrap();
    set_state(&app.state, &app.user_id, &second.id, UserState::Dismissed)
        .await
        .unwrap();
    set_state(&app.state, &app.user_id, &second.id, UserState::Dismissed)
        .await
        .unwrap();
    assert_eq!(
        stats(&app).await[0],
        row("skill:ledger.entry", 2, 1, 0, 1, 0, 0)
    );

    // Feedback follows the latest answer.
    let card = give_feedback(&app.state, &app.user_id, &first.id, "useful")
        .await
        .unwrap();
    assert_eq!(card.feedback.as_deref(), Some("useful"));
    give_feedback(&app.state, &app.user_id, &first.id, "useful")
        .await
        .unwrap();
    assert_eq!(stats(&app).await[1], row("topic:invoice", 1, 1, 0, 0, 1, 0));
    assert!(rules(&app).await.is_empty());

    give_feedback(&app.state, &app.user_id, &first.id, "less_like_this")
        .await
        .unwrap();
    assert_eq!(stats(&app).await[1], row("topic:invoice", 1, 1, 0, 0, 0, 1));
    assert_eq!(
        rules(&app).await,
        vec![(
            "damp".to_string(),
            "The user wants to hear less of things like \"Invoice\" (about: topic:invoice, skill:ledger.entry)".to_string(),
            1
        )]
    );
    // Changing one's mind replaces the rule.
    give_feedback(&app.state, &app.user_id, &first.id, "more_like_this")
        .await
        .unwrap();
    let after = rules(&app).await;
    assert_eq!(after.len(), 2);
    assert_eq!((after[0].0.as_str(), after[0].2), ("damp", 0));
    assert_eq!((after[1].0.as_str(), after[1].2), ("boost", 1));
    assert_eq!(stats(&app).await[1], row("topic:invoice", 1, 1, 0, 0, 1, 0));

    // A rule in words only never decides in the rule tier; the cheap model reads it.
    let (topic, filter): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT topic_key, cel_filter FROM attention_rules WHERE active = 1")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!((topic, filter), (None, None));

    // Somebody else's card is not there.
    assert!(matches!(
        give_feedback(&app.state, "someone-else", &first.id, "useful").await,
        Err(CardError::NotFound)
    ));
}

#[tokio::test]
async fn a_card_offers_what_was_proposed_and_refuses_what_it_cannot_do() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let card = card_from_a_look(
        &app,
        "Dentist clashes",
        json!({ "actions": [
            { "kind": "tool", "label": "  Move the dentist   to Friday 10:00 " },
            { "kind": "reply", "label": "Something else" }
        ] }),
    )
    .await;
    assert_eq!(
        card.actions,
        json!([
            { "id": "a1", "kind": "tool", "label": "Move the dentist to Friday 10:00" },
            { "id": "a2", "kind": "reply", "label": "Something else" }
        ])
    );
    // The card reached the stream with its buttons.
    let published: String = sqlx::query_scalar(
        "SELECT payload_json FROM conversation_events WHERE event_type = 'card.created' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert!(published.contains("Move the dentist to Friday 10:00"));

    for (bad, problem) in [
        (
            json!([{ "kind": "open", "label": "Open the page" }]),
            "`kind` must be one of tool, reply",
        ),
        (json!([{ "kind": "tool" }]), "every action needs a `label`"),
        (
            json!([{ "kind": "tool", "label": "x".repeat(61) }]),
            "at most 60 characters",
        ),
        (
            json!([{ "label": "a" }, { "label": "b" }, { "label": "c" }, { "label": "d" }]),
            "at most 3 actions",
        ),
        (json!("do it"), "`actions` must be a list"),
    ] {
        let error = cards::Proposal::from_args(&json!({
            "title": "T", "body_md": "B", "why": "W", "importance": 50, "urgency": "today", "actions": bad
        }))
        .unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
}

async fn wait_for_run(app: &TestApp, run_id: &str) -> String {
    for _ in 0..200 {
        let status: String =
            sqlx::query_scalar("SELECT status FROM conversation_runs WHERE id = ?")
                .bind(run_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        if !matches!(status.as_str(), "queued" | "running") {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the run did not finish");
}

/// The button's words are what the Selu is asked, in the user's name, in
/// the Selu chat — once.
#[tokio::test]
async fn a_tool_action_asks_the_selu_in_its_chat_with_the_words_on_the_button() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let card = card_from_a_look(
        &app,
        "Dentist clashes",
        json!({ "actions": [
            { "kind": "tool", "label": "Move the dentist to Friday 10:00" },
            { "kind": "reply", "label": "Something else" }
        ] }),
    )
    .await;
    assert!(matches!(
        perform_action(&app.state, &app.user_id, &card.id, "a9").await,
        Err(CardError::UnknownAction)
    ));
    assert!(matches!(
        perform_action(&app.state, "someone-else", &card.id, "a1").await,
        Err(CardError::NotFound)
    ));

    app.model
        .push(LlmResponse::Text("Done — Friday at ten.".into()))
        .await;
    let calls_before = app.model.calls().await.len();
    let done = perform_action(&app.state, &app.user_id, &card.id, "a1")
        .await
        .unwrap();
    assert_eq!(done.card.status, "acted");
    let run = done.run.expect("the Selu carries it out");
    assert_eq!(wait_for_run(&app, &run.id).await, "completed");

    let (trigger, trigger_ref, thread_id): (String, Option<String>, String) = sqlx::query_as(
        r#"SELECT "trigger", trigger_ref, thread_id FROM conversation_runs WHERE id = ?"#,
    )
    .bind(&run.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(trigger, "card_action");
    assert_eq!(trigger_ref.as_deref(), Some(card.id.as_str()));
    assert_eq!(thread_id, done.conversation_id);
    let kind: String = sqlx::query_scalar("SELECT thread_kind FROM threads WHERE id = ?")
        .bind(&thread_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(kind, "main");
    // The chat shows the card, the request in the user's name, the answer.
    let messages: Vec<(String, String)> = sqlx::query_as(
        "SELECT role, content FROM messages WHERE thread_id = ? ORDER BY created_at, rowid",
    )
    .bind(&thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    let said: Vec<(&str, &str)> = messages
        .iter()
        .map(|(role, content)| (role.as_str(), content.as_str()))
        .collect();
    assert_eq!(
        said,
        vec![
            ("assistant", "**Dentist clashes**\n\nDetails."),
            ("user", "Move the dentist to Friday 10:00"),
            ("assistant", "Done — Friday at ten."),
        ]
    );
    // Which card the words belong to is stored beside them, not in them.
    let about: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT about_card_id, about_card_title FROM messages WHERE thread_id = ?
         ORDER BY created_at, rowid",
    )
    .bind(&thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        about,
        vec![
            (None, None),
            (Some(card.id.clone()), Some("Dentist clashes".to_string())),
            (None, None),
        ]
    );
    // Everybody watching the chat is told the same.
    let announced: String = sqlx::query_scalar(
        "SELECT payload_json FROM conversation_events
         WHERE event_type = 'message.created' AND run_id = ? ORDER BY rowid LIMIT 1",
    )
    .bind(&run.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    let announced: Value = serde_json::from_str(&announced).unwrap();
    assert_eq!(
        announced["message"]["content"],
        "Move the dentist to Friday 10:00"
    );
    assert_eq!(announced["message"]["about_card_id"], card.id.as_str());
    assert_eq!(announced["message"]["about_card_title"], "Dentist clashes");
    // It was an ordinary chat turn: the user's permissions decide what runs.
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), calls_before + 1);
    // The Selu reads which card the button was on, by its id.
    let asked = calls[calls_before]
        .messages
        .last()
        .unwrap()
        .content
        .as_text();
    assert!(
        asked.contains(&format!("About your card {}, titled \"Dentist clashes\", which is in this chat above. A button on it has been used", card.id))
            && asked.ends_with("]\nMove the dentist to Friday 10:00"),
        "{asked}"
    );
    assert!(
        !calls[calls_before]
            .tool_names
            .iter()
            .any(|name| name == PROPOSE_CARD)
    );

    // A card is acted on once.
    assert!(matches!(
        perform_action(&app.state, &app.user_id, &card.id, "a1").await,
        Err(CardError::NotOpen)
    ));
    assert!(matches!(
        perform_action(&app.state, &app.user_id, &card.id, "a2").await,
        Err(CardError::NotOpen)
    ));
    let acted: Vec<i64> = sqlx::query_scalar(
        "SELECT acted FROM attention_stats WHERE user_id = ? ORDER BY topic_key",
    )
    .bind(&app.user_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(acted, vec![1, 1]);
}

#[tokio::test]
async fn a_reply_action_only_opens_the_card_and_a_busy_selu_is_not_interrupted() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;
    let card = card_from_a_look(
        &app,
        "A question",
        json!({ "actions": [ { "kind": "reply", "label": "Answer" }, { "kind": "tool", "label": "Book it" } ] }),
    )
    .await;
    let done = perform_action(&app.state, &app.user_id, &card.id, "a1")
        .await
        .unwrap();
    assert_eq!(done.card.status, "opened");
    assert!(done.run.is_none());
    let (_, main) = outbox::main_thread(&app.state.db, &app.user_id)
        .await
        .unwrap();
    assert_eq!(done.conversation_id, main);

    // While the Selu answers something else, the card stays as it is.
    sqlx::query("INSERT INTO conversation_runs (id, thread_id, user_id, client_message_id, status) VALUES ('busy', ?, ?, 'c-busy', 'running')")
        .bind(&main)
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert!(matches!(
        perform_action(&app.state, &app.user_id, &card.id, "a2").await,
        Err(CardError::Busy)
    ));
    let status: String = sqlx::query_scalar("SELECT status FROM cards WHERE id = ?")
        .bind(&card.id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(status, "opened");
}

#[tokio::test]
async fn a_snoozed_card_goes_away_and_comes_back_at_its_time_with_a_notification() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 12).await;
    let card = card_from_a_look(&app, "Invoice", json!({})).await;
    outbox::drain(&app.state).await;
    assert_eq!(relay.sent.lock().await.len(), 1);
    let now = Utc::now();

    for bad in [
        None,
        Some(now - Duration::minutes(1)),
        Some(now + Duration::days(31)),
    ] {
        assert!(matches!(
            snooze(&app.state, &app.user_id, &card.id, bad, now).await,
            Err(CardError::BadSnooze)
        ));
    }
    let updates = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM conversation_events WHERE event_type = 'card.updated' AND user_id = ?",
        )
        .bind(&app.user_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
    };
    let updates_before = updates().await;
    let until = now + Duration::hours(3);
    let snoozed = snooze(&app.state, &app.user_id, &card.id, Some(until), now)
        .await
        .unwrap();
    assert_eq!(snoozed.status, "snoozed");
    assert_eq!(
        snoozed.snoozed_until,
        Some(crate::services::timestamps::to_rfc3339_utc(until))
    );
    // It is out of "For you" until then, and cannot be snoozed twice.
    assert!(
        cards::list(&app.state.db, &app.user_id, OPEN_STATES, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        snooze(&app.state, &app.user_id, &card.id, Some(until), now).await,
        Err(CardError::NotOpen)
    ));

    assert_eq!(
        wake_snoozed(&app.state, now + Duration::hours(2))
            .await
            .unwrap(),
        0
    );
    assert_eq!(wake_snoozed(&app.state, until).await.unwrap(), 1);
    assert_eq!(
        wake_snoozed(&app.state, until).await.unwrap(),
        0,
        "it comes back once"
    );
    // Every open client heard of both: snoozed, and back.
    assert_eq!(updates().await, updates_before + 2);
    outbox::drain(&app.state).await;
    let back = cards::get(&app.state.db, &app.user_id, &card.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back.snoozed_until, None);
    assert!(OPEN_STATES.contains(&back.status.as_str()));
    assert_eq!(relay.sent.lock().await.len(), 2, "the user is told again");
    // It is in the chat once, not twice.
    let in_chat: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE card_id = ?")
        .bind(&card.id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(in_chat, 1);
}

#[tokio::test]
async fn home_is_one_snapshot_of_the_selu_the_cards_the_day_and_what_it_did() {
    let app = test_app().await;
    let db = &app.state.db;
    set_local_hour(&app, 12).await;
    let now = Utc::now();

    // Nothing yet.
    let empty = home::snapshot(db, &app.user_id, now).await.unwrap();
    assert_eq!(
        (empty.selu.state, empty.selu.status_line.as_str()),
        ("quiet", "All quiet.")
    );
    assert!(empty.cards.is_empty() && empty.today.events.is_empty() && empty.activity.is_empty());
    assert_eq!(
        empty.selu.name,
        crate::persona::load_or_default(db, &app.user_id).await.name
    );

    card_from_a_look(&app, "Invoice", json!({})).await;
    card_from_a_look(&app, "Which day suits you?", json!({ "kind": "question" })).await;
    card_from_a_look(&app, "Receipt", json!({})).await;
    let dismissed = card_from_a_look(&app, "Old news", json!({})).await;
    set_state(
        &app.state,
        &app.user_id,
        &dismissed.id,
        UserState::Dismissed,
    )
    .await
    .unwrap();

    // The day: something from a source core has never heard of, today and
    // tomorrow; a reminder later today and one next week.
    sqlx::query("INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash) VALUES ('skill:club', 'skill', 1, '{}', 'h')")
        .execute(db).await.unwrap();
    sqlx::query("INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name) VALUES ('src', ?, 'skill:club', 'fixtures', 'watch', 'Club fixtures')")
        .bind(&app.user_id).execute(db).await.unwrap();
    let stamp = crate::services::timestamps::to_rfc3339_utc;
    for (id, title, starts, data) in [
        ("e1", "Training", now + Duration::hours(1), "{}"),
        ("e2", "Away game", now + Duration::hours(30), "{}"),
        (
            "e3",
            "Club day",
            now - Duration::hours(2),
            r#"{"all_day":true}"#,
        ),
    ] {
        sqlx::query(
            "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, data_json,
                                        starts_at, ends_at, content_hash, observed_at)
             VALUES (?, 'src', 'event', ?, ?, ?, ?, ?, ?, 'h', ?)",
        )
        .bind(&app.user_id).bind(id).bind(id).bind(title).bind(data)
        .bind(stamp(starts)).bind(stamp(starts + Duration::hours(1))).bind(stamp(now))
        .execute(db).await.unwrap();
    }
    use crate::proactive::wakeups::{self, NewWakeup};
    for (reason, due, kind) in [
        (
            "Call the dentist",
            now + Duration::hours(2),
            wakeups::KIND_REMINDER,
        ),
        (
            "Next week's thing",
            now + Duration::days(7),
            wakeups::KIND_REMINDER,
        ),
        (
            "A look of its own",
            now + Duration::hours(1),
            wakeups::KIND_RECHECK,
        ),
    ] {
        wakeups::schedule(
            db,
            &app.user_id,
            &NewWakeup {
                due,
                reason,
                kind,
                recurrence: None,
                created_by: "user_request",
                loop_id: None,
                detail: None,
            },
        )
        .await
        .unwrap();
    }

    let snapshot = home::snapshot(db, &app.user_id, now).await.unwrap();
    assert_eq!(
        (snapshot.selu.state, snapshot.selu.status_line.as_str()),
        ("needs_you", "I need an answer from you.")
    );
    let titles: Vec<&str> = snapshot
        .cards
        .iter()
        .map(|card| card.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Which day suits you?", "Receipt", "Invoice"]);
    let events: Vec<(&str, bool, &str)> = snapshot
        .today
        .events
        .iter()
        .map(|event| (event.title.as_str(), event.all_day, event.source.as_str()))
        .collect();
    assert_eq!(
        events,
        vec![
            ("Club day", true, "Club fixtures"),
            ("Training", false, "Club fixtures")
        ]
    );
    let reminders: Vec<&str> = snapshot
        .today
        .reminders
        .iter()
        .map(|r| r.title.as_str())
        .collect();
    assert_eq!(reminders, vec!["Call the dentist"]);
    assert_eq!(snapshot.activity.len(), 4);
    assert_eq!(snapshot.activity[0].summary, "Told you: Old news");
    assert!(snapshot.event_cursor > 0);

    // The shape clients build on.
    let body = serde_json::to_value(&snapshot).unwrap();
    let keys =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    assert_eq!(
        keys(&body),
        ["activity", "cards", "event_cursor", "selu", "today"]
    );
    assert_eq!(
        keys(&body["selu"]),
        ["look", "name", "state", "status_line"]
    );
    assert_eq!(
        keys(&body["today"]),
        ["date", "events", "reminders", "timezone"]
    );
    assert_eq!(
        keys(&body["today"]["events"][0]),
        ["all_day", "ends_at", "id", "source", "starts_at", "title"]
    );
    assert_eq!(
        keys(&body["today"]["reminders"][0]),
        ["due_at", "id", "repeats", "title"]
    );
    assert!(
        body["cards"][0].get("feedback").is_some()
            && body["cards"][0].get("snoozed_until").is_some()
    );

    assert_eq!(home::status_line("de", 0, 0).1, "Alles ruhig.");
    assert_eq!(home::status_line("de", 1, 0).1, "Eine Sache für dich.");
    assert_eq!(
        home::status_line("en", 3, 0),
        ("has_news", "3 things for you.".to_string())
    );
    assert_eq!(
        home::status_line("de", 4, 2).1,
        "Ich brauche 2 Antworten von dir."
    );
}

/// A card nobody looked at before its time passed counts against what it
/// was about; one that was seen only leaves.
#[tokio::test]
async fn a_card_that_expires_unseen_counts_as_ignored_and_leaves_for_you() {
    let app = test_app().await;
    let db = &app.state.db;
    set_local_hour(&app, 12).await;
    let unseen = card_from_a_look(&app, "Invoice", json!({})).await;
    let seen = card_from_a_look(&app, "Receipt", json!({})).await;
    assert!(unseen.expires_at.is_some(), "a new card has a lifetime");
    set_state(&app.state, &app.user_id, &seen.id, UserState::Seen)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO recall_index (text, user_id, item_type, item_id) VALUES ('invoice', ?, 'card', ?)",
    )
    .bind(&app.user_id)
    .bind(&unseen.id)
    .execute(db)
    .await
    .unwrap();
    let updates = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM conversation_events WHERE event_type = 'card.updated' AND user_id = ?",
        )
        .bind(&app.user_id)
        .fetch_one(db)
        .await
        .unwrap()
    };
    let updates_before = updates().await;
    let now = Utc::now();

    assert_eq!(expire_due(&app.state, now).await.unwrap(), 0, "not yet");
    let later = now + Duration::days(2);
    assert_eq!(expire_due(&app.state, later).await.unwrap(), 2);
    assert_eq!(expire_due(&app.state, later).await.unwrap(), 0, "once");

    let ignored: Vec<(String, i64)> = sqlx::query_as(
        "SELECT topic_key, ignored FROM attention_stats WHERE user_id = ? ORDER BY topic_key",
    )
    .bind(&app.user_id)
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(
        ignored,
        vec![
            ("skill:ledger.entry".to_string(), 1),
            ("topic:invoice".to_string(), 1),
            ("topic:receipt".to_string(), 0),
        ]
    );
    assert_eq!(updates().await, updates_before + 2);
    let home = home::snapshot(db, &app.user_id, later).await.unwrap();
    assert!(home.cards.is_empty());
    assert_eq!(home.selu.state, "quiet");
    let gone = cards::get(db, &app.user_id, &unseen.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(gone.status, "expired");
    let indexed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recall_index WHERE item_id = ?")
        .bind(&unseen.id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(indexed, 0);
    // The cheap tier reads it with the other counts.
    let (picture, _) = crate::proactive::triage::load_picture(
        db,
        &app.user_id,
        &["skill:ledger.entry".to_string()],
        later,
    )
    .await
    .unwrap();
    assert_eq!(
        picture.priors.get("skill:ledger.entry").map(String::as_str),
        Some("shown 2 / opened 0 / dismissed 0 / never looked at 1")
    );
}
