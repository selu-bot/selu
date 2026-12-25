//! Cards: what the Selu noticed on its own, for every client.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::proactive::cards::{self, Card, UserState};
use crate::services::cards::{self as card_service, CardError};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cards", get(list))
        .route("/api/v1/cards/{id}", get(read).delete(remove))
        .route("/api/v1/cards/{id}/state", post(set_state))
        .route("/api/v1/cards/{id}/feedback", post(give_feedback))
        .route(
            "/api/v1/cards/{id}/actions/{action_id}",
            post(perform_action),
        )
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

#[derive(Serialize)]
struct CardListResponse {
    cards: Vec<Card>,
    /// Where the events stream stood when the list was read: open
    /// `/api/v1/events?after=<event_cursor>` to hear of every later change.
    event_cursor: i64,
}

#[derive(Deserialize)]
struct StateInput {
    state: String,
    /// For `snoozed`: when the card comes back, RFC 3339.
    until: Option<String>,
    /// For `snoozed`, instead of `until`: how many minutes from now.
    for_minutes: Option<i64>,
}

#[derive(Deserialize)]
struct ActionInput {
    /// Where the button was pressed.
    via: Option<String>,
    /// With a yes: the person's own wording for questions on this card
    /// that have a draft, by approval id.
    #[serde(default)]
    drafts: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
struct FeedbackInput {
    feedback: String,
}

/// The plain-language answer for something that could not be done.
fn refused(language: &str, error: CardError) -> Response {
    match error {
        CardError::NotFound => not_found(language),
        CardError::UnknownAction => json_error_in(
            language,
            StatusCode::NOT_FOUND,
            "card.action_unknown",
            "This card no longer offers that.",
            "Das bietet diese Karte nicht mehr an.",
        ),
        CardError::NotOpen => json_error_in(
            language,
            StatusCode::CONFLICT,
            "card.not_open",
            "This card has already been dealt with.",
            "Diese Karte ist schon erledigt.",
        ),
        CardError::Busy => json_error_in(
            language,
            StatusCode::CONFLICT,
            "conversation.run_in_progress",
            "Your Selu is still busy with something. Try again in a moment.",
            "Dein Selu ist noch mit etwas beschäftigt. Versuch es gleich noch einmal.",
        ),
        CardError::BadSnooze => json_error_in(
            language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.snooze_invalid",
            "Pick a time in the next 30 days for the card to come back.",
            "Wähle einen Zeitpunkt in den nächsten 30 Tagen, zu dem die Karte wiederkommen soll.",
        ),
        CardError::BadDraft(refusal) => {
            use crate::permissions::approvals::DraftRefused;
            match refusal {
                DraftRefused::NotEditable => json_error_in(
                    language,
                    StatusCode::CONFLICT,
                    "card.draft_not_editable",
                    "This text can no longer be changed. Look at the card again.",
                    "Dieser Text lässt sich nicht mehr ändern. Schau dir die Karte noch einmal an.",
                ),
                DraftRefused::Empty => json_error_in(
                    language,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "card.draft_empty",
                    "There is nothing to send. Write something, or choose Not now.",
                    "Da steht nichts zum Senden. Schreib etwas oder wähle Jetzt nicht.",
                ),
                DraftRefused::TooLong => json_error_in(
                    language,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "card.draft_too_long",
                    "That is too long to send. Make it shorter.",
                    "Das ist zu lang zum Senden. Kürze es etwas.",
                ),
            }
        }
        CardError::Internal(error) => failed("Could not update the card", error),
    }
}

fn failed(context: &'static str, error: anyhow::Error) -> Response {
    tracing::error!("{context}: {error:#}");
    internal_error()
}

fn not_found(language: &str) -> Response {
    json_error_in(
        language,
        StatusCode::NOT_FOUND,
        "card.not_found",
        "This card is no longer there.",
        "Diese Karte gibt es nicht mehr.",
    )
}

/// `DELETE /api/v1/cards/{id}` — remove one of the caller's cards for good:
/// the card, its place in the Selu chat and what was stored to notify
/// about it. A question that waited on it is closed unanswered. Entries of
/// "What I did" about it stay and no longer say what it was. Answers 204;
/// every client hears `card.removed`.
async fn remove(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match crate::activity::retention::remove_card(&state, &principal.user_id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(&principal.language),
        Err(error) => failed("Could not remove the card", error),
    }
}

/// `GET /api/v1/cards?status=open|all|<state>[,<state>…]` — newest first.
async fn list(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let Some(states) = cards::parse_status_filter(query.status.as_deref()) else {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.status_unknown",
            "That is not a way to filter cards.",
            "So lassen sich Karten nicht filtern.",
        );
    };
    // The cursor first: a card that arrives while the list is read is then
    // also on the stream, never lost between the two.
    let event_cursor = match sqlx::query_scalar!(
        r#"SELECT MAX(id) as "cursor?: i64" FROM conversation_events WHERE user_id = ?"#,
        principal.user_id
    )
    .fetch_one(&state.db)
    .await
    {
        Ok(cursor) => cursor.unwrap_or(0),
        Err(e) => return failed("Could not read the events cursor", e.into()),
    };
    match cards::list(&state.db, &principal.user_id, &states, 100).await {
        Ok(cards) => Json(CardListResponse {
            cards,
            event_cursor,
        })
        .into_response(),
        Err(e) => failed("Could not list cards", e),
    }
}

