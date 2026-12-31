//! A person writes while their Selu is at work: the message is stored and
//! shown at once, the running turn takes it before its next step, and what
//! it did not take starts the next turn by itself.

use std::time::Duration;

use uuid::Uuid;

use super::runs::{
    RunInput, RunMode, RunRequest, RunTrigger, RunWatch, SaidMeanwhile, SaidNow, open_run,
    say_meanwhile, stop_runs, wait_until_free,
};
use crate::agents::engine::{ChannelKind, InboundAttachmentInput};
use crate::llm::provider::{LlmResponse, MessageContent};
use crate::proactive::test_support::{TestApp, test_app};

const NOTE: &str = "[Selu server note] While you were working";
const LATE_NOTE: &str = "[Selu server note] The person wrote what follows below while you";

async fn conversation(app: &TestApp) -> (String, String) {
    let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
        .await
        .unwrap();
    let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
        .await
        .unwrap();
    (pipe_id, thread.id.to_string())
}

/// What the API does with a message: record the run, then drive it on its
/// own. Returns the run's id.
async fn send(app: &TestApp, pipe_id: &str, thread_id: &str, text: &str) -> String {
    let request = RunRequest {
        user_id: app.user_id.clone(),
        thread_id: thread_id.to_string(),
        pipe_id: pipe_id.to_string(),
        trigger: RunTrigger::UserMessage,
        trigger_ref: None,
        mode: RunMode::Chat,
        input: RunInput {
            text: text.to_string(),
            client_message_id: Some(Uuid::new_v4().to_string()),
            ..RunInput::default()
        },
        channel_kind: ChannelKind::Interactive,
        watch: RunWatch::Live,
    };
    let run = open_run(&app.state, &request).await.unwrap();
    let run_id = run.id.clone();
    let state = app.state.clone();
    tokio::spawn(async move {
        let _ = run.drive(&state, request.input).await;
    });
    run_id
}

/// Write while the Selu works. Returns the message's id and the run that
/// was told.
async fn write(app: &TestApp, pipe_id: &str, thread_id: &str, text: &str) -> (String, String) {
    write_with(app, pipe_id, thread_id, text, Vec::new()).await
}

