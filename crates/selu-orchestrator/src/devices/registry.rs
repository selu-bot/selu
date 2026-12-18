//! Device identity: registration, updates and revocation.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::permissions::CredentialStore;
use crate::services::auth::SessionUser;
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
    /// The token the push service starts a Live Activity on this device
    /// with ("push-to-start").
    #[serde(default)]
    pub la_start_token: Option<String>,
    /// The token of one Live Activity that is running on this device.
    #[serde(default)]
    pub live_activity: Option<LiveActivityToken>,
    /// The token the push service starts, on this device, what the Selu
    /// shows of its own accord ("leave by", "watching"). The phone gives one
    /// start token per kind of activity. An empty text forgets it.
    #[serde(default)]
    pub selu_activity_start_token: Option<String>,
    /// The token the push service refreshes this device's widgets with.
    /// An empty text forgets it.
    #[serde(default)]
    pub widget_push_token: Option<String>,
}

/// The push token of the Live Activity a device shows for one run. Without
/// a token: the activity is over on the device.
#[derive(Debug, Clone, Deserialize)]
pub struct LiveActivityToken {
    pub run_id: String,
    #[serde(default)]
    pub token: Option<String>,
}

/// One thing a device says it may read or do.
#[derive(Debug, Clone, Serialize)]
pub struct Share {
    /// The key under `capabilities`.
    pub id: String,
    /// What the device reported for it, as it reported it.
    pub state: Value,
    /// What it is called, in the user's language — taken from what the
    /// device itself sent to describe it. `None` when it sent nothing of
    /// the kind, as for whether it may show notifications.
    pub label: Option<String>,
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
    /// Whether the server can start a Live Activity on this device.
    pub has_la_start_token: bool,
    /// Whether the server can tell this device's widgets to refresh.
    pub has_widget_push_token: bool,
    /// What the device says it may read and do, keyed by what it offers.
    /// Reported by the device; never set through this API by anyone else.
    pub capabilities: Value,
    /// The same, one entry per thing, each with its name in the user's
    /// language where the device described it.
    pub shares: Vec<Share>,
    /// Where sound would come out, as the device last said (see
    /// [`AUDIO_ROUTES`]).
    pub audio_route: Option<String>,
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

/// Who a device bearer token speaks for.
#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub user: SessionUser,
}

/// Longest bearer token worth hashing; issued tokens are far shorter.
const MAX_TOKEN_LEN: usize = 512;

/// Resolve a device bearer token to its device and user.
///
/// Only the SHA-256 of the presented token is compared, through the unique
/// index on `token_hash`; a revoked device no longer matches. `last_seen_at`
/// is refreshed at most once a minute so ordinary requests stay read-only.
pub async fn authenticate(db: &SqlitePool, token: &str) -> Result<Option<DeviceIdentity>> {
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        return Ok(None);
    }
    let token_hash = digest::sha256_hex(token.as_bytes());
    let row = sqlx::query!(
        r#"SELECT d.id as "device_id!", d.user_id, u.username, u.display_name, u.is_admin,
                  u.language, u.timezone,
                  (d.last_seen_at IS NULL OR d.last_seen_at < datetime('now', '-1 minute')) as "stale!: bool"
           FROM devices d JOIN users u ON u.id = d.user_id
           WHERE d.token_hash = ? AND d.revoked_at IS NULL"#,
        token_hash
    )
    .fetch_optional(db)
    .await
    .context("resolve device token")?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.stale {
        sqlx::query!(
            "UPDATE devices SET last_seen_at = datetime('now') WHERE id = ?",
            row.device_id
        )
        .execute(db)
        .await
        .context("touch device")?;
    }
    Ok(Some(DeviceIdentity {
        device_id: row.device_id,
        user: SessionUser {
            user_id: row.user_id,
            username: row.username,
            display_name: row.display_name,
            is_admin: row.is_admin != 0,
            language: row.language,
            timezone: row.timezone,
        },
    }))
}

