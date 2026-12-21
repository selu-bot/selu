//! The proactivity engine.
//!
//! Signals in, decisions out — on the server, with or without a phone. One
//! cheap loop (`tick`) fires due wake-ups, runs the rule tier over new
//! signals, hands what the rules have no opinion on to the cheap model in
//! batches and, after a short debounce, starts one deliberation run per user
//! over what was passed on. The tick itself never calls a model: the cheap
//! tier and the runs are started from it and work in the background.

pub mod attention;
pub mod cards;
pub mod concept_tools;
pub mod context_store;
#[cfg(test)]
mod criterion_b;
pub mod decisions;
pub mod deliberate;
pub mod delivery;
pub mod digest;
#[cfg(test)]
mod direct_requests;
pub mod health;
pub mod learning;
pub mod lock_screen_tools;
pub mod loop_tools;
pub mod matching;
pub mod open_loops;
pub mod planner;
pub mod recall;
pub mod recipients;
pub mod record;
pub mod replay;
pub mod rule_tools;
pub mod rules;
pub mod rules_cel;
pub mod settling;
#[cfg(test)]
mod stated_tests;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tools;
pub mod triage;
pub mod wakeups;
pub mod watch_tools;
pub mod watching;
pub mod worth;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use sqlx::SqlitePool;
use tokio::sync::Mutex;

use crate::state::AppState;

/// How long new signals collect before one run looks at all of them.
pub const DEBOUNCE_SECONDS: i64 = 60;
/// A run looks at this many signals at most; the rest wait for the next.
pub const MAX_SIGNALS_PER_RUN: i64 = 40;
/// How many things a rule asks to be told about get their look in one pass.
const MAX_STATED_RUNS_PER_PASS: usize = 10;

/// Users that have a deliberation run in flight, so the tick never starts a
/// second one beside it.
#[derive(Clone, Default)]
pub struct ProactiveRuntime {
    running: Arc<Mutex<HashSet<String>>>,
    /// Users whose signals the cheap model is judging right now.
    triaging: Arc<Mutex<HashSet<String>>>,
    /// Users for whom the cheap model could not be reached: when to try
    /// again, and how long the pause was.
    triage_pause: Arc<Mutex<HashMap<String, (DateTime<Utc>, i64)>>>,
    /// Set only by the replay harness: the moment a recorded day is played
    /// back at, instead of the wall clock.
    fixed_now: Arc<std::sync::RwLock<Option<DateTime<Utc>>>>,
    /// The streams core holds open on skills that speak up by themselves.
    pub listeners: crate::providers::listen::Listeners,
}

/// The first pause after the cheap model could not be reached; every further
/// failure doubles it up to [`TRIAGE_PAUSE_MAX_SECONDS`].
const TRIAGE_PAUSE_SECONDS: i64 = 60;
const TRIAGE_PAUSE_MAX_SECONDS: i64 = 15 * 60;

impl ProactiveRuntime {
    /// The moment proactive decisions are taken at: now — or, in a replay,
    /// the moment of the recorded day.
    pub fn now(&self) -> DateTime<Utc> {
        self.fixed_now
            .read()
            .ok()
            .and_then(|fixed| *fixed)
            .unwrap_or_else(Utc::now)
    }

    /// Play back at a fixed moment. Only the replay harness calls this, on
    /// its own scratch state — and tests, to stand at a moment of their own.
    pub fn fix_now(&self, at: DateTime<Utc>) {
        if let Ok(mut fixed) = self.fixed_now.write() {
            *fixed = Some(at);
        }
    }

    async fn try_begin_triage(&self, user_id: &str, now: DateTime<Utc>) -> bool {
        if self
            .triage_pause
            .lock()
            .await
            .get(user_id)
            .is_some_and(|(until, _)| *until > now)
        {
            return false;
        }
        self.triaging.lock().await.insert(user_id.to_string())
    }

