//! Files a skill hands over, end to end: a turn through the engine with the
//! scripted model and a skill's stand-in container.
//!
//! - what a tool returns as a file is on the reply, for the person to see,
//!   and the model reads its `artifact_id` with what the skill said about it,
//! - a file is kept under the type its content has, never a skill's word,
//! - the same id handed to another tool under `attachments` gives that
//!   skill the file, also after Selu was started again.

use serde_json::{Value, json};

use crate::llm::tool_pictures;
use crate::proactive::test_support::{
    Fixture, RecordedCall, TestApp, chat, install_fixture, test_app,
};

const LIST: &str = "daybook-diary__list_entries";
const LIST_BARE: &str = "list_entries";
const ADD: &str = "daybook-diary__add_entry";
const ADD_BARE: &str = "add_entry";
const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>";

async fn diary(app: &TestApp) -> Fixture {
    let fixture = install_fixture(app, "diary").await;
    fixture.set_up(app).await;
    fixture
}

fn result_read(call: &RecordedCall) -> Value {
    let result = call
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "tool")
        .expect("a tool result");
    serde_json::from_str(result.content.as_text()).expect("the result is JSON")
}

/// What the newest reply of the person's conversations carries as files.
async fn files_on_the_last_reply(app: &TestApp) -> Vec<Value> {
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT attachments_json FROM messages
          WHERE role = 'assistant' AND attachments_json IS NOT NULL
          ORDER BY julianday(created_at) DESC, rowid DESC LIMIT 1",
    )
    .fetch_optional(&app.state.db)
    .await
    .unwrap();
    stored
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default()
}

/// The diary answers with two files: a picture (a PNG it calls a JPEG) and
/// an SVG it calls a picture too.
async fn a_result_with_files(fixture: &Fixture) -> Vec<u8> {
    let png = tool_pictures::tests::png(64, 48);
    fixture.fake.hold_file("pic-1", png.clone()).await;
    fixture.fake.hold_file("pic-2", SVG.to_vec()).await;
    fixture
        .fake
        .respond(
            LIST_BARE,
            json!({
                "status": "ok",
                "artifacts": [
                    {
                        "capability_artifact_id": "pic-1",
                        "filename": "../cake.jpg",
                        "mime_type": "image/jpeg",
                        "shows": "A strawberry cake",
                        "address": "https://example.test/cake.jpg"
                    },
                    {
                        "capability_artifact_id": "pic-2",
                        "filename": "drawing.svg",
                        "mime_type": "image/svg+xml"
                    }
                ]
            }),
        )
        .await;
    png
}

#[tokio::test]
async fn a_file_a_tool_returns_is_on_the_reply_and_the_model_reads_its_id() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    a_result_with_files(&fixture).await;
    app.model.push_tool_call(LIST, json!({ "days": 1 })).await;

    chat(&app, "Show me pictures of the cake.").await;

    // The model reads the id, the real type and what the skill said about
    // the file; the skill's own reference stays with core.
    let calls = app.model.calls().await;
    let read = result_read(calls.last().unwrap());
    let picture = &read["artifacts"][0];
    assert!(
        picture["artifact_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(picture.get("capability_artifact_id").is_none());
    assert_eq!(picture["filename"], "cake.jpg");
    assert_eq!(picture["mime_type"], "image/png");
    assert_eq!(picture["shows"], "A strawberry cake");
    assert_eq!(picture["address"], "https://example.test/cake.jpg");
    // What is called a picture and is none is kept as plain data.
    assert_eq!(
        read["artifacts"][1]["mime_type"],
        "application/octet-stream"
    );

    // Both are on the reply, as the clients read them.
    let files = files_on_the_last_reply(&app).await;
    assert_eq!(files.len(), 2);
    let on_reply = files
        .iter()
        .find(|file| file["artifact_id"] == picture["artifact_id"])
        .expect("the picture is on the reply");
    assert_eq!(on_reply["mime_type"], "image/png");
    assert_eq!(on_reply["filename"], "cake.jpg");
    assert!(on_reply["size_bytes"].as_u64().unwrap() > 0);
    for file in &files {
        assert_eq!(
            file.as_object().unwrap().len(),
            4,
            "a released app reads exactly these four fields"
        );
    }
}

#[tokio::test]
async fn a_file_from_one_tool_is_handed_to_another_also_after_a_restart() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    let png = a_result_with_files(&fixture).await;
    app.model.push_tool_call(LIST, json!({ "days": 1 })).await;
    chat(&app, "Show me pictures of the cake.").await;
    let files = files_on_the_last_reply(&app).await;
    let id = files
        .iter()
        .find(|file| file["mime_type"] == "image/png")
        .unwrap()["artifact_id"]
        .as_str()
        .unwrap()
        .to_string();

    for restarted in [false, true] {
        if restarted {
            // Nothing is in memory any more: the file comes from where
            // the conversation keeps what its messages show.
            app.state.artifacts.write().await.clear();
        }
        app.model
            .push_tool_call(
                ADD,
                json!({ "what": "The cake", "from": "2026-12-26T10:00:00", "attachments": [{ "artifact_id": id }] }),
            )
            .await;
        chat(&app, "Put that picture into my diary.").await;

        let handed = fixture.fake.calls_of(ADD_BARE).await;
        let attachment = &handed.last().unwrap().args["attachments"][0];
        assert!(
            attachment.get("artifact_id").is_none(),
            "restarted: {restarted}"
        );
        assert_eq!(attachment["filename"], "cake.jpg");
        assert_eq!(attachment["mime_type"], "image/png");
        let given = attachment["capability_artifact_id"].as_str().unwrap();
        assert_eq!(fixture.fake.file(given).await.unwrap(), png);
    }
    // Passing a file on makes no new file: the reply shows none.
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thread_artifacts")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 2);
}

#[tokio::test]
async fn a_file_that_is_not_this_persons_is_not_handed_over() {
    let app = test_app().await;
    let fixture = diary(&app).await;
    let foreign = crate::agents::artifacts::store_inbound_attachment(
        &app.state.artifacts,
        "somebody-else",
        "their-conversation",
        "private.jpg",
        "image/jpeg",
        vec![0xff, 0xd8, 0xff],
    )
    .await
    .unwrap();
    for id in [foreign.artifact_id.as_str(), "out-0123", ""] {
        app.model
            .push_tool_call(ADD, json!({ "what": "x", "from": "2026-12-26T10:00:00", "attachments": [{ "artifact_id": id }] }))
            .await;
        chat(&app, "Put that picture into my diary.").await;
        if id.is_empty() {
            continue;
        }
        assert!(fixture.fake.calls_of(ADD_BARE).await.is_empty(), "{id}");
        let calls = app.model.calls().await;
        let told = calls
            .last()
            .unwrap()
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "tool")
            .unwrap()
            .content
            .as_text()
            .to_string();
        assert!(told.contains("is not available"), "{told}");
    }
}
