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

use crate::capabilities::failure::{self, CallStage};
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

/// Which case a failed poll was, for whoever looks after this Selu. Finer
/// than [`errors`], and like them only what core knows by itself: a fixed
/// set of codes, never what a tool or the outside world said.
pub mod causes {
    /// The call took longer than a poll may.
    pub const TIMED_OUT: &str = "timed_out";
    /// The skill's container could not be started.
    pub const START_FAILED: &str = "start_failed";
    /// A shared container had no free slot in time.
    pub const BUSY: &str = "busy";
    /// The call did not get through or did not come back. Followed by the
    /// transport's own status: `call_failed.unavailable`.
    pub const CALL_FAILED: &str = "call_failed";
    /// The tool ran and answered with an error.
    pub const TOOL_ERROR: &str = "tool_error";
    /// The tool's answer is not JSON.
    pub const NOT_JSON: &str = "not_json";
    /// The answer has no list where the declaration says the items are.
    pub const ITEMS_MISSING: &str = "items_missing";
    /// The items were read but could not be taken in.
    pub const NOT_STORED: &str = "not_stored";
    /// One of core's own watches has no usable address.
    pub const BAD_ADDRESS: &str = "bad_address";
    /// The address is on this machine or a private network.
    pub const NOT_PUBLIC: &str = "not_public";
    /// The address did not answer, or answered with a failing status.
    pub const UNREACHABLE: &str = "unreachable";
    /// The address answered with more than core reads.
    pub const TOO_LARGE: &str = "too_large";
    /// What came back is not what this watch reads.
    pub const NOT_READABLE: &str = "not_readable";
    /// The declaration names a tool core does not have.
    pub const UNKNOWN_TOOL: &str = "unknown_tool";
    /// The skill said the person's link is gone and has to be made again.
    pub const NEEDS_CONNECTING: &str = "needs_connecting";
}

/// Why a poll did not work: the code the person's row is worded from, and
/// the finer one kept for whoever looks after this Selu.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    code: &'static str,
    cause: String,
}

impl Failure {
    fn new(code: &'static str, cause: &str) -> Self {
        Self {
            code,
            cause: cause.to_string(),
        }
    }
}

/// A code that already says which case it is.
impl From<&'static str> for Failure {
    fn from(code: &'static str) -> Self {
        Self::new(code, code)
    }
}

/// The finer code for a failed tool call, from the stage it stopped at. The
/// error's text is not looked at: it may quote the tool.
fn cause_of_call(error: &anyhow::Error) -> String {
    match failure::stage_of(error) {
        Some(CallStage::Start) => causes::START_FAILED.to_string(),
        Some(CallStage::Busy) => causes::BUSY.to_string(),
        Some(CallStage::Transport(status)) => {
            format!("{}.{}", causes::CALL_FAILED, transport_status(status))
        }
        Some(CallStage::ToolError) => causes::TOOL_ERROR.to_string(),
        Some(CallStage::NotText) => causes::NOT_JSON.to_string(),
        // Before a container was asked for at all.
        None => causes::START_FAILED.to_string(),
    }
}

/// The transport's status as a stable word.
fn transport_status(status: tonic::Code) -> &'static str {
    use tonic::Code;
    match status {
        Code::Ok => "ok",
        Code::Cancelled => "cancelled",
        Code::Unknown => "unknown",
        Code::InvalidArgument => "invalid_argument",
        Code::DeadlineExceeded => "deadline_exceeded",
        Code::NotFound => "not_found",
        Code::AlreadyExists => "already_exists",
        Code::PermissionDenied => "permission_denied",
        Code::ResourceExhausted => "resource_exhausted",
        Code::FailedPrecondition => "failed_precondition",
        Code::Aborted => "aborted",
        Code::OutOfRange => "out_of_range",
        Code::Unimplemented => "unimplemented",
        Code::Internal => "internal",
        Code::Unavailable => "unavailable",
        Code::DataLoss => "data_loss",
        Code::Unauthenticated => "unauthenticated",
    }
}

