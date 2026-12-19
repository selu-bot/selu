//! Whether a person has connected a capability that drives its own connect
//! step.
//!
//! A capability that declares `connect.tool` is set up for a person when
//! they went through that step — not when some field is filled in. The row
//! here is that fact. The skill can end it from its side (`needs_connecting`
//! in a result): then nothing of the capability is called for that person
//! until they connect again, or — when the skill named a moment — until
//! that moment has passed.
//!
//! This module is the bookkeeping. The step itself is
//! `services::connect`; what follows from a link that ended is
//! `providers::connection`.

use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

use crate::services::timestamps::to_rfc3339_utc;

pub const CONNECTED: &str = "connected";
pub const NEEDS_CONNECTING: &str = "needs_connecting";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub user_id: String,
    pub capability_id: String,
    pub state: String,
    pub account: Option<String>,
    pub reason: Option<String>,
    pub reason_text: Option<String>,
    pub until: Option<String>,
}

impl Connection {
    /// The pause the skill named is over.
    fn rested(&self, now: DateTime<Utc>) -> bool {
        self.until
            .as_deref()
            .is_some_and(|until| until <= to_rfc3339_utc(now).as_str())
    }

    /// Whether the capability may be called for this person now.
    pub fn is_usable(&self, now: DateTime<Utc>) -> bool {
        self.state == CONNECTED || self.rested(now)
    }

    /// Paused until a moment that has not come yet: connecting again would
    /// not help, waiting does.
    pub fn is_resting(&self, now: DateTime<Utc>) -> bool {
        self.state == NEEDS_CONNECTING && self.until.is_some() && !self.rested(now)
    }
}

pub async fn get(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
) -> Result<Option<Connection>> {
    Ok(sqlx::query_as!(
        Connection,
        "SELECT user_id, capability_id, state, account, reason, reason_text, until
         FROM skill_connections WHERE user_id = ? AND capability_id = ?",
        user_id,
        capability_id
    )
    .fetch_optional(db)
    .await?)
}

/// Whether the capability may be called for this person now.
pub async fn is_connected(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<bool> {
    Ok(get(db, user_id, capability_id)
        .await?
        .is_some_and(|connection| connection.is_usable(Utc::now())))
}

/// The person went through the connect step and it ended well. Only for
/// someone who exists.
pub async fn mark_connected(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    account: Option<&str>,
) -> Result<()> {
    sqlx::query!(
        "INSERT INTO skill_connections (user_id, capability_id, state, account)
         SELECT ?1, ?2, 'connected', ?3 WHERE EXISTS (SELECT 1 FROM users WHERE id = ?1)
         ON CONFLICT (user_id, capability_id) DO UPDATE SET
            state = 'connected', account = excluded.account, reason = NULL, reason_text = NULL,
            until = NULL, connected_at = datetime('now'), changed_at = datetime('now')",
        user_id,
        capability_id,
        account
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The skill said the link is gone. Returns whether that is news: `false`
/// when there is no connection to end, or it was already written down with
/// the same reason and the same moment.
pub async fn mark_needs_connecting(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    reason: &str,
    reason_text: Option<&str>,
    until: Option<DateTime<Utc>>,
) -> Result<bool> {
    let until = until.map(to_rfc3339_utc);
    Ok(sqlx::query!(
        "UPDATE skill_connections
         SET state = 'needs_connecting', reason = ?3, reason_text = ?4, until = ?5,
             changed_at = datetime('now')
         WHERE user_id = ?1 AND capability_id = ?2
           AND NOT (state = 'needs_connecting' AND reason IS ?3 AND until IS ?5)",
        user_id,
        capability_id,
        reason,
        reason_text,
        until
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// Pauses that are over: those connections count as connected again.
/// Returns whose they are.
pub async fn resume_rested(db: &SqlitePool, now: DateTime<Utc>) -> Result<Vec<(String, String)>> {
    let now = to_rfc3339_utc(now);
    let rows = sqlx::query!(
        "UPDATE skill_connections
         SET state = 'connected', reason = NULL, reason_text = NULL, until = NULL,
             changed_at = datetime('now')
         WHERE state = 'needs_connecting' AND until IS NOT NULL AND until <= ?
         RETURNING user_id, capability_id",
        now
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.user_id, row.capability_id))
        .collect())
}

/// The person disconnected, or lost the skill.
pub async fn forget(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<bool> {
    Ok(sqlx::query!(
        "DELETE FROM skill_connections WHERE user_id = ? AND capability_id = ?",
        user_id,
        capability_id
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    async fn db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash) VALUES ('anna', 'anna', 'Anna', 'x')",
        )
        .execute(&db)
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn a_connection_is_one_persons_and_ends_when_the_skill_says_so() {
        let db = db().await;
        assert!(!is_connected(&db, "anna", "fixture-cap").await.unwrap());
        // Nobody who is not there.
        mark_connected(&db, "gone", "fixture-cap", None)
            .await
            .unwrap();
        assert!(get(&db, "gone", "fixture-cap").await.unwrap().is_none());
        // Nothing to end where nothing was connected.
        assert!(
            !mark_needs_connecting(&db, "anna", "fixture-cap", "logged_out", None, None)
                .await
                .unwrap()
        );

        mark_connected(&db, "anna", "fixture-cap", Some("Anna's account"))
            .await
            .unwrap();
        assert!(is_connected(&db, "anna", "fixture-cap").await.unwrap());
        assert!(!is_connected(&db, "anna", "other-cap").await.unwrap());

        // The first time is news, the same again is not.
        assert!(
            mark_needs_connecting(
                &db,
                "anna",
                "fixture-cap",
                "logged_out",
                Some("Signed out."),
                None
            )
            .await
            .unwrap()
        );
        assert!(
            !mark_needs_connecting(
                &db,
                "anna",
                "fixture-cap",
                "logged_out",
                Some("Signed out."),
                None
            )
            .await
            .unwrap()
        );
        assert!(!is_connected(&db, "anna", "fixture-cap").await.unwrap());
        let connection = get(&db, "anna", "fixture-cap").await.unwrap().unwrap();
        assert_eq!(connection.account.as_deref(), Some("Anna's account"));
        assert!(!connection.is_resting(Utc::now()));

        // Connecting again clears why it ended.
        mark_connected(&db, "anna", "fixture-cap", None)
            .await
            .unwrap();
        let connection = get(&db, "anna", "fixture-cap").await.unwrap().unwrap();
        assert_eq!((connection.reason, connection.until), (None, None));
    }

    #[tokio::test]
    async fn a_pause_with_an_end_is_over_by_itself() {
        let db = db().await;
        let now = Utc::now();
        mark_connected(&db, "anna", "fixture-cap", None)
            .await
            .unwrap();
        mark_needs_connecting(
            &db,
            "anna",
            "fixture-cap",
            "temporarily_banned",
            None,
            Some(now + Duration::hours(2)),
        )
        .await
        .unwrap();
        let connection = get(&db, "anna", "fixture-cap").await.unwrap().unwrap();
        assert!(connection.is_resting(now) && !connection.is_usable(now));
        assert!(resume_rested(&db, now).await.unwrap().is_empty());

        let later = now + Duration::hours(3);
        assert!(connection.is_usable(later) && !connection.is_resting(later));
        assert_eq!(
            resume_rested(&db, later).await.unwrap(),
            [("anna".to_string(), "fixture-cap".to_string())]
        );
        assert!(is_connected(&db, "anna", "fixture-cap").await.unwrap());
    }
}
