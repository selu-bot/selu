//! The notes Selu keeps for a person: list, search, add, change, delete.
//!
//! Notes belong to the signed-in user. Which skill saved a note is not part
//! of these shapes.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::agents::memory;
use crate::api::auth::{ApiPrincipal, internal_error, json_error};
use crate::services::timestamps;
use crate::state::AppState;

const DEFAULT_LIMIT: i64 = 200;
const MAX_LIMIT: i64 = 500;
const MAX_MEMORY_CHARS: usize = 4000;
const MAX_TAGS_CHARS: usize = 400;
/// Notes a person writes themselves carry this origin, as they always have.
const MANUAL: &str = "manual";

pub fn router() -> Router<AppState> {
    routes::<AppState>()
}

fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    SqlitePool: axum::extract::FromRef<S>,
{
    Router::new()
        .route("/api/v1/memories", get(list).post(create))
        .route("/api/v1/memories/{memory_id}", put(update).delete(remove))
}

#[derive(Deserialize)]
struct ListQuery {
    /// Free-text search; absent or blank lists the newest notes.
    search: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct MemoryResponse {
    id: String,
    memory: String,
    tags: String,
    /// `manual` when the person wrote it, `agent` when Selu did.
    source: String,
    /// Always empty; kept so existing clients keep decoding.
    category: String,
    updated_at: String,
}

#[derive(Deserialize)]
struct MemoryRequest {
    memory: String,
    #[serde(default)]
    tags: Option<String>,
}

#[derive(Serialize)]
struct CreatedResponse {
    id: String,
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn not_found() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "memory.not_found",
        "This note no longer exists.",
    )
}

fn response(
    id: String,
    memory: String,
    tags: String,
    source: String,
    updated_at: &str,
) -> anyhow::Result<MemoryResponse> {
    Ok(MemoryResponse {
        id,
        memory,
        tags,
        source,
        category: String::new(),
        updated_at: timestamps::canonical_utc(updated_at)?,
    })
}

/// The trimmed note and its tags, or the plain-language reason to refuse.
fn validated(request: MemoryRequest) -> Result<(String, String), Response> {
    let text = request.memory.trim().to_string();
    if text.is_empty() {
        return Err(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "memory.text_missing",
            "Write down what Selu should remember.",
        ));
    }
    let tags = request.tags.unwrap_or_default().trim().to_string();
    if text.chars().count() > MAX_MEMORY_CHARS || tags.chars().count() > MAX_TAGS_CHARS {
        return Err(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "memory.too_long",
            "This note is too long. Shorten it and try again.",
        ));
    }
    Ok((text, tags))
}

async fn list(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Query(query): Query<ListQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let search = query.search.as_deref().map(str::trim).unwrap_or_default();
    let items = if search.is_empty() {
        memory::list_memories(&db, &principal.user_id, limit)
            .await
            .and_then(|entries| {
                entries
                    .into_iter()
                    .map(|entry| {
                        response(
                            entry.id,
                            entry.memory,
                            entry.tags,
                            entry.source,
                            &entry.updated_at,
                        )
                    })
                    .collect::<anyhow::Result<Vec<_>>>()
            })
    } else {
        memory::search_memories(&db, &principal.user_id, search, limit)
            .await
            .and_then(|hits| {
                hits.into_iter()
                    .map(|hit| response(hit.id, hit.memory, hit.tags, hit.source, &hit.updated_at))
                    .collect::<anyhow::Result<Vec<_>>>()
            })
    };
    match items {
        Ok(items) => Json(items).into_response(),
        Err(error) => failed("Could not list memories", error),
    }
}

async fn create(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Json(request): Json<MemoryRequest>,
) -> Response {
    let (text, tags) = match validated(request) {
        Ok(input) => input,
        Err(response) => return response,
    };
    match memory::add_memory(&db, MANUAL, &principal.user_id, &text, &tags, MANUAL).await {
        Ok(id) => (StatusCode::CREATED, Json(CreatedResponse { id })).into_response(),
        Err(error) => failed("Could not add a memory", error),
    }
}

