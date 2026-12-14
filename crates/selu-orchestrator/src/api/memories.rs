//! The notes Selu keeps for a person: list, search, add, change, delete —
//! and, for what Selu noticed on its own, "that's right" and forgetting
//! everything noticed in one place.
//!
//! Notes belong to the signed-in user. `source` tells the two kinds apart:
//! `manual` and `agent` are what the person told Selu, `observed` is what
//! Selu noticed, shown with where and when it was seen (`origin_line`).
//! Which skill saved a note is not part of these shapes.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::agents::memory::{self, AgentMemory};
use crate::agents::noticed;
use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::services::timestamps;
use crate::state::AppState;

const DEFAULT_LIMIT: i64 = 200;
const MAX_LIMIT: i64 = 500;
const MAX_MEMORY_CHARS: usize = 4000;
const MAX_TAGS_CHARS: usize = 400;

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
        .route("/api/v1/memories/noticed", delete(forget_noticed))
        .route("/api/v1/memories/{memory_id}", put(update).delete(remove))
        .route("/api/v1/memories/{memory_id}/confirm", post(confirm))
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
    /// `manual` when the person wrote it, `agent` when they told Selu,
    /// `observed` when Selu noticed it on its own.
    source: String,
    /// Where and when Selu saw it, in the person's language. Present for
    /// what Selu noticed, also after the person confirmed it.
    origin_line: Option<String>,
    seen_at: Option<String>,
    /// When a noticed note is forgotten unless it is used again.
    expires_at: Option<String>,
    /// When the person said a noticed note is right.
    confirmed_at: Option<String>,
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

#[derive(Deserialize)]
struct ForgetQuery {
    /// The watched thing whose noticed notes are to be forgotten.
    source_id: Option<String>,
}

