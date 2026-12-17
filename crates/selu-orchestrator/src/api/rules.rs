//! "How I decide" for every client: the rules the Selu follows about what
//! to tell, and the week in numbers.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::proactive::learning::{self, Week};
use crate::proactive::rules::{self, Change, RuleError, RuleView};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/rules", get(list).post(state_rule))
        .route("/api/v1/rules/{id}", patch(change).delete(remove))
}

#[derive(Serialize)]
struct RulesResponse {
    rules: Vec<RuleView>,
    /// What became of what the Selu said in the last seven days.
    week: Week,
}

/// `GET /api/v1/rules` — the rules that apply, the ones switched off and
/// the one the Selu is asking about, newest first, with the week in numbers.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    let rules = rules::list(&state.db, &principal.user_id).await;
    let week = learning::week(&state.db, &principal.user_id, state.proactive.now()).await;
    match (rules, week) {
        (Ok(rules), Ok(week)) => Json(RulesResponse { rules, week }).into_response(),
        (Err(error), _) | (_, Err(error)) => {
            tracing::error!("Could not read the rules: {error:#}");
            internal_error()
        }
    }
}

fn refused(language: &str, error: RuleError) -> Response {
    match error {
        RuleError::Invalid => json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "rule.invalid",
            "Say in a few words what this is about.",
            "Sag in ein paar Worten, worum es geht.",
        ),
        RuleError::HasMatch => json_error_in(
            language,
            StatusCode::CONFLICT,
            "rule.change_in_chat",
            "This rule can be switched off or removed here. To change what it says, tell your Selu in the chat.",
            "Diese Regel kannst du hier ausschalten oder entfernen. Um zu ändern, was sie sagt, sag es deinem Selu im Chat.",
        ),
        RuleError::TooMany => json_error_in(
            language,
            StatusCode::CONFLICT,
            "rule.too_many",
            "There are very many rules already. Remove some you no longer need first.",
            "Es gibt schon sehr viele Regeln. Entferne zuerst welche, die du nicht mehr brauchst.",
        ),
        RuleError::NotFound => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "rule.not_found",
            "This rule is not there any more.",
            "Diese Regel gibt es nicht mehr.",
        ),
    }
}

#[derive(Deserialize)]
struct NewRule {
    effect: String,
    text: String,
}

