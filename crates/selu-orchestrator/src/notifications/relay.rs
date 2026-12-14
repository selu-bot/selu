//! The push relay: the one hop between this server and a phone's push
//! service.

use async_trait::async_trait;
use serde_json::json;

/// One notification for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePush {
    pub instance_id: String,
    pub device_token: String,
    pub pipe_id: String,
    pub card_id: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayOutcome {
    Delivered,
    /// A stable code; never a raw error.
    Failed(&'static str),
}

#[async_trait]
pub trait PushRelay: Send + Sync {
    async fn push_device(&self, push: &DevicePush) -> RelayOutcome;
}

/// The value sent as `thread_id` for a card. The relay hands `thread_id` to
/// the app unchanged, so this is how a tap finds its card until the relay
/// carries card ids itself.
pub fn card_thread_ref(card_id: &str) -> String {
    format!("card:{card_id}")
}

/// The existing relay endpoint `/push-device`.
pub struct HttpRelay {
    base_url: String,
    http: reqwest::Client,
}

impl HttpRelay {
    pub fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
        }
    }
}

#[async_trait]
impl PushRelay for HttpRelay {
    async fn push_device(&self, push: &DevicePush) -> RelayOutcome {
        let payload = json!({
            "instance_id": push.instance_id,
            "device_token": push.device_token,
            "pipe_id": push.pipe_id,
            "thread_id": card_thread_ref(&push.card_id),
            "card_id": push.card_id,
            "title": push.title,
            "body": push.body,
        });
        let response = match self
            .http
            .post(format!("{}/push-device", self.base_url))
            .header("X-Instance-Id", &push.instance_id)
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
        // The relay answers 200 with `delivered: 0` when the push service
        // refused the notification.
        match response.json::<serde_json::Value>().await {
            Ok(body) if body.get("delivered").and_then(|n| n.as_u64()) == Some(0) => {
                RelayOutcome::Failed("relay.not_delivered")
            }
            Ok(_) => RelayOutcome::Delivered,
            Err(_) => RelayOutcome::Failed("relay.unreadable_answer"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// A relay that records what it was asked to send.
    #[derive(Default)]
    pub(crate) struct RecordingRelay {
        pub sent: Mutex<Vec<DevicePush>>,
        /// How many of the next pushes fail before one succeeds.
        pub failures_left: Mutex<u32>,
    }

    impl RecordingRelay {
        pub(crate) fn failing(times: u32) -> Arc<Self> {
            Arc::new(Self {
                sent: Mutex::new(Vec::new()),
                failures_left: Mutex::new(times),
            })
        }
    }

    #[async_trait]
    impl PushRelay for RecordingRelay {
        async fn push_device(&self, push: &DevicePush) -> RelayOutcome {
            let mut failures_left = self.failures_left.lock().await;
            if *failures_left > 0 {
                *failures_left -= 1;
                return RelayOutcome::Failed("relay.unreachable");
            }
            self.sent.lock().await.push(push.clone());
            RelayOutcome::Delivered
        }
    }

    #[tokio::test]
    async fn the_existing_relay_endpoint_gets_the_cards_real_text() {
        use axum::{Json, Router, routing::post};
        let received = Arc::new(Mutex::new(Vec::<(Option<String>, serde_json::Value)>::new()));
        let sink = received.clone();
        let app = Router::new().route(
            "/api/relay/push-device",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let sink = sink.clone();
                    async move {
                        let header = headers
                            .get("x-instance-id")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string);
                        let delivered = if body["device_token"] == "dead" { 0 } else { 1 };
                        sink.lock().await.push((header, body));
                        Json(json!({ "ok": true, "delivered": delivered }))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let relay = HttpRelay::new(&format!("http://{address}/api/relay/"));
        let mut push = DevicePush {
            instance_id: "instance-1".into(),
            device_token: "token-1".into(),
            pipe_id: "pipe-1".into(),
            card_id: "card-1".into(),
            title: "Two things at once".into(),
            body: "Dentist and review overlap.".into(),
        };
        assert_eq!(relay.push_device(&push).await, RelayOutcome::Delivered);
        push.device_token = "dead".into();
        assert_eq!(
            relay.push_device(&push).await,
            RelayOutcome::Failed("relay.not_delivered")
        );

        let received = received.lock().await;
        let (header, body) = &received[0];
        assert_eq!(header.as_deref(), Some("instance-1"));
        assert_eq!(body["title"], "Two things at once");
        assert_eq!(body["body"], "Dentist and review overlap.");
        assert_eq!(body["thread_id"], "card:card-1");
        assert_eq!(body["card_id"], "card-1");
        assert_eq!(body["instance_id"], "instance-1");

        let nobody_home = HttpRelay::new("http://127.0.0.1:1/api/relay");
        assert_eq!(
            nobody_home.push_device(&push).await,
            RelayOutcome::Failed("relay.unreachable")
        );
    }
}
