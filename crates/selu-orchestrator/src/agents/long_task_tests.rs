//! A task that needs many steps, end to end: a turn through the engine with
//! the scripted model and a skill's stand-in container.
//!
//! - how far a turn goes is the person's setting,
//! - the Selu is told before its steps run out,
//! - at the end there is a reply and the work stays,
//! - "go on" carries on without starting over,
//! - a turn that is getting somewhere is given more, one that goes in
//!   circles is stopped,
//! - and what a tool says when it fails reaches the model, marked, cut,
//!   and nowhere near the log.

use serde_json::{Value, json};

use crate::agents::engine::{ChannelKind, TurnOutput, TurnParams, noop_sender, run_turn};
use crate::agents::noticed::RunTrail;
use crate::llm::allowance::{self, Paused};
use crate::llm::provider::LlmResponse;
use crate::proactive::test_support::{
    CapturedLog, Fixture, RecordedCall, TestApp, install_fixture, test_app,
};

/// The diary's reading tool as the model calls it, and as the skill knows it.
const LIST: &str = "daybook-diary__list_entries";
const LIST_BARE: &str = "list_entries";
const REQUEST: &str = "Find everything planned for the summer fete.";

async fn diary(app: &TestApp) -> Fixture {
    let fixture = install_fixture(app, "diary").await;
    fixture.set_up(app).await;
    fixture
}

async fn settings(app: &TestApp, changes: Value) {
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &changes,
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
}

/// A conversation of its own: `(pipe_id, thread_id)`.
async fn conversation(app: &TestApp) -> (String, String) {
    let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
        .await
        .unwrap();
    let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
        .await
        .unwrap();
    (pipe_id, thread.id.to_string())
}

async fn turn_with(
    app: &TestApp,
    (pipe_id, thread_id): &(String, String),
    message: &str,
    trail: RunTrail,
) -> TurnOutput {
    run_turn(
        &app.state,
        TurnParams {
            pipe_id: pipe_id.clone(),
            user_id: app.user_id.clone(),
            message: message.to_string(),
            thread_id: thread_id.clone(),
            channel_kind: ChannelKind::Interactive,
            skip_user_persist: false,
            client_message_id: None,
            enable_streaming: false,
            inbound_attachments: Vec::new(),
            location_context: None,
            proactive: None,
            run_id: None,
            trail,
            extras: Default::default(),
        },
        noop_sender(),
    )
    .await
    .expect("the turn ends with an answer, not with a failure")
}

async fn turn(app: &TestApp, at: &(String, String), message: &str) -> TurnOutput {
    turn_with(app, at, message, Default::default()).await
}

/// The model asks for the diary `count` times, a different stretch of days
/// each time, and each time the diary answers something new.
async fn rounds_that_find_something(app: &TestApp, fixture: &Fixture, from: usize, count: usize) {
    for n in from..from + count {
        app.model.push_tool_call(LIST, json!({ "days": n })).await;
        fixture
            .fake
            .respond_once(LIST_BARE, json!({ "entries": [format!("entry-{n}")] }))
            .await;
    }
}

/// The model asks the very same thing `count` times.
async fn rounds_that_repeat(app: &TestApp, count: usize) {
    for _ in 0..count {
        app.model.push_tool_call(LIST, json!({ "days": 7 })).await;
    }
}

fn says(call: &RecordedCall, text: &str) -> bool {
    call.text().contains(text)
}

/// Whether the server put a note of its own in front of the model for this
/// call (the system prompt, which says what such a note is, does not count).
fn noted(call: &RecordedCall) -> bool {
    call.messages.iter().any(|message| {
        message.role != "system" && message.content.as_text().starts_with(allowance::NOTE_MARK)
    })
}

/// What the conversation holds, oldest first: `(role, content, paused)`.
async fn stored(app: &TestApp, thread_id: &str) -> Vec<(String, String, bool)> {
    sqlx::query_as::<_, (String, String, i64)>(
        "SELECT role, content, paused FROM messages WHERE thread_id = ?
         ORDER BY created_at, rowid",
    )
    .bind(thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
    .into_iter()
    .map(|(role, content, paused)| (role, content, paused != 0))
    .collect()
}

// ── The limit is a setting ───────────────────────────────────────────────────

#[tokio::test]
async fn how_many_rounds_a_turn_may_take_is_the_persons_setting() {
    // Forty rounds are more than the old fixed 32 and fit the default.
    let app = test_app().await;
    let fixture = diary(&app).await;
    rounds_that_find_something(&app, &fixture, 0, 40).await;
    app.model
        .push(LlmResponse::Text("Here is all of it.".into()))
        .await;
    let output = turn(&app, &conversation(&app).await, REQUEST).await;
    assert_eq!(output.reply_text, "Here is all of it.");
    assert!(!output.paused);
    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 40);
    assert_eq!(app.model.calls().await.len(), 41);

    // Set to short, the same task stops after thirty rounds — with an answer.
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    rounds_that_find_something(&app, &fixture, 0, 30).await;
    app.model
        .push(LlmResponse::Text("I got through thirty.".into()))
        .await;
    rounds_that_find_something(&app, &fixture, 30, 10).await;
    let output = turn(&app, &conversation(&app).await, REQUEST).await;
    assert_eq!(output.reply_text, "I got through thirty.");
    assert!(output.paused);
    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 30);
    // Thirty rounds and the last answer.
    assert_eq!(app.model.calls().await.len(), 31);
}

