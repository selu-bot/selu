//! Inbound doors: a user opens one, and things outside Selu post signals
//! through it with the door's token.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::auth::{ApiAdmin, ApiPrincipal, internal_error, json_error, json_error_in};
use crate::providers::inbound::{self, Door, DoorError, Outcome, Refusal};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/sources", post(create).get(list))
        .route("/api/v1/sources/{id}", delete(remove).patch(change))
        .route("/api/v1/sources/{id}/retry", post(retry))
        .route("/api/v1/watching", get(watching))
        .route("/api/v1/system/checks", get(failing_checks))
        .route("/api/v1/signals/inbound/{source_id}", post(receive))
}

#[derive(Deserialize)]
struct CreateInput {
    /// What to call it. Required for an inbound door; for a page or a feed
    /// its own title is used when this is left out.
    #[serde(default)]
    name: String,
    /// `inbound` (or nothing) opens an inbound door.
    mode: Option<String>,
    /// With an address this adds a page or a feed to watch instead.
    url: Option<String>,
    /// `feed` or `page`, only to insist; Selu sees for itself otherwise.
    kind: Option<String>,
}

#[derive(Serialize)]
struct CreatedResponse {
    source: Door,
    /// Shown this once; it cannot be read again.
    token: String,
    /// Where to post signals for this door.
    url: String,
}

#[derive(Serialize)]
struct ListResponse {
    sources: Vec<Door>,
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn door_url(state: &AppState, door_id: &str) -> String {
    format!(
        "{}/api/v1/signals/inbound/{door_id}",
        state.public_base_url()
    )
}

/// `POST /api/v1/sources` with `{"url": "…"}` — add a page or a feed to
/// watch, by hand. The answer is its row of "What I watch", which of the two
/// it is, and `already_watched`: whether it was being watched before, so
/// that nothing changed.
async fn add_watch(principal: &ApiPrincipal, state: &AppState, input: &CreateInput) -> Response {
    use crate::providers::core::watches::{self, AddError, Kind, NewWatch};

    let language = principal.language.as_str();
    let refused =
        |status, code, english, german| json_error_in(language, status, code, english, german);
    let kind = match input.kind.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(kind) => match Kind::parse(kind) {
            Some(kind) => Some(kind),
            None => {
                return refused(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "source.kind_unknown",
                    "This can be a page or a feed. Leave it out and I will see for myself.",
                    "Das kann eine Seite oder ein Feed sein. Lass es weg, dann schaue ich selbst nach.",
                );
            }
        },
    };
    let name = Some(input.name.trim()).filter(|name| !name.is_empty());
    let new = NewWatch {
        url: input.url.as_deref().unwrap_or_default(),
        name,
        kind,
        created_by: "user",
        start: true,
    };
    let added = match watches::add(&state.db, &principal.user_id, &new).await {
        Ok(Ok(added)) => added,
        Ok(Err(error)) => {
            let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
            return match error {
                AddError::BadAddress => refused(
                    unprocessable,
                    "source.address_invalid",
                    "That doesn't look like a web address. It should start with https://.",
                    "Das sieht nicht nach einer Webadresse aus. Sie sollte mit https:// beginnen.",
                ),
                AddError::NotPublic => refused(
                    unprocessable,
                    "source.address_not_public",
                    "I can only keep an eye on addresses on the public internet, not on ones in your home network.",
                    "Ich kann nur auf Adressen im öffentlichen Internet achten, nicht auf solche in deinem Heimnetz.",
                ),
                AddError::Unreachable => refused(
                    unprocessable,
                    "source.address_unreachable",
                    "I couldn't open that address. Check it and try again.",
                    "Ich konnte die Adresse nicht öffnen. Prüfe sie und versuche es noch einmal.",
                ),
                AddError::TooLarge => refused(
                    unprocessable,
                    "source.address_too_large",
                    "That page is too large for me to keep an eye on.",
                    "Diese Seite ist zu groß, um darauf zu achten.",
                ),
                AddError::NotAFeed => refused(
                    unprocessable,
                    "source.not_a_feed",
                    "There is no feed at that address. I can watch it as a page instead.",
                    "Unter dieser Adresse gibt es keinen Feed. Ich kann stattdessen auf die Seite achten.",
                ),
                AddError::TooMany => refused(
                    StatusCode::CONFLICT,
                    "source.too_many",
                    "You have reached the limit. Remove one you no longer need first.",
                    "Mehr geht gerade nicht. Entferne zuerst etwas, das du nicht mehr brauchst.",
                ),
            };
        }
        Err(e) => return failed("Could not add something to watch", e),
    };
    // Core sets how often to look before the row is shown.
    let now = chrono::Utc::now();
    let tz = crate::proactive::user_time_zone(&state.db, &principal.user_id).await;
    if let Err(e) =
        crate::proactive::watching::refresh(&state.db, &principal.user_id, tz, now).await
    {
        return failed("Could not set how often to look", e);
    }
    match crate::proactive::watching::item(&state.db, &added.watch.id, language, now).await {
        Ok(Some(item)) => {
            let status = if added.existed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (
                status,
                Json(json!({
                    "item": item,
                    "kind": added.watch.kind.as_str(),
                    "already_watched": added.already_watched,
                })),
            )
                .into_response()
        }
        Ok(None) => internal_error(),
        Err(e) => failed("Could not read what was added", e),
    }
}