/// `GET /api/v1/cards/{id}` — one card of the caller's, in whatever state
/// it is. What a phone asks for when a notification was too big to carry
/// its card.
async fn read(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
) -> Response {
    match cards::get(&state.db, &principal.user_id, &card_id).await {
        Ok(Some(card)) => Json(card).into_response(),
        Ok(None) => not_found(&principal.language),
        Err(e) => failed("Could not read the card", e),
    }
}

/// `POST /api/v1/cards/{id}/state` with `{"state": "seen"|"opened"|"dismissed"}`,
/// `{"state": "snoozed", "until": "<RFC 3339>"}` or
/// `{"state": "snoozed", "for_minutes": 60}`.
async fn set_state(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(input): Json<StateInput>,
) -> Response {
    let result = if input.state == "snoozed" {
        let until = input
            .until
            .as_deref()
            .and_then(|until| chrono::DateTime::parse_from_rfc3339(until.trim()).ok())
            .map(|until| until.with_timezone(&chrono::Utc))
            // A button on a notification cannot know the time it will be
            // pressed at, so it says how long instead.
            .or_else(|| {
                let minutes = input.for_minutes.filter(|minutes| *minutes > 0)?;
                chrono::Utc::now().checked_add_signed(chrono::Duration::try_minutes(minutes)?)
            });
        card_service::snooze(
            &state,
            &principal.user_id,
            &card_id,
            until,
            chrono::Utc::now(),
        )
        .await
    } else {
        let Some(new_state) = UserState::parse(&input.state) else {
            return json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "card.state_unknown",
                "That cannot be done with a card.",
                "Das geht mit einer Karte nicht.",
            );
        };
        card_service::set_state(&state, &principal.user_id, &card_id, new_state).await
    };
    match result {
        Ok(card) => Json(card).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}

