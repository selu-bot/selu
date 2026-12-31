//! Versioned conversation API shared by the web SPA and native clients.

use std::{collections::VecDeque, convert::Infallible, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response, Sse},
    routing::{delete as delete_route, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::stream;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    agents::{
        engine::{AboutCard, ChannelKind, InboundAttachmentInput, TurnExtras},
        improvement,
    },
    api::auth::{ApiPrincipal, json_error},
    commands,
    permissions::approvals,
    proactive::cards::UserState,
    services::cards as card_service,
    services::conversations::{self, ConversationRun},
    services::runs::{self, Run, RunInput, RunMode, RunRequest, RunStatus, RunTrigger, RunWatch},
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/session", get(session))
        .route("/api/v1/conversations", get(list))
        .route("/api/v1/conversations", post(create))
        // A fixed path wins over `{conversation_id}`; ids are UUIDs, so no
        // conversation can be called "main".
        .route("/api/v1/conversations/main", get(main_conversation))
        .route(
            "/api/v1/conversations/{conversation_id}",
            get(snapshot).patch(update).delete(delete),
        )
        .route(
            "/api/v1/conversations/{conversation_id}/messages",
            get(messages).merge(post(send_message).layer(DefaultBodyLimit::max(18 * 1024 * 1024))),
        )
        // A file comes as the request's own body, up to the size the
        // conversation's file store takes; the handler reads no further.
        .route(
            "/api/v1/conversations/{conversation_id}/files",
            post(crate::api::files::upload),
        )
        .route(
            "/api/v1/conversations/{conversation_id}/files/{artifact_id}",
            delete_route(crate::api::files::remove),
        )
        .route(
            "/api/v1/conversations/{conversation_id}/feedback",
            post(rate_latest_turn),
        )
        .route("/api/v1/conversations/{conversation_id}/seen", post(seen))
        .route("/api/v1/conversations/{conversation_id}/stop", post(stop))
        .route("/api/v1/commands", get(list_commands))
        .route("/api/v1/events", get(events))
        .route(
            "/api/v1/artifacts/{artifact_id}",
            get(crate::api::artifacts::download_authenticated),
        )
        .route(
            "/api/v1/approvals/{approval_id}/decision",
            post(decide_approval),
        )
}

#[derive(Serialize)]
struct SessionResponse {
    display_name: String,
    is_admin: bool,
    language: String,
    timezone: String,
    supports_photo_uploads: bool,
    /// This Selu takes PDFs: `POST …/conversations/{id}/files`, then
    /// `file_ids` on the message. A Selu from before says nothing here.
    supports_file_uploads: bool,
    /// The largest file it takes, in bytes.
    max_file_bytes: usize,
    /// How many files one message may carry.
    max_files_per_message: usize,
}

async fn session(user: ApiPrincipal) -> Json<SessionResponse> {
    Json(SessionResponse {
        display_name: user.display_name.clone(),
        is_admin: user.is_admin,
        language: user.language.clone(),
        timezone: user.timezone.clone(),
        supports_photo_uploads: true,
        supports_file_uploads: true,
        max_file_bytes: crate::agents::artifacts::MAX_ARTIFACT_BYTES,
        max_files_per_message: crate::api::files::MAX_FILES_PER_MESSAGE,
    })
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<i64>,
    /// Opaque keyset cursor returned as `next_cursor` by the previous page.
    before: Option<String>,
    /// When present, return only saved or unsaved conversations.
    saved: Option<bool>,
}