// ── The warning before the limit ─────────────────────────────────────────────

#[tokio::test]
async fn before_its_steps_run_out_the_selu_is_told_how_many_are_left() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    rounds_that_find_something(&app, &fixture, 0, 30).await;
    app.model
        .push(LlmResponse::Text("I got through thirty.".into()))
        .await;
    turn(&app, &conversation(&app).await, REQUEST).await;

    let calls = app.model.calls().await;
    // Nothing is said while there is plenty left …
    for call in &calls[..25] {
        assert!(!noted(call));
    }
    // … then every round says how many are left, down to the last.
    for (round, left) in [(25, 5), (26, 4), (27, 3), (28, 2)] {
        assert!(
            says(
                &calls[round],
                &format!("{left} steps are left in this turn")
            ),
            "round {round}"
        );
    }
    assert!(says(&calls[29], "This is the last step of this turn"));
    // The note comes from the server, as its own message after the tool
    // results — not inside what a tool answered.
    let note = calls[25].messages.last().unwrap();
    assert_eq!(note.role, "user");
    assert_eq!(note.content.as_text(), allowance::steps_left_note(5));
    // And the model knows what such a note is.
    assert!(
        calls[0].messages[0]
            .content
            .as_text()
            .contains("## Long tasks")
    );
    // None of it is kept in the conversation.
    assert!(
        stored(&app, &conversation_of(&app).await)
            .await
            .iter()
            .all(|(_, content, _)| !content.contains(allowance::NOTE_MARK))
    );
}

/// The one conversation a test that made a single one has.
async fn conversation_of(app: &TestApp) -> String {
    sqlx::query_scalar("SELECT thread_id FROM messages LIMIT 1")
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

// ── The reply at the limit ───────────────────────────────────────────────────

#[tokio::test]
async fn at_the_limit_the_turn_ends_with_a_real_reply_and_its_work_stays() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    rounds_that_find_something(&app, &fixture, 0, 30).await;
    app.model
        .push(LlmResponse::Text(
            "So far I found thirty entries; the autumn ones are still open. Say go on.".into(),
        ))
        .await;
    let at = conversation(&app).await;
    let output = turn(&app, &at, REQUEST).await;

    // The model was asked for one last answer, in the server's words, and
    // what it wrote is the reply.
    let calls = app.model.calls().await;
    let last = calls.last().unwrap();
    assert_eq!(
        last.messages.last().unwrap().content.as_text(),
        allowance::wrap_up_note(Paused::OutOfSteps)
    );
    assert!(
        output
            .reply_text
            .starts_with("So far I found thirty entries")
    );
    assert!(output.paused && !output.stopped);

    // The request, every call with its answer, and the reply — marked as
    // the reply of a turn that waits to be continued.
    let kept = stored(&app, &at.1).await;
    assert_eq!(kept.len(), 1 + 30 * 2 + 1);
    assert_eq!(kept[0].0, "user");
    assert!(kept[2].1.contains("entry-0") && kept[60].1.contains("entry-29"));
    let reply = kept.last().unwrap();
    assert_eq!((reply.0.as_str(), reply.2), ("assistant", true));
    assert!(kept[..kept.len() - 1].iter().all(|(_, _, paused)| !paused));

    // The apps get it with the message, to offer "go on".
    let page = crate::services::conversations::page_messages(
        &app.state.db,
        &at.1,
        &crate::services::conversations::MessagePart::Newest,
        5,
    )
    .await
    .unwrap();
    let newest = page.unwrap().messages.pop().unwrap();
    assert!(newest.paused);
    assert_eq!(serde_json::to_value(&newest).unwrap()["paused"], true);
}

