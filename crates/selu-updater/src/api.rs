use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use tracing::{error, info};

use crate::engine;
use crate::state::AppState;
use crate::types::{AckResponse, ApplyRequest, CheckRequest, RollbackRequest, StatusResponse};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/update/check", post(update_check))
        .route("/update/apply", post(update_apply))
        .route("/update/rollback", post(update_rollback))
        .route("/update/status", get(update_status))
        .with_state(state)
}

async fn health() -> StatusCode {
    StatusCode::OK
}

async fn update_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CheckRequest>,
) -> (StatusCode, Json<AckResponse>) {
    if !is_authorized(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(AckResponse {
                accepted: false,
                job_id: None,
                status: Some("failed".to_string()),
                progress_key: Some("updates.progress.apply_failed".to_string()),
                message: Some("Unauthorized updater request".to_string()),
            }),
        );
    }
    if req.target_tag.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(rejected("Check request must include target tag")),
        );
    }

    let installed = match engine::get_installed_image_state(&state).await {
        Ok(v) => v,
        Err(e) => {
            error!("Failed to resolve installed image state for update check: {e:#}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(rejected("Could not determine installed version")),
            );
        }
    };
    let has_update = if !req.target_digest.trim().is_empty() && !installed.digest.trim().is_empty()
    {
        req.target_digest.trim() != installed.digest.trim()
    } else {
        installed.tag.trim() != req.target_tag.trim()
    };

    let status = if has_update {
        "update_available"
    } else {
        "idle"
    };
    let progress_key = if has_update {
        "updates.progress.update_available"
    } else {
        "updates.progress.already_current"
    };

    (
        StatusCode::OK,
        Json(AckResponse {
            accepted: true,
            job_id: Some(req.request_id),
            status: Some(status.to_string()),
            progress_key: Some(progress_key.to_string()),
            message: Some(format!(
                "Channel {} checked{}{}",
                req.channel,
                if has_update { ": update available" } else { "" },
                " (digest-aware check)"
            )),
        }),
    )
}

async fn update_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ApplyRequest>,
) -> (StatusCode, Json<AckResponse>) {
    if !is_authorized(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(rejected("Unauthorized updater request")),
        );
    }
    if req.target_tag.trim().is_empty() || req.target_digest.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(rejected("Update request must include tag and digest")),
        );
    }

    let mut runtime = state.runtime.lock().await;
    if runtime.active_job_id.is_some() {
        return (
            StatusCode::CONFLICT,
            Json(rejected("Another update job is already running")),
        );
    }

    runtime.active_job_id = Some(req.request_id.clone());
    runtime.status = "updating".to_string();
    runtime.progress_key = "updates.progress.preparing".to_string();
    runtime.message = "Update started".to_string();
    drop(runtime);

    let target_tag = req.target_tag.clone();
    let target_digest = req.target_digest.clone();
    let response_channel = req.channel.clone();
    let response_channel_for_worker = response_channel.clone();
    let spawn_state = state.clone();
    let job_id = req.request_id.clone();
    tokio::spawn(async move {
        if let Err(e) = engine::run_apply(
            spawn_state.clone(),
            job_id.clone(),
            response_channel_for_worker,
            target_tag,
            target_digest,
            req.target_version.clone(),
            req.target_build.clone(),
        )
        .await
        {
            error!(job_id = %job_id, "Sidecar apply failed: {e:#}");
            engine::set_runtime(
                &spawn_state,
                None,
                "failed",
                "updates.progress.apply_failed",
                "Update failed in updater sidecar",
            )
            .await;
        } else {
            info!(job_id = %job_id, "Sidecar apply finished");
        }
    });

    (
        StatusCode::ACCEPTED,
        Json(AckResponse {
            accepted: true,
            job_id: Some(req.request_id),
            status: Some("updating".to_string()),
            progress_key: Some("updates.progress.preparing".to_string()),
            message: Some(format!(
                "Applying {} from channel {}",
                req.target_tag, response_channel
            )),
        }),
    )
}

