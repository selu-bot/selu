//! Inbound doors: a user opens one, and things outside Selu post signals
//! through it with the door's token.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::auth::{ApiPrincipal, internal_error, json_error};
use crate::providers::inbound::{self, Door, DoorError, Outcome, Refusal};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/sources", post(create).get(list))
        .route("/api/v1/sources/{id}", delete(remove))
        .route("/api/v1/signals/inbound/{source_id}", post(receive))
}

#[derive(Deserialize)]
struct CreateInput {
    name: String,
    /// Only inbound doors can be opened by hand for now.
    mode: Option<String>,
}

#[derive(Serialize)]
struct CreatedResponse {
    source: Door,
    /// Shown this once; it cannot be read again.
    token: String,
    /// Where to post signals for this door.
    url: String,
}

#[derive(Serialize)]
struct ListResponse {
    sources: Vec<Door>,
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn door_url(state: &AppState, door_id: &str) -> String {
    format!(
        "{}/api/v1/signals/inbound/{door_id}",
        state.public_base_url()
    )
}

/// `POST /api/v1/sources` with `{"name": "…"}` — open an inbound door.
async fn create(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<CreateInput>,
) -> Response {
    if input.mode.as_deref().is_some_and(|mode| mode != "inbound") {
        return json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "source.mode_unsupported",
            "This kind of source cannot be added yet.",
        );
    }
    match inbound::create_door(
        &state.db,
        &state.credentials,
        &principal.user_id,
        &input.name,
    )
    .await
    {
        Ok(Ok((door, token))) => {
            let url = door_url(&state, &door.id);
            (
                StatusCode::CREATED,
                Json(CreatedResponse {
                    source: door,
                    token,
                    url,
                }),
            )
                .into_response()
        }
        Ok(Err(DoorError::NameMissing)) => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "source.name_missing",
            "Give it a name so you can tell it apart later.",
        ),
        Ok(Err(DoorError::TooMany)) => json_error(
            StatusCode::CONFLICT,
            "source.too_many",
            "You have reached the limit. Remove one you no longer need first.",
        ),
        Err(e) => failed("Could not open an inbound door", e),
    }
}

/// `GET /api/v1/sources` — the caller's inbound doors.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match inbound::list_doors(&state.db, &principal.user_id).await {
        Ok(sources) => Json(ListResponse { sources }).into_response(),
        Err(e) => failed("Could not list inbound doors", e),
    }
}

/// `DELETE /api/v1/sources/{id}` — close a door for good.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match inbound::delete_door(&state.db, &state.credentials, &principal.user_id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => json_error(
            StatusCode::NOT_FOUND,
            "source.not_found",
            "This is no longer there.",
        ),
        Err(e) => failed("Could not close the inbound door", e),
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

fn not_allowed() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "signal.not_allowed",
        "This address or its token is not right.",
    )
}

fn invalid(code: &'static str) -> Response {
    let message = match code {
        "signal.kind_missing" => "Say what kind of thing this is in `kind`.",
        "signal.kind_invalid" => {
            "`kind` may only have small letters, digits, dots, dashes and underscores."
        }
        "signal.kind_reserved" => "This `kind` is one Selu uses itself. Pick another name.",
        "signal.title_missing" => "Give it a short `title` of up to 200 characters.",
        "signal.occurred_at_invalid" => {
            "`occurred_at` must be a date and time like 2026-12-14T09:30:00Z."
        }
        "signal.payload_too_large" => "`payload` is too large. Keep it under 16 KB.",
        _ => "This could not be read. Check the fields and try again.",
    };
    json_error(StatusCode::UNPROCESSABLE_ENTITY, code, message)
}

/// `POST /api/v1/signals/inbound/{source_id}` with the door's token as a
/// bearer token and one signal as the body.
async fn receive(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return not_allowed();
    };
    match inbound::accept(
        &state.db,
        &state.credentials,
        &state.door_limiter,
        &source_id,
        token,
        &body,
    )
    .await
    {
        Ok(Ok(Outcome::Accepted { signal_id })) => (
            StatusCode::ACCEPTED,
            Json(json!({ "signal_id": signal_id, "status": "accepted" })),
        )
            .into_response(),
        Ok(Ok(Outcome::Duplicate)) => {
            Json(json!({ "signal_id": null, "status": "duplicate" })).into_response()
        }
        Ok(Ok(Outcome::Paused)) => {
            Json(json!({ "signal_id": null, "status": "paused" })).into_response()
        }
        Ok(Err(Refusal::NotAllowed)) => not_allowed(),
        Ok(Err(Refusal::TooMany { retry_after_secs })) => {
            let mut response = json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "signal.too_many",
                "That is a lot at once. Try again later.",
            );
            if let Ok(value) = retry_after_secs.to_string().parse() {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Ok(Err(Refusal::Invalid(code))) => invalid(code),
        Err(e) => failed("Could not take the inbound signal", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bearer_token_is_read_from_the_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "bearer  abc ".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer ".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
    }
}
