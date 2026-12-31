//! Files a person puts into a conversation before sending a message: a PDF
//! chosen in the web app or on the phone.
//!
//! A file is too large for the JSON of a message, so it comes first, on
//! its own, as the request's body:
//!
//! ```text
//! POST /api/v1/conversations/{id}/files?filename=contract.pdf
//! <the bytes of the file>
//! → 201 {"file": {"artifact_id", "filename", "mime_type", "size_bytes", "page_count"}}
//! ```
//!
//! The message then names it (`file_ids` of `POST …/messages`). What kind
//! of file it is, is decided by its content, never by its name or by what
//! the sender calls it. It is kept in the conversation's file store, under
//! that store's limits, and read right away, so the answer says how many
//! pages it has, and a file that cannot be worked with is refused here,
//! with the reason, before anyone waits for a reply.

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::{
    agents::artifacts::{self, ArtifactRef, MAX_ARTIFACT_BYTES},
    api::auth::ApiPrincipal,
    documents::{
        pdf,
        store::{self as documents, PDF_MIME, Status},
    },
    services::conversations,
    state::AppState,
};

/// Files one message may carry.
pub const MAX_FILES_PER_MESSAGE: usize = 5;

#[derive(Deserialize)]
pub struct UploadQuery {
    /// The file's name as the person knows it. A label, never a path.
    filename: Option<String>,
}

#[derive(Serialize)]
struct UploadResponse {
    file: ArtifactRef,
}

/// The conversation a file belongs to, when it is this person's and can
/// still be written into. Otherwise the answer to give.
async fn writable_conversation(
    state: &AppState,
    user: &ApiPrincipal,
    conversation_id: &str,
) -> Result<(), Response> {
    let owner = conversations::conversation_owner(&state.db, conversation_id)
        .await
        .map_err(|error| super::conversations::internal_error(user, error))?;
    let Some((owner_id, pipe_id)) = owner else {
        return Err(super::conversations::not_found(user));
    };
    if owner_id != user.user_id {
        return Err(super::conversations::not_found(user));
    }
    match conversations::is_closed(&state.db, &pipe_id).await {
        Ok(false) => Ok(()),
        Ok(true) => Err(super::conversations::refused(
            user,
            StatusCode::CONFLICT,
            "conversation.connection_gone",
        )),
        Err(error) => Err(super::conversations::internal_error(user, error)),
    }
}

/// Take a file into a conversation, ahead of the message that sends it.
pub async fn upload(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    use super::conversations::refused;
    if let Err(response) = writable_conversation(&state, &user, &conversation_id).await {
        return response;
    }
    let too_large = || {
        refused(
            &user,
            StatusCode::PAYLOAD_TOO_LARGE,
            "conversation.file_too_large",
        )
    };
    // Said before anything is read, when the sender says how much comes.
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if announced.is_some_and(|size| size > MAX_ARTIFACT_BYTES) {
        return too_large();
    }
    // Reading stops at the limit: a larger file never sits in memory whole.
    let data = match axum::body::to_bytes(body, MAX_ARTIFACT_BYTES).await {
        Ok(data) => data.to_vec(),
        Err(_) => return too_large(),
    };
    if !pdf::is_pdf(&data) {
        return refused(
            &user,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "conversation.file_unsupported",
        );
    }
    let filename = named(query.filename.as_deref());
    let mut file = match artifacts::store_inbound_attachment(
        &state.artifacts,
        &user.user_id,
        &conversation_id,
        &filename,
        PDF_MIME,
        data.clone(),
    )
    .await
    {
        Ok(file) => file,
        Err(error) => return super::conversations::internal_error(&user, error),
    };
    let document = match documents::read_and_keep(
        &state.db,
        &file.artifact_id,
        &user.user_id,
        std::sync::Arc::new(data),
    )
    .await
    {
        Ok(document) => document,
        Err(error) => {
            let _ = artifacts::discard(
                &state.db,
                &state.artifacts,
                &file.artifact_id,
                &user.user_id,
            )
            .await;
            return super::conversations::internal_error(&user, error);
        }
    };
    let problem = match document.status {
        Status::Ready => None,
        Status::Locked => Some("conversation.file_locked"),
        Status::Unreadable => Some("conversation.file_unreadable"),
        Status::TooManyPages => Some("conversation.file_too_many_pages"),
    };
    if let Some(code) = problem {
        take_back(&state, &user.user_id, &file.artifact_id).await;
        return refused(&user, StatusCode::UNPROCESSABLE_ENTITY, code);
    }
    file.page_count = Some(document.pages);
    // On disk now: the message that sends it may come much later.
    if let Err(error) = artifacts::persist_now(
        &state.db,
        &state.artifacts,
        &state.config.database.url,
        &conversation_id,
        &user.user_id,
        &file,
    )
    .await
    {
        take_back(&state, &user.user_id, &file.artifact_id).await;
        return super::conversations::internal_error(&user, error);
    }
    // Known as not sent yet, so it is let go of if it never is.
    if let Err(error) = sqlx::query(
        "INSERT OR REPLACE INTO unsent_files (artifact_id, thread_id, user_id) VALUES (?, ?, ?)",
    )
    .bind(&file.artifact_id)
    .bind(&conversation_id)
    .bind(&user.user_id)
    .execute(&state.db)
    .await
    {
        take_back(&state, &user.user_id, &file.artifact_id).await;
        return super::conversations::internal_error(&user, error.into());
    }
    tracing::info!(
        user_id = %user.user_id,
        thread_id = %conversation_id,
        artifact_id = %file.artifact_id,
        size_bytes = file.size_bytes,
        pages = document.pages,
        text_pages = document.text_pages,
        "A document was taken into a conversation"
    );
    (StatusCode::CREATED, Json(UploadResponse { file })).into_response()
}

