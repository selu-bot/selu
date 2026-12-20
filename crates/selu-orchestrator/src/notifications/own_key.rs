//! Sending to phones with a push key of one's own, without the relay.
//!
//! For people who build the phone app themselves: the app then belongs to
//! their developer account, and only a key from that account can send to
//! it. With the four `SELU__PUSH__APNS_*` settings this server hands every
//! finished notification straight to the push service — the same sealed
//! payloads the v2 relay would forward, so nothing else changes.
//!
//! The key is read from a file once at start. It is never logged, stored in
//! the database or shown anywhere.

use std::sync::Mutex;

use async_trait::async_trait;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::json;

use crate::config::PushConfig;
use crate::notifications::relay::{Protocol, Push, PushRelay, PushType, RelayOutcome, SignedPush};

/// The push service accepts a token for an hour. A new one after 50 minutes.
const TOKEN_TTL_SECS: i64 = 50 * 60;

/// The four settings, when all of them are there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnKeySettings {
    pub key_path: String,
    pub key_id: String,
    pub team_id: String,
    /// The app's bundle id.
    pub topic: String,
}

impl OwnKeySettings {
    /// `None` when none of the four is set. `Err` names the ones missing
    /// when only some are.
    pub fn from_config(config: &PushConfig) -> Result<Option<Self>, Vec<&'static str>> {
        let given = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let fields = [
            ("SELU__PUSH__APNS_KEY_PATH", given(&config.apns_key_path)),
            ("SELU__PUSH__APNS_KEY_ID", given(&config.apns_key_id)),
            ("SELU__PUSH__APNS_TEAM_ID", given(&config.apns_team_id)),
            ("SELU__PUSH__APNS_TOPIC", given(&config.apns_topic)),
        ];
        if fields.iter().all(|(_, value)| value.is_none()) {
            return Ok(None);
        }
        let missing: Vec<&'static str> = fields
            .iter()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| *name)
            .collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        let [key_path, key_id, team_id, topic] = fields.map(|(_, value)| value.unwrap_or_default());
        Ok(Some(Self {
            key_path,
            key_id,
            team_id,
            topic,
        }))
    }
}

/// The key inside a `.p8` file: the lines between the markers, decoded.
fn key_from_pem(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    STANDARD.decode(body).ok()
}

struct Token {
    value: String,
    issued_at: i64,
}

pub struct OwnKeySender {
    http: reqwest::Client,
    key: EcdsaKeyPair,
    rng: SystemRandom,
    key_id: String,
    team_id: String,
    topic: String,
    token: Mutex<Option<Token>>,
    /// Where the push service is, by environment. Only tests change it.
    sandbox_url: String,
    production_url: String,
}