    /// The cheap tier finished for a user. A failure pauses it for a while,
    /// so an AI service that is down is not asked every 30 seconds; the
    /// signals keep waiting and nothing is dropped.
    async fn finish_triage(&self, user_id: &str, reached: bool, now: DateTime<Utc>) {
        self.triaging.lock().await.remove(user_id);
        let mut pauses = self.triage_pause.lock().await;
        if reached {
            pauses.remove(user_id);
        } else {
            let seconds = pauses
                .get(user_id)
                .map(|(_, last)| (last * 2).min(TRIAGE_PAUSE_MAX_SECONDS))
                .unwrap_or(TRIAGE_PAUSE_SECONDS);
            pauses.insert(
                user_id.to_string(),
                (now + chrono::Duration::seconds(seconds), seconds),
            );
        }
    }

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
    // Said first, so that a pass that hangs further down is noticed.
    health::beat(&state.db, now).await;
    let users: Vec<String> = match sqlx::query_scalar!(
        r#"SELECT user_id as "user_id!" FROM sources
           UNION SELECT user_id FROM signals WHERE status IN ('new', 'escalated')
           UNION SELECT user_id FROM wakeups WHERE status = 'pending'
           UNION SELECT user_id FROM open_loops WHERE status = 'open'"#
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

    // What installed skills declared becomes something each user's Selu can
    // watch; nobody has to switch anything on.
    if let Err(error) = crate::providers::watch::reconcile(state).await {
        tracing::error!("Could not bring watched things in line with the skills: {error:#}");
    }

    for user_id in &users {
        let tz = user_time_zone(&state.db, user_id).await;
        // Core decides how often each thing is looked at.
        if let Err(error) = watching::refresh(&state.db, user_id, tz, now).await {
            tracing::error!(user_id, "Could not set how often to look: {error:#}");
        }
        if let Err(error) = planner::refresh(&state.db, user_id, tz, now).await {
            tracing::error!(user_id, "Wake-up planning failed: {error:#}");
        }
        if let Err(error) = digest::plan(&state.db, user_id, tz, now).await {
            tracing::error!(user_id, "Briefing planning failed: {error:#}");
        }
        if let Err(error) = wakeups::plan_look_around(&state.db, user_id, tz, now).await {
            tracing::error!(user_id, "Planning a look around failed: {error:#}");
        }
        // A phone that has been quiet is asked what it sees before the day
        // starts. Only a hint: the day starts with what is known either way.
        if let Err(error) =
            crate::notifications::sync_hint::before_day_start(state, user_id, tz, now).await
        {
            tracing::error!(user_id, "Could not ask the phone to sync: {error:#}");
        }
    }
    // Listen where a skill can speak up by itself and something asks for it;
    // stop listening where nothing does.
    if let Err(error) = crate::providers::listen::supervise(state).await {
        tracing::error!("Could not bring the listeners in line with what is wanted: {error:#}");
    }
    // Cards that were put away come back at the time the user chose.
    if let Err(error) = crate::services::cards::wake_snoozed(state, now).await {
        tracing::error!("Bringing back snoozed cards failed: {error:#}");
    }
    // What a rule asked for and quiet hours kept back is told when they
    // are over, if no summary carried it.
    if let Err(error) = crate::services::cards::announce_held_under_rules(state, now).await {
        tracing::error!("Telling what was kept overnight failed: {error:#}");
    }
    // A card whose time has passed leaves "For you" by itself.
    if let Err(error) = crate::services::cards::expire_due(state, now).await {
        tracing::error!("Closing cards whose time has passed failed: {error:#}");
    }
    // Where a card came from may say that the person has dealt with it
    // themselves: asked now and then with the skill's own read-only tool,
    // never with a model, and not waited for here.
    settling::check_in_background(state, now);
    // What the user asked to be reminded of is told by core, on time.
    if let Err(error) = wakeups::deliver_due_reminders(state, now).await {
        tracing::error!("Delivering reminders failed: {error:#}");
    }
    // Look at what is due. A poll calls a skill's tool, never a model.
    if let Err(error) = crate::providers::watch::poll_due(state, now).await {
        tracing::error!("Could not start the polls that are due: {error:#}");
    }
    if let Err(error) = planner::fire_due(&state.db, now).await {
        tracing::error!("Firing wake-ups failed: {error:#}");
    }
    match triage::run_tier0(&state.db, now).await {
        // What came in and what became of it: today's entry is kept current.
        Ok(judged) if judged > 0 => {
            if let Err(error) = crate::activity::note_looked_for_all(state, now).await {
                tracing::error!("Could not note what was looked through: {error:#}");
            }
        }
        Ok(_) => {}
        Err(error) => tracing::error!("Signal triage failed: {error:#}"),
    }

    // The cheap tier: one background pass per user whose signals have waited
    // out the debounce (or include something urgent).
    match triage::users_ready_for_tier1(&state.db, now).await {
        Ok(users) => {
            for user_id in users {
                if !state.proactive.try_begin_triage(&user_id, now).await {
                    continue;
                }
                let state = state.clone();
                tokio::spawn(async move {
                    let result = triage::run_tier1_for_user(&state, &user_id, Utc::now()).await;
                    match &result {
                        Ok(report) => tracing::info!(
                            user_id,
                            dropped = report.dropped,
                            held = report.held,
                            escalated = report.escalated,
                            unanswered = report.unanswered,
                            "Cheap tier judged waiting signals"
                        ),
                        Err(error) => {
                            tracing::warn!(
                                user_id,
                                "Cheap tier could not run; signals wait: {error:#}"
                            )
                        }
                    }
                    if result.is_ok() {
                        let tz = user_time_zone(&state.db, &user_id).await;
                        if let Err(error) =
                            crate::activity::note_looked(&state, &user_id, tz, Utc::now()).await
                        {
                            tracing::error!(
                                user_id,
                                "Could not note what was looked through: {error:#}"
                            );
                        }
                    }
                    state
                        .proactive
                        .finish_triage(&user_id, result.is_ok(), Utc::now())
                        .await;
                });
            }
        }
        Err(error) => {
            tracing::error!("Could not find signals waiting for the cheap tier: {error:#}")
        }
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
            // Each thing a rule of the user asks to be told about gets a
            // look of its own, one after the other, without waiting for
            // the next pass.
            for _ in 0..MAX_STATED_RUNS_PER_PASS {
                if let Err(error) = deliberate::run_for_user(&state, &user_id).await {
                    tracing::error!(user_id, "Proactive run failed: {error:#}");
                    break;
                }
                if !deliberate::stated_waiting(&state.db, &user_id)
                    .await
                    .unwrap_or(false)
                {
                    break;
                }
            }
            state.proactive.finish(&user_id).await;
        });
    }
}