/// Use up a pairing code (`mobile_setup_tokens`, shown as a QR code on the
/// web) and say whose it was.
///
/// One statement claims the code, so it can be redeemed once even when two
/// phones scan it together. An unknown, used or expired code all take the
/// same single lookup and give the same `None`.
pub async fn redeem_pairing_token(db: &SqlitePool, token: &str) -> Result<Option<String>> {
    if token.len() > MAX_TOKEN_LEN {
        return Ok(None);
    }
    let user_id = sqlx::query_scalar!(
        "UPDATE mobile_setup_tokens SET used = 1
         WHERE token = ? AND used = 0 AND expires_at > datetime('now')
         RETURNING user_id",
        token
    )
    .fetch_optional(db)
    .await
    .context("redeem pairing token")?;
    Ok(user_id)
}

/// The audio routes a device can report: where sound would come out.
pub const AUDIO_ROUTES: &[&str] = &[
    "speaker",
    "receiver",
    "headphones",
    "bluetooth",
    "car",
    "airplay",
];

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
    la_start_token: Option<String>,
    widget_push_token: Option<String>,
    capabilities_json: String,
    audio_route: Option<String>,
    last_seen_at: Option<String>,
    last_context_at: Option<String>,
    created_at: String,
}

impl From<DeviceRow> for Device {
    fn from(row: DeviceRow) -> Self {
        let capabilities: Value = serde_json::from_str(&row.capabilities_json)
            .unwrap_or_else(|_| Value::Object(Map::new()));
        let shares = capabilities
            .as_object()
            .map(|reported| {
                reported
                    .iter()
                    .map(|(id, state)| Share {
                        id: id.clone(),
                        state: state.clone(),
                        label: None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Device {
            id: row.id,
            name: row.name,
            platform: row.platform,
            model: row.model,
            os_version: row.os_version,
            app_version: row.app_version,
            push_env: row.push_env,
            has_push_token: row.push_token.is_some_and(|token| !token.is_empty()),
            has_la_start_token: row.la_start_token.is_some_and(|token| !token.is_empty()),
            has_widget_push_token: row.widget_push_token.is_some_and(|token| !token.is_empty()),
            capabilities,
            shares,
            audio_route: row.audio_route,
            last_seen_at: row.last_seen_at,
            last_context_at: row.last_context_at,
            created_at: row.created_at,
        }
    }
}

/// Name what each device shares, in `language`. The words are the ones the
/// device sent with its descriptors: nothing here knows what a phone can
/// share.
pub async fn label_shares(db: &SqlitePool, language: &str, devices: &mut [Device]) -> Result<()> {
    use crate::providers::contract::Origin;
    use crate::providers::registry as providers;
    let mut labels: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for device in devices {
        for share in &mut device.shares {
            if !labels.contains_key(&share.id) {
                let declared = providers::get_declaration(
                    db,
                    &providers::provider_id(Origin::Device, &share.id),
                )
                .await?
                .map(|declaration| declaration.label.for_language(language).to_string());
                labels.insert(share.id.clone(), declared);
            }
            share.label = labels
                .get(&share.id)
                .cloned()
                .flatten()
                .or_else(|| own_share_label(&share.id, language));
        }
    }
    Ok(())
}

/// The name of the one entry no device describes because it is core's own
/// way out: whether the phone may show notifications.
fn own_share_label(id: &str, language: &str) -> Option<String> {
    (id == "notifications").then(|| {
        if language.starts_with("de") {
            "Mitteilungen"
        } else {
            "Notifications"
        }
        .to_string()
    })
}

/// A device that belongs to `user_id` and has not been revoked.
pub async fn get(db: &SqlitePool, user_id: &str, device_id: &str) -> Result<Option<Device>> {
    let row = sqlx::query_as!(
        DeviceRow,
        r#"SELECT id as "id!", name, platform, model, os_version, app_version, push_env, push_token,
                  la_start_token, widget_push_token, capabilities_json, audio_route, last_seen_at, last_context_at, created_at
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
                  la_start_token, widget_push_token, capabilities_json, audio_route, last_seen_at, last_context_at, created_at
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
    let la_start_token = clean(input.la_start_token, 512);
    let selu_activity_start_token = input
        .selu_activity_start_token
        .map(|token| token.trim().chars().take(512).collect::<String>());
    // Kept as sent, so that an empty text can forget the token.
    let widget_push_token = input
        .widget_push_token
        .map(|token| token.trim().chars().take(512).collect::<String>());
    if let Some(activity) = input.live_activity {
        let run_id = clean(Some(activity.run_id), 80);
        match (run_id, clean(activity.token, 512)) {
            (Some(run_id), Some(token)) => {
                // Said again for an activity that is known already, it
                // counts as new: the phone still shows it, so an end that
                // could not be sent before is tried once more.
                sqlx::query!(
                    "INSERT INTO live_activities (device_id, run_id, push_token) VALUES (?, ?, ?)
                     ON CONFLICT(device_id, run_id) DO UPDATE SET
                         push_token = excluded.push_token,
                         created_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    device_id,
                    run_id,
                    token
                )
                .execute(db)
                .await?;
            }
            (Some(run_id), None) => forget_activity(db, device_id, &run_id).await?,
            (None, _) => {}
        }
    }
    sqlx::query!(
        "UPDATE devices SET
            name = COALESCE(?1, name),
            model = COALESCE(?2, model),
            os_version = COALESCE(?3, os_version),
            app_version = COALESCE(?4, app_version),
            push_token = COALESCE(?5, push_token),
            push_env = COALESCE(?6, push_env),
            la_start_token = COALESCE(?10, la_start_token),
            widget_push_token = CASE WHEN ?11 IS NULL THEN widget_push_token
                                     ELSE NULLIF(?11, '') END,
            selu_activity_start_token = CASE WHEN ?12 IS NULL THEN selu_activity_start_token
                                             ELSE NULLIF(?12, '') END,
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
        user_id,
        la_start_token,
        widget_push_token,
        selu_activity_start_token
    )
    .execute(db)
    .await?;
    get(db, user_id, device_id).await
}

/// A device on which the server can start a Live Activity.
#[derive(Debug, Clone)]
pub struct ActivityStarter {
    pub device_id: String,
    pub la_start_token: String,
    pub environment: String,
}

/// The user's devices that gave the server a token to start activities with.
pub async fn activity_starters(db: &SqlitePool, user_id: &str) -> Result<Vec<ActivityStarter>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", la_start_token as "la_start_token!", push_env FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND la_start_token IS NOT NULL AND la_start_token <> ''"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ActivityStarter {
            device_id: row.id,
            la_start_token: row.la_start_token,
            environment: push_environment(row.push_env.as_deref()),
        })
        .collect())
}

/// The token to start activities with on one device, if it still has one.
pub async fn activity_starter(db: &SqlitePool, device_id: &str) -> Result<Option<ActivityStarter>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", la_start_token as "la_start_token!", push_env FROM devices
           WHERE id = ? AND revoked_at IS NULL AND la_start_token IS NOT NULL AND la_start_token <> ''"#,
        device_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| ActivityStarter {
        device_id: row.id,
        la_start_token: row.la_start_token,
        environment: push_environment(row.push_env.as_deref()),
    }))
}