#[tokio::test]
async fn a_model_that_gives_no_last_answer_does_not_leave_the_person_with_nothing() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    // Asked for its last answer, the model asks for the diary once more.
    rounds_that_find_something(&app, &fixture, 0, 31).await;
    let at = conversation(&app).await;
    let output = turn(&app, &at, REQUEST).await;

    let language = crate::i18n::user_language(&app.state.db, &app.user_id).await;
    assert_eq!(
        output.reply_text,
        crate::i18n::t(&language, "chat.paused.not_done")
    );
    assert!(output.paused);
    // The call it asked for instead was not carried out.
    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 30);
    let kept = stored(&app, &at.1).await;
    assert_eq!(kept.last().unwrap().1, output.reply_text);

    // Both languages say it, and say how to go on.
    assert!(crate::i18n::t("en", "chat.paused.not_done").contains("go on"));
    assert!(crate::i18n::t("de", "chat.paused.not_done").contains("mach weiter"));
    assert_ne!(
        crate::i18n::t("de", "chat.paused.stuck"),
        crate::i18n::t("en", "chat.paused.stuck")
    );
}

// ── "Go on" ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn go_on_carries_on_from_where_the_turn_stopped_with_a_fresh_allowance() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    rounds_that_find_something(&app, &fixture, 0, 30).await;
    app.model
        .push(LlmResponse::Text(
            "Thirty entries so far; autumn is open.".into(),
        ))
        .await;
    let at = conversation(&app).await;
    assert!(turn(&app, &at, REQUEST).await.paused);

    // The person says go on: two more rounds, then it is done.
    rounds_that_find_something(&app, &fixture, 30, 2).await;
    app.model
        .push(LlmResponse::Text("That is all of it: 32 entries.".into()))
        .await;
    let output = turn(&app, &at, "Go on").await;
    assert_eq!(output.reply_text, "That is all of it: 32 entries.");
    assert!(!output.paused);

    let calls = app.model.calls().await;
    // The first call of the new turn has all of the paused work in front
    // of it — more than a turn ordinarily reads: the request, the first
    // answer and the last, and what the paused turn said at its end.
    let first = &calls[31];
    assert!(first.messages.len() > 60, "{}", first.messages.len());
    let text = first.text();
    for expected in [
        REQUEST,
        "entry-0",
        "entry-29",
        "Thirty entries so far; autumn is open.",
        "Go on",
    ] {
        assert!(text.contains(expected), "{expected}");
    }
    // It is told, by the server, to continue and not to start over —
    // between the paused answer and the person's words.
    let note = allowance::continue_note();
    let place = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle}"));
    assert!(place("Thirty entries so far") < place(&note));
    assert!(place(&note) < place("Go on"));
    // No call was made a second time: the diary was asked 32 times in all.
    let asked: Vec<Value> = fixture
        .fake
        .calls_of(LIST_BARE)
        .await
        .into_iter()
        .map(|call| call.args["days"].clone())
        .collect();
    assert_eq!(asked, (0..32).map(|n| json!(n)).collect::<Vec<_>>());
    // A fresh allowance: nothing about steps running out.
    assert!(!says(first, "are left in this turn"));

    // Once the work is done, the next turn is an ordinary one again.
    app.model.push(LlmResponse::Text("Gladly.".into())).await;
    turn(&app, &at, "Thanks").await;
    let after = app.model.calls().await;
    let ordinary = after.last().unwrap();
    assert!(!says(ordinary, &note));
    assert!(ordinary.messages.len() < 60, "{}", ordinary.messages.len());
}

#[tokio::test]
async fn work_that_was_continued_and_paused_again_still_knows_what_was_asked() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    let at = conversation(&app).await;
    for (from, message) in [(0, REQUEST), (30, "Go on")] {
        rounds_that_find_something(&app, &fixture, from, 30).await;
        app.model
            .push(LlmResponse::Text(format!("Paused after {}.", from + 30)))
            .await;
        assert!(turn(&app, &at, message).await.paused);
    }
    app.model.push(LlmResponse::Text("Done.".into())).await;
    turn(&app, &at, "Go on").await;

    let calls = app.model.calls().await;
    let text = calls.last().unwrap().text();
    for expected in [REQUEST, "entry-0", "entry-59", "Paused after 60."] {
        assert!(text.contains(expected), "{expected}");
    }
    // Said once, where the newest paused answer ends.
    assert_eq!(text.matches(&allowance::continue_note()).count(), 1);
}

