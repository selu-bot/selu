//! `POST /api/v1/shares` — something the user hands to their Selu from
//! another app ("look at this later"). It does not open a conversation: it
//! becomes a signal like anything else that comes in, and the Selu tells
//! the user when there is something worth saying about it.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::providers::ingest::{self, SignalEnvelope};
use crate::state::AppState;

pub const KIND_SHARE_RECEIVED: &str = "share.received";
/// Core's provider for what the user hands over themselves.
pub const SHARE_PROVIDER: &str = "core:shared";
/// Longer texts are cut: a signal is something to look at, not an archive.
const MAX_TEXT_CHARS: usize = 20_000;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/shares", post(share))
}

#[derive(Debug, Default, Deserialize)]
struct Shared {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    url: Option<String>,
    /// What the user typed while sharing.
    #[serde(default)]
    note: Option<String>,
    /// The name of the file the text was taken from.
    #[serde(default)]
    file_name: Option<String>,
}

fn clipped(value: Option<String>, max_chars: usize) -> Option<String> {
    value
        .map(|value| value.trim().chars().take(max_chars).collect::<String>())
        .filter(|value| !value.is_empty())
}

/// One line that names what was shared: its title, the file, the first
/// words of the text, or the address.
fn headline(
    title: &Option<String>,
    file: &Option<String>,
    text: &Option<String>,
    url: &Option<String>,
) -> String {
    let first_words = text.as_ref().map(|text| {
        let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        line.chars().take(80).collect::<String>()
    });
    title
        .clone()
        .or_else(|| file.clone())
        .or(first_words)
        .or_else(|| url.clone())
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}

async fn share(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<Shared>,
) -> Response {
    let text = clipped(input.text, MAX_TEXT_CHARS);
    let url = clipped(input.url, 2_000)
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"));
    if text.is_none() && url.is_none() {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "share.empty",
            "There was nothing in this I could keep. Share a text or a link.",
            "Darin war nichts, das ich behalten kann. Teile einen Text oder einen Link.",
        );
    }
    let title = clipped(input.title, 200);
    let note = clipped(input.note, 1_000);
    let file_name = clipped(input.file_name, 200);
    let now = Utc::now();
    let envelope = SignalEnvelope {
        kind: KIND_SHARE_RECEIVED.to_string(),
        // Sharing the same thing twice is asking twice.
        dedup_key: format!("share:{}", Uuid::new_v4()),
        title: headline(&title, &file_name, &text, &url),
        people: json!([]),
        refs: json!([]),
        topic: note.clone(),
        // The user did this themselves, just now: it is never bulk.
        hint_importance: Some("normal".to_string()),
        hint_urgency: Some("today".to_string()),
        payload: json!({
            "shared_by_the_user": true,
            "what_they_said_about_it": note,
            "title": title,
            "url": url,
            "file_name": file_name,
            "text": text,
        }),
        occurred_at: now,
        expires_at: None,
    };
    match ingest::write_core_signal(&state.db, &principal.user_id, SHARE_PROVIDER, &envelope).await
    {
        Ok(Some(id)) => (StatusCode::CREATED, Json(json!({ "id": id }))).into_response(),
        Ok(None) => internal_error(),
        Err(error) => {
            tracing::error!("Could not keep what was shared: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::test_app;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    #[test]
    fn what_was_shared_is_named_by_its_title_its_file_its_first_words_or_its_address() {
        let some = |text: &str| Some(text.to_string());
        assert_eq!(
            headline(&some("A title"), &some("a.pdf"), &some("words"), &None),
            "A title"
        );
        assert_eq!(
            headline(&None, &some("a.pdf"), &some("words"), &None),
            "a.pdf"
        );
        assert_eq!(
            headline(
                &None,
                &None,
                &some("first\n  words here"),
                &some("https://x.example")
            ),
            "first words here"
        );
        assert_eq!(
            headline(&None, &None, &None, &some("https://x.example/a")),
            "https://x.example/a"
        );
    }

    #[tokio::test]
    async fn something_shared_becomes_a_signal_to_look_at_and_nothing_empty_is_kept() {
        let app = test_app().await;
        let session = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let call = |body: Value, signed_in: bool| {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/shares")
                .header("content-type", "application/json");
            if signed_in {
                request = request.header(
                    "cookie",
                    format!("{}={session}", crate::services::auth::SESSION_COOKIE),
                );
            }
            let state = app.state.clone();
            async move {
                let response = router()
                    .with_state(state)
                    .oneshot(
                        request
                            .body(axum::body::Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };

        let (status, _) = call(json!({ "url": "https://example.org/a" }), false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        for empty in [
            json!({}),
            json!({ "text": "   " }),
            json!({ "url": "file:///etc/passwd" }),
            json!({ "note": "see" }),
        ] {
            let (status, body) = call(empty, true).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["error"]["code"], "share.empty");
        }

        let (status, body) = call(
            json!({ "url": "https://example.org/recipe", "title": " Lentil soup ", "note": "for Sunday?" }),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_str().unwrap().to_string();
        let (kind, title, provider, topic, importance, payload): (String, String, String, Option<String>, Option<String>, String) =
            sqlx::query_as(
                "SELECT kind, title, provider_id, topic_text, hint_importance, payload_json FROM signals WHERE id = ?",
            )
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(
            (kind.as_str(), title.as_str(), provider.as_str()),
            ("share.received", "Lentil soup", "core:shared")
        );
        assert_eq!(topic.as_deref(), Some("for Sunday?"));
        assert_eq!(importance.as_deref(), Some("normal"));
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["url"], "https://example.org/recipe");
        assert_eq!(payload["what_they_said_about_it"], "for Sunday?");

        // The same thing again is asked again; a very long text is cut.
        let long = "word ".repeat(10_000);
        let (status, body) = call(json!({ "text": long, "file_name": "notes.txt" }), true).await;
        assert_eq!(status, StatusCode::CREATED);
        let payload: String = sqlx::query_scalar("SELECT payload_json FROM signals WHERE id = ?")
            .bind(body["id"].as_str().unwrap())
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["text"].as_str().unwrap().chars().count(), 20_000);
        assert_eq!(payload["file_name"], "notes.txt");
    }
}
