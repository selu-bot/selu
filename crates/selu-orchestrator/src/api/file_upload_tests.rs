//! A PDF put into a conversation, end to end: the upload route, the
//! message that names the file, and what the model then gets to read —
//! with the scripted model and PDFs made here, never a real service.
//!
//! - a small PDF stands in the message as text; a long one as an overview
//!   the model reads from with the document tools; a scan is looked at as
//!   pictures of its pages,
//! - what is not a PDF, is too large, is locked, broken or too long is
//!   refused at the upload, with the reason,
//! - the file is on the message for both apps (as released apps read it),
//!   is still readable after Selu was started again, and goes to a skill
//!   like any other file.

use std::time::Duration;

use axum::{body::Body, http::StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::agents::artifacts::MAX_ARTIFACT_BYTES;
use crate::documents::pdf::fixtures;
use crate::llm::provider::{LlmResponse, MessageContent};
use crate::proactive::test_support::{RecordedCall, TestApp, install_fixture, test_app};
use crate::services::auth::SESSION_COOKIE;

async fn request(
    app: &TestApp,
    method: &str,
    path: &str,
    session: &str,
    body: Body,
    json_body: bool,
) -> (StatusCode, Value) {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", format!("{SESSION_COOKIE}={session}"));
    if json_body {
        builder = builder.header("content-type", "application/json");
    }
    let response = super::conversations::router()
        .with_state(app.state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct Chat {
    app: TestApp,
    session: String,
    id: String,
}

impl Chat {
    async fn open() -> Self {
        let app = test_app().await;
        let session = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let (_, main) = request(
            &app,
            "GET",
            "/api/v1/conversations/main",
            &session,
            Body::empty(),
            false,
        )
        .await;
        let id = main["conversation"]["id"].as_str().unwrap().to_string();
        Self { app, session, id }
    }

    async fn upload(&self, name: &str, data: Vec<u8>) -> (StatusCode, Value) {
        request(
            &self.app,
            "POST",
            &format!("/api/v1/conversations/{}/files?filename={name}", self.id),
            &self.session,
            Body::from(data),
            false,
        )
        .await
    }

    /// Upload a file that is taken, and give its id.
    async fn put(&self, name: &str, data: Vec<u8>) -> String {
        let (status, body) = self.upload(name, data).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["file"]["artifact_id"].as_str().unwrap().to_string()
    }

    async fn remove(&self, file: &str) -> (StatusCode, Value) {
        request(
            &self.app,
            "DELETE",
            &format!("/api/v1/conversations/{}/files/{file}", self.id),
            &self.session,
            Body::empty(),
            false,
        )
        .await
    }

    async fn send(&self, text: &str, files: &[&str]) -> (StatusCode, Value) {
        let body = json!({ "text": text, "client_message_id": Uuid::new_v4().to_string(),
                           "file_ids": files });
        request(
            &self.app,
            "POST",
            &format!("/api/v1/conversations/{}/messages", self.id),
            &self.session,
            Body::from(serde_json::to_vec(&body).unwrap()),
            true,
        )
        .await
    }

    /// Send a message and wait until the Selu has answered it.
    async fn say(&self, text: &str, files: &[&str]) {
        let (status, sent) = self.send(text, files).await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let run_id = sent["run"]["id"].as_str().unwrap();
        for _ in 0..800 {
            let status: String =
                sqlx::query_scalar("SELECT status FROM conversation_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_one(&self.app.state.db)
                    .await
                    .unwrap();
            if !matches!(status.as_str(), "queued" | "running") {
                assert_eq!(status, "completed");
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the run did not finish");
    }

    async fn messages(&self) -> Vec<Value> {
        let (_, snapshot) = request(
            &self.app,
            "GET",
            &format!("/api/v1/conversations/{}", self.id),
            &self.session,
            Body::empty(),
            false,
        )
        .await;
        snapshot["messages"].as_array().unwrap().clone()
    }
}

/// Everything a call showed the model, the text of mixed messages too.
fn shown(call: &RecordedCall) -> String {
    call.messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| part.text.clone())
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect::<Vec<_>>()
        .join("\n---\n")
}

fn pictures(call: &RecordedCall) -> usize {
    call.messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Parts(parts) => parts
                .iter()
                .filter(|part| part.image_base64.is_some())
                .count(),
            MessageContent::Text(_) => 0,
        })
        .sum()
}

fn last_result(call: &RecordedCall) -> Value {
    let result = call
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "tool")
        .expect("a tool result");
    serde_json::from_str(result.content.as_text()).expect("the result is JSON")
}

/// The scripted model is not one Selu knows to see; the admin says it does.
async fn sees_pictures(app: &TestApp) {
    crate::agents::model::set_tool_pictures(&app.state.db, crate::llm::tool_pictures::Showing::On)
        .await
        .unwrap();
}

fn letter() -> Vec<u8> {
    fixtures::pdf(&[
        Some("Dear Ms Example\nYour rent rises to 912 euros from March.".to_string()),
        Some("Kind regards\nThe landlord".to_string()),
    ])
}

#[tokio::test]
async fn a_small_pdf_is_taken_and_the_model_reads_it_in_the_message() {
    let chat = Chat::open().await;
    let (status, body) = chat.upload("Rent%20letter.pdf", letter()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let file = &body["file"];
    assert_eq!(file["filename"], "Rent letter.pdf");
    assert_eq!(file["mime_type"], "application/pdf");
    assert_eq!(file["page_count"], 2);
    assert_eq!(file["size_bytes"], letter().len());
    let id = file["artifact_id"].as_str().unwrap().to_string();

    chat.app
        .model
        .push(LlmResponse::Text("It rises to 912 euros.".into()))
        .await;
    chat.say("What does this say about my rent?", &[&id]).await;

    let calls = chat.app.model.calls().await;
    let first = shown(&calls[0]);
    assert!(first.contains("912 euros"), "{first}");
    assert!(first.contains("Rent letter.pdf"), "{first}");
    assert!(
        calls[0]
            .tool_names
            .iter()
            .any(|name| name == "document_read"),
        "the document tools are there for every chat turn"
    );

    // On the message, for both apps: the four fields a released app
    // reads, and the page count beside them.
    let messages = chat.messages().await;
    let mine = messages
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let attached = &mine["attachments"][0];
    assert_eq!(attached["artifact_id"], id.as_str());
    assert_eq!(attached["filename"], "Rent letter.pdf");
    assert_eq!(attached["mime_type"], "application/pdf");
    assert_eq!(attached["size_bytes"], letter().len());
    assert_eq!(attached["page_count"], 2);
    let content = mine["content"].as_str().unwrap();
    assert!(
        content.contains("\n\nAttached image artifacts:\n"),
        "released apps cut the list of files off at exactly this line: {content}"
    );
    assert!(content.starts_with("What does this say about my rent?"));

    // A file a message carries is not taken back any more.
    let (status, body) = chat.remove(&id).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "conversation.file_in_use");
}

#[tokio::test]
async fn a_pdf_sent_without_words_is_a_message_too() {
    let chat = Chat::open().await;
    let id = chat.put("letter.pdf", letter()).await;
    chat.app
        .model
        .push(LlmResponse::Text("A letter from your landlord.".into()))
        .await;
    chat.say("", &[&id]).await;
    let messages = chat.messages().await;
    let mine = messages
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    assert!(
        mine["content"]
            .as_str()
            .unwrap()
            .starts_with("User sent image attachment(s) without accompanying text."),
        "released apps hide exactly this sentence"
    );
    assert!(shown(&chat.app.model.calls().await[0]).contains("912 euros"));
}

#[tokio::test]
async fn a_long_pdf_is_an_overview_and_the_model_reads_from_it_with_the_tools() {
    let chat = Chat::open().await;
    let (status, body) = chat.upload("handbook.pdf", fixtures::long_pdf(1200)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["file"]["page_count"], 1200);
    let id = body["file"]["artifact_id"].as_str().unwrap().to_string();

    let model = &chat.app.model;
    model
        .push_tool_call(
            "document_search",
            json!({ "artifact_id": id, "query": "REF0777" }),
        )
        .await;
    model
        .push_tool_call(
            "document_read",
            json!({ "artifact_id": id, "from_page": 776, "to_page": 778 }),
        )
        .await;
    model
        .push_tool_call("document_outline", json!({ "artifact_id": id }))
        .await;
    model
        .push(LlmResponse::Text("It is on page 777.".into()))
        .await;
    chat.say("Where is the reference code of chapter 777?", &[&id])
        .await;

    let calls = model.calls().await;
    let first = shown(&calls[0]);
    assert!(first.contains("1200 pages"), "{first}");
    assert!(first.contains("Part starting at chapter 51"), "{first}");
    assert!(
        !first.contains("REF0777"),
        "a long document does not stand in the message whole"
    );

    let found = last_result(&calls[1]);
    assert_eq!(found["status"], "ok", "{found}");
    assert_eq!(found["found"][0]["page"], 777, "{found}");

    let read = last_result(&calls[2]);
    assert_eq!(read["status"], "ok", "{read}");
    let text = read.to_string();
    assert!(
        text.contains("REF0776") && text.contains("REF0778"),
        "{text}"
    );
    assert!(!text.contains("REF0779"));

    let outline = last_result(&calls[3]);
    assert_eq!(outline["status"], "ok", "{outline}");
    assert!(
        outline
            .to_string()
            .contains("Part starting at chapter 1151")
    );
}

#[tokio::test]
async fn a_scan_is_looked_at_as_pictures_of_its_pages() {
    let chat = Chat::open().await;
    sees_pictures(&chat.app).await;
    let id = chat
        .put("scan.pdf", fixtures::pdf(&[None, None, None]))
        .await;
    let model = &chat.app.model;
    model
        .push_tool_call(
            "document_view",
            json!({ "artifact_id": id, "pages": [1, 3] }),
        )
        .await;
    model
        .push(LlmResponse::Text("Two pages of a receipt.".into()))
        .await;
    chat.say("What is this?", &[&id]).await;

    let calls = model.calls().await;
    let first = shown(&calls[0]);
    assert!(first.contains("document_view"), "{first}");
    assert_eq!(pictures(&calls[0]), 0);
    let viewed = last_result(&calls[1]);
    assert_eq!(viewed["status"], "ok", "{viewed}");
    assert_eq!(
        pictures(&calls[1]),
        2,
        "the pages asked for are before the model as pictures"
    );
}

#[tokio::test]
async fn what_cannot_be_worked_with_is_refused_at_the_upload_with_the_reason() {
    let chat = Chat::open().await;
    let plain = letter();
    let mut broken = b"%PDF-1.7\n".to_vec();
    broken.extend_from_slice(&[0x13; 4000]);
    for (name, data, status, code) in [
        // A picture, a text and a zip archive, each called a PDF.
        (
            "photo.pdf",
            vec![0xff, 0xd8, 0xff, 0xe0, 0, 0, 0, 0],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "conversation.file_unsupported",
        ),
        (
            "notes.pdf",
            b"Just some notes, not a PDF.".to_vec(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "conversation.file_unsupported",
        ),
        (
            "table.pdf",
            b"PK\x03\x04 a spreadsheet".to_vec(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "conversation.file_unsupported",
        ),
        (
            "empty.pdf",
            Vec::new(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "conversation.file_unsupported",
        ),
        (
            "secret.pdf",
            fixtures::locked(&plain, "open sesame"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "conversation.file_locked",
        ),
        (
            "broken.pdf",
            broken,
            StatusCode::UNPROCESSABLE_ENTITY,
            "conversation.file_unreadable",
        ),
        (
            "endless.pdf",
            fixtures::long_pdf(2001),
            StatusCode::UNPROCESSABLE_ENTITY,
            "conversation.file_too_many_pages",
        ),
        (
            "huge.pdf",
            {
                let mut data = plain.clone();
                data.resize(MAX_ARTIFACT_BYTES + 1, b' ');
                data
            },
            StatusCode::PAYLOAD_TOO_LARGE,
            "conversation.file_too_large",
        ),
    ] {
        let (got, body) = chat.upload(name, data).await;
        assert_eq!(got, status, "{name}: {body}");
        assert_eq!(body["error"]["code"], code, "{name}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(
            !message.is_empty() && !message.contains("conversation."),
            "{name}: said in plain words: {message}"
        );
    }
    // Nothing of what was refused is kept.
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thread_artifacts")
        .fetch_one(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(kept, 0);
    let read: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM artifact_documents")
        .fetch_one(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(read, 0);
    assert!(chat.app.state.artifacts.read().await.is_empty());
}

#[tokio::test]
async fn a_pdf_that_is_only_protected_against_copying_is_read() {
    let chat = Chat::open().await;
    let (status, body) = chat
        .upload("form.pdf", fixtures::locked(&letter(), ""))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["file"]["page_count"], 2);
}

#[tokio::test]
async fn a_large_file_within_the_limit_is_taken() {
    // Larger than what a message's own body may be: the file comes on its
    // own and is not held to that.
    let chat = Chat::open().await;
    let mut data = letter();
    data.extend(std::iter::repeat_n(b'\n', 24 * 1024 * 1024));
    let (status, body) = chat.upload("big.pdf", data).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["file"]["page_count"], 2);
}

#[tokio::test]
async fn a_file_belongs_to_its_person_and_its_conversation() {
    let chat = Chat::open().await;
    let id = chat.put("letter.pdf", letter()).await;

    // Somebody else can neither put a file into this conversation nor
    // send or remove this one.
    let stranger = crate::devices::registry::tests::seed_user(&chat.app.state.db).await;
    let them = crate::services::auth::create_session(&chat.app.state.db, &stranger)
        .await
        .unwrap();
    let (status, _) = request(
        &chat.app,
        "POST",
        &format!("/api/v1/conversations/{}/files?filename=x.pdf", chat.id),
        &them,
        Body::from(letter()),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, theirs) = request(
        &chat.app,
        "GET",
        "/api/v1/conversations/main",
        &them,
        Body::empty(),
        false,
    )
    .await;
    let their_id = theirs["conversation"]["id"].as_str().unwrap();
    let body = json!({ "text": "Read this", "client_message_id": Uuid::new_v4().to_string(),
                       "file_ids": [id] });
    let (status, answer) = request(
        &chat.app,
        "POST",
        &format!("/api/v1/conversations/{their_id}/messages"),
        &them,
        Body::from(serde_json::to_vec(&body).unwrap()),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "conversation.file_not_found");
    let (status, _) = request(
        &chat.app,
        "DELETE",
        &format!("/api/v1/conversations/{their_id}/files/{id}"),
        &them,
        Body::empty(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Without a sign-in nothing is taken.
    let response = super::conversations::router()
        .with_state(chat.app.state.clone())
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(format!("/api/v1/conversations/{}/files", chat.id))
                .body(Body::from(letter()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // An unknown file, too many files, and a file with a command.
    let (status, answer) = chat.send("Read this", &["no-such-file"]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "conversation.file_not_found");
    let (status, answer) = chat
        .send("Read these", &["a", "b", "c", "d", "e", "f"])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "conversation.too_many_files");
    let (status, answer) = chat.send("/help", &[&id]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "conversation.file_command");

    // The person takes it out of their message again: it is gone.
    let (status, _) = chat.remove(&id).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = chat.remove(&id).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, answer) = chat.send("Read this", &[&id]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM artifact_document_pages")
        .fetch_one(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(kept, 0);
}

#[tokio::test]
async fn a_document_is_still_read_in_a_later_turn_and_after_a_restart() {
    let chat = Chat::open().await;
    sees_pictures(&chat.app).await;
    let id = chat.put("handbook.pdf", fixtures::long_pdf(300)).await;
    let model = &chat.app.model;
    model.push(LlmResponse::Text("A handbook.".into())).await;
    chat.say("What is this?", &[&id]).await;

    // Nothing is in memory any more.
    chat.app.state.artifacts.write().await.clear();
    model
        .push_tool_call(
            "document_read",
            json!({ "artifact_id": id, "from_page": 120, "to_page": 120 }),
        )
        .await;
    model
        .push_tool_call(
            "document_view",
            json!({ "artifact_id": id, "pages": [120] }),
        )
        .await;
    model.push(LlmResponse::Text("Chapter 120.".into())).await;
    chat.say("And what is on page 120?", &[]).await;

    let calls = model.calls().await;
    let later = &calls[calls.len() - 3];
    let history = shown(later);
    assert!(
        history.contains(&id) && history.contains("pages: 300"),
        "the earlier message still names the file: {history}"
    );
    let read = last_result(&calls[calls.len() - 2]);
    assert_eq!(read["status"], "ok", "{read}");
    assert!(read.to_string().contains("REF0120"));
    let viewed = last_result(&calls[calls.len() - 1]);
    assert_eq!(viewed["status"], "ok", "{viewed}");
    assert_eq!(pictures(&calls[calls.len() - 1]), 1);
}

#[tokio::test]
async fn an_uploaded_pdf_goes_to_a_skill_like_any_other_file() {
    let chat = Chat::open().await;
    let fixture = install_fixture(&chat.app, "diary").await;
    fixture.set_up(&chat.app).await;
    let data = letter();
    let id = chat.put("letter.pdf", data.clone()).await;
    let model = &chat.app.model;
    model
        .push_tool_call(
            "daybook-diary__add_entry",
            json!({ "what": "The landlord's letter", "from": "2026-12-31T10:00:00",
                    "attachments": [{ "artifact_id": id }] }),
        )
        .await;
    model.push(LlmResponse::Text("It is in.".into())).await;
    chat.say("Put this letter into my diary.", &[&id]).await;

    let handed = fixture.fake.calls_of("add_entry").await;
    let attachment = &handed.last().expect("the skill was called").args["attachments"][0];
    assert_eq!(attachment["filename"], "letter.pdf");
    assert_eq!(attachment["mime_type"], "application/pdf");
    let given = attachment["capability_artifact_id"].as_str().unwrap();
    assert_eq!(fixture.fake.file(given).await.unwrap(), data);
}

#[tokio::test]
async fn the_document_tools_read_only_the_persons_own_files() {
    let chat = Chat::open().await;
    let foreign = crate::agents::artifacts::store_inbound_attachment(
        &chat.app.state.artifacts,
        "somebody-else",
        "their-conversation",
        "private.pdf",
        "application/pdf",
        letter(),
    )
    .await
    .unwrap();
    let model = &chat.app.model;
    model
        .push_tool_call(
            "document_read",
            json!({ "artifact_id": foreign.artifact_id, "from_page": 1 }),
        )
        .await;
    model.push(LlmResponse::Text("I cannot.".into())).await;
    chat.say("Read that other file.", &[]).await;
    let calls = model.calls().await;
    let result = calls[1]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "tool")
        .unwrap()
        .content
        .as_text()
        .to_string();
    assert!(!result.contains("912 euros"), "{result}");
    assert!(result.contains("There is no PDF"), "{result}");
}

#[tokio::test]
async fn the_session_says_that_files_can_be_sent() {
    let chat = Chat::open().await;
    let (status, session) = request(
        &chat.app,
        "GET",
        "/api/v1/session",
        &chat.session,
        Body::empty(),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["supports_file_uploads"], true);
    assert_eq!(session["max_file_bytes"], MAX_ARTIFACT_BYTES);
    assert_eq!(session["max_files_per_message"], 5);
    assert_eq!(session["supports_photo_uploads"], true);
}

#[tokio::test]
async fn a_file_that_was_never_sent_is_let_go_of_after_a_day_and_a_sent_one_stays() {
    let chat = Chat::open().await;
    let sent = chat.put("sent.pdf", letter()).await;
    let left = chat.put("left.pdf", letter()).await;
    chat.app.model.push(LlmResponse::Text("Read.".into())).await;
    chat.say("Read this", &[&sent]).await;

    // Both are young: nothing happens.
    assert_eq!(
        super::files::forget_unsent(&chat.app.state, 24)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE unsent_files SET created_at = datetime('now', '-25 hours')")
        .execute(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(
        super::files::forget_unsent(&chat.app.state, 24)
            .await
            .unwrap(),
        1
    );

    let kept: Vec<String> = sqlx::query_scalar("SELECT id FROM thread_artifacts")
        .fetch_all(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(kept, vec![sent.clone()]);
    let read: Vec<String> = sqlx::query_scalar("SELECT artifact_id FROM artifact_documents")
        .fetch_all(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(read, vec![sent.clone()]);
    let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM unsent_files")
        .fetch_one(&chat.app.state.db)
        .await
        .unwrap();
    assert_eq!(waiting, 0);
    let (status, _) = chat.send("And this", &[&left]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
