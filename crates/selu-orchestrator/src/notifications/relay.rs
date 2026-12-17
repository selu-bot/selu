//! The push relay: the one hop between this server and a phone's push
//! service, and the one place in this server that talks to it.
//!
//! Two protocols exist side by side, chosen by one setting
//! (`SELU__PUSH__RELAY_PROTOCOL`):
//!
//! - `v2` — the default: a stateless forwarder. Every request names the
//!   phone's token, carries the finished notification as an opaque body, and
//!   is signed with this instance's key ([`super::signing`]). The relay
//!   never sees what a card says.
//! - `v1` — the relay as first released, only when set explicitly. It keeps
//!   a table of phones, is told title and body in the clear and builds the
//!   notification itself.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::OnceCell;

use crate::notifications::signing::{self, InstanceKey};
use crate::permissions::store::CredentialStore;

/// Which of the relay's two protocols this server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    V1,
    V2,
}

impl Protocol {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "v1" | "1" => Some(Self::V1),
            "v2" | "2" => Some(Self::V2),
            _ => None,
        }
    }
}

/// One card for one device, as the v1 relay wants it: in the clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePush {
    pub instance_id: String,
    pub device_token: String,
    pub pipe_id: String,
    pub card_id: String,
    pub title: String,
    pub body: String,
}

/// What the v1 relay can be asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Legacy {
    /// A notification for one phone (`/push-device`).
    Card(DevicePush),
    /// Show "working on it" on one phone (`/start-activity`).
    ActivityStart {
        instance_id: String,
        device_token: String,
        pipe_id: String,
        thread_id: String,
        run_id: String,
        title: String,
    },
    /// The run is over, on every phone that shows it (`/push`).
    ActivityEnd {
        instance_id: String,
        pipe_id: String,
        thread_id: String,
        run_id: String,
        body: String,
    },
}

/// The kind of push the phone's push service is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushType {
    /// A notification the user sees.
    Alert,
    /// Nothing to see: a hint that wakes the app, if the phone feels like it.
    Background,
    /// Start, update or end what the Lock Screen shows for something under way.
    LiveActivity,
    /// Nothing to see either: the phone's widgets are told to read again.
    Widgets,
}

impl PushType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::Background => "background",
            Self::LiveActivity => "liveactivity",
            Self::Widgets => "widgets",
        }
    }

    /// The push service's priority: 10 is "now", 5 is "when convenient".
    /// What a push for the Lock Screen gets depends on what it says: see
    /// [`SignedPush::priority`].
    fn priority(self) -> u8 {
        match self {
            Self::Alert | Self::LiveActivity => 10,
            // The push service refuses a silent push sent as urgent.
            Self::Background | Self::Widgets => 5,
        }
    }
}

/// One finished notification for one token, as the v2 relay forwards it.
/// Nothing in here may be card text: `payload` is what the push service and
/// the relay get to see.
#[derive(Debug, Clone, PartialEq)]
pub struct SignedPush {
    /// The token of the phone, of its "start an activity" channel, or of one
    /// running activity.
    pub device_token: String,
    /// `sandbox` or `production`, as the phone reported it.
    pub environment: String,
    pub push_type: PushType,
    pub category: Option<String>,
    pub interruption: Option<String>,
    pub collapse_id: Option<String>,
    /// Only read for an update of something on the Lock Screen: this one
    /// cannot wait for a convenient moment.
    pub urgent: bool,
    /// The complete body for the push service. Forwarded as it is.
    pub payload: Value,
}

