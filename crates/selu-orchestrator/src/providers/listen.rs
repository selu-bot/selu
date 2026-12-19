//! Listeners: a skill that speaks up by itself.
//!
//! A skill may declare a tool that stays open. Core opens it as a stream
//! and every chunk the skill sends is a batch of items, handed to the one
//! ingest path the moment it arrives. The orchestrator stays the only
//! caller: nothing here lets a container reach core, and a skill cannot
//! push anything core did not ask to listen for.
//!
//! This is the supervisor. Core decides which listeners are wanted
//! (`proactive::watching` sets the pace; a listener that stands in for a
//! watcher is wanted while that watcher is asked to be fast) and this module
//! keeps exactly those open: it starts the skill's container with nobody in
//! a conversation, as the user, holds it out of the idle reapers while it
//! listens, opens the stream again with a growing pause when it breaks, and
//! lets the container go when the listener is no longer wanted. After a
//! server restart the first pass opens what is wanted again, from the
//! position each stream had reached.
//!
//! Holding a container costs memory. Core holds one for every person and
//! skill that reports by itself — as many as are wanted, so the number
//! grows with the people on this Selu and the skills they have — up to a
//! ceiling that is one setting. A listener that does not fit under the
//! ceiling waits, says so, and the watcher it stands in for keeps polling.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, watch as stop_signal};
use tokio::task::JoinHandle;

use crate::capabilities::manifest::CapabilityManifest;
use crate::permissions::resolve_credentials;
use crate::permissions::tool_policy::{self, ToolPolicy};
use crate::providers::declared::{self, Listener};
use crate::providers::envelope::CompiledKind;
use crate::providers::ingest::{self, MAX_ITEMS_PER_BATCH};
use crate::providers::paths::Path;
use crate::providers::registry::{self, Source};
use crate::providers::skills;
use crate::providers::watch::{self, errors};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The most skill containers this instance holds open for listening when
/// nothing else is set. Below it every listener that is wanted is opened:
/// one container for each person and skill that reports by itself. A guard
/// on memory (a held container rests at 30 to 60 MB), not a limit on the
/// Selu.
pub const DEFAULT_CEILING: i64 = 32;
/// The `instance_meta` key that sets the ceiling for this instance. It wins
/// over `SELU__LISTENERS_MAX`, which wins over [`DEFAULT_CEILING`].
pub const MAX_HELD_SETTING: &str = "listeners_max";

/// The first pause before a broken stream is opened again; every further
/// failure doubles it up to [`MAX_PAUSE`].
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(300);
/// A stream that stayed open this long was healthy: the next break starts
/// again from the first pause.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);
/// How long opening may take, a cold start of the container included.
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);

pub mod states {
    pub const OPEN: &str = "open";
    pub const RETRYING: &str = "retrying";
    pub const WAITING: &str = "waiting";
}

/// Why a stream ended, as a stable code.
pub mod ended {
    /// The skill closed the stream, or its container went away.
    pub const STREAM_ENDED: &str = "stream_ended";
}

struct Running {
    stop: stop_signal::Sender<bool>,
    task: JoinHandle<()>,
}

/// The listeners this process keeps open, by source.
#[derive(Clone, Default)]
pub struct Listeners {
    running: Arc<Mutex<HashMap<String, Running>>>,
    /// The first pass after a start has cleared what the last run left.
    started: Arc<AtomicBool>,
    /// Tests only: pauses between attempts are this short.
    quick: Arc<AtomicBool>,
    /// What was last said about the ceiling: how many containers were
    /// wanted and how many may be held. Said again only when it changes.
    said: Arc<std::sync::Mutex<Option<(usize, i64)>>>,
}

impl Listeners {
    /// Tests only: do not wait seconds between attempts.
    #[cfg(test)]
    pub fn retry_quickly(&self) {
        self.quick.store(true, Ordering::Relaxed);
    }