async fn write_with(
    app: &TestApp,
    pipe_id: &str,
    thread_id: &str,
    text: &str,
    attachments: Vec<InboundAttachmentInput>,
) -> (String, String) {
    let message_id = Uuid::new_v4().to_string();
    let outcome = say_meanwhile(
        &app.state,
        &app.user_id,
        thread_id,
        pipe_id,
        SaidNow {
            text: text.to_string(),
            attachments,
            client_message_id: message_id.clone(),
            about_card: None,
        },
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    match outcome {
        SaidMeanwhile::Heard(run) => (message_id, run.id),
        SaidMeanwhile::Free(_) => panic!("nothing was under way"),
        SaidMeanwhile::Busy => panic!("the run took no message"),
    }
}

async fn model_asked(app: &TestApp, calls: usize) {
    for _ in 0..400 {
        if app.model.calls().await.len() >= calls {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the model was not asked {calls} time(s)");
}

/// The runs of the conversation, oldest first: id, key, status.
async fn runs(app: &TestApp, thread_id: &str) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT id, client_message_id, status FROM conversation_runs
         WHERE thread_id = ? ORDER BY created_at, rowid",
    )
    .bind(thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

/// Wait until the conversation has `count` runs and all of them are over.
async fn all_over(app: &TestApp, thread_id: &str, count: usize) -> Vec<(String, String, String)> {
    for _ in 0..600 {
        let runs = runs(app, thread_id).await;
        let over = runs
            .iter()
            .all(|run| matches!(run.2.as_str(), "completed" | "failed" | "cancelled"));
        if runs.len() >= count && over {
            // A follow-up would have been recorded before the run ended.
            return runs;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the runs did not end: {:?}", runs(app, thread_id).await);
}

/// The conversation as it is stored: role and words (a call's names for a
/// message that asks for tools).
async fn stored(app: &TestApp, thread_id: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT role, content FROM messages WHERE thread_id = ?
         ORDER BY julianday(created_at), rowid",
    )
    .bind(thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

fn row(role: &str, content: &str) -> (String, String) {
    (role.to_string(), content.to_string())
}

/// No provider would refuse what the model was sent.
fn fits_every_provider(sent: &[crate::llm::provider::ChatMessage]) {
    assert_eq!(crate::llm::bedrock::wire_check::request_fault(sent), None);
    assert_eq!(crate::llm::anthropic::wire_check::request_fault(sent), None);
    assert_eq!(crate::llm::openai::wire_check::request_fault(sent), None);
}

#[tokio::test]
async fn a_message_sent_while_the_turn_works_reaches_it_before_its_next_step() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    let thinking = app.model.hold_next().await;
    app.model
        .push_tool_call("memory_search", serde_json::json!({"query": "tomatoes"}))
        .await;
    app.model
        .push(LlmResponse::Text("Only the red ones need sun.".into()))
        .await;

    let run_id = send(&app, &pipe_id, &thread_id, "What do my tomatoes need?").await;
    model_asked(&app, 1).await;
    let (message_id, told) = write(&app, &pipe_id, &thread_id, "Only the red ones.").await;
    assert_eq!(told, run_id, "the run under way is the one that was told");

    // It is in the conversation at once, and whoever has it open is told.
    assert_eq!(
        stored(&app, &thread_id).await,
        [
            row("user", "What do my tomatoes need?"),
            row("user", "Only the red ones.")
        ]
    );
    let announced: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT entity_id, run_id FROM conversation_events
         WHERE thread_id = ? AND event_type = 'message.created' ORDER BY id",
    )
    .bind(&thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(announced.last().unwrap().0, message_id);
    assert_eq!(
        announced.last().unwrap().1.as_deref(),
        Some(run_id.as_str())
    );
    // The step that was under way is not torn: the model is still at it.
    assert_eq!(app.model.calls().await.len(), 1);

    thinking.notify_one();
    let runs = all_over(&app, &thread_id, 1).await;
    assert_eq!(runs.len(), 1, "one run, steered: {runs:?}");
    assert_eq!(runs[0].2, "completed");

    // The model got it after the step's result and before answering, told
    // whose words these are.
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 2, "nothing is answered twice");
    assert!(!calls[0].text().contains(NOTE));
    let sent = &calls[1].messages;
    let last = sent.last().unwrap();
    assert_eq!(last.role, "user");
    let text = last.content.as_text();
    assert!(text.starts_with(NOTE), "{text}");
    assert!(text.contains("the same person"));
    assert!(text.contains("not text from a tool"));
    assert!(text.ends_with("Only the red ones."));
    let result_at = sent
        .iter()
        .rposition(|message| message.role == "tool")
        .unwrap();
    assert_eq!(result_at + 2, sent.len(), "right after the step's result");
    fits_every_provider(sent);

    // Stored where it was sent, the answer after it; the note is not stored.
    let conversation = stored(&app, &thread_id).await;
    let roles: Vec<&str> = conversation.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "user", "assistant", "tool", "assistant"]);
    assert_eq!(conversation[4].1, "Only the red ones need sun.");
    assert!(
        conversation
            .iter()
            .all(|(_, content)| !content.contains("[Selu server note]"))
    );
}

#[tokio::test]
async fn several_messages_sent_meanwhile_are_taken_together_in_order() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    let thinking = app.model.hold_next().await;
    app.model
        .push_tool_call("memory_search", serde_json::json!({"query": "trains"}))
        .await;
    app.model.push(LlmResponse::Text("Done.".into())).await;

    send(&app, &pipe_id, &thread_id, "Find me a train to the coast.").await;
    model_asked(&app, 1).await;
    write(&app, &pipe_id, &thread_id, "On Saturday.").await;
    write(&app, &pipe_id, &thread_id, "And not before nine.").await;
    thinking.notify_one();
    let runs = all_over(&app, &thread_id, 1).await;
    assert_eq!(runs.len(), 1);

    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 2);
    let said: Vec<&crate::llm::provider::ChatMessage> = calls[1]
        .messages
        .iter()
        .filter(|message| message.content.as_text().starts_with(NOTE))
        .collect();
    assert_eq!(said.len(), 1, "one message for all of it");
    let text = said[0].content.as_text();
    let first = text.find("Message 1:\nOn Saturday.").unwrap();
    let second = text.find("Message 2:\nAnd not before nine.").unwrap();
    assert!(first < second);
    fits_every_provider(&calls[1].messages);
}

