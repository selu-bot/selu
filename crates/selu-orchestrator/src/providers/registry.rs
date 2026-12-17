//! The provider registry: what each provider declared, and the sources a
//! user's Selu watches.

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::providers::contract::{self, Declaration, Origin, Problem, Validated, codes};
use crate::providers::declared::Tools;
use crate::services::digest::sha256_hex;

/// Which parts of a declaration this core reads. Changing it makes every
/// stored declaration be validated again on its next sync.
const READS: &str = "context,signals,watchers,listeners";

pub fn provider_id(origin: Origin, id: &str) -> String {
    format!("{}:{}", origin.as_str(), id)
}

#[derive(Debug, Clone)]
pub struct StoredProvider {
    pub id: String,
    /// `None` when the declaration was ignored or never arrived.
    pub declaration: Option<Declaration>,
}

/// Validate a raw declaration and store its normalised copy.
///
/// A declaration whose hash is already stored is not validated again. Returns
/// `None` when the declaration is so malformed that it has no usable id — then
/// there is no row to attach the problem to.
pub async fn store_declaration(
    db: &SqlitePool,
    origin: Origin,
    raw: &Value,
) -> Result<Option<(String, Validated)>> {
    store_declaration_with_tools(db, origin, raw, None).await
}

/// The same for a provider that has tools on the server; what it declares
/// for core to call is checked against them.
pub async fn store_declaration_with_tools(
    db: &SqlitePool,
    origin: Origin,
    raw: &Value,
    tools: Tools<'_>,
) -> Result<Option<(String, Validated)>> {
    let validated = contract::validate_with_tools(origin, raw, tools);
    let raw_id = raw
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| contract::is_valid_id(id));
    let Some(id) = validated
        .declaration
        .as_ref()
        .map(|declaration| declaration.id.as_str())
        .or(raw_id)
    else {
        return Ok(None);
    };
    let provider_id = provider_id(origin, id);
    // The tools are part of what was validated: a tool that changes its risk
    // class changes what the declaration may use.
    let tools_stamp = tools
        .map(|tools| {
            tools
                .iter()
                .map(|tool| format!("{}={}", tool.name, tool.risk.as_deref().unwrap_or("-")))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    // What core reads out of a declaration is part of it too: when core
    // learns to read more, what is stored is validated again.
    let hash = sha256_hex(
        format!(
            "{}|{tools_stamp}|reads:{READS}",
            serde_json::to_string(raw)?
        )
        .as_bytes(),
    );

    let unchanged = sqlx::query_scalar!(
        "SELECT declaration_hash FROM providers WHERE id = ?",
        provider_id
    )
    .fetch_optional(db)
    .await?
    .is_some_and(|stored| stored == hash);
    if !unchanged {
        let declaration_json = match &validated.declaration {
            Some(declaration) => serde_json::to_string(declaration)?,
            None => "{}".to_string(),
        };
        let origin = origin.as_str();
        let status = validated.status.as_str();
        let problems_json = serde_json::to_string(&validated.problems)?;
        sqlx::query!(
            "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash, status, problems_json, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, datetime('now'))
             ON CONFLICT(id) DO UPDATE SET
                origin = excluded.origin,
                contract = excluded.contract,
                declaration_json = excluded.declaration_json,
                declaration_hash = excluded.declaration_hash,
                status = excluded.status,
                problems_json = excluded.problems_json,
                updated_at = excluded.updated_at",
            provider_id,
            origin,
            validated.contract,
            declaration_json,
            hash,
            status,
            problems_json
        )
        .execute(db)
        .await
        .context("store provider declaration")?;
    }
    Ok(Some((provider_id, validated)))
}

/// Remember that items arrived for a provider that never declared itself.
/// Nothing is stored from such items; this row is where that is said.
pub async fn note_missing_declaration(db: &SqlitePool, origin: Origin, key: &str) -> Result<()> {
    if !contract::is_valid_id(key) {
        return Ok(());
    }
    let problems = serde_json::to_string(&[Problem {
        code: codes::DESCRIPTOR_MISSING.to_string(),
        at: String::new(),
    }])?;
    let provider_id = provider_id(origin, key);
    let origin = origin.as_str();
    sqlx::query!(
        "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash, status, problems_json)
         VALUES (?, ?, 0, '{}', '', 'ignored', ?)
         ON CONFLICT(id) DO NOTHING",
        provider_id,
        origin,
        problems
    )
    .execute(db)
    .await?;
    Ok(())
}

fn stored_provider(id: String, status: &str, declaration_json: &str) -> StoredProvider {
    let declaration = match status {
        "ok" | "partial" => serde_json::from_str(declaration_json).ok(),
        _ => None,
    };
    StoredProvider { id, declaration }
}

/// Every stored provider of one origin.
pub async fn list(db: &SqlitePool, origin: Origin) -> Result<Vec<StoredProvider>> {
    let origin = origin.as_str();
    let rows = sqlx::query!(
        r#"SELECT id as "id!", status, declaration_json FROM providers WHERE origin = ? ORDER BY id"#,
        origin
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| stored_provider(row.id, &row.status, &row.declaration_json))
        .collect())
}

