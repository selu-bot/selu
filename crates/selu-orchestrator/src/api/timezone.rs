//! The signed-in user's time zone.
//!
//! Quiet hours, the start of the day, reminders and every time the Selu
//! names are read in this zone.

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::put,
};
use serde::{Deserialize, Serialize};

use crate::{api::auth::ApiPrincipal, services::accounts, state::AppState};

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/users/me/timezone", put(set_user_timezone))
}

#[derive(Debug, Deserialize)]
struct TimezoneRequest {
    timezone: String,
}

#[derive(Debug, Serialize)]
struct TimezoneResponse {
    timezone: String,
}

#[derive(Debug, Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
}

// The codes keep the names clients already know from before this endpoint
// moved here.
fn json_error(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorEnvelope {
            error: ErrorBody {
                code,
                message: message.into(),
            },
        }),
    )
        .into_response()
}

async fn set_user_timezone(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    body: Bytes,
) -> Response {
    let request: TimezoneRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "automation.invalid_json",
                "That could not be read. Please try again.",
            );
        }
    };
    match accounts::set_user_timezone(&state.db, &principal.user_id, &request.timezone).await {
        Ok(Some(timezone)) => Json(TimezoneResponse { timezone }).into_response(),
        Ok(None) => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "automation.invalid_timezone",
            "That time zone is not known. Pick one from the list, like Europe/Berlin.",
        ),
        Err(error) => {
            tracing::error!("Setting the time zone failed: {error:#}");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "automation.internal_error",
                "The time zone could not be saved. Please try again.",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_registers_as_app_state_router() {
        let _: Router<AppState> = router();
    }
}