impl OwnKeySender {
    /// Read the key file. The error says what is wrong with it, never what
    /// is in it.
    pub fn load(settings: &OwnKeySettings) -> Result<Self, &'static str> {
        let pem = std::fs::read_to_string(&settings.key_path)
            .map_err(|_| "the key file could not be read")?;
        Self::from_pem(&pem, &settings.key_id, &settings.team_id, &settings.topic)
    }

    fn from_pem(pem: &str, key_id: &str, team_id: &str, topic: &str) -> Result<Self, &'static str> {
        let der = key_from_pem(pem).ok_or("the key file is not a .p8 key")?;
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
            .map_err(|_| "the key file is not a .p8 key")?;
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            key,
            rng,
            key_id: key_id.to_string(),
            team_id: team_id.to_string(),
            topic: topic.to_string(),
            token: Mutex::new(None),
            sandbox_url: "https://api.sandbox.push.apple.com".into(),
            production_url: "https://api.push.apple.com".into(),
        })
    }

    /// The signed token the push service wants with every request.
    fn bearer(&self, now: i64) -> Result<String, &'static str> {
        let mut cached = self.token.lock().map_err(|_| "own_key.token")?;
        if let Some(token) = cached.as_ref()
            && now - token.issued_at < TOKEN_TTL_SECS
        {
            return Ok(token.value.clone());
        }
        let header = json!({ "alg": "ES256", "kid": self.key_id });
        let claims = json!({ "iss": self.team_id, "iat": now });
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self
            .key
            .sign(&self.rng, signed.as_bytes())
            .map_err(|_| "own_key.token")?;
        let value = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()));
        *cached = Some(Token {
            value: value.clone(),
            issued_at: now,
        });
        Ok(value)
    }

    /// The app, its Live Activities, or its widgets.
    fn topic_for(&self, push_type: PushType) -> String {
        match push_type {
            PushType::LiveActivity => format!("{}.push-type.liveactivity", self.topic),
            PushType::Widgets => format!("{}.push-type.widgets", self.topic),
            PushType::Alert | PushType::Background => self.topic.clone(),
        }
    }

    fn base_url(&self, environment: &str) -> Option<&str> {
        match environment {
            "sandbox" => Some(&self.sandbox_url),
            "production" => Some(&self.production_url),
            _ => None,
        }
    }

    async fn forward(&self, push: &SignedPush) -> RelayOutcome {
        let Some(base_url) = self.base_url(&push.environment) else {
            return RelayOutcome::Refused("own_key.environment");
        };
        // A token is hexadecimal; anything else must not become part of an address.
        if push.device_token.is_empty()
            || !push
                .device_token
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
        {
            return RelayOutcome::Refused("own_key.token_malformed");
        }
        let Ok(bearer) = self.bearer(chrono::Utc::now().timestamp()) else {
            return RelayOutcome::Failed("own_key.token");
        };
        let Ok(body) = serde_json::to_vec(&push.payload) else {
            return RelayOutcome::Refused("relay.unsendable");
        };
        let mut request = self
            .http
            .post(format!("{base_url}/3/device/{}", push.device_token))
            .header(reqwest::header::AUTHORIZATION, format!("bearer {bearer}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("apns-topic", self.topic_for(push.push_type))
            .header("apns-push-type", push.push_type.as_str())
            .header("apns-priority", push.priority().to_string());
        if let Some(collapse_id) = &push.collapse_id {
            request = request.header("apns-collapse-id", collapse_id);
        }
        let response = match request.body(body).send().await {
            Ok(response) => response,
            Err(_) => return RelayOutcome::Failed("own_key.unreachable"),
        };
        match response.status().as_u16() {
            200..=299 => RelayOutcome::Delivered,
            410 => RelayOutcome::Unregistered,
            // The key, its id, the team or the bundle id do not fit together.
            401 | 403 => RelayOutcome::Failed("own_key.rejected"),
            400 | 413 => RelayOutcome::Refused("own_key.refused"),
            _ => RelayOutcome::Failed("own_key.failed"),
        }
    }
}

#[async_trait]
impl PushRelay for OwnKeySender {
    fn protocol(&self) -> Protocol {
        Protocol::V2
    }

    fn own_key(&self) -> bool {
        true
    }

    async fn send(&self, push: &Push) -> RelayOutcome {
        match push {
            Push::V2(push) => self.forward(push).await,
            Push::V1(_) => RelayOutcome::Refused("relay.wrong_protocol"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::{Path, State},
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use ring::signature::{ECDSA_P256_SHA256_FIXED, KeyPair, UnparsedPublicKey};
    use std::sync::Arc;
    use tokio::sync::Mutex as AsyncMutex;

    fn test_pem() -> String {
        let rng = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let encoded = STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = encoded
            .as_bytes()
            .chunks(64)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        )
    }

    fn sender() -> OwnKeySender {
        OwnKeySender::from_pem(&test_pem(), "KEYID12345", "TEAMID1234", "com.example.selu").unwrap()
    }

    fn config(
        path: Option<&str>,
        key: Option<&str>,
        team: Option<&str>,
        topic: Option<&str>,
    ) -> PushConfig {
        PushConfig {
            apns_key_path: path.map(str::to_string),
            apns_key_id: key.map(str::to_string),
            apns_team_id: team.map(str::to_string),
            apns_topic: topic.map(str::to_string),
            ..PushConfig::default()
        }
    }

    #[test]
    fn all_four_settings_or_none() {
        assert_eq!(
            OwnKeySettings::from_config(&PushConfig::default()),
            Ok(None)
        );
        assert_eq!(
            OwnKeySettings::from_config(&config(Some(" "), Some(""), None, None)),
            Ok(None)
        );
        assert_eq!(
            OwnKeySettings::from_config(&config(Some("/k.p8"), None, Some("T"), None)),
            Err(vec!["SELU__PUSH__APNS_KEY_ID", "SELU__PUSH__APNS_TOPIC"])
        );
        let all = OwnKeySettings::from_config(&config(
            Some("/k.p8"),
            Some("K"),
            Some("T"),
            Some("com.example.selu"),
        ))
        .unwrap()
        .unwrap();
        assert_eq!(all.topic, "com.example.selu");
    }

    #[test]
    fn a_file_that_is_no_key_is_refused_without_quoting_it() {
        let error = OwnKeySender::from_pem("not a key at all", "K", "T", "b")
            .err()
            .unwrap();
        assert_eq!(error, "the key file is not a .p8 key");
        let missing = OwnKeySender::load(&OwnKeySettings {
            key_path: "/nonexistent/selu-test.p8".into(),
            key_id: "K".into(),
            team_id: "T".into(),
            topic: "b".into(),
        })
        .err()
        .unwrap();
        assert_eq!(missing, "the key file could not be read");
    }

    #[test]
    fn the_token_names_key_and_team_is_signed_by_the_key_and_reused() {
        let sender = sender();
        let token = sender.bearer(1_800_000_000).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(header, json!({ "alg": "ES256", "kid": "KEYID12345" }));
        assert_eq!(claims, json!({ "iss": "TEAMID1234", "iat": 1_800_000_000 }));
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, sender.key.public_key().as_ref())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();

        assert_eq!(sender.bearer(1_800_000_000 + 49 * 60).unwrap(), token);
        assert_ne!(sender.bearer(1_800_000_000 + 51 * 60).unwrap(), token);
    }

    #[test]
    fn each_kind_of_push_goes_to_its_own_topic() {
        let sender = sender();
        assert_eq!(sender.topic_for(PushType::Alert), "com.example.selu");
        assert_eq!(sender.topic_for(PushType::Background), "com.example.selu");
        assert_eq!(
            sender.topic_for(PushType::LiveActivity),
            "com.example.selu.push-type.liveactivity"
        );
        assert_eq!(
            sender.topic_for(PushType::Widgets),
            "com.example.selu.push-type.widgets"
        );
    }

    type Seen = Arc<AsyncMutex<Vec<(String, HeaderMap, serde_json::Value)>>>;

    async fn fake_push_service(
        State(seen): State<Seen>,
        Path(token): Path<String>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> StatusCode {
        let status = match token.as_str() {
            "gone" => StatusCode::GONE,
            "badkey" => StatusCode::FORBIDDEN,
            _ => StatusCode::OK,
        };
        seen.lock()
            .await
            .push((token, headers, serde_json::from_slice(&body).unwrap()));
        status
    }

    fn push(token: &str, environment: &str, push_type: PushType) -> Push {
        Push::V2(SignedPush {
            device_token: token.into(),
            environment: environment.into(),
            push_type,
            category: None,
            interruption: None,
            collapse_id: Some("card-1".into()),
            urgent: false,
            payload: json!({ "aps": { "mutable-content": 1 }, "selu": "sealed" }),
        })
    }

    #[tokio::test]
    async fn a_push_goes_straight_to_the_push_service_as_it_is() {
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route("/3/device/{token}", post(fake_push_service))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut sender = sender();
        sender.sandbox_url = address.clone();
        sender.production_url = "http://127.0.0.1:1".into();
        assert!(sender.own_key());
        assert_eq!(sender.protocol(), Protocol::V2);

        assert_eq!(
            sender
                .send(&push("abc123", "sandbox", PushType::Alert))
                .await,
            RelayOutcome::Delivered
        );
        assert_eq!(
            sender
                .send(&push("gone", "sandbox", PushType::Widgets))
                .await,
            RelayOutcome::Unregistered
        );
        assert_eq!(
            sender
                .send(&push("badkey", "sandbox", PushType::Alert))
                .await,
            RelayOutcome::Failed("own_key.rejected")
        );
        // Nothing listens where "production" points in this test.
        assert_eq!(
            sender
                .send(&push("abc123", "production", PushType::Alert))
                .await,
            RelayOutcome::Failed("own_key.unreachable")
        );
        assert_eq!(
            sender.send(&push("abc123", "moon", PushType::Alert)).await,
            RelayOutcome::Refused("own_key.environment")
        );
        assert_eq!(
            sender.send(&push("../x", "sandbox", PushType::Alert)).await,
            RelayOutcome::Refused("own_key.token_malformed")
        );

        // Something on the Lock Screen: an update that only keeps it current
        // is sent as "when convenient", its end as "now".
        for (event, urgent) in [("update", false), ("update", true), ("end", false)] {
            let live = Push::V2(SignedPush {
                device_token: "abc123".into(),
                environment: "sandbox".into(),
                push_type: PushType::LiveActivity,
                category: None,
                interruption: None,
                collapse_id: None,
                urgent,
                payload: json!({ "aps": { "event": event, "content-state": {} } }),
            });
            assert_eq!(sender.send(&live).await, RelayOutcome::Delivered);
        }

        let seen = seen.lock().await;
        assert_eq!(seen.len(), 6);
        let priorities: Vec<_> = seen[3..]
            .iter()
            .map(|(_, headers, _)| headers["apns-priority"].to_str().unwrap())
            .collect();
        assert_eq!(priorities, ["5", "10", "10"]);
        assert_eq!(seen[3].1["apns-push-type"], "liveactivity");
        assert_eq!(
            seen[3].1["apns-topic"],
            "com.example.selu.push-type.liveactivity"
        );
        let (token, headers, body) = &seen[0];
        assert_eq!(token, "abc123");
        assert_eq!(headers["apns-topic"], "com.example.selu");
        assert_eq!(headers["apns-push-type"], "alert");
        assert_eq!(headers["apns-priority"], "10");
        assert_eq!(headers["apns-collapse-id"], "card-1");
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("bearer ")
        );
        assert_eq!(
            body,
            &json!({ "aps": { "mutable-content": 1 }, "selu": "sealed" })
        );
        assert_eq!(
            seen[1].1["apns-topic"],
            "com.example.selu.push-type.widgets"
        );
        assert_eq!(seen[1].1["apns-priority"], "5");
    }

    /// The push that asks a phone to take notifications down
    /// (`withdraw.rs`), as the push service is handed it.
    #[tokio::test]
    async fn the_push_that_wakes_the_app_is_a_background_push_when_convenient() {
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route("/3/device/{token}", post(fake_push_service))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut sender = sender();
        sender.production_url = address;

        let payload = crate::notifications::withdraw::payload(
            &["card-1".to_string()],
            chrono::DateTime::from_timestamp(1_797_764_400, 0).unwrap(),
        );
        let wake = Push::V2(SignedPush {
            device_token: "abc123".into(),
            environment: "production".into(),
            push_type: PushType::Background,
            category: None,
            interruption: None,
            collapse_id: Some("cards".into()),
            urgent: false,
            payload,
        });
        assert_eq!(sender.send(&wake).await, RelayOutcome::Delivered);

        let seen = seen.lock().await;
        let (_, headers, body) = &seen[0];
        assert_eq!(headers["apns-push-type"], "background");
        assert_eq!(headers["apns-priority"], "5");
        assert_eq!(headers["apns-topic"], "com.example.selu");
        assert_eq!(headers["apns-collapse-id"], "cards");
        assert_eq!(
            body,
            &json!({
                "aps": { "content-available": 1 },
                "selu": { "settled": { "cards": ["card-1"], "as_of": 1_797_764_400 } },
            })
        );
    }
}
