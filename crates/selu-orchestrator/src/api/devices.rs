//! Device endpoints: register, update, list, revoke and the one sync call.
//!
//! A phone becomes a device either by redeeming the pairing code shown on
//! the web (`setup_token`, no other credential) or while signed in. From
//! then on it signs in with its device token (`Authorization: Bearer …`);
//! the web session cookie keeps working on every endpoint here.

use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{patch, post},
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::api::auth::{self, ApiPrincipal, Caller, internal_error, json_error};
use crate::devices::{
    commands::{self, DeviceCommand},
    registry::{self, Device, DeviceInputError, DeviceUpdate, NewDevice},
    sync::{self, SyncRequest},
};
use crate::permissions::CredentialStore;
use crate::services::home;
use crate::state::AppState;

#[derive(Clone)]
struct DevicesApiState {
    db: SqlitePool,
    credentials: CredentialStore,
    commands: commands::CommandHub,
}

impl FromRef<AppState> for DevicesApiState {
    fn from_ref(state: &AppState) -> Self {
        Self {
            db: state.db.clone(),
            credentials: state.credentials.clone(),
            commands: state.commands.clone(),
        }
    }
}

impl FromRef<DevicesApiState> for SqlitePool {
    fn from_ref(state: &DevicesApiState) -> Self {
        state.db.clone()
    }
}

pub fn router() -> Router<AppState> {
    routes::<AppState>()
}

fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    DevicesApiState: FromRef<S>,
    SqlitePool: FromRef<S>,
{
    Router::new()
        .route("/api/v1/devices", post(register).get(list))
        .route("/api/v1/devices/{id}", patch(update).delete(revoke))
        .route("/api/v1/devices/{id}/sync", post(sync_device))
}

/// Body of `POST /api/v1/devices`.
#[derive(Deserialize)]
struct RegisterRequest {
    name: String,
    platform: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    os_version: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
    /// The one-time pairing code from the web. With it no other credential
    /// is needed (or looked at).
    #[serde(default, alias = "pairing_token")]
    setup_token: Option<String>,
}

#[derive(Serialize)]
struct RegisterResponse {
    device_id: String,
    device_token: String,
    payload_key: String,
    instance_id: String,
}

#[derive(Serialize)]
struct DeviceListResponse {
    devices: Vec<Device>,
    /// The device that asked, when it signed in with its device token.
    current_device_id: Option<String>,
}

fn input_error(error: DeviceInputError) -> Response {
    match error {
        DeviceInputError::NameMissing => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "device.name_missing",
            "Give this device a name.",
        ),
        DeviceInputError::PlatformUnsupported => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "device.platform_unsupported",
            "This kind of device cannot be connected yet.",
        ),
        DeviceInputError::PushEnvUnsupported => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "device.push_env_unsupported",
            "This notification setting is not supported.",
        ),
    }
}

fn not_found() -> Response {
    json_error(
        StatusCode::NOT_FOUND,
        "device.not_found",
        "This device is not connected any more.",
    )
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn pairing_failed() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "device.pairing_failed",
        "This code can no longer be used. Show a new one in Selu and scan it again.",
    )
}

async fn register(
    State(state): State<DevicesApiState>,
    headers: HeaderMap,
    Json(request): Json<RegisterRequest>,
) -> Response {
    let input = NewDevice {
        name: request.name,
        platform: request.platform,
        model: request.model,
        os_version: request.os_version,
        app_version: request.app_version,
    };
    // Checked first, so a mistyped request does not use up a pairing code.
    if let Err(error) = registry::validate_new(&input) {
        return input_error(error);
    }
    let setup_token = request
        .setup_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let user_id = match setup_token {
        Some(token) => match registry::redeem_pairing_token(&state.db, token).await {
            Ok(Some(user_id)) => user_id,
            Ok(None) => return pairing_failed(),
            Err(error) => return failed("Could not redeem a pairing code", error),
        },
        None => match auth::authenticate(&headers, &state.db).await {
            Ok(caller) => caller.into_user().user_id,
            Err(response) => return response,
        },
    };
    let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
        Ok(id) => id,
        Err(error) => return failed("Could not load the instance id", error),
    };
    match registry::register(&state.db, &state.credentials, &user_id, input).await {
        Ok(device) => (
            StatusCode::CREATED,
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(RegisterResponse {
                device_id: device.device_id,
                device_token: device.device_token,
                payload_key: device.payload_key,
                instance_id,
            }),
        )
            .into_response(),
        Err(error) => failed("Could not register a device", error),
    }
}

