//! The one sync call: `POST /api/v1/devices/{id}/sync`.
//!
//! Every wake of the app does the same thing. The request and response are
//! maps keyed by connector id, so a new connector changes nothing here.

use anyhow::Result;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;

use crate::providers::concepts;
use crate::providers::contract::{CompiledFeed, Origin};
use crate::providers::ingest::{self, ContextBatch};
use crate::providers::paths::scalar_text;
use crate::providers::registry;
use crate::services::timestamps::to_rfc3339_utc;

#[derive(Debug, Clone, Deserialize)]
pub struct SyncRequest {
    /// Monotonic per device; stale uploads are acknowledged and ignored.
    pub seq: i64,
    #[serde(default)]
    pub wake: Option<String>,
    #[serde(default)]
    pub taken_at: Option<String>,
    /// One key per connector id, plus `notifications` (`full`, `denied`,
    /// `not_asked`, …). Merged into what is stored for the device.
    #[serde(default)]
    pub capabilities: Option<Map<String, Value>>,
    /// Hash of the connector descriptors this app version ships.
    #[serde(default)]
    pub connectors_hash: Option<String>,
    /// The descriptors themselves, sent only after the server asked for them.
    #[serde(default)]
    pub descriptors: Option<Vec<Value>>,
    /// Battery, locale, audio route … Not a connector. The time zone and
    /// the audio route are kept.
    #[serde(default)]
    pub device: Option<Value>,
    /// One block per connector id.
    #[serde(default)]
    pub context: Map<String, Value>,
    /// The names of all the places the user set up on this phone: a list
    /// of strings, the whole list each time. Names only — where a place is
    /// never leaves the phone, and anything that is not a string is not
    /// kept. Absent: nothing changed. See [`place_names`].
    #[serde(default)]
    pub places: Option<Value>,
    /// What the device did with commands it was handed:
    /// `{ command_id, state, result?, error_code?, undo? }` each. Taken by
    /// `devices::commands` before anything else in the upload.
    #[serde(default)]
    pub results: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SyncResponse {
    pub ack_seq: i64,
    /// What the server wants next time, keyed by connector id.
    pub want: Map<String, Value>,
    /// What the device is asked to do: `{ id, action, args, expires_at,
    /// needs_unlock }` each. Filled in by the API handler from the queue.
    pub commands: Vec<Value>,
    /// Set when the server has no descriptors for `connectors_hash`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub want_descriptors: bool,
    /// Home in small, for widgets. Filled in by the API handler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<crate::services::home::CompactHome>,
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
    /// Newer than anything seen: take the context. `gap` says uploads in
    /// between never arrived, so deltas may be missing.
    Accepted { gap: bool },
    /// Already seen (or older): acknowledge the stored sequence, take nothing.
    Stale { ack_seq: i64 },
}

/// Record that the device checked in and decide whether its context is new.
pub async fn record_check_in(
    db: &SqlitePool,
    device_id: &str,
    request: &SyncRequest,
) -> Result<SeqOutcome> {
    let current: i64 =
        sqlx::query_scalar!("SELECT context_seq FROM devices WHERE id = ?", device_id)
            .fetch_one(db)
            .await?;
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
        sqlx::query!(
            "UPDATE devices SET last_seen_at = datetime('now'),
                last_wake_reason = COALESCE(?1, last_wake_reason),
                capabilities_json = CASE WHEN ?2 IS NULL THEN capabilities_json
                                         ELSE json_patch(capabilities_json, ?2) END
             WHERE id = ?3",
            wake,
            capabilities_json,
            device_id
        )
        .execute(db)
        .await?;
        return Ok(SeqOutcome::Stale { ack_seq: current });
    }

    sqlx::query!(
        "UPDATE devices SET
            context_seq = ?1,
            last_seen_at = datetime('now'),
            last_context_at = datetime('now'),
            last_wake_reason = COALESCE(?2, last_wake_reason),
            capabilities_json = CASE WHEN ?3 IS NULL THEN capabilities_json
                                     ELSE json_patch(capabilities_json, ?3) END
         WHERE id = ?4",
        request.seq,
        wake,
        capabilities_json,
        device_id
    )
    .execute(db)
    .await?;
    Ok(SeqOutcome::Accepted {
        gap: current > 0 && request.seq > current + 1,
    })
}

/// Context blocks that belong to no connector: they have no descriptor and
/// are not handed to the ingest. Both are kept on the device's own row:
/// `focus` for the delivery policy, `place` as the name of where the phone
/// is. A change of either is a signal of core's own.
const PLAIN_BLOCKS: &[&str] = &["place", "focus"];

pub const KIND_PLACE_ARRIVED: &str = "place.arrived";
pub const KIND_PLACE_LEFT: &str = "place.left";
pub const KIND_FOCUS_CHANGED: &str = "focus.changed";
/// Core's provider for what a phone says about where and how its user is.
pub const SURROUNDINGS_PROVIDER: &str = "core:surroundings";

/// Whether a device's Focus, as it reported it, holds things back. A Focus
/// the user marked "normal" for Selu is on without holding anything.
pub fn holds_things_back(focus: &Value) -> bool {
    focus
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && focus.get("level").and_then(Value::as_str) != Some("normal")
}

