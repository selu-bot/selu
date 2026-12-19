//! The usage summary an administrator sees: how many model calls were made
//! and how many tokens they used, today and over the last week and month.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use sqlx::SqlitePool;

/// Calls and tokens added up over some set of model calls.
///
/// `input_tokens` is the whole prompt; `cache_read_tokens` and
/// `cache_write_tokens` are the parts of it the provider read from or wrote
/// to its prompt cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UsageCounts {
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

impl UsageCounts {
    fn add(&mut self, other: &UsageCounts) {
        self.calls += other.calls;
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoleUsage {
    /// `main` or `utility`.
    pub role: String,
    #[serde(flatten)]
    pub counts: UsageCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelUsage {
    pub provider_id: String,
    pub model_id: String,
    #[serde(flatten)]
    pub counts: UsageCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsagePeriod {
    /// Start of the period, UTC, RFC 3339.
    pub since: String,
    pub totals: UsageCounts,
    /// Always both roles, `main` first.
    pub by_role: Vec<RoleUsage>,
    /// Models that were called in the period, busiest first.
    pub by_model: Vec<ModelUsage>,
    /// Voice conversations held through a voice service in the period.
    pub voice: crate::voice::usage::VoicePeriod,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageSummary {
    pub generated_at: String,
    /// Since midnight in the viewer's time zone.
    pub today: UsagePeriod,
    pub last_7_days: UsagePeriod,
    pub last_30_days: UsagePeriod,
}

/// Summarise usage for everyone on this Selu, as of `now`. "Today" starts at
/// midnight in `time_zone`.
pub async fn summary(db: &SqlitePool, time_zone: Tz, now: DateTime<Utc>) -> Result<UsageSummary> {
    let local_midnight = now
        .with_timezone(&time_zone)
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|midnight| time_zone.from_local_datetime(&midnight).earliest())
        .map(|midnight| midnight.with_timezone(&Utc))
        .unwrap_or(now - Duration::hours(24));

    Ok(UsageSummary {
        generated_at: crate::services::timestamps::to_rfc3339_utc(now),
        today: period(db, local_midnight).await?,
        last_7_days: period(db, now - Duration::days(7)).await?,
        last_30_days: period(db, now - Duration::days(30)).await?,
    })
}

async fn period(db: &SqlitePool, since: DateTime<Utc>) -> Result<UsagePeriod> {
    // `created_at` is written by SQLite's datetime('now'): UTC, to the second.
    let since_sql = since.format("%Y-%m-%d %H:%M:%S").to_string();
    let rows = sqlx::query!(
        r#"SELECT role, provider_id, model_id,
                  COUNT(*) AS "calls!: i64",
                  COALESCE(SUM(input_tokens), 0) AS "input_tokens!: i64",
                  COALESCE(SUM(output_tokens), 0) AS "output_tokens!: i64",
                  COALESCE(SUM(cached_input_tokens), 0) AS "cache_read_tokens!: i64",
                  COALESCE(SUM(cache_write_tokens), 0) AS "cache_write_tokens!: i64"
           FROM llm_usage
           WHERE created_at >= ?
           GROUP BY role, provider_id, model_id"#,
        since_sql
    )
    .fetch_all(db)
    .await
    .context("Failed to read model usage")?;

    let mut totals = UsageCounts::default();
    let mut roles: BTreeMap<&str, UsageCounts> = BTreeMap::from([
        ("main", UsageCounts::default()),
        ("utility", UsageCounts::default()),
    ]);
    let mut models: BTreeMap<(String, String), UsageCounts> = BTreeMap::new();
    for row in &rows {
        let counts = UsageCounts {
            calls: row.calls,
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            cache_read_tokens: row.cache_read_tokens,
            cache_write_tokens: row.cache_write_tokens,
        };
        totals.add(&counts);
        if let Some(role) = roles.get_mut(row.role.as_str()) {
            role.add(&counts);
        }
        models
            .entry((row.provider_id.clone(), row.model_id.clone()))
            .or_default()
            .add(&counts);
    }

    let mut by_model: Vec<ModelUsage> = models
        .into_iter()
        .map(|((provider_id, model_id), counts)| ModelUsage {
            provider_id,
            model_id,
            counts,
        })
        .collect();
    by_model.sort_by(|a, b| b.counts.calls.cmp(&a.counts.calls));

    Ok(UsagePeriod {
        since: crate::services::timestamps::to_rfc3339_utc(since),
        totals,
        by_role: roles
            .into_iter()
            .map(|(role, counts)| RoleUsage {
                role: role.to_string(),
                counts,
            })
            .collect(),
        by_model,
        voice: crate::voice::usage::period(db, since).await?,
    })
}
