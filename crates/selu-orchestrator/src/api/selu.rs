//! Your Selu: its name, look, voice and temperament, and how and when it
//! may get in touch. One per user; the same row the Selu changes itself when
//! asked in chat.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

use crate::api::auth::{ApiPrincipal, internal_error, json_error};
use crate::persona::{self, Persona, Scope, UpdateError};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/selu", get(read).patch(change))
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

/// The persona with the messaging channels that could be chosen for "also
/// reach me on …".
async fn answer(state: &AppState, user_id: &str, persona: &Persona) -> Response {
    match persona::reach_options(&state.db, user_id).await {
        Ok(options) => {
            let mut body = persona.to_json();
            body["reach_options"] = json!(options);
            Json(body).into_response()
        }
        Err(e) => failed("Could not list the messaging channels", e),
    }
}

/// `GET /api/v1/selu` — always answers: a user who never changed anything
/// gets the defaults.
async fn read(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match persona::load(&state.db, &principal.user_id).await {
        Ok(persona) => answer(&state, &principal.user_id, &persona).await,
        Err(e) => failed("Could not read the persona", e),
    }
}

/// `PATCH /api/v1/selu` — a partial change: what is absent stays, `null`
/// clears what may be empty. Answers with the whole object.
async fn change(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(changes): Json<Value>,
) -> Response {
    match persona::update(&state.db, &principal.user_id, &changes, Scope::Settings).await {
        Ok(updated) => answer(&state, &principal.user_id, &updated.persona).await,
        Err(UpdateError::Invalid(problem)) => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            problem.code,
            problem.message(&principal.language),
        ),
        Err(UpdateError::Storage(e)) => failed("Could not save the persona", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::{TestApp, test_app};
    use crate::services::auth::SESSION_COOKIE;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn call(
        app: &TestApp,
        method: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri("/api/v1/selu");
        if let Some(session) = session {
            builder = builder.header("cookie", format!("{SESSION_COOKIE}={session}"));
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = router()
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

    async fn session(app: &TestApp, user_id: &str) -> String {
        crate::services::auth::create_session(&app.state.db, user_id)
            .await
            .unwrap()
    }

    async fn add_user(app: &TestApp, language: &str) -> String {
        let user_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
             VALUES (?, ?, 'Other', 'x', ?, 'UTC')",
        )
        .bind(&user_id)
        .bind(&user_id)
        .bind(language)
        .execute(&app.state.db)
        .await
        .unwrap();
        user_id
    }

    async fn add_pipe(app: &TestApp, user_id: &str, name: &str, transport: &str) -> String {
        let pipe_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url)
             VALUES (?, ?, ?, ?, '', 'internal://test')",
        )
        .bind(&pipe_id)
        .bind(user_id)
        .bind(name)
        .bind(transport)
        .execute(&app.state.db)
        .await
        .unwrap();
        pipe_id
    }

    #[tokio::test]
    async fn reading_needs_a_sign_in_and_always_answers_with_the_defaults() {
        let app = test_app().await;
        let (status, _) = call(&app, "GET", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let session = session(&app, &app.user_id).await;
        let (status, body) = call(&app, "GET", Some(&session), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "name": "Selu",
                "user_nickname": null,
                "look": {},
                "voice": {},
                "warmth": 2,
                "humour": 1,
                "brevity": 2,
                "formality": "du",
                "custom_instructions": null,
                "proactivity": "balanced",
                "independence": "careful",
                "reach_pipe_id": null,
                "quiet_start_local": "22:00",
                "quiet_end_local": "07:00",
                "day_start_local": null,
                "briefing_mode": "when_useful",
                "private_mode": false,
                "reach_options": [],
            })
        );
    }

    #[tokio::test]
    async fn a_partial_change_keeps_the_rest_and_null_clears() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let (status, body) = call(
            &app,
            "PATCH",
            Some(&session),
            Some(json!({
                "name": "Mira",
                "user_nickname": "J",
                "look": {"body": "round", "accessories": ["scarf", "hat"]},
                "voice": {"ios_voice_id": "voice-1", "rate": 0.5},
                "private_mode": true,
                "independence": "balanced",
                "day_start_local": "06:30",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["name"], "Mira");
        assert_eq!(
            body["look"],
            json!({"body": "round", "accessories": ["scarf", "hat"]})
        );
        assert_eq!(body["private_mode"], true);
        assert_eq!(body["warmth"], 2, "what was not named stays");

        // Sending the object back with one change works; null clears.
        let mut next = body.clone();
        next["user_nickname"] = Value::Null;
        next["day_start_local"] = Value::Null;
        next["brevity"] = json!(3);
        let (status, body) = call(&app, "PATCH", Some(&session), Some(next)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["user_nickname"], Value::Null);
        assert_eq!(body["day_start_local"], Value::Null);
        assert_eq!(body["brevity"], 3);
        assert_eq!(body["name"], "Mira");
        assert_eq!(body["voice"]["ios_voice_id"], "voice-1");

        let (_, read_back) = call(&app, "GET", Some(&session), None).await;
        assert_eq!(read_back, body);

        // Each user has their own Selu.
        let other = add_user(&app, "en").await;
        let other_session = self::session(&app, &other).await;
        let (_, theirs) = call(&app, "GET", Some(&other_session), None).await;
        assert_eq!(theirs["name"], "Selu");
    }

    #[tokio::test]
    async fn a_bad_value_is_refused_in_plain_words_in_the_users_language() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let (status, body) = call(
            &app,
            "PATCH",
            Some(&session),
            Some(json!({"name": "Mira", "warmth": 7})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "persona.level_invalid");
        assert_eq!(
            body["error"]["message"],
            "Please choose a step from 0 to 3."
        );
        let (_, unchanged) = call(&app, "GET", Some(&session), None).await;
        assert_eq!(
            unchanged["name"], "Selu",
            "nothing of a refused change is kept"
        );

        let german = add_user(&app, "de").await;
        let german_session = self::session(&app, &german).await;
        let (status, body) = call(
            &app,
            "PATCH",
            Some(&german_session),
            Some(json!({"quiet_end_local": "soon"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "persona.time_invalid");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("Bitte gib die Uhrzeit")
        );
    }

    #[tokio::test]
    async fn only_ones_own_messenger_can_be_chosen_to_be_reached_on() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let mine = add_pipe(&app, &app.user_id, "My Telegram", "telegram").await;
        let webhook = add_pipe(&app, &app.user_id, "A hook", "webhook").await;
        let switched_off = add_pipe(&app, &app.user_id, "Old iMessage", "imessage").await;
        sqlx::query("UPDATE pipes SET active = 0 WHERE id = ?")
            .bind(&switched_off)
            .execute(&app.state.db)
            .await
            .unwrap();
        let other = add_user(&app, "en").await;
        let theirs = add_pipe(&app, &other, "Their Telegram", "telegram").await;
        let web: String =
            sqlx::query_scalar("SELECT id FROM pipes WHERE user_id = ? AND transport = 'web'")
                .bind(&app.user_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();

        // Only the user's own messenger is on offer.
        let (_, body) = call(&app, "GET", Some(&session), None).await;
        assert_eq!(
            body["reach_options"],
            json!([{ "pipe_id": mine, "name": "My Telegram", "transport": "telegram" }])
        );

        for not_allowed in [
            &theirs,
            &web,
            &webhook,
            &switched_off,
            &"made-up".to_string(),
        ] {
            let (status, body) = call(
                &app,
                "PATCH",
                Some(&session),
                Some(json!({ "reach_pipe_id": not_allowed })),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["error"]["code"], "persona.reach_channel_invalid");
        }
        let (_, body) = call(&app, "GET", Some(&session), None).await;
        assert_eq!(body["reach_pipe_id"], Value::Null);

        let (status, body) = call(
            &app,
            "PATCH",
            Some(&session),
            Some(json!({ "reach_pipe_id": mine })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reach_pipe_id"], mine.as_str());

        let (status, body) = call(
            &app,
            "PATCH",
            Some(&session),
            Some(json!({ "reach_pipe_id": null })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["reach_pipe_id"], Value::Null);
    }
}
