//! Polled watchers and context feeds of skills.
//!
//! For everything a set-up skill declared, each user has a source. When a
//! source is due, core calls the declared read-only tool once — in the
//! skill's container, with the user's own credentials and egress rules, and
//! with no model involved — and hands the items to the one ingest path. Each
//! poll is a `jobs` row, so a restart leaves nothing half-done unseen.
//!
//! How often a source is due is not decided here: `proactive::watching` sets
//! the pace, and inside it the interval halves when a poll finds something
//! and doubles when it finds nothing.

use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Timelike, Utc};
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;

use crate::capabilities::manifest::CapabilityManifest;
use crate::permissions::resolve_credentials;
use crate::permissions::tool_policy::{self, ToolPolicy};
use crate::proactive::watching::{self, Pace};
use crate::providers::contract::{Declaration, Origin};
use crate::providers::declared::{self, Watcher};
use crate::providers::envelope::CompiledKind;
use crate::providers::ingest::{self, ContextBatch, MAX_ITEMS_PER_BATCH};
use crate::providers::paths::Path;
use crate::providers::registry::{self, Source};
use crate::providers::skills;
use crate::services::jobs::{JobActor, JobService, JobStatus, JobUpdate, NewJob};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The kind of `jobs` row a poll is.
pub const JOB_KIND: &str = "watch_poll";
/// Signals of one source that reach the cheap model per hour. What comes on
/// top is kept for the briefing and the source is shown as very busy. This
/// guards against a provider that floods; it is not a limit on the Selu.
pub const HOURLY_CEILING: i64 = 60;
/// This many failed polls in a row and the source rests for a while.
pub const STRIKES: i64 = 3;
/// How long a source that kept failing rests before one more try.
const PAUSE_HOURS: i64 = 6;
/// A container is kept running between polls that are at most this far apart.
const KEEP_WARM_SECONDS: i64 = 300;
const POLL_TIMEOUT_SECONDS: u64 = 120;

/// Why a poll did not work. Stable codes; never a raw error.
pub mod errors {
    pub const NOT_INSTALLED: &str = "not_installed";
    pub const NO_LONGER_DECLARED: &str = "no_longer_declared";
    pub const NOT_SET_UP: &str = "not_set_up";
    pub const BLOCKED: &str = "blocked";
    pub const TOOL_FAILED: &str = "tool_failed";
    pub const BAD_RESULT: &str = "bad_result";
}