/// `POST /api/v1/sources` — with `{"url": "…"}` add a page or a feed to
/// watch; with `{"name": "…"}` open an inbound door.
async fn create(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Json(input): Json<CreateInput>,
) -> Response {
    if input.url.is_some() {
        return add_watch(&principal, &state, &input).await;
    }
    if input.mode.as_deref().is_some_and(|mode| mode != "inbound") {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "source.mode_unsupported",
            "This kind of source cannot be added yet.",
            "So etwas lässt sich noch nicht hinzufügen.",
        );
    }
    match inbound::create_door(
        &state.db,
        &state.credentials,
        &principal.user_id,
        &input.name,
    )
    .await
    {
        Ok(Ok((door, token))) => {
            let url = door_url(&state, &door.id);
            (
                StatusCode::CREATED,
                Json(CreatedResponse {
                    source: door,
                    token,
                    url,
                }),
            )
                .into_response()
        }
        Ok(Err(DoorError::NameMissing)) => json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "source.name_missing",
            "Give it a name so you can tell it apart later.",
            "Gib dem Ganzen einen Namen, damit du es später wiedererkennst.",
        ),
        Ok(Err(DoorError::TooMany)) => json_error_in(
            &principal.language,
            StatusCode::CONFLICT,
            "source.too_many",
            "You have reached the limit. Remove one you no longer need first.",
            "Mehr geht gerade nicht. Entferne zuerst etwas, das du nicht mehr brauchst.",
        ),
        Err(e) => failed("Could not open an inbound door", e),
    }
}

/// `GET /api/v1/sources` — the caller's inbound doors.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    match inbound::list_doors(&state.db, &principal.user_id).await {
        Ok(sources) => Json(ListResponse { sources }).into_response(),
        Err(e) => failed("Could not list inbound doors", e),
    }
}

/// `DELETE /api/v1/sources/{id}` — close a door, or take away a page or a
/// feed. A page or feed — watched or only suggested — leaves the list and
/// is kept as declined, so the Selu does not suggest that address again by
/// itself; asking for it starts it again. What a skill or a device lets the Selu
/// watch cannot be removed, only stopped.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    use crate::providers::core::watches;
    let gone = || {
        json_error_in(
            &principal.language,
            StatusCode::NOT_FOUND,
            "source.not_found",
            "This is no longer there.",
            "Das gibt es nicht mehr.",
        )
    };
    match watches::get(&state.db, &principal.user_id, &id).await {
        // Already said no to: for the user it is gone.
        Ok(Some(watch)) if watch.declined => return gone(),
        Ok(Some(watch)) if watch.is_suggestion() => {
            return match watches::decline(&state.db, &principal.user_id, &id, chrono::Utc::now())
                .await
            {
                Ok(true) => StatusCode::NO_CONTENT.into_response(),
                Ok(false) => gone(),
                Err(e) => failed("Could not put a suggestion aside", e),
            };
        }
        Ok(Some(_)) => {
            return match watches::remove(
                &state.db,
                &principal.user_id,
                &id,
                false,
                chrono::Utc::now(),
            )
            .await
            {
                Ok(true) => StatusCode::NO_CONTENT.into_response(),
                Ok(false) => gone(),
                Err(e) => failed("Could not remove what was watched", e),
            };
        }
        Ok(None) => {}
        Err(e) => return failed("Could not read what is watched", e),
    }
    match inbound::delete_door(&state.db, &state.credentials, &principal.user_id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) if owns_source(&state, &principal.user_id, &id).await => json_error_in(
            &principal.language,
            StatusCode::CONFLICT,
            "source.cannot_remove",
            "This comes with something you connected, so it can't be removed here. You can stop it instead.",
            "Das gehört zu etwas, das du verbunden hast, und lässt sich hier nicht entfernen. Du kannst es stattdessen anhalten.",
        ),
        Ok(false) => gone(),
        Err(e) => failed("Could not close the inbound door", e),
    }
}

