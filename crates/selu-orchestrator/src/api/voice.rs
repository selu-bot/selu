//! Voice conversations over the Selu server.
//!
//! - `GET /api/v1/voice` — how this person's voice conversations are held
//!   right now: through a voice service (`speech_to_speech`, `voice_front`)
//!   or on the device itself (`on_device`).
//! - `GET /api/v1/voice/session` — the WebSocket of one voice conversation.
//! - `GET` / `PUT /api/v1/voice/settings` — which voice service this Selu
//!   uses. Administrators only.
//!
//! The client contract is written down in `DOCS_IMPACT.yaml`
//! (`voice-client-contract`) and in the reference docs.

use std::time::Duration;

use axum::{
    Json, Router,
    extract::{
        Extension, Query, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    api::auth::{self, ApiAdmin, ApiPrincipal, Caller, json_error_in},
    services::conversations,
    state::AppState,
    voice::{
        SAMPLE_RATE,
        session::{self, FromClient, ToClient, Who},
        settings::{self, Refused, VoiceSettingsInput},
    },
    web::ExternalOrigin,
};

/// The largest frame a client may send: about five seconds of audio.
const MAX_FRAME: usize = 256 * 1024;
/// How often the server pings, so that a proxy between the two does not
/// take a quiet connection for a dead one.
const PING_EVERY: Duration = Duration::from_secs(20);

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/voice", get(read_mode))
        .route("/api/v1/voice/session", get(open_session))
        .route(
            "/api/v1/voice/settings",
            get(read_settings).put(put_settings),
        )
}

fn unavailable(language: &str) -> Response {
    json_error_in(
        language,
        StatusCode::INTERNAL_SERVER_ERROR,
        "voice.unavailable",
        "That didn't work just now. Try again in a moment?",
        "Das hat gerade nicht geklappt. Versuchst du es gleich noch einmal?",
    )
}

/// What a client needs before it offers to talk.
async fn read_mode(user: ApiPrincipal, State(state): State<AppState>) -> Response {
    match settings::mode_for(&state.db, &user.user_id).await {
        Ok(mode) => Json(json!({
            "mode": mode.mode,
            "reason": mode.reason,
            "voice": mode.voice,
            "silence_seconds": mode.silence_seconds,
            "session_path": "/api/v1/voice/session",
            "audio": { "format": "pcm16", "sample_rate": SAMPLE_RATE, "channels": 1 },
        }))
        .into_response(),
        Err(error) => {
            tracing::error!("Could not read the voice mode: {error:#}");
            unavailable(&user.language)
        }
    }
}

async fn settings_view(state: &AppState) -> anyhow::Result<Value> {
    let stored = settings::load(&state.db).await?;
    let mut offerings = Vec::new();
    for offering in settings::offerings() {
        let ready = settings::provider_ready(&state.db, offering.provider_id).await?;
        let mut view = serde_json::to_value(&offering)?;
        view["provider_ready"] = json!(ready);
        offerings.push(view);
    }
    Ok(json!({
        "settings": stored,
        "offerings": offerings,
        "silence_seconds": { "min": settings::MIN_SILENCE, "max": settings::MAX_SILENCE },
    }))
}

async fn read_settings(admin: ApiAdmin, State(state): State<AppState>) -> Response {
    match settings_view(&state).await {
        Ok(view) => Json(view).into_response(),
        Err(error) => {
            tracing::error!("Could not read the voice settings: {error:#}");
            unavailable(&admin.language)
        }
    }
}

