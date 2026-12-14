//! The inbound door: a way in for things outside Selu — a script, an
//! automation tool, another service's webhook.
//!
//! A door is a source of the `core:inbound` provider. What is posted to it is
//! one signal in the common envelope and goes down the same path as every
//! other signal. Nothing here needs a phone.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::permissions::CredentialStore;
use crate::providers::concepts::is_core_kind;
use crate::providers::contract::Origin;
use crate::providers::ingest::{self, SignalEnvelope};
use crate::providers::registry::{self, Source};
use crate::services::digest::{constant_time_eq, random_token};

const PROVIDER_NAME: &str = "inbound";
const MODE: &str = "inbound";
const DECL_ID: &str = "door";

/// A user can open this many doors.
pub const MAX_DOORS_PER_USER: i64 = 20;
/// A flood guard, not a product limit: a door takes this many posts per hour
/// (ten a minute on average). It protects against a sender that misbehaves —
/// a script in a loop — and is far above what a person's own things send.
/// What gets through is judged by the rule tier and the cheap model like
/// everything else.
pub const MAX_SIGNALS_PER_HOUR: usize = 600;
const WINDOW: Duration = Duration::from_secs(3600);

const MAX_NAME_CHARS: usize = 60;
const MAX_KIND_CHARS: usize = 64;
const MAX_TITLE_CHARS: usize = 200;
const MAX_KEY_CHARS: usize = 200;
const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_LIST_ENTRIES: usize = 20;

/// The provider id every door belongs to: `core:inbound`.
pub fn provider_id() -> String {
    registry::provider_id(Origin::Core, PROVIDER_NAME)
}

/// Core declares the door like any provider declares itself.
async fn ensure_provider(db: &SqlitePool) -> Result<String> {
    let declaration = json!({
        "contract": 1,
        "id": PROVIDER_NAME,
        "label": { "en": "From outside", "de": "Von außen" },
        "context": [],
    });
    let (id, _) = registry::store_declaration(db, Origin::Core, &declaration)
        .await?
        .context("the inbound provider could not be declared")?;
    Ok(id)
}

/// A door as its owner sees it. Never carries the token.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Door {
    pub id: String,
    pub name: String,
    pub paused: bool,
    pub last_used_at: Option<String>,
    pub created_at: String,
}

impl From<Source> for Door {
    fn from(source: Source) -> Self {
        let paused = !source.is_watched();
        Self {
            id: source.id,
            name: source.name,
            paused,
            last_used_at: source.last_ok_at,
            created_at: source.created_at,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DoorError {
    NameMissing,
    TooMany,
}

/// Open a door. The token is returned once and stored encrypted; it cannot
/// be read again.
pub async fn create_door(
    db: &SqlitePool,
    credentials: &CredentialStore,
    user_id: &str,
    name: &str,
) -> Result<Result<(Door, String), DoorError>> {
    let name: String = name.trim().chars().take(MAX_NAME_CHARS).collect();
    if name.is_empty() {
        return Ok(Err(DoorError::NameMissing));
    }
    let open: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "open!: i64" FROM sources WHERE user_id = ? AND mode = ?"#,
        user_id,
        MODE
    )
    .fetch_one(db)
    .await?;
    if open >= MAX_DOORS_PER_USER {
        return Ok(Err(DoorError::TooMany));
    }
    let provider_id = ensure_provider(db).await?;
    let id = Uuid::new_v4().to_string();
    let token = random_token(32)?;
    // The token first: a door without one could never be used.
    credentials
        .set_user(user_id, &provider_id, &id, &token)
        .await
        .context("store the door's token")?;
    sqlx::query!(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, enabled, created_by)
         VALUES (?, ?, ?, ?, ?, ?, 1, 'user')",
        id,
        user_id,
        provider_id,
        DECL_ID,
        MODE,
        name
    )
    .execute(db)
    .await
    .context("store the door")?;
    let source = registry::get_source(db, &id)
        .await?
        .context("door vanished after insert")?;
    Ok(Ok((source.into(), token)))
}

/// A user's doors, oldest first.
pub async fn list_doors(db: &SqlitePool, user_id: &str) -> Result<Vec<Door>> {
    let ids: Vec<String> = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM sources WHERE user_id = ? AND mode = ? ORDER BY created_at, id"#,
        user_id,
        MODE
    )
    .fetch_all(db)
    .await?;
    let mut doors = Vec::new();
    for id in ids {
        if let Some(source) = registry::get_source(db, &id).await? {
            doors.push(source.into());
        }
    }
    Ok(doors)
}