async fn owns_source(state: &AppState, user_id: &str, source_id: &str) -> bool {
    matches!(
        crate::providers::registry::get_source(&state.db, source_id).await,
        Ok(Some(source)) if source.user_id == user_id
    )
}

/// `GET /api/v1/watching` — "What I watch": what the caller's Selu keeps an
/// eye on, how often and why. A window, not a control panel.
async fn watching(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    let mut list =
        match crate::proactive::watching::list(&state.db, &principal.user_id, chrono::Utc::now())
            .await
        {
            Ok(list) => list,
            Err(e) => return failed("Could not list what is watched", e),
        };
    // Which skill a group comes with, so the list can lead to connecting it.
    let viewer = crate::services::skills::Viewer {
        user_id: &principal.user_id,
        language: &principal.language,
        is_admin: principal.is_admin,
    };
    match crate::services::skills::annotate_watching(&state, viewer, &mut list).await {
        Ok(()) => Json(list).into_response(),
        Err(e) => failed("Could not say which skills are watched through", e),
    }
}

#[derive(Deserialize)]
struct ChangeInput {
    /// `true`: stop watching this. `false`: start again.
    stopped: Option<bool>,
    only_on_my_machine: Option<bool>,
}

/// `PATCH /api/v1/sources/{id}` — the user's veto, and "only on my machine".
async fn change(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<ChangeInput>,
) -> Response {
    let change = crate::proactive::watching::SourceChange {
        stopped: input.stopped,
        only_on_my_machine: input.only_on_my_machine,
    };
    match crate::proactive::watching::change_source(
        &state.db,
        &principal.user_id,
        &id,
        change,
        chrono::Utc::now(),
    )
    .await
    {
        Ok(Some(item)) => {
            // What is held open for this user follows at once, not with the
            // next tick: something that was stopped is let go now.
            let now = chrono::Utc::now();
            let tz = crate::proactive::user_time_zone(&state.db, &principal.user_id).await;
            let followed =
                match crate::proactive::watching::refresh(&state.db, &principal.user_id, tz, now)
                    .await
                {
                    Ok(()) => crate::providers::listen::supervise(&state).await,
                    Err(error) => Err(error),
                };
            if let Err(error) = followed {
                tracing::error!("Could not follow a change to what is watched: {error:#}");
            }
            let item = crate::proactive::watching::item(&state.db, &id, &principal.language, now)
                .await
                .ok()
                .flatten()
                .unwrap_or(item);
            Json(json!({ "item": item })).into_response()
        }
        Ok(None) => not_there(&principal.language),
        Err(e) => failed("Could not change what is watched", e),
    }
}

/// The row is not there, or not this person's.
fn not_there(language: &str) -> Response {
    json_error_in(
        language,
        StatusCode::NOT_FOUND,
        "source.not_found",
        "This is no longer there.",
        "Das gibt es nicht mehr.",
    )
}

/// How long "try again" waits for the look before it answers. A look that
/// takes longer goes on by itself and shows on the row as still trying.
const RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// `POST /api/v1/sources/{id}/retry` — "Try again" on something that could
/// not be read: the rest is over and it is looked at once now. Answers with
/// the row as it is then: without the problem, with it, or still trying.
async fn retry(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    use crate::providers::watch::{self, TryAgain};
    match watch::try_again(&state, &principal.user_id, &id, RETRY_WAIT).await {
        Ok(TryAgain::Looked) => {
            match crate::proactive::watching::item(
                &state.db,
                &id,
                &principal.language,
                chrono::Utc::now(),
            )
            .await
            {
                Ok(Some(item)) => Json(json!({ "item": item })).into_response(),
                Ok(None) => not_there(&principal.language),
                Err(e) => failed("Could not read a row after trying again", e),
            }
        }
        Ok(TryAgain::Gone) => not_there(&principal.language),
        Ok(TryAgain::NotPossible) => json_error_in(
            &principal.language,
            StatusCode::CONFLICT,
            "source.cannot_retry",
            "Trying again won't help here. Have a look at what this row says is needed.",
            "Noch einmal versuchen hilft hier nicht. Schau, was laut dieser Zeile gebraucht wird.",
        ),
        Err(e) => failed("Could not try again", e),
    }
}