/// Create the sources of every set-up skill for every user, and remove
/// those whose declaration is gone. A new source starts watched: there is
/// nothing for the user to switch on.
pub async fn reconcile(state: &AppState) -> Result<()> {
    let db = &state.db;
    let loaded = state.skills.load_full();
    // A pause a skill named that is over is over for everything below.
    crate::providers::connection::resume_rested(state, Utc::now()).await?;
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
    let access = crate::agents::access::Access::load(db).await?;
    for provider in &providers {
        let Some(declaration) = &provider.declaration else {
            continue;
        };
        let Some((skill_id, manifest)) = skills::find(&loaded, &provider.id) else {
            continue;
        };
        let mut declared_ids: Vec<&str> = Vec::new();
        for user in &users {
            // Nothing is watched through a skill for someone who does not
            // have it. What they had is kept, not looked at, and starts
            // again when the skill is given back. `enabled` is core's own
            // switch; what the person stopped themselves stays stopped.
            let has_skill = access.allows(skill_id, &user.id);
            // A skill that keeps a link for the person is only looked at
            // while that link is there.
            let linked = manifest.connect.is_none()
                || crate::permissions::connection::is_connected(db, &user.id, &manifest.id).await?;
            let wanted = i64::from(has_skill && linked);
            sqlx::query!(
                "UPDATE sources SET enabled = ?1
                 WHERE user_id = ?2 AND provider_id = ?3 AND mode IN ('watch', 'listen')
                   AND enabled <> ?1",
                wanted,
                user.id,
                provider.id
            )
            .execute(db)
            .await?;
            if !has_skill {
                continue;
            }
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
    /// Which case of it, for whoever looks after this Selu.
    pub cause: Option<String>,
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
    let started = std::time::Instant::now();
    let outcome = match &declaration {
        None => Err(Failure::from(errors::NO_LONGER_DECLARED)),
        Some(declaration) => run(state, &source, &row, declaration, now).await,
    };
    let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let report = match outcome {
        Ok(report) => report,
        Err(failure) => PollReport {
            error: Some(failure.code),
            cause: Some(failure.cause),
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
                        failures = 0, paused_until = NULL,
                        last_error_cause = NULL, first_failed_at = NULL, last_failed_at = NULL, failed_polls = 0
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
            let failed_at = to_rfc3339_utc(now);
            let cause = report.cause.as_deref().unwrap_or(code);
            sqlx::query!(
                "UPDATE sources SET next_poll_at = ?, last_error = ?, failures = ?, paused_until = ?,
                        last_error_cause = ?, first_failed_at = COALESCE(first_failed_at, ?),
                        last_failed_at = ?, failed_polls = failed_polls + 1
                 WHERE id = ?",
                next,
                code,
                failures,
                paused_until,
                cause,
                failed_at,
                failed_at,
                source_id
            )
            .execute(db)
            .await?;
            // The one line per failed poll. Codes and numbers only: what the
            // tool said is in none of them.
            let tool = declaration
                .as_ref()
                .and_then(|declaration| declared_tool(declaration, &row.decl_id))
                .unwrap_or_default();
            tracing::warn!(
                source_id,
                skill = %row.provider_id,
                watch = %row.decl_id,
                tool,
                code,
                cause,
                duration_ms,
                failures,
                resting = paused_until.is_some(),
                "A poll failed"
            );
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
            Some(code) => {
                jobs.fail(
                    actor,
                    job_id,
                    json!({ "code": code, "cause": report.cause, "duration_ms": duration_ms }),
                )
                .await
            }
        };
    }
    Ok(report)
}

/// What became of the user asking for one more look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryAgain {
    /// Not one of the user's.
    Gone,
    /// Looking again cannot help: it is stopped, not something that is
    /// looked at on a timer, or needs the user to put something right first.
    NotPossible,
    /// A look was started, or one was running already. Whether it is over
    /// is on the row.
    Looked,
}

/// Whether looking again can help with a poll's stable error code. Something
/// that has to be set up or allowed first is not cured by another look.
pub fn can_try_again(code: &str) -> bool {
    !matches!(code, errors::NOT_SET_UP | errors::BLOCKED)
}

/// Whether a poll of this source is running right now. A job a restart left
/// behind does not count for long.
pub async fn is_polling(db: &SqlitePool, source_id: &str) -> Result<bool> {
    let running = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM jobs
         WHERE kind = 'watch_poll' AND resource_id = ? AND status = 'running'
           AND julianday(started_at) > julianday('now', '-150 seconds')",
        source_id
    )
    .fetch_one(db)
    .await?;
    Ok(running > 0)
}

