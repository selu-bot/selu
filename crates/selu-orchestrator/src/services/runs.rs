//! Runs: the one way a turn starts.
//!
//! Whoever wants the assistant to do something — the chat in an app, a
//! schedule, the Selu looking around on its own — asks here. A run is
//! recorded in `conversation_runs` before the turn begins and is closed when
//! it ends, so there is one durable account of everything the assistant did
//! and why.
//!
//! [`open_run`] records it; [`Run::drive`] sees a run with one turn through.
//! A caller that takes several turns within one run (a proactive look) uses
//! [`Run::turn`] and [`Run::set_status`] instead.

use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::agents::artifacts::ArtifactRef;
use crate::agents::engine::{
    ChannelKind, InboundAttachmentInput, TurnOutput, TurnParams, noop_sender, run_turn,
};
use crate::agents::noticed::RunTrail;
use crate::llm::meanwhile::{Meanwhile, Said};
use crate::llm::tool_loop::{LoopEvent, StopSignal};
use crate::proactive::tools::ProactiveTurn;
use crate::services::conversations::{ConversationMessage, ConversationRun};
use crate::state::AppState;

/// The stable code clients get when a turn fails; details stay in the log.
const AGENT_FAILED: &str = "conversation.agent_failed";

/// Why a run started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunTrigger {
    /// Somebody wrote to the assistant, in the web or the app.
    UserMessage,
    /// Something a source reported was passed on for a closer look.
    Signal,
    /// A moment the Selu had planned to look again arrived.
    Wakeup,
    /// One of the day's briefing moments arrived.
    Digest,
    /// The user used an action on a card.
    CardAction,
    /// A device reported what became of something it was asked to do after
    /// the run that asked had ended.
    DeviceResult,
    /// The user allowed something after the run that asked had ended; it
    /// was carried out, and this run follows up on what became of it.
    Approval,
}

impl RunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserMessage => "user_message",
            Self::Signal => "signal",
            Self::Wakeup => "wakeup",
            Self::Digest => "digest",
            Self::CardAction => "card_action",
            Self::DeviceResult => "device_result",
            Self::Approval => "approval",
        }
    }
}

/// What kind of turn the run takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMode {
    /// The assistant answers a message.
    Chat,
    /// Nobody wrote: the Selu looks at these signals and decides on its own
    /// whether there is something to say.
    Proactive { signal_ids: Vec<String> },
}

impl RunMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Proactive { .. } => "proactive",
        }
    }
}

/// Who can see the run while it happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunWatch {
    /// Somebody follows the run in an app: everything the engine reports is
    /// journaled as conversation events, approvals are asked for inline, and
    /// when it is over — or stops to ask — the user's phones are told,
    /// unless somebody has the conversation on screen.
    Live,
    /// Nothing is journaled. For threads no app shows.
    Silent,
}

/// Where a run stands. The states a run can be put in from here; a restart
/// additionally marks unfinished runs `interrupted` (see
/// `services::conversation_recovery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Queued,
    Running,
    WaitingForApproval,
    Completed,
    Failed,
    /// Somebody said stop; the run is winding down.
    Cancelling,
    /// The run was stopped before it was done.
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What the turn is given.
#[derive(Default)]
pub struct RunInput {
    /// The message, exactly as it was written.
    pub text: String,
    pub attachments: Vec<InboundAttachmentInput>,
    /// Where the user is, already put into words, when the sender knows.
    pub location_context: Option<String>,
    /// The id the sending app gave its message. It becomes the id of the
    /// stored user message and makes a repeated send recognisable.
    pub client_message_id: Option<String>,
    /// The text is an instruction rather than something the user wrote in
    /// this conversation, and is not stored as their message.
    pub skip_user_persist: bool,
    /// What only some callers set: another model, a spoken message.
    pub extras: crate::agents::engine::TurnExtras,
}

impl RunInput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// Everything needed to start a run.
pub struct RunRequest {
    pub user_id: String,
    pub thread_id: String,
    /// The pipe the thread lives on.
    pub pipe_id: String,
    pub trigger: RunTrigger,
    /// What exactly set it off (a schedule, a signal), when there is one.
    pub trigger_ref: Option<String>,
    pub mode: RunMode,
    pub input: RunInput,
    /// How a tool that has to ask first can reach the user.
    pub channel_kind: ChannelKind,
    pub watch: RunWatch,
}

/// A run that has been recorded and not yet finished.
pub struct Run {
    pub id: String,
    pub user_id: String,
    pub thread_id: String,
    pub pipe_id: String,
    /// The key the row is stored under: the sending app's message id, or one
    /// made up for runs no app sent.
    client_message_id: String,
    created_at: String,
    watch: RunWatch,
    channel_kind: ChannelKind,
    /// Present for a proactive run: what its turns decide is collected here.
    proactive: Option<ProactiveTurn>,
    /// What core knows about the run across its turns: where a note it
    /// writes was seen, and whether it has read source content.
    trail: RunTrail,
    /// How the run is told to stop.
    stop: StopSignal,
    stops: RunStops,
    /// Where what the person writes while the run works waits for it.
    meanwhile: Meanwhile,
    listening: RunsListening,
}

impl Drop for Run {
    fn drop(&mut self) {
        // Nothing can be stopped once nobody drives it any more, and
        // nothing can be handed to it.
        self.stops.remove(&self.id);
        self.listening.remove(&self.thread_id, &self.id);
    }
}

/// The chat turns that take what the person writes meanwhile, by
/// conversation: the run's id and where it listens.
#[derive(Clone, Default)]
pub struct RunsListening(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, (String, Meanwhile)>>>,
);

