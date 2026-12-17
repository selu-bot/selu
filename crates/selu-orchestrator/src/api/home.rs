//! `GET /api/v1/home` — what the Selu has for its user right now.

use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;

use crate::api::auth::{ApiPrincipal, internal_error};
use crate::services::home;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/home", get(read))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct HomeQuery {
    /// Home in small, as a phone's widgets show it: the cards as one line
    /// each and the next thing with a time.
    #[serde(default)]
    compact: bool,
}

pub(crate) async fn read(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<HomeQuery>,
) -> Response {
    let now = chrono::Utc::now();
    let answer = if query.compact {
        home::compact(&state.db, &principal.user_id, now)
            .await
            .map(|home| Json(home).into_response())
    } else {
        home::snapshot(&state.db, &principal.user_id, now)
            .await
            .map(|home| Json(home).into_response())
    };
    answer.unwrap_or_else(|error| {
        tracing::error!("Could not read home: {error:#}");
        internal_error()
    })
}