#[derive(Serialize)]
struct ListResponse {
    conversations: Vec<conversations::ConversationSummary>,
    /// Present when an older page exists. Pass it back as `?before=`.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

async fn list(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let cursor = match query
        .before
        .as_deref()
        .map(conversations::ListCursor::decode)
    {
        Some(Ok(cursor)) => Some(cursor),
        Some(Err(_)) => {
            return refused(
                &user,
                StatusCode::BAD_REQUEST,
                "conversation.invalid_cursor",
            );
        }
        None => None,
    };
    match conversations::list_conversations(
        &state.db,
        &user.user_id,
        query.limit.unwrap_or(50),
        cursor.as_ref(),
        query.saved,
    )
    .await
    {
        Ok(page) => Json(ListResponse {
            conversations: page.conversations,
            next_cursor: page.next_cursor.map(|cursor| cursor.encode()),
        })
        .into_response(),
        Err(error) => internal_error(&user, error),
    }
}

#[derive(Deserialize)]
struct UpdateConversationRequest {
    title: Option<String>,
    saved: Option<bool>,
}

/// Update user-facing conversation metadata. Saving is reversible and only
/// applies to ordinary conversations.
async fn update(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(request): Json<UpdateConversationRequest>,
) -> Response {
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    let title = match request.title {
        Some(value) => {
            let value: String = value.trim().chars().take(120).collect();
            if value.is_empty() {
                return refused(&user, StatusCode::BAD_REQUEST, "conversation.invalid_title");
            }
            Some(value)
        }
        None => None,
    };
    if title.is_none() && request.saved.is_none() {
        return refused(&user, StatusCode::BAD_REQUEST, "conversation.no_changes");
    }
    if request.saved.is_some() {
        let kind = match sqlx::query_scalar::<_, String>(
            "SELECT thread_kind FROM threads WHERE id = ? AND user_id = ?",
        )
        .bind(&conversation_id)
        .bind(&user.user_id)
        .fetch_optional(&state.db)
        .await
        {
            Ok(Some(kind)) => kind,
            Ok(None) => return not_found(&user),
            Err(error) => return internal_error(&user, error.into()),
        };
        if !conversations::can_be_saved(&kind) {
            return refused(&user, StatusCode::CONFLICT, "conversation.cannot_be_saved");
        }
    }
    let saved = request.saved.map(i64::from);
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Err(error) = sqlx::query(
        r#"UPDATE threads
           SET title = COALESCE(?, title),
               saved_at = CASE
                   WHEN ? IS NULL THEN saved_at
                   WHEN ? = 1 THEN COALESCE(saved_at, ?)
                   ELSE NULL
               END
           WHERE id = ? AND user_id = ?"#,
    )
    .bind(&title)
    .bind(saved)
    .bind(saved)
    .bind(&now)
    .bind(&conversation_id)
    .bind(&user.user_id)
    .execute(&state.db)
    .await
    {
        return internal_error(&user, error.into());
    }
    if let Err(error) = state
        .conversation_events
        .publish(
            &state.db,
            &user.user_id,
            &conversation_id,
            None,
            "conversation.changed",
            Some(&conversation_id),
            serde_json::json!({ "title": title, "saved": request.saved }),
        )
        .await
    {
        return internal_error(&user, error);
    }
    match conversations::get_conversation(&state.db, &user.user_id, &conversation_id).await {
        Ok(Some(conversation)) => Json(conversation).into_response(),
        Ok(None) => not_found(&user),
        Err(error) => internal_error(&user, error),
    }
}

/// Delete a conversation together with its messages, runs, events and
/// persisted artifacts. A conversation with an active run is refused so the
/// running engine never writes into a thread that no longer exists.
async fn delete(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    let active: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_runs WHERE thread_id = ? AND status IN ('queued','running','waiting_for_approval','cancelling')",
    ).bind(&conversation_id).fetch_one(&state.db).await {
        Ok(value) => value,
        Err(error) => return internal_error(&user, error.into()),
    };
    if active > 0 {
        return refused(&user, StatusCode::CONFLICT, "conversation.run_in_progress");
    }
    // The Selu chat is the one ongoing chat and the notebook is the Selu's
    // own: neither is a conversation on the list, and neither can be deleted.
    match conversations::get_conversation(&state.db, &user.user_id, &conversation_id).await {
        Ok(Some(conversation)) if !conversations::can_be_deleted(&conversation.kind) => {
            return refused(
                &user,
                StatusCode::CONFLICT,
                "conversation.cannot_be_deleted",
            );
        }
        Ok(_) => {}
        Err(error) => return internal_error(&user, error),
    }
    let artifacts = match conversations::delete_conversation(
        &state.db,
        &user.user_id,
        &conversation_id,
    )
    .await
    {
        Ok(artifacts) => artifacts,
        Err(error) => return internal_error(&user, error),
    };
    // What was read of the conversation's documents goes with it: of the
    // files kept on disk, and of those a skill made that are only in memory.
    let mut documents: Vec<String> = artifacts
        .iter()
        .map(|artifact| artifact.artifact_id.clone())
        .collect();
    {
        let mut store = state.artifacts.write().await;
        for artifact in &artifacts {
            store.remove(&artifact.artifact_id);
        }
        let in_memory: Vec<String> = store
            .iter()
            .filter(|(_, file)| file.user_id == user.user_id && file.thread_id == conversation_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &in_memory {
            store.remove(id);
        }
        documents.extend(in_memory);
    }
    if let Err(error) = crate::documents::store::forget(&state.db, &documents).await {
        tracing::warn!("Could not forget the documents of a deleted conversation: {error:#}");
    }
    let _ = sqlx::query("DELETE FROM unsent_files WHERE thread_id = ?")
        .bind(&conversation_id)
        .execute(&state.db)
        .await;
    for artifact in &artifacts {
        match tokio::fs::remove_file(&artifact.file_path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                artifact_id = %artifact.artifact_id,
                file_path = %artifact.file_path,
                "Could not delete artifact file of deleted conversation: {error}"
            ),
        }
    }
    // The conversation's containers and workspace go with it.
    crate::capabilities::destroy_thread_workspace(&state, &conversation_id).await;
    // The thread row is gone, so this event is not attached to a run and is
    // only delivered live; a reconnecting client simply no longer sees the
    // conversation in its list.
    let _ = state.conversation_events.publish_transient(
        &user.user_id,
        &conversation_id,
        "conversation.deleted",
        serde_json::json!({ "conversation_id": conversation_id }),
    );
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct CreateConversationRequest {
    pipe_id: Option<String>,
}

/// Create an empty conversation on a caller-owned pipe. Creation belongs to
/// the shared contract rather than either client so both surfaces navigate to
/// the exact same conversation identity.
async fn create(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Json(request): Json<CreateConversationRequest>,
) -> Response {
    let pipe_id = match sqlx::query_scalar!(
        r#"SELECT id AS "id!" FROM pipes
           WHERE user_id = ? AND active = 1 AND transport = 'web' AND (? IS NULL OR id = ?)
           ORDER BY created_at ASC
           LIMIT 1"#,
        user.user_id,
        request.pipe_id,
        request.pipe_id
    )
    .fetch_optional(&state.db)
    .await
    {
        Ok(Some(pipe_id)) => pipe_id,
        Ok(None) => {
            return refused(
                &user,
                StatusCode::NOT_FOUND,
                "conversation.channel_not_found",
            );
        }
        Err(error) => return internal_error(&user, error.into()),
    };
    let thread =
        match crate::agents::thread::create_thread(&state.db, &pipe_id, &user.user_id).await {
            Ok(thread) => thread,
            Err(error) => return internal_error(&user, error),
        };
    match conversations::get_conversation(&state.db, &user.user_id, &thread.id.to_string()).await {
        Ok(Some(conversation)) => Json(conversation).into_response(),
        Ok(None) => refused(
            &user,
            StatusCode::INTERNAL_SERVER_ERROR,
            "conversation.unavailable",
        ),
        Err(error) => internal_error(&user, error),
    }
}

/// The Selu chat — the caller's one ongoing conversation — made on first use
/// and returned exactly like `GET /conversations/{id}`. Everything else
/// (sending, events, artifacts) goes through the ordinary endpoints by its id.
async fn main_conversation(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    match crate::agents::main_thread::get_or_create(&state.db, &user.user_id).await {
        Ok((_, conversation_id)) => {
            snapshot(user, State(state), Path(conversation_id), Query(query)).await
        }
        Err(error) => internal_error(&user, error),
    }
}

#[derive(Serialize)]
struct SnapshotResponse {
    conversation: conversations::ConversationSummary,
    messages: Vec<conversations::ConversationMessage>,
    runs: Vec<ConversationRun>,
    pending_approval: Option<serde_json::Value>,
    /// Thumbs rating (1 or -1) the user gave the most recent reply, if any.
    latest_turn_rating: Option<i64>,
    /// Last durable user-scoped event the client may use as an SSE cursor.
    event_cursor: i64,
    /// Whether the conversation has stored messages before the first one
    /// in `messages`; they are read with `GET …/messages?before=`.
    has_older: bool,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    /// How many of the newest messages the snapshot carries (1..=200).
    limit: Option<String>,
}

/// A count from the query: what is no number is as if it was not given,
/// and the service clamps the rest.
fn count_or(raw: Option<&str>, default: i64) -> i64 {
    raw.and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

async fn snapshot(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    let limit = count_or(query.limit.as_deref(), conversations::MESSAGES_MAX);

    let conversation =
        match conversations::get_conversation(&state.db, &user.user_id, &conversation_id).await {
            Ok(conversation) => conversation,
            Err(error) => return internal_error(&user, error),
        };
    let Some(conversation) = conversation else {
        return not_found(&user);
    };

    // Establish the replay boundary before reading the snapshot. Reading the
    // cursor concurrently with messages can skip an event committed between them.
    let event_cursor = match sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(id) FROM conversation_events WHERE user_id = ?",
    )
    .bind(&user.user_id)
    .fetch_one(&state.db)
    .await
    {
        Ok(value) => value.unwrap_or(0),
        Err(error) => return internal_error(&user, error.into()),
    };
    let (messages, runs, latest_turn_rating) = tokio::join!(
        conversations::page_messages(
            &state.db,
            &conversation_id,
            &conversations::MessagePart::Newest,
            limit
        ),
        conversations::list_runs(&state.db, &conversation_id),
        improvement::latest_turn_rating(&state.db, &user.user_id, &conversation_id),
    );
    // A missing rating must never block the conversation from loading.
    let latest_turn_rating = latest_turn_rating.unwrap_or_else(|error| {
        tracing::warn!(conversation_id, "Could not load turn rating: {error:#}");
        None
    });
    match (messages, runs) {
        (Ok(page), Ok(runs)) => {
            // The newest part is always there, even of an empty conversation.
            let (messages, has_older) = page
                .map(|page| (page.messages, page.has_older))
                .unwrap_or_default();
            // The oldest question a run of this conversation still waits
            // on — read from the table, so it is there after a restart too.
            let pending_approval =
                match approvals::list(&state.db, &user.user_id, &[approvals::PENDING]).await {
                    Ok(pending) => pending
                        .into_iter()
                        .find(|approval| {
                            approval.card_id.is_none()
                                && approval.thread_id.as_deref() == Some(conversation_id.as_str())
                        })
                        .map(|approval| {
                            let view = approval.view();
                            serde_json::json!({
                                "approval_id": approval.id,
                                "tool_name": approval.tool_label,
                                "message": approval.summary,
                                "arguments": approvals::public_args(&approval.args),
                                // A text the person may change before
                                // saying yes, and whom the call reaches.
                                "draft": view.draft,
                                "recipient": view.recipient,
                            })
                        }),
                    Err(error) => {
                        tracing::warn!(conversation_id, "Could not load what waits: {error:#}");
                        None
                    }
                };
            Json(SnapshotResponse {
                conversation,
                messages,
                runs,
                pending_approval,
                latest_turn_rating,
                event_cursor,
                has_older,
            })
            .into_response()
        }
        (Err(error), _) | (_, Err(error)) => internal_error(&user, error),
    }
}

#[derive(Deserialize)]
struct MessagesQuery {
    before: Option<String>,
    after: Option<String>,
    around: Option<String>,
    around_card: Option<String>,
    limit: Option<String>,
}

/// One part of a conversation's stored messages, oldest first, in the
/// snapshot's order and shape: the newest ones, the ones just before or
/// after a message, or a part around a message or a card's place. This is
/// how a client reads further back than the snapshot carries.
async fn messages(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Response {
    use conversations::MessagePart;
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    let limit = count_or(query.limit.as_deref(), conversations::MESSAGES_PAGE_DEFAULT);
    let mut named = [
        query.before.map(MessagePart::Before),
        query.after.map(MessagePart::After),
        query.around.map(MessagePart::Around),
        query.around_card.map(MessagePart::AroundCard),
    ]
    .into_iter()
    .flatten();
    let part = match (named.next(), named.next()) {
        (None, _) => MessagePart::Newest,
        (Some(part), None) => part,
        (Some(_), Some(_)) => {
            return refused(&user, StatusCode::BAD_REQUEST, "conversation.page_invalid");
        }
    };
    match conversations::page_messages(&state.db, &conversation_id, &part, limit).await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => refused(
            &user,
            StatusCode::NOT_FOUND,
            "conversation.message_not_found",
        ),
        Err(error) => internal_error(&user, error),
    }
}

#[derive(Deserialize)]
struct CommandsQuery {
    /// Client UI language; defaults to the user's profile language.
    lang: Option<String>,
}

#[derive(Serialize)]
struct CommandsResponse {
    commands: Vec<commands::CommandInfo>,
}

/// The slash commands a client may offer in its composer. Descriptions are
/// localized so the picker needs no client-side strings per command.
async fn list_commands(
    user: ApiPrincipal,
    Query(query): Query<CommandsQuery>,
) -> Json<CommandsResponse> {
    let lang = query
        .lang
        .as_deref()
        .filter(|lang| matches!(*lang, "en" | "de"))
        .unwrap_or(&user.language);
    Json(CommandsResponse {
        commands: commands::catalog(lang),
    })
}

#[derive(Deserialize)]
struct SendMessageRequest {
    text: String,
    client_message_id: String,
    #[serde(default)]
    attachments: Vec<PhotoUpload>,
    /// Files put into the conversation before (`POST …/files`), by the
    /// `artifact_id` that answer gave. They go with this message.
    #[serde(default)]
    file_ids: Vec<String>,
    /// The Selu is still answering the message before: stop that and take
    /// this one instead of refusing it.
    #[serde(default)]
    interrupt: bool,
    /// The card the message is about, when it answers one. The words then
    /// come without any line naming the card. Empty counts as not sent.
    #[serde(default)]
    about_card_id: Option<String>,
}

#[derive(Deserialize)]
struct PhotoUpload {
    filename: String,
    mime_type: String,
    data_base64: String,
}

/// Bound both encoded and decoded sizes before allocating or starting a run.
/// Native clients normalize photos to JPEG; PNG, GIF and WebP are also accepted.
fn decode_photos(photos: Vec<PhotoUpload>) -> Result<Vec<InboundAttachmentInput>, &'static str> {
    const MAX_PHOTO: usize = 2 * 1024 * 1024;
    const MAX_TOTAL: usize = 12 * 1024 * 1024;
    if photos.len() > 10 {
        return Err("conversation.too_many_photos");
    }
    let mut total = 0;
    photos
        .into_iter()
        .map(|photo| {
            if photo.data_base64.len() > MAX_PHOTO.div_ceil(3) * 4 {
                return Err("conversation.photo_too_large");
            }
            let data = STANDARD
                .decode(&photo.data_base64)
                .map_err(|_| "conversation.invalid_photo")?;
            total += data.len();
            if data.len() > MAX_PHOTO || total > MAX_TOTAL {
                return Err("conversation.photo_too_large");
            }
            let valid = match photo.mime_type.as_str() {
                "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
                "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
                "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
                "image/webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
                _ => false,
            };
            if !valid {
                return Err("conversation.invalid_photo");
            }
            // A filename is a display label, never a filesystem path.
            let filename: String = photo
                .filename
                .chars()
                .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
                .take(120)
                .collect();
            Ok(InboundAttachmentInput {
                filename: if filename.is_empty() {
                    "photo".to_owned()
                } else {
                    filename
                },
                mime_type: photo.mime_type,
                data,
                kept: None,
            })
        })
        .collect()
}