impl RunsListening {
    fn map(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, (String, Meanwhile)>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn add(&self, thread_id: &str, run_id: &str, meanwhile: Meanwhile) {
        self.map()
            .insert(thread_id.to_string(), (run_id.to_string(), meanwhile));
    }

    fn remove(&self, thread_id: &str, run_id: &str) {
        let mut map = self.map();
        if map.get(thread_id).is_some_and(|(id, _)| id == run_id) {
            map.remove(thread_id);
        }
    }

    fn of(&self, thread_id: &str) -> Option<(String, Meanwhile)> {
        self.map().get(thread_id).cloned()
    }
}

/// The runs that can be told to stop right now, by id.
#[derive(Clone, Default)]
pub struct RunStops(
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, StopSignal>>>,
);

impl RunStops {
    fn map(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, StopSignal>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn add(&self, run_id: &str, stop: StopSignal) {
        self.map().insert(run_id.to_string(), stop);
    }

    fn remove(&self, run_id: &str) {
        self.map().remove(run_id);
    }

    fn get(&self, run_id: &str) -> Option<StopSignal> {
        self.map().get(run_id).cloned()
    }
}

/// Tell the runs of a conversation that are under way to stop. Returns the
/// ids of the runs that were told. A model that is writing is cut off; a
/// tool that is already running finishes, and what it did stays done.
pub async fn stop_runs(state: &AppState, user_id: &str, thread_id: &str) -> Result<Vec<String>> {
    let active: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM conversation_runs
         WHERE thread_id = ? AND user_id = ?
           AND status IN ('queued','running','waiting_for_approval')",
    )
    .bind(thread_id)
    .bind(user_id)
    .fetch_all(&state.db)
    .await
    .context("read the runs to stop")?;
    let mut told = Vec::new();
    for run_id in active {
        let Some(stop) = state.run_stops.get(&run_id) else {
            continue;
        };
        // Only a run that is still under way is put into "cancelling":
        // one that ended in the meantime keeps how it ended.
        let still_running = sqlx::query(
            "UPDATE conversation_runs SET status = 'cancelling'
             WHERE id = ? AND status IN ('queued','running','waiting_for_approval')",
        )
        .bind(&run_id)
        .execute(&state.db)
        .await
        .context("mark the run as stopping")?
        .rows_affected()
            == 1;
        if !still_running {
            continue;
        }
        publish_status(
            state,
            user_id,
            thread_id,
            &run_id,
            RunStatus::Cancelling,
            None,
        )
        .await?;
        stop.stop();
        told.push(run_id);
    }
    Ok(told)
}

/// Wait until no run of the conversation is under way any more, at most
/// `patience`. Returns whether the conversation is free.
pub async fn wait_until_free(state: &AppState, thread_id: &str, patience: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + patience;
    loop {
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM conversation_runs WHERE thread_id = ?
             AND status IN ('queued','running','waiting_for_approval','cancelling')",
        )
        .bind(thread_id)
        .fetch_one(&state.db)
        .await
        .unwrap_or(1);
        if active == 0 {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// Drive the run that answers what was written meanwhile, on its own.
fn drive_next(state: AppState, run: Run, input: RunInput) {
    tokio::spawn(async move {
        // The run records how it ended, and the apps follow it there.
        let _ = run.drive(&state, input).await;
    });
}

/// What the person is told when the Selu stopped because they said so:
/// that it stopped, and what it had done until then — that happened.
pub async fn stopped_line(state: &AppState, user_id: &str, run_id: &str, language: &str) -> String {
    let done = sqlx::query_scalar!(
        "SELECT summary FROM activity_log
         WHERE user_id = ? AND run_id = ? AND kind = 'did' ORDER BY created_at",
        user_id,
        run_id
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let german = language == "de";
    if done.is_empty() {
        return if german {
            "Okay, ich habe aufgehört. Es war noch nichts erledigt."
        } else {
            "Okay, I've stopped. Nothing had been done yet."
        }
        .to_string();
    }
    format!(
        "{} {}",
        if german {
            "Okay, ich habe aufgehört. Das war schon erledigt:"
        } else {
            "Okay, I've stopped. This was already done:"
        },
        done.join(" ")
    )
}

/// A message the person sends while their Selu is at work in the
/// conversation.
pub struct SaidNow {
    pub text: String,
    pub attachments: Vec<InboundAttachmentInput>,
    /// The id the sending app gave the message.
    pub client_message_id: String,
    pub about_card: Option<crate::agents::engine::AboutCard>,
}

/// What became of a message sent while a run was under way.
pub enum SaidMeanwhile {
    /// It is stored and shown, and the running turn has it: it takes it
    /// before its next step, or the turn after it begins with it. The run
    /// is the one that was told.
    Heard(ConversationRun),
    /// Nothing is under way any more: the message starts a turn as usual.
    Free(SaidNow),
    /// Something that takes no messages is still under way.
    Busy,
}

/// Hand a message to the turn that is running in the conversation. The
/// message is stored and shown at once, in order; the turn gets it at its
/// next safe point. A message that only says stop ends the work the way
/// the stop control does.
///
/// A run that is just ending, or one that takes no messages (a command, a
/// spoken exchange with a voice model), is waited for at most `patience`.
pub async fn say_meanwhile(
    state: &AppState,
    user_id: &str,
    thread_id: &str,
    pipe_id: &str,
    said: SaidNow,
    patience: Duration,
) -> Result<SaidMeanwhile> {
    let deadline = tokio::time::Instant::now() + patience;
    loop {
        let listening = state.runs_listening.of(thread_id);
        if let Some((run_id, meanwhile)) = listening
            && let Some(hold) = meanwhile.hold()
        {
            // The turn waits for this message from here on, even when it
            // ends meanwhile: stored first, then handed over.
            let stops =
                said.attachments.is_empty() && crate::voice::consent::ends_the_work(&said.text);
            let stored = crate::agents::engine::store_said_meanwhile(
                state,
                pipe_id,
                user_id,
                thread_id,
                &said.text,
                said.attachments,
                said.client_message_id,
                said.about_card.as_ref(),
            )
            .await?;
            let message = persisted_user_message(
                stored.said.id.clone(),
                said.text,
                stored.created_at,
                stored.attachments,
                said.about_card,
            );
            state
                .conversation_events
                .publish(
                    &state.db,
                    user_id,
                    thread_id,
                    Some(&run_id),
                    "message.created",
                    Some(&message.id),
                    serde_json::json!({ "message": message }),
                )
                .await?;
            hold.give(Said {
                stops,
                ..stored.said
            });
            tracing::info!(run_id = %run_id, stops, "A message was sent while the turn runs");
            if stops {
                stop_runs(state, user_id, thread_id).await?;
            }
            let run = run_record(state, &run_id)
                .await?
                .context("the run that was told is not recorded")?;
            return Ok(SaidMeanwhile::Heard(run));
        }
        if wait_until_free(state, thread_id, Duration::ZERO).await {
            return Ok(SaidMeanwhile::Free(said));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(SaidMeanwhile::Busy);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// A run as clients are shown it, by id.
pub async fn run_record(state: &AppState, run_id: &str) -> Result<Option<ConversationRun>> {
    let row = sqlx::query!(
        r#"SELECT id AS "id!", client_message_id, status, error_code, created_at, started_at, completed_at
           FROM conversation_runs WHERE id = ?"#,
        run_id
    )
    .fetch_optional(&state.db)
    .await
    .context("read the run")?;
    row.map(|row| {
        ConversationRun {
            id: row.id,
            client_message_id: row.client_message_id,
            status: row.status,
            error_code: row.error_code,
            created_at: row.created_at,
            started_at: row.started_at,
            completed_at: row.completed_at,
        }
        .canonicalized()
    })
    .transpose()
}

/// The row key of a run no app sent a message for.
fn run_key(trigger: RunTrigger, mode: &RunMode, run_id: &str) -> String {
    let prefix = match mode {
        RunMode::Proactive { .. } => "proactive",
        RunMode::Chat => trigger.as_str(),
    };
    format!("{prefix}:{run_id}")
}

/// The terminal status and error code a finished turn gives its run.
fn outcome_status<T>(result: &Result<T>) -> (RunStatus, Option<&'static str>) {
    match result {
        Ok(_) => (RunStatus::Completed, None),
        Err(_) => (RunStatus::Failed, Some(AGENT_FAILED)),
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Record a run as queued, and tell whoever watches that it exists. The
/// caller then drives it.
pub async fn open_run(state: &AppState, request: &RunRequest) -> Result<Run> {
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let client_message_id = request
        .input
        .client_message_id
        .clone()
        .unwrap_or_else(|| run_key(request.trigger, &request.mode, &id));
    let trigger = request.trigger.as_str();
    let mode = request.mode.as_str();

    let mut tx = state.db.begin().await.context("begin recording a run")?;
    // A run is what starts a conversation that was only a draft so far.
    sqlx::query!(
        "UPDATE threads SET started_at = COALESCE(started_at, ?) WHERE id = ? AND user_id = ?",
        created_at,
        request.thread_id,
        request.user_id
    )
    .execute(&mut *tx)
    .await
    .context("mark the conversation as started")?;
    sqlx::query!(
        r#"INSERT INTO conversation_runs
           (id, thread_id, user_id, client_message_id, status, created_at, "trigger", trigger_ref, mode)
           VALUES (?, ?, ?, ?, 'queued', ?, ?, ?, ?)"#,
        id,
        request.thread_id,
        request.user_id,
        client_message_id,
        created_at,
        trigger,
        request.trigger_ref,
        mode
    )
    .execute(&mut *tx)
    .await
    .context("record the run")?;
    tx.commit().await.context("commit the recorded run")?;

    let trail = match &request.mode {
        RunMode::Chat => RunTrail::chat(id.clone()),
        RunMode::Proactive { signal_ids } => RunTrail::proactive(id.clone(), signal_ids.clone()),
    };
    // What a provider reported is source content from the first turn on.
    // When that cannot be looked up, the run counts as having read some.
    if let Err(error) = trail.begin(&state.db).await {
        tracing::error!(run_id = %id, "Could not see what the run is shown: {error:#}");
        trail.read_source_content(&state.db).await;
    }
    let stop = request.input.extras.stop.clone();
    state.run_stops.add(&id, stop.clone());
    let run = Run {
        trail,
        stop,
        stops: state.run_stops.clone(),
        meanwhile: request.input.extras.meanwhile.clone(),
        listening: state.runs_listening.clone(),
        proactive: match &request.mode {
            RunMode::Chat => None,
            RunMode::Proactive { signal_ids } => {
                Some(ProactiveTurn::new(id.clone(), signal_ids.clone()))
            }
        },
        id,
        user_id: request.user_id.clone(),
        thread_id: request.thread_id.clone(),
        pipe_id: request.pipe_id.clone(),
        client_message_id,
        created_at,
        watch: request.watch,
        channel_kind: request.channel_kind.clone(),
    };
    if run.watch != RunWatch::Silent {
        run.publish(
            state,
            "run.created",
            &run.id,
            serde_json::json!({ "run": run.record() }),
        )
        .await?;
    }

    // A text-only message has no artifact persistence dependency and keeps
    // the immediate event timing older clients expect. Messages with photos
    // are announced by the engine once their stable artifact references are
    // durable.
    if run.watch == RunWatch::Live
        && request.input.attachments.is_empty()
        && !request.input.skip_user_persist
    {
        if let Some(message_id) = &request.input.client_message_id {
            let about = request.input.extras.about_card.as_ref();
            let message = ConversationMessage {
                id: message_id.clone(),
                role: "user".to_owned(),
                content: request.input.text.clone(),
                created_at: run.created_at.clone(),
                tool_calls: None,
                tool_call_id: None,
                attachments: None,
                compacted: false,
                card_id: None,
                spoken: false,
                about_card_id: about.map(|about| about.id.clone()),
                about_card_title: about.map(|about| about.title.clone()),
                paused: false,
                failed: false,
            };
            run.publish(
                state,
                "message.created",
                message_id,
                serde_json::json!({ "message": message }),
            )
            .await?;
        }
    }
    Ok(run)
}

/// Record the run of one spoken exchange in which the voice model itself
/// uses tools (see `voice::session`): there is no turn to drive, the voice
/// session carries the calls out and closes the run when the exchange is
/// over. Returns the run's id; it is already running.
pub async fn open_voice_exchange(
    state: &AppState,
    user_id: &str,
    thread_id: &str,
) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let client_message_id = format!("voice:{id}");
    let trigger = RunTrigger::UserMessage.as_str();
    sqlx::query!(
        r#"INSERT INTO conversation_runs
           (id, thread_id, user_id, client_message_id, status, created_at, "trigger", mode)
           VALUES (?, ?, ?, ?, 'queued', ?, ?, 'chat')"#,
        id,
        thread_id,
        user_id,
        client_message_id,
        created_at,
        trigger
    )
    .execute(&state.db)
    .await
    .context("record the spoken exchange")?;
    let record = ConversationRun {
        id: id.clone(),
        client_message_id,
        status: RunStatus::Queued.as_str().to_owned(),
        error_code: None,
        created_at,
        started_at: None,
        completed_at: None,
    };
    state
        .conversation_events
        .publish(
            &state.db,
            user_id,
            thread_id,
            Some(&id),
            "run.created",
            Some(&id),
            serde_json::json!({ "run": record }),
        )
        .await?;
    set_run_status(state, user_id, thread_id, &id, RunStatus::Running, None).await?;
    Ok(id)
}

/// Put a run that somebody watches into a new status and journal it. For
/// callers that only hold the run's ids (an approval decision arriving over
/// the API); everything else uses [`Run::set_status`].
pub async fn set_run_status(
    state: &AppState,
    user_id: &str,
    thread_id: &str,
    run_id: &str,
    status: RunStatus,
    error_code: Option<&str>,
) -> Result<()> {
    write_status(state, run_id, status, error_code).await?;
    publish_status(state, user_id, thread_id, run_id, status, error_code).await
}

async fn write_status(
    state: &AppState,
    run_id: &str,
    status: RunStatus,
    error_code: Option<&str>,
) -> Result<()> {
    let now = now_rfc3339();
    let status = status.as_str();
    sqlx::query!(
        "UPDATE conversation_runs
         SET status = ?, error_code = ?,
             started_at = CASE WHEN ? = 'running' THEN COALESCE(started_at, ?) ELSE started_at END,
             completed_at = CASE WHEN ? IN ('completed','failed','cancelled','interrupted') THEN ? ELSE completed_at END
         WHERE id = ?",
        status,
        error_code,
        status,
        now,
        status,
        now,
        run_id
    )
    .execute(&state.db)
    .await
    .context("update the run's status")?;
    Ok(())
}

async fn publish_status(
    state: &AppState,
    user_id: &str,
    thread_id: &str,
    run_id: &str,
    status: RunStatus,
    error_code: Option<&str>,
) -> Result<()> {
    state
        .conversation_events
        .publish(
            &state.db,
            user_id,
            thread_id,
            Some(run_id),
            "run.updated",
            Some(run_id),
            serde_json::json!({
                "run_id": run_id, "status": status.as_str(), "error_code": error_code,
            }),
        )
        .await?;
    Ok(())
}

impl Run {
    /// The run as clients are shown it.
    pub fn record(&self) -> ConversationRun {
        ConversationRun {
            id: self.id.clone(),
            client_message_id: self.client_message_id.clone(),
            status: RunStatus::Queued.as_str().to_owned(),
            error_code: None,
            created_at: self.created_at.clone(),
            started_at: None,
            completed_at: None,
        }
    }

    /// The key the run is stored under: the sending app's message id when
    /// an app sent one.
    pub fn client_message_id(&self) -> &str {
        &self.client_message_id
    }

    /// What a proactive run's turns have decided so far.
    pub fn proactive(&self) -> Option<&ProactiveTurn> {
        self.proactive.as_ref()
    }

    /// Journal an event of this run.
    pub async fn publish(
        &self,
        state: &AppState,
        event_type: &str,
        entity_id: &str,
        payload: serde_json::Value,
    ) -> Result<()> {
        state
            .conversation_events
            .publish(
                &state.db,
                &self.user_id,
                &self.thread_id,
                Some(&self.id),
                event_type,
                Some(entity_id),
                payload,
            )
            .await?;
        Ok(())
    }

    /// Put the run into a new status; whoever watches is told.
    pub async fn set_status(
        &self,
        state: &AppState,
        status: RunStatus,
        error_code: Option<&str>,
    ) -> Result<()> {
        write_status(state, &self.id, status, error_code).await?;
        if self.watch == RunWatch::Silent {
            return Ok(());
        }
        publish_status(
            state,
            &self.user_id,
            &self.thread_id,
            &self.id,
            status,
            error_code,
        )
        .await
    }

    /// See the run through with one turn: running, the turn, then completed
    /// or failed.
    pub async fn drive(self, state: &AppState, input: RunInput) -> Result<TurnOutput> {
        let live = self.watch == RunWatch::Live;
        // A turn somebody follows takes what they write while it works. A
        // look the Selu takes on its own has nobody writing to it.
        if live && self.proactive.is_none() {
            self.meanwhile.listen();
            state
                .runs_listening
                .add(&self.thread_id, &self.id, self.meanwhile.clone());
        }
        self.set_status(state, RunStatus::Running, None)
            .await
            .context("start the run")?;
        let result = self.turn(state, input).await;
        // What the person wrote and the turn did not take any more.
        let unheard = self.meanwhile.close().await;
        if let (true, Err(error)) = (live, &result) {
            // Nobody else hears about it: the app only gets a stable code.
            tracing::error!(run_id = %self.id, "Conversation run failed: {error:#}");
        }
        let stopped = matches!(&result, Ok(output) if output.stopped);
        if matches!(&result, Ok(output) if output.paused) {
            // It completed with an answer that says how far it got; the
            // person's next message continues it.
            tracing::info!(run_id = %self.id, "Conversation run ended before its task was done; its work waits to be continued");
        }
        let (status, error_code) = if stopped {
            (RunStatus::Cancelled, None)
        } else {
            outcome_status(&result)
        };
        if stopped && unheard.told_to_stop {
            // The person wrote stop: they are answered that it stopped.
            self.say_it_stopped(state).await;
        }
        // What was written too late for this turn starts the next one by
        // itself. That run exists before this one is over, so that the
        // conversation is never free in between and nothing overtakes it.
        // After the stop control the person has stopped all of it; after a
        // written stop, what they wrote next goes on.
        let next = if unheard.left.is_empty() || (stopped && !unheard.told_to_stop) {
            None
        } else {
            match self.open_next(state, unheard.left).await {
                Ok(next) => Some(next),
                Err(error) => {
                    tracing::error!(run_id = %self.id, "Could not start the turn for what was written meanwhile: {error:#}");
                    None
                }
            }
        };
        // Who has the conversation on screen from here on sees how it ended.
        let ending = std::time::Instant::now();
        if let Err(error) = self.set_status(state, status, error_code).await {
            tracing::error!(run_id = %self.id, "Could not finish conversation run: {error:#}");
        }
        // Whoever stopped it knows; nobody is told on their phone.
        if live && !stopped {
            // Whoever asked and is not looking any more hears of it on
            // their phone: the answer, or that it did not work.
            crate::notifications::answer::run_ended(
                state,
                &self.user_id,
                &self.pipe_id,
                &self.thread_id,
                &self.id,
                result
                    .as_ref()
                    .ok()
                    .map(|output| output.reply_text.as_str()),
                ending,
            );
        }
        if let Some((next, input)) = next {
            drive_next(state.clone(), next, input);
        }
        result
    }

    /// Record the run that answers what the person wrote too late for this
    /// one. The messages are stored and shown already.
    async fn open_next(&self, state: &AppState, unanswered: Vec<Said>) -> Result<(Run, RunInput)> {
        tracing::info!(
            run_id = %self.id,
            messages = unanswered.len(),
            "The turn ended before it took what the person wrote meanwhile; it starts the next one"
        );
        let request = RunRequest {
            user_id: self.user_id.clone(),
            thread_id: self.thread_id.clone(),
            pipe_id: self.pipe_id.clone(),
            trigger: RunTrigger::UserMessage,
            trigger_ref: None,
            mode: RunMode::Chat,
            input: RunInput {
                // The words, for what is learned from the exchange; the
                // model reads them as `unanswered` gives them.
                text: crate::llm::meanwhile::words(&unanswered),
                // The run is known by the first of the messages it answers.
                client_message_id: unanswered.first().map(|said| said.id.clone()),
                skip_user_persist: true,
                extras: crate::agents::engine::TurnExtras {
                    unanswered,
                    ..Default::default()
                },
                ..RunInput::default()
            },
            channel_kind: self.channel_kind.clone(),
            watch: RunWatch::Live,
        };
        let run = open_run(state, &request).await?;
        Ok((run, request.input))
    }

    /// Answer a written stop: that it stopped, and what was done until then.
    async fn say_it_stopped(&self, state: &AppState) {
        let language = crate::i18n::user_language(&state.db, &self.user_id).await;
        let line = stopped_line(state, &self.user_id, &self.id, &language).await;
        let id = Uuid::new_v4().to_string();
        let created_at = chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S%.3f")
            .to_string();
        if let Err(error) = sqlx::query!(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, 'assistant', ?, ?)",
            id,
            self.pipe_id,
            self.thread_id,
            line,
            created_at
        )
        .execute(&state.db)
        .await
        {
            tracing::error!(run_id = %self.id, "Could not store the answer to a written stop: {error:#}");
            return;
        }
        let message = ConversationMessage {
            role: "assistant".to_owned(),
            ..persisted_user_message(id.clone(), line, created_at, Vec::new(), None)
        };
        if let Err(error) = self
            .publish(
                state,
                "message.created",
                &id,
                serde_json::json!({ "message": message }),
            )
            .await
        {
            tracing::warn!(run_id = %self.id, "Could not publish the answer to a written stop: {error:#}");
        }
    }

    /// Take one turn within the run. The run's status is the caller's to
    /// set; [`Run::drive`] does both.
    pub async fn turn(&self, state: &AppState, input: RunInput) -> Result<TurnOutput> {
        let params = TurnParams {
            pipe_id: self.pipe_id.clone(),
            user_id: self.user_id.clone(),
            message: input.text,
            thread_id: self.thread_id.clone(),
            channel_kind: self.channel_kind.clone(),
            skip_user_persist: input.skip_user_persist,
            client_message_id: input.client_message_id,
            // Streaming keeps tool calls quick; a proactive look has nobody
            // to stream to and nothing to hurry for.
            enable_streaming: self.proactive.is_none(),
            inbound_attachments: input.attachments,
            location_context: input.location_context,
            proactive: self.proactive.clone(),
            run_id: Some(self.id.clone()),
            trail: self.trail.clone(),
            extras: crate::agents::engine::TurnExtras {
                stop: self.stop.clone(),
                meanwhile: self.meanwhile.clone(),
                ..input.extras
            },
        };
        if self.watch != RunWatch::Live {
            let output = run_turn(state, params, noop_sender()).await;
            self.ask_on_a_card(state).await;
            return output;
        }

        let (sender, mut receiver) = mpsc::channel::<LoopEvent>(128);
        let turn = run_turn(state, params, sender);
        tokio::pin!(turn);
        let mut result: Option<Result<TurnOutput>> = None;
        loop {
            tokio::select! {
                finished = &mut turn, if result.is_none() => result = Some(finished),
                event = receiver.recv() => match event {
                    Some(event) => self.journal_engine_event(state, event).await,
                    // Every sender (the turn and its stream forwarder) has been
                    // dropped, so the trailing `Done`/artifact events buffered
                    // before the turn returned have all been published.
                    None => break,
                },
                _ = tokio::time::sleep(Duration::from_secs(10)), if result.is_some() => {
                    tracing::warn!(run_id = %self.id, "Engine stream stayed open after the turn finished; closing run");
                    break;
                }
            }
        }
        match result {
            Some(result) => result,
            // The stream can only close once the turn has dropped its sender.
            None => turn.await,
        }
    }

    /// A run nobody watches does not wait for an answer: what its turn
    /// stored for the user's yes goes on one card.
    async fn ask_on_a_card(&self, state: &AppState) {
        if !matches!(self.channel_kind, ChannelKind::NonInteractive) {
            return;
        }
        let signal_ids: &[String] = self
            .proactive
            .as_ref()
            .map_or(&[], |turn| turn.signal_ids.as_slice());
        if let Err(error) =
            crate::services::approvals::card_for_run(state, &self.user_id, &self.id, signal_ids)
                .await
        {
            tracing::error!(run_id = %self.id, "Could not ask on a card: {error:#}");
        }
    }

    /// Journal what the engine reports while somebody watches.
    async fn journal_engine_event(&self, state: &AppState, event: LoopEvent) {
        let run_id = self.id.as_str();
        let (event_type, entity_id, payload) = match event {
            LoopEvent::UserMessagePersisted {
                id,
                content,
                created_at,
                attachments,
                about_card,
            } => {
                let entity_id = id.clone();
                let message =
                    persisted_user_message(id, content, created_at, attachments, about_card);
                (
                    "message.created",
                    entity_id,
                    serde_json::json!({ "message": message }),
                )
            }
            LoopEvent::Token(text) => (
                "message.text_delta",
                run_id.to_owned(),
                serde_json::json!({ "text": text }),
            ),
            LoopEvent::AssistantPartFinished => (
                "message.part_finished",
                run_id.to_owned(),
                serde_json::json!({}),
            ),
            LoopEvent::CapabilityStatus(label) => (
                "run.progress",
                run_id.to_owned(),
                serde_json::json!({ "label": label }),
            ),
            LoopEvent::Artifacts(artifacts) => (
                "message.artifacts",
                run_id.to_owned(),
                serde_json::json!({ "artifacts": artifacts }),
            ),
            LoopEvent::Done => (
                "run.output_finished",
                run_id.to_owned(),
                serde_json::json!({}),
            ),
            // Clients only get a stable code; the engine's message is for the log.
            LoopEvent::Error(message) => {
                tracing::warn!(run_id, "Agent reported an error during the run: {message}");
                (
                    "run.error",
                    run_id.to_owned(),
                    serde_json::json!({ "code": AGENT_FAILED }),
                )
            }
            LoopEvent::ToolMessage(_) => (
                "conversation.changed",
                run_id.to_owned(),
                serde_json::json!({}),
            ),
        };
        if let Err(error) = self.publish(state, event_type, &entity_id, payload).await {
            tracing::warn!(run_id, "Could not publish conversation event: {error:#}");
        }
    }
}

fn persisted_user_message(
    id: String,
    content: String,
    created_at: String,
    attachments: Vec<ArtifactRef>,
    about_card: Option<crate::agents::engine::AboutCard>,
) -> ConversationMessage {
    let (about_card_id, about_card_title) = about_card.map(|about| (about.id, about.title)).unzip();
    ConversationMessage {
        id,
        role: "user".to_owned(),
        content,
        created_at,
        tool_calls: None,
        tool_call_id: None,
        attachments: (!attachments.is_empty()).then(|| serde_json::json!(attachments)),
        compacted: false,
        card_id: None,
        spoken: false,
        about_card_id,
        about_card_title,
        paused: false,
        failed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::LlmResponse;
    use crate::proactive::test_support::{TestApp, test_app};

    #[test]
    fn a_run_no_app_sent_is_keyed_by_what_started_it() {
        assert_eq!(
            run_key(RunTrigger::UserMessage, &RunMode::Chat, "r1"),
            "user_message:r1"
        );
        assert_eq!(
            run_key(RunTrigger::Wakeup, &RunMode::Chat, "r1"),
            "wakeup:r1"
        );
        let proactive = RunMode::Proactive {
            signal_ids: vec!["s1".into()],
        };
        assert_eq!(
            run_key(RunTrigger::Signal, &proactive, "r1"),
            "proactive:r1"
        );
        assert_eq!(
            run_key(RunTrigger::Wakeup, &proactive, "r1"),
            "proactive:r1"
        );
    }

    #[test]
    fn a_turn_that_fails_fails_its_run_with_a_stable_code() {
        assert_eq!(outcome_status(&Ok(())), (RunStatus::Completed, None));
        assert_eq!(
            outcome_status::<()>(&Err(anyhow::anyhow!("the model said something private"))),
            (RunStatus::Failed, Some("conversation.agent_failed"))
        );
    }

    #[test]
    fn the_stored_words_are_the_ones_the_schema_and_clients_know() {
        assert_eq!(RunTrigger::UserMessage.as_str(), "user_message");
        assert_eq!(RunTrigger::Signal.as_str(), "signal");
        assert_eq!(RunTrigger::Wakeup.as_str(), "wakeup");
        assert_eq!(RunMode::Chat.as_str(), "chat");
        assert_eq!(
            RunMode::Proactive { signal_ids: vec![] }.as_str(),
            "proactive"
        );
        let statuses = [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::WaitingForApproval,
            RunStatus::Completed,
            RunStatus::Failed,
        ];
        assert_eq!(
            statuses.map(RunStatus::as_str),
            [
                "queued",
                "running",
                "waiting_for_approval",
                "completed",
                "failed"
            ]
        );
    }

    #[test]
    fn persisted_photo_event_message_includes_artifact_references() {
        let message = persisted_user_message(
            "message-1".into(),
            "".into(),
            "2026-09-08T12:00:00.000".into(),
            vec![ArtifactRef {
                artifact_id: "artifact-1".into(),
                filename: "garden.jpg".into(),
                mime_type: "image/jpeg".into(),
                size_bytes: 4,
                page_count: None,
            }],
            Some(crate::agents::engine::AboutCard {
                id: "card-1".into(),
                title: "The roofer wrote".into(),
            }),
        );
        let payload = serde_json::json!({ "message": message });
        assert_eq!(payload["message"]["about_card_id"], "card-1");
        assert_eq!(payload["message"]["about_card_title"], "The roofer wrote");

        assert_eq!(payload["message"]["id"], "message-1");
        assert_eq!(payload["message"]["content"], "");
        assert_eq!(
            payload["message"]["attachments"][0]["artifact_id"],
            "artifact-1"
        );
        assert_eq!(
            payload["message"]["attachments"][0]["filename"],
            "garden.jpg"
        );
        assert!(!payload["message"]["attachments"].is_null());
    }

    type RunRow = (
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );

    async fn run_rows(app: &TestApp) -> Vec<RunRow> {
        sqlx::query_as(
            r#"SELECT id, "trigger", mode, trigger_ref, status, error_code, started_at, completed_at
               FROM conversation_runs ORDER BY created_at"#,
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    /// The journal of a run: each event's type, with the status a
    /// `run.updated` reports.
    async fn journal(app: &TestApp, run_id: &str) -> Vec<String> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT event_type, payload_json FROM conversation_events WHERE run_id = ? ORDER BY id",
        )
        .bind(run_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(event_type, payload)| {
                let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
                match payload.get("status").and_then(|status| status.as_str()) {
                    Some(status) if event_type == "run.updated" => {
                        format!("run.updated:{status}")
                    }
                    _ => event_type,
                }
            })
            .collect()
    }

    async fn thread_on_home_pipe(app: &TestApp) -> (String, String) {
        let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
            .await
            .unwrap();
        (pipe_id, thread.id.to_string())
    }

    /// A run somebody's message in a conversation starts.
    fn chat_request(app: &TestApp, pipe_id: &str, thread_id: &str, text: &str) -> RunRequest {
        RunRequest {
            user_id: app.user_id.clone(),
            thread_id: thread_id.to_string(),
            pipe_id: pipe_id.to_string(),
            trigger: RunTrigger::UserMessage,
            trigger_ref: None,
            mode: RunMode::Chat,
            input: RunInput::text(text),
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
        }
    }

    /// Record a run and see it through with one turn.
    async fn start_run(state: &AppState, request: RunRequest) -> Result<TurnOutput> {
        let run = open_run(state, &request).await?;
        run.drive(state, request.input).await
    }

    async fn messages(app: &TestApp, thread_id: &str) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT role, content FROM messages WHERE thread_id = ? ORDER BY created_at, rowid",
        )
        .bind(thread_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_message_leaves_one_finished_run() {
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model
            .push(LlmResponse::Text("Tomatoes need sun.".into()))
            .await;

        let output = start_run(
            &app.state,
            chat_request(&app, &pipe_id, &thread_id, "What do tomatoes need?"),
        )
        .await
        .unwrap();
        assert_eq!(output.reply_text, "Tomatoes need sun.");

        let runs = run_rows(&app).await;
        assert_eq!(runs.len(), 1, "exactly one run for one message");
        let (run_id, trigger, mode, trigger_ref, status, error_code, started_at, completed_at) =
            runs[0].clone();
        assert_eq!(
            (trigger.as_str(), mode.as_str(), status.as_str()),
            ("user_message", "chat", "completed")
        );
        assert_eq!((trigger_ref, error_code), (None, None));
        assert!(started_at.is_some() && completed_at.is_some());

        // Whoever follows the conversation sees the run from start to end.
        assert_eq!(
            journal(&app, &run_id).await,
            [
                "run.created",
                "run.updated:running",
                "run.progress",
                "message.text_delta",
                "run.output_finished",
                "run.updated:completed"
            ]
        );
        assert_eq!(
            messages(&app, &thread_id).await,
            [
                ("user".to_string(), "What do tomatoes need?".to_string()),
                ("assistant".to_string(), "Tomatoes need sun.".to_string())
            ]
        );
        // The model call is recorded under the run.
        let usage_runs: Vec<Option<String>> = sqlx::query_scalar("SELECT run_id FROM llm_usage")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
        assert_eq!(usage_runs, [Some(run_id)]);
    }

    #[tokio::test]
    async fn a_turn_that_fails_marks_its_run_failed() {
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model.fail_next(10).await;

        let result = start_run(
            &app.state,
            chat_request(&app, &pipe_id, &thread_id, "Are you there?"),
        )
        .await;
        assert!(result.is_err(), "the caller learns that the turn failed");

        let runs = run_rows(&app).await;
        assert_eq!(runs.len(), 1);
        let (run_id, _, _, _, status, error_code, _, completed_at) = runs[0].clone();
        assert_eq!(status, "failed");
        assert_eq!(error_code.as_deref(), Some("conversation.agent_failed"));
        assert!(completed_at.is_some());
        assert_eq!(
            journal(&app, &run_id).await,
            [
                "run.created",
                "run.updated:running",
                "run.progress",
                "run.updated:failed"
            ]
        );
    }

    /// A conversation whose turns failed is not left worse by them: each
    /// attempt leaves the message the person wrote, once, and nothing half
    /// done; the turn that works again reads all of them and answers.
    #[tokio::test]
    async fn turns_that_failed_leave_only_what_the_person_wrote_and_the_next_one_answers() {
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model.fail_next(2).await;
        for text in ["Are you there?", "Hello?"] {
            let failed = start_run(&app.state, chat_request(&app, &pipe_id, &thread_id, text));
            assert!(failed.await.is_err());
        }
        assert_eq!(
            messages(&app, &thread_id).await,
            [
                ("user".to_string(), "Are you there?".to_string()),
                ("user".to_string(), "Hello?".to_string()),
            ]
        );

        app.model
            .push(LlmResponse::Text("Yes, I am here.".into()))
            .await;
        let output = start_run(
            &app.state,
            chat_request(&app, &pipe_id, &thread_id, "Can you hear me?"),
        )
        .await
        .unwrap();
        assert_eq!(output.reply_text, "Yes, I am here.");
        let stored = messages(&app, &thread_id).await;
        let roles: Vec<&str> = stored.iter().map(|(role, _)| role.as_str()).collect();
        assert_eq!(roles, ["user", "user", "user", "assistant"]);

        // The model read all three, and a provider whose conversations take
        // turns gets them as one turn of the person.
        let calls = app.model.calls().await;
        let sent = &calls.last().unwrap().messages;
        let all = sent
            .iter()
            .map(|message| message.content.as_text())
            .collect::<Vec<_>>()
            .join("\n");
        for text in ["Are you there?", "Hello?", "Can you hear me?"] {
            assert!(all.contains(text), "{text}");
        }
        assert_eq!(crate::llm::bedrock::wire_check::request_fault(sent), None);
        assert_eq!(crate::llm::anthropic::wire_check::request_fault(sent), None);
        assert_eq!(crate::llm::openai::wire_check::request_fault(sent), None);
    }

    #[tokio::test]
    async fn a_run_that_is_told_to_stop_ends_cancelled_and_frees_the_conversation() {
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        // The model never gets to answer.
        let _thinking = app.model.hold_next().await;
        let request = RunRequest {
            input: RunInput {
                text: "Write me a very long story.".into(),
                client_message_id: Some(Uuid::new_v4().to_string()),
                ..RunInput::default()
            },
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
            ..chat_request(&app, &pipe_id, &thread_id, "")
        };
        let run = open_run(&app.state, &request).await.unwrap();
        let run_id = run.id.clone();
        let state = app.state.clone();
        let driving = tokio::spawn(async move { run.drive(&state, request.input).await });
        // Wait until the model is being asked.
        for _ in 0..200 {
            if !app.model.calls().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Somebody else's stop does nothing; the person's own stops it.
        let told = stop_runs(&app.state, "someone-else", &thread_id)
            .await
            .unwrap();
        assert!(told.is_empty());
        let told = stop_runs(&app.state, &app.user_id, &thread_id)
            .await
            .unwrap();
        assert_eq!(told, vec![run_id.clone()]);
        let output = driving.await.unwrap().unwrap();
        assert!(output.stopped);
        assert_eq!(output.reply_text, "");

        let runs = run_rows(&app).await;
        assert_eq!(runs[0].4, "cancelled");
        assert!(runs[0].7.is_some(), "a stopped run is over");
        let journal = journal(&app, &run_id).await;
        assert!(
            journal.ends_with(&[
                "run.updated:cancelling".to_string(),
                "run.output_finished".to_string(),
                "run.updated:cancelled".to_string()
            ]),
            "{journal:?}"
        );
        assert!(wait_until_free(&app.state, &thread_id, Duration::from_secs(1)).await);
        // Nothing is left to stop.
        assert!(
            stop_runs(&app.state, &app.user_id, &thread_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_chat_in_an_app_journals_the_whole_run_in_order() {
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model
            .push_tool_call("memory_search", serde_json::json!({"query": "garden"}))
            .await;
        app.model
            .push(LlmResponse::Text("You like tomatoes.".into()))
            .await;
        let client_message_id = Uuid::new_v4().to_string();
        let request = RunRequest {
            input: RunInput {
                text: "What do you know about my garden?".into(),
                client_message_id: Some(client_message_id.clone()),
                ..RunInput::default()
            },
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
            ..chat_request(&app, &pipe_id, &thread_id, "")
        };

        // What the API does: record the run, answer, then drive it.
        let run = open_run(&app.state, &request).await.unwrap();
        let record = run.record();
        assert_eq!(record.client_message_id, client_message_id);
        assert_eq!(record.status, "queued");
        let run_id = run.id.clone();
        assert_eq!(
            journal(&app, &run_id).await,
            ["run.created", "message.created"]
        );
        run.drive(&app.state, request.input).await.unwrap();

        assert_eq!(
            journal(&app, &run_id).await,
            [
                "run.created",
                "message.created",
                "run.updated:running",
                // The model asks for a tool, the tool answers, the model replies.
                "run.progress",
                "message.part_finished",
                "run.progress",
                "message.part_finished",
                "run.progress",
                "message.text_delta",
                "run.output_finished",
                "run.updated:completed",
            ]
        );
        let runs = run_rows(&app).await;
        assert_eq!(runs.len(), 1);
        assert_eq!(
            (runs[0].1.as_str(), runs[0].2.as_str(), runs[0].4.as_str()),
            ("user_message", "chat", "completed")
        );
        // The user's message is stored under the id their app gave it.
        let stored: String =
            sqlx::query_scalar("SELECT id FROM messages WHERE thread_id = ? AND role = 'user'")
                .bind(&thread_id)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(stored, client_message_id);
    }

    #[tokio::test]
    async fn a_watched_run_that_asks_puts_the_question_and_its_answer_on_the_stream() {
        use crate::providers::tools::tests::{app_with_phone, open_phone};
        let (app, device_id) = app_with_phone().await;
        let (_phone, handed) = open_phone(&app, &device_id);
        sqlx::query("DELETE FROM tool_policies")
            .execute(&app.state.db)
            .await
            .unwrap();
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model
            .push_tool_call(
                "calendar_create_event",
                serde_json::json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
            )
            .await;
        app.model
            .push(LlmResponse::Text("It is in your calendar.".into()))
            .await;
        let request = RunRequest {
            input: RunInput {
                text: "Put the dentist in my calendar".into(),
                client_message_id: Some(Uuid::new_v4().to_string()),
                ..RunInput::default()
            },
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
            ..chat_request(&app, &pipe_id, &thread_id, "")
        };
        let run = open_run(&app.state, &request).await.unwrap();
        let _user = crate::proactive::test_support::answering(&app, true);
        run.drive(&app.state, request.input).await.unwrap();
        assert_eq!(handed.lock().await.len(), 1);

        // Both events carry the question as the list of what waits shows
        // it, so a client can add it and take it away without reading the
        // list again.
        let events: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT event_type, entity_id, payload_json FROM conversation_events
             WHERE thread_id = ? AND event_type LIKE 'approval.%' ORDER BY id",
        )
        .bind(&thread_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap();
        let kinds: Vec<&str> = events.iter().map(|event| event.0.as_str()).collect();
        assert_eq!(kinds, ["approval.requested", "approval.decided"]);
        let asked: serde_json::Value = serde_json::from_str(&events[0].2).unwrap();
        let answered: serde_json::Value = serde_json::from_str(&events[1].2).unwrap();
        let approval_id = asked["approval_id"].as_str().unwrap();
        assert_eq!(events[0].1.as_deref(), Some(approval_id));
        assert_eq!(events[1].1.as_deref(), Some(approval_id));
        assert_eq!(asked["status"], "pending");
        assert_eq!(asked["approval"]["id"], approval_id);
        assert_eq!(asked["approval"]["status"], "pending");
        assert_eq!(asked["approval"]["mode"], "chat");
        assert_eq!(asked["approval"]["conversation_id"], thread_id.as_str());
        assert_eq!(asked["approval"]["card_id"], serde_json::Value::Null);
        assert!(asked["tool_name"].is_string() && asked["arguments"].is_object());
        assert_eq!(answered["approval"]["id"], approval_id);
        assert_eq!(answered["approval"]["status"], "approved");
        assert_eq!(answered["approval"]["decided_via"], "app");
    }

    /// The quickest client there can be: it reads the list of what waits
    /// over and over without a pause, and says yes to a question the
    /// instant it can be answered at all.
    fn answering_at_once(app: &TestApp) -> tokio::task::JoinHandle<()> {
        let (state, user_id) = (app.state.clone(), app.user_id.clone());
        tokio::spawn(async move {
            loop {
                let waiting = crate::permissions::approvals::list(
                    &state.db,
                    &user_id,
                    &[crate::permissions::approvals::PENDING],
                )
                .await
                .unwrap_or_default();
                for approval in waiting {
                    let _ = crate::services::approvals::decide(
                        &state,
                        &user_id,
                        &approval.id,
                        true,
                        "notification",
                    )
                    .await;
                }
                tokio::task::yield_now().await;
            }
        })
    }

    #[tokio::test]
    async fn an_answer_given_at_once_comes_after_the_question_and_reaches_the_run() {
        use crate::providers::tools::tests::{app_with_phone, open_phone};
        let (app, device_id) = app_with_phone().await;
        let (_phone, handed) = open_phone(&app, &device_id);
        sqlx::query("DELETE FROM tool_policies")
            .execute(&app.state.db)
            .await
            .unwrap();
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        app.model
            .push_tool_call(
                "calendar_create_event",
                serde_json::json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
            )
            .await;
        app.model
            .push(LlmResponse::Text("It is in your calendar.".into()))
            .await;
        let request = RunRequest {
            input: RunInput {
                text: "Put the dentist in my calendar".into(),
                client_message_id: Some(Uuid::new_v4().to_string()),
                ..RunInput::default()
            },
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
            ..chat_request(&app, &pipe_id, &thread_id, "")
        };
        let run = open_run(&app.state, &request).await.unwrap();
        let run_id = run.id.clone();
        let mut live = app.state.conversation_events.subscribe();
        let user = answering_at_once(&app);
        // The run hears the answer: it does not sit out the time a question
        // is waited for while the call is made behind its back.
        tokio::time::timeout(
            Duration::from_secs(60),
            run.drive(&app.state, request.input),
        )
        .await
        .expect("the run was told the answer")
        .unwrap();
        user.abort();
        assert_eq!(handed.lock().await.len(), 1, "the call is made once");

        // The question, then its answer — once each — and the run is only
        // back at work once it has been answered, and finished at the end.
        let asked_and_answered = |events: Vec<String>| -> Vec<String> {
            events
                .into_iter()
                .filter(|event| event.starts_with("run.updated") || event.starts_with("approval."))
                .collect()
        };
        let expected = [
            "run.updated:running",
            "run.updated:waiting_for_approval",
            "approval.requested",
            "run.updated:running",
            "approval.decided",
            "run.updated:completed",
        ];
        assert_eq!(asked_and_answered(journal(&app, &run_id).await), expected);
        // An open client is sent them in that order too.
        let mut sent = Vec::new();
        while let Ok(event) = live.try_recv() {
            let status = event.payload["status"].as_str().unwrap_or_default();
            sent.push(match event.event_type.as_str() {
                "run.updated" => format!("run.updated:{status}"),
                other => other.to_string(),
            });
        }
        assert_eq!(asked_and_answered(sent), expected);

        // The question was announced as a question, not as one answered.
        let asked: String = sqlx::query_scalar(
            "SELECT payload_json FROM conversation_events
             WHERE run_id = ? AND event_type = 'approval.requested'",
        )
        .bind(&run_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        let asked: serde_json::Value = serde_json::from_str(&asked).unwrap();
        assert_eq!(asked["status"], "pending");
        assert_eq!(asked["approval"]["status"], "pending");
        let runs = run_rows(&app).await;
        assert_eq!(runs[0].4, "completed");
    }

    #[tokio::test]
    async fn a_run_with_two_questions_is_back_at_work_once_both_are_answered() {
        use crate::permissions::approvals::{Mode, NewApproval};
        use crate::services::approvals::{Asked, ask, decide};
        let app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        let request = RunRequest {
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
            ..chat_request(&app, &pipe_id, &thread_id, "Tidy my calendar")
        };
        let run = open_run(&app.state, &request).await.unwrap();
        let args = serde_json::json!({});
        let new = NewApproval {
            user_id: &app.user_id,
            run_id: Some(&run.id),
            thread_id: Some(&thread_id),
            pipe_id: Some(&pipe_id),
            mode: Mode::Chat,
            capability_id: "fixture-cap",
            tool_name: "remove",
            call_name: "fixture-cap__remove",
            args: &args,
            tool_label: "Remove an entry",
            summary: "Remove an entry",
            risk: "write",
        };
        let status = || async { run_rows(&app).await[0].4.clone() };

        // Both questions of one turn are announced as soon as they exist.
        let asked = Asked::InConversation { message: None };
        let first = ask(&app.state, &new, asked).await.unwrap();
        let asked = Asked::InConversation { message: None };
        let second = ask(&app.state, &new, asked).await.unwrap();
        assert_eq!(status().await, "waiting_for_approval");

        let answer = |id: String, approved: bool| {
            let (state, user_id) = (app.state.clone(), app.user_id.clone());
            async move {
                decide(&state, &user_id, &id, approved, "web")
                    .await
                    .unwrap()
            }
        };
        assert!(answer(first.approval.id.clone(), true).await.is_settled());
        assert_eq!(first.answer.unwrap().await, Ok(true));
        assert_eq!(status().await, "waiting_for_approval", "one is still open");
        assert!(answer(second.approval.id.clone(), false).await.is_settled());
        assert_eq!(second.answer.unwrap().await, Ok(false));
        assert_eq!(status().await, "running");

        let told: Vec<String> = journal(&app, &run.id)
            .await
            .into_iter()
            .filter(|event| event.starts_with("run.updated") || event.starts_with("approval."))
            .collect();
        assert_eq!(
            told,
            [
                "run.updated:waiting_for_approval",
                "approval.requested",
                "run.updated:waiting_for_approval",
                "approval.requested",
                "approval.decided",
                "run.updated:running",
                "approval.decided",
            ]
        );
    }

    #[tokio::test]
    async fn a_proactive_run_is_silent_and_marked_proactive() {
        let mut app = test_app().await;
        let (pipe_id, thread_id) = thread_on_home_pipe(&app).await;
        // A phone that could be told.
        app.state.looking.grace = std::time::Duration::ZERO;
        crate::notifications::outbox::tests::pair_phone(&app, "push-token-1").await;
        app.model
            .push_tool_call(
                crate::proactive::tools::STAY_QUIET,
                serde_json::json!({ "reason": "Routine." }),
            )
            .await;

        start_run(
            &app.state,
            RunRequest {
                trigger: RunTrigger::Wakeup,
                trigger_ref: Some("signal-1".into()),
                mode: RunMode::Proactive {
                    signal_ids: vec!["signal-1".into()],
                },
                channel_kind: ChannelKind::NonInteractive,
                watch: RunWatch::Silent,
                ..chat_request(&app, &pipe_id, &thread_id, "Look at what came in.")
            },
        )
        .await
        .unwrap();

        let runs = run_rows(&app).await;
        assert_eq!(runs.len(), 1);
        assert_eq!(
            (
                runs[0].1.as_str(),
                runs[0].2.as_str(),
                runs[0].3.as_deref(),
                runs[0].4.as_str()
            ),
            ("wakeup", "proactive", Some("signal-1"), "completed")
        );
        assert!(journal(&app, &runs[0].0).await.is_empty());
        // What the Selu does of its own accord sends no "your answer is
        // ready": nobody asked and is waiting, and what comes of it comes
        // as a card.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let told: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notification_outbox")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(told, 0);
        // It was offered the proactive tools, not the chat ones.
        let offered = &app.model.calls().await[0].tool_names;
        assert!(offered.iter().any(|name| name == "stay_quiet"));
        assert!(!offered.iter().any(|name| name == "set_reminder"));
    }
}