/// `POST /api/v1/rules` — write down what the user wants to be told, in
/// their words. Answers 201 with the rule.
async fn state_rule(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<NewRule>,
) -> Response {
    match rules::state_rule(
        &state.db,
        &principal.user_id,
        &input.effect,
        &input.text,
        None,
    )
    .await
    {
        Ok(Ok(rule)) => (StatusCode::CREATED, Json(rule)).into_response(),
        Ok(Err(error)) => refused(&principal.language, error),
        Err(error) => {
            tracing::error!("Could not write down a rule: {error:#}");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
struct RuleChange {
    on: Option<bool>,
    effect: Option<String>,
    text: Option<String>,
}

/// `PATCH /api/v1/rules/{id}` — switch a rule on or off, or reword it.
async fn change(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<RuleChange>,
) -> Response {
    let change = Change {
        on: input.on,
        effect: input.effect.as_deref(),
        text: input.text.as_deref(),
    };
    match rules::change(&state.db, &principal.user_id, &id, &change).await {
        Ok(Ok(rule)) => Json(rule).into_response(),
        Ok(Err(error)) => refused(&principal.language, error),
        Err(error) => {
            tracing::error!("Could not change a rule: {error:#}");
            internal_error()
        }
    }
}

/// `DELETE /api/v1/rules/{id}` — remove a rule. 204.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match rules::remove(&state.db, &principal.user_id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => refused(&principal.language, RuleError::NotFound),
        Err(error) => {
            tracing::error!("Could not remove a rule: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::{TestApp, test_app};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn call(
        app: &TestApp,
        method: &str,
        uri: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        if let Some(session) = session {
            request = request.header(
                "cookie",
                format!("{}={session}", crate::services::auth::SESSION_COOKIE),
            );
        }
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                axum::body::Body::from(body.to_string())
            }
            None => axum::body::Body::empty(),
        };
        let response = router()
            .with_state(app.state.clone())
            .oneshot(request.body(body).unwrap())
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
    async fn the_rules_can_be_read_stated_switched_off_reworded_and_removed() {
        let app = test_app().await;
        let session = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let session = Some(session.as_str());

        let (status, _) = call(&app, "GET", "/api/v1/rules", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = call(&app, "GET", "/api/v1/rules", session, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["rules"], json!([]));
        assert_eq!(body["week"]["told"], 0);

        let (status, rule) = call(
            &app,
            "POST",
            "/api/v1/rules",
            session,
            Some(json!({ "effect": "always_tell", "text": "  anything from   school " })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(rule["text"], "anything from school");
        assert_eq!(rule["origin"], "stated");
        assert_eq!(rule["state"], "active");
        let id = rule["id"].as_str().unwrap().to_string();
        // Added on the screen it is words only: nothing is guessed about
        // what it matches.
        assert_eq!(rule["match"], Value::Null);

        for bad in [
            json!({ "effect": "sometimes", "text": "x" }),
            json!({ "effect": "boost", "text": "   " }),
        ] {
            let (status, body) = call(&app, "POST", "/api/v1/rules", session, Some(bad)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["error"]["code"], "rule.invalid");
        }

        let uri = format!("/api/v1/rules/{id}");
        let (status, rule) = call(&app, "PATCH", &uri, session, Some(json!({ "on": false }))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rule["state"], "off");
        let active: i64 = sqlx::query_scalar("SELECT active FROM attention_rules WHERE id = ?")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(active, 0);
        let (_, rule) = call(
            &app,
            "PATCH",
            &uri,
            session,
            Some(json!({ "on": true, "effect": "digest_only", "text": "school newsletters" })),
        )
        .await;
        assert_eq!(
            (
                rule["state"].as_str(),
                rule["effect"].as_str(),
                rule["text"].as_str()
            ),
            (
                Some("active"),
                Some("digest_only"),
                Some("school newsletters")
            )
        );

        // Somebody else's rule is not there.
        let other = sqlx::query_scalar::<_, String>(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES ('o', 'o', 'O', 'x') RETURNING id",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        let theirs = crate::services::auth::create_session(&app.state.db, &other)
            .await
            .unwrap();
        let (status, _) = call(&app, "DELETE", &uri, Some(&theirs), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = call(&app, "DELETE", &uri, session, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = call(&app, "DELETE", &uri, session, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "rule.not_found");
    }

    #[tokio::test]
    async fn a_rule_with_a_match_is_listed_with_it_switched_and_removed_but_not_reworded() {
        let app = test_app().await;
        let session = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let session = Some(session.as_str());
        let stated = crate::proactive::matching::RuleMatch {
            kinds: vec!["place.arrived".into(), "place.left".into()],
            fields: [("place".to_string(), "Home".to_string())].into(),
            each_time: true,
            ..Default::default()
        };
        let rule = rules::state_rule(
            &app.state.db,
            &app.user_id,
            "always_tell",
            "message me every time I arrive at or leave Home",
            Some(&stated),
        )
        .await
        .unwrap()
        .unwrap();

        let (_, body) = call(&app, "GET", "/api/v1/rules", session, None).await;
        assert_eq!(
            body["rules"][0]["match"],
            json!({
                "summary": "Every time: Arriving at a place, Leaving a place · Place: Home · During quiet hours it waits for the morning",
                "each_time": true,
                "even_in_quiet_hours": false,
                "no_longer_there": false,
            })
        );
        assert_eq!(
            body["rules"][0]["text"],
            "message me every time I arrive at or leave Home"
        );

        let uri = format!("/api/v1/rules/{}", rule.id);
        let (status, off) = call(&app, "PATCH", &uri, session, Some(json!({ "on": false }))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(off["state"], "off");
        assert_eq!(off["match"]["each_time"], true);
        // Other words would no longer say what the rule does.
        for change in [
            json!({ "text": "something else" }),
            json!({ "effect": "never_tell" }),
        ] {
            let (status, body) = call(&app, "PATCH", &uri, session, Some(change)).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["error"]["code"], "rule.change_in_chat");
        }
        let (status, _) = call(&app, "DELETE", &uri, session, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
}