/// What one provider declared, if it is usable.
pub async fn get_declaration(db: &SqlitePool, provider_id: &str) -> Result<Option<Declaration>> {
    let row = sqlx::query!(
        "SELECT status, declaration_json FROM providers WHERE id = ?",
        provider_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|row| {
        stored_provider(provider_id.to_string(), &row.status, &row.declaration_json).declaration
    }))
}

/// One thing one user's Selu watches.
#[derive(Debug, Clone)]
pub struct Source {
    pub id: String,
    pub user_id: String,
    pub provider_id: String,
    pub mode: String,
    pub name: String,
    pub sensitivity: String,
    pub enabled: bool,
    pub stopped_by_user: bool,
    pub last_ok_at: Option<String>,
    pub created_at: String,
}

impl Source {
    /// Core watches it and the user has not vetoed it.
    pub fn is_watched(&self) -> bool {
        self.enabled && !self.stopped_by_user
    }
}

pub async fn get_source(db: &SqlitePool, source_id: &str) -> Result<Option<Source>> {
    let source = sqlx::query_as!(
        Source,
        r#"SELECT id as "id!", user_id, provider_id, mode, name, sensitivity,
                  enabled as "enabled: bool", stopped_by_user as "stopped_by_user: bool",
                  last_ok_at, created_at
           FROM sources WHERE id = ?"#,
        source_id
    )
    .fetch_optional(db)
    .await?;
    Ok(source)
}

/// The source for a declared entry of a provider, created on first use.
/// Core decides what is watched: a new source starts watched.
pub async fn ensure_declared_source(
    db: &SqlitePool,
    user_id: &str,
    provider_id: &str,
    decl_id: &str,
    mode: &str,
    name: &str,
) -> Result<Source> {
    let id = Uuid::new_v4().to_string();
    sqlx::query!(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, enabled, created_by)
         VALUES (?, ?, ?, ?, ?, ?, 1, 'selu')
         ON CONFLICT(user_id, provider_id, decl_id, target) WHERE mode <> 'inbound' DO UPDATE SET name = excluded.name",
        id,
        user_id,
        provider_id,
        decl_id,
        mode,
        name
    )
    .execute(db)
    .await
    .context("ensure source")?;
    let source = sqlx::query_as!(
        Source,
        r#"SELECT id as "id!", user_id, provider_id, mode, name, sensitivity,
                  enabled as "enabled: bool", stopped_by_user as "stopped_by_user: bool",
                  last_ok_at, created_at
           FROM sources WHERE user_id = ? AND provider_id = ? AND decl_id = ? AND target = '' AND mode <> 'inbound'"#,
        user_id,
        provider_id,
        decl_id
    )
    .fetch_one(db)
    .await?;
    Ok(source)
}