    fn pause(&self, failures: u32) -> Duration {
        if self.quick.load(Ordering::Relaxed) {
            return Duration::from_millis(20);
        }
        FIRST_PAUSE
            .saturating_mul(1u32 << failures.saturating_sub(1).min(16))
            .min(MAX_PAUSE)
    }

    /// The sources that have a listener task right now.
    pub async fn running(&self) -> Vec<String> {
        self.running.lock().await.keys().cloned().collect()
    }
}

/// The most containers that may be held for listening: what this instance
/// was told, else what its settings file says, else [`DEFAULT_CEILING`].
pub async fn ceiling(state: &AppState) -> i64 {
    let stored = sqlx::query_scalar!(
        "SELECT value FROM instance_meta WHERE key = ?",
        MAX_HELD_SETTING
    )
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
    .and_then(|value| value.trim().parse::<i64>().ok());
    stored
        .or(state.config.listeners_max)
        .filter(|max| *max >= 0)
        .unwrap_or(DEFAULT_CEILING)
}

/// How many containers the listeners that are wanted would hold: one for
/// each person and skill, one for everyone where a skill shares its
/// container.
fn containers_needed(wanted: &[Wanted]) -> usize {
    wanted
        .iter()
        .map(|want| want.container.as_str())
        .collect::<HashSet<_>>()
        .len()
}

impl Listeners {
    /// Say in the log when the ceiling is what keeps listeners from being
    /// opened, and when it no longer is — once per change, not every tick.
    fn say_ceiling(&self, needed: usize, ceiling: i64, waiting: usize) {
        let now = (waiting > 0).then_some((needed, ceiling));
        let mut said = self.said.lock().unwrap_or_else(|e| e.into_inner());
        if *said == now {
            return;
        }
        match now {
            Some((needed, ceiling)) => tracing::warn!(
                needed,
                ceiling,
                waiting,
                "The ceiling on held skill containers keeps {waiting} listener(s) from being opened: \
                 {needed} containers are wanted and {ceiling} may be held. What waits is polled on \
                 its timer instead. Raise SELU__LISTENERS_MAX to hold more."
            ),
            None => tracing::info!(
                needed,
                ceiling,
                "Every listener that is wanted fits under the ceiling on held skill containers again"
            ),
        }
        *said = now;
    }

    /// Whether the ceiling kept a listener from being opened at the last pass.
    #[cfg(test)]
    pub fn ceiling_reached(&self) -> Option<(usize, i64)> {
        *self.said.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A listener core wants open.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    source_id: String,
    /// The container it would hold: one per user and skill, or one for
    /// everyone when the skill shares its container.
    container: String,
}

/// The listeners core wants right now, most pressing first. Core wants a
/// listener when its pace is not `rest` — `proactive::watching` decides
/// that — and never one the user stopped.
async fn wanted(state: &AppState) -> Result<Vec<Wanted>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", user_id, provider_id FROM sources
           WHERE mode = 'listen' AND enabled = 1 AND stopped_by_user = 0 AND pace <> 'rest'
           ORDER BY CASE pace WHEN 'fast' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END, created_at, id"#
    )
    .fetch_all(&state.db)
    .await?;
    let loaded = state.skills.load_full();
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let (_, manifest) = skills::find(&loaded, &row.provider_id)?;
            let container = if manifest.is_shared() {
                row.provider_id.clone()
            } else {
                format!("{}|{}", row.provider_id, row.user_id)
            };
            Some(Wanted {
                source_id: row.id,
                container,
            })
        })
        .collect())
}

/// Split what is wanted into what fits and what has to wait: listeners are
/// admitted in order until they would hold more containers than the
/// ceiling allows.
fn admit(wanted: Vec<Wanted>, max_held: i64) -> (Vec<String>, Vec<String>) {
    let mut containers: HashSet<String> = HashSet::new();
    let (mut open, mut waiting) = (Vec::new(), Vec::new());
    for want in wanted {
        if containers.contains(&want.container) || (containers.len() as i64) < max_held {
            containers.insert(want.container);
            open.push(want.source_id);
        } else {
            waiting.push(want.source_id);
        }
    }
    (open, waiting)
}

