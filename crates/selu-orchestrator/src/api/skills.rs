//! A person's own skills: what each needs from them, and giving it.
//!
//! Every route is for any signed-in person and only ever touches what is
//! theirs: the skills they have, and the values only they can give. What
//! the whole Selu shares stays on the administrators' routes
//! (`/api/v1/agents/…`).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::Deserialize;
use serde_json::json;

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::services::skills::{self, CHECK_WAIT, FieldValue, SkillError, Viewer};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/skills", get(list))
        .route("/api/v1/skills/{id}", get(one))
        .route("/api/v1/skills/{id}/connection", put(save))
        .route(
            "/api/v1/skills/{id}/connection/{capability_id}/{name}",
            delete(remove),
        )
        .route("/api/v1/skills/{id}/check", post(check))
}

fn viewer(principal: &ApiPrincipal) -> Viewer<'_> {
    Viewer {
        user_id: &principal.user_id,
        language: &principal.language,
        is_admin: principal.is_admin,
    }
}

fn refused(principal: &ApiPrincipal, error: SkillError) -> Response {
    let language = principal.language.as_str();
    match error {
        SkillError::NotFound => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "skill.not_found",
            "This skill is not part of your Selu any more.",
            "Diesen Skill hat dein Selu nicht mehr.",
        ),
        SkillError::FieldNotFound => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "skill.field_not_found",
            "This skill no longer asks for that. Open it again to see what it needs.",
            "Danach fragt dieser Skill nicht mehr. Öffne ihn noch einmal, um zu sehen, was er braucht.",
        ),
        SkillError::ValueTooLong => json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "skill.value_too_long",
            "That is too long to save. Check what you entered.",
            "Das ist zu lang zum Speichern. Prüfe, was du eingetragen hast.",
        ),
        SkillError::Other(error) => {
            // The error never carries a value: the store reports where it
            // failed, not what it was given.
            tracing::error!("A person's skill could not be read or changed: {error:#}");
            internal_error()
        }
    }
}

/// `GET /api/v1/skills` — the caller's skills, each with what it needs from
/// them.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match skills::list(&state, viewer(&principal)).await {
        Ok(skills) => Json(json!({ "skills": skills })).into_response(),
        Err(error) => refused(&principal, SkillError::Other(error)),
    }
}

/// `GET /api/v1/skills/{id}` — one of the caller's skills.
async fn one(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match skills::get(&state, viewer(&principal), &id).await {
        Ok(skill) => Json(json!({ "skill": skill })).into_response(),
        Err(error) => refused(&principal, error),
    }
}

#[derive(Deserialize)]
struct SaveInput {
    #[serde(default)]
    values: Vec<FieldValue>,
}

/// `PUT /api/v1/skills/{id}/connection` — store what the caller typed for
/// one of their skills, try it, and say whether it worked.
async fn save(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<SaveInput>,
) -> Response {
    match skills::save(&state, viewer(&principal), &id, &input.values, CHECK_WAIT).await {
        Ok((skill, check)) => Json(json!({ "skill": skill, "check": check })).into_response(),
        Err(error) => refused(&principal, error),
    }
}

/// `DELETE /api/v1/skills/{id}/connection/{capability_id}/{name}` — take
/// away one value the caller stored.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path((id, capability_id, name)): Path<(String, String, String)>,
) -> Response {
    match skills::remove(&state, viewer(&principal), &id, &capability_id, &name).await {
        Ok(skill) => Json(json!({ "skill": skill })).into_response(),
        Err(error) => refused(&principal, error),
    }
}