impl SignedPush {
    /// The push service's priority: 10 is "now", 5 is "when convenient".
    ///
    /// The phone's system allows only so many "now" pushes an hour for what
    /// is on the Lock Screen and holds back an app that sends more; "when
    /// convenient" ones do not count. So an update that only keeps the
    /// picture current is sent as 5, and 10 is kept for what the user is
    /// waiting to see: the start, the end, an update that alerts, and one
    /// its sender marked `urgent`.
    pub(crate) fn priority(&self) -> u8 {
        if self.push_type != PushType::LiveActivity {
            return self.push_type.priority();
        }
        let aps = &self.payload["aps"];
        let routine = aps["event"] == "update" && aps.get("alert").is_none() && !self.urgent;
        if routine { 5 } else { 10 }
    }
}

/// One thing for the relay, in the protocol it speaks.
#[derive(Debug, Clone, PartialEq)]
pub enum Push {
    V1(Legacy),
    V2(SignedPush),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayOutcome {
    Delivered,
    /// The push service no longer knows this token: the app is gone.
    Unregistered,
    /// Will never work as it is; a stable code says why.
    Refused(&'static str),
    /// Worth another try; a stable code, never a raw error.
    Failed(&'static str),
}

#[async_trait]
pub trait PushRelay: Send + Sync {
    /// Which kind of [`Push`] this relay takes.
    fn protocol(&self) -> Protocol;
    /// Whether pushes go straight to the push service with a key of the
    /// user's own instead of through the relay.
    fn own_key(&self) -> bool {
        false
    }
    async fn send(&self, push: &Push) -> RelayOutcome;
}

/// The code of a v1 answer that says the push service took nothing. That
/// relay answers this for every failure, a token nobody holds any more
/// among them, so the outbox counts these to find a phone that is gone.
pub const NOT_DELIVERED: &str = "relay.not_delivered";

/// The value sent as `thread_id` for a card on v1. That relay hands
/// `thread_id` to the app unchanged, so this is how a tap finds its card.
pub fn card_thread_ref(card_id: &str) -> String {
    format!("card:{card_id}")
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_default()
}

/// The relay for the configured protocol.
pub fn from_config(
    config: &crate::config::PushConfig,
    db: &SqlitePool,
    credentials: &CredentialStore,
) -> Arc<dyn PushRelay> {
    match crate::notifications::own_key::OwnKeySettings::from_config(config) {
        Ok(Some(settings)) => {
            match crate::notifications::own_key::OwnKeySender::load(&settings) {
                Ok(sender) => {
                    tracing::info!("Phones are notified with this server's own push key");
                    return Arc::new(sender);
                }
                // The reason never contains anything from the file.
                Err(reason) => tracing::error!(
                    "The own push key cannot be used ({reason}); notifications go through the relay"
                ),
            }
        }
        Ok(None) => {}
        Err(missing) => tracing::error!(
            "An own push key needs all four settings; missing: {}. Notifications go through the relay",
            missing.join(", ")
        ),
    }
    let protocol = Protocol::parse(&config.relay_protocol).unwrap_or_else(|| {
        tracing::warn!("SELU__PUSH__RELAY_PROTOCOL must be v1 or v2; using v2");
        Protocol::V2
    });
    match protocol {
        Protocol::V1 => Arc::new(LegacyRelay::new(&config.relay_url)),
        Protocol::V2 => Arc::new(SignedRelay::new(
            &config.relay_url,
            db.clone(),
            credentials.clone(),
        )),
    }
}

// ── v1 ───────────────────────────────────────────────────────────────────────

/// The relay's v1 endpoints: `/push-device`, `/start-activity`, `/push`.
pub struct LegacyRelay {
    base_url: String,
    http: reqwest::Client,
}

impl LegacyRelay {
    pub fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http: http_client(),
        }
    }
}

#[async_trait]
impl PushRelay for LegacyRelay {
    fn protocol(&self) -> Protocol {
        Protocol::V1
    }