/// A signal about the user's surroundings. Never urgent by itself: whether
/// it matters depends on what is waiting for that moment. So arriving and
/// leaving are only worth a look by the cheap model while something is
/// open ("remind me when I get home"); with nothing open, and for "do not
/// disturb", only something recalled keeps it from being dropped unread.
async fn surroundings_signal(
    db: &SqlitePool,
    user_id: &str,
    kind: &str,
    dedup_key: String,
    title: &str,
    payload: Value,
    occurred_at: DateTime<Utc>,
) -> Result<()> {
    let something_open = kind != KIND_FOCUS_CHANGED
        && sqlx::query_scalar!(
            "SELECT COUNT(*) FROM open_loops WHERE user_id = ? AND status = 'open'",
            user_id
        )
        .fetch_one(db)
        .await?
            > 0;
    ingest::write_core_signal(
        db,
        user_id,
        SURROUNDINGS_PROVIDER,
        &ingest::SignalEnvelope {
            kind: kind.to_string(),
            dedup_key,
            title: title.to_string(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: (!something_open).then(|| "low".to_string()),
            hint_urgency: None,
            payload,
            occurred_at,
            expires_at: Some(to_rfc3339_utc(occurred_at + chrono::Duration::hours(6))),
        },
    )
    .await?;
    Ok(())
}

/// One connector's block, read by the wire format alone.
struct Block {
    items: Vec<Value>,
    removed_ids: Vec<String>,
    full: bool,
    window: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

/// Read a block. The wire format is the same for every connector: `mode`,
/// an optional `window`, items under `upsert` or `items` (or wherever the
/// descriptor says), and ids under `delete`.
fn read_block(block: &Value, feed: &CompiledFeed, tz: Tz) -> Option<Block> {
    let object = block.as_object()?;
    let items = match &feed.items {
        Some(path) => path.first(block).and_then(Value::as_array).cloned(),
        None => ["upsert", "items"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_array).cloned()),
    }
    .unwrap_or_default();
    let removed_ids = object
        .get("delete")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(scalar_text).collect())
        .unwrap_or_default();
    let window = object
        .get("window")
        .and_then(Value::as_array)
        .filter(|bounds| bounds.len() == 2)
        .and_then(|bounds| {
            Some((
                concepts::parse_time(&bounds[0], tz)?,
                concepts::parse_time(&bounds[1], tz)?,
            ))
        });
    Some(Block {
        items,
        removed_ids,
        full: object.get("mode").and_then(Value::as_str) == Some("full"),
        window,
    })
}

/// The user's time zone, for times the device sent without an offset and
/// for everything that depends on the hour where the user is (quiet hours).
///
/// While nobody has chosen a zone — it is still the UTC default — the
/// device's zone is stored as the user's. A zone a person chose in settings
/// is never overwritten.
async fn user_time_zone(db: &SqlitePool, user_id: &str, request: &SyncRequest) -> Result<Tz> {
    let from_device = request
        .device
        .as_ref()
        .and_then(|device| device.get("tz"))
        .and_then(Value::as_str)
        .and_then(|tz| tz.parse::<Tz>().ok());
    if let Some(device_tz) = from_device {
        let name = device_tz.name();
        sqlx::query!(
            "UPDATE users SET timezone = ?
             WHERE id = ? AND timezone_chosen = 0 AND TRIM(timezone) IN ('', 'UTC')",
            name,
            user_id
        )
        .execute(db)
        .await?;
    }
    let stored: Option<String> =
        sqlx::query_scalar!("SELECT timezone FROM users WHERE id = ?", user_id)
            .fetch_optional(db)
            .await?;
    Ok(stored
        .and_then(|tz| tz.parse::<Tz>().ok())
        .or(from_device)
        .unwrap_or(chrono_tz::UTC))
}

/// Whether the device says the user has not granted a connector.
fn refused(capabilities: Option<&Map<String, Value>>, connector_id: &str) -> bool {
    capabilities
        .and_then(|capabilities| capabilities.get(connector_id))
        .and_then(Value::as_str)
        .is_some_and(crate::devices::registry::capability_refused)
}

/// The most places one phone can name.
pub const MAX_PLACE_NAMES: usize = 50;
/// A place's name is cut to this many characters, as where the phone is.
pub const MAX_PLACE_NAME_CHARS: usize = 40;

/// A place's name as it is kept: one line, no space around it, not longer
/// than `MAX_PLACE_NAME_CHARS`.
fn place_name(given: &str) -> Option<String> {
    let name: String = given
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_PLACE_NAME_CHARS)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The list of place names a phone sent, as it is kept. Only strings are
/// taken (so nothing but a name can come along), each cleaned like
/// [`place_name`]; a name that is there already, whatever its case, is
/// left out; the first `MAX_PLACE_NAMES` are kept. `None`: not a list —
/// what is stored stays as it is.
pub fn place_names(given: &Value) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for name in given.as_array()?.iter().filter_map(Value::as_str) {
        let Some(name) = place_name(name) else {
            continue;
        };
        if names.len() < MAX_PLACE_NAMES
            && !names
                .iter()
                .any(|known| known.to_lowercase() == name.to_lowercase())
        {
            names.push(name);
        }
    }
    Some(names)
}

