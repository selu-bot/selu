//! Voice conversations over the Selu server.
//!
//! - `GET /api/v1/voice` — how this person's voice conversations are held
//!   right now: through a voice service (`speech_to_speech`, `voice_front`)
//!   or on the device itself (`on_device`).
//! - `GET /api/v1/voice/sessions` — the WebSocket of one voice conversation.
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
    routing::{get, post},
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
        check::Checked,
        link::Refusal,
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
        .route("/api/v1/voice/sessions", get(open_session))
        .route(
            "/api/v1/voice/settings",
            get(read_settings).put(put_settings),
        )
        .route("/api/v1/voice/settings/check", post(check_settings))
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
            "session_path": "/api/v1/voice/sessions",
            "audio": { "codec": "pcm16", "sample_rate": SAMPLE_RATE, "channels": 1 },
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
        // Amazon's voice is reached with an access key of its own, entered
        // with the voice; the others with the key of the connected service.
        let own_key = offering.provider_id == settings::BEDROCK;
        let ready = own_key || settings::provider_ready(&state.db, offering.provider_id).await?;
        let mut view = serde_json::to_value(&offering)?;
        view["provider_ready"] = json!(ready);
        view["needs_aws_access_key"] = json!(own_key);
        offerings.push(view);
    }
    let ready =
        stored.kind == settings::Kind::Off || settings::ready_for_voice(&state.db, &stored).await?;
    // Why the voice service last did not let the Selu in, if it did not.
    let problem = state.voice.problem().map(|(why, at)| {
        json!({ "reason": why.code(), "at": at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) })
    });
    Ok(json!({
        "settings": stored,
        "ready": ready,
        "problem": problem,
        "offerings": offerings,
        "aws_regions": settings::NOVA_SONIC_REGIONS,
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
    match settings::save(&state, input).await {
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
        Ok(Err(Refused::NeedsAwsAccessKey)) => refused(
            "voice.aws_access_key_needed",
            "Amazon's voice needs an AWS access key of its own: the Bedrock key used for writing is not accepted for it. Enter the access key ID and the secret access key.",
            "Amazons Stimme braucht einen eigenen AWS-Zugangsschlüssel: Der Bedrock-Schlüssel fürs Schreiben wird dafür nicht angenommen. Trage die Zugangsschlüssel-ID und den geheimen Zugangsschlüssel ein.",
        ),
        Ok(Err(Refused::AwsAccessKeyHalfSet)) => refused(
            "voice.aws_access_key_incomplete",
            "An AWS access key has two parts. Enter both the ID and the secret.",
            "Ein AWS-Zugangsschlüssel hat zwei Teile. Trage die ID und den geheimen Teil ein.",
        ),
        Ok(Err(Refused::AwsRegionNotOffered)) => refused(
            "voice.aws_region_not_offered",
            "Amazon's voice isn't available in that region. Pick one from the list.",
            "Amazons Stimme gibt es in dieser Region nicht. Wähle eine aus der Liste.",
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

/// What an administrator is told when the voice service did not let the
/// Selu in: what happened, and what to do about it.
fn refusal_message(language: &str, why: Refusal) -> &'static str {
    use crate::voice::say;
    match why {
        Refusal::Credentials => say(
            language,
            "The voice service didn't accept the access key. Check that it is the right one, still valid, and entered completely.",
            "Der Sprachdienst hat den Zugangsschlüssel nicht angenommen. Prüfe, ob es der richtige ist, ob er noch gilt und ob er vollständig eingetragen ist.",
        ),
        Refusal::NotPermitted => say(
            language,
            "The access key works, but it isn't allowed to hold voice conversations. Give it that permission at the service, then try again.",
            "Der Zugangsschlüssel funktioniert, darf aber keine Sprachgespräche führen. Gib ihm beim Dienst diese Berechtigung und versuche es noch einmal.",
        ),
        Refusal::ModelUnavailable => say(
            language,
            "The service doesn't offer this voice model to your account, or not in this region. Pick another model or region, or switch the model on at the service.",
            "Der Dienst bietet dieses Sprachmodell für dein Konto nicht an, oder nicht in dieser Region. Wähle ein anderes Modell oder eine andere Region, oder schalte das Modell beim Dienst frei.",
        ),
        Refusal::Unreachable => say(
            language,
            "Selu couldn't reach the voice service. Check that this Selu can get out to the internet, then try again.",
            "Selu hat den Sprachdienst nicht erreicht. Prüfe, ob dieses Selu ins Internet kommt, und versuche es noch einmal.",
        ),
        Refusal::Other => say(
            language,
            "The voice service turned the connection down. Selu's log has what it said. Try again in a moment?",
            "Der Sprachdienst hat die Verbindung abgelehnt. Was er gesagt hat, steht in Selus Protokoll. Versuchst du es gleich noch einmal?",
        ),
    }
}

/// Try the voice service that is chosen, and say what came of it.
async fn check_settings(admin: ApiAdmin, State(state): State<AppState>) -> Response {
    match crate::voice::check::check(&state).await {
        Ok(Checked::Works) => Json(json!({ "ok": true })).into_response(),
        Ok(Checked::NothingChosen) => Json(json!({
            "ok": false,
            "reason": "not_set_up",
            "message": crate::voice::say(
                &admin.language,
                "No voice service is chosen yet.",
                "Es ist noch kein Sprachdienst ausgewählt.",
            ),
        }))
        .into_response(),
        Ok(Checked::Refused(why)) => Json(json!({
            "ok": false,
            "reason": why.code(),
            "message": refusal_message(&admin.language, why),
        }))
        .into_response(),
        Err(error) => {
            tracing::error!("Could not try the voice service: {error:#}");
            unavailable(&admin.language)
        }
    }
}

#[derive(Debug, Deserialize)]
struct SessionQuery {
    /// `main` (the ongoing chat with the Selu), `new`, or the id of one of
    /// the person's conversations.
    #[serde(default)]
    conversation_id: Option<String>,
    /// The session a client had before its connection dropped. Sessions
    /// are not kept: it gets a new one on the same conversation, which is
    /// told what was said so far.
    #[serde(default)]
    #[allow(dead_code)]
    resume: Option<String>,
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

/// The header a refused opening carries its error code in. A client that
/// cannot read the body of a refused WebSocket (an iPhone cannot) reads
/// why from here; the body stays as it is.
pub const ERROR_HEADER: &str = "x-selu-error";

/// Open a voice conversation. Everything that can be refused is refused
/// here, as an ordinary response, before the connection is upgraded.
async fn open_session(
    state: State<AppState>,
    external: Extension<ExternalOrigin>,
    query: Query<SessionQuery>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let response = answer_opening(state, external, query, headers, upgrade).await;
    if !response.status().is_client_error() && !response.status().is_server_error() {
        return response;
    }
    // The code is in the body, as for every refusal; say it in a header too.
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_default();
    let code = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|body| body["error"]["code"].as_str().map(str::to_string));
    if let Some(code) = code.and_then(|code| code.parse().ok()) {
        parts.headers.insert(ERROR_HEADER, code);
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

async fn answer_opening(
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
            // The same answer a Selu from before live voice gives, so an
            // app takes its own voice without more ado.
            return (
                StatusCode::NOT_FOUND,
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
        match query.conversation_id.as_deref().unwrap_or("main") {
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

/// The last event of a conversation.
fn is_end(event: &Value) -> bool {
    event["type"] == "state" && event["state"] == "ended"
}

/// What a client says in a text frame.
fn read_event(text: &str) -> Option<FromClient> {
    let event: Value = serde_json::from_str(text).ok()?;
    match event["type"].as_str()? {
        "response.cancel" => Some(FromClient::Interrupt),
        "input.muted" => Some(FromClient::Muted(event["muted"].as_bool().unwrap_or(false))),
        "output.cleared" => Some(FromClient::Cleared {
            item_id: event["item_id"].as_str()?.to_string(),
            played_ms: event["played_ms"].as_u64().unwrap_or(0),
        }),
        "session.end" => Some(FromClient::End),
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
                        let last = is_end(&event);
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
                            if matches!(&out, ToClient::Event(event) if is_end(event)) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::{TestApp, test_app};
    use crate::services::auth::{self as sessions, SESSION_COOKIE};
    use crate::voice::fakes::{FakeVoice, Speaks, tenth_of_a_second};
    use crate::voice::link::Endpoints;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tokio_tungstenite::tungstenite::{
        self, client::IntoClientRequest, protocol::Message as Frame,
    };
    use tower::ServiceExt;

    const ORIGIN: &str = "http://selu.test";

    fn app_router(app: &TestApp) -> Router {
        router()
            .merge(crate::api::instance::router())
            .merge(crate::api::conversations::router())
            .layer(Extension(ExternalOrigin(ORIGIN.to_string())))
            .with_state(app.state.clone())
    }

    /// The API on a real port, for a real WebSocket.
    async fn serve_api(app: &TestApp) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = app_router(app);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("ws://{address}")
    }

    async fn with_voice(app: &TestApp) -> FakeVoice {
        let fake = FakeVoice::start(Speaks::Realtime).await;
        let key = app.state.credentials.encrypt_raw(b"sk-test").unwrap();
        sqlx::query(
            "INSERT INTO llm_providers (id, display_name, api_key_encrypted, active)
             VALUES ('openai', 'OpenAI', ?, 1)",
        )
        .bind(key)
        .execute(&app.state.db)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE voice_settings SET kind = 'speech_to_speech', provider_id = 'openai',
             model_id = 'gpt-realtime-2.1', voice = 'marin'",
        )
        .execute(&app.state.db)
        .await
        .unwrap();
        app.state.voice.set_endpoints(Endpoints {
            openai_ws: fake.address.clone(),
            bedrock: fake.address.clone(),
            bedrock_h2_prior_knowledge: true,
        });
        fake
    }

    async fn cookie(app: &TestApp, user_id: &str) -> String {
        let session = sessions::create_session(&app.state.db, user_id)
            .await
            .unwrap();
        format!("{SESSION_COOKIE}={session}")
    }

    fn opening(
        base: &str,
        query: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> tungstenite::handshake::client::Request {
        let mut request = format!("{base}/api/v1/voice/sessions{query}")
            .into_client_request()
            .unwrap();
        if let Some(cookie) = cookie {
            request
                .headers_mut()
                .insert("Cookie", cookie.parse().unwrap());
        }
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("Origin", origin.parse().unwrap());
        }
        request
    }

    /// The status and error code a refused opening is answered with.
    async fn refused(request: tungstenite::handshake::client::Request) -> (u16, String) {
        match tokio_tungstenite::connect_async(request).await {
            Err(tungstenite::Error::Http(response)) => {
                let body: Value = response
                    .body()
                    .as_deref()
                    .and_then(|body| serde_json::from_slice(body).ok())
                    .unwrap_or_default();
                let code = body["error"]["code"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                // A client that cannot read the body of a refused opening
                // reads the same code from a header. The body is as it was.
                assert_eq!(
                    response
                        .headers()
                        .get(ERROR_HEADER)
                        .and_then(|value| value.to_str().ok()),
                    Some(code.as_str()),
                    "the header says what the body says"
                );
                assert!(body["error"]["message"].is_string());
                (response.status().as_u16(), code)
            }
            Ok(_) => panic!("the voice conversation was opened"),
            Err(error) => panic!("unexpected: {error}"),
        }
    }

    async fn get_json(app: &TestApp, path: &str, cookie: &str) -> (StatusCode, Value) {
        send_json(app, "GET", path, cookie, None).await
    }

    async fn send_json(
        app: &TestApp,
        method: &str,
        path: &str,
        cookie: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = app_router(app).oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    #[tokio::test]
    async fn a_signed_in_client_holds_a_voice_conversation_over_one_websocket() {
        let app = test_app().await;
        let fake = with_voice(&app).await;
        let base = serve_api(&app).await;
        let cookie = cookie(&app, &app.user_id).await;

        // The Selu says that it holds voice conversations itself.
        let (_, instance) = get_json(&app, "/api/v1/instance", &cookie).await;
        assert_eq!(instance["voice"]["mode"], "live");
        assert_eq!(instance["voice"]["kind"], "speech_to_speech");
        let (_, mode) = get_json(&app, "/api/v1/voice", &cookie).await;
        assert_eq!(mode["mode"], "speech_to_speech");
        assert_eq!(mode["audio"]["sample_rate"], 24000);

        let (mut socket, _) = tokio_tungstenite::connect_async(opening(
            &base,
            "?conversation_id=new&resume=gone",
            Some(&cookie),
            Some(ORIGIN),
        ))
        .await
        .expect("the conversation opens");
        let mut events: Vec<Value> = Vec::new();
        let mut audio = 0;
        let until = async |socket: &mut tokio_tungstenite::WebSocketStream<_>,
                           events: &mut Vec<Value>,
                           audio: &mut usize,
                           test: &dyn Fn(&Value) -> bool| {
            loop {
                let frame = tokio::time::timeout(Duration::from_secs(8), socket.next())
                    .await
                    .unwrap_or_else(|_| panic!("nothing more came; got {events:#?}"));
                match frame {
                    Some(Ok(Frame::Binary(pcm))) => *audio += pcm.len(),
                    Some(Ok(Frame::Text(text))) => {
                        let event: Value = serde_json::from_str(text.as_str()).unwrap();
                        events.push(event.clone());
                        if test(&event) {
                            return event;
                        }
                    }
                    Some(Ok(Frame::Close(_))) | None => panic!("closed early; got {events:#?}"),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => panic!("{error}"),
                }
            }
        };
        let ready = until(&mut socket, &mut events, &mut audio, &|event| {
            event["type"] == "session.ready"
        })
        .await;
        assert_eq!(ready["audio"]["output"]["codec"], "pcm16");
        assert_eq!(ready["audio"]["input"]["sample_rate"], 24000);
        // A new conversation was made for it, and it is this person's.
        let conversation_id = ready["conversation_id"].as_str().unwrap().to_string();
        let owner = conversations::conversation_owner(&app.state.db, &conversation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owner.0, app.user_id);

        // Sound goes in as binary frames and comes back as binary frames.
        let conn = fake.conn(0).await;
        socket
            .send(Frame::Binary(tenth_of_a_second().into()))
            .await
            .unwrap();
        socket
            .send(Frame::text(
                json!({ "type": "input.muted", "muted": false }).to_string(),
            ))
            .await
            .unwrap();
        conn.user_says("Hello Selu.").await;
        conn.selu_says("Hello!").await;
        let said = until(&mut socket, &mut events, &mut audio, &|event| {
            event["type"] == "transcript" && event["role"] == "assistant" && event["final"] == true
        })
        .await;
        assert_eq!(said["text"], "Hello!");
        assert_eq!(audio, 4800);
        assert_eq!(
            conn.audio_bytes.load(std::sync::atomic::Ordering::SeqCst),
            4800
        );
        // No key and no address of the voice service ever reaches the client.
        assert!(!format!("{events:?}").contains("sk-test"));
        assert!(!format!("{events:?}").contains(&fake.address));

        socket
            .send(Frame::text(json!({ "type": "session.end" }).to_string()))
            .await
            .unwrap();
        let ended = until(&mut socket, &mut events, &mut audio, &|event| {
            event["type"] == "state" && event["state"] == "ended"
        })
        .await;
        assert_eq!(ended["reason"], "client");
    }

    #[tokio::test]
    async fn an_opening_is_refused_before_the_upgrade() {
        let app = test_app().await;
        let base = serve_api(&app).await;
        let mine = cookie(&app, &app.user_id).await;

        // No voice service: the same answer a Selu from before gives.
        let (_, instance) = get_json(&app, "/api/v1/instance", &mine).await;
        assert_eq!(
            instance["voice"],
            json!({ "mode": "on_device", "reason": "not_set_up" })
        );
        assert_eq!(
            refused(opening(&base, "", Some(&mine), Some(ORIGIN))).await,
            (404, "voice.not_available".to_string())
        );

        let _fake = with_voice(&app).await;
        // Nobody signed in.
        assert_eq!(
            refused(opening(&base, "", None, None)).await,
            (401, "unauthorized".to_string())
        );
        // A page from somewhere else, with the person's cookie.
        assert_eq!(
            refused(opening(
                &base,
                "",
                Some(&mine),
                Some("https://evil.example")
            ))
            .await
            .0,
            403
        );
        // Somebody else's conversation.
        let other = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, language, timezone) VALUES (?, ?, 'Other', 'x', 'en', 'UTC')")
            .bind(&other)
            .bind(&other)
            .execute(&app.state.db)
            .await
            .unwrap();
        crate::services::pipes::ensure_web_pipe(&app.state.db, &other, "Other").await;
        let (_, theirs) = crate::agents::main_thread::get_or_create(&app.state.db, &other)
            .await
            .unwrap();
        assert_eq!(
            refused(opening(
                &base,
                &format!("?conversation_id={theirs}"),
                Some(&mine),
                Some(ORIGIN)
            ))
            .await,
            (404, "conversation.not_found".to_string())
        );
        assert_eq!(app.state.voice.held(), 0);
    }

    #[tokio::test]
    async fn only_an_administrator_chooses_the_voice_service() {
        let app = test_app().await;
        let person = cookie(&app, &app.user_id).await;
        let (status, _) = get_json(&app, "/api/v1/voice/settings", &person).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let admin = cookie(&app, &app.user_id).await;
        let (status, view) = get_json(&app, "/api/v1/voice/settings", &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["settings"]["kind"], "off");
        let offerings = view["offerings"].as_array().unwrap();
        assert_eq!(offerings.len(), 4);
        // A voice in front can be OpenAI's or Amazon's; OpenAI's is the
        // one offered first.
        let in_front: Vec<&str> = offerings
            .iter()
            .filter(|offering| offering["kind"] == "voice_front")
            .map(|offering| offering["provider_id"].as_str().unwrap())
            .collect();
        assert_eq!(in_front, ["openai", "bedrock"]);

        let choose = |kind: &str, provider: &str| json!({ "kind": kind, "provider_id": provider, "model_id": "", "voice": "" });
        // A service that has no voice.
        let (status, body) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(choose("voice_front", "anthropic")),
        )
        .await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("voice.not_offered"))
        );
        // Amazon's voice in front needs its own access key like Amazon's
        // voice that thinks itself.
        let (status, body) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(choose("voice_front", "bedrock")),
        )
        .await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("voice.aws_access_key_needed"))
        );
        // No key stored for the provider yet.
        let (status, body) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(choose("voice_front", "openai")),
        )
        .await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("voice.provider_not_set_up"))
        );

        let key = app.state.credentials.encrypt_raw(b"sk-test").unwrap();
        sqlx::query("INSERT INTO llm_providers (id, display_name, api_key_encrypted, active) VALUES ('openai', 'OpenAI', ?, 1)")
            .bind(key)
            .execute(&app.state.db)
            .await
            .unwrap();
        let (status, view) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(choose("voice_front", "openai")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        // What was left open is filled with what the service recommends.
        assert_eq!(view["settings"]["model_id"], "gpt-live-1.2");
        assert!(!view.to_string().contains("sk-test"));
        let (_, mode) = get_json(&app, "/api/v1/voice", &person).await;
        assert_eq!(mode["mode"], "voice_front");

        // Amazon's voice does not take the Bedrock key of the written
        // calls: it needs an access key of its own, and says so plainly.
        let (status, body) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(choose("speech_to_speech", "bedrock")),
        )
        .await;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("voice.aws_access_key_needed"))
        );
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("access key")
        );
        let with_key = |id: &str, secret: &str, region: &str| {
            json!({ "kind": "speech_to_speech", "provider_id": "bedrock",
                    "aws_access_key_id": id, "aws_secret_access_key": secret, "aws_region": region })
        };
        for (input, code) in [
            (
                with_key("AKIDEXAMPLE", "", "eu-north-1"),
                "voice.aws_access_key_incomplete",
            ),
            (
                with_key("AKIDEXAMPLE", "very-secret", "eu-central-1"),
                "voice.aws_region_not_offered",
            ),
        ] {
            let (status, body) =
                send_json(&app, "PUT", "/api/v1/voice/settings", &admin, Some(input)).await;
            assert_eq!(
                (status, body["error"]["code"].as_str()),
                (StatusCode::BAD_REQUEST, Some(code))
            );
        }
        // What was refused changed nothing.
        let (_, mode) = get_json(&app, "/api/v1/voice", &person).await;
        assert_eq!(mode["mode"], "voice_front");

        let (status, view) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(with_key("AKIDEXAMPLE", "very-secret", "eu-north-1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["settings"]["aws_access_key_set"], true);
        assert_eq!(view["settings"]["aws_region"], "eu-north-1");
        assert_eq!(view["ready"], true);
        // The secret is never given out again, and is not stored as it is.
        assert!(!view.to_string().contains("very-secret"));
        let stored: String = sqlx::query_scalar("SELECT aws_secret_encrypted FROM voice_settings")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert!(!stored.is_empty() && !stored.contains("very-secret"));
        // Changing something else keeps the key that is stored.
        let (status, view) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(json!({ "kind": "speech_to_speech", "provider_id": "bedrock", "voice": "tina" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["settings"]["aws_access_key_set"], true);
        let (_, mode) = get_json(&app, "/api/v1/voice", &person).await;
        assert_eq!(mode["mode"], "speech_to_speech");

        // With that key Amazon's voice can stand in front as well, and a
        // model that thinks can be chosen beside it.
        let (status, view) = send_json(
            &app,
            "PUT",
            "/api/v1/voice/settings",
            &admin,
            Some(json!({ "kind": "voice_front", "provider_id": "bedrock",
                         "thinking_provider_id": "bedrock", "thinking_model_id": "some-model" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["settings"]["model_id"], "amazon.nova-2-5-sonic");
        assert_eq!(view["settings"]["voice"], "tiffany");
        assert_eq!(view["settings"]["thinking_model_id"], "some-model");
        assert_eq!(view["ready"], true);
        let (_, mode) = get_json(&app, "/api/v1/voice", &person).await;
        assert_eq!(mode["mode"], "voice_front");
    }

    #[tokio::test]
    async fn an_administrator_can_try_the_voice_service_and_is_told_why_it_refuses() {
        let app = test_app().await;
        let person = cookie(&app, &app.user_id).await;
        let (status, _) =
            send_json(&app, "POST", "/api/v1/voice/settings/check", &person, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let admin = cookie(&app, &app.user_id).await;
        let check = async || {
            send_json(&app, "POST", "/api/v1/voice/settings/check", &admin, None)
                .await
                .1
        };

        // Nothing chosen yet.
        let answer = check().await;
        assert_eq!(
            (answer["ok"].as_bool(), answer["reason"].as_str()),
            (Some(false), Some("not_set_up"))
        );

        let fake = with_voice(&app).await;
        let mut timing = app.state.voice.timing();
        timing.check_wait = Duration::from_millis(150);
        app.state.voice.set_timing(timing);
        assert_eq!(check().await, json!({ "ok": true }));
        let (_, view) = get_json(&app, "/api/v1/voice/settings", &admin).await;
        assert!(view["problem"].is_null());

        // The service does not take the key.
        fake.answer_next(
            401,
            "",
            r#"{"error":{"message":"Incorrect API key provided: sk-te**st.","type":"invalid_request_error","code":"invalid_api_key"}}"#,
        );
        let answer = check().await;
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["reason"], "credentials");
        // What happened and what to do, in plain words; nothing of the key
        // and nothing of what the service wrote.
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains("access key"), "{message}");
        assert!(!answer.to_string().contains("sk-te"));
        // The administrator also sees it beside the setting.
        let (_, view) = get_json(&app, "/api/v1/voice/settings", &admin).await;
        assert_eq!(view["problem"]["reason"], "credentials");
        assert!(view["problem"]["at"].is_string());

        // In German for someone whose Selu speaks German.
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        let german = cookie(&app, &app.user_id).await;
        fake.answer_next(
            404,
            "",
            r#"{"error":{"message":"The model does not exist.","code":"model_not_found"}}"#,
        );
        let (_, answer) =
            send_json(&app, "POST", "/api/v1/voice/settings/check", &german, None).await;
        assert_eq!(answer["reason"], "model_unavailable");
        assert!(answer["message"].as_str().unwrap().contains("Sprachmodell"));

        // It works again: the note is gone.
        assert_eq!(check().await, json!({ "ok": true }));
        let (_, view) = get_json(&app, "/api/v1/voice/settings", &admin).await;
        assert!(view["problem"].is_null());
    }

    #[tokio::test]
    async fn a_run_can_be_stopped_and_new_words_can_replace_it() {
        let app = test_app().await;
        let person = cookie(&app, &app.user_id).await;
        let (_, thread) = crate::agents::main_thread::get_or_create(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let send = |text: &str, interrupt: bool| json!({ "text": text, "client_message_id": uuid::Uuid::new_v4().to_string(), "interrupt": interrupt });
        let status_of = async |run_id: &str| -> String {
            sqlx::query_scalar("SELECT status FROM conversation_runs WHERE id = ?")
                .bind(run_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap()
        };
        let messages = format!("/api/v1/conversations/{thread}/messages");

        let _held = app.model.hold_next().await;
        let (status, first) = send_json(
            &app,
            "POST",
            &messages,
            &person,
            Some(send("Write a long story.", false)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let first = first["run"]["id"].as_str().unwrap().to_string();
        let thinking = async |calls: usize| {
            for _ in 0..200 {
                if app.model.calls().await.len() == calls {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            panic!("the model was never asked");
        };
        thinking(1).await;
        // A second message does not replace the first: the turn that is
        // running is handed it, and the message is in the conversation.
        let (status, body) = send_json(
            &app,
            "POST",
            &messages,
            &person,
            Some(send("Another.", false)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["meanwhile"], true);
        assert_eq!(body["run"]["id"], first.as_str());
        assert_eq!(body["run"]["status"], "running");
        let (_, listed) = get_json(&app, &messages, &person).await;
        let written: Vec<&str> = listed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap())
            .collect();
        assert_eq!(written, ["Write a long story.", "Another."]);
        // Sent again by an app that did not hear the answer: still once.
        let again = json!({ "text": "Another.", "client_message_id": listed["messages"][1]["id"] });
        let (status, body) = send_json(&app, "POST", &messages, &person, Some(again)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["meanwhile"], true);
        let (_, listed) = get_json(&app, &messages, &person).await;
        assert_eq!(listed["messages"].as_array().unwrap().len(), 2);
        // A message that says it replaces what is under way still does.
        let (status, second) = send_json(
            &app,
            "POST",
            &messages,
            &person,
            Some(send("No, a short poem.", true)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(status_of(&first).await, "cancelled");
        let second = second["run"]["id"].as_str().unwrap().to_string();
        for _ in 0..200 {
            if status_of(&second).await == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(status_of(&second).await, "completed");

        // And a run can simply be stopped.
        let _held = app.model.hold_next().await;
        let (_, third) = send_json(
            &app,
            "POST",
            &messages,
            &person,
            Some(send("Tell me everything.", false)),
        )
        .await;
        let third = third["run"]["id"].as_str().unwrap().to_string();
        thinking(3).await;
        let (status, stopped) = send_json(
            &app,
            "POST",
            &format!("/api/v1/conversations/{thread}/stop"),
            &person,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stopped["stopped_run_ids"], json!([third]));
        for _ in 0..200 {
            if status_of(&third).await == "cancelled" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(status_of(&third).await, "cancelled");
    }
}
