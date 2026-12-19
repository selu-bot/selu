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
    /// `POST /api/v1/conversations` picks when no `pipe_id` is sent and the
    /// Selu chat (`GET /api/v1/conversations/main`) is on. Made on first use.
    chat_pipe_id: String,
    /// Further addresses this Selu can be reached at, as the administrator
    /// listed them. A phone adds them to the ones it tries.
    addresses: Vec<String>,
    /// How voice conversations are held: `{"mode": "live", "kind": …}`
    /// when this Selu holds them itself through a voice service, or
    /// `{"mode": "on_device", "reason": …}` when the device recognises
    /// and speaks by itself.
    voice: serde_json::Value,
}

async fn instance(principal: ApiPrincipal, State(db): State<SqlitePool>) -> Response {
    let instance_id = match crate::persistence::db::get_instance_id(&db).await {
        Ok(id) => id,
        Err(error) => {
            tracing::error!("Could not load the instance id: {error:#}");
            return internal_error();
        }
    };
    // The same channel the Selu chat lives on, made on first use — so a
    // person who has never opened a chat gets one here too.
    let chat_pipe_id = match crate::proactive::deliberate::home_pipe(&db, &principal.user_id).await
    {
        Ok(id) => id,
        Err(error) => {
            tracing::error!("Could not load the chat channel: {error:#}");
            return internal_error();
        }
    };
    let voice = match crate::voice::settings::mode_for(&db, &principal.user_id).await {
        Ok(mode) if mode.mode != crate::voice::settings::ON_DEVICE => {
            serde_json::json!({ "mode": "live", "kind": mode.mode, "voice": mode.voice })
        }
        Ok(mode) => serde_json::json!({ "mode": "on_device", "reason": mode.reason }),
        Err(error) => {
            tracing::error!("Could not read the voice mode: {error:#}");
            serde_json::json!({ "mode": "on_device", "reason": "unavailable" })
        }
    };
    Json(InstanceResponse {
        voice,
        instance_id,
        push_enabled: crate::notifications::settings::push_enabled(&db).await,
        timezone: principal.timezone.clone(),
        chat_pipe_id,
        addresses: crate::devices::addresses::extra(&db).await,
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
        assert_eq!(body["addresses"], serde_json::json!([]));
        crate::devices::addresses::set_extra(&db, vec!["https://mini.tail1234.ts.net".into()])
            .await
            .unwrap()
            .unwrap();

        sqlx::query(
            "INSERT OR REPLACE INTO instance_meta (key, value) VALUES ('push_enabled', '0')",
        )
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
        assert_eq!(
            body["addresses"],
            serde_json::json!(["https://mini.tail1234.ts.net"])
        );

        // Someone who has no channel yet gets one, and it is the one their
        // Selu chat is then on.
        let newcomer = seed_user(&db).await;
        let phone = NewDevice {
            name: "Second phone".into(),
            platform: "ios".into(),
            model: None,
            os_version: None,
            app_version: None,
        };
        let newcomer_token = registry::register(&db, &test_credentials(&db), &newcomer, phone)
            .await
            .unwrap()
            .device_token;
        let pipes = || async {
            sqlx::query_scalar::<_, String>("SELECT id FROM pipes WHERE user_id = ?")
                .bind(&newcomer)
                .fetch_all(&db)
                .await
                .unwrap()
        };
        assert!(pipes().await.is_empty());
        let mut seen = Vec::new();
        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/api/v1/instance")
                        .header("authorization", format!("Bearer {newcomer_token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            seen.push(body["chat_pipe_id"].as_str().unwrap().to_string());
        }
        assert_eq!(seen[0], seen[1], "made once");
        assert_eq!(pipes().await, vec![seen[0].clone()]);
        let (main_pipe, _) = crate::agents::main_thread::get_or_create(&db, &newcomer)
            .await
            .unwrap();
        assert_eq!(main_pipe, seen[0]);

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