fn validate_photo_command(
    text: &str,
    attachments: &[InboundAttachmentInput],
) -> Result<(), &'static str> {
    if !attachments.is_empty() && commands::is_command(text) {
        return Err(if attachments.iter().any(|file| file.kept.is_some()) {
            "conversation.file_command"
        } else {
            "conversation.photo_command"
        });
    }
    Ok(())
}

#[derive(Serialize)]
struct SendMessageResponse {
    /// The run the message started — or, with `meanwhile`, the run that was
    /// under way and has been handed it.
    run: ConversationRun,
    /// The Selu was at work when the message came: it is stored and shown,
    /// and the running turn takes it before its next step. When that turn
    /// ends first, the message starts the next one by itself (a new run on
    /// the events stream, known by this message's id).
    meanwhile: bool,
}

impl SendMessageResponse {
    fn started(run: ConversationRun) -> Self {
        Self {
            run,
            meanwhile: false,
        }
    }
}

/// Accept a user message and start exactly one durable run. The response is
/// intentionally asynchronous; clients learn every transition via `/events`.
async fn send_message(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(request): Json<SendMessageRequest>,
) -> Response {
    let text = request.text.trim().to_owned();
    if (text.is_empty() && request.attachments.is_empty() && request.file_ids.is_empty())
        || Uuid::parse_str(&request.client_message_id).is_err()
    {
        return refused(
            &user,
            StatusCode::BAD_REQUEST,
            "conversation.invalid_message",
        );
    }
    let Some((owner_id, pipe_id)) =
        (match conversations::conversation_owner(&state.db, &conversation_id).await {
            Ok(owner) => owner,
            Err(error) => return internal_error(&user, error),
        })
    else {
        return not_found(&user);
    };
    if owner_id != user.user_id {
        return not_found(&user);
    }

    // A conversation whose connection is gone (one that took place in a
    // messenger, say) stays to be read; nothing is written into it.
    match conversations::is_closed(&state.db, &pipe_id).await {
        Ok(false) => {}
        Ok(true) => {
            return refused(&user, StatusCode::CONFLICT, "conversation.connection_gone");
        }
        Err(error) => return internal_error(&user, error),
    }

    // An idempotent retry wins over the active-run guard.
    if let Ok(Some(row)) = sqlx::query_as::<_, (String, String, Option<String>, String, Option<String>, Option<String>)>(
        "SELECT id, status, error_code, created_at, started_at, completed_at FROM conversation_runs WHERE user_id = ? AND client_message_id = ?",
    ).bind(&user.user_id).bind(&request.client_message_id).fetch_optional(&state.db).await {
        let run = ConversationRun {
            id: row.0, client_message_id: request.client_message_id, status: row.1, error_code: row.2,
            created_at: row.3, started_at: row.4, completed_at: row.5,
        };
        return match run.canonicalized() {
            Ok(run) => Json(SendMessageResponse::started(run)).into_response(),
            Err(error) => internal_error(&user, error),
        };
    }
    // So is the retry of a message that was handed to a running turn: it is
    // in the conversation, and whichever run is newest there has it.
    let heard_before: Option<i64> = match sqlx::query_scalar(
        "SELECT 1 FROM messages WHERE id = ? AND thread_id = ? AND role = 'user'",
    )
    .bind(&request.client_message_id)
    .bind(&conversation_id)
    .fetch_optional(&state.db)
    .await
    {
        Ok(found) => found,
        Err(error) => return internal_error(&user, error.into()),
    };
    if heard_before.is_some() {
        return match conversations::list_runs(&state.db, &conversation_id).await {
            Ok(runs) => match runs.into_iter().next() {
                Some(run) => Json(SendMessageResponse {
                    run,
                    meanwhile: true,
                })
                .into_response(),
                None => refused(&user, StatusCode::CONFLICT, "conversation.run_in_progress"),
            },
            Err(error) => internal_error(&user, error),
        };
    }
    let mut attachments = match decode_photos(request.attachments) {
        Ok(attachments) => attachments,
        Err(code) => {
            return refused(&user, StatusCode::BAD_REQUEST, code);
        }
    };
    // Files that were put into this conversation before. Each must be one
    // of this person's, here: an id that is unknown, someone else's or of
    // another conversation is refused, never dropped quietly.
    let mut file_ids = request.file_ids;
    file_ids.dedup();
    if file_ids.len() > crate::api::files::MAX_FILES_PER_MESSAGE {
        return refused(
            &user,
            StatusCode::BAD_REQUEST,
            "conversation.too_many_files",
        );
    }
    for file_id in &file_ids {
        match crate::api::files::kept_file(&state, &user.user_id, &conversation_id, file_id.trim())
            .await
        {
            Some(file) => attachments.push(InboundAttachmentInput::kept(file)),
            None => {
                return refused(
                    &user,
                    StatusCode::BAD_REQUEST,
                    "conversation.file_not_found",
                );
            }
        }
    }
    // Commands don't accept images; never silently discard a photo.
    if let Err(code) = validate_photo_command(&text, &attachments) {
        return refused(&user, StatusCode::BAD_REQUEST, code);
    }
    // A message about a card names one of the person's own cards, in the
    // conversation their cards live in. Anything else is refused: a link
    // that was dropped quietly would leave the Selu guessing which card.
    let about_card = match request
        .about_card_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        None => None,
        Some(card_id) => {
            match card_service::answerable(&state, &user.user_id, &conversation_id, card_id).await {
                Ok(Some(card)) => Some(card),
                Ok(None) => {
                    return refused(
                        &user,
                        StatusCode::NOT_FOUND,
                        "conversation.about_card_not_found",
                    );
                }
                Err(error) => return internal_error(&user, error),
            }
        }
    };
    let active: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_runs WHERE thread_id = ? AND status IN ('queued','running','waiting_for_approval','cancelling')",
    ).bind(&conversation_id).fetch_one(&state.db).await {
        Ok(value) => value,
        Err(error) => return internal_error(&user, error.into()),
    };
    let is_command = commands::is_command(&text);
    let (mut text, mut attachments, mut about_card) = (text, attachments, about_card);
    let mut client_message_id = request.client_message_id;
    if active > 0 && request.interrupt {
        // New words replace the unfinished request, when the sender says so.
        let freed = match runs::stop_runs(&state, &user.user_id, &conversation_id).await {
            Ok(_) => runs::wait_until_free(&state, &conversation_id, Duration::from_secs(20)).await,
            Err(error) => return internal_error(&user, error),
        };
        if !freed {
            return refused(&user, StatusCode::CONFLICT, "conversation.run_in_progress");
        }
    } else if active > 0 {
        // The Selu is at work here: the message goes to the turn that is
        // running, as what the person says meanwhile. A command is for the
        // server and waits for the turn to end instead.
        let said = runs::SaidNow {
            text,
            attachments,
            client_message_id,
            about_card: about_card.as_ref().map(AboutCard::of),
        };
        let outcome = if is_command {
            if runs::wait_until_free(&state, &conversation_id, Duration::from_secs(20)).await {
                Ok(runs::SaidMeanwhile::Free(said))
            } else {
                Ok(runs::SaidMeanwhile::Busy)
            }
        } else {
            runs::say_meanwhile(
                &state,
                &user.user_id,
                &conversation_id,
                &pipe_id,
                said,
                Duration::from_secs(20),
            )
            .await
        };
        match outcome {
            Ok(runs::SaidMeanwhile::Heard(run)) => {
                // Answering a card is having opened it, wherever it was typed.
                if let Some(card) = &about_card {
                    if let Err(error) =
                        card_service::set_state(&state, &user.user_id, &card.id, UserState::Opened)
                            .await
                    {
                        tracing::warn!(card_id = %card.id, "Could not mark an answered card as opened: {error:?}");
                    }
                }
                return Json(SendMessageResponse {
                    run,
                    meanwhile: true,
                })
                .into_response();
            }
            // What was under way ended first: the message starts a turn.
            Ok(runs::SaidMeanwhile::Free(said)) => {
                text = said.text;
                attachments = said.attachments;
                client_message_id = said.client_message_id;
            }
            Ok(runs::SaidMeanwhile::Busy) => {
                return refused(&user, StatusCode::CONFLICT, "conversation.run_in_progress");
            }
            Err(error) => return internal_error(&user, error),
        }
    }

    // A command is for the Selu itself, not about a card: it carries none.
    about_card = about_card.filter(|_| !is_command);
    let request = RunRequest {
        user_id: user.user_id.clone(),
        thread_id: conversation_id,
        pipe_id,
        trigger: RunTrigger::UserMessage,
        trigger_ref: None,
        mode: RunMode::Chat,
        input: RunInput {
            text,
            attachments,
            location_context: None,
            client_message_id: Some(client_message_id),
            skip_user_persist: false,
            extras: TurnExtras {
                about_card: about_card.as_ref().map(AboutCard::of),
                ..Default::default()
            },
        },
        channel_kind: ChannelKind::Interactive,
        watch: RunWatch::Live,
    };
    // The run is recorded before the response, so the client can follow it;
    // the turn itself happens after.
    let run = match runs::open_run(&state, &request).await {
        Ok(run) => run,
        Err(error) => return internal_error(&user, error),
    };
    let response = SendMessageResponse::started(run.record());
    // Answering a card is having opened it, wherever the answer was typed.
    if let Some(card) = &about_card {
        if let Err(error) =
            card_service::set_state(&state, &user.user_id, &card.id, UserState::Opened).await
        {
            tracing::warn!(card_id = %card.id, "Could not mark an answered card as opened: {error:?}");
        }
    }
    if is_command {
        tokio::spawn(execute_command_run(state, run, request.input.text));
    } else {
        tokio::spawn(async move {
            // The run records how it ended, and the client follows it there.
            let _ = run.drive(&state, request.input).await;
        });
    }
    Json(response).into_response()
}

