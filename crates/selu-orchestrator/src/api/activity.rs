//! The activity log for every client: what the Selu did, and why.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};

use crate::activity::undo::{self, UndoError};
use crate::activity::{self, Entry};
use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/activity", get(list))
        .route("/api/v1/activity/{id}/undo", post(undo_entry))
        .route("/api/v1/activity/{id}", delete(remove))
}

/// `DELETE /api/v1/activity/{id}` — remove one of the caller's entries for
/// good. Answers 204; every client hears `activity.removed`. What the
/// entry says was done is not taken back by this.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(entry_id): Path<String>,
) -> Response {
    match activity::retention::remove_entry(&state, &principal.user_id, &entry_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => json_error_in(
            &principal.language,
            StatusCode::NOT_FOUND,
            "activity.not_found",
            "This entry is not there any more.",
            "Diesen Eintrag gibt es nicht mehr.",
        ),
        Err(error) => {
            tracing::error!("Could not remove an activity entry: {error:#}");
            internal_error()
        }
    }
}

/// `POST /api/v1/activity/{id}/undo` — take back what the entry says was done.
///
/// Answers `{ "status": "done" | "queued", "entry": … }`: `queued` when a
/// device has to do it and cannot be reached right now.
async fn undo_entry(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(entry_id): Path<String>,
) -> Response {
    let language = &principal.language;
    match undo::start(&state, &principal.user_id, &entry_id).await {
        Ok(started) => Json(started).into_response(),
        Err(UndoError::NotFound) => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "activity.not_found",
            "This entry is not there any more.",
            "Diesen Eintrag gibt es nicht mehr.",
        ),
        Err(UndoError::NothingToUndo) => json_error_in(
            language,
            StatusCode::CONFLICT,
            "activity.nothing_to_undo",
            "This can't be taken back.",
            "Das lässt sich nicht rückgängig machen.",
        ),
        Err(UndoError::AlreadyUndone) => json_error_in(
            language,
            StatusCode::CONFLICT,
            "activity.already_undone",
            "This was already taken back.",
            "Das wurde schon rückgängig gemacht.",
        ),
        Err(UndoError::Underway) => json_error_in(
            language,
            StatusCode::CONFLICT,
            "activity.undo_underway",
            "I'm already taking this back — it will be done as soon as your phone can be reached.",
            "Ich mache das schon rückgängig – sobald dein Telefon erreichbar ist, ist es erledigt.",
        ),
        Err(UndoError::Failed) => json_error_in(
            language,
            StatusCode::BAD_GATEWAY,
            "activity.undo_failed",
            "That didn't work — it could not be taken back. You can try again.",
            "Das hat nicht geklappt – es ließ sich nicht rückgängig machen. Versuch es gern noch einmal.",
        ),
        Err(UndoError::Internal(error)) => {
            tracing::error!("Could not take back an activity entry: {error:#}");
            internal_error()
        }
    }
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
    /// Where to continue on the events stream (`/api/v1/events?after=`):
    /// `activity.created` and `activity.updated` after this are not in the
    /// list yet.
    event_cursor: i64,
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
    // The cursor first: an entry written while the list is read is then
    // also on the stream, never lost between the two.
    let event_cursor = match sqlx::query_scalar!(
        r#"SELECT MAX(id) as "cursor?: i64" FROM conversation_events WHERE user_id = ?"#,
        principal.user_id
    )
    .fetch_one(&state.db)
    .await
    {
        Ok(cursor) => cursor.unwrap_or(0),
        Err(error) => {
            tracing::error!("Could not read the events cursor: {error:#}");
            return internal_error();
        }
    };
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
                event_cursor,
            })
            .into_response()
        }
        Err(error) => {
            tracing::error!("Could not read the activity log: {error:#}");
            internal_error()
        }
    }
}