/// `GET /api/v1/system/checks` — for administrators: what anyone's Selu
/// could not read last time it looked, and which case it was.
async fn failing_checks(admin: ApiAdmin, State(state): State<AppState>) -> Response {
    match crate::proactive::watching::failing_checks(
        &state.db,
        &admin.0.language,
        chrono::Utc::now(),
    )
    .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => failed("Could not list the checks that failed", e),
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

fn not_allowed() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "signal.not_allowed",
        "This address or its token is not right.",
    )
}

fn invalid(code: &'static str) -> Response {
    let message = match code {
        "signal.kind_missing" => "Say what kind of thing this is in `kind`.",
        "signal.kind_invalid" => {
            "`kind` may only have small letters, digits, dots, dashes and underscores."
        }
        "signal.kind_reserved" => "This `kind` is one Selu uses itself. Pick another name.",
        "signal.title_missing" => "Give it a short `title` of up to 200 characters.",
        "signal.occurred_at_invalid" => {
            "`occurred_at` must be a date and time like 2026-12-14T09:30:00Z."
        }
        "signal.payload_too_large" => "`payload` is too large. Keep it under 16 KB.",
        _ => "This could not be read. Check the fields and try again.",
    };
    json_error(StatusCode::UNPROCESSABLE_ENTITY, code, message)
}