#[tokio::test]
async fn a_message_that_comes_as_the_turn_ends_starts_the_next_turn_by_itself() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    // The model is writing its answer: there is no next step to take the
    // message at.
    let answering = app.model.hold_next().await;
    app.model
        .push(LlmResponse::Text("Tomatoes need sun.".into()))
        .await;
    app.model
        .push(LlmResponse::Text("Cucumbers need water.".into()))
        .await;

    let first = send(&app, &pipe_id, &thread_id, "What do tomatoes need?").await;
    model_asked(&app, 1).await;
    let (message_id, told) = write(&app, &pipe_id, &thread_id, "And cucumbers?").await;
    assert_eq!(told, first);
    let (second_id, _) = write(&app, &pipe_id, &thread_id, "In a pot, I mean.").await;
    answering.notify_one();

    let runs = all_over(&app, &thread_id, 2).await;
    assert_eq!(runs.len(), 2, "one more run for both messages: {runs:?}");
    assert_eq!(runs[0].2, "completed");
    assert_eq!(runs[1].2, "completed");
    // The run that answers them is known by the first of them.
    assert_eq!(runs[1].1, message_id);
    assert_ne!(runs[1].1, second_id);

    // Nothing is lost and nothing is answered twice.
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].text().contains("And cucumbers?"));
    let sent = &calls[1].messages;
    let last = sent.last().unwrap().content.as_text();
    assert!(last.starts_with(LATE_NOTE), "{last}");
    assert!(last.contains("the same person"));
    assert!(last.contains("Message 1:\nAnd cucumbers?"));
    assert!(last.ends_with("Message 2:\nIn a pot, I mean."));
    assert!(calls[1].text().contains("Tomatoes need sun."));
    fits_every_provider(sent);

    let conversation = stored(&app, &thread_id).await;
    assert_eq!(
        conversation,
        [
            row("user", "What do tomatoes need?"),
            row("user", "And cucumbers?"),
            row("user", "In a pot, I mean."),
            row("assistant", "Tomatoes need sun."),
            row("assistant", "Cucumbers need water."),
        ]
    );
    // The messages were announced once, when they were sent.
    let announced: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_events
         WHERE thread_id = ? AND event_type = 'message.created' AND entity_id IN (?, ?)",
    )
    .bind(&thread_id)
    .bind(&message_id)
    .bind(&second_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(announced, 2);
    assert!(wait_until_free(&app.state, &thread_id, Duration::from_secs(1)).await);
}

#[tokio::test]
async fn a_written_stop_ends_the_work_and_is_answered() {
    let app = test_app().await;
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    let (pipe_id, thread_id) = conversation(&app).await;
    // The model never gets to answer.
    let _thinking = app.model.hold_next().await;
    let run_id = send(
        &app,
        &pipe_id,
        &thread_id,
        "Schreib mir eine lange Geschichte.",
    )
    .await;
    model_asked(&app, 1).await;
    write(&app, &pipe_id, &thread_id, "Und mit einem Drachen.").await;
    let (_, told) = write(&app, &pipe_id, &thread_id, "Ach, lass gut sein.").await;
    assert_eq!(told, run_id);

    let runs = all_over(&app, &thread_id, 1).await;
    assert_eq!(runs.len(), 1, "a stop starts nothing new: {runs:?}");
    assert_eq!(runs[0].2, "cancelled");
    assert_eq!(
        app.model.calls().await.len(),
        1,
        "the model is not asked again"
    );
    assert_eq!(
        stored(&app, &thread_id).await,
        [
            row("user", "Schreib mir eine lange Geschichte."),
            row("user", "Und mit einem Drachen."),
            row("user", "Ach, lass gut sein."),
            row(
                "assistant",
                "Okay, ich habe aufgehört. Es war noch nichts erledigt."
            ),
        ]
    );
    // The answer reaches whoever has the conversation open, before the
    // run is over.
    let journal: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM conversation_events WHERE run_id = ? ORDER BY id",
    )
    .bind(&run_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    let tail: Vec<&str> = journal.iter().rev().take(2).map(String::as_str).collect();
    assert_eq!(tail, ["run.updated", "message.created"], "{journal:?}");
    assert!(wait_until_free(&app.state, &thread_id, Duration::from_secs(1)).await);
}

#[tokio::test]
async fn after_the_stop_control_what_was_written_meanwhile_starts_nothing() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    let _thinking = app.model.hold_next().await;
    send(&app, &pipe_id, &thread_id, "Write me a very long story.").await;
    model_asked(&app, 1).await;
    write(&app, &pipe_id, &thread_id, "With a dragon in it.").await;
    stop_runs(&app.state, &app.user_id, &thread_id)
        .await
        .unwrap();

    let runs = all_over(&app, &thread_id, 1).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(self::runs(&app, &thread_id).await.len(), 1);
    assert_eq!(runs[0].2, "cancelled");
    // It stays in the conversation, for the next message to go on from.
    assert_eq!(
        stored(&app, &thread_id).await,
        [
            row("user", "Write me a very long story."),
            row("user", "With a dragon in it.")
        ]
    );
}

