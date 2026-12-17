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
use crate::proactive::matching;
use crate::proactive::rules::{self, Change, NotKept, RuleError, RuleView};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/rules", get(list).post(state_rule))
        .route("/api/v1/rules/matchable", get(matchable))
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

/// `GET /api/v1/rules/matchable` — what a rule that is kept every time
/// can be built from: the things that can happen, what each can be
/// narrowed to, the people and the watched things. The same the Selu
/// looks up in the chat.
async fn matchable(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    let language = crate::i18n::user_language(&state.db, &principal.user_id).await;
    match matching::offered(&state.db, &principal.user_id, &language).await {
        Ok(offered) => Json(offered).into_response(),
        Err(error) => {
            tracing::error!("Could not read what a rule can match: {error:#}");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
struct NewRule {
    effect: String,
    /// The user's words. Can be left out with `match`: the rule is then
    /// named after what it matches.
    #[serde(default)]
    text: String,
    /// `{ kinds, where?, person?, watch? }`, picked from
    /// `GET /api/v1/rules/matchable`. Left out: a rule in words only.
    #[serde(default, rename = "match")]
    matches: Option<serde_json::Value>,
    #[serde(default)]
    each_time: bool,
    #[serde(default)]
    even_in_quiet_hours: bool,
}

/// `POST /api/v1/rules` — write down what the user wants to be told: in
/// their words alone, or with what it matches, which is then kept every
/// time. Answers 201 with the rule.
async fn state_rule(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<NewRule>,
) -> Response {
    let db = &state.db;
    let stated = match input.matches.as_ref().filter(|given| !given.is_null()) {
        Some(given) => {
            let language = crate::i18n::user_language(db, &principal.user_id).await;
            let stating = rules::Stating {
                effect: &input.effect,
                text: Some(input.text.as_str()),
                given,
                each_time: input.each_time,
                even_in_quiet_hours: input.even_in_quiet_hours,
            };
            rules::state_matching(db, &principal.user_id, &language, &stating).await
        }
        None => rules::state_rule(db, &principal.user_id, &input.effect, &input.text, None)
            .await
            .map(|stated| stated.map_err(NotKept::Rule)),
    };
    match stated {
        Ok(Ok(rule)) => (StatusCode::CREATED, Json(rule)).into_response(),
        Ok(Err(NotKept::Rule(error))) => refused(&principal.language, error),
        Ok(Err(NotKept::Match(problem))) => {
            // The words are for whoever built the match, not for the user.
            tracing::debug!(problem, "A rule's match was refused");
            json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "rule.match_invalid",
                "Something you picked is no longer there. Close this and try again.",
                "Etwas, das du ausgewählt hast, gibt es nicht mehr. Schließ das hier und versuch es noch einmal.",
            )
        }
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
    async fn a_rule_picked_from_what_can_be_matched_is_kept_and_words_alone_stay_a_wish() {
        let app = test_app().await;
        let db = &app.state.db;
        let session = crate::services::auth::create_session(db, &app.user_id)
            .await
            .unwrap();
        let session = Some(session.as_str());
        let phone = crate::notifications::outbox::tests::pair_phone(&app, "push-token").await;
        sqlx::query("UPDATE devices SET place_names_json = '[\"Home\",\"Work\"]' WHERE id = ?")
            .bind(&phone)
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO people (id, user_id, name, source) VALUES ('p-anna', ?, 'Anna', 'test')",
        )
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();

        // What the sheet offers to pick from.
        let (status, _) = call(&app, "GET", "/api/v1/rules/matchable", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, offered) = call(&app, "GET", "/api/v1/rules/matchable", session, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            offered["kinds"][0],
            json!({
                "kind": "place.arrived", "label": "Arriving at a place", "from": null,
                "fields": [{ "field": "place", "label": "Place", "values": ["Home", "Work"], "seen_lately": [] }],
                "person": false, "watch": false,
            })
        );
        let appointment = offered["kinds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|kind| kind["kind"] == "event.added")
            .unwrap();
        assert_eq!(appointment["fields"], json!([]));
        assert_eq!(appointment["person"], true);
        assert_eq!(
            offered["people"],
            json!([{ "id": "p-anna", "name": "Anna" }])
        );
        assert_eq!(offered["watches"], json!([]));

        // Picked: kept every time, named after what it matches when the
        // person gave no words of their own.
        let (status, rule) = call(
            &app,
            "POST",
            "/api/v1/rules",
            session,
            Some(json!({
                "effect": "always_tell",
                "match": { "kinds": ["place.arrived", "place.left"], "where": { "place": "home" } },
                "each_time": true, "even_in_quiet_hours": true,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(rule["text"], "Arriving at a place, Leaving a place: Home");
        assert_eq!(
            rule["match"],
            json!({
                "summary": "Every time: Arriving at a place, Leaving a place · Place: Home · At once, during quiet hours too",
                "each_time": true, "even_in_quiet_hours": true, "no_longer_there": false,
            })
        );
        // The same row the chat tool writes: the rule tier reads it.
        let stored: String =
            sqlx::query_scalar("SELECT match_json FROM attention_rules WHERE id = ?")
                .bind(rule["id"].as_str().unwrap())
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&stored).unwrap(),
            json!({ "kinds": ["place.arrived", "place.left"], "where": { "place": "Home" },
                    "each_time": true, "even_in_quiet_hours": true })
        );

        // With words of their own and a person; "every time" means nothing
        // for a rule that keeps things back.
        let (status, rule) = call(
            &app,
            "POST",
            "/api/v1/rules",
            session,
            Some(json!({
                "effect": "never_tell", "text": "  nothing new from Anna's calendar ",
                "match": { "kinds": ["event.added"], "person": "p-anna" }, "each_time": true,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(rule["text"], "nothing new from Anna's calendar");
        assert_eq!(
            rule["match"]["summary"],
            "Never: A new appointment · Person: Anna"
        );
        assert_eq!(rule["match"]["each_time"], false);

        // What cannot be matched is refused in plain words, nothing written.
        for refused in [
            json!({ "kinds": ["place.arrived"], "where": { "place": "Gym" } }),
            json!({ "kinds": ["weather.rain"] }),
            json!({ "kinds": [] }),
            json!("place.arrived"),
        ] {
            let (status, body) = call(
                &app,
                "POST",
                "/api/v1/rules",
                session,
                Some(json!({ "effect": "always_tell", "text": "x", "match": refused })),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
            assert_eq!(body["error"]["code"], "rule.match_invalid");
            let message = body["error"]["message"].as_str().unwrap();
            assert!(message.starts_with("Something you picked"), "{message}");
        }
        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/rules",
            session,
            Some(json!({ "effect": "shout", "match": { "kinds": ["place.arrived"] } })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "rule.invalid");

        // The old body still works and makes a rule in words only; `match:
        // null` is the same.
        for body in [
            json!({ "effect": "always_tell", "text": "mail from school" }),
            json!({ "effect": "always_tell", "text": "mail from the club", "match": null }),
        ] {
            let (status, rule) = call(&app, "POST", "/api/v1/rules", session, Some(body)).await;
            assert_eq!(status, StatusCode::CREATED);
            assert_eq!(rule["match"], Value::Null);
        }
        let (_, body) = call(&app, "GET", "/api/v1/rules", session, None).await;
        assert_eq!(body["rules"].as_array().unwrap().len(), 4);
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
