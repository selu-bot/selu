//! What is still open from before, and an answer about something else.
//!
//! A scripted model answers here, so these tests pin what the model is
//! given: what a request about another subject carries when something is
//! open from before, and the words of the instructions in both languages.
//! What a real model makes of them is not tested here.

use crate::agents::bundled::default_agent;
use crate::agents::engine::{ChannelKind, TurnParams, noop_sender, run_turn};
use crate::agents::thread as thread_mgr;
use crate::llm::provider::LlmResponse;
use crate::proactive::deliberate::home_pipe;
use crate::proactive::open_loops::{self, NewLoop};
use crate::proactive::test_support::{RecordedCall, TestApp, test_app};

const OPEN_TITLE: &str = "Winning numbers of the 23rd";
const EARLIER_REQUEST: &str = "Did my ticket win anything in the raffle?";
const EARLIER_REPLY: &str =
    "Not so far. The list of the 23rd is not out yet. Shall I look at it tomorrow?";
const UNRELATED: &str = "How long do axolotls live?";

/// The Selu chat with one earlier exchange that left something open, the
/// point kept as pending, and (when `folded`) that exchange in the summary
/// of the chat's older part instead of word for word.
async fn chat_with_something_open(app: &TestApp, folded: bool) -> (String, String) {
    let db = &app.state.db;
    let pipe_id = home_pipe(db, &app.user_id).await.unwrap();
    let thread_id = thread_mgr::find_or_create_singleton_thread(db, &pipe_id, &app.user_id, "main")
        .await
        .unwrap();
    for (id, role, content, at) in [
        ("m1", "user", EARLIER_REQUEST, "2020-05-06T08:00:00.000"),
        ("m2", "assistant", EARLIER_REPLY, "2020-05-06T08:00:05.000"),
    ] {
        sqlx::query(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(&pipe_id)
        .bind(&thread_id)
        .bind(role)
        .bind(content)
        .bind(at)
        .execute(db)
        .await
        .unwrap();
    }
    if folded {
        sqlx::query("UPDATE threads SET summary = ?, summary_through = 'm2' WHERE id = ?")
            .bind(
                "Raffle: nothing won so far. Open: the list of the 23rd, offer to look unanswered.",
            )
            .bind(&thread_id)
            .execute(db)
            .await
            .unwrap();
    }
    open_loops::add(
        db,
        &app.user_id,
        &NewLoop {
            kind: "question".into(),
            title: OPEN_TITLE.into(),
            created_by: "user".into(),
            ..NewLoop::default()
        },
    )
    .await
    .unwrap();
    (pipe_id, thread_id)
}

/// One request in the Selu chat; what the model was given for it.
async fn ask(app: &TestApp, pipe_id: &str, thread_id: &str, message: &str) -> RecordedCall {
    app.model
        .push(LlmResponse::Text("Ten to fifteen years.".into()))
        .await;
    let before = app.model.calls().await.len();
    run_turn(
        &app.state,
        TurnParams {
            pipe_id: pipe_id.to_string(),
            user_id: app.user_id.clone(),
            message: message.to_string(),
            thread_id: thread_id.to_string(),
            channel_kind: ChannelKind::Interactive,
            skip_user_persist: false,
            client_message_id: None,
            enable_streaming: false,
            inbound_attachments: Vec::new(),
            location_context: None,
            proactive: None,
            run_id: None,
            trail: Default::default(),
            extras: Default::default(),
        },
        noop_sender(),
    )
    .await
    .unwrap();
    app.model.calls().await[before].clone()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
async fn a_request_about_something_else_is_given_no_list_of_what_is_open() {
    let app = test_app().await;
    let (pipe_id, thread_id) = chat_with_something_open(&app, false).await;
    let call = ask(&app, &pipe_id, &thread_id, UNRELATED).await;

    // The pending point is kept, and is no part of what the turn is given:
    // it is only read with a tool, when the person asks what is open.
    let given = call.text();
    assert!(!given.contains(OPEN_TITLE), "{given}");
    assert!(call.tool_names.iter().any(|name| name == "open_loop_list"));

    // The earlier exchange is there as what was said, so the Selu knows it
    // when the person returns to it …
    let said: Vec<String> = call
        .messages
        .iter()
        .map(|message| message.content.as_text().to_string())
        .collect();
    assert!(said.iter().any(|text| text.ends_with(EARLIER_REQUEST)));
    assert!(said.iter().any(|text| text == EARLIER_REPLY));
    // … and the request it answers is the last thing it reads.
    assert!(said.last().unwrap().ends_with(UNRELATED), "{said:?}");

    // What it is told about such a moment, in the rules of every chat turn.
    let system = one_line(&said[0]);
    for expected in [
        "An answer holds what was asked now, and nothing else.",
        "stays out of an answer about another subject: do not add it at the end, do not offer \
         it again and do not list what is open.",
        "It comes up when the person returns to that subject, when they ask what is open, or \
         when you learn something new about it.",
        "What is pending is kept there, not repeated in your replies. A reply about something \
         else does not end with it: no reminder of it, no renewed offer, no list of what is open.",
        "Apart from that it is brought up once, by a look you take on your own at a later \
         moment, as a card.",
        // Finishing the job at hand is still wanted.
        "When part of what was just asked is still open and your tools can settle it now, \
         settle it before you answer; do not hand it back as an offer.",
        "when the answer depends on how things are now, look again.",
    ] {
        assert!(system.contains(&one_line(expected)), "missing: {expected}");
    }
}

#[tokio::test]
async fn what_the_summary_of_the_chat_notes_as_open_is_marked_as_no_list_to_remind_of() {
    let app = test_app().await;
    let (pipe_id, thread_id) = chat_with_something_open(&app, true).await;
    let call = ask(&app, &pipe_id, &thread_id, UNRELATED).await;

    let said: Vec<String> = call
        .messages
        .iter()
        .map(|message| message.content.as_text().to_string())
        .collect();
    // The older part travels as the summary only, with what it notes as open.
    assert!(!said.iter().any(|text| text == EARLIER_REPLY));
    let summary = said
        .iter()
        .find(|text| text.starts_with("## Earlier in this chat"))
        .expect("the summary of the older part");
    assert!(summary.contains("offer to look unanswered"));
    assert!(one_line(summary).contains(
        "What it notes as open or unanswered is there so that you know it when the user \
         returns to it; it is no list to work through or to remind the user of, and it stays \
         out of a reply about something else."
    ));
    assert!(!call.text().contains(OPEN_TITLE));
}

#[test]
fn the_instructions_say_the_same_in_english_and_german() {
    let selu = default_agent();
    let english = one_line(selu.localized_system_prompt("en"));
    let german = one_line(selu.localized_system_prompt("de"));
    for (en, de) in [
        (
            "An answer holds what was asked now, and nothing else.",
            "Eine Antwort enthält das, worum jetzt gebeten wurde, und sonst nichts.",
        ),
        (
            "Something that is still open from before — a job that was not finished, a \
             question or an offer of yours that got no answer — stays out of an answer about \
             another subject: do not add it at the end, do not offer it again and do not list \
             what is open.",
            "Was von früher noch offen ist – eine Aufgabe, die nicht fertig wurde, eine Frage \
             oder ein Angebot von dir ohne Antwort –, bleibt aus einer Antwort zu einem anderen \
             Thema heraus: Häng es nicht ans Ende, biete es nicht noch einmal an und zähl nicht \
             auf, was offen ist.",
        ),
        (
            "It comes up when the person returns to that subject, when they ask what is open, \
             or when you learn something new about it.",
            "Es kommt zur Sprache, wenn der Mensch auf dieses Thema zurückkommt, wenn er fragt, \
             was offen ist, oder wenn du etwas Neues dazu erfährst.",
        ),
        (
            "Nothing is lost by that: what is open is kept, and you bring it up once by \
             yourself at a quiet moment.",
            "Dabei geht nichts verloren: Was offen ist, bleibt festgehalten, und du sprichst es \
             einmal von dir aus an, in einem ruhigen Moment.",
        ),
        (
            "When part of what was just asked is still open and your tools can settle it now, \
             settle it before you answer; do not hand it back as an offer.",
            "Ist ein Teil von dem, worum gerade gebeten wurde, noch offen und deine Werkzeuge \
             können ihn jetzt klären, dann kläre ihn, bevor du antwortest; gib ihn nicht als \
             Angebot zurück.",
        ),
        (
            "may refer back to it when it helps with what is asked now.",
            "darfst darauf zurückkommen, wenn es bei dem hilft, worum jetzt gebeten wurde.",
        ),
    ] {
        assert!(english.contains(&one_line(en)), "English lacks: {en}");
        assert!(german.contains(&one_line(de)), "German lacks: {de}");
    }
}