/// The user's devices on which the server can start what the Selu shows of
/// its own accord. `la_start_token` carries that kind's own token here.
pub async fn selu_activity_starters(
    db: &SqlitePool,
    user_id: &str,
) -> Result<Vec<ActivityStarter>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", selu_activity_start_token as "token!", push_env FROM devices
           WHERE user_id = ? AND revoked_at IS NULL
             AND selu_activity_start_token IS NOT NULL AND selu_activity_start_token <> ''"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ActivityStarter {
            device_id: row.id,
            la_start_token: row.token,
            environment: push_environment(row.push_env.as_deref()),
        })
        .collect())
}

pub async fn forget_selu_activity_start_token(
    db: &SqlitePool,
    device_id: &str,
    token: &str,
) -> Result<()> {
    sqlx::query!(
        "UPDATE devices SET selu_activity_start_token = NULL WHERE id = ? AND selu_activity_start_token = ?",
        device_id,
        token
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The user's devices whose widgets the server can ask to refresh:
/// (device id, token, the world of the push service it belongs to).
pub async fn widget_targets(
    db: &SqlitePool,
    user_id: &str,
) -> Result<Vec<(String, String, String)>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", widget_push_token as "token!", push_env FROM devices
           WHERE user_id = ? AND revoked_at IS NULL
             AND widget_push_token IS NOT NULL AND widget_push_token <> ''"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.id, row.token, push_environment(row.push_env.as_deref())))
        .collect())
}