/// Close a door for good. `false` when it is not the caller's door.
pub async fn delete_door(
    db: &SqlitePool,
    credentials: &CredentialStore,
    user_id: &str,
    door_id: &str,
) -> Result<bool> {
    // What came through and has not been looked at yet goes with the door.
    sqlx::query!(
        "UPDATE signals SET status = 'dropped', reason = 'its source was removed'
         WHERE source_id = ? AND user_id = ? AND run_id IS NULL AND status IN ('new', 'escalated')
           AND EXISTS (SELECT 1 FROM sources WHERE id = ? AND user_id = ? AND mode = ?)",
        door_id,
        user_id,
        door_id,
        user_id,
        MODE
    )
    .execute(db)
    .await?;
    let removed = sqlx::query!(
        "DELETE FROM sources WHERE id = ? AND user_id = ? AND mode = ?",
        door_id,
        user_id,
        MODE
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    if removed {
        credentials
            .delete_user(user_id, &provider_id(), door_id)
            .await?;
    }
    Ok(removed)
}

/// Counts what came through each door in the last hour. In memory: a restart
/// forgets it, which only ever lets a little more in.
#[derive(Clone, Default)]
pub struct DoorLimiter {
    seen: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl DoorLimiter {
    /// Count one more for this door. `Err` carries the seconds to wait.
    async fn admit(&self, door_id: &str, now: Instant) -> Result<(), u64> {
        let mut seen = self.seen.lock().await;
        let window = seen.entry(door_id.to_string()).or_default();
        while window
            .front()
            .is_some_and(|at| now.duration_since(*at) >= WINDOW)
        {
            window.pop_front();
        }
        if window.len() >= MAX_SIGNALS_PER_HOUR {
            let oldest = *window.front().expect("a full window has a first entry");
            let wait = WINDOW.saturating_sub(now.duration_since(oldest));
            return Err(wait.as_secs().max(1));
        }
        window.push_back(now);
        Ok(())
    }
}

/// Why something posted to a door was not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No such door, or not its token. Deliberately one answer for both.
    NotAllowed,
    TooMany {
        retry_after_secs: u64,
    },
    /// The body is not a usable signal; the code says which part.
    Invalid(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted {
        signal_id: String,
    },
    /// The same `dedup_key` came through this door before.
    Duplicate,
    /// The user stopped this door; nothing is stored.
    Paused,
}

fn short_text(body: &Value, key: &str, max_chars: usize) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.chars().count() <= max_chars)
        .map(str::to_string)
}

fn is_valid_kind(kind: &str) -> bool {
    kind.chars().count() <= MAX_KIND_CHARS
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && kind.chars().next().is_some_and(|c| c.is_ascii_lowercase())
}

/// A short list of short texts or small objects, or nothing.
fn small_list(body: &Value, key: &str) -> Result<Value, Refusal> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(json!([])),
        Some(Value::Array(entries)) if entries.len() <= MAX_LIST_ENTRIES => {
            Ok(Value::Array(entries.clone()))
        }
        Some(_) => Err(Refusal::Invalid(match key {
            "people" => "signal.people_invalid",
            _ => "signal.refs_invalid",
        })),
    }
}

