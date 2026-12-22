/// Model resolution. There is one assistant and it has one main model: the
/// global default from `default_model_config`.
///
/// Models come in two roles: the main model answers the user and runs
/// proactive turns; the utility model does the small helper jobs (titles,
/// fact extraction, reflection, parsing). The utility model is optional —
/// while none is chosen, helper jobs use the main model.
use anyhow::{Context, Result};
use sqlx::SqlitePool;

/// What a model call is for, which decides the model that makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelRole {
    /// Chat turns and proactive runs.
    Main,
    /// Small helper calls; may be a cheaper or a local model.
    Utility,
}

impl ModelRole {
    /// The value stored in `llm_usage.role`.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelRole::Main => "main",
            ModelRole::Utility => "utility",
        }
    }
}

/// Resolved model configuration for a turn.
pub struct ResolvedModel {
    pub provider_id: String,
    pub model_id: String,
    pub temperature: f32,
}

/// Resolved optional image model configuration for a turn.
///
/// Image features are optional in Selu. `None` means no image model is
/// configured and image generation/editing should be disabled gracefully.
#[allow(dead_code)]
pub struct ResolvedImageModel {
    pub provider_id: String,
    pub model_id: String,
}

/// Resolve the main model: the global default from `default_model_config`.
pub async fn resolve_model(db: &SqlitePool) -> Result<ResolvedModel> {
    get_global_default(db).await?.ok_or_else(|| {
        anyhow::anyhow!("No default model is set. Please choose a default model in Settings.")
    })
}

/// Resolve the model for a call in the given role.
///
/// `Main` is [`resolve_model`]. `Utility` is the utility model when one is
/// configured; otherwise it falls back to the main model.
pub async fn resolve_model_for_role(db: &SqlitePool, role: ModelRole) -> Result<ResolvedModel> {
    if role == ModelRole::Utility {
        if let Some(utility) = get_utility_default(db).await? {
            return Ok(utility);
        }
    }
    resolve_model(db).await
}

/// The configured utility model, or `None` while helper calls use the main
/// model.
pub async fn get_utility_default(db: &SqlitePool) -> Result<Option<ResolvedModel>> {
    let row = sqlx::query!(
        "SELECT provider_id, model_id, temperature FROM default_model_config WHERE id = 'utility'"
    )
    .fetch_optional(db)
    .await
    .context("Failed to query the utility model")?;

    Ok(row
        .filter(|row| !row.provider_id.is_empty() && !row.model_id.is_empty())
        .map(|row| ResolvedModel {
            provider_id: row.provider_id,
            model_id: row.model_id,
            temperature: row.temperature as f32,
        }))
}

/// Choose the utility model. Empty values clear it, which sends helper calls
/// back to the main model.
pub async fn set_utility_default(db: &SqlitePool, provider_id: &str, model_id: &str) -> Result<()> {
    sqlx::query!(
        "INSERT INTO default_model_config (id, provider_id, model_id, updated_at)
         VALUES ('utility', ?, ?, datetime('now'))
         ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id,
             model_id = excluded.model_id, updated_at = excluded.updated_at",
        provider_id,
        model_id
    )
    .execute(db)
    .await
    .context("Failed to set the utility model")?;

    Ok(())
}

/// Get the current global default model config.
pub async fn get_global_default(db: &SqlitePool) -> Result<Option<ResolvedModel>> {
    let row = sqlx::query_as::<_, (String, String, f64)>(
        "SELECT provider_id, model_id, temperature FROM default_model_config WHERE id = 'global'",
    )
    .fetch_optional(db)
    .await
    .context("Failed to query global default model")?;

    Ok(row
        .filter(|(p, m, _)| !p.is_empty() && !m.is_empty())
        .map(|(provider, model, temp)| ResolvedModel {
            provider_id: provider,
            model_id: model,
            temperature: temp as f32,
        }))
}

/// Set the global default model config.
pub async fn set_global_default(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
    temperature: f32,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO default_model_config (id, provider_id, model_id, temperature, updated_at) \
         VALUES ('global', ?, ?, ?, datetime('now')) \
         ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id, \
         model_id = excluded.model_id, temperature = excluded.temperature, \
         updated_at = excluded.updated_at",
    )
    .bind(provider_id)
    .bind(model_id)
    .bind(temperature as f64)
    .execute(db)
    .await
    .context("Failed to set global default model")?;

    Ok(())
}

/// Resolve the optional image model: the global default from
/// `default_image_model_config`, or `None` (image features disabled).
pub async fn resolve_image_model(db: &SqlitePool) -> Result<Option<ResolvedImageModel>> {
    get_global_image_default(db).await
}

/// Get the current global default image model config.
pub async fn get_global_image_default(db: &SqlitePool) -> Result<Option<ResolvedImageModel>> {
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT provider_id, model_id FROM default_image_model_config WHERE id = 'global'",
    )
    .fetch_optional(db)
    .await
    .context("Failed to query global default image model")?;

    Ok(row
        .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
        .map(|(provider_id, model_id)| ResolvedImageModel {
            provider_id,
            model_id,
        }))
}