/// A slash command is a run like any other, so clients see the reply through
/// the same events, but it completes without the agent engine. Its reply
/// is told to the phones like any answer, when nobody is looking.
async fn execute_command_run(state: AppState, run: Run, text: String) {
    let run_id = run.id.as_str();
    if let Err(error) = run.set_status(&state, RunStatus::Running, None).await {
        tracing::error!(run_id, "Could not start command run: {error:#}");
        return;
    }
    let reply = commands::try_handle_message(
        &state,
        &run.user_id,
        &run.thread_id,
        &text,
        Some(run.client_message_id()),
    )
    .await;
    let Some(reply) = reply else {
        tracing::error!(
            run_id,
            "Slash command could not be handled for this conversation"
        );
        let _ = run
            .set_status(&state, RunStatus::Failed, Some("conversation.agent_failed"))
            .await;
        return;
    };
    let answer = reply.text.clone();
    let message = conversations::ConversationMessage {
        id: reply.reply_message_id.clone(),
        role: "assistant".to_owned(),
        content: reply.text,
        created_at: reply.created_at,
        tool_calls: None,
        tool_call_id: None,
        attachments: None,
        compacted: false,
        card_id: None,
        spoken: false,
        about_card_id: None,
        about_card_title: None,
        paused: false,
        failed: false,
    };
    if let Err(error) = run
        .publish(
            &state,
            "message.created",
            &reply.reply_message_id,
            serde_json::json!({ "message": message }),
        )
        .await
    {
        tracing::warn!(run_id, "Could not publish command reply: {error:#}");
    }
    let ending = std::time::Instant::now();
    if let Err(error) = run.set_status(&state, RunStatus::Completed, None).await {
        tracing::error!(run_id, "Could not finish command run: {error:#}");
    }
    crate::notifications::answer::run_ended(
        &state,
        &run.user_id,
        &run.pipe_id,
        &run.thread_id,
        run_id,
        Some(&answer),
        ending,
    );
}

#[derive(Deserialize)]
struct TurnFeedbackRequest {
    /// `1` for a helpful reply, `-1` for an unhelpful one.
    rating: i64,
}

/// Record thumbs up/down for the most recent reply in a conversation. The
/// rating lands on the latest turn signal, which feeds the agent's behavioral
/// lessons. Rating while Selu is still working is refused so the rating cannot
/// attach to a reply the user has not seen yet.
async fn rate_latest_turn(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(request): Json<TurnFeedbackRequest>,
) -> Response {
    if !matches!(request.rating, 1 | -1) {
        return refused(
            &user,
            StatusCode::BAD_REQUEST,
            "conversation.invalid_feedback",
        );
    }
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    let active: i64 = match sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversation_runs WHERE thread_id = ? AND status IN ('queued','running','waiting_for_approval','cancelling')",
    ).bind(&conversation_id).fetch_one(&state.db).await {
        Ok(value) => value,
        Err(error) => return internal_error(&user, error.into()),
    };
    if active > 0 {
        return refused(&user, StatusCode::CONFLICT, "conversation.run_in_progress");
    }
    match improvement::rate_turn(&state.db, &user.user_id, &conversation_id, request.rating).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        // The turn signal is written shortly after a reply completes; a
        // conversation without one has nothing the rating could apply to.
        Ok(false) => refused(
            &user,
            StatusCode::NOT_FOUND,
            "conversation.feedback_unavailable",
        ),
        Err(error) => internal_error(&user, error),
    }
}

/// An app or a browser has this conversation on screen, in front of its
/// person, right now: said the moment an answer, a question or a failure
/// reaches it there. The phones are then not notified of what was just
/// seen (`notifications::answer`). Nothing is stored.
async fn seen(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    state.looking.note(&user.user_id, &conversation_id);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Serialize)]
struct StopResponse {
    /// The runs that were told to stop; empty when nothing was under way.
    stopped_run_ids: Vec<String>,
}

/// Stop what the Selu is doing in this conversation. What it wrote so far
/// stays; a tool that is already running finishes, and what it did stays
/// done. Each stopped run goes `cancelling`, then `cancelled`, on the
/// events stream.
async fn stop(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Response {
    if !owns_conversation(&state, &user, &conversation_id).await {
        return not_found(&user);
    }
    match runs::stop_runs(&state, &user.user_id, &conversation_id).await {
        Ok(stopped_run_ids) => Json(StopResponse { stopped_run_ids }).into_response(),
        Err(error) => internal_error(&user, error),
    }
}

#[derive(Deserialize)]
struct EventQuery {
    after: Option<i64>,
    conversation_id: Option<String>,
}

async fn events(
    user: ApiPrincipal,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(query): Query<EventQuery>,
) -> Response {
    // A paired device that listens here can be handed commands at once; it
    // counts as listening for as long as the stream is open.
    let listening = match crate::api::auth::authenticate(&headers, &state.db).await {
        Ok(crate::api::auth::Caller::Device(device)) => {
            Some(state.commands.listen(&device.device_id))
        }
        _ => None,
    };
    if let Some(ref conversation_id) = query.conversation_id {
        if !owns_conversation(&state, &user, conversation_id).await {
            return not_found(&user);
        }
    }
    // Subscribe before reading the durable replay window. Otherwise an event
    // committed between the query and subscription would be permanently lost
    // to this connection.
    let receiver = state.conversation_events.subscribe();
    let historical = match conversations::list_events(
        &state.db,
        &user.user_id,
        query.after.unwrap_or(0),
        query.conversation_id.as_deref(),
    )
    .await
    {
        Ok(events) => events,
        Err(error) => return internal_error(&user, error),
    };
    let replay_cursor = historical
        .last()
        .map(|event| event.id)
        .unwrap_or_else(|| query.after.unwrap_or(0));
    let user_id = user.user_id.clone();
    let filter_conversation_id = query.conversation_id;
    let event_stream = stream::unfold(
        (VecDeque::from(historical), receiver, replay_cursor),
        move |(mut queued, mut receiver, mut cursor)| {
            // Held by the stream: dropped when the connection goes away.
            let _listening = &listening;
            let user_id = user_id.clone();
            let filter_conversation_id = filter_conversation_id.clone();
            async move {
                loop {
                    let (event, is_live) = match queued.pop_front() {
                        Some(event) => (event, false),
                        None => match receiver.recv().await {
                            Ok(event) => (event, true),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        },
                    };
                    // The receiver may contain events already supplied by the
                    // replay query because it was intentionally subscribed
                    // first. SSE IDs make this suppression deterministic.
                    // Transient events carry id 0 and are never journaled,
                    // so they bypass the replay de-duplication.
                    let journaled = event.id > 0;
                    if is_live && journaled && event.id <= cursor {
                        continue;
                    }
                    if event.user_id == user_id
                        && filter_conversation_id
                            .as_deref()
                            .is_none_or(|id| id == event.conversation_id)
                    {
                        let data =
                            serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_owned());
                        let mut sse_event = axum::response::sse::Event::default()
                            .event(event.event_type)
                            .data(data);
                        if journaled {
                            sse_event = sse_event.id(event.id.to_string());
                        }
                        if is_live && journaled {
                            cursor = event.id;
                        }
                        return Some((Ok::<_, Infallible>(sse_event), (queued, receiver, cursor)));
                    }
                }
            }
        },
    );
    Sse::new(event_stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

#[derive(Deserialize)]
struct ApprovalDecision {
    approved: bool,
    /// Where the answer was given: `app` (the default), `notification` or
    /// `web`.
    via: Option<String>,
    /// With a yes to a question that has a draft: the text as the person
    /// wants it. It replaces the draft, and is what the tool gets.
    draft: Option<String>,
}

async fn decide_approval(
    user: ApiPrincipal,
    State(state): State<AppState>,
    Path(approval_id): Path<String>,
    Json(decision): Json<ApprovalDecision>,
) -> Response {
    // The question is a row: it can be answered after a restart, and by
    // whichever of the user's clients gets there first.
    // "voice" is only ever recorded by a voice session that heard the yes.
    let via = decision
        .via
        .as_deref()
        .filter(|via| *via != "voice")
        .unwrap_or("app");
    if let (true, Some(text)) = (decision.approved, decision.draft.as_deref()) {
        use crate::permissions::approvals::DraftRefused;
        match crate::services::approvals::edit_draft(&state, &user.user_id, &approval_id, text)
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(DraftRefused::NotEditable)) => {
                return refused(
                    &user,
                    StatusCode::CONFLICT,
                    "conversation.approval_draft_not_editable",
                );
            }
            Ok(Err(DraftRefused::Empty)) => {
                return refused(
                    &user,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "conversation.approval_draft_empty",
                );
            }
            Ok(Err(DraftRefused::TooLong)) => {
                return refused(
                    &user,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "conversation.approval_draft_too_long",
                );
            }
            Err(error) => return internal_error(&user, error),
        }
    }
    match crate::services::approvals::decide(
        &state,
        &user.user_id,
        &approval_id,
        decision.approved,
        via,
    )
    .await
    {
        Ok(decided) if decided.is_settled() => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => refused(
            &user,
            StatusCode::NOT_FOUND,
            "conversation.approval_expired",
        ),
        Err(error) => internal_error(&user, error),
    }
}

async fn owns_conversation(state: &AppState, user: &ApiPrincipal, conversation_id: &str) -> bool {
    matches!(conversations::conversation_owner(&state.db, conversation_id).await, Ok(Some((owner, _))) if owner == user.user_id)
}

