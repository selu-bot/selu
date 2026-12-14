//! The activity log for every client: what the Selu did, and why.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::activity::{self, Entry};
use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/activity", get(list))
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    /// `next_before` of the page before; absent for the newest entries.
    before: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct ActivityResponse {
    entries: Vec<Entry>,
    /// Pass as `before` for the next older page; `null` when this was the last.
    next_before: Option<String>,
}

/// `GET /api/v1/activity?before=&limit=` — newest first.
pub(crate) async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let before = query
        .before
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    if before.is_some_and(|before| chrono::DateTime::parse_from_rfc3339(before).is_err()) {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "activity.before_invalid",
            "That is not a place in the list to continue from.",
            "Von dieser Stelle aus lässt sich die Liste nicht fortsetzen.",
        );
    }
    let limit = query
        .limit
        .unwrap_or(activity::DEFAULT_PAGE)
        .clamp(1, activity::MAX_PAGE);
    // One more than asked for tells whether there is an older page.
    match activity::list(&state.db, &principal.user_id, before, limit + 1).await {
        Ok(mut entries) => {
            let more = entries.len() as i64 > limit;
            entries.truncate(limit as usize);
            let next_before = more
                .then(|| entries.last().map(|entry| entry.created_at.clone()))
                .flatten();
            Json(ActivityResponse {
                entries,
                next_before,
            })
            .into_response()
        }
        Err(error) => {
            tracing::error!("Could not read the activity log: {error:#}");
            internal_error()
        }
    }
}