/// `POST /api/v1/signals/inbound/{source_id}` with the door's token as a
/// bearer token and one signal as the body.
async fn receive(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return not_allowed();
    };
    match inbound::accept(
        &state.db,
        &state.credentials,
        &state.door_limiter,
        &source_id,
        token,
        &body,
    )
    .await
    {
        Ok(Ok(Outcome::Accepted { signal_id })) => (
            StatusCode::ACCEPTED,
            Json(json!({ "signal_id": signal_id, "status": "accepted" })),
        )
            .into_response(),
        Ok(Ok(Outcome::Duplicate)) => {
            Json(json!({ "signal_id": null, "status": "duplicate" })).into_response()
        }
        Ok(Ok(Outcome::Paused)) => {
            Json(json!({ "signal_id": null, "status": "paused" })).into_response()
        }
        Ok(Err(Refusal::NotAllowed)) => not_allowed(),
        Ok(Err(Refusal::TooMany { retry_after_secs })) => {
            let mut response = json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "signal.too_many",
                "That is a lot at once. Try again later.",
            );
            if let Ok(value) = retry_after_secs.to_string().parse() {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Ok(Err(Refusal::Invalid(code))) => invalid(code),
        Err(e) => failed("Could not take the inbound signal", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bearer_token_is_read_from_the_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "bearer  abc ".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer ".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
    }

    /// "Try again" over HTTP, and the list of what could not be read for
    /// whoever looks after this Selu.
    #[tokio::test]
    async fn trying_again_is_the_owners_and_the_failed_checks_are_the_administrators() {
        use crate::proactive::test_support::{install_fixture, test_app};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        fixture.set_up(&app).await;
        let tool = fixture.text("/watchers/0/tool");
        fixture.fake.respond(&tool, json!({ "bookings": [] })).await;
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        let source_id = fixture
            .source_id(&app, &fixture.text("/watchers/0/id"))
            .await
            .unwrap();
        let db = &app.state.db;
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, is_admin) VALUES ('other', 'other', 'Other', 'x', 0)")
            .execute(db)
            .await
            .unwrap();
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(db)
            .await
            .unwrap();
        let mine = crate::services::auth::create_session(db, &app.user_id)
            .await
            .unwrap();
        let theirs = crate::services::auth::create_session(db, "other")
            .await
            .unwrap();
        let service = router().with_state(app.state.clone());
        let call = |method: &'static str, uri: String, session: Option<String>| {
            let service = service.clone();
            async move {
                let mut request = axum::http::Request::builder().method(method).uri(uri);
                if let Some(session) = session {
                    request = request.header(
                        "cookie",
                        format!("{}={session}", crate::services::auth::SESSION_COOKIE),
                    );
                }
                let response = service
                    .oneshot(request.body(axum::body::Body::empty()).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        let retry = format!("/api/v1/sources/{source_id}/retry");

        // It rests after three failed looks.
        fixture.fake.fail_next(&tool, 3).await;
        for _ in 0..3 {
            crate::providers::watch::poll(&app.state, &source_id, chrono::Utc::now())
                .await
                .unwrap();
        }

        let (status, _) = call("POST", retry.clone(), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = call("POST", retry.clone(), Some(theirs.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "source.not_found");

        // Only an administrator sees which case it was — and never the text.
        let (status, _) = call("GET", "/api/v1/system/checks".into(), Some(theirs)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = call("GET", "/api/v1/system/checks".into(), Some(mine.clone())).await;
        assert_eq!(status, StatusCode::OK);
        let check = &body["checks"][0];
        let mut keys: Vec<&str> = check
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "cause",
                "code",
                "failed_count",
                "first_failed_at",
                "id",
                "in_a_row",
                "last_failed_at",
                "last_ok_at",
                "name",
                "next_try_at",
                "person",
                "provider",
                "resting_until",
                "tool",
                "watch"
            ]
        );
        assert_eq!(check["cause"], "tool_error");
        assert_eq!(check["failed_count"], 3);
        assert!(check["resting_until"].is_string());
        assert!(!body.to_string().contains("told to fail"));
        // The person's own row has the sentence and none of that.
        let (_, list) = call("GET", "/api/v1/watching".into(), Some(mine.clone())).await;
        let problem = &list["watching"][0]["items"][0]["problem"];
        let mut keys: Vec<&str> = problem
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "can_retry",
                "code",
                "message",
                "next_try_at",
                "retrying",
                "since"
            ]
        );

        // The owner tries again: it is looked at now and the row comes back well.
        let (status, body) = call("POST", retry.clone(), Some(mine.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["item"]["id"], source_id);
        assert!(body["item"]["problem"].is_null(), "{body}");
        assert_eq!(body["item"]["state"], "watching");
        let (_, body) = call("GET", "/api/v1/system/checks".into(), Some(mine.clone())).await;
        assert_eq!(body["checks"], json!([]));

        // Something the person stopped is not tried.
        sqlx::query("UPDATE sources SET stopped_by_user = 1 WHERE id = ?")
            .bind(&source_id)
            .execute(db)
            .await
            .unwrap();
        let (status, body) = call("POST", retry, Some(mine)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "source.cannot_retry");
    }

    /// "What I watch" over HTTP: the list, the veto and "only on my
    /// machine", each only for the person it belongs to.
    #[tokio::test]
    async fn the_watch_list_can_be_read_and_changed_by_its_owner_only() {
        use crate::proactive::test_support::{install_fixture, test_app};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        fixture.set_up(&app).await;
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        let source_id = fixture
            .source_id(&app, &fixture.text("/watchers/0/id"))
            .await
            .unwrap();
        let db = &app.state.db;
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash) VALUES ('other', 'other', 'Other', 'x')")
            .execute(db)
            .await
            .unwrap();
        let mine = crate::services::auth::create_session(db, &app.user_id)
            .await
            .unwrap();
        let theirs = crate::services::auth::create_session(db, "other")
            .await
            .unwrap();
        let service = router().with_state(app.state.clone());
        let call =
            |method: &'static str, uri: String, session: Option<String>, body: Option<Value>| {
                let service = service.clone();
                async move {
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
                    let response = service.oneshot(request.body(body).unwrap()).await.unwrap();
                    let status = response.status();
                    let bytes = response.into_body().collect().await.unwrap().to_bytes();
                    (
                        status,
                        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                    )
                }
            };

        let (status, _) = call("GET", "/api/v1/watching".into(), None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = call("GET", "/api/v1/watching".into(), Some(mine.clone()), None).await;
        assert_eq!(status, StatusCode::OK);
        let group = &body["watching"][0];
        let mut keys: Vec<&str> = group["provider"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "declared",
                "id",
                "name",
                "needs_newer_selu",
                "origin",
                "problem",
                "problems",
                "skill",
                "status"
            ]
        );
        assert_eq!(group["provider"]["origin"], "skill");
        let item = &group["items"][0];
        let mut keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "added_by",
                "added_by_selu",
                "address",
                "arrives",
                "every_seconds",
                "how_often",
                "id",
                "last_checked_at",
                "live",
                "name",
                "only_on_my_machine",
                "pace",
                "problem",
                "reason",
                "removable",
                "state",
                "stopped_by_user",
                "very_busy"
            ]
        );
        assert_eq!(item["id"], source_id.as_str());
        assert_eq!(item["arrives"], "polled");

        let uri = format!("/api/v1/sources/{source_id}");
        let (status, body) = call(
            "PATCH",
            uri.clone(),
            Some(mine.clone()),
            Some(json!({ "stopped": true, "only_on_my_machine": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["item"]["state"], "stopped");
        assert_eq!(body["item"]["stopped_by_user"], true);
        assert_eq!(body["item"]["only_on_my_machine"], true);
        let (_, body) = call(
            "PATCH",
            uri.clone(),
            Some(mine),
            Some(json!({ "stopped": false })),
        )
        .await;
        assert_eq!(body["item"]["stopped_by_user"], false);
        assert_eq!(body["item"]["only_on_my_machine"], true);

        // Someone else sees the skill, nothing of this user's, and cannot change it.
        let (_, body) = call("GET", "/api/v1/watching".into(), Some(theirs.clone()), None).await;
        assert_eq!(body["watching"][0]["items"], json!([]));
        let (status, body) =
            call("PATCH", uri, Some(theirs), Some(json!({ "stopped": true }))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "source.not_found");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty())
        );
    }
    /// Adding a page or a feed by hand, and taking it away again.
    #[tokio::test]
    async fn a_page_or_feed_can_be_added_by_hand_and_removed_by_its_owner_only() {
        use crate::proactive::test_support::{install_fixture, test_app};
        use crate::providers::core::fetch::tests::{Page, StandInSite};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let app = test_app().await;
        let db = &app.state.db;
        let site = StandInSite::start().await;
        site.serve(
            "/feed.xml",
            Page::xml(crate::providers::core::feed::tests::RSS),
        )
        .await;
        site.serve(
            "/page",
            Page::html("<title>Opening hours</title><p>Closed on Mondays</p>"),
        )
        .await;
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, language) VALUES ('other', 'other', 'Other', 'x', 'de')")
            .execute(db)
            .await
            .unwrap();
        let mine = crate::services::auth::create_session(db, &app.user_id)
            .await
            .unwrap();
        let theirs = crate::services::auth::create_session(db, "other")
            .await
            .unwrap();
        let service = router().with_state(app.state.clone());
        let call = |method: &'static str, uri: String, session: String, body: Option<Value>| {
            let service = service.clone();
            async move {
                let mut request = axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(
                        "cookie",
                        format!("{}={session}", crate::services::auth::SESSION_COOKIE),
                    );
                let body = match body {
                    Some(body) => {
                        request = request.header("content-type", "application/json");
                        axum::body::Body::from(body.to_string())
                    }
                    None => axum::body::Body::empty(),
                };
                let response = service.oneshot(request.body(body).unwrap()).await.unwrap();
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        let post = |session: &str, body: Value| {
            call(
                "POST",
                "/api/v1/sources".to_string(),
                session.to_string(),
                Some(body),
            )
        };

        // A feed is recognised; the row comes back as "What I watch" shows it.
        let (status, body) = post(&mine, json!({ "url": site.url("/feed.xml") })).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["already_watched"], false);
        assert_eq!(body["kind"], "feed");
        assert_eq!(body["item"]["name"], "Harbour & Tide News");
        assert_eq!(body["item"]["added_by"], "user");
        assert_eq!(body["item"]["added_by_selu"], false);
        assert_eq!(body["item"]["removable"], true);
        assert_eq!(body["item"]["address"], site.url("/feed.xml").as_str());
        assert_eq!(body["item"]["state"], "watching");
        assert_eq!(body["item"]["arrives"], "polled");
        let feed_id = body["item"]["id"].as_str().unwrap().to_string();

        // A page, with a name of the user's own; the same address twice is one.
        let (status, body) = post(
            &mine,
            json!({ "url": site.url("/page"), "name": "  Bakery hours " }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["kind"], "page");
        assert_eq!(body["item"]["name"], "Bakery hours");
        let page_id = body["item"]["id"].as_str().unwrap().to_string();
        let (status, body) = post(&mine, json!({ "url": site.url("/page") })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["item"]["id"], page_id.as_str());
        // The answer itself says that nothing changed.
        assert_eq!(body["already_watched"], true);

        // What cannot be watched is said plainly, in the user's language.
        for (input, code) in [
            (json!({ "url": "not an address" }), "source.address_invalid"),
            (
                json!({ "url": "http://192.168.1.1/" }),
                "source.address_not_public",
            ),
            (
                json!({ "url": site.url("/missing") }),
                "source.address_unreachable",
            ),
            (
                json!({ "url": site.url("/page"), "kind": "feed", "name": "x" }),
                // The address is a page: asked for as a feed it is refused.
                "source.not_a_feed",
            ),
            (
                json!({ "url": site.url("/page"), "kind": "podcast" }),
                "source.kind_unknown",
            ),
        ] {
            let (status, body) = post(&theirs, input).await;
            assert_eq!(body["error"]["code"], code);
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(
                body["error"]["message"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty()
                        && !message.contains("192.168")
                        && !message.contains("error"))
            );
        }
        let (_, german) = post(&theirs, json!({ "url": "http://192.168.1.1/" })).await;
        assert!(
            german["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Heimnetz")
        );
        let (_, english) = post(&mine, json!({ "url": "http://192.168.1.1/" })).await;
        assert!(
            english["error"]["message"]
                .as_str()
                .unwrap()
                .contains("home network")
        );

        // Opening an inbound door still works as before.
        let (status, body) = post(&mine, json!({ "name": "My script" })).await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(body["token"].as_str().is_some());
        let door_id = body["source"]["id"].as_str().unwrap().to_string();

        // Only the owner removes; what a skill declared is stopped, not removed.
        let delete = |session: &str, id: &str| {
            call(
                "DELETE",
                format!("/api/v1/sources/{id}"),
                session.to_string(),
                None,
            )
        };
        let (status, body) = delete(&theirs, &feed_id).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "source.not_found");
        let (status, _) = delete(&mine, &feed_id).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = delete(&mine, &feed_id).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = delete(&mine, &door_id).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // "No thanks" to something the Selu suggested: it leaves the list
        // but is kept, so the Selu does not come up with it again.
        site.serve(
            "/later",
            Page::html("<title>Later</title><p>Not yet on sale</p>"),
        )
        .await;
        let suggested = crate::providers::core::watches::add(
            db,
            &app.user_id,
            &crate::providers::core::watches::NewWatch {
                url: &site.url("/later"),
                name: Some("Tickets"),
                kind: None,
                created_by: "selu",
                start: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
        let suggested_id = suggested.watch.id.clone();
        let (status, _) = delete(&mine, &suggested_id).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let declined_at: Option<String> =
            sqlx::query_scalar("SELECT declined_at FROM sources WHERE id = ?")
                .bind(&suggested_id)
                .fetch_one(db)
                .await
                .unwrap();
        assert!(declined_at.is_some(), "kept as declined, not deleted");
        let (_, list) = call("GET", "/api/v1/watching".into(), mine.clone(), None).await;
        assert!(!list.to_string().contains(&suggested_id));
        // For the user it is gone.
        let (status, _) = delete(&mine, &suggested_id).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Asked for by hand after all, it is an ordinary watch of the user's.
        let (status, body) = post(&mine, json!({ "url": site.url("/later") })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["already_watched"], false);
        assert_eq!(body["item"]["id"], suggested_id.as_str());
        assert_eq!(body["item"]["state"], "watching");
        assert_eq!(body["item"]["added_by"], "user");
        let (_, list) = call("GET", "/api/v1/watching".into(), mine.clone(), None).await;
        assert!(list.to_string().contains(&suggested_id));

        let fixture = install_fixture(&app, "ledger").await;
        fixture.set_up(&app).await;
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        let declared = fixture
            .source_id(&app, &fixture.text("/watchers/0/id"))
            .await
            .unwrap();
        let (status, body) = delete(&mine, &declared).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "source.cannot_remove");

        let (_, list) = call("GET", "/api/v1/watching".into(), mine, None).await;
        let ids: Vec<&str> = list["watching"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["items"].as_array().unwrap())
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert!(ids.contains(&page_id.as_str()) && ids.contains(&declared.as_str()));
        assert!(!ids.contains(&feed_id.as_str()));
    }
}
