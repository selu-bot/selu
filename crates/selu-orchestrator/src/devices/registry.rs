//! Device identity: registration, updates and revocation.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::permissions::CredentialStore;
use crate::services::digest;

/// What a device reports about itself when it registers.
#[derive(Debug, Clone, Deserialize)]
pub struct NewDevice {
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
}

/// The secrets a device receives exactly once, at registration.
#[derive(Debug, Clone)]
pub struct RegisteredDevice {
    pub device_id: String,
    pub device_token: String,
    pub payload_key: String,
}

/// Fields a device may change later. Absent fields are left alone.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeviceUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub push_token: Option<String>,
    #[serde(default)]
    pub push_env: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Map<String, Value>>,
}

/// A device as clients see it. Never carries the token hash, the payload key
/// or the push token itself.
#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub model: Option<String>,
    pub os_version: Option<String>,
    pub app_version: Option<String>,
    pub push_env: Option<String>,
    pub has_push_token: bool,
    pub capabilities: Value,
    pub last_seen_at: Option<String>,
    pub last_context_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeviceInputError {
    NameMissing,
    PlatformUnsupported,
    PushEnvUnsupported,
}

const SUPPORTED_PLATFORMS: &[&str] = &["ios"];
const SUPPORTED_PUSH_ENVS: &[&str] = &["sandbox", "production"];

fn clean(value: Option<String>, max_chars: usize) -> Option<String> {
    value
        .map(|value| value.trim().chars().take(max_chars).collect::<String>())
        .filter(|value| !value.is_empty())
}

pub fn validate_new(input: &NewDevice) -> Result<(), DeviceInputError> {
    if input.name.trim().is_empty() {
        return Err(DeviceInputError::NameMissing);
    }
    if !SUPPORTED_PLATFORMS.contains(&input.platform.trim()) {
        return Err(DeviceInputError::PlatformUnsupported);
    }
    Ok(())
}

pub fn validate_update(input: &DeviceUpdate) -> Result<(), DeviceInputError> {
    if let Some(name) = &input.name {
        if name.trim().is_empty() {
            return Err(DeviceInputError::NameMissing);
        }
    }
    if let Some(env) = &input.push_env {
        if !SUPPORTED_PUSH_ENVS.contains(&env.trim()) {
            return Err(DeviceInputError::PushEnvUnsupported);
        }
    }
    Ok(())
}

/// Create a device row and hand back its one-time secrets.
///
/// The bearer token is stored only as a SHA-256 hash and the notification key
/// only encrypted with the instance key.
pub async fn register(
    db: &SqlitePool,
    credentials: &CredentialStore,
    user_id: &str,
    input: NewDevice,
) -> Result<RegisteredDevice> {
    let device_id = Uuid::new_v4().to_string();
    let device_token = digest::random_token(32)?;
    let token_hash = digest::sha256_hex(device_token.as_bytes());
    let payload_key = STANDARD.encode(digest::random_bytes(32)?);
    let payload_key_enc = credentials
        .encrypt_raw(payload_key.as_bytes())
        .context("encrypt device notification key")?;

    let name = input.name.trim().chars().take(120).collect::<String>();
    let platform = input.platform.trim();
    let model = clean(input.model, 80);
    let os_version = clean(input.os_version, 40);
    let app_version = clean(input.app_version, 40);
    sqlx::query!(
        "INSERT INTO devices (id, user_id, name, platform, model, os_version, app_version, token_hash, payload_key_enc, last_seen_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))",
        device_id,
        user_id,
        name,
        platform,
        model,
        os_version,
        app_version,
        token_hash,
        payload_key_enc
    )
    .execute(db)
    .await
    .context("insert device")?;

    Ok(RegisteredDevice {
        device_id,
        device_token,
        payload_key,
    })
}

/// The columns a `Device` is built from.
struct DeviceRow {
    id: String,
    name: String,
    platform: String,
    model: Option<String>,
    os_version: Option<String>,
    app_version: Option<String>,
    push_env: Option<String>,
    push_token: Option<String>,
    capabilities_json: String,
    last_seen_at: Option<String>,
    last_context_at: Option<String>,
    created_at: String,
}

impl From<DeviceRow> for Device {
    fn from(row: DeviceRow) -> Self {
        Device {
            id: row.id,
            name: row.name,
            platform: row.platform,
            model: row.model,
            os_version: row.os_version,
            app_version: row.app_version,
            push_env: row.push_env,
            has_push_token: row.push_token.is_some_and(|token| !token.is_empty()),
            capabilities: serde_json::from_str(&row.capabilities_json)
                .unwrap_or_else(|_| Value::Object(Map::new())),
            last_seen_at: row.last_seen_at,
            last_context_at: row.last_context_at,
            created_at: row.created_at,
        }
    }
}