/// Handle one sync call for a device the caller owns.
///
/// There is no handler per connector: each block is handed, with the feed its
/// connector's descriptor declares for it, to `providers::ingest`.
pub async fn handle(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    request: SyncRequest,
) -> Result<SyncResponse> {
    let gap = match record_check_in(db, device_id, &request).await? {
        SeqOutcome::Stale { ack_seq } => {
            return Ok(SyncResponse {
                ack_seq,
                ..Default::default()
            });
        }
        SeqOutcome::Accepted { gap } => gap,
    };
    let mut response = SyncResponse {
        ack_seq: request.seq,
        ..Default::default()
    };

    // Descriptors first, so a block in the same upload can already use them.
    let known_hash: Option<String> = sqlx::query_scalar!(
        "SELECT connectors_hash FROM devices WHERE id = ?",
        device_id
    )
    .fetch_one(db)
    .await?;
    match (&request.descriptors, &request.connectors_hash) {
        (Some(descriptors), hash) => {
            for descriptor in descriptors.iter().take(MAX_DESCRIPTORS) {
                registry::store_declaration(db, Origin::Device, descriptor).await?;
            }
            sqlx::query!(
                "UPDATE devices SET connectors_hash = ? WHERE id = ?",
                hash,
                device_id
            )
            .execute(db)
            .await?;
        }
        (None, Some(hash)) if known_hash.as_deref() != Some(hash.as_str()) => {
            response.want_descriptors = true;
        }
        _ => {}
    }

    let providers = registry::list(db, Origin::Device).await?;
    let tz = user_time_zone(db, user_id, &request).await?;
    let language = crate::i18n::user_language(db, user_id).await;
    let observed_at = request
        .taken_at
        .as_ref()
        .and_then(|taken_at| concepts::parse_time(&Value::String(taken_at.clone()), tz))
        .filter(|taken_at| *taken_at <= Utc::now())
        .unwrap_or_else(Utc::now);

    if let Some(focus) = request
        .context
        .get("focus")
        .filter(|focus| focus.is_object())
    {
        // Only whether it is on (and how the device names its level): never
        // free text.
        let kept = json!({
            "active": focus.get("active").and_then(Value::as_bool).unwrap_or(false),
            "level": focus.get("level").and_then(Value::as_str).map(|level| level.chars().take(40).collect::<String>()),
        })
        .to_string();
        let focus_at = to_rfc3339_utc(observed_at);
        let before = sqlx::query_scalar!("SELECT focus_json FROM devices WHERE id = ?", device_id)
            .fetch_one(db)
            .await?;
        sqlx::query!(
            "UPDATE devices SET focus_json = ?, focus_at = ? WHERE id = ?",
            kept,
            focus_at,
            device_id
        )
        .execute(db)
        .await?;
        // Being left alone began or ended: the Selu may want to say what
        // waited, or stop. The first report is no change.
        let holds = |raw: &str| {
            serde_json::from_str::<Value>(raw).is_ok_and(|focus| holds_things_back(&focus))
        };
        if before.is_some_and(|before| holds(&before) != holds(&kept)) {
            let on = holds(&kept);
            surroundings_signal(
                db,
                user_id,
                KIND_FOCUS_CHANGED,
                format!("focus:{device_id}:{focus_at}"),
                if on {
                    "The user asked not to be disturbed"
                } else {
                    "The user can be disturbed again"
                },
                json!({ "do_not_disturb": on }),
                observed_at,
            )
            .await?;
        }
    }

    // Which places the phone has, by name: the whole list replaces what
    // was known, so a place removed or renamed there is gone here.
    if let Some(names) = request.places.as_ref().and_then(place_names) {
        let kept = serde_json::to_string(&names)?;
        let names_at = to_rfc3339_utc(observed_at);
        sqlx::query!(
            "UPDATE devices SET place_names_json = ?, place_names_at = ? WHERE id = ?",
            kept,
            names_at,
            device_id
        )
        .execute(db)
        .await?;
    }

    // Where the phone is, as a name the user gave a place — never where
    // that is. Arriving and leaving are things that happened.
    if let Some(place) = request
        .context
        .get("place")
        .filter(|place| place.is_object())
    {
        let label = place
            .get("label")
            .and_then(Value::as_str)
            .and_then(place_name);
        let since = place
            .get("since")
            .and_then(|since| concepts::parse_time(since, tz))
            .filter(|since| *since <= observed_at)
            .unwrap_or(observed_at);
        let kept = json!({ "label": label, "since": to_rfc3339_utc(since) }).to_string();
        let place_at = to_rfc3339_utc(observed_at);
        let before = sqlx::query_scalar!("SELECT place_json FROM devices WHERE id = ?", device_id)
            .fetch_one(db)
            .await?;
        sqlx::query!(
            "UPDATE devices SET place_json = ?, place_at = ? WHERE id = ?",
            kept,
            place_at,
            device_id
        )
        .execute(db)
        .await?;
        // The first report says where the phone is, not that it got there.
        if let Some(before) = before {
            let was = serde_json::from_str::<Value>(&before)
                .ok()
                .and_then(|place| place["label"].as_str().map(str::to_string));
            if was != label {
                let stamp = to_rfc3339_utc(since);
                if let Some(was) = &was {
                    surroundings_signal(
                        db,
                        user_id,
                        KIND_PLACE_LEFT,
                        format!("place:{device_id}:left:{was}:{stamp}"),
                        &format!("Left: {was}"),
                        json!({ "place": was, "at": stamp }),
                        since,
                    )
                    .await?;
                }
                if let Some(now_at) = &label {
                    surroundings_signal(
                        db,
                        user_id,
                        KIND_PLACE_ARRIVED,
                        format!("place:{device_id}:arrived:{now_at}:{stamp}"),
                        &format!("Arrived: {now_at}"),
                        json!({ "place": now_at, "at": stamp }),
                        since,
                    )
                    .await?;
                }
            }
        }
    }

    // Where sound would come out right now. One of six plain values; anything
    // else is not kept.
    if let Some(route) = request
        .device
        .as_ref()
        .and_then(|device| device.get("audio_route"))
        .and_then(Value::as_str)
        .filter(|route| crate::devices::registry::AUDIO_ROUTES.contains(route))
    {
        let route_at = to_rfc3339_utc(observed_at);
        sqlx::query!(
            "UPDATE devices SET audio_route = ?, audio_route_at = ? WHERE id = ?",
            route,
            route_at,
            device_id
        )
        .execute(db)
        .await?;
    }

    // Whether this upload holds everything the device shares of something.
    let mut shared_in_full = false;
    for (key, block) in &request.context {
        if PLAIN_BLOCKS.contains(&key.as_str()) {
            continue;
        }
        let mut handled = false;
        for provider in &providers {
            let Some(declaration) = &provider.declaration else {
                continue;
            };
            for feed in &declaration.context {
                if feed.sync.as_deref() != Some(key.as_str()) {
                    continue;
                }
                handled = true;
                let Some(compiled) = feed.compile() else {
                    continue;
                };
                let Some(block) = read_block(block, &compiled, tz) else {
                    continue;
                };
                let source = registry::ensure_declared_source(
                    db,
                    user_id,
                    &provider.id,
                    &declaration.id,
                    "sync",
                    declaration.label.for_language(&language),
                )
                .await?;
                let report = ingest::ingest_context(
                    db,
                    &source,
                    &compiled,
                    &ContextBatch {
                        items: &block.items,
                        removed_ids: &block.removed_ids,
                        full: block.full,
                        window: block.window,
                        device_id: Some(device_id),
                        observed_at,
                        tz,
                    },
                )
                .await?;
                shared_in_full |= block.full;
                tracing::debug!(
                    provider = %provider.id,
                    added = report.added,
                    changed = report.changed,
                    removed = report.removed,
                    skipped = report.skipped,
                    "Device context ingested"
                );
            }
        }
        if !handled {
            // No descriptor for this key: nothing is stored from it, the
            // provider row says so, and the app is asked for its descriptors.
            registry::note_missing_declaration(db, Origin::Device, key).await?;
            response.want_descriptors = true;
        }
    }

    // Something the user disconnected on the phone sends no block any more:
    // what this device shared through it is forgotten, with whatever was
    // still waiting to be looked at.
    for provider in &providers {
        let Some(declaration) = &provider.declaration else {
            continue;
        };
        if !refused(request.capabilities.as_ref(), &declaration.id) {
            continue;
        }
        if let Some(source_id) =
            registry::declared_source_id(db, user_id, &provider.id, &declaration.id).await?
        {
            let removed =
                ingest::forget_device_context(db, user_id, device_id, Some(&source_id)).await?;
            if removed > 0 {
                tracing::info!(provider = %provider.id, removed, "Forgot disconnected device context");
            }
        }
    }

    // A phone that was just connected has now shown what it shares: the
    // server takes a first look, the way it looks at anything else. Whether
    // there is something to tell is decided there, not here and not by the
    // phone.
    if shared_in_full
        && crate::proactive::wakeups::plan_first_look(db, user_id, device_id, Utc::now()).await?
    {
        tracing::info!(device = %device_id, "Planned a first look after a phone was connected");
    }

    // What the server wants next, computed per concept — never by the phone
    // and never by connector-specific code.
    for provider in &providers {
        let Some(declaration) = &provider.declaration else {
            continue;
        };
        if refused(request.capabilities.as_ref(), &declaration.id) {
            continue;
        }
        for feed in &declaration.context {
            let (Some(key), Some(concept)) = (&feed.sync, concepts::find(&feed.concept)) else {
                continue;
            };
            let synced_before: bool = sqlx::query_scalar!(
                r#"SELECT COUNT(*) > 0 as "synced: bool" FROM sources
                   WHERE user_id = ? AND provider_id = ? AND decl_id = ? AND mode = 'sync' AND last_ok_at IS NOT NULL"#,
                user_id,
                provider.id,
                declaration.id
            )
            .fetch_one(db)
            .await?;
            let mut want = Map::new();
            if let Some((from, until)) = concept.window_days {
                want.insert("window_days".into(), serde_json::json!([from, until]));
            }
            want.insert("full".into(), Value::Bool(gap || !synced_before));
            // For the few people who matter most, core asks for the ways to
            // reach them, so that what names them elsewhere can be matched
            // by more than a name. Everyone else stays names and dates.
            if concept.store == concepts::Store::People {
                let details_for = sqlx::query_scalar!(
                    r#"SELECT l.external_id FROM people_links l
                       JOIN people p ON p.id = l.person_id
                       JOIN sources s ON s.id = l.source_id
                       WHERE l.user_id = ? AND s.provider_id = ? AND s.decl_id = ?
                         AND p.importance >= 2
                       ORDER BY l.external_id LIMIT 500"#,
                    user_id,
                    provider.id,
                    declaration.id
                )
                .fetch_all(db)
                .await?;
                want.insert("details_for".into(), serde_json::json!(details_for));
            }
            response.want.insert(key.clone(), Value::Object(want));
        }
    }

    Ok(response)
}

