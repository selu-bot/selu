//! The provider registry: what each provider declared, and the sources a
//! user's Selu watches.

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::providers::contract::{self, Declaration, Origin, Problem, Status, Validated, codes};
use crate::services::digest::sha256_hex;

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
    let validated = contract::validate(origin, raw);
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
    let hash = sha256_hex(serde_json::to_string(raw)?.as_bytes());

    let unchanged = sqlx::query("SELECT declaration_hash FROM providers WHERE id = ?")
        .bind(&provider_id)
        .fetch_optional(db)
        .await?
        .map(|row| row.try_get::<String, _>("declaration_hash"))
        .transpose()?
        .is_some_and(|stored| stored == hash);
    if !unchanged {
        let declaration_json = match &validated.declaration {
            Some(declaration) => serde_json::to_string(declaration)?,
            None => "{}".to_string(),
        };
        sqlx::query(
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
        )
        .bind(&provider_id)
        .bind(origin.as_str())
        .bind(validated.contract)
        .bind(declaration_json)
        .bind(hash)
        .bind(validated.status.as_str())
        .bind(serde_json::to_string(&validated.problems)?)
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
    sqlx::query(
        "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash, status, problems_json)
         VALUES (?, ?, 0, '{}', '', 'ignored', ?)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(provider_id(origin, key))
    .bind(origin.as_str())
    .bind(problems)
    .execute(db)
    .await?;
    Ok(())
}

fn stored_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<StoredProvider> {
    let status = match row.try_get::<String, _>("status")?.as_str() {
        "ok" => Status::Ok,
        "partial" => Status::Partial,
        _ => Status::Ignored,
    };
    let declaration = if status == Status::Ignored {
        None
    } else {
        serde_json::from_str(&row.try_get::<String, _>("declaration_json")?).ok()
    };
    Ok(StoredProvider {
        id: row.try_get("id")?,
        declaration,
    })
}

/// Every stored provider of one origin.
pub async fn list(db: &SqlitePool, origin: Origin) -> Result<Vec<StoredProvider>> {
    let rows = sqlx::query(
        "SELECT id, status, declaration_json FROM providers WHERE origin = ? ORDER BY id",
    )
    .bind(origin.as_str())
    .fetch_all(db)
    .await?;
    rows.iter().map(stored_from_row).collect()
}

/// One thing one user's Selu watches.
#[allow(dead_code)] // every field is read once the inbound door exists (M1-S6)
#[derive(Debug, Clone)]
pub struct Source {
    pub id: String,
    pub user_id: String,
    pub provider_id: String,
    pub decl_id: String,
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

const SOURCE_COLUMNS: &str = "id, user_id, provider_id, decl_id, mode, name, sensitivity, enabled, stopped_by_user, last_ok_at, created_at";

pub(crate) fn source_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Source> {
    Ok(Source {
        id: row.try_get("id")?,
        user_id: row.try_get("user_id")?,
        provider_id: row.try_get("provider_id")?,
        decl_id: row.try_get("decl_id")?,
        mode: row.try_get("mode")?,
        name: row.try_get("name")?,
        sensitivity: row.try_get("sensitivity")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        stopped_by_user: row.try_get::<i64, _>("stopped_by_user")? != 0,
        last_ok_at: row.try_get("last_ok_at")?,
        created_at: row.try_get("created_at")?,
    })
}

#[allow(dead_code)] // used by the inbound door (M1-S6)
pub async fn get_source(db: &SqlitePool, source_id: &str) -> Result<Option<Source>> {
    let sql = format!("SELECT {SOURCE_COLUMNS} FROM sources WHERE id = ?");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(source_id)
        .fetch_optional(db)
        .await?;
    row.as_ref().map(source_from_row).transpose()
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
    sqlx::query(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, enabled, created_by)
         VALUES (?, ?, ?, ?, ?, ?, 1, 'selu')
         ON CONFLICT(user_id, provider_id, decl_id) WHERE mode <> 'inbound' DO UPDATE SET name = excluded.name",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(provider_id)
    .bind(decl_id)
    .bind(mode)
    .bind(name)
    .execute(db)
    .await
    .context("ensure source")?;
    let sql = format!(
        "SELECT {SOURCE_COLUMNS} FROM sources WHERE user_id = ? AND provider_id = ? AND decl_id = ? AND mode <> 'inbound'"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(user_id)
        .bind(provider_id)
        .bind(decl_id)
        .fetch_one(db)
        .await?;
    source_from_row(&row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::providers::contract::tests::phone_descriptor;
    use serde_json::json;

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
        store_declaration(&db, Origin::Device, &raw).await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM providers WHERE id = 'device:reminders'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(status, "ok");
    }
}