/// The user's "try again" on something that could not be read: the rest is
/// over, and it is looked at once now. Waits up to `wait` for that look; a
/// longer one goes on by itself and shows on the row as still trying.
///
/// The strikes start over, so one more failure backs off instead of resting
/// for hours again. Since when it failed stays until a look works.
pub async fn try_again(
    state: &AppState,
    user_id: &str,
    source_id: &str,
    wait: std::time::Duration,
) -> Result<TryAgain> {
    let db = &state.db;
    let Some(row) = sqlx::query!(
        r#"SELECT mode, enabled as "enabled: bool", stopped_by_user as "stopped: bool",
                  last_error, poll_every_s
           FROM sources WHERE id = ? AND user_id = ?"#,
        source_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(TryAgain::Gone);
    };
    let curable = row.last_error.as_deref().is_none_or(can_try_again);
    if row.mode != "watch" || !row.enabled || row.stopped || !curable {
        return Ok(TryAgain::NotPossible);
    }
    look_now(state, source_id, row.poll_every_s, wait).await?;
    Ok(TryAgain::Looked)
}

/// One look at a watched thing right now, whatever its last look said —
/// for "try again", and for the check after a person gave a skill what it
/// needs from them. Waits up to `wait`; a longer look goes on by itself.
pub async fn look_now(
    state: &AppState,
    source_id: &str,
    poll_every_s: Option<i64>,
    wait: std::time::Duration,
) -> Result<()> {
    let db = &state.db;
    let deadline = tokio::time::Instant::now() + wait;
    if !is_polling(db, source_id).await? {
        // Claimed like a due poll, so the tick does not start a second one.
        let now = Utc::now();
        let claim_until = to_rfc3339_utc(
            now + Duration::seconds(poll_every_s.unwrap_or(900).max(POLL_TIMEOUT_SECONDS as i64)),
        );
        sqlx::query!(
            "UPDATE sources SET failures = 0, paused_until = NULL, next_poll_at = ? WHERE id = ?",
            claim_until,
            source_id
        )
        .execute(db)
        .await?;
        let state = state.clone();
        let id = source_id.to_string();
        let look = tokio::spawn(async move {
            if let Err(error) = poll(&state, &id, Utc::now()).await {
                tracing::error!(source_id = %id, "A poll could not be recorded: {error:#}");
            }
        });
        let _ = tokio::time::timeout_at(deadline, look).await;
        return Ok(());
    }
    // One is on its way already: wait for that one.
    while tokio::time::Instant::now() < deadline && is_polling(db, source_id).await? {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    Ok(())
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

/// The tool a declared entry is read with.
fn declared_tool<'a>(declaration: &'a Declaration, decl_id: &str) -> Option<&'a str> {
    declaration
        .watchers
        .iter()
        .find(|watcher| watcher.id == decl_id)
        .map(|watcher| watcher.tool.as_str())
        .or_else(|| {
            declaration
                .context
                .iter()
                .find(|feed| feed.id == decl_id)
                .and_then(|feed| feed.tool.as_deref())
        })
}

async fn run(
    state: &AppState,
    source: &Source,
    row: &Polled,
    declaration: &Declaration,
    now: DateTime<Utc>,
) -> Result<PollReport, Failure> {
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
            Err(error) => return Err(core_failure(error)),
        }
    } else {
        let text = call_skill_tool(state, row, tool, args).await?;
        let result: Value = serde_json::from_str(&text)
            .map_err(|_| Failure::new(errors::BAD_RESULT, causes::NOT_JSON))?;
        // The skill says the person's link is gone: this is not a failure
        // to try again, it is the end of looking until they link it again.
        // Only a capability with a connect step has a link that can be
        // gone: from any other the key means nothing and the answer is
        // read like every other.
        let links = row
            .provider_id
            .strip_prefix("skill:")
            .filter(|capability_id| crate::providers::connection::has_link(state, capability_id));
        if let (Some(capability_id), Some(notice)) =
            (links, crate::providers::connection::notice_in(&result))
        {
            if let Err(error) =
                crate::providers::connection::ended(state, &row.user_id, capability_id, &notice)
                    .await
            {
                tracing::error!(source_id = %source.id, "Could not write down that a link ended: {error:#}");
            }
            return Err(Failure::new(errors::NOT_SET_UP, causes::NEEDS_CONNECTING));
        }
        result
    };
    let tz = crate::proactive::user_time_zone(db, &row.user_id).await;

    match entry {
        Entry::Watcher(watcher) => {
            let items = items_at(&result, watcher.items.as_deref())
                .ok_or(Failure::new(errors::BAD_RESULT, causes::ITEMS_MISSING))?;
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
                        return Err(Failure::new(errors::BAD_RESULT, causes::NOT_STORED));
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
            let items = items_at(&result, feed.items.as_deref())
                .ok_or(Failure::new(errors::BAD_RESULT, causes::ITEMS_MISSING))?;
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
                Failure::new(errors::BAD_RESULT, causes::NOT_STORED)
            })?;
            Ok(PollReport {
                items: items.len(),
                new: ingested.added + ingested.changed + ingested.removed,
                skipped: ingested.skipped,
                held_back: 0,
                error: None,
                cause: None,
            })
        }
    }
}