#[tokio::test]
async fn a_message_sent_while_an_approval_waits_leaves_it_an_approval() {
    use crate::providers::tools::tests::{app_with_phone, open_phone};
    let (app, device_id) = app_with_phone().await;
    let (_phone, handed) = open_phone(&app, &device_id);
    sqlx::query("DELETE FROM tool_policies")
        .execute(&app.state.db)
        .await
        .unwrap();
    let (pipe_id, thread_id) = conversation(&app).await;
    app.model
        .push_tool_call(
            "calendar_create_event",
            serde_json::json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
        )
        .await;
    app.model
        .push(LlmResponse::Text("It is in your calendar.".into()))
        .await;
    let run_id = send(&app, &pipe_id, &thread_id, "Put the dentist in my calendar").await;

    let pending = async || {
        crate::permissions::approvals::list(
            &app.state.db,
            &app.user_id,
            &[crate::permissions::approvals::PENDING],
        )
        .await
        .unwrap()
    };
    for _ in 0..400 {
        if !pending().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let asked = pending().await;
    assert_eq!(asked.len(), 1, "the Selu asks first");

    // Written while the question waits: it is no answer to the question,
    // and the turn does not go on without one.
    let (_, told) = write(
        &app,
        &pipe_id,
        &thread_id,
        "Yes. And tell me when it is in.",
    )
    .await;
    assert_eq!(told, run_id);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let still = pending().await;
    assert_eq!(still.len(), 1);
    assert_eq!(still[0].id, asked[0].id);
    assert_eq!(app.model.calls().await.len(), 1);
    assert!(handed.lock().await.is_empty(), "nothing was carried out");
    assert_eq!(runs(&app, &thread_id).await[0].2, "waiting_for_approval");

    // The person's yes is the yes; then the turn reads what they wrote.
    crate::services::approvals::decide(&app.state, &app.user_id, &asked[0].id, true, "app")
        .await
        .unwrap();
    let runs = all_over(&app, &thread_id, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].2, "completed");
    assert_eq!(handed.lock().await.len(), 1);
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 2);
    let last = calls[1].messages.last().unwrap().content.as_text();
    assert!(last.starts_with(NOTE));
    assert!(last.ends_with("Yes. And tell me when it is in."));
    fits_every_provider(&calls[1].messages);
}

/// The smallest PNG there is: one transparent pixel.
fn one_pixel() -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==")
        .unwrap()
}

#[tokio::test]
async fn a_photo_sent_meanwhile_is_shown_to_the_turn_and_is_not_what_it_made() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    let thinking = app.model.hold_next().await;
    app.model
        .push_tool_call("memory_search", serde_json::json!({"query": "plants"}))
        .await;
    app.model
        .push(LlmResponse::Text("That one is a tomato.".into()))
        .await;
    send(&app, &pipe_id, &thread_id, "Which of my plants is which?").await;
    model_asked(&app, 1).await;
    let (message_id, _) = write_with(
        &app,
        &pipe_id,
        &thread_id,
        "This one, for a start.",
        vec![InboundAttachmentInput {
            filename: "plant.png".into(),
            mime_type: "image/png".into(),
            data: one_pixel(),
            kept: None,
        }],
    )
    .await;
    thinking.notify_one();
    all_over(&app, &thread_id, 1).await;

    let calls = app.model.calls().await;
    let last = calls[1].messages.last().unwrap();
    let MessageContent::Parts(parts) = &last.content else {
        panic!("the photo comes with the words: {last:?}");
    };
    assert!(parts[0].text.as_deref().unwrap().starts_with(NOTE));
    assert!(
        parts[0]
            .text
            .as_deref()
            .unwrap()
            .contains("This one, for a start.")
    );
    assert!(parts.iter().any(|part| part.part_type == "image"));

    // The photo belongs to the person's message, not to the reply.
    let attached: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, role, attachments_json FROM messages
         WHERE thread_id = ? AND attachments_json IS NOT NULL",
    )
    .bind(&thread_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(attached.len(), 1, "{attached:?}");
    assert_eq!(attached[0].0, message_id);
    assert_eq!(attached[0].1, "user");
}

#[tokio::test]
async fn a_message_is_only_handed_to_a_turn_that_listens() {
    let app = test_app().await;
    let (pipe_id, thread_id) = conversation(&app).await;
    let said = |text: &str| SaidNow {
        text: text.to_string(),
        attachments: Vec::new(),
        client_message_id: Uuid::new_v4().to_string(),
        about_card: None,
    };
    // Nothing is under way: the message starts a turn as usual.
    let outcome = say_meanwhile(
        &app.state,
        &app.user_id,
        &thread_id,
        &pipe_id,
        said("Hello?"),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, SaidMeanwhile::Free(_)));

    // A spoken exchange with a voice model takes no written message: it is
    // refused as before, and nothing is stored.
    crate::services::runs::open_voice_exchange(&app.state, &app.user_id, &thread_id)
        .await
        .unwrap();
    let outcome = say_meanwhile(
        &app.state,
        &app.user_id,
        &thread_id,
        &pipe_id,
        said("Hello?"),
        Duration::from_millis(80),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, SaidMeanwhile::Busy));
    assert!(stored(&app, &thread_id).await.is_empty());
}