/// Create the sources of every set-up skill for every user, and remove
/// those whose declaration is gone. A new source starts watched: there is
/// nothing for the user to switch on.
pub async fn reconcile(state: &AppState) -> Result<()> {
    let db = &state.db;
    let loaded = state.skills.load_full();
    // Core's own watches are declared like everybody else's.
    crate::providers::core::ensure(db).await?;
    crate::providers::core::watches::forget_old_suggestions(db, Utc::now()).await?;
    skills::sync(db, &loaded).await?;
    let providers = registry::list(db, Origin::Skill).await?;
    if providers.is_empty() {
        return Ok(());
    }
    let users = sqlx::query!(r#"SELECT id as "id!", language FROM users"#)
        .fetch_all(db)
        .await?;
    for provider in &providers {
        let Some(declaration) = &provider.declaration else {
            continue;
        };
        let Some((_, manifest)) = skills::find(&loaded, &provider.id) else {
            continue;
        };
        let mut declared_ids: Vec<&str> = Vec::new();
        for user in &users {
            // Set up means: what the skill needs from this user is there.
            if resolve_credentials(&state.credentials, manifest, &user.id)
                .await
                .is_err()
            {
                continue;
            }
            for watcher in &declaration.watchers {
                registry::ensure_declared_source(
                    db,
                    &user.id,
                    &provider.id,
                    &watcher.id,
                    "watch",
                    watcher.label.for_language(&user.language),
                )
                .await?;
            }
            for feed in &declaration.context {
                let label = feed.label.as_ref().unwrap_or(&declaration.label);
                registry::ensure_declared_source(
                    db,
                    &user.id,
                    &provider.id,
                    &feed.id,
                    "watch",
                    label.for_language(&user.language),
                )
                .await?;
            }
            crate::providers::listen::ensure_sources(
                db,
                &user.id,
                &user.language,
                &provider.id,
                &declaration.listeners,
            )
            .await?;
        }
        declared_ids.extend(
            declaration
                .watchers
                .iter()
                .map(|watcher| watcher.id.as_str()),
        );
        declared_ids.extend(declaration.context.iter().map(|feed| feed.id.as_str()));
        declared_ids.extend(
            declaration
                .listeners
                .iter()
                .map(|listener| listener.id.as_str()),
        );
        let stored = sqlx::query!(
            r#"SELECT id as "id!", decl_id FROM sources WHERE provider_id = ? AND mode IN ('watch', 'listen')"#,
            provider.id
        )
        .fetch_all(db)
        .await?;
        for source in stored {
            if !declared_ids.contains(&source.decl_id.as_str()) {
                sqlx::query!("DELETE FROM sources WHERE id = ?", source.id)
                    .execute(db)
                    .await?;
            }
        }
    }
    Ok(())
}

/// Start a poll for every source that is due. Each is claimed first — its
/// next time is moved on — so a tick never starts the same poll twice.
pub async fn poll_due(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let now_text = to_rfc3339_utc(now);
    let due = sqlx::query!(
        r#"SELECT id as "id!", poll_every_s FROM sources
           WHERE mode = 'watch' AND enabled = 1 AND stopped_by_user = 0
             AND next_poll_at IS NOT NULL AND next_poll_at <= ?
             -- While a stream that brings the same things is open, the
             -- watcher rests. The moment it is not, the watcher is due.
             AND NOT EXISTS (
               SELECT 1 FROM sources l
               WHERE l.mode = 'listen' AND l.listen_state = 'open'
                 AND l.user_id = sources.user_id AND l.provider_id = sources.provider_id
                 AND json_extract(l.config_json, '$.instead_of') = sources.decl_id)
           ORDER BY next_poll_at LIMIT 50"#,
        now_text
    )
    .fetch_all(&state.db)
    .await?;
    let mut started = 0;
    for source in due {
        let claim_until = to_rfc3339_utc(
            now + Duration::seconds(
                source
                    .poll_every_s
                    .unwrap_or(900)
                    .max(POLL_TIMEOUT_SECONDS as i64),
            ),
        );
        let claimed = sqlx::query!(
            "UPDATE sources SET next_poll_at = ? WHERE id = ? AND next_poll_at <= ?",
            claim_until,
            source.id,
            now_text
        )
        .execute(&state.db)
        .await?
        .rows_affected();
        if claimed == 0 {
            continue;
        }
        started += 1;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = poll(&state, &source.id, Utc::now()).await {
                tracing::error!(source_id = %source.id, "A poll could not be recorded: {error:#}");
            }
        });
    }
    Ok(started)
}

/// What one poll did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollReport {
    /// Items the tool returned.
    pub items: usize,
    /// New signals, or added, changed and removed context items.
    pub new: usize,
    /// Items without the declared id or title.
    pub skipped: usize,
    /// Signals kept back because the source is very busy.
    pub held_back: usize,
    /// A stable code when the poll did not work.
    pub error: Option<&'static str>,
}

struct Polled {
    user_id: String,
    provider_id: String,
    decl_id: String,
    config_json: String,
    cursor_json: Option<String>,
    pace: String,
    poll_every_s: Option<i64>,
    failures: i64,
}

