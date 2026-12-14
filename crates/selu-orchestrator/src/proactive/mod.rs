//! The proactivity engine.
//!
//! Signals in, decisions out — on the server, with or without a phone. One
//! cheap loop (`tick`) fires due wake-ups, runs the rule tier over new
//! signals and, after a short debounce, starts one deliberation run per user.
//! The tick itself never calls a model.

pub mod cards;
pub mod context_store;
pub mod deliberate;
pub mod delivery;
pub mod planner;
// Used by the rule tier from M3.
#[allow(dead_code)]
pub mod rules_cel;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tools;
pub mod triage;

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use chrono_tz::Tz;
use sqlx::SqlitePool;
use tokio::sync::Mutex;

use crate::state::AppState;

/// The end of quiet hours in the user's local time — where their day starts —
/// until the persona carries it.
pub const QUIET_HOURS_END: u32 = 7;

/// How long new signals collect before one run looks at all of them.
pub const DEBOUNCE_SECONDS: i64 = 60;
/// A run looks at this many signals at most; the rest wait for the next.
pub const MAX_SIGNALS_PER_RUN: i64 = 40;
/// Every run is a call to the main model until the cheap tier exists, so the
/// number of runs per user and day is capped.
pub const MAX_RUNS_PER_DAY: i64 = 24;

/// Users that have a deliberation run in flight, so the tick never starts a
/// second one beside it.
#[derive(Clone, Default)]
pub struct ProactiveRuntime {
    running: Arc<Mutex<HashSet<String>>>,
}

impl ProactiveRuntime {
    async fn try_begin(&self, user_id: &str) -> bool {
        self.running.lock().await.insert(user_id.to_string())
    }

    async fn finish(&self, user_id: &str) {
        self.running.lock().await.remove(user_id);
    }
}

/// The user's time zone; UTC when none is set or it cannot be read.
pub async fn user_time_zone(db: &SqlitePool, user_id: &str) -> Tz {
    sqlx::query_scalar!("SELECT timezone FROM users WHERE id = ?", user_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .and_then(|tz| tz.parse().ok())
        .unwrap_or(chrono_tz::UTC)
}

/// One pass of the engine. Called every 30 seconds from `main.rs`.
pub async fn tick(state: &AppState) {
    let now = Utc::now();
    let users: Vec<String> = match sqlx::query_scalar!(
        r#"SELECT user_id as "user_id!" FROM sources
           UNION SELECT user_id FROM signals WHERE status IN ('new', 'escalated')
           UNION SELECT user_id FROM wakeups WHERE status = 'pending'"#
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(users) => users,
        Err(error) => {
            tracing::error!("Proactive tick could not list users: {error:#}");
            return;
        }
    };

    for user_id in &users {
        let tz = user_time_zone(&state.db, user_id).await;
        if let Err(error) = planner::refresh(&state.db, user_id, tz, now).await {
            tracing::error!(user_id, "Wake-up planning failed: {error:#}");
        }
    }
    if let Err(error) = planner::fire_due(&state.db, now).await {
        tracing::error!("Firing wake-ups failed: {error:#}");
    }
    if let Err(error) = triage::run_tier0(&state.db, now).await {
        tracing::error!("Signal triage failed: {error:#}");
    }

    let ready = match deliberate::users_ready(&state.db, now).await {
        Ok(ready) => ready,
        Err(error) => {
            tracing::error!("Could not find users with waiting signals: {error:#}");
            return;
        }
    };
    for user_id in ready {
        if !state.proactive.try_begin(&user_id).await {
            continue;
        }
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = deliberate::run_for_user(&state, &user_id).await {
                tracing::error!(user_id, "Proactive run failed: {error:#}");
            }
            state.proactive.finish(&user_id).await;
        });
    }
}
