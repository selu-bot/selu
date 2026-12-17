//! Where new things go: for every shared concept more than one provider
//! could take new items of, the one the user chose.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};

use crate::api::auth::{ApiPrincipal, internal_error, json_error_in};
use crate::providers::routing::{self, Destination};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/destinations", get(list))
        .route("/api/v1/destinations/{concept}", put(choose))
}

#[derive(Serialize)]
struct DestinationsResponse {
    destinations: Vec<Destination>,
}

async fn respond(state: &AppState, principal: &ApiPrincipal) -> Response {
    match routing::destinations(state, &principal.user_id, &principal.language).await {
        Ok(destinations) => Json(DestinationsResponse { destinations }).into_response(),
        Err(error) => {
            tracing::error!("Could not read where new things go: {error:#}");
            internal_error()
        }
    }
}

/// `GET /api/v1/destinations` — one entry per concept something can be
/// added to, with who could take it and who does.
async fn list(principal: ApiPrincipal, State(state): State<AppState>) -> Response {
    respond(&state, &principal).await
}

#[derive(Deserialize)]
struct Choice {
    /// One of the entry's `options`; `null` to be asked again.
    provider_id: Option<String>,
}

/// `PUT /api/v1/destinations/{concept}` — choose where new ones go.
async fn choose(
    principal: ApiPrincipal,
    State(state): State<AppState>,
    Path(concept): Path<String>,
    Json(choice): Json<Choice>,
) -> Response {
    let known = match routing::destinations(&state, &principal.user_id, &principal.language).await {
        Ok(known) => known,
        Err(error) => {
            tracing::error!("Could not read where new things go: {error:#}");
            return internal_error();
        }
    };
    let Some(entry) = known.iter().find(|entry| entry.concept == concept) else {
        return json_error_in(
            &principal.language,
            StatusCode::NOT_FOUND,
            "destination.not_found",
            "There is nothing to choose here right now.",
            "Hier gibt es gerade nichts auszuwählen.",
        );
    };
    let stored = match choice.provider_id.as_deref() {
        None => routing::clear_destination(&state.db, &principal.user_id, entry.concept).await,
        Some(provider_id)
            if entry
                .options
                .iter()
                .any(|option| option.provider_id == provider_id) =>
        {
            routing::set_destination(&state.db, &principal.user_id, entry.concept, provider_id)
                .await
        }
        Some(_) => {
            return json_error_in(
                &principal.language,
                StatusCode::UNPROCESSABLE_ENTITY,
                "destination.option_invalid",
                "That is not one of the choices. Pick one from the list.",
                "Das steht nicht zur Auswahl. Wähle etwas aus der Liste.",
            );
        }
    };
    if let Err(error) = stored {
        tracing::error!("Could not store where new things go: {error:#}");
        return internal_error();
    }
    respond(&state, &principal).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::tools::tests::{PHONE, app_with_phone, install_diary};
    use serde_json::{Value, json};

    fn principal(user_id: &str, language: &str) -> ApiPrincipal {
        ApiPrincipal(crate::services::auth::SessionUser {
            user_id: user_id.to_string(),
            username: "test".into(),
            display_name: "Test".into(),
            is_admin: false,
            language: language.into(),
            timezone: "UTC".into(),
        })
    }

    async fn body(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn the_user_chooses_where_new_things_go_among_those_who_can_take_them() {
        let (app, _) = app_with_phone().await;
        // One place: nothing to choose, and it is the one.
        let (_, only) =
            body(list(principal(&app.user_id, "de"), State(app.state.clone())).await).await;
        assert_eq!(
            only["destinations"],
            json!([{ "concept": "event", "chosen": PHONE,
                     "options": [{ "provider_id": PHONE, "name": "Almanach", "on_device": true }] }])
        );

        let fixture = install_diary(&app, json!([])).await;
        let (_, two) =
            body(list(principal(&app.user_id, "en"), State(app.state.clone())).await).await;
        let entry = &two["destinations"][0];
        assert_eq!(entry["chosen"], Value::Null);
        assert_eq!(
            entry["options"],
            json!([
                { "provider_id": fixture.provider_id, "name": fixture.text("/label/en"), "on_device": false },
                { "provider_id": PHONE, "name": "Almanac", "on_device": true }
            ])
        );

        let choose_it = |concept: &str, provider_id: Value| {
            choose(
                principal(&app.user_id, "en"),
                State(app.state.clone()),
                Path(concept.to_string()),
                Json(Choice {
                    provider_id: provider_id.as_str().map(str::to_string),
                }),
            )
        };
        let (status, chosen) = body(choose_it("event", json!(fixture.provider_id)).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            chosen["destinations"][0]["chosen"],
            fixture.provider_id.as_str()
        );

        let (status, wrong) = body(choose_it("event", json!("skill:nobody")).await).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(wrong["error"]["code"], "destination.option_invalid");
        let (status, _) = body(choose_it("task", json!(PHONE)).await).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Asked again next time.
        let (_, cleared) = body(choose_it("event", Value::Null).await).await;
        assert_eq!(cleared["destinations"][0]["chosen"], Value::Null);
    }
}