/// The push service no longer knows the token this device's widgets had.
pub async fn forget_widget_push_token(db: &SqlitePool, device_id: &str, token: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE devices SET widget_push_token = NULL WHERE id = ? AND widget_push_token = ?",
        device_id,
        token
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The push service no longer knows the token activities are started with.
pub async fn forget_la_start_token(db: &SqlitePool, device_id: &str, token: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE devices SET la_start_token = NULL WHERE id = ? AND la_start_token = ?",
        device_id,
        token
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The token of the activity one device shows for one run, with the world
/// of the push service it belongs to.
pub async fn activity_token(
    db: &SqlitePool,
    device_id: &str,
    run_id: &str,
) -> Result<Option<(String, String)>> {
    let row = sqlx::query!(
        "SELECT a.push_token, d.push_env FROM live_activities a JOIN devices d ON d.id = a.device_id
         WHERE a.device_id = ? AND a.run_id = ? AND d.revoked_at IS NULL",
        device_id,
        run_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| (row.push_token, push_environment(row.push_env.as_deref()))))
}

/// The activity is over on the device, or was ended: its token is of no
/// further use.
pub async fn forget_activity(db: &SqlitePool, device_id: &str, run_id: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM live_activities WHERE device_id = ? AND run_id = ?",
        device_id,
        run_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Revoke a device. Its push token is cleared and what was queued for it is
/// dropped, so nothing is sent to it again; the context it shared is
/// forgotten together with signals about it that were still waiting.
pub async fn revoke(db: &SqlitePool, user_id: &str, device_id: &str) -> Result<bool> {
    let result = sqlx::query!(
        "UPDATE devices SET revoked_at = datetime('now'), push_token = NULL, la_start_token = NULL, widget_push_token = NULL,
            selu_activity_start_token = NULL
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
    sqlx::query!("DELETE FROM live_activities WHERE device_id = ?", device_id)
        .execute(db)
        .await?;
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
    /// `sandbox` or `production`: which of the push service's two worlds
    /// the token belongs to. A phone that never said is taken as production.
    pub environment: String,
}

/// Where a silent hint for one device goes. Unlike a notification it needs
/// no permission from the user, only a token.
pub async fn wake_target(db: &SqlitePool, device_id: &str) -> Result<Option<PushTarget>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", push_token as "push_token!", push_env FROM devices
           WHERE id = ? AND revoked_at IS NULL AND push_token IS NOT NULL AND push_token <> ''"#,
        device_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| PushTarget {
        device_id: row.id,
        push_token: row.push_token,
        environment: push_environment(row.push_env.as_deref()),
    }))
}

/// The user's devices that can be woken.
pub async fn wakeable(db: &SqlitePool, user_id: &str) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND push_token IS NOT NULL AND push_token <> ''
           ORDER BY created_at, id"#,
        user_id
    )
    .fetch_all(db)
    .await?)
}

/// The user's devices that can be woken and have not said what they see
/// since `since` (`YYYY-MM-DD HH:MM:SS`, UTC).
pub async fn quiet_since(db: &SqlitePool, user_id: &str, since: &str) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND push_token IS NOT NULL AND push_token <> ''
             AND (last_context_at IS NULL OR last_context_at < ?)"#,
        user_id,
        since
    )
    .fetch_all(db)
    .await?)
}

pub async fn push_targets(db: &SqlitePool, user_id: &str) -> Result<Vec<PushTarget>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", push_token as "push_token!", push_env, capabilities_json FROM devices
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
                environment: push_environment(row.push_env.as_deref()),
            });
        }
    }
    Ok(targets)
}

/// The push service's world a stored `push_env` stands for.
pub fn push_environment(push_env: Option<&str>) -> String {
    match push_env {
        Some("sandbox" | "development") => "sandbox",
        _ => "production",
    }
    .to_string()
}

