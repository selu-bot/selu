//! What a connected app needs to know about this Selu.

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use sqlx::SqlitePool;

use crate::api::auth::{ApiPrincipal, internal_error};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    routes::<AppState>()
}

fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    SqlitePool: axum::extract::FromRef<S>,
{
    Router::new().route("/api/v1/instance", get(instance))
}

#[derive(Serialize)]
struct InstanceResponse {
    /// Identifies this Selu to the notification relay.
    instance_id: String,
    /// Whether the administrator switched phone notifications on.
    push_enabled: bool,
    /// The caller's time zone (IANA name).
    timezone: String,
    /// The channel the caller's app conversations live on: the one
    /// `POST /api/v1/conversations` picks when no `pipe_id` is sent.
    chat_pipe_id: Option<String>,
}

async fn instance(principal: ApiPrincipal, State(db): State<SqlitePool>) -> Response {
    let instance_id = match crate::persistence::db::get_instance_id(&db).await {
        Ok(id) => id,
        Err(error) => {
            tracing::error!("Could not load the instance id: {error:#}");
            return internal_error();
        }
    };
    let chat_pipe_id = match sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM pipes
           WHERE user_id = ? AND active = 1
           ORDER BY CASE WHEN transport = 'web' THEN 0 ELSE 1 END, created_at ASC
           LIMIT 1"#,
        principal.user_id
    )
    .fetch_optional(&db)
    .await
    {
        Ok(id) => id,
        Err(error) => {
            tracing::error!("Could not load the chat channel: {error}");
            return internal_error();
        }
    };
    Json(InstanceResponse {
        instance_id,
        push_enabled: crate::services::system_updates::push_notifications_enabled_in(&db).await,
        timezone: principal.timezone.clone(),
        chat_pipe_id,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{
        self, NewDevice,
        tests::{seed_user, test_credentials, test_db},
    };
    use axum::{body::Body, http::StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_device_reads_instance_id_push_switch_timezone_and_chat_channel() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        sqlx::query(
            "INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url, active)
             VALUES ('pipe-im', ?, 'Messages', 'imessage', 'in-1', '', 1),
                    ('pipe-web', ?, 'App', 'web', 'in-2', '', 1)",
        )
        .bind(&user)
        .bind(&user)
        .execute(&db)
        .await
        .unwrap();
        let phone = NewDevice {
            name: "Test phone".into(),
            platform: "ios".into(),
            model: None,
            os_version: None,
            app_version: None,
        };
        let token = registry::register(&db, &test_credentials(&db), &user, phone)
            .await
            .unwrap()
            .device_token;
        let app = routes::<SqlitePool>().with_state(db.clone());

        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/instance")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body["instance_id"],
            crate::persistence::db::get_instance_id(&db).await.unwrap()
        );
        assert_eq!(body["push_enabled"], true);
        assert_eq!(body["timezone"], "UTC");
        assert_eq!(body["chat_pipe_id"], "pipe-web");

        sqlx::query("UPDATE system_update_settings SET push_notifications_enabled = 0")
            .execute(&db)
            .await
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/instance")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["push_enabled"], false);

        let anonymous = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/instance")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    }
}