/// Set the global default image model config.
#[allow(dead_code)]
pub async fn set_global_image_default(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO default_image_model_config (id, provider_id, model_id, updated_at) \
         VALUES ('global', ?, ?, datetime('now')) \
         ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id, \
         model_id = excluded.model_id, updated_at = excluded.updated_at",
    )
    .bind(provider_id)
    .bind(model_id)
    .execute(db)
    .await
    .context("Failed to set global default image model")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn setup_test_db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("connect sqlite memory db");

        sqlx::query(
            "CREATE TABLE default_image_model_config (
                id TEXT PRIMARY KEY,
                provider_id TEXT NOT NULL DEFAULT '',
                model_id TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
        )
        .execute(&db)
        .await
        .expect("create default_image_model_config");

        sqlx::query("INSERT INTO default_image_model_config (id) VALUES ('global')")
            .execute(&db)
            .await
            .expect("seed default_image_model_config");

        sqlx::query(
            "CREATE TABLE default_model_config (
                id TEXT PRIMARY KEY DEFAULT 'global',
                provider_id TEXT NOT NULL DEFAULT '',
                model_id TEXT NOT NULL DEFAULT '',
                temperature REAL NOT NULL DEFAULT 0.7,
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
        )
        .execute(&db)
        .await
        .expect("create default_model_config");

        sqlx::query("INSERT INTO default_model_config (id) VALUES ('global'), ('utility')")
            .execute(&db)
            .await
            .expect("seed default_model_config");

        db
    }

    #[tokio::test]
    async fn resolve_image_model_uses_the_global_default() {
        let db = setup_test_db().await;
        set_global_image_default(&db, "openai", "gpt-image-1")
            .await
            .expect("set global image default");

        let resolved = resolve_image_model(&db)
            .await
            .expect("resolve image model")
            .expect("some image model");

        assert_eq!(resolved.provider_id, "openai");
        assert_eq!(resolved.model_id, "gpt-image-1");
    }

    #[tokio::test]
    async fn resolve_image_model_returns_none_when_unconfigured() {
        let db = setup_test_db().await;
        let resolved = resolve_image_model(&db).await.expect("resolve image model");

        assert!(resolved.is_none());
    }

    #[tokio::test]
    async fn the_main_model_is_required() {
        let db = setup_test_db().await;
        assert!(resolve_model(&db).await.is_err(), "nothing chosen yet");
    }

    #[tokio::test]
    async fn utility_role_falls_back_to_the_main_model() {
        let db = setup_test_db().await;
        set_global_default(&db, "anthropic", "claude-main", 0.7)
            .await
            .expect("set main model");

        assert!(get_utility_default(&db).await.unwrap().is_none());
        let utility = resolve_model_for_role(&db, ModelRole::Utility)
            .await
            .expect("resolve utility");
        assert_eq!(utility.provider_id, "anthropic");
        assert_eq!(utility.model_id, "claude-main");
    }

    #[tokio::test]
    async fn utility_role_uses_the_utility_model_once_set_and_main_does_not() {
        let db = setup_test_db().await;
        set_global_default(&db, "anthropic", "claude-main", 0.7)
            .await
            .unwrap();
        set_utility_default(&db, "local", "small-local")
            .await
            .unwrap();

        let utility = resolve_model_for_role(&db, ModelRole::Utility)
            .await
            .unwrap();
        assert_eq!(utility.provider_id, "local");
        assert_eq!(utility.model_id, "small-local");

        let main = resolve_model_for_role(&db, ModelRole::Main).await.unwrap();
        assert_eq!(main.model_id, "claude-main");
        assert_eq!(
            get_global_default(&db).await.unwrap().unwrap().model_id,
            "claude-main",
            "the main default is untouched by the utility row"
        );

        // Clearing it sends helper calls back to the main model.
        set_utility_default(&db, "", "").await.unwrap();
        let utility = resolve_model_for_role(&db, ModelRole::Utility)
            .await
            .unwrap();
        assert_eq!(utility.model_id, "claude-main");
    }
}

/// The admin's choice of whether pictures from skills reach the main model
/// (see `llm::tool_pictures`). `Auto` while nothing else is chosen.
pub async fn get_tool_pictures(db: &SqlitePool) -> crate::llm::tool_pictures::Showing {
    use crate::llm::tool_pictures::Showing;
    sqlx::query_scalar::<_, String>(
        "SELECT tool_pictures FROM default_model_config WHERE id = 'global'",
    )
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
    .and_then(|value| Showing::parse(&value))
    .unwrap_or(Showing::Auto)
}

/// Choose whether pictures from skills reach the main model.
pub async fn set_tool_pictures(
    db: &SqlitePool,
    showing: crate::llm::tool_pictures::Showing,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO default_model_config (id, tool_pictures, updated_at) \
         VALUES ('global', ?, datetime('now')) \
         ON CONFLICT(id) DO UPDATE SET tool_pictures = excluded.tool_pictures, \
         updated_at = excluded.updated_at",
    )
    .bind(showing.as_str())
    .execute(db)
    .await
    .context("Failed to set whether pictures from skills are shown")?;
    Ok(())
}

/// Whether the model that answers this turn is given the pictures skills
/// send: the main model, or the one named in its place.
pub async fn shows_tool_pictures(db: &SqlitePool, instead: Option<&(String, String)>) -> bool {
    let showing = get_tool_pictures(db).await;
    match instead {
        Some((provider_id, model_id)) => showing.shows_to(provider_id, model_id),
        None => match get_global_default(db).await {
            Ok(Some(model)) => showing.shows_to(&model.provider_id, &model.model_id),
            _ => false,
        },
    }
}