/// The push service reported that it no longer knows this token: the app
/// was removed. The token is forgotten; the device stays paired.
pub async fn forget_push_token(db: &SqlitePool, device_id: &str, push_token: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE devices SET push_token = NULL WHERE id = ? AND push_token = ?",
        device_id,
        push_token
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The push tokens of the user's phones that can be notified.
    async fn push_tokens(db: &SqlitePool, user_id: &str) -> Result<Vec<String>> {
        Ok(push_targets(db, user_id)
            .await?
            .into_iter()
            .map(|target| target.push_token)
            .collect())
    }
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

    #[tokio::test]
    async fn a_token_resolves_to_its_device_until_it_is_revoked() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let device = register(&db, &credentials, &user, phone()).await.unwrap();
        sqlx::query("UPDATE devices SET last_seen_at = NULL WHERE id = ?")
            .bind(&device.device_id)
            .execute(&db)
            .await
            .unwrap();

        let identity = authenticate(&db, &device.device_token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(identity.device_id, device.device_id);
        assert_eq!(identity.user.user_id, user);
        let seen: Option<String> =
            sqlx::query_scalar("SELECT last_seen_at FROM devices WHERE id = ?")
                .bind(&device.device_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(seen.is_some());

        // Neither the stored hash nor a near miss is a credential.
        let hash = digest::sha256_hex(device.device_token.as_bytes());
        assert!(authenticate(&db, &hash).await.unwrap().is_none());
        assert!(authenticate(&db, "").await.unwrap().is_none());
        let near_miss = format!("{}x", device.device_token);
        assert!(authenticate(&db, &near_miss).await.unwrap().is_none());

        assert!(revoke(&db, &user, &device.device_id).await.unwrap());
        assert!(
            authenticate(&db, &device.device_token)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn run_and_schedule_pushes_go_to_the_users_notifiable_phones() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let other = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let with_token = register(&db, &credentials, &user, phone()).await.unwrap();
        let muted = register(&db, &credentials, &user, phone()).await.unwrap();
        let _without_token = register(&db, &credentials, &user, phone()).await.unwrap();
        let theirs = register(&db, &credentials, &other, phone()).await.unwrap();
        let push = |token: &str, notifications: &str| DeviceUpdate {
            push_token: Some(token.into()),
            capabilities: Some(
                serde_json::json!({ "notifications": notifications })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            ..Default::default()
        };
        update_device(
            &db,
            &user,
            &with_token.device_id,
            push("apns-a", "authorized"),
        )
        .await;
        update_device(&db, &user, &muted.device_id, push("apns-b", "denied")).await;
        update_device(&db, &other, &theirs.device_id, push("apns-c", "authorized")).await;

        assert_eq!(push_tokens(&db, &user).await.unwrap(), vec!["apns-a"]);
        assert_eq!(push_tokens(&db, &other).await.unwrap(), vec!["apns-c"]);

        assert!(revoke(&db, &user, &with_token.device_id).await.unwrap());
        assert!(push_tokens(&db, &user).await.unwrap().is_empty());

        // The table these pushes used to read is gone.
        let old_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'mobile_device_tokens'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(old_table, 0);
    }

    #[tokio::test]
    async fn deleting_a_user_takes_their_devices_and_tokens_along() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let credentials = test_credentials(&db);
        let device = register(&db, &credentials, &user, phone()).await.unwrap();
        let update = DeviceUpdate {
            push_token: Some("apns-token".into()),
            ..Default::default()
        };
        update_device(&db, &user, &device.device_id, update).await;

        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(&user)
            .execute(&db)
            .await
            .unwrap();
        assert!(
            authenticate(&db, &device.device_token)
                .await
                .unwrap()
                .is_none()
        );
        assert!(push_tokens(&db, &user).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_pairing_code_is_redeemed_once_and_only_before_it_expires() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        sqlx::query(
            "INSERT INTO mobile_setup_tokens (token, user_id, expires_at) VALUES
             ('fresh', ?1, datetime('now', '+10 minutes')),
             ('expired', ?1, datetime('now', '-1 second'))",
        )
        .bind(&user)
        .execute(&db)
        .await
        .unwrap();

        assert_eq!(
            redeem_pairing_token(&db, "fresh").await.unwrap(),
            Some(user)
        );
        assert_eq!(redeem_pairing_token(&db, "fresh").await.unwrap(), None);
        assert_eq!(redeem_pairing_token(&db, "expired").await.unwrap(), None);
        assert_eq!(redeem_pairing_token(&db, "unknown").await.unwrap(), None);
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
