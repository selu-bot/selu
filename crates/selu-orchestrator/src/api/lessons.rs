//! What the Selu learned about working with its user: the lessons it
//! follows, with a way to pause one, switch it back on, or say it is wrong.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::agents::improvement;
use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/lessons", get(list).delete(forget_all))
        .route("/api/v1/lessons/{id}", post(act))
}

#[derive(Serialize)]
struct Lesson {
    id: String,
    /// One sentence, as the Selu wrote it down.
    text: String,
    /// `tool_usage`, `communication_style`, `workflow_pattern` or `error_prevention`.
    kind: String,
    /// `active`: it is followed. `candidate`: noticed, not yet sure enough.
    /// `paused`: switched off by the user.
    status: String,
    confidence_percent: u8,
    created_at: String,
}

#[derive(Serialize)]
struct LessonsResponse {
    lessons: Vec<Lesson>,
    /// How many of the user's turns the lessons were drawn from.
    turns_looked_at: i64,
}

/// `GET /api/v1/lessons` — the lessons that are followed, noticed or paused.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    let lessons = improvement::list_insights(&state.db, &principal.user_id).await;
    let turns = improvement::count_signals(&state.db, &principal.user_id).await;
    match (lessons, turns) {
        (Ok(lessons), Ok(turns_looked_at)) => Json(LessonsResponse {
            lessons: lessons
                .into_iter()
                .map(|lesson| Lesson {
                    id: lesson.id,
                    text: lesson.lesson_text,
                    kind: lesson.insight_type,
                    status: lesson.status,
                    confidence_percent: (lesson.confidence * 100.0).round().clamp(0.0, 100.0) as u8,
                    created_at: lesson.created_at,
                })
                .collect(),
            turns_looked_at,
        })
        .into_response(),
        (Err(error), _) | (_, Err(error)) => {
            tracing::error!("Could not read the lessons: {error:#}");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
struct Action {
    /// `pause`, `activate` or `reject` ("that is wrong": it is dropped).
    action: String,
}

/// `POST /api/v1/lessons/{id}` — pause a lesson, switch it on, or reject it. 204.
async fn act(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<Action>,
) -> Response {
    let status = match input.action.as_str() {
        "pause" => "paused",
        "activate" => "active",
        "reject" => "rejected",
        _ => {
            return json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "lesson.invalid_action",
                "That can't be done with a lesson.",
                "Das geht mit einer Lektion nicht.",
            );
        }
    };
    match improvement::update_insight_status(&state.db, &id, &principal.user_id, status).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => json_error_in(
            &principal.language,
            StatusCode::NOT_FOUND,
            "lesson.not_found",
            "This lesson is not there any more.",
            "Diese Lektion gibt es nicht mehr.",
        ),
        Err(error) => {
            tracing::error!("Could not change a lesson: {error:#}");
            internal_error()
        }
    }
}

/// `DELETE /api/v1/lessons` — forget every lesson and start over. 204.
async fn forget_all(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match improvement::reset_all(&state.db, &principal.user_id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            tracing::error!("Could not forget the lessons: {error:#}");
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
    async fn lessons_can_be_read_paused_followed_rejected_and_forgotten() {
        let app = test_app().await;
        let session = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let session = Some(session.as_str());

        let (status, _) = call(&app, "GET", "/api/v1/lessons", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let id = improvement::add_insight(
            &app.state.db,
            &app.user_id,
            "Give the short answer first.",
            "communication_style",
            0.62,
            1,
        )
        .await
        .unwrap();
        let (status, body) = call(&app, "GET", "/api/v1/lessons", session, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["turns_looked_at"], 0);
        assert_eq!(body["lessons"][0]["id"], id.as_str());
        assert_eq!(body["lessons"][0]["text"], "Give the short answer first.");
        assert_eq!(body["lessons"][0]["status"], "candidate");
        assert_eq!(body["lessons"][0]["confidence_percent"], 62);

        let uri = format!("/api/v1/lessons/{id}");
        for (action, expected) in [("activate", "active"), ("pause", "paused")] {
            let (status, _) = call(
                &app,
                "POST",
                &uri,
                session,
                Some(json!({ "action": action })),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            let (_, body) = call(&app, "GET", "/api/v1/lessons", session, None).await;
            assert_eq!(body["lessons"][0]["status"], expected);
        }

        let (status, body) = call(
            &app,
            "POST",
            &uri,
            session,
            Some(json!({ "action": "shout" })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "lesson.invalid_action");
        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/lessons/nope",
            session,
            Some(json!({ "action": "pause" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "lesson.not_found");

        // "That's wrong": the lesson is dropped from the list.
        let (status, _) = call(
            &app,
            "POST",
            &uri,
            session,
            Some(json!({ "action": "reject" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = call(&app, "GET", "/api/v1/lessons", session, None).await;
        assert_eq!(body["lessons"], json!([]));

        improvement::add_insight(
            &app.state.db,
            &app.user_id,
            "Ask before booking.",
            "workflow_pattern",
            0.5,
            1,
        )
        .await
        .unwrap();
        let (status, _) = call(&app, "DELETE", "/api/v1/lessons", session, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = call(&app, "GET", "/api/v1/lessons", session, None).await;
        assert_eq!(body["lessons"], json!([]));
    }
}