/// `POST /api/v1/cards/{id}/feedback` with
/// `{"feedback": "useful"|"not_useful"|"less_like_this"|"more_like_this"}`.
async fn give_feedback(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(card_id): Path<String>,
    Json(input): Json<FeedbackInput>,
) -> Response {
    if !cards::FEEDBACK.contains(&input.feedback.as_str()) {
        return json_error_in(
            &principal.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "card.feedback_unknown",
            "That is not something you can say about a card.",
            "Das kann man zu einer Karte nicht sagen.",
        );
    }
    match card_service::give_feedback(&state, &principal.user_id, &card_id, &input.feedback).await {
        Ok(card) => Json(card).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}

/// `POST /api/v1/cards/{id}/actions/{action_id}` — use one of the card's
/// buttons. Answers with the card, the Selu chat's id and, when the Selu
/// carries the action out, the run to follow on the events stream.
///
/// The body is optional. `{"via": "notification"}` says the button was
/// pressed on a notification, `{"via": "web"}` in the browser; anything
/// else counts as pressed in the app.
async fn perform_action(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path((card_id, action_id)): Path<(String, String)>,
    input: Option<Json<ActionInput>>,
) -> Response {
    let (via, drafts) = match input {
        Some(Json(input)) => (input.via, input.drafts.into_iter().collect::<Vec<_>>()),
        None => (None, Vec::new()),
    };
    let via = match via.as_deref() {
        Some("notification") => "notification",
        Some("web") => "web",
        _ => "app",
    };
    match card_service::perform_action_with(
        &state,
        &principal.user_id,
        &card_id,
        &action_id,
        via,
        &drafts,
    )
    .await
    {
        Ok(done) => Json(done).into_response(),
        Err(error) => refused(&principal.language, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{self, NewDevice};
    use crate::notifications::outbox::tests::proposal;
    use crate::proactive::test_support::test_app;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    /// What a phone does from a notification: fetch the card it could not
    /// carry, and put it away for a while without knowing the time.
    #[tokio::test]
    async fn a_phone_reads_one_card_with_its_own_token_and_snoozes_it_for_a_while() {
        let app = test_app().await;
        let db = &app.state.db;
        let card = cards::insert(
            db,
            &app.user_id,
            &proposal("Two things at 10:30", 60),
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap();
        let phone = registry::register(
            db,
            &app.state.credentials,
            &app.user_id,
            NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash) VALUES ('other', 'other', 'Other', 'x')")
            .execute(db)
            .await
            .unwrap();
        let theirs = crate::services::auth::create_session(db, "other")
            .await
            .unwrap();
        let service = router().with_state(app.state.clone());
        let call = |method: &'static str,
                    uri: String,
                    auth: Option<(&'static str, String)>,
                    body: Option<Value>| {
            let service = service.clone();
            async move {
                let mut request = axum::http::Request::builder().method(method).uri(uri);
                if let Some((header, value)) = auth {
                    request = request.header(header, value);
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
        let token = || Some(("authorization", format!("Bearer {}", phone.device_token)));
        let path = format!("/api/v1/cards/{}", card.id);

        let (status, body) = call("GET", path.clone(), token(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::to_value(&card).unwrap());
        // Nobody, and nobody else, reads it.
        assert_eq!(
            call("GET", path.clone(), None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let other = Some((
            "cookie",
            format!("{}={theirs}", crate::services::auth::SESSION_COOKIE),
        ));
        assert_eq!(
            call("GET", path.clone(), other, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call("GET", "/api/v1/cards/nothing".into(), token(), None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        let before = chrono::Utc::now();
        let (status, body) = call(
            "POST",
            format!("{path}/state"),
            token(),
            Some(json!({ "state": "snoozed", "for_minutes": 60 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let until = chrono::DateTime::parse_from_rfc3339(body["snoozed_until"].as_str().unwrap())
            .unwrap()
            .with_timezone(&chrono::Utc);
        let minutes = (until - before).num_minutes();
        assert!((59..=61).contains(&minutes), "{minutes}");
        // No time at all is still refused in plain words.
        let (status, body) = call(
            "POST",
            format!("{path}/state"),
            token(),
            Some(json!({ "state": "snoozed", "for_minutes": 0 })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["code"], "card.snooze_invalid");
    }

    /// The browser says so when one of a card's two answers is pressed
    /// there, and that is what is written down.
    #[tokio::test]
    async fn an_answer_given_in_the_browser_is_written_down_as_given_there() {
        use crate::permissions::approvals::{self, Mode, NewApproval};
        let app = test_app().await;
        let db = &app.state.db;
        let args = json!({ "to": "anna@example.test" });
        let approval = approvals::create(
            db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: None,
                pipe_id: None,
                mode: Mode::Proactive,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        let asks = crate::services::approvals::card_for_run(&app.state, &app.user_id, "run-1", &[])
            .await
            .unwrap()
            .unwrap();
        let principal = ApiPrincipal(crate::services::auth::SessionUser {
            user_id: app.user_id.clone(),
            username: "test".into(),
            display_name: "Test".into(),
            is_admin: false,
            language: "en".into(),
            timezone: "UTC".into(),
        });
        let response = perform_action(
            principal,
            State(app.state.clone()),
            Path((asks.id.clone(), "a2".to_string())),
            Some(Json(ActionInput {
                via: Some("web".into()),
                drafts: Default::default(),
            })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let answered = approvals::get(db, &app.user_id, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answered.status, "denied");
        assert_eq!(answered.decided_via.as_deref(), Some("web"));
    }

    /// A card that asks for a yes or no is read like any other, and the
    /// answer from a notification is written down as given there.
    #[tokio::test]
    async fn a_card_that_asks_is_read_and_answered_from_a_notification() {
        use crate::permissions::approvals::{self, Mode, NewApproval};
        let app = test_app().await;
        let db = &app.state.db;
        let args = json!({ "to": "anna@example.test" });
        let approval = approvals::create(
            db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: None,
                pipe_id: None,
                mode: Mode::Proactive,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        let asks = crate::services::approvals::card_for_run(&app.state, &app.user_id, "run-1", &[])
            .await
            .unwrap()
            .unwrap();
        let phone = registry::register(
            db,
            &app.state.credentials,
            &app.user_id,
            NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        let service = router().with_state(app.state.clone());
        let call = |method: &'static str, uri: String, body: Option<Value>| {
            let service = service.clone();
            let token = format!("Bearer {}", phone.device_token);
            async move {
                let mut request = axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", token);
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
        let path = format!("/api/v1/cards/{}", asks.id);

        let (status, body) = call("GET", path.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], asks.id.as_str());
        assert_eq!(body["kind"], "approval");
        assert_eq!(body["status"], "pending");
        // The title says what will happen: it is all the app shows of the
        // card above the composer. The question is the line under it.
        assert_eq!(body["title"], "Send the offer to Anna");
        assert_eq!(body["body_md"], "May I do this?");
        assert_eq!(
            body["actions"],
            json!([
                { "id": "a1", "kind": "approve", "label": "Allow" },
                { "id": "a2", "kind": "deny", "label": "Not now" }
            ])
        );

        // "Not now" on the notification: nothing runs, the question is
        // answered, and where it was answered is kept.
        let (status, body) = call(
            "POST",
            format!("{path}/actions/a2"),
            Some(json!({ "via": "notification" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let answered = approvals::get(db, &app.user_id, &approval.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answered.status, "denied");
        assert_eq!(answered.decided_via.as_deref(), Some("notification"));
        // The card is still read afterwards, in the state it is in now.
        let (status, body) = call("GET", path.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(body["status"], "pending");
        // A second answer finds nothing left to answer; one with no body
        // at all is understood too.
        let (status, _) = call("POST", format!("{path}/actions/a1"), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
}
