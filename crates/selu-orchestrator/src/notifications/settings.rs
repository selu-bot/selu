//! The one switch for notifications on phones: on for a new Selu, and the
//! administrator's to turn off.

use anyhow::Result;
use sqlx::SqlitePool;

const META_KEY: &str = "push_enabled";

/// Whether this Selu may notify phones. On unless it was switched off.
pub async fn push_enabled(db: &SqlitePool) -> bool {
    sqlx::query_scalar!("SELECT value FROM instance_meta WHERE key = ?", META_KEY)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .is_none_or(|value| value != "0")
}

pub async fn set_push_enabled(db: &SqlitePool, enabled: bool) -> Result<()> {
    let value = if enabled { "1" } else { "0" };
    sqlx::query!(
        "INSERT INTO instance_meta (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        META_KEY,
        value
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notifications_are_on_until_switched_off() {
        let app = crate::proactive::test_support::test_app().await;
        let db = &app.state.db;
        assert!(push_enabled(db).await);
        set_push_enabled(db, false).await.unwrap();
        assert!(!push_enabled(db).await);
        set_push_enabled(db, true).await.unwrap();
        assert!(push_enabled(db).await);
    }
}