/// Read the posted body into the common envelope.
fn read_envelope(
    door_id: &str,
    body: &Value,
    now: DateTime<Utc>,
) -> Result<SignalEnvelope, Refusal> {
    if !body.is_object() {
        return Err(Refusal::Invalid("signal.not_an_object"));
    }
    let kind =
        short_text(body, "kind", MAX_KIND_CHARS).ok_or(Refusal::Invalid("signal.kind_missing"))?;
    if !is_valid_kind(&kind) {
        return Err(Refusal::Invalid("signal.kind_invalid"));
    }
    // Kinds core raises itself cannot be claimed from outside.
    if is_core_kind(&kind) {
        return Err(Refusal::Invalid("signal.kind_reserved"));
    }
    let title = short_text(body, "title", MAX_TITLE_CHARS)
        .ok_or(Refusal::Invalid("signal.title_missing"))?;
    let dedup_key = match body.get("dedup_key") {
        None | Some(Value::Null) => Uuid::new_v4().to_string(),
        Some(_) => short_text(body, "dedup_key", MAX_KEY_CHARS)
            .ok_or(Refusal::Invalid("signal.dedup_key_invalid"))?,
    };
    let topic = match body.get("topic") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            short_text(body, "topic", MAX_KEY_CHARS)
                .ok_or(Refusal::Invalid("signal.topic_invalid"))?,
        ),
    };
    let occurred_at = match body.get("occurred_at") {
        None | Some(Value::Null) => now,
        Some(value) => value
            .as_str()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc))
            .ok_or(Refusal::Invalid("signal.occurred_at_invalid"))?,
    };
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    if payload.to_string().len() > MAX_PAYLOAD_BYTES {
        return Err(Refusal::Invalid("signal.payload_too_large"));
    }
    Ok(SignalEnvelope {
        kind,
        // Keys are the door's own: two doors can use the same key.
        dedup_key: format!("inbound:{door_id}:{dedup_key}"),
        title,
        people: small_list(body, "people")?,
        refs: small_list(body, "refs")?,
        topic,
        hint_importance: None,
        hint_urgency: None,
        // Kept apart from what core itself puts into a payload, so nothing
        // posted here can pass for an item of a shared concept.
        payload: json!({ "data": payload }),
        occurred_at,
        expires_at: None,
    })
}