async fn take_back(state: &AppState, user_id: &str, artifact_id: &str) {
    if let Err(error) = artifacts::discard(&state.db, &state.artifacts, artifact_id, user_id).await
    {
        tracing::warn!(artifact_id, "Could not take a file back: {error:#}");
    }
    if let Err(error) = documents::forget(&state.db, &[artifact_id.to_string()]).await {
        tracing::warn!(artifact_id, "Could not forget a document: {error:#}");
    }
    let _ = sqlx::query("DELETE FROM unsent_files WHERE artifact_id = ?")
        .bind(artifact_id)
        .execute(&state.db)
        .await;
}

/// How long a file that was put into a conversation and never sent is kept.
pub const UNSENT_FILE_HOURS: i64 = 24;

/// Whether a message of the conversation carries the file.
async fn is_sent(
    db: &sqlx::SqlitePool,
    conversation_id: &str,
    artifact_id: &str,
) -> Result<bool, sqlx::Error> {
    let sent: i64 = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE thread_id = ? \
         AND attachments_json LIKE '%' || ? || '%')",
    )
    .bind(conversation_id)
    .bind(artifact_id)
    .fetch_one(db)
    .await?;
    Ok(sent != 0)
}

/// Lets go of files that were put into a conversation at least
/// `older_than_hours` ago and never sent: somebody chose a file and closed
/// the page. A file a message carries only stops being counted as unsent.
/// Answers how many files were let go of.
pub async fn forget_unsent(state: &AppState, older_than_hours: i64) -> anyhow::Result<usize> {
    let waiting: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT artifact_id, thread_id, user_id FROM unsent_files \
         WHERE julianday(created_at) <= julianday('now') - ? / 24.0",
    )
    .bind(older_than_hours as f64)
    .fetch_all(&state.db)
    .await?;
    let mut gone = 0;
    for (artifact_id, thread_id, user_id) in waiting {
        if is_sent(&state.db, &thread_id, &artifact_id).await? {
            sqlx::query("DELETE FROM unsent_files WHERE artifact_id = ?")
                .bind(&artifact_id)
                .execute(&state.db)
                .await?;
        } else {
            take_back(state, &user_id, &artifact_id).await;
            gone += 1;
        }
    }
    Ok(gone)
}

/// Take a file back that was put into a conversation and not sent (the
/// person removed it from their message). A file a message carries stays.
pub async fn remove(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path((conversation_id, artifact_id)): Path<(String, String)>,
) -> Response {
    use super::conversations::refused;
    let Some(file) = kept_file(&state, &user.user_id, &conversation_id, &artifact_id).await else {
        return refused(&user, StatusCode::NOT_FOUND, "conversation.file_not_found");
    };
    match is_sent(&state.db, &conversation_id, &file.artifact_id).await {
        Ok(false) => {
            take_back(&state, &user.user_id, &file.artifact_id).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(true) => refused(&user, StatusCode::CONFLICT, "conversation.file_in_use"),
        Err(error) => super::conversations::internal_error(&user, error.into()),
    }
}

/// A file this person put into this conversation, as the conversation
/// keeps it. `None` when there is none: an unknown id, someone else's
/// file, or a file of another conversation.
pub async fn kept_file(
    state: &AppState,
    user_id: &str,
    conversation_id: &str,
    artifact_id: &str,
) -> Option<ArtifactRef> {
    let row: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT filename, mime_type, size_bytes FROM thread_artifacts \
         WHERE id = ? AND user_id = ? AND thread_id = ?",
    )
    .bind(artifact_id)
    .bind(user_id)
    .bind(conversation_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let (filename, mime_type, size_bytes) = row?;
    let page_count = documents::get(&state.db, artifact_id)
        .await
        .ok()
        .flatten()
        .filter(|document| document.status == Status::Ready)
        .map(|document| document.pages);
    Some(ArtifactRef {
        artifact_id: artifact_id.to_string(),
        filename,
        mime_type,
        size_bytes: size_bytes.max(0) as usize,
        page_count,
    })
}

/// The name a file is kept under: what the sender called it, made safe,
/// and ending in `.pdf` (it is one, whatever it was called).
fn named(sent: Option<&str>) -> String {
    let name = artifacts::kept_filename(sent.unwrap_or("").trim());
    if name == "file" {
        return "document.pdf".to_string();
    }
    if name.to_ascii_lowercase().ends_with(".pdf") {
        name
    } else {
        format!("{name}.pdf")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_named_safely_and_as_what_it_is() {
        assert_eq!(named(Some("Mietvertrag 2026.pdf")), "Mietvertrag 2026.pdf");
        assert_eq!(named(Some("../../etc/passwd")), "passwd.pdf");
        assert_eq!(named(Some("scan.PDF")), "scan.PDF");
        assert_eq!(named(Some("  ")), "document.pdf");
        assert_eq!(named(None), "document.pdf");
    }
}