async fn put_settings(
    admin: ApiAdmin,
    State(state): State<AppState>,
    Json(input): Json<VoiceSettingsInput>,
) -> Response {
    let refused = |code, english, german| {
        json_error_in(
            &admin.language,
            StatusCode::BAD_REQUEST,
            code,
            english,
            german,
        )
    };
    match settings::save(&state.db, input).await {
        Ok(Ok(_)) => match settings_view(&state).await {
            Ok(view) => Json(view).into_response(),
            Err(error) => {
                tracing::error!("Could not read the voice settings: {error:#}");
                unavailable(&admin.language)
            }
        },
        Ok(Err(Refused::NotOffered)) => refused(
            "voice.not_offered",
            "This service has no voice of that kind. Pick another combination.",
            "Dieser Dienst hat keine Stimme dieser Art. Wähle eine andere Kombination.",
        ),
        Ok(Err(Refused::ProviderNotSetUp)) => refused(
            "voice.provider_not_set_up",
            "This service has no key yet. Add it under the models first.",
            "Für diesen Dienst ist noch kein Schlüssel hinterlegt. Trage ihn zuerst bei den Modellen ein.",
        ),
        Ok(Err(Refused::ThinkingModelHalfSet)) => refused(
            "voice.thinking_model_incomplete",
            "Choose both a service and a model for thinking, or neither.",
            "Wähle für das Denken einen Dienst und ein Modell, oder keins von beiden.",
        ),
        Ok(Err(Refused::Invalid)) => refused(
            "voice.invalid_settings",
            "Something in these settings isn't right. Check them and try again.",
            "Etwas an diesen Einstellungen stimmt nicht. Sieh sie dir noch einmal an.",
        ),
        Err(error) => {
            tracing::error!("Could not save the voice settings: {error:#}");
            unavailable(&admin.language)
        }
    }
}

#[derive(Debug, Deserialize)]
struct SessionQuery {
    /// `main` (the ongoing chat with the Selu), `new`, or the id of one of
    /// the person's conversations.
    #[serde(default)]
    conversation: Option<String>,
}

/// A browser sends where the page came from; a page from somewhere else
/// must not be able to open a voice conversation with the person's cookie.
fn same_origin(headers: &HeaderMap, external: &str) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        // Not a browser.
        return true;
    };
    let origin = origin.trim_end_matches('/');
    if external == origin || external.starts_with(&format!("{origin}/")) {
        return true;
    }
    // Behind a proxy that does not say how it was reached, the address the
    // request was sent to is what the page's address is compared with.
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok());
    match (origin.split_once("://"), host) {
        (Some((_, origin_host)), Some(host)) => origin_host.eq_ignore_ascii_case(host),
        _ => false,
    }
}

/// Open a voice conversation. Everything that can be refused is refused
/// here, as an ordinary response, before the connection is upgraded.
async fn open_session(
    State(state): State<AppState>,
    Extension(ExternalOrigin(external)): Extension<ExternalOrigin>,
    Query(query): Query<SessionQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let user = match auth::authenticate(&headers, &state.db).await {
        Ok(Caller::Device(device)) => device.user,
        Ok(Caller::Session(user)) => {
            if !same_origin(&headers, &external) {
                return auth::forbidden();
            }
            user
        }
        Err(response) => return response,
    };
    let language = user.language.clone();
    let not_found = || {
        json_error_in(
            &language,
            StatusCode::NOT_FOUND,
            "conversation.not_found",
            "That conversation isn't there any more.",
            "Dieses Gespräch gibt es nicht mehr.",
        )
    };

    // Which of the three ways applies is told before anything is opened.
    match settings::mode_for(&state.db, &user.user_id).await {
        Ok(mode) if mode.mode != settings::ON_DEVICE => {}
        Ok(mode) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": {
                        "code": "voice.not_available",
                        "message": crate::voice::say(
                            &language,
                            "Voice runs on this device for now.",
                            "Sprache läuft vorerst auf diesem Gerät.",
                        ),
                    },
                    "mode": mode.mode,
                    "reason": mode.reason,
                })),
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!("Could not read the voice mode: {error:#}");
            return unavailable(&language);
        }
    }

    let found = async {
        match query.conversation.as_deref().unwrap_or("main") {
            "main" => {
                let (pipe_id, thread_id) =
                    crate::agents::main_thread::get_or_create(&state.db, &user.user_id).await?;
                anyhow::Ok(Some((pipe_id, thread_id.to_string())))
            }
            "new" => {
                let pipe_id =
                    crate::proactive::deliberate::home_pipe(&state.db, &user.user_id).await?;
                let thread =
                    crate::agents::thread::create_thread(&state.db, &pipe_id, &user.user_id)
                        .await?;
                Ok(Some((pipe_id, thread.id.to_string())))
            }
            id => Ok(conversations::conversation_owner(&state.db, id)
                .await?
                // Somebody else's conversation is not there.
                .filter(|(owner_id, _)| *owner_id == user.user_id)
                .map(|(_, pipe_id)| (pipe_id, id.to_string()))),
        }
    }
    .await;
    let (pipe_id, thread_id) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(error) => {
            tracing::error!("Could not find the conversation to speak in: {error:#}");
            return unavailable(&language);
        }
    };
    match conversations::is_closed(&state.db, &pipe_id).await {
        Ok(false) => {}
        Ok(true) => {
            return json_error_in(
                &language,
                StatusCode::CONFLICT,
                "conversation.connection_gone",
                "This conversation can only be read now.",
                "Dieses Gespräch kann nur noch gelesen werden.",
            );
        }
        Err(error) => {
            tracing::error!("Could not read the conversation to speak in: {error:#}");
            return unavailable(&language);
        }
    }

    let who = Who {
        user_id: user.user_id,
        thread_id,
        pipe_id,
    };
    upgrade
        .max_message_size(MAX_FRAME)
        .max_frame_size(MAX_FRAME)
        .on_upgrade(move |socket| serve(socket, state, who))
}

