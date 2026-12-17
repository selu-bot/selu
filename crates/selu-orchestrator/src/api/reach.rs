//! Reaching this Selu from outside the home: the addresses phones may use,
//! what each phone found when it tried them, and how notifications travel.
//!
//! - `GET /api/v1/reach` — everything the page shows, for the caller.
//! - `PUT /api/v1/reach/addresses` — the administrator sets the extra
//!   addresses.
//! - `PUT /api/v1/devices/{id}/reach` — a phone says what it found.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiAdmin, ApiPrincipal, internal_error, json_error_in};
use crate::devices::addresses::{self, AddressError, PhoneReach, Tried};
use crate::notifications::relay::Protocol;
use crate::state::AppState;
use crate::web::ExternalOrigin;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/reach", get(overview))
        .route("/api/v1/reach/addresses", put(set_addresses))
        .route("/api/v1/devices/{id}/reach", put(report))
}

#[derive(Serialize)]
struct Overview {
    /// The address this request came in on — or the one the administrator
    /// set as the public address.
    main: String,
    /// Further addresses phones try, in order.
    addresses: Vec<String>,
    /// Whether the caller may change the addresses.
    may_change: bool,
    /// The caller's phones and what each last found.
    phones: Vec<PhoneReach>,
    /// How notifications travel: `relay` (the relay sees title and text),
    /// `sealed_relay` (it does not), `own_key` (no relay at all), or `off`.
    notifications: &'static str,
    /// The last notification for one of the caller's phones was given up
    /// because of the relay, and none has arrived since.
    notifications_stuck: bool,
}

fn notifications_mode(state: &AppState, enabled: bool) -> &'static str {
    if !enabled {
        "off"
    } else if state.push_relay.own_key() {
        "own_key"
    } else if state.push_relay.protocol() == Protocol::V2 {
        "sealed_relay"
    } else {
        "relay"
    }
}

async fn overview(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    ExternalOrigin(main): ExternalOrigin,
) -> Response {
    let phones = match addresses::phones(&state.db, &principal.user_id).await {
        Ok(phones) => phones,
        Err(error) => {
            tracing::error!("Could not load what phones reached: {error:#}");
            return internal_error();
        }
    };
    let enabled = crate::notifications::settings::push_enabled(&state.db).await;
    let notifications_stuck = enabled
        && crate::notifications::outbox::last_push_not_taken(&state.db, &principal.user_id)
            .await
            .unwrap_or(false);
    Json(Overview {
        main,
        addresses: addresses::extra(&state.db).await,
        may_change: principal.is_admin,
        phones,
        notifications: notifications_mode(&state, enabled),
        notifications_stuck,
    })
    .into_response()
}

#[derive(Deserialize)]
struct AddressesInput {
    addresses: Vec<String>,
}

#[derive(Serialize)]
struct AddressesSaved {
    addresses: Vec<String>,
}

async fn set_addresses(
    admin: ApiAdmin,
    State(state): State<AppState>,
    Json(input): Json<AddressesInput>,
) -> Response {
    match addresses::set_extra(&state.db, input.addresses).await {
        Ok(Ok(addresses)) => Json(AddressesSaved { addresses }).into_response(),
        Ok(Err(AddressError::Invalid(_))) => json_error_in(
            &admin.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "reach.invalid_address",
            "One of these is not a web address. It should start with http:// or https://.",
            "Eine dieser Angaben ist keine Webadresse. Sie sollte mit http:// oder https:// beginnen.",
        ),
        Ok(Err(AddressError::TooMany)) => json_error_in(
            &admin.language,
            StatusCode::UNPROCESSABLE_ENTITY,
            "reach.too_many_addresses",
            "That is more than five addresses. Keep the ones you really use.",
            "Das sind mehr als fünf Adressen. Behalte die, die du wirklich nutzt.",
        ),
        Err(error) => {
            tracing::error!("Could not save the addresses: {error:#}");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
struct Report {
    results: Vec<Tried>,
}

async fn report(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    Json(report): Json<Report>,
) -> Response {
    match addresses::record(&state.db, &principal.user_id, &device_id, report.results).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => json_error_in(
            &principal.language,
            StatusCode::NOT_FOUND,
            "device.not_found",
            "This phone is no longer connected.",
            "Dieses Handy ist nicht mehr verbunden.",
        ),
        Err(error) => {
            tracing::error!("Could not keep what a phone reached: {error:#}");
            internal_error()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::test_app;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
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
    async fn a_phone_reports_what_it_reached_and_the_page_shows_it() {
        let app = test_app().await;
        let state = app.state.clone();
        let registered = crate::devices::registry::register(
            &state.db,
            &state.credentials,
            &app.user_id,
            crate::devices::registry::NewDevice {
                name: "Test phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        let (device_id, token) = (registered.device_id, registered.device_token);
        let router = router().with_state(state.clone());

        let (status, body) = call(&router, "GET", "/api/v1/reach", &token, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["addresses"], json!([]));
        assert_eq!(body["phones"][0]["id"], device_id.as_str());
        assert_eq!(body["phones"][0]["tested_at"], Value::Null);
        // Unless `v1` is set, the relay only passes on sealed notifications.
        assert_eq!(body["notifications"], "sealed_relay");
        assert_eq!(body["notifications_stuck"], false);

        // A phone is not the administrator's browser: it may not change the list.
        let (status, _) = call(
            &router,
            "PUT",
            "/api/v1/reach/addresses",
            &token,
            Some(json!({ "addresses": ["https://mini.tail1234.ts.net"] })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        crate::devices::addresses::set_extra(
            &state.db,
            vec!["https://mini.tail1234.ts.net/".into()],
        )
        .await
        .unwrap()
        .unwrap();

        let (status, _) = call(
            &router,
            "PUT",
            &format!("/api/v1/devices/{device_id}/reach"),
            &token,
            Some(json!({ "results": [
                { "address": "http://192.168.1.20:3000", "ok": true, "ms": 41 },
                { "address": "https://mini.tail1234.ts.net", "ok": false }
            ] })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = call(
            &router,
            "PUT",
            "/api/v1/devices/someone-elses/reach",
            &token,
            Some(json!({ "results": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "device.not_found");

        let (_, body) = call(&router, "GET", "/api/v1/reach", &token, None).await;
        assert_eq!(body["addresses"], json!(["https://mini.tail1234.ts.net"]));
        assert_eq!(
            body["phones"][0]["results"],
            json!([
                { "address": "http://192.168.1.20:3000", "ok": true, "ms": 41 },
                { "address": "https://mini.tail1234.ts.net", "ok": false }
            ])
        );
        assert!(body["phones"][0]["tested_at"].is_string());
    }
}