#[tokio::test]
async fn paused_work_in_the_selu_chat_is_not_folded_into_its_summary() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(
        &app,
        json!({ "task_length": "short", "task_extend": false }),
    )
    .await;
    let at = crate::agents::main_thread::get_or_create(&app.state.db, &app.user_id)
        .await
        .unwrap();
    rounds_that_find_something(&app, &fixture, 0, 30).await;
    app.model
        .push(LlmResponse::Text("Thirty so far.".into()))
        .await;
    assert!(turn(&app, &at, REQUEST).await.paused);

    let fold = || async {
        crate::agents::main_thread::fold_until_within_budget(
            &app.state,
            &at.1,
            &app.user_id,
            "en",
            Default::default(),
        )
        .await
        .unwrap()
    };
    // Sixty-two messages are far over the budget, and stay word for word.
    assert_eq!(fold().await, 0);

    // Continued and finished, the conversation is folded as always: by
    // this call, or by the fold the turn itself started in the background,
    // whichever of the two gets there first.
    app.model.push(LlmResponse::Text("All done.".into())).await;
    assert!(!turn(&app, &at, "Go on").await.paused);
    let mut folded = fold().await > 0;
    for _ in 0..200 {
        if folded {
            break;
        }
        folded = sqlx::query_scalar::<_, Option<String>>(
            "SELECT summary_through FROM threads WHERE id = ?",
        )
        .bind(&at.1)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
        .is_some();
        if !folded {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    assert!(folded);
}

// ── More when it goes well, an early end when it goes in circles ─────────────

#[tokio::test]
async fn a_turn_that_is_getting_somewhere_is_given_more_up_to_a_bound() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(&app, json!({ "task_length": "short" })).await;
    // Every round finds something new, for longer than anything allows.
    rounds_that_find_something(&app, &fixture, 0, 44).await;
    app.model
        .push(LlmResponse::Text("Forty-four so far.".into()))
        .await;
    rounds_that_find_something(&app, &fixture, 44, 6).await;
    let output = turn(&app, &conversation(&app).await, REQUEST).await;

    // Thirty, and twice a quarter more: 44, and then it ends with an answer.
    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 44);
    assert_eq!(output.reply_text, "Forty-four so far.");
    assert!(output.paused);
    let most = crate::persona::Persona {
        task_length: "short".into(),
        ..Default::default()
    }
    .allowance()
    .most_rounds();
    assert_eq!(most, 44);

    let calls = app.model.calls().await;
    // Where it would have been told to finish it was given more instead,
    // and only heard of the end when nothing more could be given.
    assert!(!noted(&calls[25]));
    assert!(!noted(&calls[32]));
    assert!(says(&calls[39], "5 steps are left in this turn"));
    assert!(says(&calls[43], "This is the last step of this turn"));
}

#[tokio::test]
async fn a_turn_that_finds_nothing_new_any_more_is_not_given_more() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    // It may go on when stuck, so that only "more or not" is in question.
    settings(
        &app,
        json!({ "task_length": "short", "task_stop_when_stuck": false }),
    )
    .await;
    rounds_that_find_something(&app, &fixture, 0, 20).await;
    fixture
        .fake
        .respond(LIST_BARE, json!({ "entries": ["the same again"] }))
        .await;
    rounds_that_repeat(&app, 10).await;
    app.model
        .push(LlmResponse::Text("Thirty, nothing new lately.".into()))
        .await;
    let output = turn(&app, &conversation(&app).await, REQUEST).await;

    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 30);
    assert!(output.paused);
    let calls = app.model.calls().await;
    assert!(says(&calls[25], "5 steps are left in this turn"));
}

#[tokio::test]
async fn a_turn_that_makes_the_same_failing_call_again_and_again_is_stopped_early() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    fixture
        .fake
        .respond(LIST_BARE, json!({ "error": "the diary is locked" }))
        .await;
    rounds_that_repeat(&app, 3).await;
    app.model
        .push(LlmResponse::Text(
            "I could not open the diary: it says it is locked.".into(),
        ))
        .await;
    let at = conversation(&app).await;
    let output = turn(&app, &at, REQUEST).await;

    // Three times, not sixty: then the last answer.
    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 3);
    assert_eq!(
        output.reply_text,
        "I could not open the diary: it says it is locked."
    );
    assert!(output.paused);
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 4);
    // After the second failure it was told not to make the call a third time …
    assert!(!noted(&calls[1]));
    assert_eq!(
        calls[2].messages.last().unwrap().content.as_text(),
        allowance::same_failure_note(2)
    );
    // … and after the third, why it has to stop.
    assert_eq!(
        calls[3].messages.last().unwrap().content.as_text(),
        allowance::wrap_up_note(Paused::Stuck)
    );
    assert!(stored(&app, &at.1).await.last().unwrap().2);
}