/// What every conversation error says, in the caller's language. The code
/// is what clients act on; the sentence is for showing as it is.
fn error_message(language: &str, code: &str) -> &'static str {
    let de = language.starts_with("de");
    let (english, german) = match code {
        "conversation.not_found" => (
            "This conversation is no longer here.",
            "Diese Unterhaltung gibt es nicht mehr.",
        ),
        "conversation.invalid_cursor" => (
            "The list could not be continued. Open it again from the start.",
            "Die Liste konnte nicht fortgesetzt werden. Öffne sie noch einmal von vorn.",
        ),
        "conversation.invalid_title" => (
            "Give the conversation a name with at least one letter.",
            "Gib der Unterhaltung einen Namen mit mindestens einem Zeichen.",
        ),
        "conversation.no_changes" => ("There was nothing to change.", "Es gab nichts zu ändern."),
        "conversation.cannot_be_saved" => (
            "This conversation can't be saved.",
            "Diese Unterhaltung kann nicht gespeichert werden.",
        ),
        "conversation.cannot_be_deleted" => (
            "This chat is always here for you, so it can't be deleted.",
            "Dieser Chat ist immer für dich da und kann deshalb nicht gelöscht werden.",
        ),
        "conversation.run_in_progress" => (
            "Your Selu is still busy with something. Try again in a moment.",
            "Dein Selu ist noch mit etwas beschäftigt. Versuch es gleich noch einmal.",
        ),
        "conversation.connection_gone" => (
            "This conversation was held over a connection that is no longer there. You can still read it.",
            "Diese Unterhaltung lief über eine Verbindung, die es nicht mehr gibt. Du kannst sie weiterhin lesen.",
        ),
        "conversation.about_card_not_found" => (
            "What you were answering is no longer there. Your message was not sent.",
            "Das, worauf du antworten wolltest, gibt es nicht mehr. Deine Nachricht wurde nicht gesendet.",
        ),
        "conversation.page_invalid" => (
            "That part of the conversation could not be shown. Open the conversation again.",
            "Dieser Teil der Unterhaltung konnte nicht gezeigt werden. Öffne die Unterhaltung noch einmal.",
        ),
        "conversation.message_not_found" => (
            "That part of the conversation is no longer here.",
            "Diesen Teil der Unterhaltung gibt es nicht mehr.",
        ),
        "conversation.invalid_message" => (
            "The message was empty or could not be read. Try sending it again.",
            "Die Nachricht war leer oder nicht lesbar. Schick sie bitte noch einmal.",
        ),
        "conversation.too_many_photos" => (
            "That is too many photos for one message. Send fewer at a time.",
            "Das sind zu viele Fotos für eine Nachricht. Schick weniger auf einmal.",
        ),
        "conversation.photo_too_large" => (
            "A photo is too large. Try a smaller one.",
            "Ein Foto ist zu groß. Versuch es mit einem kleineren.",
        ),
        "conversation.invalid_photo" => (
            "A photo could not be read. Use a JPEG, PNG, GIF or WebP picture.",
            "Ein Foto konnte nicht gelesen werden. Nimm ein Bild als JPEG, PNG, GIF oder WebP.",
        ),
        "conversation.file_too_large" => (
            "This file is too large. A file can be up to 40 MB.",
            "Diese Datei ist zu groß. Eine Datei darf bis zu 40 MB haben.",
        ),
        "conversation.file_unsupported" => (
            "This file is not a PDF. For now, PDFs are the files your Selu can read.",
            "Diese Datei ist kein PDF. Im Moment kann dein Selu PDFs lesen, andere Dateien noch nicht.",
        ),
        "conversation.file_locked" => (
            "This PDF is protected with a password, so your Selu can't open it. Save a copy without the password and send that.",
            "Dieses PDF ist mit einem Passwort geschützt, deshalb kann dein Selu es nicht öffnen. Speichere eine Kopie ohne Passwort und schick die.",
        ),
        "conversation.file_unreadable" => (
            "This PDF could not be opened. It may be damaged. Try another copy of it.",
            "Dieses PDF ließ sich nicht öffnen. Vielleicht ist es beschädigt. Versuch es mit einer anderen Kopie.",
        ),
        "conversation.file_too_many_pages" => (
            "This PDF has more than 2,000 pages. Send the part you need as a smaller file.",
            "Dieses PDF hat mehr als 2.000 Seiten. Schick den Teil, den du brauchst, als kleinere Datei.",
        ),
        "conversation.file_not_found" => (
            "A file of this message is no longer there. Add it again and send once more.",
            "Eine Datei dieser Nachricht ist nicht mehr da. Füg sie noch einmal hinzu und schick die Nachricht erneut.",
        ),
        "conversation.file_in_use" => (
            "This file belongs to a message that was sent, so it stays with the conversation.",
            "Diese Datei gehört zu einer gesendeten Nachricht und bleibt deshalb bei der Unterhaltung.",
        ),
        "conversation.too_many_files" => (
            "That is too many files for one message. Send up to five at a time.",
            "Das sind zu viele Dateien für eine Nachricht. Schick bis zu fünf auf einmal.",
        ),
        "conversation.file_command" => (
            "Files can't be sent together with a command. Send them separately.",
            "Dateien können nicht zusammen mit einem Befehl geschickt werden. Schick sie einzeln.",
        ),
        "conversation.photo_command" => (
            "Photos can't be sent together with a command. Send them separately.",
            "Fotos können nicht zusammen mit einem Befehl geschickt werden. Schick sie einzeln.",
        ),
        "conversation.invalid_feedback" => (
            "Choose thumbs up or thumbs down.",
            "Wähle Daumen hoch oder Daumen runter.",
        ),
        "conversation.feedback_unavailable" => (
            "There is no reply to rate yet.",
            "Es gibt noch keine Antwort zum Bewerten.",
        ),
        "conversation.approval_draft_not_editable" => (
            "This text can no longer be changed. Look at the question again.",
            "Dieser Text lässt sich nicht mehr ändern. Schau dir die Frage noch einmal an.",
        ),
        "conversation.approval_draft_empty" => (
            "There is nothing to send. Write something, or choose Not now.",
            "Da steht nichts zum Senden. Schreib etwas oder wähle Jetzt nicht.",
        ),
        "conversation.approval_draft_too_long" => (
            "That is too long to send. Make it shorter.",
            "Das ist zu lang zum Senden. Kürze es etwas.",
        ),
        "conversation.approval_expired" => (
            "This question is no longer open. Ask your Selu again if you still need it.",
            "Diese Frage ist nicht mehr offen. Frag dein Selu noch einmal, wenn du es noch brauchst.",
        ),
        "conversation.channel_not_found" => (
            "Selu could not find where to start this conversation. Try again from the app.",
            "Selu konnte nicht finden, wo diese Unterhaltung beginnen soll. Versuch es noch einmal aus der App.",
        ),
        // `conversation.unavailable` and anything without words of its own.
        _ => (
            "That didn't work just now. Try again in a moment.",
            "Das hat gerade nicht geklappt. Versuch es gleich noch einmal.",
        ),
    };
    if de { german } else { english }
}

/// The shared `/api/v1` error envelope, `{"error": {"code", "message"}}`.
pub(super) fn refused(user: &ApiPrincipal, status: StatusCode, code: &'static str) -> Response {
    json_error(status, code, error_message(&user.language, code))
}

pub(super) fn not_found(user: &ApiPrincipal) -> Response {
    refused(user, StatusCode::NOT_FOUND, "conversation.not_found")
}

pub(super) fn internal_error(user: &ApiPrincipal, error: anyhow::Error) -> Response {
    tracing::error!(error = %error, "Conversation API request failed");
    refused(
        user,
        StatusCode::INTERNAL_SERVER_ERROR,
        "conversation.unavailable",
    )
}

#[cfg(test)]
mod photo_tests {
    use super::*;

    fn photo(mime: &str, bytes: &[u8]) -> PhotoUpload {
        PhotoUpload {
            filename: "photo.jpg".into(),
            mime_type: mime.into(),
            data_base64: STANDARD.encode(bytes),
        }
    }

    #[test]
    fn old_text_clients_need_no_attachment_field() {
        let value: SendMessageRequest = serde_json::from_value(serde_json::json!({
            "text": "Hello", "client_message_id": Uuid::new_v4().to_string()
        }))
        .unwrap();
        assert!(value.attachments.is_empty());
    }

    #[test]
    fn validates_photo_type_and_content() {
        assert!(decode_photos(vec![photo("image/jpeg", &[0xff, 0xd8, 0xff, 0xd9])]).is_ok());
        assert!(decode_photos(vec![photo("image/png", b"not a PNG")]).is_err());
        assert!(decode_photos(vec![photo("image/svg+xml", b"<svg/>")]).is_err());
        assert!(
            decode_photos(vec![PhotoUpload {
                filename: "p".into(),
                mime_type: "image/jpeg".into(),
                data_base64: "%%%".into()
            }])
            .is_err()
        );
    }

    #[test]
    fn enforces_photo_count_and_size_limits() {
        assert!(matches!(
            decode_photos(
                (0..11)
                    .map(|_| photo("image/jpeg", &[0xff, 0xd8, 0xff]))
                    .collect()
            ),
            Err("conversation.too_many_photos")
        ));
        assert!(matches!(
            decode_photos(vec![photo("image/jpeg", &vec![0xff; 2 * 1024 * 1024 + 1])]),
            Err("conversation.photo_too_large")
        ));
    }

    #[test]
    fn rejects_photos_with_slash_commands() {
        let attachments = decode_photos(vec![photo("image/jpeg", &[0xff, 0xd8, 0xff])]).unwrap();
        assert_eq!(
            validate_photo_command("/help", &attachments),
            Err("conversation.photo_command")
        );
        assert!(validate_photo_command("Help with 1/2 cup", &attachments).is_ok());
        assert!(validate_photo_command("/help", &[]).is_ok());
    }