/// Bring the open listeners in line with what core wants: close what is no
/// longer wanted (and let its container go), open what is. Called from the
/// tick; cheap when nothing changed.
pub async fn supervise(state: &AppState) -> Result<()> {
    let db = &state.db;
    let listeners = &state.proactive.listeners;
    // After a restart nothing is open, whatever the last run wrote down.
    if !listeners.started.swap(true, Ordering::SeqCst) {
        sqlx::query!("UPDATE sources SET listen_state = NULL WHERE listen_state IS NOT NULL")
            .execute(db)
            .await?;
    }
    let wanted = wanted(state).await?;
    let needed = containers_needed(&wanted);
    let ceiling = ceiling(state).await;
    let (open, waiting) = admit(wanted, ceiling);
    listeners.say_ceiling(needed, ceiling, waiting.len());

    // Close what is no longer wanted, and wait until it is closed.
    let to_stop: Vec<(String, Running)> = {
        let mut running = listeners.running.lock().await;
        let ids: Vec<String> = running
            .keys()
            .filter(|id| !open.contains(id))
            .cloned()
            .collect();
        ids.into_iter()
            .filter_map(|id| running.remove(&id).map(|task| (id, task)))
            .collect()
    };
    for (source_id, running) in to_stop {
        let _ = running.stop.send(true);
        if running.task.await.is_err() {
            tracing::error!(source_id, "A listener ended badly");
        }
    }

    // What is wanted but does not fit says so; everything else that is not
    // open says nothing.
    let listen_sources =
        sqlx::query!(r#"SELECT id as "id!", listen_state FROM sources WHERE mode = 'listen'"#)
            .fetch_all(db)
            .await?;
    for source in listen_sources {
        let state_now = if waiting.contains(&source.id) {
            Some(states::WAITING)
        } else if open.contains(&source.id) {
            continue;
        } else {
            None
        };
        if source.listen_state.as_deref() != state_now {
            sqlx::query!(
                "UPDATE sources SET listen_state = ? WHERE id = ?",
                state_now,
                source.id
            )
            .execute(db)
            .await?;
        }
    }

    // Open what is wanted and not open yet.
    let mut running = listeners.running.lock().await;
    for source_id in open {
        if running
            .get(&source_id)
            .is_some_and(|task| !task.task.is_finished())
        {
            continue;
        }
        let (stop, stopped) = stop_signal::channel(false);
        let task = tokio::spawn(listen(state.clone(), source_id.clone(), stopped));
        running.insert(source_id, Running { stop, task });
    }
    Ok(())
}

/// As [`supervise`], a moment from now and from anywhere — also from inside
/// a listener, which cannot wait for itself to be closed.
pub fn supervise_soon(state: &AppState) {
    let state = state.clone();
    let supervising: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
        Box::pin(async move {
            if let Err(error) = supervise(&state).await {
                tracing::error!("Could not bring the listeners in line: {error:#}");
            }
        });
    tokio::spawn(supervising);
}

/// How one attempt to listen ended.
enum Ended {
    /// Core no longer wants this listener.
    Stopped,
    /// The stream broke, or could not be opened. `healthy`: it had been
    /// open for a while or had brought something.
    Broke { code: &'static str, healthy: bool },
}

/// Keep one listener open until it is told to stop.
async fn listen(state: AppState, source_id: String, mut stop: stop_signal::Receiver<bool>) {
    let listeners = state.proactive.listeners.clone();
    let mut failures: u32 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        match listen_once(&state, &source_id, &mut stop).await {
            Ended::Stopped => break,
            Ended::Broke { code, healthy } => {
                failures = if healthy { 1 } else { failures + 1 };
                tracing::info!(
                    source_id,
                    code,
                    failures,
                    "Listening: the stream ended and is opened again after a pause"
                );
                let failed = i64::from(failures);
                // The watcher this stood in for takes over until it is back.
                let _ = sqlx::query!(
                    "UPDATE sources SET listen_state = ?, last_error = ?, failures = ? WHERE id = ?",
                    states::RETRYING,
                    code,
                    failed,
                    source_id
                )
                .execute(&state.db)
                .await;
                tokio::select! {
                    _ = tokio::time::sleep(listeners.pause(failures)) => {}
                    _ = stop.changed() => break,
                }
            }
        }
    }
    tracing::info!(
        source_id,
        "Listening: stopped, nothing asks for it any more"
    );
    let _ = sqlx::query!(
        "UPDATE sources SET listen_state = NULL WHERE id = ? AND listen_state IN ('open', 'retrying')",
        source_id
    )
    .execute(&state.db)
    .await;
}

struct ListenRow {
    user_id: String,
    provider_id: String,
    decl_id: String,
    cursor_json: Option<String>,
}

/// Open the stream once and read it until it ends or core stops listening.
async fn listen_once(
    state: &AppState,
    source_id: &str,
    stop: &mut stop_signal::Receiver<bool>,
) -> Ended {
    let db = &state.db;
    let broke = |code| Ended::Broke {
        code,
        healthy: false,
    };
    let row = match sqlx::query_as!(
        ListenRow,
        "SELECT user_id, provider_id, decl_id, cursor_json FROM sources WHERE id = ? AND mode = 'listen'",
        source_id
    )
    .fetch_optional(db)
    .await
    {
        Ok(Some(row)) => row,
        // The source is gone: nothing to listen for.
        Ok(None) => return Ended::Stopped,
        Err(_) => return broke(errors::TOOL_FAILED),
    };
    let own = match registry::get_source(db, source_id).await {
        Ok(Some(source)) if source.is_watched() => source,
        // Never for something the user stopped.
        Ok(_) => return Ended::Stopped,
        Err(_) => return broke(errors::TOOL_FAILED),
    };
    let Ok(Some(declaration)) = registry::get_declaration(db, &row.provider_id).await else {
        return broke(errors::NO_LONGER_DECLARED);
    };
    let Some(listener) = declaration
        .listeners
        .iter()
        .find(|listener| listener.id == row.decl_id)
    else {
        return broke(errors::NO_LONGER_DECLARED);
    };
    let Some(kind) = declaration
        .signals
        .iter()
        .find(|kind| kind.kind == listener.emits)
        .and_then(CompiledKind::compile)
    else {
        return broke(errors::NO_LONGER_DECLARED);
    };

    let loaded = state.skills.load_full();
    let Some((skill_id, manifest)) = skills::find(&loaded, &row.provider_id) else {
        return broke(errors::NOT_INSTALLED);
    };
    // Never for someone who does not have the skill, whatever the row says.
    if !crate::agents::access::allows(db, skill_id, &row.user_id)
        .await
        .unwrap_or(false)
    {
        return broke(errors::NOT_INSTALLED);
    }
    // Core only ever calls what is declared read-only — checked again here,
    // against the tools as they are loaded now.
    if !manifest
        .tools
        .iter()
        .any(|tool| tool.name == listener.tool && tool.risk.as_deref() == Some(declared::RISK_READ))
    {
        return broke(errors::NO_LONGER_DECLARED);
    }
    // A tool the user (or the admin for everyone) set to Block is not called.
    if matches!(
        tool_policy::get_effective_policy(db, &row.user_id, &manifest.id, &listener.tool).await,
        Ok(Some(ToolPolicy::Block))
    ) {
        return broke(errors::BLOCKED);
    }
    if resolve_credentials(&state.credentials, manifest, &row.user_id)
        .await
        .is_err()
    {
        return broke(errors::NOT_SET_UP);
    }

    // Where the last stream stopped, so this one goes on from there.
    let mut cursor: Map<String, Value> = row
        .cursor_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let args = match declared::render_args(&listener.args, &json!({ "cursor": cursor })) {
        Value::Null => json!({}),
        args => args,
    };
    let manifests: HashMap<String, CapabilityManifest> =
        HashMap::from([(manifest.id.clone(), manifest.clone())]);
    let opening = state.capabilities.open_listener(
        &manifests,
        &manifest.id,
        &listener.tool,
        args,
        &row.user_id,
        skill_id,
        &state.credentials,
        db,
    );
    let mut open = tokio::select! {
        opened = tokio::time::timeout(OPEN_TIMEOUT, opening) => match opened {
            Ok(Ok(open)) => open,
            Ok(Err(error)) => {
                // The error may quote what the tool said: logged without it.
                tracing::warn!(source_id, "A listener could not be opened ({} chars)", error.to_string().len());
                return broke(errors::TOOL_FAILED);
            }
            Err(_) => return broke(errors::TOOL_FAILED),
        },
        _ = stop.changed() => return Ended::Stopped,
    };

    tracing::info!(
        source_id,
        user_id = %row.user_id,
        provider = %row.provider_id,
        listener = %row.decl_id,
        "Listening: the stream is open"
    );
    let opened_at = Instant::now();
    let mut brought_something = false;
    let ok_at = to_rfc3339_utc(Utc::now());
    let _ = sqlx::query!(
        "UPDATE sources SET listen_state = ?, last_error = NULL, failures = 0, last_ok_at = ? WHERE id = ?",
        states::OPEN,
        ok_at,
        source_id
    )
    .execute(db)
    .await;

    // What the stream brings belongs to the thing that is watched. When the
    // listener stands in for a watcher that is the watcher's source — one
    // place for the user's veto and "only on my machine" — and the watcher
    // looks once now, for whatever happened while nobody listened.
    let stands_in_for = match &listener.instead_of {
        Some(watcher_id) => {
            registry::declared_source_id(db, &row.user_id, &row.provider_id, watcher_id)
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    if let Some(watcher_source) = stands_in_for.clone() {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = watch::poll(&state, &watcher_source, Utc::now()).await {
                tracing::error!(source_id = %watcher_source, "The catch-up look could not be recorded: {error:#}");
            }
        });
    }

    let ended = loop {
        tokio::select! {
            _ = stop.changed() => break Ended::Stopped,
            next = open.chunks.next() => match next {
                Some(Ok(chunk)) => {
                    // The skill says the person's link is gone: the stream is
                    // let go and not opened again until they link it again.
                    // (Only a capability with a connect step has one.)
                    let notice = crate::providers::connection::has_link(state, &manifest.id)
                        .then(|| crate::providers::connection::notice_in_text(&chunk))
                        .flatten();
                    if let Some(notice) = notice {
                        if let Err(error) = crate::providers::connection::ended(
                            state,
                            &row.user_id,
                            &manifest.id,
                            &notice,
                        )
                        .await
                        {
                            tracing::error!(source_id, "Could not write down that a link ended: {error:#}");
                        }
                        break Ended::Stopped;
                    }
                    let now = Utc::now();
                    match take_chunk(db, &own, stands_in_for.as_deref(), listener, &kind, &chunk, &mut cursor, now).await {
                        Ok(new) => {
                            // How much came, never what: an empty chunk
                            // (the first one usually is) says nothing.
                            if new > 0 {
                                tracing::info!(
                                    source_id,
                                    provider = %row.provider_id,
                                    listener = %row.decl_id,
                                    kind = %listener.emits,
                                    new,
                                    "Listening: something new arrived"
                                );
                            }
                            brought_something |= new > 0;
                        }
                        Err(error) => {
                            tracing::error!(source_id, "A listener's chunk could not be taken: {error:#}");
                        }
                    }
                }
                Some(Err(_)) | None => {
                    break Ended::Broke {
                        code: ended::STREAM_ENDED,
                        healthy: brought_something || opened_at.elapsed() >= HEALTHY_AFTER,
                    };
                }
            },
        }
    };
    // The stream is let go first, then the container.
    drop(open.chunks);
    state.capabilities.close_listener(&open.container).await;
    ended
}

/// Take one chunk: every item goes down the one ingest path, then the
/// position is remembered. Returns how many new signals it brought.
///
/// The position is written after the items, so a chunk that was cut off is
/// simply sent again by the skill and its items are recognised.
async fn take_chunk(
    db: &SqlitePool,
    own: &Source,
    stands_in_for: Option<&str>,
    listener: &Listener,
    kind: &CompiledKind,
    chunk: &str,
    cursor: &mut Map<String, Value>,
    now: DateTime<Utc>,
) -> Result<usize> {
    let Ok(value) = serde_json::from_str::<Value>(chunk) else {
        // Not something this contract reads; the stream stays open.
        sqlx::query!(
            "UPDATE sources SET last_error = ? WHERE id = ?",
            errors::BAD_RESULT,
            own.id
        )
        .execute(db)
        .await?;
        return Ok(0);
    };
    let items = Path::parse(listener.items.as_deref().unwrap_or("$.items"))
        .ok()
        .and_then(|path| path.first(&value).and_then(Value::as_array).cloned())
        .unwrap_or_default();

    // The source is read again for every chunk: the user may have stopped
    // it or marked it "only on my machine" since the stream was opened.
    let own_now = registry::get_source(db, &own.id).await?;
    let target = match stands_in_for {
        Some(watcher_source) => registry::get_source(db, watcher_source).await?,
        None => own_now.clone(),
    };
    let (Some(own_now), Some(mut target)) = (own_now, target) else {
        return Ok(0);
    };
    if own_now.sensitivity == "private" {
        target.sensitivity = "private".to_string();
    }
    let tz = crate::proactive::user_time_zone(db, &target.user_id).await;
    let mut new = 0;
    for item in items.iter().take(MAX_ITEMS_PER_BATCH) {
        if let ingest::ItemOutcome::New { .. } =
            // A listener reports what happens while it listens, so every
            // item is news: there is no first look to take stock with. (A
            // listener that is opened without a position starts at "now" —
            // that is its side of the contract.)
            ingest::ingest_item(db, &target, kind, item, tz, now, ingest::Look::Later)
                    .await?
        {
            new += 1;
        }
    }

    for (name, path) in &listener.cursor {
        if let Some(found) = Path::parse(path)
            .ok()
            .and_then(|path| path.first(&value).cloned())
        {
            cursor.insert(name.clone(), found);
        }
    }
    let cursor_json = Value::Object(cursor.clone()).to_string();
    let ok_at = to_rfc3339_utc(now);
    sqlx::query!(
        "UPDATE sources SET cursor_json = ?, last_ok_at = ?, last_error = NULL WHERE id = ?",
        cursor_json,
        ok_at,
        own.id
    )
    .execute(db)
    .await?;
    Ok(new)
}

/// Make sure every listener a set-up skill declared has a source for every
/// user who set the skill up, and that each knows which watcher it stands in
/// for. Called from `watch::reconcile`, which also removes the sources of
/// entries that are no longer declared.
pub async fn ensure_sources(
    db: &SqlitePool,
    user_id: &str,
    language: &str,
    provider_id: &str,
    listeners: &[Listener],
) -> Result<()> {
    for listener in listeners {
        let source = registry::ensure_declared_source(
            db,
            user_id,
            provider_id,
            &listener.id,
            "listen",
            listener.label.for_language(language),
        )
        .await?;
        let config = json!({ "instead_of": listener.instead_of }).to_string();
        sqlx::query!(
            "UPDATE sources SET config_json = ? WHERE id = ? AND config_json <> ?",
            config,
            source.id,
            config
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
