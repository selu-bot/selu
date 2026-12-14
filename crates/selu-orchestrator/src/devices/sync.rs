//! The one sync call: `POST /api/v1/devices/{id}/sync`.
//!
//! Every wake of the app does the same thing. The request and response are
//! maps keyed by connector id, so a new connector changes nothing here.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{Row, SqlitePool};

// The context blocks are handed to the provider ingest in the next step.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct SyncRequest {
    /// Monotonic per device; stale uploads are acknowledged and ignored.
    pub seq: i64,
    #[serde(default)]
    pub wake: Option<String>,
    #[serde(default)]
    pub taken_at: Option<String>,
    /// One key per connector id.
    #[serde(default)]
    pub capabilities: Option<Map<String, Value>>,
    /// Hash of the connector descriptors this app version ships.
    #[serde(default)]
    pub connectors_hash: Option<String>,
    /// The descriptors themselves, sent only after the server asked for them.
    #[serde(default)]
    pub descriptors: Option<Vec<Value>>,
    /// Battery, locale, audio route … Not a connector; nothing is stored from
    /// it yet.
    #[serde(default)]
    pub device: Option<Value>,
    /// One block per connector id.
    #[serde(default)]
    pub context: Map<String, Value>,
    /// Results of device commands. There are no commands before M5.
    #[serde(default)]
    pub results: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SyncResponse {
    pub ack_seq: i64,
    /// What the server wants next time, keyed by connector id.
    pub want: Map<String, Value>,
    /// Always empty until the command queue exists (M5).
    pub commands: Vec<Value>,
    /// Set when the server has no descriptors for `connectors_hash`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub want_descriptors: bool,
}

const KNOWN_WAKES: &[&str] = &[
    "foreground",
    "silent_push",
    "bg_refresh",
    "location",
    "focus",
    "notification_action",
    "intent",
    "live_activity",
];

/// What the bookkeeping step decided about an upload.
#[derive(Debug, PartialEq, Eq)]
pub enum SeqOutcome {
    /// Newer than anything seen: take the context.
    Accepted,
    /// Already seen (or older): acknowledge the stored sequence, take nothing.
    Stale { ack_seq: i64 },
}

/// Record that the device checked in and decide whether its context is new.
pub async fn record_check_in(
    db: &SqlitePool,
    device_id: &str,
    request: &SyncRequest,
) -> Result<SeqOutcome> {
    let current: i64 = sqlx::query("SELECT context_seq FROM devices WHERE id = ?")
        .bind(device_id)
        .fetch_one(db)
        .await?
        .try_get("context_seq")?;
    let wake = request
        .wake
        .as_deref()
        .filter(|wake| KNOWN_WAKES.contains(wake));
    let capabilities_json = request
        .capabilities
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    if request.seq <= current {
        sqlx::query(
            "UPDATE devices SET last_seen_at = datetime('now'), last_wake_reason = COALESCE(?, last_wake_reason) WHERE id = ?",
        )
        .bind(wake)
        .bind(device_id)
        .execute(db)
        .await?;
        return Ok(SeqOutcome::Stale { ack_seq: current });
    }

    sqlx::query(
        "UPDATE devices SET
            context_seq = ?,
            last_seen_at = datetime('now'),
            last_context_at = datetime('now'),
            last_wake_reason = COALESCE(?, last_wake_reason),
            capabilities_json = COALESCE(?, capabilities_json)
         WHERE id = ?",
    )
    .bind(request.seq)
    .bind(wake)
    .bind(capabilities_json)
    .bind(device_id)
    .execute(db)
    .await?;
    Ok(SeqOutcome::Accepted)
}

/// Handle one sync call for a device the caller owns.
pub async fn handle(
    db: &SqlitePool,
    device_id: &str,
    request: SyncRequest,
) -> Result<SyncResponse> {
    match record_check_in(db, device_id, &request).await? {
        SeqOutcome::Stale { ack_seq } => Ok(SyncResponse {
            ack_seq,
            ..Default::default()
        }),
        SeqOutcome::Accepted => Ok(SyncResponse {
            ack_seq: request.seq,
            ..Default::default()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{self, tests as fixtures};

    async fn seeded() -> (SqlitePool, String) {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let device = registry::register(
            &db,
            &fixtures::test_credentials(&db),
            &user,
            registry::NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        (db, device.device_id)
    }

    fn request(seq: i64) -> SyncRequest {
        serde_json::from_value(serde_json::json!({
            "seq": seq,
            "wake": "foreground",
            "capabilities": { "calendar": "full" },
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn sync_acknowledges_new_uploads_and_ignores_stale_ones() {
        let (db, device) = seeded().await;
        let first = handle(&db, &device, request(5)).await.unwrap();
        assert_eq!(first.ack_seq, 5);
        assert!(first.commands.is_empty());

        let stale = handle(&db, &device, request(3)).await.unwrap();
        assert_eq!(stale.ack_seq, 5);
        let repeated = handle(&db, &device, request(5)).await.unwrap();
        assert_eq!(repeated.ack_seq, 5);

        let row = sqlx::query(
            "SELECT context_seq, capabilities_json, last_wake_reason FROM devices WHERE id = ?",
        )
        .bind(&device)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(row.get::<i64, _>("context_seq"), 5);
        assert_eq!(row.get::<String, _>("last_wake_reason"), "foreground");
        assert!(
            row.get::<String, _>("capabilities_json")
                .contains("calendar")
        );
    }

    #[test]
    fn the_full_wire_request_of_the_plan_parses() {
        let request: SyncRequest = serde_json::from_value(serde_json::json!({
            "seq": 418,
            "wake": "silent_push",
            "taken_at": "2026-12-14T08:02:11Z",
            "capabilities": { "calendar": "full", "reminders": "full" },
            "connectors_hash": "9c1f",
            "device": { "battery": 0.62, "tz": "Europe/Berlin", "audio_route": "bluetooth" },
            "context": {
                "calendar": { "mode": "delta", "window": ["2026-12-13", "2026-12-28"],
                              "upsert": [], "delete": [] },
                "focus": { "active": true, "level": "quiet" }
            },
            "results": []
        }))
        .unwrap();
        assert_eq!(request.seq, 418);
        assert!(request.context.contains_key("calendar"));
        let response = serde_json::to_value(SyncResponse {
            ack_seq: 418,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            response,
            serde_json::json!({ "ack_seq": 418, "want": {}, "commands": [] })
        );
    }
}
