//! A whole Selu on a real port with stand-ins for the voice services, kept
//! running so that a real browser (or a phone) can hold voice conversations
//! with it. The web app, the API, the voice session and the adapters are the
//! real ones; only the voice service and the model are not. Nothing here
//! calls a real service, and nothing of it is in the shipped binary.
//!
//! The stand-ins live in the test build and the address of a voice service
//! can only be set there, so a Selu started the ordinary way cannot be
//! pointed at one. This is how one is run instead:
//!
//! ```sh
//! (cd ui && npm run build)
//! SELU__UI_DIR=$PWD/ui/dist SELU_STAGE_PORT=3999 SELU_STAGE_FILE=/tmp/selu-stage.json \
//!   cargo test -p selu-orchestrator voice::stage -- --ignored --nocapture
//! ```
//!
//! `SELU_STAGE_FILE` then holds the address, the control address and the
//! sign-in cookie of the one person on it (an administrator). No voice
//! service is chosen at first; choose one on the AI services page or with
//! `POST /voice`. It runs until `POST /stop` or `SELU_STAGE_SECONDS`.
//!
//! The control port plays the voice service and the world around it:
//!
//! - `POST /voice` `{"kind","provider"}` — which voice service the Selu uses
//!   (`off` | `speech_to_speech` | `voice_front`; `openai` | `bedrock`).
//! - `POST /send` — one event, as the service of the chosen kind would send
//!   it, on the connection the Selu opened last.
//! - `POST /drop` — that connection goes away without a word.
//! - `POST /refuse` `{"connections":n}` — the next n connections are refused.
//! - `POST /timing` `{"silence_ms","approval_wait_ms","tap_wait_ms"}`.
//! - `GET /state` — connections opened, bytes of sound received, the events
//!   the Selu sent, conversations held.
//! - `GET /sound` — the microphone's sound as it reached the voice service
//!   (raw 16-bit PCM, 24 kHz), kept from `POST /keep-sound` on.
//! - `POST /stop`.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use crate::proactive::test_support::{TestApp, install_fixture, test_app};
use crate::services::auth::{SESSION_COOKIE, create_session};

use super::fakes::{Conn, FakeVoice, Speaks};
use super::link::Endpoints;
use super::settings;

struct Stage {
    app: TestApp,
    realtime: FakeVoice,
    live: FakeVoice,
    nova: FakeVoice,
    /// The stand-in the Selu talks to right now.
    speaks: Mutex<Speaks>,
    stop: Notify,
}

impl Stage {
    async fn fake(&self) -> &FakeVoice {
        match *self.speaks.lock().await {
            Speaks::Realtime => &self.realtime,
            Speaks::Live => &self.live,
            Speaks::NovaSonic => &self.nova,
        }
    }

    async fn conn(&self) -> Option<Arc<Conn>> {
        self.fake().await.latest().await
    }

    /// Choose the voice service, as an administrator does, and point the
    /// Selu at the stand-in for it.
    async fn choose(&self, kind: &str, provider: &str) {
        let (speaks, model, voice) = match (kind, provider) {
            ("voice_front", _) => (Speaks::Live, "gpt-live-1.2", "nuri"),
            (_, settings::BEDROCK) => (Speaks::NovaSonic, "amazon.nova-2-5-sonic", "tina"),
            _ => (Speaks::Realtime, "gpt-realtime-2.1", "marin"),
        };
        sqlx::query(
            "UPDATE voice_settings SET kind = ?, provider_id = ?, model_id = ?, voice = ? WHERE id = 'global'",
        )
        .bind(kind)
        .bind(if kind == "off" { "" } else { provider })
        .bind(if kind == "off" { "" } else { model })
        .bind(if kind == "off" { "" } else { voice })
        .execute(&self.app.state.db)
        .await
        .expect("choose the voice service");
        self.point_at(speaks).await;
    }

    async fn point_at(&self, speaks: Speaks) {
        *self.speaks.lock().await = speaks;
        let openai = if speaks == Speaks::Live {
            &self.live
        } else {
            &self.realtime
        };
        self.app.state.voice.set_endpoints(Endpoints {
            openai_ws: openai.address.clone(),
            bedrock: self.nova.address.clone(),
            bedrock_h2_prior_knowledge: true,
        });
    }
}

type Shared = Arc<Stage>;

async fn choose_voice(State(stage): State<Shared>, Json(body): Json<Value>) -> impl IntoResponse {
    stage
        .choose(
            body["kind"].as_str().unwrap_or("speech_to_speech"),
            body["provider"].as_str().unwrap_or(settings::OPENAI),
        )
        .await;
    StatusCode::NO_CONTENT
}