async fn list(State(state): State<DevicesApiState>, headers: HeaderMap) -> Response {
    let caller = match auth::authenticate(&headers, &state.db).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let current_device_id = match &caller {
        Caller::Device(device) => Some(device.device_id.clone()),
        Caller::Session(_) => None,
    };
    let user = caller.into_user();
    let listed = async {
        let mut devices = registry::list(&state.db, &user.user_id).await?;
        registry::label_shares(&state.db, &user.language, &mut devices).await?;
        anyhow::Ok(devices)
    };
    match listed.await {
        Ok(devices) => Json(DeviceListResponse {
            devices,
            current_device_id,
        })
        .into_response(),
        Err(error) => failed("Could not list devices", error),
    }
}

async fn update(
    principal: ApiPrincipal,
    State(state): State<DevicesApiState>,
    Path(device_id): Path<String>,
    Json(input): Json<DeviceUpdate>,
) -> Response {
    if let Err(error) = registry::validate_update(&input) {
        return input_error(error);
    }
    match registry::update(&state.db, &principal.user_id, &device_id, input).await {
        Ok(Some(device)) => {
            let mut devices = [device];
            if let Err(error) =
                registry::label_shares(&state.db, &principal.language, &mut devices).await
            {
                return failed("Could not name what a device shares", error);
            }
            let [device] = devices;
            Json(device).into_response()
        }
        Ok(None) => not_found(),
        Err(error) => failed("Could not update a device", error),
    }
}

async fn revoke(
    principal: ApiPrincipal,
    State(state): State<DevicesApiState>,
    Path(device_id): Path<String>,
) -> Response {
    match registry::revoke(&state.db, &principal.user_id, &device_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(error) => failed("Could not revoke a device", error),
    }
}