/// Call a skill's declared tool for core itself: in the skill's container,
/// as the user, with their credentials and egress rules.
/// Why one of core's own watches could not be read.
fn core_failure(error: crate::providers::core::CoreError) -> Failure {
    use crate::providers::core::CoreError;
    use crate::providers::core::fetch::FetchError;
    match error {
        CoreError::NotReadable => Failure::new(errors::BAD_RESULT, causes::NOT_READABLE),
        CoreError::BadTarget | CoreError::Fetch(FetchError::BadAddress) => {
            Failure::new(errors::TOOL_FAILED, causes::BAD_ADDRESS)
        }
        CoreError::Fetch(FetchError::NotPublic) => {
            Failure::new(errors::TOOL_FAILED, causes::NOT_PUBLIC)
        }
        CoreError::Fetch(FetchError::Unreachable) => {
            Failure::new(errors::TOOL_FAILED, causes::UNREACHABLE)
        }
        CoreError::Fetch(FetchError::TooLarge) => {
            Failure::new(errors::TOOL_FAILED, causes::TOO_LARGE)
        }
        CoreError::UnknownTool => Failure::new(errors::TOOL_FAILED, causes::UNKNOWN_TOOL),
    }
}

async fn call_skill_tool(
    state: &AppState,
    row: &Polled,
    tool: &str,
    args: Value,
) -> Result<String, Failure> {
    let db = &state.db;
    let loaded = state.skills.load_full();
    let (skill_id, manifest) =
        skills::find(&loaded, &row.provider_id).ok_or(errors::NOT_INSTALLED)?;
    // Never for someone who does not have the skill, whatever the row says.
    if !crate::agents::access::allows(db, skill_id, &row.user_id)
        .await
        .unwrap_or(false)
    {
        return Err(errors::NOT_INSTALLED.into());
    }
    // Core only ever calls what is declared read-only — checked again here,
    // against the tools as they are loaded now.
    if !manifest.tools.iter().any(|declared| {
        declared.name == tool && declared.risk.as_deref() == Some(declared::RISK_READ)
    }) {
        return Err(errors::NO_LONGER_DECLARED.into());
    }
    // A tool the user (or the admin for everyone) set to Block is not called.
    if matches!(
        tool_policy::get_effective_policy(db, &row.user_id, &manifest.id, tool).await,
        Ok(Some(ToolPolicy::Block))
    ) {
        return Err(errors::BLOCKED.into());
    }
    if resolve_credentials(&state.credentials, manifest, &row.user_id)
        .await
        .is_err()
    {
        return Err(errors::NOT_SET_UP.into());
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
        // The error may quote what the tool said: only the stage it stopped
        // at is kept, and the text is neither logged nor stored.
        Ok(Err(error)) => Err(Failure::new(errors::TOOL_FAILED, &cause_of_call(&error))),
        Err(_) => Err(Failure::new(errors::TOOL_FAILED, causes::TIMED_OUT)),
    }
}

/// Core reads one thing with a skill's own read-only tool, for a person who
/// has the skill: the same checks as a poll, and no model. `None` when it
/// cannot be read — not installed for them, no longer declared read-only,
/// blocked, not set up, failed or timed out. Why is not kept: the error may
/// quote what the tool said.
pub(crate) async fn read_for_core(
    state: &AppState,
    user_id: &str,
    provider_id: &str,
    tool: &str,
    args: Value,
) -> Option<String> {
    let row = Polled {
        user_id: user_id.to_string(),
        provider_id: provider_id.to_string(),
        decl_id: String::new(),
        config_json: String::new(),
        cursor_json: None,
        pace: String::new(),
        poll_every_s: None,
        failures: 0,
    };
    call_skill_tool(state, &row, tool, args).await.ok()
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