/// What a client says in a text frame.
fn read_event(text: &str) -> Option<FromClient> {
    let event: Value = serde_json::from_str(text).ok()?;
    match event["type"].as_str()? {
        "interrupt" => Some(FromClient::Interrupt),
        "output.cleared" => Some(FromClient::Cleared {
            item_id: event["item_id"].as_str()?.to_string(),
            played_ms: event["played_ms"].as_u64().unwrap_or(0),
        }),
        "end" => Some(FromClient::End),
        _ => None,
    }
}

/// Carry frames between the socket and the session until either ends.
async fn serve(socket: WebSocket, state: AppState, who: Who) {
    let (mut sink, mut stream) = socket.split();
    let (from_client, client_rx) = mpsc::channel::<FromClient>(256);
    let (to_client, mut session_rx) = mpsc::channel::<ToClient>(256);
    let session = tokio::spawn(session::run(state, who, client_rx, to_client));

    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            out = session_rx.recv() => {
                let Some(out) = out else { break };
                let (message, last) = match out {
                    ToClient::Audio(pcm) => (Message::Binary(pcm), false),
                    ToClient::Event(event) => {
                        let last = event["type"] == "session.ended";
                        (Message::Text(event.to_string().into()), last)
                    }
                };
                if sink.send(message).await.is_err() || last {
                    break;
                }
            }
            frame = stream.next() => {
                let sent = match frame {
                    // Whole 16-bit samples only.
                    Some(Ok(Message::Binary(pcm))) if pcm.len() % 2 == 0 && !pcm.is_empty() => {
                        Some(FromClient::Audio(pcm))
                    }
                    Some(Ok(Message::Text(text))) => read_event(text.as_str()),
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        let _ = from_client.send(FromClient::End).await;
                        // Let the session write down what was said.
                        while let Some(out) = session_rx.recv().await {
                            if matches!(&out, ToClient::Event(event) if event["type"] == "session.ended") {
                                break;
                            }
                        }
                        break;
                    }
                    Some(Ok(_)) => None,
                };
                if let Some(sent) = sent {
                    if from_client.send(sent).await.is_err() {
                        break;
                    }
                }
            }
            _ = ping.tick() => {
                if sink.send(Message::Ping(Default::default())).await.is_err() {
                    let _ = from_client.send(FromClient::End).await;
                }
            }
        }
    }
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code: 1000,
            reason: "".into(),
        })))
        .await;
    drop(from_client);
    let _ = session.await;
}