    #[test]
    fn filename_is_only_a_display_label() {
        let mut input = photo("image/jpeg", &[0xff, 0xd8, 0xff]);
        input.filename = "../folder/\nphoto.jpg".into();
        let result = decode_photos(vec![input]).unwrap();
        assert!(!result[0].filename.contains('/'));
        assert!(!result[0].filename.contains('\n'));
    }
}

#[cfg(test)]
mod main_conversation_tests {
    use super::*;
    use crate::proactive::test_support::{TestApp, test_app};
    use crate::services::auth::SESSION_COOKIE;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn call(
        app: &TestApp,
        method: &str,
        path: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(path);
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

    /// Wait until a run has ended, and expect it to have gone well.
    async fn finished(app: &TestApp, run_id: &str) {
        for _ in 0..400 {
            let status: String =
                sqlx::query_scalar("SELECT status FROM conversation_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_one(&app.state.db)
                    .await
                    .unwrap();
            if !matches!(status.as_str(), "queued" | "running") {
                assert_eq!(status, "completed");
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the run did not finish");
    }

    fn keys(value: &Value) -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    #[tokio::test]
    async fn the_selu_chat_is_made_on_first_use_and_looks_like_any_conversation() {
        let app = test_app().await;
        let (status, _) = call(&app, "GET", "/api/v1/conversations/main", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let session = session(&app, &app.user_id).await;
        let (status, first) = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = first["conversation"]["id"].as_str().unwrap().to_string();
        assert_eq!(first["conversation"]["kind"], "main");
        assert_eq!(first["conversation"]["can_save"], false);
        assert_eq!(first["conversation"]["status"], "active");
        assert_eq!(first["conversation"]["message_count"], 0);
        assert_eq!(first["messages"], json!([]));
        assert_eq!(first["runs"], json!([]));

        // The same one every time, and the same answer as asking by id.
        let (_, again) = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&session),
            None,
        )
        .await;
        assert_eq!(again["conversation"]["id"], id.as_str());
        let (status, by_id) = call(
            &app,
            "GET",
            &format!("/api/v1/conversations/{id}"),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(by_id, again);

        // Exactly the shape of an ordinary conversation.
        let (_, created) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&session),
            Some(json!({})),
        )
        .await;
        let ordinary_id = created["id"].as_str().unwrap();
        let (_, ordinary) = call(
            &app,
            "GET",
            &format!("/api/v1/conversations/{ordinary_id}"),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(keys(&first), keys(&ordinary));
        assert_eq!(
            keys(&first["conversation"]),
            keys(&ordinary["conversation"])
        );
        assert_eq!(
            first["conversation"]["channel_id"], ordinary["conversation"]["channel_id"],
            "the Selu chat lives where new conversations are made"
        );
    }

    #[tokio::test]
    async fn the_selu_chat_is_not_on_the_list_and_cannot_be_saved_or_deleted() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let (_, main) = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&session),
            None,
        )
        .await;
        let id = main["conversation"]["id"].as_str().unwrap().to_string();
        let path = format!("/api/v1/conversations/{id}");
        // Even with messages in it, it is not a conversation on the list.
        sqlx::query(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content) VALUES ('m1', ?, ?, 'user', 'Hello')",
        )
        .bind(main["conversation"]["channel_id"].as_str().unwrap())
        .bind(&id)
        .execute(&app.state.db)
        .await
        .unwrap();
        sqlx::query("UPDATE threads SET started_at = created_at WHERE id = ?")
            .bind(&id)
            .execute(&app.state.db)
            .await
            .unwrap();