    async fn send(&self, push: &Push) -> RelayOutcome {
        let Push::V1(legacy) = push else {
            return RelayOutcome::Refused("relay.wrong_protocol");
        };
        let (path, instance_id, payload) = match legacy {
            Legacy::Card(card) => (
                "push-device",
                &card.instance_id,
                json!({
                    "instance_id": card.instance_id,
                    "device_token": card.device_token,
                    "pipe_id": card.pipe_id,
                    "thread_id": card_thread_ref(&card.card_id),
                    "card_id": card.card_id,
                    "title": card.title,
                    "body": card.body,
                }),
            ),
            Legacy::ActivityStart {
                instance_id,
                device_token,
                pipe_id,
                thread_id,
                run_id,
                title,
            } => (
                "start-activity",
                instance_id,
                json!({
                    "instance_id": instance_id,
                    "pipe_id": pipe_id,
                    "thread_id": thread_id,
                    "run_id": run_id,
                    "thread_title": title,
                    "device_token": device_token,
                }),
            ),
            Legacy::ActivityEnd {
                instance_id,
                pipe_id,
                thread_id,
                run_id,
                body,
            } => (
                "push",
                instance_id,
                json!({
                    "instance_id": instance_id,
                    "pipe_id": pipe_id,
                    "thread_id": thread_id,
                    "run_id": run_id,
                    "event": "end",
                    "title": "selu",
                    "body": body,
                }),
            ),
        };
        let response = match self
            .http
            .post(format!("{}/{path}", self.base_url))
            .header("X-Instance-Id", instance_id)
            .json(&payload)
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return RelayOutcome::Failed("relay.unreachable"),
        };
        if !response.status().is_success() {
            return RelayOutcome::Failed("relay.rejected");
        }
        if !matches!(legacy, Legacy::Card(_)) {
            return RelayOutcome::Delivered;
        }
        // The relay answers 200 with `delivered: 0` when the push service
        // refused the notification.
        match response.json::<Value>().await {
            Ok(body) if body.get("delivered").and_then(|n| n.as_u64()) == Some(0) => {
                RelayOutcome::Failed(NOT_DELIVERED)
            }
            Ok(_) => RelayOutcome::Delivered,
            Err(_) => RelayOutcome::Failed("relay.unreadable_answer"),
        }
    }
}

// ── v2 ───────────────────────────────────────────────────────────────────────

/// The header names of a v2 request.
pub const HEADER_INSTANCE: &str = "x-selu-instance";
pub const HEADER_TIMESTAMP: &str = "x-selu-timestamp";
pub const HEADER_KEY: &str = "x-selu-key";
pub const HEADER_SIGNATURE: &str = "x-selu-signature";

/// What is signed: the timestamp as sent, a dot, and the body as sent.
pub fn signature_input(timestamp: &str, body: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(timestamp.len() + 1 + body.len());
    input.extend_from_slice(timestamp.as_bytes());
    input.push(b'.');
    input.extend_from_slice(body);
    input
}

/// The relay's v2 endpoint: `POST <relay url>/v2/push`, signed.
pub struct SignedRelay {
    base_url: String,
    http: reqwest::Client,
    db: SqlitePool,
    credentials: CredentialStore,
    key: OnceCell<InstanceKey>,
}

impl SignedRelay {
    pub fn new(base_url: &str, db: SqlitePool, credentials: CredentialStore) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http: http_client(),
            db,
            credentials,
            key: OnceCell::new(),
        }
    }

    /// The request body for one push. Field order is fixed by the struct of
    /// the message, and the bytes signed are the bytes sent.
    fn body(instance_id: &str, push: &SignedPush) -> Value {
        json!({
            "instance_id": instance_id,
            "device_token": push.device_token,
            "environment": push.environment,
            "push_type": push.push_type.as_str(),
            "priority": push.priority(),
            "category": push.category,
            "interruption_level": push.interruption,
            "collapse_id": push.collapse_id,
            "payload": push.payload,
        })
    }
}

#[async_trait]
impl PushRelay for SignedRelay {
    fn protocol(&self) -> Protocol {
        Protocol::V2
    }