async fn update_rollback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RollbackRequest>,
) -> (StatusCode, Json<AckResponse>) {
    if !is_authorized(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(rejected("Unauthorized updater request")),
        );
    }
    if req.rollback_tag.trim().is_empty() || req.rollback_digest.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(rejected("Rollback request must include tag and digest")),
        );
    }

    let mut runtime = state.runtime.lock().await;
    if runtime.active_job_id.is_some() {
        return (
            StatusCode::CONFLICT,
            Json(rejected("Another update job is already running")),
        );
    }

    runtime.active_job_id = Some(req.request_id.clone());
    runtime.status = "updating".to_string();
    runtime.progress_key = "updates.progress.rollback_start".to_string();
    runtime.message = "Rollback started".to_string();
    drop(runtime);

    let rollback_tag = req.rollback_tag.clone();
    let rollback_digest = req.rollback_digest.clone();
    let response_channel = req.channel.clone();
    let response_channel_for_worker = response_channel.clone();
    let spawn_state = state.clone();
    let job_id = req.request_id.clone();
    tokio::spawn(async move {
        if let Err(e) = engine::run_rollback(
            spawn_state.clone(),
            job_id.clone(),
            response_channel_for_worker,
            rollback_tag,
            rollback_digest,
            req.rollback_version.clone(),
            req.rollback_build.clone(),
        )
        .await
        {
            error!(job_id = %job_id, "Sidecar rollback failed: {e:#}");
            engine::set_runtime(
                &spawn_state,
                None,
                "failed",
                "updates.progress.apply_failed",
                "Rollback failed in updater sidecar",
            )
            .await;
        } else {
            info!(job_id = %job_id, "Sidecar rollback finished");
        }
    });

    (
        StatusCode::ACCEPTED,
        Json(AckResponse {
            accepted: true,
            job_id: Some(req.request_id),
            status: Some("updating".to_string()),
            progress_key: Some("updates.progress.rollback_start".to_string()),
            message: Some(format!(
                "Rolling back to {} from channel {}",
                req.rollback_tag, response_channel
            )),
        }),
    )
}

async fn update_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> (StatusCode, Json<StatusResponse>) {
    if !is_authorized(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(StatusResponse {
                status: "failed".to_string(),
                progress_key: Some("updates.progress.apply_failed".to_string()),
                message: Some("Unauthorized updater request".to_string()),
                job_id: None,
                installed_tag: None,
                installed_digest: None,
                installed_version: None,
                installed_build: None,
                previous_tag: None,
                previous_digest: None,
                previous_version: None,
                previous_build: None,
                storage_metadata_ready: false,
                storage_metadata_generated_at: None,
                storage_cleanup_block_reason: Some("storage_metadata_unavailable".to_string()),
                managed_repositories: Vec::new(),
                protected_image_refs: Vec::new(),
            }),
        );
    }

    let mut runtime = state.runtime.lock().await.clone();
    match engine::get_installed_image_state(&state).await {
        Ok(installed) => {
            runtime.installed_tag = installed.tag;
            runtime.installed_digest = installed.digest;
        }
        Err(e) => {
            error!("Failed to resolve installed image state for status endpoint: {e:#}");
        }
    }
    if runtime.installed_version.trim().is_empty() {
        runtime.installed_version =
            engine::get_env_var(&state.config.compose_env_file, "SELU_IMAGE_VERSION")
                .await
                .unwrap_or_default();
    }
    if runtime.installed_build.trim().is_empty() {
        runtime.installed_build =
            engine::get_env_var(&state.config.compose_env_file, "SELU_IMAGE_BUILD")
                .await
                .unwrap_or_default();
    }
    let storage_metadata =
        engine::storage_metadata(&state, &runtime.status, runtime.active_job_id.is_some()).await;
    (
        StatusCode::OK,
        Json(StatusResponse {
            status: runtime.status,
            progress_key: Some(runtime.progress_key),
            message: if runtime.message.is_empty() {
                None
            } else {
                Some(runtime.message)
            },
            job_id: runtime.active_job_id,
            installed_tag: if runtime.installed_tag.is_empty() {
                None
            } else {
                Some(runtime.installed_tag)
            },
            installed_digest: if runtime.installed_digest.is_empty() {
                None
            } else {
                Some(runtime.installed_digest)
            },
            installed_version: if runtime.installed_version.is_empty() {
                None
            } else {
                Some(runtime.installed_version)
            },
            installed_build: if runtime.installed_build.is_empty() {
                None
            } else {
                Some(runtime.installed_build)
            },
            previous_tag: if runtime.previous_tag.is_empty() {
                None
            } else {
                Some(runtime.previous_tag)
            },
            previous_digest: if runtime.previous_digest.is_empty() {
                None
            } else {
                Some(runtime.previous_digest)
            },
            previous_version: if runtime.previous_version.is_empty() {
                None
            } else {
                Some(runtime.previous_version)
            },
            previous_build: if runtime.previous_build.is_empty() {
                None
            } else {
                Some(runtime.previous_build)
            },
            storage_metadata_ready: storage_metadata.ready,
            storage_metadata_generated_at: storage_metadata.generated_at,
            storage_cleanup_block_reason: storage_metadata.cleanup_block_reason,
            managed_repositories: storage_metadata.managed_repositories,
            protected_image_refs: storage_metadata.protected_image_refs,
        }),
    )
}

fn is_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let expected = state.config.shared_secret.trim();
    if expected.is_empty() {
        return true;
    }

    let Some(value) = headers.get("X-Selu-Updater-Secret") else {
        return false;
    };
    let Ok(received) = value.to_str() else {
        return false;
    };
    received == expected
}

fn rejected(message: &str) -> AckResponse {
    AckResponse {
        accepted: false,
        job_id: None,
        status: Some("failed".to_string()),
        progress_key: Some("updates.progress.apply_failed".to_string()),
        message: Some(message.to_string()),
    }
}