        for list in ["/api/v1/conversations", "/api/v1/conversations?saved=false"] {
            let (status, listed) = call(&app, "GET", list, Some(&session), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(listed["conversations"], json!([]), "{list}");
        }

        let (status, body) = call(
            &app,
            "PATCH",
            &path,
            Some(&session),
            Some(json!({"saved": true})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "conversation.cannot_be_saved");

        let (status, body) = call(&app, "DELETE", &path, Some(&session), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "conversation.cannot_be_deleted");
        assert_eq!(
            body["error"]["message"],
            "This chat is always here for you, so it can't be deleted."
        );
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let (_, body) = call(&app, "DELETE", &path, Some(&session), None).await;
        assert_eq!(
            body["error"]["message"],
            "Dieser Chat ist immer für dich da und kann deshalb nicht gelöscht werden."
        );
        let (status, still) = call(&app, "GET", &path, Some(&session), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(still["messages"].as_array().unwrap().len(), 1);

        // The notebook is the Selu's own and stays as well.
        let notebook = crate::agents::thread::find_or_create_singleton_thread(
            &app.state.db,
            main["conversation"]["channel_id"].as_str().unwrap(),
            &app.user_id,
            "notebook",
        )
        .await
        .unwrap();
        let (status, body) = call(
            &app,
            "DELETE",
            &format!("/api/v1/conversations/{notebook}"),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "conversation.cannot_be_deleted");

        // An ordinary conversation is deleted as before; somebody else's Selu
        // chat is not there for me at all.
        let (_, created) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&session),
            Some(json!({})),
        )
        .await;
        let ordinary = format!("/api/v1/conversations/{}", created["id"].as_str().unwrap());
        let (status, _) = call(&app, "DELETE", &ordinary, Some(&session), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let other = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
             VALUES (?, ?, 'Other', 'x', 'en', 'UTC')",
        )
        .bind(&other)
        .bind(&other)
        .execute(&app.state.db)
        .await
        .unwrap();
        let other_session = self::session(&app, &other).await;
        let (_, theirs) = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&other_session),
            None,
        )
        .await;
        assert_ne!(theirs["conversation"]["id"], id.as_str());
        let (status, _) = call(&app, "GET", &path, Some(&other_session), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// A conversation that took place in a messenger stays to be read, as
    /// closed, and cannot be written into — whether its pipe was switched
    /// off (what the migration does) or not.
    #[tokio::test]
    async fn a_conversation_from_a_messenger_is_read_here_as_closed() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        for (pipe, active) in [("old-telegram", 0), ("stray-imessage", 1)] {
            sqlx::query(
                "INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url, active)
                 VALUES (?, ?, 'Telegram: Home', 'telegram', '', '', ?)",
            )
            .bind(pipe)
            .bind(&app.user_id)
            .bind(active)
            .execute(&app.state.db)
            .await
            .unwrap();
            let thread_id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO threads (id, pipe_id, user_id, status, started_at) VALUES (?, ?, ?, 'active', datetime('now'))",
            )
            .bind(&thread_id)
            .bind(pipe)
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO messages (id, pipe_id, thread_id, role, content) VALUES (?, ?, ?, 'user', 'Written in the messenger')",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(pipe)
            .bind(&thread_id)
            .execute(&app.state.db)
            .await
            .unwrap();
            let path = format!("/api/v1/conversations/{thread_id}");

            let (status, body) = call(&app, "GET", &path, Some(&session), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["conversation"]["channel_kind"], "closed");
            assert_eq!(body["messages"][0]["content"], "Written in the messenger");

            let (status, body) = call(
                &app,
                "POST",
                &format!("{path}/messages"),
                Some(&session),
                Some(json!({"text": "hi", "client_message_id": uuid::Uuid::new_v4().to_string()})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["error"]["code"], "conversation.connection_gone");
        }
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_runs")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(runs, 0);

        // A new conversation is always one of the web chat, whatever is asked for.
        let (status, _) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&session),
            Some(json!({"pipe_id": "old-telegram"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, created) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&session),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(created["channel_kind"], "web");
    }

    /// Every error of the conversation endpoints is the shared envelope,
    /// with a sentence in the caller's language.
    /// An app or a browser says the conversation is in front of its
    /// person; an answer that arrived just before is then not sent to the
    /// phones as well.
    #[tokio::test]
    async fn saying_a_conversation_is_on_screen_is_only_for_its_owner() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let (_, main) = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&session),
            None,
        )
        .await;
        let id = main["conversation"]["id"].as_str().unwrap().to_string();
        let path = format!("/api/v1/conversations/{id}/seen");
        let before = std::time::Instant::now();

        // Not signed in: nothing is noted.
        let (status, _) = call(&app, "POST", &path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Somebody else's conversation is not there for them.
        let stranger = crate::devices::registry::tests::seed_user(&app.state.db).await;
        let other = crate::services::auth::create_session(&app.state.db, &stranger)
            .await
            .unwrap();
        let (status, body) = call(&app, "POST", &path, Some(&other), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "conversation.not_found");
        assert!(!app.state.looking.since(&app.user_id, &id, before));
        assert!(!app.state.looking.since(&stranger, &id, before));

        let (status, body) = call(&app, "POST", &path, Some(&session), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(body, Value::Null);
        assert!(app.state.looking.since(&app.user_id, &id, before));
    }

    /// An answer to a card names it by id, beside the words. Only the
    /// person's own card, in the chat their cards live in, is taken; the
    /// message, the feed and the Selu all say which card it is.
    #[tokio::test]
    async fn a_message_about_a_card_is_stored_with_the_card_and_refused_for_any_other() {
        use crate::proactive::cards::{self, Proposal};
        let app = test_app().await;
        let me = session(&app, &app.user_id).await;
        let (_, main) = call(&app, "GET", "/api/v1/conversations/main", Some(&me), None).await;
        let main_id = main["conversation"]["id"].as_str().unwrap().to_string();
        let messages = format!("/api/v1/conversations/{main_id}/messages");
        let card = cards::insert(
            &app.state.db,
            &app.user_id,
            &Proposal {
                kind: "heads_up".into(),
                title: "The roofer\nwrote".into(),
                body_md: "He can come on Thursday.".into(),
                why: "You asked him.".into(),
                topic_key: "roof".into(),
                importance: 80,
                urgency: "today".into(),
                actions: Vec::new(),
            },
            "notify",
            None,
            Some("run-1"),
            &[],
        )
        .await
        .unwrap();
        let send = |text: &str, about: Value| {
            json!({ "text": text, "client_message_id": Uuid::new_v4().to_string(),
                    "about_card_id": about })
        };
        let stored = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages")
                .fetch_one(&app.state.db)
                .await
                .unwrap()
        };

        // A card that does not exist, somebody else's card, and the
        // person's own card in a conversation it does not live in.
        let stranger = crate::devices::registry::tests::seed_user(&app.state.db).await;
        let them = session(&app, &stranger).await;
        let (_, theirs) = call(&app, "GET", "/api/v1/conversations/main", Some(&them), None).await;
        let their_messages = format!(
            "/api/v1/conversations/{}/messages",
            theirs["conversation"]["id"].as_str().unwrap()
        );
        let (_, aside) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&me),
            Some(json!({})),
        )
        .await;
        let aside_messages = format!(
            "/api/v1/conversations/{}/messages",
            aside["id"].as_str().unwrap()
        );
        for (path, who, about) in [
            (&messages, &me, json!("no-such-card")),
            (&their_messages, &them, json!(card.id)),
            (&aside_messages, &me, json!(card.id)),
        ] {
            let (status, body) = call(
                &app,
                "POST",
                path,
                Some(who),
                Some(send("Thursday is fine", about)),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            assert_eq!(body["error"]["code"], "conversation.about_card_not_found");
            assert_eq!(keys(&body["error"]), ["code", "message"]);
        }
        assert_eq!(stored().await, 0, "nothing is stored for a refused message");
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_runs")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(runs, 0);
        assert_eq!(
            cards::get(&app.state.db, &app.user_id, &card.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            card.status
        );

        // The person's own card: the words only, the card beside them.
        app.model
            .push(crate::llm::provider::LlmResponse::Text(
                "I will tell him.".into(),
            ))
            .await;
        let (status, sent) = call(
            &app,
            "POST",
            &messages,
            Some(&me),
            Some(send("Thursday is fine", json!(card.id))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let run_id = sent["run"]["id"].as_str().unwrap().to_string();
        finished(&app, &run_id).await;
        let (_, snapshot) = call(&app, "GET", "/api/v1/conversations/main", Some(&me), None).await;
        let listed = snapshot["messages"].as_array().unwrap();
        assert_eq!(listed.len(), 2, "{listed:#?}");
        assert_eq!(listed[0]["content"], "Thursday is fine");
        assert_eq!(listed[0]["about_card_id"], card.id.as_str());
        assert_eq!(listed[0]["about_card_title"], "The roofer wrote");
        // It is not the card's own place in the chat.
        assert_eq!(listed[0]["card_id"], Value::Null);
        // Every message says so, also when it is about no card.
        for message in listed {
            let keys = keys(message);
            assert!(
                keys.contains(&"about_card_id".to_string())
                    && keys.contains(&"about_card_title".to_string()),
                "{message}"
            );
        }
        assert_eq!(listed[1]["about_card_id"], Value::Null);
        assert_eq!(listed[1]["about_card_title"], Value::Null);
        // The feed announces the same message.
        let announced: String = sqlx::query_scalar(
            "SELECT payload_json FROM conversation_events
             WHERE event_type = 'message.created' AND run_id = ? ORDER BY rowid LIMIT 1",
        )
        .bind(&run_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        let announced: Value = serde_json::from_str(&announced).unwrap();
        assert_eq!(announced["message"]["content"], "Thursday is fine");
        assert_eq!(announced["message"]["about_card_id"], card.id.as_str());
        assert_eq!(announced["message"]["about_card_title"], "The roofer wrote");
        // Answering it is having opened it.
        assert_eq!(
            cards::get(&app.state.db, &app.user_id, &card.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "opened"
        );
        // The Selu read which card, by id, and what it said: the card has
        // no place in the chat it reads.
        let calls = app.model.calls().await;
        let read = calls
            .iter()
            .filter_map(|call| call.messages.last())
            .map(|last| last.content.as_text().to_string())
            .find(|text| text.ends_with("]\nThursday is fine"))
            .expect("the chat call of the turn");
        assert!(
            read.contains(&format!(
                "About your card {}, titled \"The roofer wrote\"",
                card.id
            )) && read.contains("it said: \"He can come on Thursday.\""),
            "{read}"
        );

        // Sent without the field, or with an empty one: about no card.
        app.model
            .push(crate::llm::provider::LlmResponse::Text("Good.".into()))
            .await;
        let (status, sent) = call(
            &app,
            "POST",
            &messages,
            Some(&me),
            Some(send("And otherwise?", json!("  "))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        finished(&app, sent["run"]["id"].as_str().unwrap()).await;
        let about: Option<String> = sqlx::query_scalar(
            "SELECT about_card_id FROM messages WHERE content = 'And otherwise?'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert_eq!(about, None);
    }

    #[tokio::test]
    async fn errors_use_the_shared_envelope_in_the_callers_language() {
        let app = test_app().await;
        let session = session(&app, &app.user_id).await;
        let envelope = |body: &Value| -> (String, String) {
            assert_eq!(keys(body), ["error"], "{body}");
            assert_eq!(keys(&body["error"]), ["code", "message"], "{body}");
            (
                body["error"]["code"].as_str().unwrap().to_string(),
                body["error"]["message"].as_str().unwrap().to_string(),
            )
        };

        // A conversation that is not there, on every endpoint that takes one.
        let missing = format!("/api/v1/conversations/{}", uuid::Uuid::new_v4());
        for (method, path, body) in [
            ("GET", missing.clone(), None),
            ("PATCH", missing.clone(), Some(json!({"title": "x"}))),
            ("DELETE", missing.clone(), None),
            (
                "POST",
                format!("{missing}/messages"),
                Some(json!({"text": "hi", "client_message_id": uuid::Uuid::new_v4().to_string()})),
            ),
            (
                "POST",
                format!("{missing}/feedback"),
                Some(json!({"rating": 1})),
            ),
            ("POST", format!("{missing}/seen"), None),
            (
                "GET",
                format!("/api/v1/events?conversation_id={}", uuid::Uuid::new_v4()),
                None,
            ),
        ] {
            let (status, body) = call(&app, method, &path, Some(&session), body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(
                envelope(&body),
                (
                    "conversation.not_found".to_string(),
                    "This conversation is no longer here.".to_string()
                ),
                "{method} {path}"
            );
        }

        let (status, body) = call(
            &app,
            "GET",
            "/api/v1/conversations?before=nonsense",
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(envelope(&body).0, "conversation.invalid_cursor");

        let (_, created) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&session),
            Some(json!({})),
        )
        .await;
        let conversation = format!("/api/v1/conversations/{}", created["id"].as_str().unwrap());
        for (method, path, body, status, code) in [
            (
                "PATCH",
                conversation.clone(),
                json!({"title": "  "}),
                StatusCode::BAD_REQUEST,
                "conversation.invalid_title",
            ),
            (
                "PATCH",
                conversation.clone(),
                json!({}),
                StatusCode::BAD_REQUEST,
                "conversation.no_changes",
            ),
            (
                "POST",
                format!("{conversation}/messages"),
                json!({"text": "", "client_message_id": "not-an-id"}),
                StatusCode::BAD_REQUEST,
                "conversation.invalid_message",
            ),
            (
                "POST",
                format!("{conversation}/messages"),
                json!({"text": "look", "client_message_id": uuid::Uuid::new_v4().to_string(),
                       "attachments": [{"filename": "a.png", "mime_type": "image/png", "data_base64": "bm90IGEgcG5n"}]}),
                StatusCode::BAD_REQUEST,
                "conversation.invalid_photo",
            ),
            (
                "POST",
                format!("{conversation}/feedback"),
                json!({"rating": 5}),
                StatusCode::BAD_REQUEST,
                "conversation.invalid_feedback",
            ),
            (
                "POST",
                format!("{conversation}/feedback"),
                json!({"rating": 1}),
                StatusCode::NOT_FOUND,
                "conversation.feedback_unavailable",
            ),
            (
                "POST",
                "/api/v1/conversations".to_string(),
                json!({"pipe_id": "not-mine"}),
                StatusCode::NOT_FOUND,
                "conversation.channel_not_found",
            ),
            (
                "POST",
                "/api/v1/approvals/unknown/decision".to_string(),
                json!({"approved": true}),
                StatusCode::NOT_FOUND,
                "conversation.approval_expired",
            ),
        ] {
            let (got, body) = call(&app, method, &path, Some(&session), Some(body)).await;
            assert_eq!(got, status, "{method} {path}");
            let (got_code, message) = envelope(&body);
            assert_eq!(got_code, code, "{method} {path}");
            assert!(!message.is_empty() && message != code);
        }

        // The same answer in German for someone who reads German.
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let (_, body) = call(&app, "GET", &missing, Some(&session), None).await;
        assert_eq!(
            envelope(&body),
            (
                "conversation.not_found".to_string(),
                "Diese Unterhaltung gibt es nicht mehr.".to_string()
            )
        );
        let main = call(
            &app,
            "GET",
            "/api/v1/conversations/main",
            Some(&session),
            None,
        )
        .await
        .1;
        let main_path = format!(
            "/api/v1/conversations/{}",
            main["conversation"]["id"].as_str().unwrap()
        );
        let (status, body) = call(&app, "DELETE", &main_path, Some(&session), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            envelope(&body),
            (
                "conversation.cannot_be_deleted".to_string(),
                "Dieser Chat ist immer für dich da und kann deshalb nicht gelöscht werden."
                    .to_string()
            )
        );
    }

    /// `count` messages in a conversation, one a second, stored in order.
    async fn fill(app: &TestApp, conversation_id: &str, count: usize) -> Vec<String> {
        let pipe_id: String = sqlx::query_scalar("SELECT pipe_id FROM threads WHERE id = ?")
            .bind(conversation_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for i in 0..count {
            let id = Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, ?, ?, ?)")
                .bind(&id)
                .bind(&pipe_id)
                .bind(conversation_id)
                .bind(if i % 2 == 0 { "user" } else { "assistant" })
                .bind(format!("Message {i}"))
                .bind(format!("2026-12-01T{:02}:{:02}:{:02}.000Z", 10 + i / 3600, i / 60 % 60, i % 60))
                .execute(&app.state.db)
                .await
                .unwrap();
            ids.push(id);
        }
        ids
    }

    fn listed(body: &Value) -> Vec<String> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// A conversation longer than its snapshot carries is read further
    /// back — and forward again — part by part, by its owner only.
    #[tokio::test]
    async fn older_messages_are_read_page_by_page() {
        let app = test_app().await;
        let me = session(&app, &app.user_id).await;
        let (_, main) = call(&app, "GET", "/api/v1/conversations/main", Some(&me), None).await;
        assert_eq!(main["has_older"], false);
        let main_id = main["conversation"]["id"].as_str().unwrap().to_string();
        let conversation = format!("/api/v1/conversations/{main_id}");
        let messages = format!("{conversation}/messages");

        // An empty conversation has an empty newest part.
        let (status, empty) = call(&app, "GET", &messages, Some(&me), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            empty,
            json!({ "messages": [], "has_older": false, "has_newer": false })
        );

        let ids = fill(&app, &main_id, 250).await;

        // The snapshot: the newest 200 as before, and that there is more.
        for path in [
            conversation.clone(),
            "/api/v1/conversations/main".to_string(),
        ] {
            let (status, snapshot) = call(&app, "GET", &path, Some(&me), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                keys(&snapshot),
                [
                    "conversation",
                    "event_cursor",
                    "has_older",
                    "latest_turn_rating",
                    "messages",
                    "pending_approval",
                    "runs"
                ]
            );
            assert_eq!(listed(&snapshot), &ids[50..], "{path}");
            assert_eq!(snapshot["has_older"], true, "{path}");
            for (limit, from) in [
                ("60", 190),
                ("1", 249),
                ("0", 249),
                ("200", 50),
                ("999", 50),
                ("nonsense", 50),
            ] {
                let (status, part) = call(
                    &app,
                    "GET",
                    &format!("{path}?limit={limit}"),
                    Some(&me),
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(listed(&part), &ids[from..], "{path}?limit={limit}");
                assert_eq!(part["has_older"], true);
                assert_eq!(keys(&part), keys(&snapshot));
            }
        }
        // A conversation that fits says there is nothing older.
        let (_, created) = call(
            &app,
            "POST",
            "/api/v1/conversations",
            Some(&me),
            Some(json!({})),
        )
        .await;
        let short_id = created["id"].as_str().unwrap().to_string();
        let short = fill(&app, &short_id, 200).await;
        let (_, fits) = call(
            &app,
            "GET",
            &format!("/api/v1/conversations/{short_id}"),
            Some(&me),
            None,
        )
        .await;
        assert_eq!(listed(&fits), short);
        assert_eq!(fits["has_older"], false);

        // A page: the newest 100 by default, each message exactly as the
        // snapshot has it.
        let (_, snapshot) = call(&app, "GET", &conversation, Some(&me), None).await;
        let (status, newest) = call(&app, "GET", &messages, Some(&me), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(keys(&newest), ["has_newer", "has_older", "messages"]);
        assert_eq!(listed(&newest), &ids[150..]);
        assert_eq!(
            newest["messages"],
            json!(snapshot["messages"].as_array().unwrap()[100..])
        );
        assert_eq!(
            (&newest["has_older"], &newest["has_newer"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(
            keys(&newest["messages"][0]),
            [
                "about_card_id",
                "about_card_title",
                "attachments",
                "card_id",
                "compacted",
                "content",
                "created_at",
                "failed",
                "id",
                "paused",
                "role",
                "spoken",
                "tool_call_id",
                "tool_calls"
            ]
        );

        // Further back from the snapshot's first message, to the start.
        let get = |query: String| {
            let path = format!("{messages}?{query}");
            let me = me.clone();
            let app = &app;
            async move { call(app, "GET", &path, Some(&me), None).await }
        };
        let (_, older) = get(format!("before={}", ids[50])).await;
        assert_eq!(listed(&older), &ids[..50]);
        assert_eq!(
            (&older["has_older"], &older["has_newer"]),
            (&json!(false), &json!(true))
        );
        let (_, older) = get(format!("before={}&limit=20", ids[50])).await;
        assert_eq!(listed(&older), &ids[30..50]);
        assert_eq!(
            (&older["has_older"], &older["has_newer"]),
            (&json!(true), &json!(true))
        );
        let (_, newer) = get(format!("after={}&limit=20", ids[229])).await;
        assert_eq!(listed(&newer), &ids[230..]);
        assert_eq!(
            (&newer["has_older"], &newer["has_newer"]),
            (&json!(true), &json!(false))
        );
        let (_, around) = get(format!("around={}&limit=11", ids[100])).await;
        assert_eq!(listed(&around), &ids[95..106]);
        assert_eq!(
            (&around["has_older"], &around["has_newer"]),
            (&json!(true), &json!(true))
        );

        // The limit is clamped, never refused.
        for (limit, count) in [
            ("0", 1),
            ("-3", 1),
            ("1", 1),
            ("200", 200),
            ("5000", 200),
            ("many", 100),
        ] {
            let (status, part) = get(format!("limit={limit}")).await;
            assert_eq!(status, StatusCode::OK, "limit={limit}");
            assert_eq!(listed(&part), &ids[250 - count..], "limit={limit}");
        }

        // A card's own place in the chat.
        sqlx::query("UPDATE messages SET card_id = 'card-far-back' WHERE id = ?")
            .bind(&ids[20])
            .execute(&app.state.db)
            .await
            .unwrap();
        let (status, card) = get("around_card=card-far-back&limit=5".into()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed(&card), &ids[18..23]);
        assert_eq!(card["messages"][2]["card_id"], "card-far-back");

        // More than one of the four is no question to answer.
        for query in [
            format!("before={0}&after={0}", ids[10]),
            format!("around={}&around_card=card-far-back", ids[10]),
            format!("before={0}&after={0}&around={0}&around_card=x", ids[10]),
        ] {
            let (status, body) = get(query.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
            assert_eq!(keys(&body["error"]), ["code", "message"]);
            assert_eq!(body["error"]["code"], "conversation.page_invalid");
            assert_eq!(
                body["error"]["message"],
                "That part of the conversation could not be shown. Open the conversation again."
            );
        }

        // What names nothing in this conversation — a message of another
        // of the person's conversations included.
        for query in [
            "before=nothing".to_string(),
            "after=nothing".to_string(),
            "around=nothing".to_string(),
            "around_card=nothing".to_string(),
            format!("before={}", short[3]),
            format!("around={}", short[3]),
            "around=card-far-back".to_string(),
        ] {
            let (status, body) = get(query.clone()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{query}");
            assert_eq!(keys(&body["error"]), ["code", "message"]);
            assert_eq!(body["error"]["code"], "conversation.message_not_found");
            assert_eq!(
                body["error"]["message"],
                "That part of the conversation is no longer here."
            );
        }

        // Nobody without a session, and nobody else's conversation — said
        // exactly as the snapshot says it, as is one that does not exist.
        let (status, _) = call(&app, "GET", &messages, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let stranger = crate::devices::registry::tests::seed_user(&app.state.db).await;
        let them = session(&app, &stranger).await;
        let (snapshot_status, snapshot_body) =
            call(&app, "GET", &conversation, Some(&them), None).await;
        for path in [
            messages.clone(),
            format!("{messages}?before={}", ids[50]),
            format!("{messages}?before=a&after=b"),
            format!("/api/v1/conversations/{}/messages", Uuid::new_v4()),
        ] {
            let (status, body) = call(&app, "GET", &path, Some(&them), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["code"], "conversation.not_found", "{path}");
            assert_eq!((status, &body), (snapshot_status, &snapshot_body), "{path}");
        }
    }

    /// No sentence a person reads uses a word of the machinery, and every
    /// code has one in both languages.
    #[test]
    fn every_code_has_plain_words_in_both_languages() {
        const CODES: &[&str] = &[
            "conversation.not_found",
            "conversation.about_card_not_found",
            "conversation.page_invalid",
            "conversation.message_not_found",
            "conversation.invalid_cursor",
            "conversation.invalid_title",
            "conversation.no_changes",
            "conversation.cannot_be_saved",
            "conversation.cannot_be_deleted",
            "conversation.run_in_progress",
            "conversation.connection_gone",
            "conversation.invalid_message",
            "conversation.too_many_photos",
            "conversation.photo_too_large",
            "conversation.invalid_photo",
            "conversation.photo_command",
            "conversation.invalid_feedback",
            "conversation.feedback_unavailable",
            "conversation.approval_expired",
            "conversation.approval_draft_not_editable",
            "conversation.approval_draft_empty",
            "conversation.approval_draft_too_long",
            "conversation.channel_not_found",
            "conversation.unavailable",
        ];
        let fallback = error_message("en", "conversation.unavailable");
        for code in CODES {
            let (en, de) = (error_message("en", code), error_message("de", code));
            assert_ne!(en, de, "{code}");
            if *code != "conversation.unavailable" {
                assert_ne!(en, fallback, "{code} has no words of its own");
            }
            for text in [en, de] {
                let lower = text.to_lowercase();
                for word in [
                    "agent",
                    "trigger",
                    "schedule",
                    "source",
                    "connector",
                    "plugin",
                    "signal",
                    "provider",
                    "watcher",
                    "listener",
                ] {
                    assert!(!lower.contains(word), "{code}: {text}");
                }
            }
        }
    }
}