/// `POST /api/v1/skills/{id}/check` — try the caller's sign-in again.
async fn check(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match skills::check(&state, viewer(&principal), &id, CHECK_WAIT).await {
        Ok((skill, check)) => Json(json!({ "skill": skill, "check": check })).into_response(),
        Err(error) => refused(&principal, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::manifest::{CredentialDeclaration, CredentialScope};
    use crate::proactive::test_support::{
        Fixture, TestApp, install_fixture, install_skill, test_app,
    };
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    /// A second person, who is not an administrator.
    async fn member(app: &TestApp, id: &str, language: &str) -> String {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, is_admin, language, timezone)
             VALUES (?, ?, ?, 'x', 0, ?, 'UTC')",
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(language)
        .execute(&app.state.db)
        .await
        .unwrap();
        crate::services::auth::create_session(&app.state.db, id)
            .await
            .unwrap()
    }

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
        let service = crate::api::skills::router()
            .merge(crate::api::sources::router())
            .with_state(app.state.clone());
        let response = service.oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Change the one capability of an installed fixture, as a new version
    /// of its package would.
    fn redeclare(
        app: &TestApp,
        fixture: &Fixture,
        change: impl FnOnce(&mut Vec<CredentialDeclaration>),
    ) {
        let mut skill = (**app.state.skills.load().get(&fixture.skill_id).unwrap()).clone();
        change(
            &mut skill
                .capability_manifests
                .get_mut(&fixture.capability_id)
                .unwrap()
                .credentials,
        );
        install_skill(app, skill);
    }

    fn declared(name: &str, scope: CredentialScope, required: bool) -> CredentialDeclaration {
        CredentialDeclaration {
            name: name.to_string(),
            scope,
            credential_type: "secret".to_string(),
            required,
            description: format!("About {name}"),
            label: String::new(),
        }
    }

    async fn stored(app: &TestApp, user_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM user_credentials WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_member_connects_a_skill_from_its_own_form_and_hears_whether_it_worked() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let tool = fixture.text("/watchers/0/tool");
        let key = fixture.declared_credential();
        // What the package recommends is allowed for everyone, as its set-up does.
        crate::permissions::tool_policy::set_global_policies(&app.state.db, &fixture.recommended())
            .await
            .unwrap();
        let session = member(&app, "annabell", "de").await;
        let base = format!("/api/v1/skills/{}", fixture.skill_id);

        // Nobody who is not signed in.
        let (status, _) = call(&app, "GET", "/api/v1/skills", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // The skill is hers to see, with what it needs from her — in German.
        let (status, body) = call(&app, "GET", "/api/v1/skills", Some(&session), None).await;
        assert_eq!(status, StatusCode::OK);
        let skill = &body["skills"][0];
        assert_eq!(skill["id"], fixture.skill_id.as_str());
        assert_eq!(skill["status"], "needs_you");
        assert!(skill["status_line"].as_str().unwrap().contains("von dir"));
        assert_eq!(skill["provider_ids"][0], fixture.provider_id.as_str());
        let field = &skill["fields"][0];
        assert_eq!(field["capability_id"], fixture.capability_id.as_str());
        assert_eq!(field["name"], key.as_str());
        // A package that only describes a field has the description as its name.
        assert_eq!(field["label"], "The key of your ledger");
        assert!(field["hint"].is_null());
        assert_eq!(field["required"], true);
        assert_eq!(field["secret"], true);
        assert_eq!(field["is_set"], false);

        // What I watch says which skill it is and that it is hers to connect.
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        let (_, watching) = call(&app, "GET", "/api/v1/watching", Some(&session), None).await;
        let provider = &watching["watching"][0]["provider"];
        assert_eq!(provider["skill"]["id"], fixture.skill_id.as_str());
        assert_eq!(provider["skill"]["status"], "needs_you");
        assert_eq!(provider["problem"]["code"], "not_set_up");
        assert!(
            provider["problem"]["message"]
                .as_str()
                .unwrap()
                .contains("verbindest")
        );

        // She fills it in; the sign-in is tried at once and it worked.
        fixture
            .fake
            .respond(&tool, serde_json::json!({ "bookings": [] }))
            .await;
        let values = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "  open-sesame  " }
        ] });
        let (status, body) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(values),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["check"]["outcome"], "worked");
        assert!(
            body["check"]["message"]
                .as_str()
                .unwrap()
                .contains("geklappt")
        );
        assert_eq!(body["skill"]["status"], "connected");
        assert_eq!(body["skill"]["fields"][0]["is_set"], true);
        assert!(
            body["skill"]["fields"][0]["set_at"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );
        // The value never comes back, and it is not readable where it is kept.
        assert!(!body.to_string().contains("open-sesame"));
        let kept: String = sqlx::query_scalar(
            "SELECT encrypted_value FROM user_credentials WHERE user_id = 'annabell'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert!(!kept.contains("open-sesame"));
        assert_eq!(
            app.state
                .credentials
                .get_user("annabell", &fixture.capability_id, &key)
                .await
                .unwrap()
                .as_deref(),
            Some("open-sesame")
        );
        // Hers alone: the other person on this Selu still has nothing.
        assert_eq!(stored(&app, &app.user_id).await, 0);
        // What the skill lets her Selu watch exists now.
        let (_, watching) = call(&app, "GET", "/api/v1/watching", Some(&session), None).await;
        assert_eq!(
            watching["watching"][0]["provider"]["skill"]["status"],
            "connected"
        );
        assert_eq!(
            watching["watching"][0]["items"].as_array().unwrap().len(),
            1
        );

        // A wrong value: the skill answers with an error, and that is said plainly.
        fixture.fake.fail_next(&tool, 1).await;
        let values = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "wrong" }
        ] });
        let (status, body) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(values),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["check"]["outcome"], "failed");
        assert!(
            body["check"]["message"]
                .as_str()
                .unwrap()
                .contains("nicht geklappt")
        );
        assert!(!body.to_string().contains("told to fail"));
        // The list remembers how the last look went.
        let (_, body) = call(&app, "GET", &base, Some(&session), None).await;
        assert_eq!(body["skill"]["check"]["outcome"], "failed");

        // Checking again changes nothing and tries once more.
        let (status, body) =
            call(&app, "POST", &format!("{base}/check"), Some(&session), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["check"]["outcome"], "worked");

        // A blank value leaves what is stored.
        let values = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "   " }
        ] });
        let (_, body) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(values),
        )
        .await;
        assert_eq!(body["skill"]["fields"][0]["is_set"], true);

        // Taking it away again.
        let (status, body) = call(
            &app,
            "DELETE",
            &format!("{base}/connection/{}/{key}", fixture.capability_id),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["skill"]["status"], "needs_you");
        assert_eq!(stored(&app, "annabell").await, 0);
    }

    #[tokio::test]
    async fn a_person_only_ever_writes_what_is_theirs_to_give() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let key = fixture.declared_credential();
        redeclare(&app, &fixture, |credentials| {
            credentials.push(declared("shared_key", CredentialScope::System, true));
            let mut address = declared("address", CredentialScope::User, false);
            address.credential_type = "text".to_string();
            address.label = "Address".to_string();
            credentials.push(address);
        });
        let session = member(&app, "annabell", "en").await;
        let base = format!("/api/v1/skills/{}", fixture.skill_id);
        let put = |capability: &str, name: &str| {
            serde_json::json!({ "values": [
                { "capability_id": capability, "name": name, "value": "secret-value" }
            ] })
        };

        // What the whole Selu shares is not among her fields…
        let (_, body) = call(&app, "GET", &base, Some(&session), None).await;
        let names: Vec<&str> = body["skill"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, [key.as_str(), "address"]);
        // …a named field has its description underneath and plain text is not hidden…
        let address = &body["skill"]["fields"][1];
        assert_eq!(address["label"], "Address");
        assert_eq!(address["hint"], "About address");
        assert_eq!(address["secret"], false);
        assert_eq!(address["required"], false);

        // …and she cannot write it, nor anything nobody declared, nor into
        // a part of another skill, nor into a skill that is not there.
        for (uri, body) in [
            (
                format!("{base}/connection"),
                put(&fixture.capability_id, "shared_key"),
            ),
            (
                format!("{base}/connection"),
                put(&fixture.capability_id, "made_up"),
            ),
            (format!("{base}/connection"), put("core:inbound", &key)),
        ] {
            let (status, answer) = call(&app, "PUT", &uri, Some(&session), Some(body)).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(answer["error"]["code"], "skill.field_not_found");
        }
        let (status, answer) = call(
            &app,
            "PUT",
            "/api/v1/skills/nothing-here/connection",
            Some(&session),
            Some(put(&fixture.capability_id, &key)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer["error"]["code"], "skill.not_found");
        // One refused field stops the whole form: nothing was stored.
        let both = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "mine" },
            { "capability_id": fixture.capability_id, "name": "shared_key", "value": "not mine" }
        ] });
        let (status, _) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(both),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &app,
            "DELETE",
            &format!("{base}/connection/{}/shared_key", fixture.capability_id),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(stored(&app, "annabell").await, 0);
        let shared: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM system_credentials")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(shared, 0);

        // Far too long is refused in plain words.
        let long = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "x".repeat(5000) }
        ] });
        let (status, answer) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(long),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(answer["error"]["code"], "skill.value_too_long");

        // Her part given, the skill waits for whoever looks after this Selu
        // — and she is told so, not shown a form she cannot use.
        let (status, body) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(put(&fixture.capability_id, &key)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["check"]["outcome"], "waiting");
        assert_eq!(body["skill"]["status"], "waiting");
        assert!(
            body["skill"]["status_line"]
                .as_str()
                .unwrap()
                .contains("looks after this Selu")
        );
        assert!(!body.to_string().contains("secret-value"));
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        let (_, watching) = call(&app, "GET", "/api/v1/watching", Some(&session), None).await;
        let provider = &watching["watching"][0]["provider"];
        assert_eq!(provider["skill"]["status"], "waiting");
        assert!(
            provider["problem"]["message"]
                .as_str()
                .unwrap()
                .contains("looks after this Selu")
        );

        // The administrator is told where to add it instead.
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let admin = crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap();
        app.state
            .credentials
            .set_user(&app.user_id, &fixture.capability_id, &key, "admins-own")
            .await
            .unwrap();
        let (_, body) = call(&app, "GET", &base, Some(&admin), None).await;
        assert_eq!(body["skill"]["status"], "waiting");
        assert!(
            body["skill"]["status_line"]
                .as_str()
                .unwrap()
                .contains("System → Skills")
        );
    }

    #[tokio::test]
    async fn a_skill_that_asks_nothing_and_one_with_nothing_to_try_say_so() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "plain").await;
        let key = fixture.declared_credential();
        let session = member(&app, "annabell", "en").await;
        let base = format!("/api/v1/skills/{}", fixture.skill_id);

        // It watches nothing, so there is nothing to try the value on.
        let values = serde_json::json!({ "values": [
            { "capability_id": fixture.capability_id, "name": key, "value": "pad" }
        ] });
        let (status, body) = call(
            &app,
            "PUT",
            &format!("{base}/connection"),
            Some(&session),
            Some(values),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["check"]["outcome"], "none");
        assert_eq!(body["skill"]["status"], "connected");
        assert_eq!(body["skill"]["can_check"], false);
        assert!(body["skill"]["check"].is_null());

        // With nothing declared it asks nothing of anyone.
        redeclare(&app, &fixture, Vec::clear);
        let (_, body) = call(&app, "GET", &base, Some(&session), None).await;
        assert_eq!(body["skill"]["status"], "nothing_needed");
        assert_eq!(body["skill"]["fields"].as_array().unwrap().len(), 0);
        // The Selu's own abilities are not a skill in this list.
        let (_, body) = call(&app, "GET", "/api/v1/skills", Some(&session), None).await;
        assert_eq!(body["skills"].as_array().unwrap().len(), 1);
    }
}