/// Poll one source now and record what happened: the job, the cursor, the
/// next time, and — when it did not work — the stable reason.
pub async fn poll(state: &AppState, source_id: &str, now: DateTime<Utc>) -> Result<PollReport> {
    let db = &state.db;
    let Some(row) = sqlx::query_as!(
        Polled,
        "SELECT user_id, provider_id, decl_id, config_json, cursor_json, pace, poll_every_s, failures
         FROM sources WHERE id = ? AND mode = 'watch'",
        source_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(PollReport::default());
    };
    let Some(source) = registry::get_source(db, source_id).await? else {
        return Ok(PollReport::default());
    };
    // Never for something the user stopped.
    if !source.is_watched() {
        return Ok(PollReport::default());
    }

    let jobs = JobService::new(db.clone());
    let actor = JobActor::new(&row.user_id, false);
    let job = jobs
        .create(
            actor,
            NewJob {
                owner_user_id: Some(&row.user_id),
                kind: JOB_KIND,
                resource_id: source_id,
                idempotency_key: None,
                message_code: None,
            },
        )
        .await
        .ok()
        .map(|outcome| outcome.job.id);
    if let Some(job_id) = &job {
        let _ = jobs
            .update(
                actor,
                job_id,
                JobUpdate {
                    status: JobStatus::Running,
                    message_code: None,
                },
            )
            .await;
    }

    let declaration = registry::get_declaration(db, &row.provider_id).await?;
    let outcome = match &declaration {
        None => Err(errors::NO_LONGER_DECLARED),
        Some(declaration) => run(state, &source, &row, declaration, now).await,
    };
    let report = match outcome {
        Ok(report) => report,
        Err(code) => PollReport {
            error: Some(code),
            ..PollReport::default()
        },
    };

    // ── What comes next ──────────────────────────────────────────────────
    let bounds = declaration
        .as_ref()
        .and_then(|declaration| watching::declared_bounds(declaration, &row.decl_id));
    let pace = Pace::parse(&row.pace).unwrap_or(Pace::Slow);
    let range = bounds.and_then(|(min, max)| watching::interval_range(pace, min, max));
    match report.error {
        None => {
            let every = range.map(|(lowest, highest, start)| {
                let current = row.poll_every_s.unwrap_or(start);
                // Something came in: look again sooner. Nothing: take longer.
                let adapted = if report.new > 0 {
                    current / 2
                } else {
                    current * 2
                };
                adapted.clamp(lowest, highest)
            });
            let next = match every {
                Some(every) => {
                    let wait = if pace != Pace::Fast && in_quiet_hours(db, &row.user_id, now).await
                    {
                        every * 2
                    } else {
                        every
                    };
                    Some(to_rfc3339_utc(now + Duration::seconds(wait)))
                }
                // Resting: the pace decides when the next look is.
                None => None,
            };
            let ok_at = to_rfc3339_utc(now);
            sqlx::query!(
                "UPDATE sources SET poll_every_s = ?, next_poll_at = ?, last_ok_at = ?, last_error = NULL,
                        failures = 0, paused_until = NULL
                 WHERE id = ?",
                every,
                next,
                ok_at,
                source_id
            )
            .execute(db)
            .await?;
        }
        Some(code) => {
            let failures = row.failures + 1;
            let base = row
                .poll_every_s
                .or(range.map(|(_, _, start)| start))
                .unwrap_or(900);
            // Back off; after three in a row, rest and say so.
            let (wait, paused_until) = if failures >= STRIKES {
                let until = now + Duration::hours(PAUSE_HOURS);
                (Duration::hours(PAUSE_HOURS), Some(to_rfc3339_utc(until)))
            } else {
                (Duration::seconds(base * (1 << failures.min(4))), None)
            };
            let next = to_rfc3339_utc(now + wait);
            sqlx::query!(
                "UPDATE sources SET next_poll_at = ?, last_error = ?, failures = ?, paused_until = ? WHERE id = ?",
                next,
                code,
                failures,
                paused_until,
                source_id
            )
            .execute(db)
            .await?;
        }
    }

    if let Some(job_id) = &job {
        let _ = match report.error {
            None => {
                jobs.complete(
                    actor,
                    job_id,
                    json!({ "items": report.items, "new": report.new, "skipped": report.skipped }),
                )
                .await
            }
            Some(code) => jobs.fail(actor, job_id, json!({ "code": code })).await,
        };
    }
    Ok(report)
}

