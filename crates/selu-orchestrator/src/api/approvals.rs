//! What waits for the user's yes or no, for every client.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::permissions::approvals::{self, ApprovalView};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/approvals", get(list))
}

#[derive(Deserialize)]
struct ListQuery {
    /// `pending` (the default), `decided` or `all`.
    status: Option<String>,
}

#[derive(Serialize)]
struct ApprovalsResponse {
    approvals: Vec<ApprovalView>,
}

/// `GET /api/v1/approvals?status=` — oldest first, the order they were asked in.
async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let statuses: &[&str] = match query.status.as_deref().unwrap_or("pending") {
        "pending" => &[approvals::PENDING],
        "decided" => &[approvals::APPROVED, approvals::DENIED, approvals::EXPIRED],
        "all" => &[
            approvals::PENDING,
            approvals::APPROVED,
            approvals::DENIED,
            approvals::EXPIRED,
        ],
        _ => {
            return json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "approval.status_invalid",
                "That is not a way to filter this list.",
                "So lässt sich diese Liste nicht filtern.",
            );
        }
    };
    match approvals::list(&state.db, &principal.user_id, statuses).await {
        Ok(found) => Json(ApprovalsResponse {
            approvals: found.iter().map(approvals::Approval::view).collect(),
        })
        .into_response(),
        Err(error) => {
            tracing::error!("Could not read the approvals: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::approvals::{Mode, NewApproval};
    use crate::proactive::test_support::test_app;
    use serde_json::json;

    fn principal(user_id: &str) -> ApiPrincipal {
        ApiPrincipal(crate::services::auth::SessionUser {
            user_id: user_id.to_string(),
            username: "test".into(),
            display_name: "Test".into(),
            is_admin: false,
            language: "en".into(),
            timezone: "UTC".into(),
        })
    }

    async fn body(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn the_list_shows_what_waits_without_the_tools_internal_name() {
        let app = test_app().await;
        let args = json!({ "to": "anna@example.test", "_approval_message": "May I send it?" });
        let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
            .await
            .unwrap();
        let thread_id = thread.id.to_string();
        let approval = approvals::create(
            &app.state.db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: Some(&thread_id),
                pipe_id: None,
                mode: Mode::Chat,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "May I send it?",
                risk: "external",
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();

        // A conversation nobody named yet: the entry has no title.
        assert_eq!(approval.view().conversation_title, None);
        sqlx::query("UPDATE threads SET title = ' Trip to Lisbon ' WHERE id = ?")
            .bind(&thread_id)
            .execute(&app.state.db)
            .await
            .unwrap();

        let listed = body(
            list(
                principal(&app.user_id),
                State(app.state.clone()),
                Query(ListQuery { status: None }),
            )
            .await,
        )
        .await;
        assert_eq!(
            listed["approvals"],
            json!([{
                "id": approval.id, "status": "pending", "mode": "chat",
                "tool_name": "Send it", "summary": "May I send it?", "risk": "external",
                "arguments": { "to": "anna@example.test" },
                // Nothing in it to change, and its tool names nobody.
                "draft": null, "recipient": null,
                "conversation_id": thread_id, "conversation_title": "Trip to Lisbon",
                "run_id": "run-1", "card_id": null,
                "created_at": approval.created_at, "expires_at": approval.expires_at,
                "decided_at": null, "decided_via": null, "outcome": null
            }])
        );

        // Somebody else sees nothing of it; an unknown filter is refused plainly.
        let other = body(
            list(
                principal("someone-else"),
                State(app.state.clone()),
                Query(ListQuery {
                    status: Some("all".into()),
                }),
            )
            .await,
        )
        .await;
        assert_eq!(other["approvals"], json!([]));
        let refused = list(
            principal(&app.user_id),
            State(app.state.clone()),
            Query(ListQuery {
                status: Some("maybe".into()),
            }),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