async fn sync_device(
    principal: ApiPrincipal,
    State(state): State<DevicesApiState>,
    Path(device_id): Path<String>,
    Json(mut request): Json<SyncRequest>,
) -> Response {
    match registry::get(&state.db, &principal.user_id, &device_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(error) => return failed("Could not load a device", error),
    }
    // What the device did with its commands is taken first, and whatever
    // else the upload holds: a result is never lost to a stale sequence.
    let now = chrono::Utc::now();
    let results = std::mem::take(&mut request.results);
    if let Err(error) = commands::results_arrived(
        &state.db,
        &state.commands,
        &principal.user_id,
        &device_id,
        &results,
        now,
    )
    .await
    {
        return failed("Could not take a device's results", error);
    }
    match sync::handle(&state.db, &principal.user_id, &device_id, request).await {
        Ok(mut response) => {
            // What still waits for this device goes back with the answer.
            match commands::take_for_device(&state.db, &principal.user_id, &device_id, now).await {
                Ok(waiting) => {
                    response.commands = waiting.iter().map(DeviceCommand::wire).collect();
                }
                Err(error) => tracing::error!("Could not read a device's commands: {error:#}"),
            }
            // What the widgets show, as it is after this upload. The upload
            // was taken either way, so a problem here does not fail it.
            match home::compact(&state.db, &principal.user_id, chrono::Utc::now()).await {
                Ok(home) => response.home = Some(home),
                Err(error) => tracing::error!("Could not read home for a sync: {error:#}"),
            }
            Json(response).into_response()
        }
        Err(error) => failed("Device sync failed", error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests::{seed_user, test_credentials, test_db};
    use crate::services::auth::SESSION_COOKIE;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    /// How a test request proves who it is.
    enum As<'a> {
        Nobody,
        Cookie(&'a str),
        Token(&'a str),
    }

    async fn test_app() -> (Router, SqlitePool) {
        let db = test_db().await;
        let state = DevicesApiState {
            db: db.clone(),
            credentials: test_credentials(&db),
            commands: Default::default(),
        };
        (routes::<DevicesApiState>().with_state(state), db)
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        builder = match who {
            As::Nobody => builder,
            As::Cookie(session) => builder.header("cookie", format!("{SESSION_COOKIE}={session}")),
            As::Token(token) => builder.header("authorization", format!("Bearer {token}")),
        };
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

    fn phone() -> Value {
        json!({"name": "Test phone", "platform": "ios", "model": "iPhone", "os_version": "26.0", "app_version": "1.0"})
    }

    async fn session(db: &SqlitePool, user: &str) -> String {
        crate::services::auth::create_session(db, user)
            .await
            .unwrap()
    }

    /// Register a phone with a web session; returns `(device_id, device_token)`.
    async fn register_phone(app: &Router, session: &str) -> (String, String) {
        let (status, body) = call(
            app,
            "POST",
            "/api/v1/devices",
            As::Cookie(session),
            Some(phone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        (
            body["device_id"].as_str().unwrap().to_string(),
            body["device_token"].as_str().unwrap().to_string(),
        )
    }

    async fn pairing_code(db: &SqlitePool, user: &str) -> String {
        crate::services::accounts::create_pairing_token(db, user)
            .await
            .unwrap()
            .token
    }

    #[tokio::test]
    async fn a_sync_hands_out_commands_and_takes_their_results_even_with_a_stale_sequence() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let cookie = session(&db, &user).await;
        let (id, token) = register_phone(&app, &cookie).await;
        let uri = format!("/api/v1/devices/{id}/sync");
        let sync = |seq: i64, results: Value| json!({ "seq": seq, "capabilities": { "notes": "full" }, "context": {}, "results": results });

        // Something the user had done earlier, and the wish to take it back.
        let undo =
            json!({ "command": { "action": "notes.delete", "args": { "identifier": "n1" } } });
        let entry_id = crate::activity::write(
            &db,
            &user,
            &crate::activity::NewEntry {
                kind: "did",
                summary: "Wrote down: Milk",
                undo: Some(&undo),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let args = json!({ "identifier": "n1" });
        let mut new = commands::NewCommand::new(&user, "notes.delete", &args, "Take back: Milk");
        new.undo_of = Some(&entry_id);
        let command = commands::enqueue(&db, &new, chrono::Utc::now())
            .await
            .unwrap();

        // The first sync reports what the phone offers; the next one is
        // handed the command.
        call(
            &app,
            "POST",
            &uri,
            As::Token(&token),
            Some(sync(1, json!([]))),
        )
        .await;
        let (status, handed) = call(
            &app,
            "POST",
            &uri,
            As::Token(&token),
            Some(sync(2, json!([]))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            handed["commands"],
            json!([{
                "id": command.id, "action": "notes.delete", "args": { "identifier": "n1" },
                "expires_at": command.expires_at, "needs_unlock": false
            }])
        );

        // The phone reports back in the same session: the sequence is not
        // new, the result is taken all the same — twice, as one.
        let done = json!([{ "command_id": command.id, "state": "done", "result": {} }]);
        for _ in 0..2 {
            let (status, answer) = call(
                &app,
                "POST",
                &uri,
                As::Token(&token),
                Some(sync(2, done.clone())),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(answer["ack_seq"], 2);
            assert_eq!(answer["commands"], json!([]));
        }
        let stored = commands::get(&db, &user, &command.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state, commands::DONE);
        let entry = crate::activity::get(&db, &user, &entry_id)
            .await
            .unwrap()
            .unwrap();
        assert!(entry.undone_at.is_some(), "what was taken back says so");
        assert!(!entry.can_undo);
    }

    #[tokio::test]
    async fn the_web_session_cookie_still_works_on_every_device_endpoint() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let cookie = session(&db, &user).await;

        let (status, registered) = call(
            &app,
            "POST",
            "/api/v1/devices",
            As::Cookie(&cookie),
            Some(phone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = registered["device_id"].as_str().unwrap().to_string();
        assert!(registered["device_token"].as_str().unwrap().len() >= 40);
        assert!(!registered["payload_key"].as_str().unwrap().is_empty());
        assert!(!registered["instance_id"].as_str().unwrap().is_empty());
        let uri = format!("/api/v1/devices/{id}");

        let (status, listed) =
            call(&app, "GET", "/api/v1/devices", As::Cookie(&cookie), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["devices"][0]["id"], id);
        assert_eq!(listed["current_device_id"], Value::Null);

        let (status, updated) = call(
            &app,
            "PATCH",
            &uri,
            As::Cookie(&cookie),
            Some(json!({"push_token": "apns-token", "push_env": "sandbox"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["has_push_token"], true);

        let (status, _) = call(
            &app,
            "POST",
            &format!("{uri}/sync"),
            As::Cookie(&cookie),
            Some(json!({"seq": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call(&app, "DELETE", &uri, As::Cookie(&cookie), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, body) = call(&app, "GET", "/api/v1/devices", As::Nobody, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], "unauthorized");
        let (status, _) = call(&app, "POST", "/api/v1/devices", As::Nobody, Some(phone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_device_token_reaches_the_users_own_devices_and_nobody_elses() {
        let (app, db) = test_app().await;
        let owner = seed_user(&db).await;
        let stranger = seed_user(&db).await;
        let owner_cookie = session(&db, &owner).await;
        let stranger_cookie = session(&db, &stranger).await;
        let (phone_id, phone_token) = register_phone(&app, &owner_cookie).await;
        let (tablet_id, _) = register_phone(&app, &owner_cookie).await;
        let (their_id, their_token) = register_phone(&app, &stranger_cookie).await;

        let (status, listed) = call(
            &app,
            "GET",
            "/api/v1/devices",
            As::Token(&phone_token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["current_device_id"], phone_id);
        let ids: Vec<&str> = listed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&phone_id.as_str()) && ids.contains(&tablet_id.as_str()));

        // Itself and the same person's other device: allowed.
        for id in [&phone_id, &tablet_id] {
            let (status, _) = call(
                &app,
                "PATCH",
                &format!("/api/v1/devices/{id}"),
                As::Token(&phone_token),
                Some(json!({"name": "Renamed"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (status, _) = call(
                &app,
                "POST",
                &format!("/api/v1/devices/{id}/sync"),
                As::Token(&phone_token),
                Some(json!({"seq": 1})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }

        // Somebody else's device does not exist for this token.
        let their_uri = format!("/api/v1/devices/{their_id}");
        let (status, body) = call(
            &app,
            "PATCH",
            &their_uri,
            As::Token(&phone_token),
            Some(json!({"name": "Mine now", "push_token": "apns-stolen"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "device.not_found");
        let (status, _) = call(
            &app,
            "POST",
            &format!("{their_uri}/sync"),
            As::Token(&phone_token),
            Some(json!({"seq": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&app, "DELETE", &their_uri, As::Token(&phone_token), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, theirs) = call(
            &app,
            "GET",
            "/api/v1/devices",
            As::Token(&their_token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(theirs["devices"][0]["name"], "Test phone");
        assert_eq!(theirs["devices"][0]["has_push_token"], false);

        // Signing out revokes the device; its token stops working at once.
        let (status, _) = call(
            &app,
            "DELETE",
            &format!("/api/v1/devices/{phone_id}"),
            As::Token(&phone_token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = call(
            &app,
            "GET",
            "/api/v1/devices",
            As::Token(&phone_token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // The answer the phone signs itself out on.
        assert_eq!(body["error"]["code"], "device.not_accepted");
        assert!(body["error"]["instance"].is_string());
        let (status, _) = call(
            &app,
            "POST",
            "/api/v1/devices",
            As::Token(&phone_token),
            Some(phone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_pairing_code_connects_a_phone_without_any_other_credential() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let code = pairing_code(&db, &user).await;
        let mut body = phone();
        body["setup_token"] = json!(code);

        // A request that cannot be accepted leaves the code usable.
        let mut unsupported = body.clone();
        unsupported["platform"] = json!("toaster");
        let (status, _) = call(
            &app,
            "POST",
            "/api/v1/devices",
            As::Nobody,
            Some(unsupported),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        let (status, registered) = call(
            &app,
            "POST",
            "/api/v1/devices",
            As::Nobody,
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let token = registered["device_token"].as_str().unwrap().to_string();
        assert!(!registered["payload_key"].as_str().unwrap().is_empty());
        assert_eq!(
            registered["instance_id"],
            crate::persistence::db::get_instance_id(&db).await.unwrap()
        );

        // The new token signs the phone in as the person who showed the code.
        let (status, listed) = call(&app, "GET", "/api/v1/devices", As::Token(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["current_device_id"], registered["device_id"]);
        let owner: String = sqlx::query_scalar("SELECT user_id FROM devices WHERE id = ?")
            .bind(registered["device_id"].as_str().unwrap())
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(owner, user);

        // A code works once.
        let (status, refused) = call(&app, "POST", "/api/v1/devices", As::Nobody, Some(body)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(refused["error"]["code"], "device.pairing_failed");
        assert!(refused.get("device_token").is_none());
        let devices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(devices, 1);
    }

    #[tokio::test]
    async fn expired_and_unknown_pairing_codes_are_refused_alike() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let expired = pairing_code(&db, &user).await;
        sqlx::query("UPDATE mobile_setup_tokens SET expires_at = datetime('now', '-1 second')")
            .execute(&db)
            .await
            .unwrap();
        let cookie = session(&db, &user).await;

        let mut answers = Vec::new();
        for code in [expired.as_str(), "never-issued"] {
            let mut body = phone();
            body["setup_token"] = json!(code);
            // A pairing code is the only credential looked at when one is sent.
            for who in [As::Nobody, As::Cookie(&cookie)] {
                let (status, refused) =
                    call(&app, "POST", "/api/v1/devices", who, Some(body.clone())).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED);
                answers.push(refused);
            }
        }
        assert!(answers.iter().all(|answer| answer == &answers[0]));
        assert_eq!(answers[0]["error"]["code"], "device.pairing_failed");
        let devices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(devices, 0);
    }

    #[tokio::test]
    async fn the_pairing_code_may_also_be_sent_as_pairing_token() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let mut body = phone();
        body["pairing_token"] = json!(pairing_code(&db, &user).await);
        let (status, _) = call(&app, "POST", "/api/v1/devices", As::Nobody, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    /// Every sync answers with home in small: the same Selu, cards and
    /// events `GET /api/v1/home` gives, one line each.
    #[tokio::test]
    async fn a_sync_answers_with_home_in_small_for_the_widgets() {
        use crate::proactive::cards::{self, Proposal};
        use chrono::{Duration, Utc};

        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let cookie = session(&db, &user).await;
        let (id, token) = register_phone(&app, &cookie).await;
        let uri = format!("/api/v1/devices/{id}/sync");

        let (status, quiet) = call(
            &app,
            "POST",
            &uri,
            As::Token(&token),
            Some(json!({"seq": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quiet["home"]["selu"]["state"], "quiet");
        assert_eq!(quiet["home"]["selu"]["status_line"], "All quiet.");
        assert_eq!(quiet["home"]["cards"], json!([]));
        assert_eq!(quiet["home"]["next_event"], Value::Null);

        let proposal = |title: &str, kind: &str| Proposal {
            kind: kind.into(),
            title: title.into(),
            body_md: "A longer text no widget has room for.".into(),
            why: "Why".into(),
            topic_key: title.to_lowercase(),
            importance: 70,
            urgency: "today".into(),
            actions: Vec::new(),
        };
        cards::insert(
            &db,
            &user,
            &proposal("Invoice", "heads_up"),
            "notify",
            None,
            None,
            &[],
        )
        .await
        .unwrap();
        let question = cards::insert(
            &db,
            &user,
            &proposal("Which day suits you?", "question"),
            "ask",
            None,
            None,
            &[],
        )
        .await
        .unwrap();
        // Something core has never heard of reports what is coming up: a
        // whole-day entry, something that is over, and two still to come.
        sqlx::query("INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash) VALUES ('skill:club', 'skill', 1, '{}', 'h')")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name) VALUES ('src', ?, 'skill:club', 'fixtures', 'watch', 'Club fixtures')")
            .bind(&user).execute(&db).await.unwrap();
        let now = Utc::now();
        let stamp = crate::services::timestamps::to_rfc3339_utc;
        for (event, title, starts, data) in [
            (
                "e0",
                "Club day",
                now - Duration::hours(3),
                r#"{"all_day":true}"#,
            ),
            ("e1", "Breakfast", now - Duration::hours(5), "{}"),
            ("e2", "Away game", now + Duration::hours(30), "{}"),
            ("e3", "Training", now + Duration::hours(50), "{}"),
        ] {
            let hours = if event == "e0" { 24 } else { 1 };
            sqlx::query(
                "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, data_json,
                                            starts_at, ends_at, content_hash, observed_at)
                 VALUES (?, 'src', 'event', ?, ?, ?, ?, ?, ?, 'h', ?)",
            )
            .bind(&user).bind(event).bind(event).bind(title).bind(data)
            .bind(stamp(starts)).bind(stamp(starts + Duration::hours(hours))).bind(stamp(now))
            .execute(&db).await.unwrap();
        }

        let (status, body) = call(
            &app,
            "POST",
            &uri,
            As::Token(&token),
            Some(json!({"seq": 2})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ack_seq"], 2);
        let home = &body["home"];
        let keys =
            |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
        assert_eq!(keys(home), ["as_of", "cards", "next_event", "selu"]);
        assert_eq!(
            keys(&home["selu"]),
            ["look", "name", "state", "status_line"]
        );
        assert_eq!(home["selu"]["state"], "needs_you");
        assert_eq!(home["selu"]["status_line"], "I need an answer from you.");
        // What needs an answer first; one line each, no body.
        assert_eq!(
            keys(&home["cards"][0]),
            [
                "created_at",
                "expires_at",
                "id",
                "kind",
                "status",
                "title",
                "urgency"
            ]
        );
        assert_eq!(home["cards"][0]["id"], question.id);
        assert_eq!(home["cards"][1]["title"], "Invoice");
        assert_eq!(home["cards"].as_array().unwrap().len(), 2);
        assert_eq!(
            keys(&home["next_event"]),
            ["all_day", "ends_at", "id", "source", "starts_at", "title"]
        );
        assert_eq!(home["next_event"]["title"], "Away game");
        assert_eq!(home["next_event"]["source"], "Club fixtures");

        // It is the same as what `GET /api/v1/home` is built from.
        let full = home::snapshot(&db, &user, now).await.unwrap();
        assert_eq!(home["selu"], serde_json::to_value(&full.selu).unwrap());
        let listed: Vec<&str> = home["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|card| card["id"].as_str().unwrap())
            .collect();
        let full_ids: Vec<&str> = full.cards.iter().map(|card| card.id.as_str()).collect();
        assert_eq!(listed, full_ids);

        // An upload that came too late is answered with home as well.
        let (status, stale) = call(
            &app,
            "POST",
            &uri,
            As::Token(&token),
            Some(json!({"seq": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stale["ack_seq"], 2);
        assert_eq!(stale["home"]["cards"].as_array().unwrap().len(), 2);
    }

    /// The web and the app need no word list of their own: what a phone
    /// shares is named by what the phone sent, also for something core has
    /// never heard of.
    #[tokio::test]
    async fn what_a_device_shares_is_named_by_its_own_description_in_the_users_language() {
        use crate::providers::contract::tests::{made_up_descriptor, phone_descriptor};
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let session = session(&db, &user).await;
        let (device_id, token) = register_phone(&app, &session).await;
        let (status, _) = call(
            &app,
            "POST",
            &format!("/api/v1/devices/{device_id}/sync"),
            As::Token(&token),
            Some(json!({
                "seq": 1, "connectors_hash": "h1",
                "descriptors": [phone_descriptor(), made_up_descriptor()],
                "capabilities": { "calendar": "full", "tide-table": "limited", "notifications": "denied" }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let shares = |body: &Value| body["devices"][0]["shares"].clone();
        let (_, body) = call(&app, "GET", "/api/v1/devices", As::Cookie(&session), None).await;
        assert_eq!(
            shares(&body),
            json!([
                { "id": "calendar", "state": "full", "label": "Calendar" },
                { "id": "notifications", "state": "denied", "label": "Notifications" },
                { "id": "tide-table", "state": "limited", "label": "Tide table" },
            ])
        );

        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&user)
            .execute(&db)
            .await
            .unwrap();
        // A new session reads the language again; the phone's token does too.
        let german = super::tests::session(&db, &user).await;
        for who in [As::Cookie(&german), As::Token(&token)] {
            let (_, body) = call(&app, "GET", "/api/v1/devices", who, None).await;
            assert_eq!(
                shares(&body),
                json!([
                    { "id": "calendar", "state": "full", "label": "Kalender" },
                    { "id": "notifications", "state": "denied", "label": "Mitteilungen" },
                    { "id": "tide-table", "state": "limited", "label": "Gezeitenplan" },
                ])
            );
        }

        // Changing the device answers with the same shape.
        let (status, body) = call(
            &app,
            "PATCH",
            &format!("/api/v1/devices/{device_id}"),
            As::Cookie(&german),
            Some(json!({ "name": "Mein Handy" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["shares"][0]["label"], "Kalender");
    }

    #[tokio::test]
    async fn the_list_shows_what_each_device_may_do_and_where_sound_comes_out() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let session = session(&db, &user).await;
        let (device_id, token) = register_phone(&app, &session).await;

        let (status, _) = call(
            &app,
            "POST",
            &format!("/api/v1/devices/{device_id}/sync"),
            As::Token(&token),
            Some(json!({
                "seq": 1,
                "capabilities": { "calendar": "full", "contacts": "limited", "notifications": "full" },
                "device": { "audio_route": "car" }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        for who in [As::Cookie(&session), As::Token(&token)] {
            let (status, body) = call(&app, "GET", "/api/v1/devices", who, None).await;
            assert_eq!(status, StatusCode::OK);
            let listed = &body["devices"][0];
            assert_eq!(listed["id"], device_id.as_str());
            assert_eq!(
                listed["capabilities"],
                json!({ "calendar": "full", "contacts": "limited", "notifications": "full" })
            );
            assert_eq!(listed["audio_route"], "car");
            // Nothing has described these things yet: they have no name.
            // Whether the phone may notify is core's own, so it has one.
            assert_eq!(
                listed["shares"],
                json!([
                    { "id": "calendar", "state": "full", "label": null },
                    { "id": "contacts", "state": "limited", "label": null },
                    { "id": "notifications", "state": "full", "label": "Notifications" },
                ])
            );
            // Nothing that lets someone act as the device.
            for secret in [
                "token_hash",
                "payload_key",
                "payload_key_enc",
                "push_token",
                "la_start_token",
            ] {
                assert!(listed.get(secret).is_none(), "{secret}");
            }
        }
    }

    #[tokio::test]
    async fn a_phone_hands_over_the_token_of_what_it_shows_and_an_old_start_token_is_read_past() {
        let (app, db) = test_app().await;
        let user = seed_user(&db).await;
        let session = session(&db, &user).await;
        let (device_id, token) = register_phone(&app, &session).await;
        let path = format!("/api/v1/devices/{device_id}");

        let (status, body) = call(
            &app,
            "PATCH",
            &path,
            As::Token(&token),
            Some(json!({
                "la_start_token": "start-token-1",
                "live_activity": { "run_id": "run-1", "token": "activity-token-1" }
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // An app from before "working on it" left the Lock Screen still
        // sends a token to start it with: taken without complaint, kept
        // nowhere.
        assert!(body.get("has_la_start_token").is_none());
        // Known to the server, never handed back.
        assert!(!body.to_string().contains("start-token-1"));
        assert!(!body.to_string().contains("activity-token-1"));
        let kept: Vec<(String, String)> =
            sqlx::query_as("SELECT run_id, push_token FROM live_activities WHERE device_id = ?")
                .bind(&device_id)
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(kept, vec![("run-1".into(), "activity-token-1".into())]);

        // The activity is over on the phone: its token goes.
        let (status, _) = call(
            &app,
            "PATCH",
            &path,
            As::Token(&token),
            Some(json!({ "live_activity": { "run_id": "run-1", "token": null } })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_activities")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