/// The id of the source for a declared entry, if the user has one.
pub async fn declared_source_id(
    db: &SqlitePool,
    user_id: &str,
    provider_id: &str,
    decl_id: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM sources
           WHERE user_id = ? AND provider_id = ? AND decl_id = ? AND mode <> 'inbound'"#,
        user_id,
        provider_id,
        decl_id
    )
    .fetch_optional(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::providers::contract::Status;
    use crate::providers::contract::tests::phone_descriptor;
    use serde_json::json;
    use sqlx::Row;

    #[tokio::test]
    async fn a_descriptor_is_stored_once_and_replaced_when_it_changes() {
        let db = fixtures::test_db().await;
        let (id, validated) = store_declaration(&db, Origin::Device, &phone_descriptor())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, "device:calendar");
        assert_eq!(validated.status, Status::Ok);

        let first_stamp: String =
            sqlx::query_scalar("SELECT declaration_hash FROM providers WHERE id = ?")
                .bind(&id)
                .fetch_one(&db)
                .await
                .unwrap();
        store_declaration(&db, Origin::Device, &phone_descriptor())
            .await
            .unwrap();
        let mut changed = phone_descriptor();
        changed["label"]["en"] = json!("Your calendar");
        store_declaration(&db, Origin::Device, &changed)
            .await
            .unwrap();

        let providers = list(&db, Origin::Device).await.unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(
            providers[0].declaration.as_ref().unwrap().label.en,
            "Your calendar"
        );
        let second_stamp: String =
            sqlx::query_scalar("SELECT declaration_hash FROM providers WHERE id = ?")
                .bind(&id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_ne!(first_stamp, second_stamp);
    }

    #[tokio::test]
    async fn problems_are_stored_as_stable_codes() {
        let db = fixtures::test_db().await;
        let mut raw = phone_descriptor();
        raw["context"][0]["concept"] = json!("mood");
        store_declaration(&db, Origin::Device, &raw).await.unwrap();
        let row =
            sqlx::query("SELECT status, problems_json FROM providers WHERE id = 'device:calendar'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(row.get::<String, _>("status"), "partial");
        assert_eq!(
            row.get::<String, _>("problems_json"),
            r#"[{"code":"unknown_concept","at":"context[0].concept"}]"#
        );

        // Too new: ignored whole, still listed, nothing usable.
        store_declaration(
            &db,
            Origin::Device,
            &json!({ "contract": 9, "id": "later" }),
        )
        .await
        .unwrap();
        let later = list(&db, Origin::Device)
            .await
            .unwrap()
            .into_iter()
            .find(|provider| provider.id == "device:later")
            .unwrap();
        assert!(later.declaration.is_none());

        // No usable id: nothing to store.
        assert!(
            store_declaration(&db, Origin::Device, &json!({ "contract": 1 }))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_declared_source_is_created_once_per_user_and_starts_watched() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        store_declaration(&db, Origin::Device, &phone_descriptor())
            .await
            .unwrap();
        let first = ensure_declared_source(
            &db,
            &user,
            "device:calendar",
            "calendar",
            "sync",
            "Calendar",
        )
        .await
        .unwrap();
        let second = ensure_declared_source(
            &db,
            &user,
            "device:calendar",
            "calendar",
            "sync",
            "Kalender",
        )
        .await
        .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(second.name, "Kalender");
        assert!(second.is_watched());
        assert!(second.last_ok_at.is_none());
    }

    #[tokio::test]
    async fn a_block_without_descriptor_is_recorded_not_stored() {
        let db = fixtures::test_db().await;
        note_missing_declaration(&db, Origin::Device, "reminders")
            .await
            .unwrap();
        let row = sqlx::query(
            "SELECT status, problems_json FROM providers WHERE id = 'device:reminders'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "ignored");
        assert!(
            row.get::<String, _>("problems_json")
                .contains("descriptor_missing")
        );

        // A real descriptor replaces the note.
        let mut raw = phone_descriptor();
        raw["id"] = json!("reminders");
        // A connector's commands carry its own id.
        raw["serves"][0]["command"] = json!("reminders.create_event");
        store_declaration(&db, Origin::Device, &raw).await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM providers WHERE id = 'device:reminders'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(status, "ok");
    }
}