/// A device that belongs to `user_id` and has not been revoked.
pub async fn get(db: &SqlitePool, user_id: &str, device_id: &str) -> Result<Option<Device>> {
    let row = sqlx::query_as!(
        DeviceRow,
        r#"SELECT id as "id!", name, platform, model, os_version, app_version, push_env, push_token,
                  capabilities_json, last_seen_at, last_context_at, created_at
           FROM devices WHERE id = ? AND user_id = ? AND revoked_at IS NULL"#,
        device_id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(Device::from))
}

pub async fn list(db: &SqlitePool, user_id: &str) -> Result<Vec<Device>> {
    let rows = sqlx::query_as!(
        DeviceRow,
        r#"SELECT id as "id!", name, platform, model, os_version, app_version, push_env, push_token,
                  capabilities_json, last_seen_at, last_context_at, created_at
           FROM devices WHERE user_id = ? AND revoked_at IS NULL ORDER BY created_at DESC, id"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Device::from).collect())
}

/// Whether a state a device reports for one of its capabilities means the
/// user has not granted it. `unavailable` is what a phone sends when the
/// system itself withholds access (a restricted calendar, for instance).
pub fn capability_refused(state: &str) -> bool {
    matches!(state, "off" | "denied" | "restricted" | "unavailable")
}

/// Whether the `notifications` state a phone reports means it cannot show a
/// notification: refused, withheld, or never asked for. An unknown or absent
/// state counts as able, so an older app keeps being notified.
pub fn cannot_notify(state: &str) -> bool {
    capability_refused(state) || matches!(state, "not_asked" | "not_determined")
}

/// Apply an update. Returns `None` when the device is not the caller's.
///
/// `capabilities` is merged key by key into what is stored, so an update
/// that reports one capability does not lose the others.
pub async fn update(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    input: DeviceUpdate,
) -> Result<Option<Device>> {
    if get(db, user_id, device_id).await?.is_none() {
        return Ok(None);
    }
    let capabilities_json = input
        .capabilities
        .map(|capabilities| serde_json::to_string(&capabilities))
        .transpose()?;
    let push_token = clean(input.push_token, 512);
    if let Some(token) = &push_token {
        // One push token belongs to one installation. A re-registered phone
        // must not receive every notification twice through its old row.
        sqlx::query!(
            "UPDATE devices SET push_token = NULL WHERE push_token = ? AND id <> ?",
            token,
            device_id
        )
        .execute(db)
        .await?;
    }
    let name = clean(input.name, 120);
    let model = clean(input.model, 80);
    let os_version = clean(input.os_version, 40);
    let app_version = clean(input.app_version, 40);
    let push_env = clean(input.push_env, 20);
    sqlx::query!(
        "UPDATE devices SET
            name = COALESCE(?1, name),
            model = COALESCE(?2, model),
            os_version = COALESCE(?3, os_version),
            app_version = COALESCE(?4, app_version),
            push_token = COALESCE(?5, push_token),
            push_env = COALESCE(?6, push_env),
            capabilities_json = CASE WHEN ?7 IS NULL THEN capabilities_json
                                     ELSE json_patch(capabilities_json, ?7) END,
            last_seen_at = datetime('now')
         WHERE id = ?8 AND user_id = ?9",
        name,
        model,
        os_version,
        app_version,
        push_token,
        push_env,
        capabilities_json,
        device_id,
        user_id
    )
    .execute(db)
    .await?;
    get(db, user_id, device_id).await
}

/// Revoke a device. Its push token is cleared and what was queued for it is
/// dropped, so nothing is sent to it again; the context it shared is
/// forgotten together with signals about it that were still waiting.
pub async fn revoke(db: &SqlitePool, user_id: &str, device_id: &str) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE devices SET revoked_at = datetime('now'), push_token = NULL
         WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
        device_id,
        user_id
    )
    .execute(db)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    crate::providers::ingest::forget_device_context(db, user_id, device_id, None).await?;
    sqlx::query!(
        "UPDATE notification_outbox SET status = 'dropped', last_error = 'device.removed'
         WHERE device_id = ? AND status = 'queued'",
        device_id
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// A device the server may push to: it has a token and says it can show
/// notifications (`capabilities.notifications`, reported by the app in
/// `PATCH /devices/{id}` or in the sync call).
#[derive(Debug, Clone)]
pub struct PushTarget {
    pub device_id: String,
    pub push_token: String,
}

pub async fn push_targets(db: &SqlitePool, user_id: &str) -> Result<Vec<PushTarget>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", push_token as "push_token!", capabilities_json FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND push_token IS NOT NULL AND push_token <> ''"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut targets = Vec::new();
    for row in rows {
        let capabilities: Value =
            serde_json::from_str(&row.capabilities_json).unwrap_or(Value::Null);
        let refused = capabilities
            .get("notifications")
            .and_then(Value::as_str)
            .is_some_and(cannot_notify);
        if !refused {
            targets.push(PushTarget {
                device_id: row.id,
                push_token: row.push_token,
            });
        }
    }
    Ok(targets)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use sqlx::Row;
    use sqlx::sqlite::SqlitePoolOptions;

    pub(crate) async fn test_db() -> SqlitePool {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&db)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        db
    }

    pub(crate) async fn seed_user(db: &SqlitePool) -> String {
        let user_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO users (id, username, display_name, password_hash, language, timezone) VALUES (?, ?, 'Test', 'x', 'en', 'UTC')")
            .bind(&user_id)
            .bind(&user_id)
            .execute(db)
            .await
            .unwrap();
        user_id
    }

    pub(crate) fn test_credentials(db: &SqlitePool) -> CredentialStore {
        CredentialStore::new(db.clone(), [7u8; 32])
    }

    fn phone() -> NewDevice {
        NewDevice {
            name: "Test phone".into(),
            platform: "ios".into(),
            model: Some("iPhone".into()),
            os_version: Some("26.0".into()),
            app_version: Some("1.0".into()),
        }
    }

    #[tokio::test]
    async fn registration_stores_only_a_hash_and_an_encrypted_key() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let registered = register(&db, &credentials, &user, phone()).await.unwrap();

        let row = sqlx::query("SELECT token_hash, payload_key_enc FROM devices WHERE id = ?")
            .bind(&registered.device_id)
            .fetch_one(&db)
            .await
            .unwrap();
        let token_hash: String = row.get("token_hash");
        let payload_key_enc: String = row.get("payload_key_enc");
        assert_eq!(
            token_hash,
            digest::sha256_hex(registered.device_token.as_bytes())
        );
        assert_ne!(token_hash, registered.device_token);
        assert_ne!(payload_key_enc, registered.payload_key);
        assert_eq!(
            credentials.decrypt_raw(&payload_key_enc).unwrap(),
            registered.payload_key.as_bytes()
        );
        assert_eq!(STANDARD.decode(&registered.payload_key).unwrap().len(), 32);
    }

    #[tokio::test]
    async fn update_is_scoped_to_the_owner_and_moves_a_push_token() {
        let db = test_db().await;
        let owner = seed_user(&db).await;
        let stranger = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let first = register(&db, &credentials, &owner, phone()).await.unwrap();
        let second = register(&db, &credentials, &owner, phone()).await.unwrap();

        let update = DeviceUpdate {
            push_token: Some("apns-token".into()),
            push_env: Some("sandbox".into()),
            capabilities: Some(
                serde_json::json!({"calendar": "full", "notifications": "authorized"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            ..Default::default()
        };
        assert!(
            update_device(&db, &stranger, &first.device_id, update.clone())
                .await
                .is_none()
        );
        let device = update_device(&db, &owner, &first.device_id, update.clone())
            .await
            .unwrap();
        assert!(device.has_push_token);
        assert_eq!(device.capabilities["calendar"], "full");

        // The same installation registers again: the token moves with it.
        update_device(&db, &owner, &second.device_id, update)
            .await
            .unwrap();
        let holders: Vec<String> =
            sqlx::query_scalar("SELECT id FROM devices WHERE push_token = 'apns-token'")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(holders, vec![second.device_id.clone()]);
        assert!(revoke(&db, &owner, &second.device_id).await.unwrap());
        assert!(get(&db, &owner, &second.device_id).await.unwrap().is_none());
    }

    async fn update_device(
        db: &SqlitePool,
        user: &str,
        device: &str,
        input: DeviceUpdate,
    ) -> Option<Device> {
        update(db, user, device, input).await.unwrap()
    }

    #[tokio::test]
    async fn refused_notifications_and_revoked_devices_are_not_push_targets() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let device = register(&db, &credentials, &user, phone()).await.unwrap();
        let refused = DeviceUpdate {
            push_token: Some("apns-token".into()),
            capabilities: Some(
                serde_json::json!({"notifications": "denied"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            ..Default::default()
        };
        update_device(&db, &user, &device.device_id, refused).await;
        assert!(push_targets(&db, &user).await.unwrap().is_empty());

        let allowed = DeviceUpdate {
            capabilities: Some(
                serde_json::json!({"notifications": "authorized"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            ..Default::default()
        };
        update_device(&db, &user, &device.device_id, allowed).await;
        assert_eq!(push_targets(&db, &user).await.unwrap().len(), 1);

        assert!(revoke(&db, &user, &device.device_id).await.unwrap());
        assert!(push_targets(&db, &user).await.unwrap().is_empty());
        assert!(get(&db, &user, &device.device_id).await.unwrap().is_none());
    }

    #[test]
    fn input_validation_uses_stable_reasons() {
        let mut device = phone();
        device.name = "  ".into();
        assert_eq!(validate_new(&device), Err(DeviceInputError::NameMissing));
        let mut device = phone();
        device.platform = "toaster".into();
        assert_eq!(
            validate_new(&device),
            Err(DeviceInputError::PlatformUnsupported)
        );
        let update = DeviceUpdate {
            push_env: Some("staging".into()),
            ..Default::default()
        };
        assert_eq!(
            validate_update(&update),
            Err(DeviceInputError::PushEnvUnsupported)
        );
    }
}
