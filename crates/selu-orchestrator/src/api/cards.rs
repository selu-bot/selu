//! Cards: what the Selu noticed on its own, for every client.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error};
use crate::proactive::cards::{self, Card, UserState};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cards", get(list))
        .route("/api/v1/cards/{id}/state", post(set_state))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

#[derive(Serialize)]
struct CardListResponse {
    cards: Vec<Card>,
}

#[derive(Deserialize)]
struct StateInput {
    state: String,
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn not_found() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "card.not_found",
        "This card is no longer there.",
    )
}

/// `GET /api/v1/cards?status=open|all|<state>[,<state>…]` — newest first.
async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let Some(states) = cards::parse_status_filter(query.status.as_deref()) else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.status_unknown",
            "That is not a way to filter cards.",
        );
    };
    match cards::list(&state.db, &principal.user_id, &states, 100).await {
        Ok(cards) => Json(CardListResponse { cards }).into_response(),
        Err(e) => failed("Could not list cards", e),
    }
}

/// `POST /api/v1/cards/{id}/state` with `{"state": "seen"|"opened"|"dismissed"}`.
async fn set_state(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(input): Json<StateInput>,
) -> Response {
    let Some(new_state) = UserState::parse(&input.state) else {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.state_unknown",
            "That cannot be done with a card.",
        );
    };
    match cards::set_state(&state.db, &principal.user_id, &card_id, new_state).await {
        Ok(Some((card, changed))) => {
            if changed {
                // Every other open client drops or updates the card too.
                crate::notifications::outbox::publish_card(
                    &state,
                    &principal.user_id,
                    "card.updated",
                    &card,
                )
                .await;
            }
            Json(card).into_response()
        }
        Ok(None) => not_found(),
        Err(e) => failed("Could not update the card", e),
    }
}
