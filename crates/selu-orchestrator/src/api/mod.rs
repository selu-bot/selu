use crate::state::AppState;
use axum::{
    Router,
    routing::{get, post},
};

pub mod accounts;
pub mod activity;
pub mod agents;
pub mod approvals;
pub mod artifacts;
pub mod auth;
pub mod cache_admin;
pub mod cards;
pub mod connectors;
pub mod conversations;
pub mod destinations;
pub mod devices;
pub mod home;
pub mod instance;
pub mod jobs;
pub mod lessons;
pub mod memories;
pub mod provider_admin;
pub mod reach;
pub mod rules;
pub mod selu;
pub mod shares;
pub mod sources;
pub mod system_updates;
pub mod timezone;
pub mod usage;

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/v1/auth/state", get(auth::state))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/setup", post(auth::setup))
        .route("/api/v1/auth/logout", post(auth::logout))
        .merge(conversations::router())
        .merge(jobs::router())
        .merge(activity::router())
        .merge(approvals::router())
        .merge(destinations::router())
        .merge(cards::router())
        .merge(home::router())
        .merge(devices::router())
        .merge(instance::router())
        .merge(reach::router())
        .merge(memories::router())
        .merge(selu::router())
        .merge(shares::router())
        .merge(lessons::router())
        .merge(rules::router())
        .merge(sources::router())
        .merge(agents::router())
        .merge(connectors::router())
        .merge(system_updates::router())
        .nest("/api/v1", accounts::router())
        .nest("/api/v1", cache_admin::router())
        .merge(provider_admin::router())
        .merge(usage::router())
        .merge(timezone::router())
        .route(
            "/api/artifacts/{artifact_id}/download",
            get(artifacts::download_artifact),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::keep_signed_in,
        ))
        .with_state(state)
}

async fn health(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    match sqlx::query_scalar::<_, String>(
        "SELECT value FROM instance_meta WHERE key = 'instance_id'",
    )
    .fetch_one(&state.db)
    .await
    {
        Ok(_) => (axum::http::StatusCode::OK, "ok").into_response(),
        Err(error) => {
            tracing::error!(%error, "Health check failed: persistence unavailable");
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "storage unavailable",
            )
                .into_response()
        }
    }
}