async fn in_quiet_hours(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> bool {
    let policy = crate::proactive::delivery::Policy::for_user(db, user_id).await;
    let local = now.with_timezone(&crate::proactive::user_time_zone(db, user_id).await);
    policy.in_quiet_hours(local.hour() * 60 + local.minute())
}

/// The declared entry a source stands for.
enum Entry<'a> {
    Watcher(&'a Watcher),
    Feed(&'a crate::providers::contract::ContextFeed),
}

impl Entry<'_> {
    fn tool(&self) -> Option<&str> {
        match self {
            Self::Watcher(watcher) => Some(&watcher.tool),
            Self::Feed(feed) => feed.tool.as_deref(),
        }
    }

    fn args(&self) -> &Value {
        match self {
            Self::Watcher(watcher) => &watcher.args,
            Self::Feed(feed) => &feed.args,
        }
    }
}

async fn run(
    state: &AppState,
    source: &Source,
    row: &Polled,
    declaration: &Declaration,
    now: DateTime<Utc>,
) -> Result<PollReport, &'static str> {
    let db = &state.db;
    let entry = declaration
        .watchers
        .iter()
        .find(|watcher| watcher.id == row.decl_id)
        .map(Entry::Watcher)
        .or_else(|| {
            declaration
                .context
                .iter()
                .find(|feed| feed.id == row.decl_id)
                .map(Entry::Feed)
        })
        .ok_or(errors::NO_LONGER_DECLARED)?;
    let tool = entry.tool().ok_or(errors::NO_LONGER_DECLARED)?;

    let cursor: Value = row
        .cursor_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| json!({}));
    // What this one source looks at, for a provider whose watcher can look
    // at many things (core's own watches). Never a secret.
    let config: Value = serde_json::from_str(&row.config_json).unwrap_or_else(|_| json!({}));
    let args =
        match declared::render_args(entry.args(), &json!({ "cursor": cursor, "config": config })) {
            Value::Null => json!({}),
            args => args,
        };
    // Where the declared tool runs is the only thing the origin decides:
    // core's own tools run here, a skill's in its container.
    let result: Value = if crate::providers::core::is_own_watch(&row.provider_id) {
        match crate::providers::core::call(tool, &args).await {
            Ok(result) => result,
            Err(crate::providers::core::CoreError::NotReadable) => {
                return Err(errors::BAD_RESULT);
            }
            Err(_) => return Err(errors::TOOL_FAILED),
        }
    } else {
        let text = call_skill_tool(state, source, row, tool, args).await?;
        serde_json::from_str(&text).map_err(|_| errors::BAD_RESULT)?
    };
    let tz = crate::proactive::user_time_zone(db, &row.user_id).await;

    match entry {
        Entry::Watcher(watcher) => {
            let items = items_at(&result, watcher.items.as_deref()).ok_or(errors::BAD_RESULT)?;
            let kind = declaration
                .signals
                .iter()
                .find(|kind| kind.kind == watcher.emits)
                .and_then(CompiledKind::compile)
                .ok_or(errors::NO_LONGER_DECLARED)?;
            let mut report = PollReport {
                items: items.len(),
                ..PollReport::default()
            };
            // The first look of a skill's watch only takes stock: what is
            // there already is the starting point, not news. Core's own
            // page and feed watches set their starting point themselves.
            let look = if row.cursor_json.is_none()
                && !crate::providers::core::is_own_watch(&row.provider_id)
            {
                ingest::Look::First
            } else {
                ingest::Look::Later
            };
            for item in items.iter().take(MAX_ITEMS_PER_BATCH) {
                match ingest::ingest_item(db, source, &kind, item, tz, now, look).await {
                    Ok(ingest::ItemOutcome::New { held_back }) => {
                        report.new += 1;
                        report.held_back += usize::from(held_back);
                    }
                    Ok(ingest::ItemOutcome::Known | ingest::ItemOutcome::AlreadyThere) => {}
                    Ok(ingest::ItemOutcome::Unreadable) => report.skipped += 1,
                    Err(error) => {
                        tracing::error!(source_id = %source.id, "Could not take an item: {error:#}");
                        return Err(errors::BAD_RESULT);
                    }
                }
            }
            // What to remember for the next poll: only what the result gave.
            let mut next_cursor: Map<String, Value> =
                cursor.as_object().cloned().unwrap_or_default();
            for (name, path) in &watcher.cursor {
                if let Some(value) = Path::parse(path)
                    .ok()
                    .and_then(|path| path.first(&result).cloned())
                {
                    next_cursor.insert(name.clone(), value);
                }
            }
            let cursor_json = Value::Object(next_cursor).to_string();
            let _ = sqlx::query!(
                "UPDATE sources SET cursor_json = ? WHERE id = ?",
                cursor_json,
                source.id
            )
            .execute(db)
            .await;
            Ok(report)
        }
        Entry::Feed(feed) => {
            let compiled = feed.compile().ok_or(errors::NO_LONGER_DECLARED)?;
            let items = items_at(&result, feed.items.as_deref()).ok_or(errors::BAD_RESULT)?;
            let ingested = ingest::ingest_context(
                db,
                source,
                &compiled,
                &ContextBatch {
                    items: &items,
                    removed_ids: &[],
                    // A feed returns everything it has for its window: what
                    // is missing from it is gone.
                    full: true,
                    window: None,
                    device_id: None,
                    observed_at: now,
                    tz,
                },
            )
            .await
            .context("ingest a context feed")
            .map_err(|error| {
                tracing::error!(source_id = %source.id, "{error:#}");
                errors::BAD_RESULT
            })?;
            Ok(PollReport {
                items: items.len(),
                new: ingested.added + ingested.changed + ingested.removed,
                skipped: ingested.skipped,
                held_back: 0,
                error: None,
            })
        }
    }
}

