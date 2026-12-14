//! `GET /api/v1/usage`: how much the AI services were used. Admin only.

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
};

use crate::{
    api::auth::{ApiAdmin, internal_error},
    services::usage,
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/usage", get(read_usage))
}

async fn read_usage(admin: ApiAdmin, State(state): State<AppState>) -> Response {
    let time_zone = crate::proactive::user_time_zone(&state.db, &admin.user_id).await;
    match usage::summary(&state.db, time_zone, chrono::Utc::now()).await {
        Ok(summary) => Json(summary).into_response(),
        Err(error) => {
            tracing::error!("Failed to summarise model usage: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::model::ModelRole;
    use crate::llm::provider::TokenUsage;
    use crate::llm::usage::{UsageContext, purpose, record};
    use crate::proactive::test_support::{TestApp, test_app};
    use crate::services::auth::{self, SESSION_COOKIE};
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn get_usage(app: &TestApp, user_id: &str) -> (StatusCode, serde_json::Value) {
        let session = auth::create_session(&app.state.db, user_id).await.unwrap();
        let response = router()
            .with_state(app.state.clone())
            .oneshot(
                Request::get("/api/v1/usage")
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn add(
        app: &TestApp,
        role: ModelRole,
        purpose: &'static str,
        model: &str,
        tokens: (u64, u64, u64, u64),
        age: &str,
    ) {
        let ctx = UsageContext {
            user_id: Some(app.user_id.clone()),
            provider_id: "anthropic".into(),
            model_id: model.into(),
            role,
            purpose,
            run_id: None,
            thread_id: None,
        };
        record(
            &app.state.db,
            &ctx,
            TokenUsage {
                input_tokens: tokens.0,
                output_tokens: tokens.1,
                cache_read_tokens: tokens.2,
                cache_write_tokens: tokens.3,
            },
        )
        .await;
        sqlx::query(
            "UPDATE llm_usage SET created_at = datetime('now', ?)
             WHERE rowid = (SELECT MAX(rowid) FROM llm_usage)",
        )
        .bind(age)
        .execute(&app.state.db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn usage_is_for_administrators_only() {
        let app = test_app().await;
        let (status, body) = get_usage(&app, &app.user_id).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "forbidden");

        let anonymous = router()
            .with_state(app.state.clone())
            .oneshot(Request::get("/api/v1/usage").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn summary_splits_periods_roles_and_models() {
        let app = test_app().await;
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();

        // Just now: two main calls and one utility call.
        add(
            &app,
            ModelRole::Main,
            purpose::CHAT,
            "big",
            (1000, 100, 800, 0),
            "+0 seconds",
        )
        .await;
        add(
            &app,
            ModelRole::Main,
            purpose::DELIBERATE,
            "big",
            (500, 50, 0, 400),
            "+0 seconds",
        )
        .await;
        add(
            &app,
            ModelRole::Utility,
            purpose::TITLE,
            "small",
            (40, 8, 0, 0),
            "+0 seconds",
        )
        .await;
        // Three days ago and twenty days ago.
        add(
            &app,
            ModelRole::Utility,
            purpose::EXTRACT,
            "small",
            (300, 30, 0, 0),
            "-3 days",
        )
        .await;
        add(
            &app,
            ModelRole::Main,
            purpose::CHAT,
            "big",
            (7000, 700, 0, 0),
            "-20 days",
        )
        .await;
        // Too old for any period.
        add(
            &app,
            ModelRole::Main,
            purpose::CHAT,
            "big",
            (9, 9, 9, 9),
            "-40 days",
        )
        .await;

        let (status, body) = get_usage(&app, &app.user_id).await;
        assert_eq!(status, StatusCode::OK);

        let today = &body["today"];
        assert_eq!(today["totals"]["calls"], 3);
        assert_eq!(today["totals"]["input_tokens"], 1540);
        assert_eq!(today["totals"]["output_tokens"], 158);
        assert_eq!(today["totals"]["cache_read_tokens"], 800);
        assert_eq!(today["totals"]["cache_write_tokens"], 400);
        assert_eq!(today["by_role"][0]["role"], "main");
        assert_eq!(today["by_role"][0]["calls"], 2);
        assert_eq!(today["by_role"][0]["input_tokens"], 1500);
        assert_eq!(today["by_role"][1]["role"], "utility");
        assert_eq!(today["by_role"][1]["calls"], 1);
        assert_eq!(today["by_model"][0]["provider_id"], "anthropic");
        assert_eq!(today["by_model"][0]["model_id"], "big");
        assert_eq!(today["by_model"][0]["calls"], 2);
        assert_eq!(today["by_model"][1]["model_id"], "small");

        assert_eq!(body["last_7_days"]["totals"]["calls"], 4);
        assert_eq!(body["last_7_days"]["by_role"][1]["calls"], 2);
        assert_eq!(body["last_7_days"]["by_role"][1]["input_tokens"], 340);

        assert_eq!(body["last_30_days"]["totals"]["calls"], 5);
        assert_eq!(body["last_30_days"]["totals"]["input_tokens"], 8840);
        assert!(body["generated_at"].as_str().unwrap().ends_with('Z'));
        assert!(body["today"]["since"].as_str().unwrap().ends_with('Z'));
    }

    #[tokio::test]
    async fn an_empty_summary_still_names_both_roles() {
        let app = test_app().await;
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let (status, body) = get_usage(&app, &app.user_id).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["today"]["totals"]["calls"], 0);
        assert_eq!(body["today"]["by_role"].as_array().unwrap().len(), 2);
        assert_eq!(
            body["last_30_days"]["by_model"].as_array().unwrap().len(),
            0
        );
    }
}
