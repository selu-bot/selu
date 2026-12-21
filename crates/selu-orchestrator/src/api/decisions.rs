//! What came in and what the Selu decided for each thing, and the person's
//! say about a decision that was wrong ("How I decide" in the apps).

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::proactive::decisions::{self, DecisionError, Show};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/decisions", get(list))
        .route("/api/v1/decisions/{id}/say", post(say))
        .route("/api/v1/decisions/{id}/tell", post(tell))
}

fn refused(language: &str, error: DecisionError) -> Response {
    match error {
        DecisionError::NotFound => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "decision.not_found",
            "This is not there any more.",
            "Das gibt es nicht mehr.",
        ),
        DecisionError::Invalid => json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "decision.invalid",
            "That did not work. Keep what you write short and try again.",
            "Das hat nicht geklappt. Schreib es kürzer und versuch es noch einmal.",
        ),
        DecisionError::AlreadyTold => json_error_in(
            language,
            StatusCode::CONFLICT,
            "decision.already_told",
            "I have told you about this already. It is under For you or in our chat.",
            "Davon habe ich dir schon erzählt. Es steht unter Für dich oder in unserem Chat.",
        ),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    /// `told`, `not_told`, or left out for everything.
    show: Option<String>,
    /// `next_before` of the page before.
    before: Option<String>,
    limit: Option<i64>,
}

/// `GET /api/v1/decisions` — what came in during the last two weeks and
/// what was decided for each thing, newest first.
async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let language = crate::i18n::user_language(&state.db, &principal.user_id).await;
    match decisions::list(
        &state.db,
        &principal.user_id,
        &language,
        Show::parse(query.show.as_deref()),
        query.before.as_deref(),
        query.limit.unwrap_or(30),
        chrono::Utc::now(),
    )
    .await
    {
        Ok(page) => Json(page).into_response(),
        Err(error) => {
            tracing::error!("Could not read what was decided: {error:#}");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
struct Said {
    /// `should_have_told` or `not_needed`.
    said: String,
    /// A few words of the person's own. Optional.
    #[serde(default)]
    words: Option<String>,
}

/// `POST /api/v1/decisions/{id}/say` — the person says a decision was
/// wrong. Answers with the general lesson the Selu draws from it
/// (`{effect, text, worded_by_selu}`), which is kept only once the person
/// accepts it with `POST /api/v1/rules {effect, text}`.
async fn say(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Said>,
) -> Response {
    let language = crate::i18n::user_language(&state.db, &principal.user_id).await;
    match decisions::say(
        &state,
        &principal.user_id,
        &id,
        &input.said,
        input.words.as_deref(),
        chrono::Utc::now(),
    )
    .await
    {
        Ok(Ok(lesson)) => Json(lesson).into_response(),
        Ok(Err(error)) => refused(&language, error),
        Err(error) => {
            tracing::error!("Could not take what was said about a decision: {error:#}");
            internal_error()
        }
    }
}

/// `POST /api/v1/decisions/{id}/tell` — bring something that was not told
/// up now. Answers with the card, which is under "For you" and in the chat.
async fn tell(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let language = crate::i18n::user_language(&state.db, &principal.user_id).await;
    match decisions::tell_now(&state, &principal.user_id, &id, chrono::Utc::now()).await {
        Ok(Ok(card)) => (StatusCode::CREATED, Json(card)).into_response(),
        Ok(Err(error)) => refused(&language, error),
        Err(error) => {
            tracing::error!("Could not bring something up: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::{TestApp, test_app};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn call(
        app: &TestApp,
        method: &str,
        uri: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        if let Some(session) = session {
            request = request.header(
                "cookie",
                format!("{}={session}", crate::services::auth::SESSION_COOKIE),
            );
        }
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                axum::body::Body::from(body.to_string())
            }
            None => axum::body::Body::empty(),
        };
        let response = router()
            .merge(crate::api::rules::router())
            .with_state(app.state.clone())
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn a_decision_is_read_said_wrong_taught_and_brought_up_over_the_api() {
        let app = test_app().await;
        let db = &app.state.db;
        sqlx::query(
            "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                                  occurred_at, status, tier, reason)
             VALUES ('s1', ?, 'skill:post', 'skill:post.letter', 's1', 'Your payslip is ready', '{}',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'), 'dropped', 1, 'It is an automatic notice.')",
        )
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();

        // Nobody reads decisions without being signed in.
        for (method, uri) in [
            ("GET", "/api/v1/decisions"),
            ("POST", "/api/v1/decisions/s1/say"),
            ("POST", "/api/v1/decisions/s1/tell"),
        ] {
            let (status, _) = call(
                &app,
                method,
                uri,
                None,
                Some(json!({ "said": "not_needed" })),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        }

        let session = crate::services::auth::create_session(db, &app.user_id)
            .await
            .unwrap();
        let session = Some(session.as_str());
        let (status, page) = call(
            &app,
            "GET",
            "/api/v1/decisions?show=not_told&limit=5",
            session,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["shown_days"], 14);
        assert_eq!(page["next_before"], Value::Null);
        let decision = &page["decisions"][0];
        assert_eq!(decision["id"], "s1");
        assert_eq!(decision["title"], "Your payslip is ready");
        assert_eq!(decision["outcome"], "not_told");
        assert_eq!(decision["reason"], "It is an automatic notice.");
        assert_eq!(decision["can_tell_now"], true);
        assert_eq!(decision["said"], Value::Null);
        assert_eq!(decision["card_id"], Value::Null);

        // Saying it was wrong answers with the lesson; accepting it is the
        // ordinary way a rule in words is kept.
        app.model
            .push(crate::llm::provider::LlmResponse::Text(
                r#"{"lesson":"I want to know when my pay arrives."}"#.to_string(),
            ))
            .await;
        let (status, lesson) = call(
            &app,
            "POST",
            "/api/v1/decisions/s1/say",
            session,
            Some(json!({ "said": "should_have_told", "words": "that is my salary" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            lesson,
            json!({ "effect": "boost", "text": "I want to know when my pay arrives.", "worded_by_selu": true })
        );
        let (status, rule) = call(
            &app,
            "POST",
            "/api/v1/rules",
            session,
            Some(json!({ "effect": lesson["effect"], "text": lesson["text"] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(rule["text"], "I want to know when my pay arrives.");
        assert_eq!(rule["match"], Value::Null);

        let (status, refused) = call(
            &app,
            "POST",
            "/api/v1/decisions/s1/say",
            session,
            Some(json!({ "said": "perhaps" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refused["error"]["code"], "decision.invalid");

        let (status, card) = call(&app, "POST", "/api/v1/decisions/s1/tell", session, None).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(card["title"], "Your payslip is ready");
        let (status, again) = call(&app, "POST", "/api/v1/decisions/s1/tell", session, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(again["error"]["code"], "decision.already_told");
        let (status, gone) = call(
            &app,
            "POST",
            "/api/v1/decisions/nothing/tell",
            session,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(gone["error"]["code"], "decision.not_found");
    }
}