async fn send(State(stage): State<Shared>, Json(event): Json<Value>) -> impl IntoResponse {
    match stage.conn().await {
        Some(conn) => {
            conn.send(event);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::CONFLICT,
    }
}

async fn drop_connection(State(stage): State<Shared>) -> impl IntoResponse {
    match stage.conn().await {
        Some(conn) => {
            conn.drop_connection();
            StatusCode::NO_CONTENT
        }
        None => StatusCode::CONFLICT,
    }
}

async fn refuse(State(stage): State<Shared>, Json(body): Json<Value>) -> impl IntoResponse {
    stage
        .fake()
        .await
        .refuse_next(body["connections"].as_u64().unwrap_or(1) as usize);
    StatusCode::NO_CONTENT
}

async fn timing(State(stage): State<Shared>, Json(body): Json<Value>) -> impl IntoResponse {
    let mut timing = stage.app.state.voice.timing();
    let ms = |name: &str| body[name].as_u64().map(Duration::from_millis);
    if let Some(silence) = ms("silence_ms") {
        timing.silence = Some(silence);
    }
    if let Some(wait) = ms("approval_wait_ms") {
        timing.approval_wait = wait;
    }
    if let Some(wait) = ms("tap_wait_ms") {
        timing.tap_wait = wait;
    }
    stage.app.state.voice.set_timing(timing);
    StatusCode::NO_CONTENT
}

async fn keep_sound(State(stage): State<Shared>) -> impl IntoResponse {
    match stage.conn().await {
        Some(conn) => {
            conn.keep_sound();
            StatusCode::NO_CONTENT
        }
        None => StatusCode::CONFLICT,
    }
}

async fn sound(State(stage): State<Shared>) -> impl IntoResponse {
    stage
        .conn()
        .await
        .map(|conn| conn.sound())
        .unwrap_or_default()
}

async fn read_state(State(stage): State<Shared>) -> Json<Value> {
    let fake = stage.fake().await;
    let conn = fake.latest().await;
    Json(json!({
        "connections": fake.opened().await,
        "closed": conn.as_ref().map(|conn| conn.is_closed()),
        "audio_bytes": conn.as_ref().map(|conn| conn.audio_bytes.load(std::sync::atomic::Ordering::SeqCst)),
        "received": match &conn { Some(conn) => conn.received().await, None => Vec::new() },
        "held": stage.app.state.voice.held(),
    }))
}

async fn stop(State(stage): State<Shared>) -> impl IntoResponse {
    stage.stop.notify_one();
    StatusCode::NO_CONTENT
}

#[tokio::test]
#[ignore = "a Selu for a real browser to talk to; see the top of this file"]
async fn stage() {
    let port: u16 = std::env::var("SELU_STAGE_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(3999);
    let app = test_app().await;
    sqlx::query(
        "UPDATE users SET is_admin = 1, display_name = 'Jan', username = 'jan' WHERE id = ?",
    )
    .bind(&app.user_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    // Both model providers "have a key", so every voice service can be chosen.
    let key = app
        .state
        .credentials
        .encrypt_raw(b"sk-stage-not-a-key")
        .unwrap();
    for provider in [settings::OPENAI, settings::BEDROCK] {
        sqlx::query(
            "INSERT INTO llm_providers (id, display_name, api_key_encrypted, base_url, active)
             VALUES (?, ?, ?, 'eu-north-1', 1)
             ON CONFLICT(id) DO UPDATE SET api_key_encrypted = excluded.api_key_encrypted, active = 1",
        )
        .bind(provider)
        .bind(provider)
        .bind(&key)
        .execute(&app.state.db)
        .await
        .unwrap();
    }
    // Amazon's voice is reached with an access key of its own.
    let secret = app
        .state
        .credentials
        .encrypt_raw(super::fakes::AWS_SECRET.as_bytes())
        .unwrap();
    sqlx::query(
        "UPDATE voice_settings SET aws_access_key_id = ?, aws_secret_encrypted = ?,
                aws_region = 'eu-north-1' WHERE id = 'global'",
    )
    .bind(super::fakes::AWS_KEY_ID)
    .bind(secret)
    .execute(&app.state.db)
    .await
    .unwrap();
    // A tool a spoken yes is enough for, and one that needs more.
    for (fixture, tool, answer) in [
        ("ledger", "add_booking", json!({ "booking_id": "b2" })),
        ("half-right", "empty_box", json!({ "emptied": true })),
    ] {
        let installed = install_fixture(&app, fixture).await;
        installed.set_up(&app).await;
        installed.fake.respond(tool, answer).await;
        // The stand-in for the skill has to outlive this loop.
        std::mem::forget(installed);
    }
    let cookie = create_session(&app.state.db, &app.user_id).await.unwrap();

    let stage = Arc::new(Stage {
        realtime: FakeVoice::start(Speaks::Realtime).await,
        live: FakeVoice::start(Speaks::Live).await,
        nova: FakeVoice::start(Speaks::NovaSonic).await,
        speaks: Mutex::new(Speaks::Realtime),
        stop: Notify::new(),
        app,
    });
    stage.point_at(Speaks::Realtime).await;

    let state = stage.app.state.clone();
    let selu = Router::new()
        .merge(crate::web::router(state.clone()))
        .merge(crate::api::router(state.clone()))
        .with_state(state.clone());
    let selu = tower::ServiceBuilder::new()
        .layer(crate::web::StripPrefixLayer { state })
        .service(selu);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("the stage's port is free");
    tokio::spawn(async move {
        axum::serve(listener, tower::make::Shared::new(selu))
            .await
            .unwrap();
    });

    let control = Router::new()
        .route("/voice", post(choose_voice))
        .route("/send", post(send))
        .route("/drop", post(drop_connection))
        .route("/refuse", post(refuse))
        .route("/timing", post(timing))
        .route("/keep-sound", post(keep_sound))
        .route("/sound", get(sound))
        .route("/state", get(read_state))
        .route("/stop", post(stop))
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024))
        .with_state(stage.clone());
    let control_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_port = control_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(control_listener, control).await.unwrap();
    });

    let facts = json!({
        "address": format!("http://localhost:{port}"),
        "control": format!("http://127.0.0.1:{control_port}"),
        "cookie": { "name": SESSION_COOKIE, "value": cookie },
        "user_id": stage.app.user_id,
    });
    println!("{facts}");
    if let Ok(path) = std::env::var("SELU_STAGE_FILE") {
        std::fs::write(path, facts.to_string()).expect("write the stage file");
    }

    let seconds = std::env::var("SELU_STAGE_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or(3600);
    tokio::select! {
        _ = stage.stop.notified() => {}
        _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
    }
}
