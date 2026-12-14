//! Cards: what the Selu noticed on its own, for every client.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::proactive::cards::{self, Card, UserState};
use crate::services::cards::{self as card_service, CardError};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cards", get(list))
        .route("/api/v1/cards/{id}/state", post(set_state))
        .route("/api/v1/cards/{id}/feedback", post(give_feedback))
        .route(
            "/api/v1/cards/{id}/actions/{action_id}",
            post(perform_action),
        )
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

#[derive(Serialize)]
struct CardListResponse {
    cards: Vec<Card>,
    /// Where the events stream stood when the list was read: open
    /// `/api/v1/events?after=<event_cursor>` to hear of every later change.
    event_cursor: i64,
}

#[derive(Deserialize)]
struct StateInput {
    state: String,
    /// For `snoozed`: when the card comes back, RFC 3339.
    until: Option<String>,
}

#[derive(Deserialize)]
struct FeedbackInput {
    feedback: String,
}

/// The plain-language answer for something that could not be done.
fn refused(language: &str, error: CardError) -> Response {
    match error {
        CardError::NotFound => not_found(language),
        CardError::UnknownAction => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "card.action_unknown",
            "This card no longer offers that.",
            "Das bietet diese Karte nicht mehr an.",
        ),
        CardError::NotOpen => json_error_in(
            language,
            StatusCode::CONFLICT,
            "card.not_open",
            "This card has already been dealt with.",
            "Diese Karte ist schon erledigt.",
        ),
        CardError::Busy => json_error_in(
            language,
            StatusCode::CONFLICT,
            "conversation.run_in_progress",
            "Your Selu is still busy with something. Try again in a moment.",
            "Dein Selu ist noch mit etwas beschäftigt. Versuch es gleich noch einmal.",
        ),
        CardError::BadSnooze => json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.snooze_invalid",
            "Pick a time in the next 30 days for the card to come back.",
            "Wähle einen Zeitpunkt in den nächsten 30 Tagen, zu dem die Karte wiederkommen soll.",
        ),
        CardError::Internal(error) => failed("Could not update the card", error),
    }
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn not_found(language: &str) -> Response {
    json_error_in(
        language,
        StatusCode::NOT_FOUND,
        "card.not_found",
        "This card is no longer there.",
        "Diese Karte gibt es nicht mehr.",
    )
}

/// `GET /api/v1/cards?status=open|all|<state>[,<state>…]` — newest first.
async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let Some(states) = cards::parse_status_filter(query.status.as_deref()) else {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.status_unknown",
            "That is not a way to filter cards.",
            "So lassen sich Karten nicht filtern.",
        );
    };
    // The cursor first: a card that arrives while the list is read is then
    // also on the stream, never lost between the two.
    let event_cursor = match sqlx::query_scalar!(
        r#"SELECT MAX(id) as "cursor?: i64" FROM conversation_events WHERE user_id = ?"#,
        principal.user_id
    )
    .fetch_one(&state.db)
    .await
    {
        Ok(cursor) => cursor.unwrap_or(0),
        Err(e) => return failed("Could not read the events cursor", e.into()),
    };
    match cards::list(&state.db, &principal.user_id, &states, 100).await {
        Ok(cards) => Json(CardListResponse {
            cards,
            event_cursor,
        })
        .into_response(),
        Err(e) => failed("Could not list cards", e),
    }
}

/// `POST /api/v1/cards/{id}/state` with `{"state": "seen"|"opened"|"dismissed"}`
/// or `{"state": "snoozed", "until": "<RFC 3339>"}`.
async fn set_state(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(input): Json<StateInput>,
) -> Response {
    let result = if input.state == "snoozed" {
        let until = input
            .until
            .as_deref()
            .and_then(|until| chrono::DateTime::parse_from_rfc3339(until.trim()).ok())
            .map(|until| until.with_timezone(&chrono::Utc));
        card_service::snooze(
            &state,
            &principal.user_id,
            &card_id,
            until,
            chrono::Utc::now(),
        )
        .await
    } else {
        let Some(new_state) = UserState::parse(&input.state) else {
            return json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "card.state_unknown",
                "That cannot be done with a card.",
                "Das geht mit einer Karte nicht.",
            );
        };
        card_service::set_state(&state, &principal.user_id, &card_id, new_state).await
    };
    match result {
        Ok(card) => Json(card).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}

/// `POST /api/v1/cards/{id}/feedback` with
/// `{"feedback": "useful"|"not_useful"|"less_like_this"|"more_like_this"}`.
async fn give_feedback(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(input): Json<FeedbackInput>,
) -> Response {
    if !cards::FEEDBACK.contains(&input.feedback.as_str()) {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.feedback_unknown",
            "That is not something you can say about a card.",
            "Das kann man zu einer Karte nicht sagen.",
        );
    }
    match card_service::give_feedback(&state, &principal.user_id, &card_id, &input.feedback).await {
        Ok(card) => Json(card).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}

/// `POST /api/v1/cards/{id}/actions/{action_id}` — use one of the card's
/// buttons. Answers with the card, the Selu chat's id and, when the Selu
/// carries the action out, the run to follow on the events stream.
async fn perform_action(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path((card_id, action_id)): Path<(String, String)>,
) -> Response {
    match card_service::perform_action(&state, &principal.user_id, &card_id, &action_id).await {
        Ok(done) => Json(done).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}