/// Call a skill's declared tool for core itself: in the skill's container,
/// as the user, with their credentials and egress rules.
async fn call_skill_tool(
    state: &AppState,
    source: &Source,
    row: &Polled,
    tool: &str,
    args: Value,
) -> Result<String, &'static str> {
    let db = &state.db;
    let loaded = state.skills.load_full();
    let (skill_id, manifest) =
        skills::find(&loaded, &row.provider_id).ok_or(errors::NOT_INSTALLED)?;
    // Core only ever calls what is declared read-only — checked again here,
    // against the tools as they are loaded now.
    if !manifest.tools.iter().any(|declared| {
        declared.name == tool && declared.risk.as_deref() == Some(declared::RISK_READ)
    }) {
        return Err(errors::NO_LONGER_DECLARED);
    }
    // A tool the user (or the admin for everyone) set to Block is not called.
    if matches!(
        tool_policy::get_effective_policy(db, &row.user_id, &manifest.id, tool).await,
        Ok(Some(ToolPolicy::Block))
    ) {
        return Err(errors::BLOCKED);
    }
    if resolve_credentials(&state.credentials, manifest, &row.user_id)
        .await
        .is_err()
    {
        return Err(errors::NOT_SET_UP);
    }
    let manifests: HashMap<String, CapabilityManifest> =
        HashMap::from([(manifest.id.clone(), manifest.clone())]);
    let keep_warm = row
        .poll_every_s
        .is_some_and(|every| every <= KEEP_WARM_SECONDS);
    let call = state.capabilities.invoke_unattended(
        &manifests,
        &manifest.id,
        tool,
        args,
        &row.user_id,
        skill_id,
        &state.credentials,
        db,
        keep_warm,
    );
    match tokio::time::timeout(std::time::Duration::from_secs(POLL_TIMEOUT_SECONDS), call).await {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(error)) => {
            // The error may quote what the tool said: it is logged without
            // the text and never stored.
            tracing::warn!(source_id = %source.id, tool, "A poll's tool call failed ({} chars)", error.to_string().len());
            Err(errors::TOOL_FAILED)
        }
        Err(_) => Err(errors::TOOL_FAILED),
    }
}

/// The items of a result: at the declared path, or under `items`.
fn items_at(result: &Value, declared: Option<&str>) -> Option<Vec<Value>> {
    let path = Path::parse(declared.unwrap_or("$.items")).ok()?;
    path.first(result)?.as_array().cloned()
}

/// Whether a source has brought more in the last hour than the cheap model
/// is asked about.
pub async fn is_very_busy(db: &SqlitePool, source_id: &str, now: DateTime<Utc>) -> Result<bool> {
    let since = to_rfc3339_utc(now - Duration::hours(1));
    let recent = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM signals WHERE source_id = ? AND received_at > ?",
        source_id,
        since
    )
    .fetch_one(db)
    .await?;
    Ok(recent >= HOURLY_CEILING)
}

#[cfg(test)]
mod tests;