/// More descriptors than any app ships are not read.
const MAX_DESCRIPTORS: usize = 32;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{self as devices, tests as fixtures};
    use crate::providers::contract::tests::{
        contacts_descriptor, made_up_descriptor, phone_descriptor, reminders_descriptor,
    };
    use serde_json::json;
    use sqlx::Row;

    async fn seeded() -> (SqlitePool, String, String) {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let device = devices::register(
            &db,
            &fixtures::test_credentials(&db),
            &user,
            devices::NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        (db, user, device.device_id)
    }

    fn request(value: Value) -> SyncRequest {
        serde_json::from_value(value).unwrap()
    }

    async fn kinds(db: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT kind FROM signals ORDER BY kind, title")
            .fetch_all(db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn sync_acknowledges_new_uploads_and_ignores_stale_ones() {
        let (db, user, device) = seeded().await;
        let upload = |seq: i64| {
            request(
                json!({ "seq": seq, "wake": "foreground", "capabilities": { "calendar": "full" } }),
            )
        };
        let first = handle(&db, &user, &device, upload(5)).await.unwrap();
        assert_eq!(first.ack_seq, 5);
        assert!(first.commands.is_empty());

        let stale = handle(&db, &user, &device, upload(3)).await.unwrap();
        assert_eq!(stale.ack_seq, 5);
        let repeated = handle(&db, &user, &device, upload(5)).await.unwrap();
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

    #[tokio::test]
    async fn a_block_without_descriptor_stores_nothing_and_asks_for_descriptors() {
        let (db, user, device) = seeded().await;
        let response = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1",
                "context": {
                    "calendar": { "mode": "full", "upsert": [ { "id": "a", "title": "Dentist", "start": "2026-12-15T09:00:00Z" } ] },
                    "focus": { "active": true }
                }
            })),
        )
        .await
        .unwrap();
        assert!(response.want_descriptors);
        assert!(response.want.is_empty());
        // Whether the user wants to be left alone is kept on the device's row.
        let focus: String = sqlx::query_scalar("SELECT focus_json FROM devices WHERE id = ?")
            .bind(&device)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&focus).unwrap(),
            json!({ "active": true, "level": null })
        );
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(stored, 0);
        let problems: String =
            sqlx::query_scalar("SELECT problems_json FROM providers WHERE id = 'device:calendar'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(problems.contains("descriptor_missing"));
        // Plain blocks have no connector and are not reported as missing.
        let focus: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM providers WHERE id = 'device:focus'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(focus, 0);
    }

    #[tokio::test]
    async fn descriptors_then_blocks_flow_into_the_ingest_and_shape_the_next_want() {
        let (db, user, device) = seeded().await;
        // The app answers the request for descriptors; no context yet.
        let described = handle(
            &db,
            &user,
            &device,
            request(
                json!({ "seq": 1, "connectors_hash": "h1", "descriptors": [phone_descriptor()] }),
            ),
        )
        .await
        .unwrap();
        assert!(!described.want_descriptors);
        assert_eq!(
            Value::Object(described.want.clone()),
            json!({ "calendar": { "window_days": [-1, 14], "full": true } })
        );

        let full = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 2, "connectors_hash": "h1", "taken_at": "2026-12-14T08:02:11Z",
                "context": { "calendar": { "mode": "full", "window": ["2026-12-13", "2026-12-28"], "upsert": [
                    { "id": "a", "title": "Dentist", "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T10:00:00Z" },
                    { "id": "b", "title": "Stand-up", "start": "2026-12-15T09:30:00Z", "end": "2026-12-15T09:45:00Z" }
                ], "delete": [] } }
            })),
        )
        .await
        .unwrap();
        assert!(!full.want_descriptors);
        assert_eq!(full.want["calendar"]["full"], false);
        assert_eq!(kinds(&db).await, vec!["event.added", "event.added"]);

        let source = sqlx::query(
            "SELECT provider_id, decl_id, mode, name, enabled FROM sources WHERE user_id = ?",
        )
        .bind(&user)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(source.get::<String, _>("provider_id"), "device:calendar");
        assert_eq!(source.get::<String, _>("decl_id"), "calendar");
        assert_eq!(source.get::<String, _>("mode"), "sync");
        assert_eq!(source.get::<String, _>("name"), "Calendar");
        assert_eq!(source.get::<i64, _>("enabled"), 1);
        let item_device: Option<String> =
            sqlx::query_scalar("SELECT device_id FROM context_items WHERE external_id = 'a'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(item_device.as_deref(), Some(device.as_str()));

        // A delta: one deleted. A skipped sequence number asks for a full resend.
        let delta = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 4, "connectors_hash": "h1",
                "context": { "calendar": { "mode": "delta", "upsert": [], "delete": ["b"] } }
            })),
        )
        .await
        .unwrap();
        assert_eq!(delta.want["calendar"]["full"], true);
        assert_eq!(
            kinds(&db).await,
            vec!["event.added", "event.added", "event.removed"]
        );

        // A new app version ships other descriptors: the hash differs.
        let upgraded = handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 5, "connectors_hash": "h2" })),
        )
        .await
        .unwrap();
        assert!(upgraded.want_descriptors);
    }

    #[tokio::test]
    async fn a_connector_the_server_has_never_heard_of_needs_no_server_change() {
        let (db, user, device) = seeded().await;
        let response = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1", "descriptors": [made_up_descriptor()],
                "capabilities": { "tide-table": "full" },
                "context": { "tide-table": { "mode": "full", "rows": [
                    { "ref": "1", "what": "High water", "window": { "from": "2026-12-15T09:00:00Z", "until": "2026-12-15T10:00:00Z" }, "harbour": "Pier 3" }
                ] } }
            })),
        )
        .await
        .unwrap();
        assert_eq!(response.want["tide-table"]["full"], false);
        assert_eq!(kinds(&db).await, vec!["event.added"]);
        let title: String = sqlx::query_scalar("SELECT title FROM context_items")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(title, "High water");
    }

    #[tokio::test]
    async fn a_refused_connector_is_not_asked_for_anything() {
        let (db, user, device) = seeded().await;
        let response = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1", "descriptors": [phone_descriptor()],
                "capabilities": { "calendar": "denied" }
            })),
        )
        .await
        .unwrap();
        assert!(response.want.is_empty());
    }

    #[tokio::test]
    async fn an_unavailable_connector_is_not_asked_for_anything() {
        let (db, user, device) = seeded().await;
        let response = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1", "descriptors": [phone_descriptor()],
                "capabilities": { "calendar": "unavailable" }
            })),
        )
        .await
        .unwrap();
        assert!(response.want.is_empty());
    }

    #[tokio::test]
    async fn capabilities_merge_and_the_notifications_key_decides_about_push() {
        let (db, user, device) = seeded().await;
        devices::update(
            &db,
            &user,
            &device,
            devices::DeviceUpdate {
                push_token: Some("apns-token".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        // No word about notifications yet: an older app is still notified.
        assert_eq!(devices::push_targets(&db, &user).await.unwrap().len(), 1);

        let sync = |seq: i64, capabilities: Value| {
            request(json!({ "seq": seq, "capabilities": capabilities }))
        };
        handle(
            &db,
            &user,
            &device,
            sync(
                1,
                json!({ "calendar": "full", "notifications": "not_asked" }),
            ),
        )
        .await
        .unwrap();
        assert!(devices::push_targets(&db, &user).await.unwrap().is_empty());

        // A later sync that only reports a connector keeps the other keys.
        handle(
            &db,
            &user,
            &device,
            sync(2, json!({ "reminders": "denied" })),
        )
        .await
        .unwrap();
        let stored = devices::get(&db, &user, &device).await.unwrap().unwrap();
        assert_eq!(
            stored.capabilities,
            json!({ "calendar": "full", "notifications": "not_asked", "reminders": "denied" })
        );
        assert!(devices::push_targets(&db, &user).await.unwrap().is_empty());

        // So does a PATCH, and a repeated (stale) sync still updates the state.
        devices::update(
            &db,
            &user,
            &device,
            devices::DeviceUpdate {
                capabilities: Some(
                    json!({ "calendar": "unavailable" })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        handle(
            &db,
            &user,
            &device,
            sync(2, json!({ "notifications": "full" })),
        )
        .await
        .unwrap();
        let stored = devices::get(&db, &user, &device).await.unwrap().unwrap();
        assert_eq!(
            stored.capabilities,
            json!({ "calendar": "unavailable", "notifications": "full", "reminders": "denied" })
        );
        assert_eq!(devices::push_targets(&db, &user).await.unwrap().len(), 1);
        for refused in [
            "denied",
            "off",
            "restricted",
            "unavailable",
            "not_determined",
        ] {
            assert!(devices::cannot_notify(refused), "{refused}");
        }
        assert!(!devices::cannot_notify("provisional"));
    }

    #[tokio::test]
    async fn disconnecting_on_the_phone_forgets_what_it_shared_and_what_was_waiting() {
        let (db, user, device) = seeded().await;
        let upload = |seq: i64, id: &str| {
            request(json!({
                "seq": seq, "connectors_hash": "h1", "descriptors": [phone_descriptor()],
                "capabilities": { "calendar": "full" },
                "context": { "calendar": { "mode": "delta", "upsert": [
                    { "id": id, "title": format!("Event {id}"), "start": "2030-12-15T09:00:00Z", "end": "2030-12-15T10:00:00Z" }
                ] } }
            }))
        };
        handle(&db, &user, &device, upload(1, "a")).await.unwrap();
        // A second phone of the same user shares another event.
        let other = devices::register(
            &db,
            &fixtures::test_credentials(&db),
            &user,
            devices::NewDevice {
                name: "Tablet".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap()
        .device_id;
        handle(&db, &user, &other, upload(1, "b")).await.unwrap();
        // One signal about the first phone's event was already handled.
        sqlx::query("INSERT INTO signals (id, user_id, source_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, status)
                     SELECT 'done', user_id, source_id, provider_id, kind, 'done', title, payload_json, occurred_at, 'handled' FROM signals WHERE title = 'Event a'")
            .execute(&db)
            .await
            .unwrap();

        // The user disconnects the calendar on the first phone: no block.
        let response = handle(
            &db,
            &user,
            &device,
            request(
                json!({ "seq": 2, "connectors_hash": "h1", "capabilities": { "calendar": "off" } }),
            ),
        )
        .await
        .unwrap();
        assert!(response.want.is_empty());

        let items: Vec<String> =
            sqlx::query_scalar("SELECT external_id FROM context_items ORDER BY external_id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(items, vec!["b"]);
        let signals: Vec<(String, String, Option<String>)> =
            sqlx::query_as("SELECT title, status, reason FROM signals ORDER BY title, status")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            signals,
            vec![
                (
                    "Event a".into(),
                    "dropped".into(),
                    Some("it is no longer shared".into())
                ),
                ("Event a".into(), "handled".into(), None),
                ("Event b".into(), "new".into(), None),
            ]
        );
        // Nothing is announced as removed.
        assert!(
            !kinds(&db)
                .await
                .iter()
                .any(|kind| kind.ends_with(".removed"))
        );
    }

    #[tokio::test]
    async fn the_first_sync_sets_an_unchosen_time_zone_and_never_a_chosen_one() {
        let (db, user, device) = seeded().await;
        let sync = |seq: i64, tz: &str| request(json!({ "seq": seq, "device": { "tz": tz } }));
        let zone = |db: SqlitePool, user: String| async move {
            sqlx::query_scalar::<_, String>("SELECT timezone FROM users WHERE id = ?")
                .bind(user)
                .fetch_one(&db)
                .await
                .unwrap()
        };

        // Not a zone: nothing changes.
        handle(&db, &user, &device, sync(1, "Mars/Olympus"))
            .await
            .unwrap();
        assert_eq!(zone(db.clone(), user.clone()).await, "UTC");
        // Still the default: the device's zone becomes the user's.
        handle(&db, &user, &device, sync(2, "Europe/Berlin"))
            .await
            .unwrap();
        assert_eq!(zone(db.clone(), user.clone()).await, "Europe/Berlin");
        // It is set once; a phone that travels does not move quiet hours.
        handle(&db, &user, &device, sync(3, "America/New_York"))
            .await
            .unwrap();
        assert_eq!(zone(db.clone(), user.clone()).await, "Europe/Berlin");

        // A zone chosen in settings — even UTC — is never overwritten.
        crate::services::accounts::set_user_timezone(&db, &user, "UTC")
            .await
            .unwrap();
        handle(&db, &user, &device, sync(4, "Europe/Berlin"))
            .await
            .unwrap();
        assert_eq!(zone(db.clone(), user.clone()).await, "UTC");
    }

    /// What the phone does on sign-out: `DELETE /api/v1/devices/{id}`.
    #[tokio::test]
    async fn removing_a_device_forgets_its_context_and_what_was_queued_for_it() {
        let (db, user, device) = seeded().await;
        handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1", "descriptors": [phone_descriptor()],
                "context": { "calendar": { "mode": "full", "upsert": [
                    { "id": "a", "title": "Dentist", "start": "2030-12-15T09:00:00Z", "end": "2030-12-15T10:00:00Z" }
                ] } }
            })),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO notification_outbox (id, user_id, device_id, channel, payload_enc) VALUES ('n1', ?, ?, 'apns_alert', 'x')")
            .bind(&user)
            .bind(&device)
            .execute(&db)
            .await
            .unwrap();

        assert!(devices::revoke(&db, &user, &device).await.unwrap());
        // Removing it again is not an error, just nothing to do.
        assert!(!devices::revoke(&db, &user, &device).await.unwrap());

        let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(items, 0);
        let signal: (String, Option<String>) = sqlx::query_as("SELECT status, reason FROM signals")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            signal,
            ("dropped".into(), Some("it is no longer shared".into()))
        );
        let queued: String = sqlx::query_scalar("SELECT status FROM notification_outbox")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(queued, "dropped");
        assert!(devices::get(&db, &user, &device).await.unwrap().is_none());
    }

    /// The reminders and contacts blocks exactly as the plan writes them,
    /// with nothing on the server but their descriptors.
    #[tokio::test]
    async fn reminders_and_contacts_need_a_descriptor_and_no_server_code() {
        let (db, user, device) = seeded().await;
        let described = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 1, "connectors_hash": "h1",
                "descriptors": [reminders_descriptor(), contacts_descriptor()],
                "capabilities": { "reminders": "full", "contacts": "limited" }
            })),
        )
        .await
        .unwrap();
        // Neither is bound to a window: only whether everything is wanted.
        assert_eq!(
            Value::Object(described.want.clone()),
            json!({ "contacts": { "full": true, "details_for": [] }, "reminders": { "full": true } })
        );

        let first = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 2, "connectors_hash": "h1", "taken_at": "2026-12-14T08:02:11Z",
                "capabilities": { "reminders": "full", "contacts": "limited" },
                "device": { "battery": 0.62, "tz": "Europe/Berlin", "audio_route": "bluetooth" },
                "context": {
                    "reminders": { "mode": "full", "items": [
                        { "id": "r1", "list": "Home", "title": "Call the roofer", "due": "2026-12-18T09:00:00Z", "done": false, "hash": "a" },
                        { "id": "r2", "list": "Home", "title": "Buy tulips", "due": null, "done": false, "hash": "b" },
                        { "id": "r3", "list": "Work", "title": "Send the offer", "due": "2026-12-12T09:00:00Z", "done": true, "hash": "c" }
                    ] },
                    "contacts": { "mode": "delta", "access": "limited",
                        "upsert": [ { "id": "c1", "name": "Anna Weber", "nickname": "Anni",
                                      "relations": [ { "label": "sister", "name": "Maria Weber" } ],
                                      "birthday": "03-14", "dates": [ { "label": "anniversary", "date": "06-02" } ], "hash": "d" } ],
                        "delete": ["gone"] }
                }
            })),
        )
        .await
        .unwrap();
        assert_eq!(
            Value::Object(first.want.clone()),
            json!({ "contacts": { "full": false, "details_for": [] }, "reminders": { "full": false } })
        );
        assert!(!first.want_descriptors);
        // Open reminders are new things to do; the one already done and the
        // address book filling up are not news.
        assert_eq!(kinds(&db).await, vec!["task.added", "task.added"]);

        let task = sqlx::query(
            "SELECT concept, title, starts_at, data_json, device_id FROM context_items WHERE external_id = 'r1'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(task.get::<String, _>("concept"), "task");
        assert_eq!(
            task.get::<String, _>("starts_at"),
            "2026-12-18T09:00:00.000Z"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&task.get::<String, _>("data_json")).unwrap(),
            json!({ "title": "Call the roofer", "due_at": "2026-12-18T09:00:00.000Z", "done": false, "list": "Home" })
        );
        let person = sqlx::query(
            "SELECT name, nickname, birthday, importance, source, identifiers_json FROM people WHERE user_id = ?",
        )
        .bind(&user)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(person.get::<String, _>("name"), "Anna Weber");
        assert_eq!(person.get::<String, _>("nickname"), "Anni");
        assert_eq!(person.get::<String, _>("birthday"), "03-14");
        assert_eq!(person.get::<i64, _>("importance"), 1);
        assert_eq!(person.get::<String, _>("source"), "device:contacts");
        assert_eq!(person.get::<String, _>("identifiers_json"), "[]");
        // People are people, not context items.
        let stored: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM context_items WHERE concept <> 'task'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(stored, 0);

        // Anna matters a lot to the user: from now on the server asks for
        // the ways to reach her — her, and nobody else.
        sqlx::query("UPDATE people SET importance = 2")
            .execute(&db)
            .await
            .unwrap();

        // A reminder is ticked off, another edited; a contact the server
        // asked about arrives with its identifiers.
        let asked = handle(
            &db,
            &user,
            &device,
            request(json!({
                "seq": 3, "connectors_hash": "h1",
                "context": {
                    "reminders": { "mode": "full", "items": [
                        { "id": "r1", "list": "Home", "title": "Call the roofer", "due": "2026-12-18T09:00:00Z", "done": true, "hash": "a2" },
                        { "id": "r2", "list": "Garden", "title": "Buy tulips", "due": null, "done": false, "hash": "b2" }
                    ] },
                    "contacts": { "mode": "delta", "access": "limited",
                        "upsert": [ { "id": "c1", "name": "Anna Weber", "nickname": "Anni",
                                      "relations": [ { "label": "sister", "name": "Maria Weber" } ],
                                      "birthday": "03-14", "dates": [ { "label": "anniversary", "date": "06-02" } ], "hash": "d",
                                      "identifiers": [ { "type": "email", "value": "anna@example.test" } ] } ],
                        "delete": [] }
                }
            })),
        )
        .await
        .unwrap();
        assert_eq!(
            asked.want["contacts"],
            json!({ "full": false, "details_for": ["c1"] })
        );
        // Done is told; the edit and the reminder that is gone are not.
        assert_eq!(
            kinds(&db).await,
            vec!["task.added", "task.added", "task.completed"]
        );
        let identifiers: String = sqlx::query_scalar("SELECT identifiers_json FROM people")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&identifiers).unwrap(),
            json!([ { "type": "email", "value": "anna@example.test", "provider_id": "device:contacts", "confirmed": true } ])
        );

        // The user takes the address book away on the phone: its people go.
        let off = handle(
            &db,
            &user,
            &device,
            request(
                json!({ "seq": 4, "connectors_hash": "h1", "capabilities": { "contacts": "off" } }),
            ),
        )
        .await
        .unwrap();
        assert!(!off.want.contains_key("contacts"));
        let (people, links): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM people), (SELECT COUNT(*) FROM people_links)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!((people, links), (0, 0));
    }

    #[tokio::test]
    async fn the_audio_route_is_kept_when_it_is_one_of_the_six_and_ignored_otherwise() {
        let (db, user, device) = seeded().await;
        let sync = |seq: i64, device: Value| request(json!({ "seq": seq, "device": device }));
        let route = || async {
            devices::get(&db, &user, &device)
                .await
                .unwrap()
                .unwrap()
                .audio_route
        };
        handle(&db, &user, &device, sync(1, json!({ "battery": 0.5 })))
            .await
            .unwrap();
        assert_eq!(route().await, None);
        handle(
            &db,
            &user,
            &device,
            sync(2, json!({ "audio_route": "headphones" })),
        )
        .await
        .unwrap();
        assert_eq!(route().await.as_deref(), Some("headphones"));
        // Not one of the six (a device name, a number): not an error, not kept.
        for (seq, odd) in [
            (3, json!("Anna's AirPods")),
            (4, json!(7)),
            (5, json!(null)),
        ] {
            handle(
                &db,
                &user,
                &device,
                sync(seq, json!({ "audio_route": odd })),
            )
            .await
            .unwrap();
            assert_eq!(route().await.as_deref(), Some("headphones"));
        }
        for (seq, known) in devices::AUDIO_ROUTES.iter().enumerate() {
            handle(
                &db,
                &user,
                &device,
                sync(10 + seq as i64, json!({ "audio_route": known })),
            )
            .await
            .unwrap();
            assert_eq!(route().await.as_deref(), Some(*known));
        }

        // The delivery policy knows it while it is fresh.
        let policy = crate::proactive::delivery::Policy::for_user(&db, &user).await;
        let moment = crate::proactive::delivery::load_state(
            &db,
            &user,
            "topic",
            chrono_tz::UTC,
            Utc::now(),
            &policy,
        )
        .await
        .unwrap();
        assert_eq!(moment.audio_route.as_deref(), Some("airplay"));
        let later = crate::proactive::delivery::load_state(
            &db,
            &user,
            "topic",
            chrono_tz::UTC,
            Utc::now() + chrono::Duration::hours(2),
            &policy,
        )
        .await
        .unwrap();
        assert_eq!(later.audio_route, None);
    }

    #[test]
    fn the_full_wire_request_of_the_plan_parses() {
        let request: SyncRequest = serde_json::from_value(json!({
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
            json!({ "ack_seq": 418, "want": {}, "commands": [] })
        );
    }

    #[tokio::test]
    async fn the_names_of_the_phones_places_replace_what_was_known_and_nothing_but_names_is_kept() {
        let (db, user, device) = seeded().await;
        let names = || async {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT place_names_json FROM devices WHERE id = ?",
            )
            .bind(&device)
            .fetch_one(&db)
            .await
            .unwrap()
            .map(|names| serde_json::from_str::<Value>(&names).unwrap())
        };
        // A phone that never said which places it has: nothing is known.
        handle(&db, &user, &device, request(json!({ "seq": 1 })))
            .await
            .unwrap();
        assert_eq!(names().await, None);

        // Cleaned like the name of where the phone is; one name once;
        // anything that is not a name (where the place is, say) is not kept.
        let long = "x".repeat(60);
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 2, "places": [
                "  Home ", "Work", "home", "", 7, { "name": "Gym", "lat": 52.5, "lon": 13.4 },
                "Mum's\n house", long,
            ]})),
        )
        .await
        .unwrap();
        assert_eq!(
            names().await,
            Some(json!(["Home", "Work", "Mum's house", "x".repeat(40)]))
        );

        // Left out: nothing changed. Not a list: nothing changed either.
        handle(&db, &user, &device, request(json!({ "seq": 3 })))
            .await
            .unwrap();
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 4, "places": "Home" })),
        )
        .await
        .unwrap();
        assert_eq!(names().await.unwrap().as_array().unwrap().len(), 4);

        // The whole list each time: a place removed or renamed is gone.
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 5, "places": ["Work", "Flat"] })),
        )
        .await
        .unwrap();
        assert_eq!(names().await, Some(json!(["Work", "Flat"])));
        // No places at all is something a phone can say.
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 6, "places": [] })),
        )
        .await
        .unwrap();
        assert_eq!(names().await, Some(json!([])));
        // An upload that is not newer changes nothing.
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 6, "places": ["Late"] })),
        )
        .await
        .unwrap();
        assert_eq!(names().await, Some(json!([])));

        // More than a phone can name: the first ones are kept.
        let many: Vec<String> = (0..MAX_PLACE_NAMES + 10).map(|n| format!("P{n}")).collect();
        handle(
            &db,
            &user,
            &device,
            request(json!({ "seq": 7, "places": many })),
        )
        .await
        .unwrap();
        assert_eq!(
            names().await.unwrap().as_array().unwrap().len(),
            MAX_PLACE_NAMES
        );
    }

    #[tokio::test]
    async fn arriving_leaving_and_do_not_disturb_are_kept_as_names_and_told_as_things_that_happened()
     {
        let (db, user, device) = seeded().await;
        let upload = |seq: i64, context: Value| request(json!({ "seq": seq, "context": context }));
        let seen = || async {
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT kind, title, hint_importance FROM signals ORDER BY received_at, rowid",
            )
            .fetch_all(&db)
            .await
            .unwrap()
        };

        // The first report says where the phone is, not that it got there.
        handle(&db, &user, &device, upload(1, json!({
            "place": { "label": "  home ", "since": "2026-12-15T07:00:00Z", "lat": 52.5, "lon": 13.4 },
            "focus": { "active": false }
        })))
        .await
        .unwrap();
        assert!(seen().await.is_empty());
        let place: String = sqlx::query_scalar("SELECT place_json FROM devices WHERE id = ?")
            .bind(&device)
            .fetch_one(&db)
            .await
            .unwrap();
        // The name and since when. Nothing else the phone sent is kept.
        assert_eq!(
            serde_json::from_str::<Value>(&place).unwrap(),
            json!({ "label": "home", "since": "2026-12-15T07:00:00.000Z" })
        );

        // Nothing is open: leaving is noted as unimportant.
        handle(
            &db,
            &user,
            &device,
            upload(
                2,
                json!({ "place": { "label": null, "since": "2026-12-15T08:00:00Z" } }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            seen().await,
            vec![(
                "place.left".to_string(),
                "Left: home".to_string(),
                Some("low".to_string())
            )]
        );

        // Something is open ("when I get to work…"): arriving is worth a look.
        sqlx::query("INSERT INTO open_loops (id, user_id, kind, title, created_by) VALUES ('l1', ?, 'reminder', 'Call the school when I am at work', 'user')")
            .bind(&user)
            .execute(&db)
            .await
            .unwrap();
        handle(
            &db,
            &user,
            &device,
            upload(
                3,
                json!({ "place": { "label": "work", "since": "2026-12-15T08:30:00Z" } }),
            ),
        )
        .await
        .unwrap();
        let all = seen().await;
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[1],
            (
                "place.arrived".to_string(),
                "Arrived: work".to_string(),
                None
            )
        );
        // The same place again is not news.
        handle(
            &db,
            &user,
            &device,
            upload(
                4,
                json!({ "place": { "label": "work", "since": "2026-12-15T08:30:00Z" } }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(seen().await.len(), 2);

        // "Do not disturb" going on is told once; a Focus marked normal for
        // Selu holds nothing back, so switching to it is the end of it.
        handle(
            &db,
            &user,
            &device,
            upload(5, json!({ "focus": { "active": true, "level": "quiet" } })),
        )
        .await
        .unwrap();
        handle(
            &db,
            &user,
            &device,
            upload(6, json!({ "focus": { "active": true, "level": "quiet" } })),
        )
        .await
        .unwrap();
        handle(
            &db,
            &user,
            &device,
            upload(7, json!({ "focus": { "active": true, "level": "normal" } })),
        )
        .await
        .unwrap();
        let all = seen().await;
        assert_eq!(all.len(), 4);
        assert_eq!(all[2].0, "focus.changed");
        assert_eq!(all[2].1, "The user asked not to be disturbed");
        assert_eq!(all[2].2.as_deref(), Some("low"));
        assert_eq!(all[3].1, "The user can be disturbed again");
        assert!(holds_things_back(&json!({ "active": true, "level": null })));
        assert!(!holds_things_back(
            &json!({ "active": true, "level": "normal" })
        ));
        assert!(!holds_things_back(
            &json!({ "active": false, "level": "quiet" })
        ));
    }
}