    async fn send(&self, push: &Push) -> RelayOutcome {
        let Push::V2(push) = push else {
            return RelayOutcome::Refused("relay.wrong_protocol");
        };
        let Ok(instance_id) = crate::persistence::db::get_instance_id(&self.db).await else {
            return RelayOutcome::Failed("outbox.storage");
        };
        let key = match self
            .key
            .get_or_try_init(|| signing::load_or_create(&self.db, &self.credentials))
            .await
        {
            Ok(key) => key,
            Err(error) => {
                // The error names what failed, never the key.
                tracing::error!("The relay signing key is not usable: {error:#}");
                return RelayOutcome::Failed("relay.no_signing_key");
            }
        };
        let Ok(body) = serde_json::to_vec(&Self::body(&instance_id, push)) else {
            return RelayOutcome::Refused("relay.unsendable");
        };
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let signature = key.sign(&signature_input(&timestamp, &body));
        let response = match self
            .http
            .post(format!("{}/v2/push", self.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(HEADER_INSTANCE, &instance_id)
            .header(HEADER_TIMESTAMP, &timestamp)
            .header(HEADER_KEY, key.public_key())
            .header(HEADER_SIGNATURE, signature)
            .body(body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => return RelayOutcome::Failed("relay.unreachable"),
        };
        match response.status().as_u16() {
            200..=299 => RelayOutcome::Delivered,
            410 => RelayOutcome::Unregistered,
            401 | 403 => RelayOutcome::Failed("relay.signature_rejected"),
            400 | 413 | 422 => RelayOutcome::Refused("relay.refused"),
            _ => RelayOutcome::Failed("relay.rejected"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use ring::signature::{ED25519, UnparsedPublicKey};
    use std::collections::HashMap;
    use tokio::sync::Mutex;

    /// A relay that records what it was asked to send.
    pub(crate) struct RecordingRelay {
        protocol: Protocol,
        /// The cards sent the v1 way.
        pub sent: Mutex<Vec<DevicePush>>,
        /// Everything sent, in order.
        pub all: Mutex<Vec<Push>>,
        /// How many of the next pushes fail before one succeeds.
        pub failures_left: Mutex<u32>,
        /// Tokens the push service no longer knows.
        pub gone: Mutex<Vec<String>>,
        /// Tokens the v1 relay answers `delivered: 0` for, whatever the
        /// reason — it does not say.
        pub undelivered: Mutex<Vec<String>>,
    }

    impl RecordingRelay {
        pub(crate) fn failing(times: u32) -> Arc<Self> {
            Self::speaking(Protocol::V1, times)
        }

        pub(crate) fn speaking(protocol: Protocol, failures: u32) -> Arc<Self> {
            Arc::new(Self {
                protocol,
                sent: Mutex::new(Vec::new()),
                all: Mutex::new(Vec::new()),
                failures_left: Mutex::new(failures),
                gone: Mutex::new(Vec::new()),
                undelivered: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl PushRelay for RecordingRelay {
        fn protocol(&self) -> Protocol {
            self.protocol
        }

        async fn send(&self, push: &Push) -> RelayOutcome {
            let mut failures_left = self.failures_left.lock().await;
            if *failures_left > 0 {
                *failures_left -= 1;
                return RelayOutcome::Failed("relay.unreachable");
            }
            if let Push::V2(signed) = push {
                if self.gone.lock().await.contains(&signed.device_token) {
                    return RelayOutcome::Unregistered;
                }
            }
            if let Push::V1(Legacy::Card(card)) = push {
                if self.undelivered.lock().await.contains(&card.device_token) {
                    return RelayOutcome::Failed(NOT_DELIVERED);
                }
                self.sent.lock().await.push(card.clone());
            }
            self.all.lock().await.push(push.clone());
            RelayOutcome::Delivered
        }
    }

    /// One request the fake relay accepted.
    #[derive(Debug, Clone)]
    pub(crate) struct Accepted {
        /// The body exactly as it arrived.
        pub raw: String,
        pub body: Value,
    }

    /// A stand-in for relay v2 that does what the real one has to do: pin
    /// the first public key it sees per instance, and forward only what is
    /// signed with it inside the time window.
    #[derive(Default)]
    pub(crate) struct FakeRelayV2 {
        pub accepted: Mutex<Vec<Accepted>>,
        pub pinned: Mutex<HashMap<String, String>>,
    }

    /// How far a request's timestamp may be from the relay's clock.
    const WINDOW_SECONDS: i64 = 300;

    impl FakeRelayV2 {
        /// Start it; returns the relay and the base URL to configure.
        pub(crate) async fn start() -> (Arc<Self>, String) {
            use axum::{Router, body::Bytes, http::HeaderMap, http::StatusCode, routing::post};
            let relay = Arc::new(Self::default());
            let handler = relay.clone();
            let app = Router::new().route(
                "/api/relay/v2/push",
                post(move |headers: HeaderMap, body: Bytes| {
                    let relay = handler.clone();
                    async move {
                        match relay.check(&headers, &body).await {
                            Ok(parsed) => {
                                // A token Apple calls bad: this one push
                                // cannot be delivered, as the real relay
                                // answers it.
                                if parsed["device_token"] == "bad" {
                                    return (
                                        StatusCode::UNPROCESSABLE_ENTITY,
                                        axum::Json(
                                            json!({ "ok": false, "error": "apns.bad_token" }),
                                        ),
                                    );
                                }
                                if parsed["device_token"] == "dead" {
                                    return (
                                        StatusCode::GONE,
                                        axum::Json(json!({ "ok": false, "error": "unregistered" })),
                                    );
                                }
                                relay.accepted.lock().await.push(Accepted {
                                    raw: String::from_utf8_lossy(&body).to_string(),
                                    body: parsed,
                                });
                                (StatusCode::OK, axum::Json(json!({ "ok": true })))
                            }
                            Err(code) => (
                                StatusCode::UNAUTHORIZED,
                                axum::Json(json!({ "ok": false, "error": code })),
                            ),
                        }
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            (relay, format!("http://{address}/api/relay"))
        }

        async fn check(
            &self,
            headers: &axum::http::HeaderMap,
            body: &[u8],
        ) -> Result<Value, &'static str> {
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .ok_or("missing_header")
            };
            let instance = header(HEADER_INSTANCE)?;
            let timestamp = header(HEADER_TIMESTAMP)?;
            let key = header(HEADER_KEY)?;
            let signature = header(HEADER_SIGNATURE)?;
            let sent_at: i64 = timestamp.parse().map_err(|_| "bad_timestamp")?;
            if (chrono::Utc::now().timestamp() - sent_at).abs() > WINDOW_SECONDS {
                return Err("stale_timestamp");
            }
            // The first key seen for an instance is the only one from then on.
            let mut pinned = self.pinned.lock().await;
            let pinned_key = pinned
                .entry(instance.to_string())
                .or_insert_with(|| key.to_string())
                .clone();
            drop(pinned);
            if pinned_key != key {
                return Err("key_mismatch");
            }
            let public = STANDARD.decode(&pinned_key).map_err(|_| "bad_key")?;
            let signature = STANDARD.decode(signature).map_err(|_| "bad_signature")?;
            UnparsedPublicKey::new(&ED25519, &public)
                .verify(&signature_input(timestamp, body), &signature)
                .map_err(|_| "bad_signature")?;
            let parsed: Value = serde_json::from_slice(body).map_err(|_| "bad_body")?;
            if parsed["instance_id"] != instance {
                return Err("instance_mismatch");
            }
            Ok(parsed)
        }
    }

    fn signed_push(token: &str) -> Push {
        Push::V2(SignedPush {
            device_token: token.into(),
            environment: "sandbox".into(),
            push_type: PushType::Alert,
            category: Some("SELU_HEADSUP".into()),
            interruption: Some("active".into()),
            collapse_id: Some("card-1".into()),
            urgent: false,
            payload: json!({ "aps": { "alert": { "title": "Selu", "body": "Something new for you" } } }),
        })
    }

    #[test]
    fn only_a_routine_update_on_the_lock_screen_is_sent_when_convenient() {
        let push = |push_type, urgent, aps: Value| SignedPush {
            device_token: "token".into(),
            environment: "sandbox".into(),
            push_type,
            category: None,
            interruption: None,
            collapse_id: None,
            urgent,
            payload: json!({ "aps": aps }),
        };
        let live = |urgent, aps: Value| push(PushType::LiveActivity, urgent, aps).priority();
        let state = json!({ "title": "Leave for the dentist" });

        assert_eq!(
            live(false, json!({ "event": "update", "content-state": state })),
            5
        );
        // Marked as one that cannot wait.
        assert_eq!(
            live(true, json!({ "event": "update", "content-state": state })),
            10
        );
        // It alerts: the user is meant to look now.
        assert_eq!(
            live(
                false,
                json!({ "event": "update", "content-state": state, "alert": { "title": "Selu", "body": "Time to go" } })
            ),
            10
        );
        // The start and the end, whatever else is said.
        for event in ["start", "end"] {
            assert_eq!(
                live(false, json!({ "event": event, "content-state": state })),
                10
            );
        }

        // Every other kind keeps its one priority; `urgent` does not make a
        // silent push urgent, which the push service would refuse.
        let aps = json!({ "content-available": 1 });
        assert_eq!(push(PushType::Alert, false, aps.clone()).priority(), 10);
        assert_eq!(push(PushType::Background, true, aps.clone()).priority(), 5);
        assert_eq!(push(PushType::Widgets, true, aps).priority(), 5);
    }

    #[tokio::test]
    async fn a_v2_push_is_signed_with_the_instance_key_and_forwarded_as_it_is() {
        let app = crate::proactive::test_support::test_app().await;
        let (fake, url) = FakeRelayV2::start().await;
        let relay = SignedRelay::new(
            &format!("{url}/"),
            app.state.db.clone(),
            app.state.credentials.clone(),
        );
        assert_eq!(relay.protocol(), Protocol::V2);
        assert_eq!(
            relay.send(&signed_push("token-1")).await,
            RelayOutcome::Delivered
        );
        // The same key signs the next one: the pin holds.
        assert_eq!(
            relay.send(&signed_push("token-2")).await,
            RelayOutcome::Delivered
        );

        let instance_id = crate::persistence::db::get_instance_id(&app.state.db)
            .await
            .unwrap();
        let accepted = fake.accepted.lock().await;
        assert_eq!(accepted.len(), 2);
        assert_eq!(
            accepted[0].body,
            json!({
                "instance_id": instance_id,
                "device_token": "token-1",
                "environment": "sandbox",
                "push_type": "alert",
                "priority": 10,
                "category": "SELU_HEADSUP",
                "interruption_level": "active",
                "collapse_id": "card-1",
                "payload": { "aps": { "alert": { "title": "Selu", "body": "Something new for you" } } },
            })
        );
        assert_eq!(fake.pinned.lock().await.len(), 1);

        // A token the push service no longer knows is reported as such.
        assert_eq!(
            relay.send(&signed_push("dead")).await,
            RelayOutcome::Unregistered
        );
        // A v1 push is not something this relay takes.
        let v1 = Push::V1(Legacy::ActivityEnd {
            instance_id: instance_id.clone(),
            pipe_id: "p".into(),
            thread_id: "t".into(),
            run_id: "r".into(),
            body: "done".into(),
        });
        assert_eq!(
            relay.send(&v1).await,
            RelayOutcome::Refused("relay.wrong_protocol")
        );
        // Nobody home is worth another try.
        let nobody = SignedRelay::new(
            "http://127.0.0.1:1/api/relay",
            app.state.db.clone(),
            app.state.credentials.clone(),
        );
        assert_eq!(
            nobody.send(&signed_push("token-1")).await,
            RelayOutcome::Failed("relay.unreachable")
        );
    }

    #[tokio::test]
    async fn a_forged_stale_or_foreign_request_is_rejected_by_the_relay() {
        let app = crate::proactive::test_support::test_app().await;
        let (fake, url) = FakeRelayV2::start().await;
        let relay = SignedRelay::new(&url, app.state.db.clone(), app.state.credentials.clone());
        assert_eq!(
            relay.send(&signed_push("token-1")).await,
            RelayOutcome::Delivered
        );

        let instance_id = crate::persistence::db::get_instance_id(&app.state.db)
            .await
            .unwrap();
        let key = signing::load_or_create(&app.state.db, &app.state.credentials)
            .await
            .unwrap();
        let body = fake.accepted.lock().await[0].raw.clone();
        let now = chrono::Utc::now().timestamp();
        let http = reqwest::Client::new();
        let post = |timestamp: String, public: String, signature: String, body: String| {
            let request = http
                .post(format!("{url}/v2/push"))
                .header(HEADER_INSTANCE, &instance_id)
                .header(HEADER_TIMESTAMP, timestamp)
                .header(HEADER_KEY, public)
                .header(HEADER_SIGNATURE, signature)
                .body(body);
            async move { request.send().await.unwrap().status().as_u16() }
        };
        let stamp = now.to_string();
        let good = key.sign(&signature_input(&stamp, body.as_bytes()));
        // The request as the client sends it passes.
        assert_eq!(
            post(stamp.clone(), key.public_key(), good.clone(), body.clone()).await,
            200
        );
        // The same signature over another body does not.
        let forged = body.replace("token-1", "token-9");
        assert_eq!(
            post(stamp.clone(), key.public_key(), good.clone(), forged).await,
            401
        );
        // Nor with another time than the one that was signed.
        assert_eq!(
            post(
                (now + 1).to_string(),
                key.public_key(),
                good.clone(),
                body.clone()
            )
            .await,
            401
        );
        // No signature at all.
        let unsigned = http
            .post(format!("{url}/v2/push"))
            .header(HEADER_INSTANCE, &instance_id)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(unsigned.status().as_u16(), 401);
        // A correctly signed request that is too old.
        let old = (now - 3600).to_string();
        let old_signature = key.sign(&signature_input(&old, body.as_bytes()));
        assert_eq!(
            post(old, key.public_key(), old_signature, body.clone()).await,
            401
        );
        // Someone else's key claiming this instance: the pinned key wins.
        let other = crate::proactive::test_support::test_app().await;
        let other_key = signing::load_or_create(&other.state.db, &other.state.credentials)
            .await
            .unwrap();
        assert_ne!(other_key.public_key(), key.public_key());
        let theirs = other_key.sign(&signature_input(&stamp, body.as_bytes()));
        assert_eq!(post(stamp, other_key.public_key(), theirs, body).await, 401);
        // Only the two honest requests were forwarded.
        assert_eq!(fake.accepted.lock().await.len(), 2);
    }

    #[tokio::test]
    async fn the_v1_endpoints_get_what_they_always_got() {
        use axum::{Json, Router, routing::post};
        let received = Arc::new(Mutex::new(Vec::<(String, Option<String>, Value)>::new()));
        let record = |path: &'static str| {
            let sink = received.clone();
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                    let sink = sink.clone();
                    async move {
                        let header = headers
                            .get("x-instance-id")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string);
                        let delivered = if body["device_token"] == "dead" { 0 } else { 1 };
                        sink.lock().await.push((path.to_string(), header, body));
                        Json(json!({ "ok": true, "delivered": delivered }))
                    }
                },
            )
        };
        let app = Router::new()
            .route("/api/relay/push-device", record("push-device"))
            .route("/api/relay/start-activity", record("start-activity"))
            .route("/api/relay/push", record("push"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let relay = LegacyRelay::new(&format!("http://{address}/api/relay/"));
        assert_eq!(relay.protocol(), Protocol::V1);
        let mut card = DevicePush {
            instance_id: "instance-1".into(),
            device_token: "token-1".into(),
            pipe_id: "pipe-1".into(),
            card_id: "card-1".into(),
            title: "Two things at once".into(),
            body: "Dentist and review overlap.".into(),
        };
        assert_eq!(
            relay.send(&Push::V1(Legacy::Card(card.clone()))).await,
            RelayOutcome::Delivered
        );
        card.device_token = "dead".into();
        assert_eq!(
            relay.send(&Push::V1(Legacy::Card(card.clone()))).await,
            RelayOutcome::Failed("relay.not_delivered")
        );
        assert_eq!(
            relay
                .send(&Push::V1(Legacy::ActivityStart {
                    instance_id: "instance-1".into(),
                    device_token: "token-1".into(),
                    pipe_id: "pipe-1".into(),
                    thread_id: "thread-1".into(),
                    run_id: "run-1".into(),
                    title: "Plan the trip".into(),
                }))
                .await,
            RelayOutcome::Delivered
        );
        assert_eq!(
            relay
                .send(&Push::V1(Legacy::ActivityEnd {
                    instance_id: "instance-1".into(),
                    pipe_id: "pipe-1".into(),
                    thread_id: "thread-1".into(),
                    run_id: "run-1".into(),
                    body: "Agent completed".into(),
                }))
                .await,
            RelayOutcome::Delivered
        );
        assert_eq!(
            relay.send(&signed_push("token-1")).await,
            RelayOutcome::Refused("relay.wrong_protocol")
        );

        let received = received.lock().await;
        let (path, header, body) = &received[0];
        assert_eq!(path, "push-device");
        assert_eq!(header.as_deref(), Some("instance-1"));
        assert_eq!(body["title"], "Two things at once");
        assert_eq!(body["body"], "Dentist and review overlap.");
        assert_eq!(body["thread_id"], "card:card-1");
        assert_eq!(body["card_id"], "card-1");
        assert_eq!(body["instance_id"], "instance-1");
        assert_eq!(received[2].0, "start-activity");
        assert_eq!(
            received[2].2,
            json!({
                "instance_id": "instance-1", "pipe_id": "pipe-1", "thread_id": "thread-1",
                "run_id": "run-1", "thread_title": "Plan the trip", "device_token": "token-1",
            })
        );
        assert_eq!(received[3].0, "push");
        assert_eq!(
            received[3].2,
            json!({
                "instance_id": "instance-1", "pipe_id": "pipe-1", "thread_id": "thread-1",
                "run_id": "run-1", "event": "end", "title": "selu", "body": "Agent completed",
            })
        );
        assert_eq!(received.len(), 4);

        let nobody_home = LegacyRelay::new("http://127.0.0.1:1/api/relay");
        assert_eq!(
            nobody_home.send(&Push::V1(Legacy::Card(card))).await,
            RelayOutcome::Failed("relay.unreachable")
        );
    }

    #[test]
    fn the_protocol_is_one_setting() {
        assert_eq!(Protocol::parse("v1"), Some(Protocol::V1));
        assert_eq!(Protocol::parse(" V2 "), Some(Protocol::V2));
        assert_eq!(Protocol::parse("2"), Some(Protocol::V2));
        assert_eq!(Protocol::parse("v3"), None);
        assert_eq!(
            Protocol::parse(&crate::config::PushConfig::default().relay_protocol),
            Some(Protocol::V2),
            "unset means v2"
        );
    }
}
