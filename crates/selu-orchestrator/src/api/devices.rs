//! Device endpoints: register, update, list, revoke and the one sync call.
//!
//! In M1 a device is authenticated by the signed-in session that registers
//! it; device tokens are issued now and accepted as credentials from M2.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{patch, post},
};
use serde::Serialize;

use crate::api::auth::{ApiPrincipal, internal_error, json_error};
use crate::devices::{
    registry::{self, Device, DeviceInputError, DeviceUpdate, NewDevice},
    sync::{self, SyncRequest},
};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/devices", post(register).get(list))
        .route("/api/v1/devices/{id}", patch(update).delete(revoke))
        .route("/api/v1/devices/{id}/sync", post(sync_device))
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

async fn register(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<NewDevice>,
) -> Response {
    if let Err(error) = registry::validate_new(&input) {
        return input_error(error);
    }
    let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
        Ok(id) => id,
        Err(error) => return failed("Could not load the instance id", error),
    };
    match registry::register(&state.db, &state.credentials, &principal.user_id, input).await {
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

async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match registry::list(&state.db, &principal.user_id).await {
        Ok(devices) => Json(DeviceListResponse { devices }).into_response(),
        Err(error) => failed("Could not list devices", error),
    }
}

async fn update(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    Json(input): Json<DeviceUpdate>,
) -> Response {
    if let Err(error) = registry::validate_update(&input) {
        return input_error(error);
    }
    match registry::update(&state.db, &principal.user_id, &device_id, input).await {
        Ok(Some(device)) => Json(device).into_response(),
        Ok(None) => not_found(),
        Err(error) => failed("Could not update a device", error),
    }
}

async fn revoke(
    principal: ApiPrincipal,
    State(state): State<AppState>,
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
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    Json(request): Json<SyncRequest>,
) -> Response {
    match registry::get(&state.db, &principal.user_id, &device_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(error) => return failed("Could not load a device", error),
    }
    match sync::handle(&state.db, &principal.user_id, &device_id, request).await {
        Ok(response) => Json(response).into_response(),
        Err(error) => failed("Device sync failed", error),
    }
}