/// Take one signal through a door.
pub async fn accept(
    db: &SqlitePool,
    credentials: &CredentialStore,
    limiter: &DoorLimiter,
    door_id: &str,
    presented_token: &str,
    body: &Value,
) -> Result<Result<Outcome, Refusal>> {
    let source = match registry::get_source(db, door_id).await? {
        Some(source) if source.mode == MODE => source,
        _ => return Ok(Err(Refusal::NotAllowed)),
    };
    let stored = credentials
        .get_user(&source.user_id, &source.provider_id, &source.id)
        .await?;
    let allowed = stored
        .as_deref()
        .is_some_and(|token| constant_time_eq(token.as_bytes(), presented_token.as_bytes()));
    if !allowed {
        return Ok(Err(Refusal::NotAllowed));
    }
    if let Err(retry_after_secs) = limiter.admit(&source.id, Instant::now()).await {
        return Ok(Err(Refusal::TooMany { retry_after_secs }));
    }
    let envelope = match read_envelope(&source.id, body, Utc::now()) {
        Ok(envelope) => envelope,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if !source.is_watched() {
        return Ok(Ok(Outcome::Paused));
    }
    let outcome = match ingest::write_signal(db, &source, &envelope).await? {
        Some(signal_id) => Outcome::Accepted { signal_id },
        None => Outcome::Duplicate,
    };
    sqlx::query!(
        "UPDATE sources SET last_ok_at = datetime('now'), last_error = NULL WHERE id = ?",
        source.id
    )
    .execute(db)
    .await?;
    Ok(Ok(outcome))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;

    fn store(db: &SqlitePool) -> CredentialStore {
        CredentialStore::new(db.clone(), [3u8; 32])
    }

    async fn open(db: &SqlitePool, user_id: &str) -> (Door, String) {
        create_door(db, &store(db), user_id, "  Washing machine ")
            .await
            .unwrap()
            .unwrap()
    }

    fn finished() -> Value {
        json!({ "kind": "appliance.finished", "title": "The washing machine has finished" })
    }

    async fn post(
        db: &SqlitePool,
        door: &str,
        token: &str,
        body: &Value,
    ) -> Result<Outcome, Refusal> {
        accept(db, &store(db), &DoorLimiter::default(), door, token, body)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_door_takes_a_signal_with_its_token_only() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let (door, token) = open(&db, &user).await;
        assert_eq!(door.name, "Washing machine");

        // The token is not readable in the database.
        let stored: String = sqlx::query_scalar(
            "SELECT encrypted_value FROM user_credentials WHERE credential_name = ?",
        )
        .bind(&door.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(!stored.contains(&token));

        assert_eq!(
            post(&db, &door.id, "wrong", &finished()).await,
            Err(Refusal::NotAllowed)
        );
        assert_eq!(
            post(&db, "no-such-door", &token, &finished()).await,
            Err(Refusal::NotAllowed)
        );
        let Ok(Outcome::Accepted { signal_id }) = post(&db, &door.id, &token, &finished()).await
        else {
            panic!("the signal should be accepted");
        };

        let (kind, title, provider, source, status, payload): (String, String, String, String, String, String) =
            sqlx::query_as("SELECT kind, title, provider_id, source_id, status, payload_json FROM signals WHERE id = ?")
                .bind(&signal_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(kind, "appliance.finished");
        assert_eq!(title, "The washing machine has finished");
        assert_eq!(provider, "core:inbound");
        assert_eq!(source, door.id);
        assert_eq!(status, "new");
        assert_eq!(payload, r#"{"data":{}}"#);

        let listed = list_doors(&db, &user).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].last_used_at.is_some());
    }

    #[tokio::test]
    async fn the_same_key_is_one_signal_and_no_key_is_always_new() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let (door, token) = open(&db, &user).await;
        let (other, other_token) = open(&db, &user).await;
        let mut keyed = finished();
        keyed["dedup_key"] = json!("load-17");

        assert!(matches!(
            post(&db, &door.id, &token, &keyed).await,
            Ok(Outcome::Accepted { .. })
        ));
        assert_eq!(
            post(&db, &door.id, &token, &keyed).await,
            Ok(Outcome::Duplicate)
        );
        // Another door's keys are its own.
        assert!(matches!(
            post(&db, &other.id, &other_token, &keyed).await,
            Ok(Outcome::Accepted { .. })
        ));
        for _ in 0..2 {
            assert!(matches!(
                post(&db, &door.id, &token, &finished()).await,
                Ok(Outcome::Accepted { .. })
            ));
        }
    }

    #[tokio::test]
    async fn what_is_posted_must_be_a_usable_signal_of_its_own_kind() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let (door, token) = open(&db, &user).await;
        let cases = [
            (json!("text"), "signal.not_an_object"),
            (json!({ "title": "x" }), "signal.kind_missing"),
            (
                json!({ "kind": "Bad Kind", "title": "x" }),
                "signal.kind_invalid",
            ),
            // Kinds core raises itself cannot be claimed from outside.
            (
                json!({ "kind": "event.added", "title": "x" }),
                "signal.kind_reserved",
            ),
            (
                json!({ "kind": "time.day_start", "title": "x" }),
                "signal.kind_reserved",
            ),
            (json!({ "kind": "a.b" }), "signal.title_missing"),
            (
                json!({ "kind": "a.b", "title": "x", "occurred_at": "yesterday" }),
                "signal.occurred_at_invalid",
            ),
            (
                json!({ "kind": "a.b", "title": "x", "people": "Anna" }),
                "signal.people_invalid",
            ),
            (
                json!({ "kind": "a.b", "title": "x", "payload": "y".repeat(MAX_PAYLOAD_BYTES) }),
                "signal.payload_too_large",
            ),
        ];
        for (body, code) in cases {
            assert_eq!(
                post(&db, &door.id, &token, &body).await,
                Err(Refusal::Invalid(code)),
                "{body}"
            );
        }
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(stored, 0);

        // A payload cannot pass for an item of a shared concept.
        let body =
            json!({ "kind": "a.b", "title": "x", "payload": { "item": { "title": "Fake" } } });
        assert!(post(&db, &door.id, &token, &body).await.is_ok());
        let payload: String = sqlx::query_scalar("SELECT payload_json FROM signals")
            .fetch_one(&db)
            .await
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert!(payload.get("item").is_none());
        assert_eq!(payload["data"]["item"]["title"], "Fake");
    }

    #[tokio::test]
    async fn a_door_lets_only_so_many_in_per_hour() {
        let limiter = DoorLimiter::default();
        let start = Instant::now();
        for _ in 0..MAX_SIGNALS_PER_HOUR {
            assert!(limiter.admit("door", start).await.is_ok());
        }
        let wait = limiter
            .admit("door", start + Duration::from_secs(600))
            .await
            .unwrap_err();
        assert_eq!(wait, 3000);
        // Another door is not affected, and the hour passes.
        assert!(limiter.admit("other", start).await.is_ok());
        assert!(limiter.admit("door", start + WINDOW).await.is_ok());

        // Through the door itself: the one too many is refused and not stored.
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let (door, token) = open(&db, &user).await;
        let limiter = DoorLimiter::default();
        let credentials = store(&db);
        for _ in 0..MAX_SIGNALS_PER_HOUR {
            let taken = accept(&db, &credentials, &limiter, &door.id, &token, &finished())
                .await
                .unwrap();
            assert!(taken.is_ok());
        }
        let refused = accept(&db, &credentials, &limiter, &door.id, &token, &finished())
            .await
            .unwrap();
        assert!(matches!(refused, Err(Refusal::TooMany { .. })));
        // A wrong token never uses up the door's allowance.
        let limiter = DoorLimiter::default();
        for _ in 0..(MAX_SIGNALS_PER_HOUR + 5) {
            let refused = accept(&db, &credentials, &limiter, &door.id, "wrong", &finished())
                .await
                .unwrap();
            assert_eq!(refused, Err(Refusal::NotAllowed));
        }
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signals")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(stored, MAX_SIGNALS_PER_HOUR as i64);
    }

    #[tokio::test]
    async fn doors_belong_to_their_owner_and_close_for_good() {
        let db = fixtures::test_db().await;
        let owner = fixtures::seed_user(&db).await;
        let stranger = fixtures::seed_user(&db).await;
        let credentials = store(&db);
        let (door, token) = open(&db, &owner).await;

        assert_eq!(
            create_door(&db, &credentials, &owner, "   ").await.unwrap(),
            Err(DoorError::NameMissing)
        );
        assert!(list_doors(&db, &stranger).await.unwrap().is_empty());
        assert!(post(&db, &door.id, &token, &finished()).await.is_ok());
        assert!(
            !delete_door(&db, &credentials, &stranger, &door.id)
                .await
                .unwrap()
        );
        let waiting: String = sqlx::query_scalar("SELECT status FROM signals")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(waiting, "new");
        assert!(
            delete_door(&db, &credentials, &owner, &door.id)
                .await
                .unwrap()
        );
        // What had come through and was not looked at yet goes with the door.
        let (status, reason): (String, String) =
            sqlx::query_as("SELECT status, reason FROM signals")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(
            (status.as_str(), reason.as_str()),
            ("dropped", "its source was removed")
        );
        assert_eq!(
            post(&db, &door.id, &token, &finished()).await,
            Err(Refusal::NotAllowed)
        );
        let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_credentials")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(tokens, 0);

        // A stopped door takes nothing in.
        let (door, token) = open(&db, &owner).await;
        sqlx::query("UPDATE sources SET stopped_by_user = 1 WHERE id = ?")
            .bind(&door.id)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            post(&db, &door.id, &token, &finished()).await,
            Ok(Outcome::Paused)
        );
    }
}