#[derive(Serialize)]
struct ForgottenResponse {
    removed: u64,
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn not_found(language: &str) -> Response {
    json_error_in(
        language,
        StatusCode::NOT_FOUND,
        "memory.not_found",
        "This note no longer exists.",
        "Diese Notiz gibt es nicht mehr.",
    )
}

fn response(
    note: AgentMemory,
    language: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> anyhow::Result<MemoryResponse> {
    let origin = noticed::read_origin(note.origin_json.as_deref());
    let canonical = |value: Option<&str>| value.map(timestamps::canonical_utc).transpose();
    Ok(MemoryResponse {
        origin_line: origin
            .as_ref()
            .map(|origin| noticed::origin_line(origin, language, tz, now)),
        seen_at: canonical(origin.as_ref().map(|origin| origin.seen_at.as_str()))?,
        expires_at: canonical(note.expires_at.as_deref())?,
        confirmed_at: canonical(note.confirmed_at.as_deref())?,
        updated_at: timestamps::canonical_utc(&note.updated_at)?,
        id: note.id,
        memory: note.memory,
        tags: note.tags,
        source: note.source,
    })
}

/// The trimmed note and its tags, or the plain-language reason to refuse.
fn validated(request: MemoryRequest, language: &str) -> Result<(String, String), Response> {
    let text = request.memory.trim().to_string();
    if text.is_empty() {
        return Err(json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "memory.text_missing",
            "Write down what Selu should remember.",
            "Schreib auf, was sich Selu merken soll.",
        ));
    }
    let tags = request.tags.unwrap_or_default().trim().to_string();
    if text.chars().count() > MAX_MEMORY_CHARS || tags.chars().count() > MAX_TAGS_CHARS {
        return Err(json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "memory.too_long",
            "This note is too long. Shorten it and try again.",
            "Diese Notiz ist zu lang. Kürze sie und versuch es noch einmal.",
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
    let now = Utc::now();
    let notes = if search.is_empty() {
        memory::list_memories(&db, &principal.user_id, limit, now).await
    } else {
        memory::search_memories(&db, &principal.user_id, search, limit, now).await
    };
    let language = crate::i18n::user_language(&db, &principal.user_id).await;
    let tz = crate::proactive::user_time_zone(&db, &principal.user_id).await;
    let items = notes.and_then(|notes| {
        notes
            .into_iter()
            .map(|note| response(note, &language, tz, now))
            .collect::<anyhow::Result<Vec<_>>>()
    });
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
    let (text, tags) = match validated(request, &principal.language) {
        Ok(input) => input,
        Err(response) => return response,
    };
    // Notes a person writes themselves carry this origin, as they always have.
    let manual = memory::SOURCE_MANUAL;
    match memory::add_memory(&db, manual, &principal.user_id, &text, &tags, manual).await {
        Ok(id) => (StatusCode::CREATED, Json(CreatedResponse { id })).into_response(),
        Err(error) => failed("Could not add a memory", error),
    }
}

/// `PUT /api/v1/memories/{id}`. A noticed note the person rewrites becomes
/// their own (`source = manual`) and is no longer forgotten after a while.
async fn update(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Path(memory_id): Path<String>,
    Json(request): Json<MemoryRequest>,
) -> Response {
    let (text, tags) = match validated(request, &principal.language) {
        Ok(input) => input,
        Err(response) => return response,
    };
    let user_id = &principal.user_id;
    match memory::update_memory(&db, user_id, &memory_id, &text, &tags, Utc::now()).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(&principal.language),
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
        Ok(false) => not_found(&principal.language),
        Err(error) => failed("Could not delete a memory", error),
    }
}

/// `POST /api/v1/memories/{id}/confirm` — "That's right": what Selu noticed
/// becomes something the person told it (`source = agent`, `confirmed_at`)
/// and stays. Confirming a note that is already told changes nothing.
async fn confirm(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Path(memory_id): Path<String>,
) -> Response {
    match memory::confirm_noticed(&db, &principal.user_id, &memory_id, Utc::now()).await {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => not_found(&principal.language),
        Err(error) => failed("Could not confirm a memory", error),
    }
}

/// `DELETE /api/v1/memories/noticed?source_id=…` — forget what was noticed
/// in one of the things Selu watches, for when the person disconnects it.
/// Call it before the thing itself is removed. Notes the person confirmed
/// stay.
async fn forget_noticed(
    principal: ApiPrincipal,
    State(db): State<SqlitePool>,
    Query(query): Query<ForgetQuery>,
) -> Response {
    let Some(source_id) = query
        .source_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "memory.source_missing",
            "Say which of the things Selu watches this is about.",
            "Sag, um welches der Dinge es geht, auf die Selu achtet.",
        );
    };
    match memory::forget_noticed_from(&db, &principal.user_id, source_id).await {
        Ok(removed) => Json(ForgottenResponse { removed }).into_response(),
        Err(error) => failed("Could not forget what was noticed", error),
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// `GET /api/v1/memories` as this user's app gets it.
    pub(crate) async fn listed(db: &SqlitePool, user: &str) -> Value {
        let token = device_token(db, user).await;
        let app = routes::<SqlitePool>().with_state(db.clone());
        let (status, listed) = call(&app, "GET", "/api/v1/memories", &token, None).await;
        assert_eq!(status, StatusCode::OK);
        listed
    }

    /// A note Selu noticed in a watched thing of this user, 40 days ago.
    async fn noticed_note(
        db: &SqlitePool,
        user: &str,
        text: &str,
        source_id: Option<&str>,
    ) -> String {
        let origin = json!({
            "provider_id": "skill:tide-table", "source_id": source_id,
            "label_en": "Flood warning", "label_de": "Sturmflutwarnung",
            "seen_at": "2026-12-12T09:30:00.000Z",
        });
        let note = memory::NewNoticed {
            agent_id: "default",
            user_id: user,
            text,
            origin_json: &origin.to_string(),
            people_json: "[]",
            keep_days: 90,
        };
        memory::add_noticed(db, &note, Utc::now() - chrono::Duration::days(40))
            .await
            .unwrap()
            .0
    }

    #[tokio::test]
    async fn what_selu_noticed_is_listed_with_its_origin_and_can_be_confirmed_or_removed() {
        let db = test_db().await;
        let owner = seed_user(&db).await;
        let stranger = seed_user(&db).await;
        sqlx::query("UPDATE users SET language = 'de', timezone = 'Europe/Berlin' WHERE id = ?")
            .bind(&owner)
            .execute(&db)
            .await
            .unwrap();
        let token = device_token(&db, &owner).await;
        let stranger_token = device_token(&db, &stranger).await;
        let app = routes::<SqlitePool>().with_state(db.clone());
        let right = noticed_note(&db, &owner, "Sturmflut am Freitag", None).await;
        let wrong = noticed_note(&db, &owner, "Der Deich ist gesperrt", None).await;
        let edited = noticed_note(&db, &owner, "Pegel 2,40 m", None).await;

        let (_, listed) = call(&app, "GET", "/api/v1/memories", &token, None).await;
        assert_eq!(listed.as_array().unwrap().len(), 3);
        for note in listed.as_array().unwrap() {
            assert_eq!(note["source"], "observed");
            let line = note["origin_line"].as_str().unwrap();
            assert!(
                line.starts_with("Sturmflutwarnung · gesehen am 12. Dez."),
                "{line}"
            );
            assert_eq!(note["seen_at"], "2026-12-12T09:30:00.000Z");
            assert!(note["expires_at"].as_str().unwrap().ends_with('Z'));
            assert!(note["confirmed_at"].is_null());
        }
        // Search finds noticed notes too, with the same shape.
        let (_, found) = call(&app, "GET", "/api/v1/memories?search=Deich", &token, None).await;
        assert_eq!(found[0]["source"], "observed");
        assert!(found[0]["origin_line"].is_string());

        // Somebody else can neither confirm nor see them.
        let confirm = |id: &str| format!("/api/v1/memories/{id}/confirm");
        let (status, body) = call(&app, "POST", &confirm(&right), &stranger_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "memory.not_found");

        // "That's right": it becomes something the person told Selu and stays.
        let (status, _) = call(&app, "POST", &confirm(&right), &token, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // Saying so twice changes nothing.
        let (status, _) = call(&app, "POST", &confirm(&right), &token, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // Rewriting a noticed note makes it the person's own.
        let (status, _) = call(
            &app,
            "PUT",
            &format!("/api/v1/memories/{edited}"),
            &token,
            Some(json!({ "memory": "Pegel 2,10 m" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // Removing works as for any note.
        let (status, _) = call(
            &app,
            "DELETE",
            &format!("/api/v1/memories/{wrong}"),
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (_, listed) = call(&app, "GET", "/api/v1/memories", &token, None).await;
        let by_id = |id: &str| {
            listed
                .as_array()
                .unwrap()
                .iter()
                .find(|note| note["id"] == id)
                .cloned()
        };
        assert!(by_id(&wrong).is_none());
        let right = by_id(&right).unwrap();
        assert_eq!(right["source"], "agent");
        assert!(right["confirmed_at"].as_str().unwrap().ends_with('Z'));
        assert!(right["expires_at"].is_null());
        // Where it was first seen is still told.
        assert!(right["origin_line"].is_string());
        let edited = by_id(&edited).unwrap();
        assert_eq!(edited["source"], "manual");
        assert_eq!(edited["memory"], "Pegel 2,10 m");
        assert!(edited["expires_at"].is_null());
        assert!(edited["confirmed_at"].is_string());

        // A note the person wrote has no origin.
        call(
            &app,
            "POST",
            "/api/v1/memories",
            &token,
            Some(json!({"memory": "Deichtor Code 4711"})),
        )
        .await;
        let (_, found) = call(&app, "GET", "/api/v1/memories?search=4711", &token, None).await;
        assert_eq!(found[0]["source"], "manual");
        assert!(found[0]["origin_line"].is_null() && found[0]["seen_at"].is_null());
        assert!(found[0]["expires_at"].is_null() && found[0]["confirmed_at"].is_null());
    }

    #[tokio::test]
    async fn what_was_noticed_in_one_place_can_be_forgotten_when_it_is_disconnected() {
        let db = test_db().await;
        let owner = seed_user(&db).await;
        let stranger = seed_user(&db).await;
        let token = device_token(&db, &owner).await;
        let stranger_token = device_token(&db, &stranger).await;
        let app = routes::<SqlitePool>().with_state(db.clone());
        sqlx::query(
            "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash)
             VALUES ('skill:tide-table', 'skill', 1, '{}', 'h')",
        )
        .execute(&db)
        .await
        .unwrap();
        for id in ["north", "south"] {
            sqlx::query(
                "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name)
                 VALUES (?, ?, 'skill:tide-table', ?, 'watch', ?)",
            )
            .bind(id)
            .bind(&owner)
            .bind(id)
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
        }
        let north = noticed_note(&db, &owner, "North: surge on Friday", Some("north")).await;
        let confirmed = noticed_note(&db, &owner, "North: gate closed", Some("north")).await;
        let south = noticed_note(&db, &owner, "South: calm", Some("south")).await;
        let in_chat = noticed_note(&db, &owner, "Read in a chat", None).await;
        memory::confirm_noticed(&db, &owner, &confirmed, Utc::now())
            .await
            .unwrap();
        let ids = |listed: &Value| -> Vec<String> {
            let mut ids: Vec<String> = listed
                .as_array()
                .unwrap()
                .iter()
                .map(|note| note["id"].as_str().unwrap().to_string())
                .collect();
            ids.sort();
            ids
        };
        let sorted = |mut ids: Vec<String>| {
            ids.sort();
            ids
        };

        // Somebody else's request forgets nothing.
        let forget = |source: &str| format!("/api/v1/memories/noticed?source_id={source}");
        let (status, body) = call(&app, "DELETE", &forget("north"), &stranger_token, None).await;
        assert_eq!((status, &body["removed"]), (StatusCode::OK, &json!(0)));

        // Only what was noticed there goes; what the person confirmed stays,
        // and so does what was read in a chat while another connection to
        // the same provider remains.
        let (status, body) = call(&app, "DELETE", &forget("north"), &token, None).await;
        assert_eq!((status, &body["removed"]), (StatusCode::OK, &json!(1)));
        let (_, listed) = call(&app, "GET", "/api/v1/memories", &token, None).await;
        assert_eq!(
            ids(&listed),
            sorted(vec![confirmed.clone(), south.clone(), in_chat.clone()])
        );
        assert!(!ids(&listed).contains(&north));

        // The last connection to the provider takes the chat notes with it.
        sqlx::query("DELETE FROM sources WHERE id = 'north'")
            .execute(&db)
            .await
            .unwrap();
        let (_, body) = call(&app, "DELETE", &forget("south"), &token, None).await;
        assert_eq!(body["removed"], 2);
        let (_, listed) = call(&app, "GET", "/api/v1/memories", &token, None).await;
        assert_eq!(ids(&listed), vec![confirmed]);

        // The address needs to say which place.
        for address in [
            "/api/v1/memories/noticed",
            "/api/v1/memories/noticed?source_id=",
        ] {
            let (status, body) = call(&app, "DELETE", address, &token, None).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["error"]["code"], "memory.source_missing");
        }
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
        assert!(listed[0].get("category").is_none());
        // A note the person wrote was not noticed anywhere.
        assert!(listed[0]["origin_line"].is_null());
        assert!(listed[0]["updated_at"].as_str().unwrap().ends_with('Z'));
        // What could not be done is said in the person's language.
        let gone = "/api/v1/memories/no-such-note";
        let (status, body) = call(&app, "DELETE", gone, &owner_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["message"], "This note no longer exists.");
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&owner)
            .execute(&db)
            .await
            .unwrap();
        let (status, body) = call(&app, "DELETE", gone, &owner_token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "memory.not_found");
        assert_eq!(body["error"]["message"], "Diese Notiz gibt es nicht mehr.");
        sqlx::query("UPDATE users SET language = 'en' WHERE id = ?")
            .bind(&owner)
            .execute(&db)
            .await
            .unwrap();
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