async fn update(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Path(memory_id): Path<String>,
    Json(request): Json<MemoryRequest>,
) -> Response {
    let (text, tags) = match validated(request) {
        Ok(input) => input,
        Err(response) => return response,
    };
    match memory::update_memory(&db, &principal.user_id, &memory_id, &text, &tags).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => failed("Could not update a memory", error),
    }
}

async fn remove(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Path(memory_id): Path<String>,
) -> Response {
    match memory::delete_memory(&db, &principal.user_id, &memory_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => failed("Could not delete a memory", error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{
        self, NewDevice,
        tests::{seed_user, test_credentials, test_db},
    };
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn device_token(db: &SqlitePool, user: &str) -> String {
        let phone = NewDevice {
            name: "Test phone".into(),
            platform: "ios".into(),
            model: None,
            os_version: None,
            app_version: None,
        };
        registry::register(db, &test_credentials(db), user, phone)
            .await
            .unwrap()
            .device_token
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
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

    #[tokio::test]
    async fn memories_are_created_listed_searched_changed_and_deleted_per_user() {
        let db = test_db().await;
        let owner = seed_user(&db).await;
        let stranger = seed_user(&db).await;
        let owner_token = device_token(&db, &owner).await;
        let stranger_token = device_token(&db, &stranger).await;
        let app = routes::<SqlitePool>().with_state(db.clone());

        let (status, created) = call(
            &app,
            "POST",
            "/api/v1/memories",
            &owner_token,
            Some(json!({"memory": "  The garage code is 4711  ", "tags": "home"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        let uri = format!("/api/v1/memories/{id}");

        let (status, listed) = call(&app, "GET", "/api/v1/memories", &owner_token, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["id"], id);
        assert_eq!(listed[0]["memory"], "The garage code is 4711");
        assert_eq!(listed[0]["tags"], "home");
        assert_eq!(listed[0]["source"], "manual");
        assert_eq!(listed[0]["category"], "");
        assert!(listed[0]["updated_at"].as_str().unwrap().ends_with('Z'));
        // Which skill saved a note is not part of the shape.
        assert!(listed[0].get("agent_id").is_none());
        assert!(listed[0].get("agent_name").is_none());

        let (_, found) = call(
            &app,
            "GET",
            "/api/v1/memories?search=garage",
            &owner_token,
            None,
        )
        .await;
        assert_eq!(found.as_array().unwrap().len(), 1);
        let (_, missed) = call(
            &app,
            "GET",
            "/api/v1/memories?search=bicycle",
            &owner_token,
            None,
        )
        .await;
        assert!(missed.as_array().unwrap().is_empty());

        // Another person sees nothing and can change nothing.
        let (_, theirs) = call(&app, "GET", "/api/v1/memories", &stranger_token, None).await;
        assert!(theirs.as_array().unwrap().is_empty());
        let (_, searched) = call(
            &app,
            "GET",
            "/api/v1/memories?search=garage",
            &stranger_token,
            None,
        )
        .await;
        assert!(searched.as_array().unwrap().is_empty());
        let (status, body) = call(
            &app,
            "PUT",
            &uri,
            &stranger_token,
            Some(json!({"memory": "mine now"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "memory.not_found");
        let (status, _) = call(&app, "DELETE", &uri, &stranger_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = call(
            &app,
            "PUT",
            &uri,
            &owner_token,
            Some(json!({"memory": "The garage code is 0815", "tags": ""})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, listed) = call(&app, "GET", "/api/v1/memories", &owner_token, None).await;
        assert_eq!(listed[0]["memory"], "The garage code is 0815");
        assert_eq!(listed[0]["tags"], "");

        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/memories",
            &owner_token,
            Some(json!({"memory": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "memory.text_missing");

        let (status, _) = call(&app, "DELETE", &uri, &owner_token, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(&app, "DELETE", &uri, &owner_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn memories_need_a_signed_in_caller() {
        let db = test_db().await;
        let app = routes::<SqlitePool>().with_state(db);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/memories")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
