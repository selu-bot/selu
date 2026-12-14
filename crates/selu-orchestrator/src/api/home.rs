//! `GET /api/v1/home` — what the Selu has for its user right now.

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
};

use crate::api::auth::{ApiPrincipal, internal_error};
use crate::services::home;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/home", get(read))
}

pub(crate) async fn read(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match home::snapshot(&state.db, &principal.user_id, chrono::Utc::now()).await {
        Ok(home) => Json(home).into_response(),
        Err(error) => {
            tracing::error!("Could not read home: {error:#}");
            internal_error()
        }
    }
}
