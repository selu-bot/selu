//! Retention: what core keeps only for a while.
//!
//! Signals are working material — what became of them is on the card and in
//! the activity log — so they go after 30 days. Items a source reported as
//! gone are removed for good a day later.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use sqlx::SqlitePool;

use crate::services::timestamps::to_rfc3339_utc;

pub const SIGNAL_DAYS: i64 = 30;
const REMOVED_ITEM_HOURS: i64 = 24;
const FINISHED_POLL_HOURS: i64 = 24;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Purged {
    pub signals: u64,
    pub context_items: u64,
}

/// One pass. A signal nobody has judged yet is never removed here: it is
/// held or judged first, whatever its age.
pub async fn purge(db: &SqlitePool, now: DateTime<Utc>) -> Result<Purged> {
    let signals_before = to_rfc3339_utc(now - Duration::days(SIGNAL_DAYS));
    let signals = sqlx::query!(
        "DELETE FROM signals
         WHERE received_at < ? AND status IN ('dropped', 'held', 'handled')",
        signals_before
    )
    .execute(db)
    .await?
    .rows_affected();
    let items_before = to_rfc3339_utc(now - Duration::hours(REMOVED_ITEM_HOURS));
    let context_items = sqlx::query!(
        "DELETE FROM context_items WHERE deleted = 1 AND observed_at < ?",
        items_before
    )
    .execute(db)
    .await?
    .rows_affected();
    // A poll is one background job; its record is of no use a day later.
    let polls_before = to_rfc3339_utc(now - Duration::hours(FINISHED_POLL_HOURS));
    sqlx::query!(
        "DELETE FROM jobs
         WHERE kind = ? AND updated_at < ?
           AND status IN ('succeeded', 'failed', 'interrupted', 'cancelled')",
        crate::providers::watch::JOB_KIND,
        polls_before
    )
    .execute(db)
    .await?;
    Ok(Purged {
        signals,
        context_items,
    })
}