#[tokio::test]
async fn with_the_early_stop_switched_off_it_keeps_trying() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    settings(&app, json!({ "task_stop_when_stuck": false })).await;
    fixture
        .fake
        .respond(LIST_BARE, json!({ "error": "the diary is locked" }))
        .await;
    rounds_that_repeat(&app, 6).await;
    app.model
        .push(LlmResponse::Text("It stays locked.".into()))
        .await;
    let output = turn(&app, &conversation(&app).await, REQUEST).await;

    assert_eq!(fixture.fake.calls_of(LIST_BARE).await.len(), 6);
    assert_eq!(output.reply_text, "It stays locked.");
    assert!(!output.paused);
}

// ── What a tool says when it fails ───────────────────────────────────────────

#[tokio::test]
async fn what_a_failed_tool_said_and_sent_reaches_the_model_marked_and_not_the_log() {
    let (log, _capturing) = CapturedLog::start();
    let app = test_app().await;
    let fixture = diary(&app).await;
    fixture
        .fake
        .respond_once(
            LIST_BARE,
            json!({
                "error": "return not in function (Anna's private note)",
                "snapshot": "<html>Dear Anna, your appointment …</html>",
                "url": "https://example.org/club",
            }),
        )
        .await;
    app.model.push_tool_call(LIST, json!({ "days": 1 })).await;
    app.model
        .push(LlmResponse::Text("That did not work.".into()))
        .await;
    let trail = RunTrail::chat("run-1".into());
    let at = conversation(&app).await;
    turn_with(&app, &at, REQUEST, trail.clone()).await;

    // The model reads one object: failed, core's words first, then the
    // skill's own error and what else it sent.
    let calls = app.model.calls().await;
    let result = calls[1].messages.last().unwrap();
    assert_eq!(result.role, "tool");
    assert!(result.is_error);
    let text = result.content.as_text();
    assert!(text.starts_with(r#"{"status":"failed","note":"This tool call FAILED."#));
    let read: Value = serde_json::from_str(text).unwrap();
    assert_eq!(read["status"], "failed");
    assert_eq!(read["note"], crate::agents::failed_call::NOTE);
    assert_eq!(read["tool"], LIST);
    assert_eq!(
        read["error"],
        "return not in function (Anna's private note)"
    );
    assert_eq!(
        read["data"],
        json!({
            "snapshot": "<html>Dear Anna, your appointment …</html>",
            "url": "https://example.org/club",
        })
    );
    // It is content from outside, like any answer of a skill.
    assert!(trail.has_read_source_content());
    // It is what the conversation keeps, so a later turn reads it too.
    let kept = stored(&app, &at.1).await;
    assert_eq!(kept[2].0, "tool");
    assert_eq!(kept[2].1, text);

    // The log says that the call failed and nothing of what was said.
    let logged = log.text();
    assert!(logged.contains("the tool answered with an error"));
    for private in [
        "return not in function",
        "Anna",
        "appointment",
        "example.org",
    ] {
        assert!(!logged.contains(private), "{private} is in the log");
    }
}

#[tokio::test]
async fn a_long_error_and_long_data_are_cut_to_fit() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    fixture
        .fake
        .respond_once(
            LIST_BARE,
            json!({
                "error": "e".repeat(5_000),
                "snapshot": "Seite mit Umlauten äöü ".repeat(4_000),
            }),
        )
        .await;
    // And a tool that only fills the error field of its reply.
    fixture
        .fake
        .fail_next_saying(LIST_BARE, "no such diary")
        .await;
    app.model.push_tool_call(LIST, json!({ "days": 1 })).await;
    app.model.push_tool_call(LIST, json!({ "days": 2 })).await;
    app.model.push(LlmResponse::Text("No luck.".into())).await;
    turn(&app, &conversation(&app).await, REQUEST).await;

    let calls = app.model.calls().await;
    let text = calls[1]
        .messages
        .last()
        .unwrap()
        .content
        .as_text()
        .to_string();
    assert!(text.len() <= crate::agents::failed_call::MAX_BYTES);
    let read: Value = serde_json::from_str(&text).unwrap();
    let error = read["error"].as_str().unwrap();
    assert!(error.chars().count() < crate::agents::failed_call::MAX_ERROR_CHARS + 20);
    assert!(error.ends_with("[…cut]"));
    assert!(read.get("data").is_none());
    assert!(
        read["data_cut"]
            .as_str()
            .unwrap()
            .starts_with(r#"{"snapshot":"Seite mit Umlauten"#)
    );

    let second: Value =
        serde_json::from_str(calls[2].messages.last().unwrap().content.as_text()).unwrap();
    assert_eq!(second["status"], "failed");
    assert_eq!(second["error"], "no such diary");
    assert!(second.get("data").is_none());
}
