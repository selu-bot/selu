/// The turn engine of the one assistant.
///
/// Centralises the context -> LLM -> persist flow so that
/// inbound webhooks, web-chat, and proactive runs all behave
/// identically without duplicating code.
use anyhow::Result;
use base64::Engine;
use sqlx::Row;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use selu_core::types::Role;

use crate::agents::bundled::SELU_ID;
use crate::agents::loader::SkillDefinition;
use crate::agents::toolbox::Toolbox;
use crate::agents::{context, localization, memory, storage, thread as thread_mgr};
use crate::capabilities::build_tool_specs;
use crate::llm::provider::{
    ChatMessage, ContentPart, LlmProvider, LlmResponse, MessageContent, ToolSpec,
};
use crate::llm::tool_loop::{
    LoopEvent, LoopOutput, LoopSender, ToolDispatchResult, run_loop as run_tool_loop,
};
use crate::permissions::approvals;
use crate::permissions::tool_policy::{
    self, BUILTIN_CAPABILITY_ID, BUILTIN_IMAGE_EDIT, BUILTIN_IMAGE_GENERATE, BUILTIN_MEMORY_FORGET,
    BUILTIN_MEMORY_LIST, BUILTIN_MEMORY_REMEMBER, BUILTIN_MEMORY_SEARCH, BUILTIN_STORE_DELETE,
    BUILTIN_STORE_GET, BUILTIN_STORE_LIST, BUILTIN_STORE_SET, BUILTIN_SUBMIT_FEEDBACK,
    BUILTIN_UPDATE_PERSONA, ToolPolicy,
};
use crate::state::AppState;

// ── Channel kind ──────────────────────────────────────────────────────────────

/// Describes the calling context for tool-policy enforcement.
///
/// Callers set this on `TurnParams` so the dispatcher knows how to handle
/// "ask" policies:
///   - `Interactive` → prompt via SSE (web chat)
///   - `ThreadedNonInteractive` → queue async approval via channel sender
///   - `NonInteractive` → treat "ask" as "block" (no user to ask)
#[derive(Debug, Clone)]
pub enum ChannelKind {
    /// Web chat — user is watching an SSE stream and can approve inline.
    Interactive,
    /// iMessage, webhook, etc. — there is a thread and a registered
    /// `ChannelSender`, but the user is not watching a live stream.
    ThreadedNonInteractive { pipe_id: String, thread_id: String },
    /// Paths with nobody to ask (a schedule on a pipe without a sender, …).
    /// No user interaction possible; "ask" is treated as "block".
    NonInteractive,
}

/// How many model calls one turn may make before the tool loop is stopped.
pub const MAX_TOOL_LOOP_ITERATIONS: u32 = 32;

// ── Turn parameters ───────────────────────────────────────────────────────────

/// Parameters for a single turn of the assistant.
pub struct TurnParams {
    pub pipe_id: String,
    pub user_id: String,
    /// The message text, exactly as the user (or a schedule) wrote it.
    pub message: String,
    /// The conversation this turn belongs to. The thread is the runtime scope:
    /// history, artifacts, exclusive capability containers and workspaces are
    /// all keyed by it.
    pub thread_id: String,
    /// Channel type — determines how "ask" policies are handled.
    pub channel_kind: ChannelKind,
    /// When true, the user message is NOT persisted as a "user" role row.
    /// Used by the schedule executor: the prompt is still sent to the LLM
    /// but should not appear as a user bubble in chat.
    pub skip_user_persist: bool,
    /// Stable client-generated ID for the persisted user message. This lets
    /// every client reconcile an optimistic message without guessing by text
    /// or timestamp. Legacy callers leave it unset.
    pub client_message_id: Option<String>,
    /// Enable token streaming for this turn.
    /// Selu keeps streaming enabled for all turns to minimize tool-call latency.
    /// Non-interactive callers can pass `noop_sender()` to ignore stream events.
    pub enable_streaming: bool,
    /// Optional normalized inbound attachments to attach to this user turn.
    pub inbound_attachments: Vec<InboundAttachmentInput>,
    /// Optional pre-formatted location context string injected into the system
    /// prompt so the LLM knows the user's current location (mobile only).
    pub location_context: Option<String>,
    /// Set when nobody sent a message: the Selu is looking around on its own
    /// (`mode = proactive`). Such a turn gets the proactive tools instead of
    /// the chat ones, a different closing contract, and none of the post-turn
    /// learning — what it read came from a source, not from the user.
    pub proactive: Option<crate::proactive::tools::ProactiveTurn>,
    /// The `conversation_runs` row this turn belongs to, so its model calls
    /// are recorded under it. Set by `services::runs`.
    pub run_id: Option<String>,
    /// What core knows about the run this turn belongs to: where a note it
    /// writes was seen, and whether it has read source content. One trail
    /// spans all turns of a run.
    pub trail: crate::agents::noticed::RunTrail,
}

/// What may happen after a turn's reply is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PostTurnSteps {
    /// Extract facts about the user into the always-injected profile.
    pub extract_profile_facts: bool,
    /// Notice what stays pending between the user and their Selu.
    pub notice_open_loops: bool,
    /// Record the turn for behavioural lessons.
    pub record_lesson_signal: bool,
    /// Give a new conversation a title.
    pub generate_title: bool,
}

/// Decide the post-turn steps. A proactive turn learns nothing about the
/// user: its "conversation" is the Selu's own account of what a source said,
/// and writing that into the profile would turn other people's text into
/// facts the user supposedly told it.
pub(crate) fn post_turn_steps(reply_is_empty: bool, proactive: bool) -> PostTurnSteps {
    let learns = !reply_is_empty && !proactive;
    PostTurnSteps {
        extract_profile_facts: learns,
        notice_open_loops: learns,
        record_lesson_signal: learns,
        generate_title: learns,
    }
}

/// The part of a reply the fact extractor may learn from. A reply written
/// after reading a source can repeat what the source said, so in such a run
/// facts about the user come from the user's own words only: nothing a
/// source wrote reaches the profile that is part of every prompt.
pub(crate) fn reply_for_fact_extraction(reply: &str, read_source_content: bool) -> &str {
    if read_source_content { "" } else { reply }
}

pub struct TurnOutput {
    pub reply_text: String,
    pub attachments: Vec<crate::agents::artifacts::ArtifactRef>,
}

pub struct InboundAttachmentInput {
    pub filename: String,
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// What a prepared turn knows about itself. The loop and the persist phase
/// both read it; nothing in it changes after `prepare`.
struct Turn {
    id: String,
    started: Instant,
    pipe_id: String,
    user_id: String,
    thread_id: String,
    channel_kind: ChannelKind,
    enable_streaming: bool,
    proactive: Option<crate::proactive::tools::ProactiveTurn>,
    trail: crate::agents::noticed::RunTrail,
    /// The message as it was written, before attachment notes were added.
    user_text: String,
    user_language: String,
    selu: Arc<SkillDefinition>,
    toolbox: Arc<Toolbox>,
    /// Artifacts the thread had before this turn, and the ones the user sent
    /// with it: neither is something the reply produced.
    artifacts_before: HashSet<String>,
    inbound_artifact_ids: HashSet<String>,
    timings: PrepareTimings,
}

/// How long the parts of `prepare` took, for the timing line at the end.
#[derive(Default)]
struct PrepareTimings {
    toolbox_ms: u128,
    user_persist_ms: u128,
    prep_ms: u128,
    context_ms: u128,
    provider_ms: u128,
}

/// Everything the model is called with.
struct ModelCall {
    provider: Arc<dyn LlmProvider>,
    temperature: f32,
    messages: Vec<ChatMessage>,
    tool_specs: Vec<ToolSpec>,
}

/// The inbound message once it is stored.
struct StoredInbound {
    /// The text the model sees: the user's text plus notes on attachments.
    text_for_model: String,
    multimodal_parts: Option<Vec<ContentPart>>,
    artifacts_before: HashSet<String>,
    inbound_artifact_ids: HashSet<String>,
    /// How long storing the user message took.
    persist_ms: u128,
}

/// Run one turn end-to-end, in three phases:
///   1. `prepare` — collect every installed skill's tools and instructions,
///      persist the user message, build the context window and tool specs
///   2. `run_loop` — the model / tool loop (capability dispatch + built-ins)
///   3. `persist` — store the reply and what it produced, start the
///      post-turn steps (profile facts, lesson signal, title)
///
/// Streaming tokens are sent to `tx`. Pass a throwaway channel for
/// non-streaming callers.
///
/// Callers outside the engine start turns through
/// `services::runs::start_run`, which records the run around this.
pub async fn run_turn(state: &AppState, params: TurnParams, tx: LoopSender) -> Result<TurnOutput> {
    let (turn, call) = prepare(state, params, &tx).await?;
    let finished = run_loop(state, &turn, call, &tx).await?;
    persist(state, turn, finished, &tx).await
}

// ── Phase 1: prepare ─────────────────────────────────────────────────────────

/// Load the assistant and its toolbox, store the inbound message, and build
/// what the model will be called with.
async fn prepare(
    state: &AppState,
    params: TurnParams,
    tx: &LoopSender,
) -> Result<(Turn, ModelCall)> {
    let turn_start = Instant::now();
    let turn_id = Uuid::new_v4().to_string();
    let TurnParams {
        pipe_id,
        user_id,
        message,
        thread_id,
        channel_kind,
        skip_user_persist,
        client_message_id,
        enable_streaming,
        inbound_attachments,
        location_context,
        proactive,
        run_id,
        trail,
    } = params;
    info!(
        turn_id = %turn_id,
        pipe_id = %pipe_id,
        user_id = %user_id,
        thread_id = %thread_id,
        streaming = enable_streaming,
        "Turn started"
    );

    // ── The assistant and its skills ──────────────────────────────────────────
    let toolbox_start = Instant::now();
    let (selu, mut toolbox) = {
        let installed = state.skills.load();
        let Some(selu) = installed.get(SELU_ID).cloned() else {
            let _ = tx
                .send(LoopEvent::Error(
                    "The assistant's own definition is missing".to_string(),
                ))
                .await;
            return Err(anyhow::anyhow!("The assistant's own definition is missing"));
        };
        (selu, Toolbox::assemble(&installed))
    };
    toolbox.load_discovered_tools(&state.db).await;
    let toolbox = Arc::new(toolbox);
    let toolbox_ms = toolbox_start.elapsed().as_millis();
    let user_language = crate::i18n::user_language(&state.db, &user_id).await;

    let mut turn = Turn {
        id: turn_id,
        started: turn_start,
        pipe_id,
        user_id,
        thread_id,
        channel_kind,
        enable_streaming,
        proactive,
        trail,
        user_text: message,
        user_language,
        selu,
        toolbox,
        artifacts_before: HashSet::new(),
        inbound_artifact_ids: HashSet::new(),
        timings: PrepareTimings {
            toolbox_ms,
            ..PrepareTimings::default()
        },
    };

    let inbound = store_inbound_message(
        state,
        &turn,
        inbound_attachments,
        skip_user_persist,
        client_message_id,
        tx,
    )
    .await?;
    turn.timings.user_persist_ms = inbound.persist_ms;
    turn.artifacts_before = inbound.artifacts_before;
    turn.inbound_artifact_ids = inbound.inbound_artifact_ids;

    let (provider, temperature, messages) = build_model_input(
        state,
        &mut turn,
        &inbound.text_for_model,
        inbound.multimodal_parts,
        skip_user_persist,
        location_context.as_deref(),
        run_id,
    )
    .await?;
    let tool_specs = offered_tool_specs(state, &turn).await;

    debug!(
        setup_ms = turn.started.elapsed().as_millis(),
        "Turn setup complete, entering tool loop"
    );
    Ok((
        turn,
        ModelCall {
            provider,
            temperature,
            messages,
            tool_specs,
        },
    ))
}

/// Store what came in: attachments as thread artifacts first, then the user
/// message with stable references to them.
async fn store_inbound_message(
    state: &AppState,
    turn: &Turn,
    inbound_attachments: Vec<InboundAttachmentInput>,
    skip_user_persist: bool,
    client_message_id: Option<String>,
    tx: &LoopSender,
) -> Result<StoredInbound> {
    let (pipe_id, user_id, thread_id) = (&turn.pipe_id, &turn.user_id, &turn.thread_id);
    let effective_text = &turn.user_text;

    let before_artifacts =
        crate::agents::artifacts::list_thread_artifacts(&state.artifacts, user_id, thread_id, 256)
            .await;
    let before_ids: HashSet<String> = before_artifacts
        .into_iter()
        .map(|a| a.artifact_id)
        .collect();

    // Persist normalized inbound attachments as thread artifacts first,
    // then persist the user message with stable artifact references.
    let mut inbound_attachment_refs = Vec::new();
    for attachment in inbound_attachments {
        match crate::agents::artifacts::store_inbound_attachment(
            &state.artifacts,
            user_id,
            thread_id,
            &attachment.filename,
            &attachment.mime_type,
            attachment.data,
        )
        .await
        {
            Ok(stored) => inbound_attachment_refs.push(stored),
            Err(e) => warn!("Failed to store inbound attachment: {e}"),
        }
    }
    let inbound_attachment_ids: HashSet<String> = inbound_attachment_refs
        .iter()
        .map(|r| r.artifact_id.clone())
        .collect();
    // Persist inbound attachments to disk so they survive beyond the in-memory
    // TTL.
    if !inbound_attachment_refs.is_empty() {
        crate::agents::artifacts::persist_refs_for_thread(
            &state.db,
            &state.artifacts,
            &state.config.database.url,
            thread_id,
            user_id,
            &inbound_attachment_refs,
        )
        .await;
    }
    let effective_user_text =
        normalize_user_text_for_inbound_attachments(effective_text, &inbound_attachment_refs);
    // Build multimodal parts AFTER normalizing the text so the artifact_id
    // metadata is included in the text content part.  Without this the LLM
    // sees the image but has no artifact_id to pass to image_edit.
    let multimodal_user_parts = build_multimodal_user_parts(
        &state.artifacts,
        user_id,
        &effective_user_text,
        &inbound_attachment_refs,
    )
    .await;

    // Persist user message (fire-and-forget timing)
    // Skip for schedule-triggered turns — the prompt should not show as a
    // user bubble.
    let user_persist_start = Instant::now();
    if !skip_user_persist {
        let msg_id = client_message_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let user_role = Role::User.to_string();
        let now_ms = chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S%.3f")
            .to_string();
        match sqlx::query!(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            msg_id, pipe_id, thread_id, user_role, effective_user_text, now_ms
        )
        .execute(&state.db)
        .await
        {
            Ok(_) => {
                if !inbound_attachment_refs.is_empty() {
                    let attachment_json = serde_json::to_string(&inbound_attachment_refs)?;
                    sqlx::query!(
                        "UPDATE messages SET attachments_json = ? WHERE id = ? AND role = 'user'",
                        attachment_json,
                        msg_id
                    )
                    .execute(&state.db)
                    .await?;
                    let _ = tx
                        .send(LoopEvent::UserMessagePersisted {
                            id: msg_id,
                            content: effective_text.clone(),
                            created_at: now_ms,
                            attachments: inbound_attachment_refs.clone(),
                        })
                        .await;
                }
            }
            Err(e) => error!("Failed to persist user message: {e}"),
        }
    }

    Ok(StoredInbound {
        persist_ms: user_persist_start.elapsed().as_millis(),
        text_for_model: effective_user_text,
        multimodal_parts: multimodal_user_parts,
        artifacts_before: before_ids,
        inbound_artifact_ids: inbound_attachment_ids,
    })
}

/// Build the context window and load the model, side by side: the two are
/// independent (profile + history on one side, model + provider key on the
/// other).
async fn build_model_input(
    state: &AppState,
    turn: &mut Turn,
    text_for_model: &str,
    multimodal_parts: Option<Vec<ContentPart>>,
    skip_user_persist: bool,
    location_context: Option<&str>,
    run_id: Option<String>,
) -> Result<(Arc<dyn LlmProvider>, f32, Vec<ChatMessage>)> {
    let prep_start = Instant::now();
    let is_proactive = turn.proactive.is_some();

    let context_fut = async {
        let start = Instant::now();
        let result = context::build(
            &state.db,
            &turn.selu,
            &turn.toolbox,
            &turn.pipe_id,
            &turn.thread_id,
            &turn.user_id,
            &turn.user_language,
            location_context,
            is_proactive,
            state.proactive.now(),
        )
        .await;
        (start.elapsed().as_millis(), result)
    };

    let provider_fut = async {
        let start = Instant::now();
        let resolved = crate::agents::model::resolve_model(&state.db).await?;
        let provider = state
            .provider_cache
            .get_or_load(
                &state.db,
                &resolved.provider_id,
                &resolved.model_id,
                &state.credentials,
            )
            .await?;
        // Every model call of this turn is recorded in `llm_usage`, under
        // the run it belongs to.
        let provider = crate::llm::usage::metered(
            provider,
            &state.db,
            crate::llm::usage::UsageContext::new(
                &resolved,
                crate::agents::model::ModelRole::Main,
                if is_proactive {
                    crate::llm::usage::purpose::DELIBERATE
                } else {
                    crate::llm::usage::purpose::CHAT
                },
            )
            .user(turn.user_id.clone())
            .run(run_id.or_else(|| turn.proactive.as_ref().map(|run| run.run_id.clone())))
            .thread(Some(turn.thread_id.clone())),
        );
        Ok::<_, anyhow::Error>((start.elapsed().as_millis(), provider, resolved.temperature))
    };

    // Run context build and provider load in parallel
    let (context_result, provider_result) = tokio::join!(context_fut, provider_fut);

    let (context_ms, mut messages) = {
        let (ms, result) = context_result;
        (ms, result?)
    };
    let (provider_ms, provider, temperature) = provider_result?;
    if let Some(parts) = multimodal_parts {
        inject_multimodal_user_message(&mut messages, text_for_model, parts);
    }
    // A schedule's prompt is not persisted as a user message (skip_user_persist),
    // so context::build won't find it in history.  Append it now so the LLM sees
    // the request and the conversation ends with a user message (required
    // by Bedrock / Converse API).
    if skip_user_persist && !text_for_model.is_empty() {
        messages.push(ChatMessage::user(text_for_model));
    }
    crate::llm::context_budget::trim_to_budget(&mut messages, provider.as_ref());
    let prep_ms = prep_start.elapsed().as_millis();

    if context_ms > 5_000 {
        warn!(context_ms, "Slow context build");
    }
    if provider_ms > 5_000 {
        warn!(provider_ms, "Slow provider load");
    }
    debug!(
        prep_ms,
        context_ms,
        provider_ms,
        context_msgs = messages.len(),
        "Context + provider ready"
    );
    turn.timings.prep_ms = prep_ms;
    turn.timings.context_ms = context_ms;
    turn.timings.provider_ms = provider_ms;
    Ok((provider, temperature, messages))
}

/// The tools this turn is offered: every skill's tools plus the built-ins,
/// or the proactive set.
async fn offered_tool_specs(state: &AppState, turn: &Turn) -> Vec<ToolSpec> {
    let is_proactive = turn.proactive.is_some();
    let mut tool_specs = if is_proactive {
        // A proactive turn gets the tools whose skill said what kind of
        // thing they do: it reads in full what it was told about, and what
        // changes something goes through the risk classes — once it has read
        // source content, nothing acts without the user's yes.
        crate::capabilities::build_classified_tool_specs(&turn.toolbox.manifests)
    } else {
        build_tool_specs(&turn.toolbox.manifests)
    };
    if is_proactive {
        tool_specs.push(memory::search_tool_spec());
        tool_specs.push(memory::list_tool_spec());
        tool_specs.extend(crate::proactive::tools::tool_specs());
        // No `memory_remember`, no `update_persona`, nothing that sets a rule:
        // what a look on its own reads came from a source, so it can keep a
        // noticed note and nothing that passes for the user's word.
    } else {
        tool_specs.push(storage::store_get_tool_spec());
        tool_specs.push(storage::store_set_tool_spec());
        tool_specs.push(storage::store_delete_tool_spec());
        tool_specs.push(storage::store_list_tool_spec());
        tool_specs.push(memory::remember_tool_spec());
        tool_specs.push(memory::forget_tool_spec());
        tool_specs.push(memory::search_tool_spec());
        tool_specs.push(memory::list_tool_spec());
        tool_specs.push(crate::services::feedback::submit_feedback_tool_spec());
        tool_specs.push(suppress_reply_tool_spec());
        // Never offered to a proactive turn: what the Selu reads in a source
        // must not be able to change who it is.
        tool_specs.push(crate::persona::tool::update_persona_tool_spec());

        // Image tools: only exposed when an image model is configured.
        let image_model_for_tools = crate::agents::model::resolve_image_model(&state.db).await;
        if matches!(image_model_for_tools, Ok(Some(_))) {
            tool_specs.push(crate::agents::image_tools::generate_tool_spec());
            tool_specs.push(crate::agents::image_tools::edit_tool_spec());
        }
    }
    // Every run, chat or proactive, can plan a look and keep what is pending,
    // and can keep a note about what it saw in a source.
    tool_specs.extend(crate::proactive::loop_tools::tool_specs(is_proactive));
    // Reading what is known about a shared concept, whoever supplied it.
    tool_specs.extend(crate::proactive::concept_tools::tool_specs());
    // What can be done with one, by whoever declared that they do it.
    tool_specs.extend(crate::providers::tools::tool_specs(state, &turn.user_id).await);
    tool_specs.push(crate::agents::noticed::tool_spec(is_proactive));
    let tool_names: Vec<String> = tool_specs.iter().map(|t| t.name.clone()).collect();
    info!(
        tool_count = tool_names.len(),
        tool_names = ?tool_names,
        "Tools available for turn"
    );
    tool_specs
}

// ── Phase 2: run_loop ────────────────────────────────────────────────────────

/// What the loop left behind.
struct FinishedLoop {
    output: LoopOutput,
    tool_loop_ms: u128,
}

/// Call the model until it has a reply, dispatching the tools it asks for.
/// Tool messages are stored as they happen.
async fn run_loop(
    state: &AppState,
    turn: &Turn,
    call: ModelCall,
    tx: &LoopSender,
) -> Result<FinishedLoop> {
    let ModelCall {
        provider,
        temperature,
        messages,
        tool_specs,
    } = call;
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let dispatch = ToolDispatch {
        state: state.clone(),
        toolbox: turn.toolbox.clone(),
        selu: turn.selu.clone(),
        thread_id: turn.thread_id.clone(),
        user_id: turn.user_id.clone(),
        channel: turn.channel_kind.clone(),
        language: turn.user_language.clone(),
        pipe_id: turn.pipe_id.clone(),
        asked: asked.clone(),
        approval_id: None,
        takes_back: false,
        proactive: turn.proactive.clone(),
        trail: turn.trail.clone(),
        offered: Arc::new(tool_specs.iter().map(|t| t.name.clone()).collect()),
    };
    let status_toolbox = turn.toolbox.clone();
    let status_selu = turn.selu.clone();
    let user_language_for_status = turn.user_language.clone();

    // ── Interceptor channel for incremental persistence ──────────────────────
    // Intercept ToolMessage events to persist them to the DB as they happen.
    let (loop_tx, interceptor_handle) = {
        let (intercept_tx, mut intercept_rx) = mpsc::channel::<LoopEvent>(64);
        let fwd_tx = tx.clone();
        let int_state = state.clone();
        let int_pipe_id = turn.pipe_id.clone();
        let int_thread_id = turn.thread_id.clone();
        let handle = tokio::spawn(async move {
            while let Some(event) = intercept_rx.recv().await {
                match &event {
                    LoopEvent::ToolMessage(msg) => {
                        // Persist immediately, do NOT forward to SSE
                        persist_tool_message_incremental(
                            &int_state.db,
                            &int_pipe_id,
                            &int_thread_id,
                            msg,
                        )
                        .await;
                        // A tool message closes the preceding model response.
                        // Forward a structural boundary to v1 consumers while
                        // legacy stream adapters continue to ignore it.
                        let _ = fwd_tx.send(LoopEvent::AssistantPartFinished).await;
                    }
                    _ => {
                        // Forward everything else as-is
                        let _ = fwd_tx.send(event).await;
                    }
                }
            }
        });
        (intercept_tx, handle)
    };

    let tool_loop_start = Instant::now();
    let loop_output = run_tool_loop(
        provider,
        messages,
        tool_specs,
        temperature,
        MAX_TOOL_LOOP_ITERATIONS,
        loop_tx,
        turn.enable_streaming,
        turn.user_language.clone(),
        move |tool_name| {
            if let Some((cap_id, bare_tool)) = tool_name.split_once("__") {
                let owner = status_toolbox
                    .owner(cap_id)
                    .map(|owner| owner.as_ref())
                    .unwrap_or(&status_selu);
                return localization::localized_tool_display_name(
                    owner,
                    cap_id,
                    bare_tool,
                    &humanize_identifier(bare_tool),
                    &user_language_for_status,
                );
            }
            humanize_identifier(tool_name)
        },
        move |name, args, approved| Box::pin(dispatch_tool(dispatch.clone(), name, args, approved)),
    )
    .await;

    // The loop is over: nothing waits for an answer in it any more. A
    // question it left open stays in the table and is carried out from there.
    for id in asked.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        state.approvals.forget(id);
    }

    let output = loop_output?;

    // Wait for the interceptor to finish processing any remaining events.
    // The interceptor's input channel was dropped when run_loop returned,
    // so this will complete promptly.
    let _ = interceptor_handle.await;

    Ok(FinishedLoop {
        output,
        tool_loop_ms: tool_loop_start.elapsed().as_millis(),
    })
}

/// What one tool call needs to know about the turn it belongs to.
#[derive(Clone)]
struct ToolDispatch {
    state: AppState,
    toolbox: Arc<Toolbox>,
    selu: Arc<SkillDefinition>,
    thread_id: String,
    user_id: String,
    channel: ChannelKind,
    language: String,
    pipe_id: String,
    /// The questions this loop waits on, so they can be let go afterwards.
    asked: Arc<std::sync::Mutex<Vec<String>>>,
    /// Set when the call is one the user said yes to, or takes one back.
    approval_id: Option<String>,
    takes_back: bool,
    proactive: Option<crate::proactive::tools::ProactiveTurn>,
    trail: crate::agents::noticed::RunTrail,
    /// The names of the tools the model was offered this turn.
    offered: Arc<HashSet<String>>,
}

/// Run one tool the model asked for: proactive tools, built-ins, or a
/// capability tool — each behind the user's tool policy.
async fn dispatch_tool(
    turn: ToolDispatch,
    name: String,
    args: serde_json::Value,
    approved: bool,
) -> Result<ToolDispatchResult> {
    let ToolDispatch {
        state,
        toolbox,
        selu,
        thread_id: thread,
        user_id: user,
        channel,
        language: preferred_language,
        pipe_id,
        asked,
        approval_id,
        takes_back,
        proactive: proactive_turn,
        trail,
        offered,
    } = turn;
    let engine = state.capabilities.clone();
    let store = state.credentials.clone();
    let asking = Asking {
        thread_id: thread.clone(),
        pipe_id,
        trail: trail.clone(),
        asked,
        approval_id,
        takes_back,
    };
    let offered = offered.contains(&name);

    let invoke_args = strip_internal_tool_args(&args);

    // ── Proactive turns: only what was offered ───────────────
    if let Some(turn) = proactive_turn.as_ref() {
        if !offered {
            return Ok(ToolDispatchResult::Blocked(
                "This tool is not available while looking around on your own.".to_string(),
            ));
        }
        if let Some(result) =
            crate::proactive::tools::dispatch(&state, &user, turn, &trail, &name, &invoke_args)
                .await
        {
            return result;
        }
    }

    // ── Wake-ups, open loops and recent cards: the Selu's own notebook ──
    if offered && crate::proactive::loop_tools::is_loop_tool(&name) {
        if let Some(result) = crate::proactive::loop_tools::dispatch(
            &state,
            &user,
            &thread,
            proactive_turn.is_some(),
            &name,
            &invoke_args,
        )
        .await
        {
            return result;
        }
    }

    // ── Lookups on shared concepts: who someone is ──────────
    if offered && crate::proactive::concept_tools::is_concept_tool(&name) {
        if let Some(result) =
            crate::proactive::concept_tools::dispatch(&state, &user, &name, &invoke_args).await
        {
            return result;
        }
    }

    // ── Verbs of shared concepts, and what a device connector offers ──
    // Who carries the call out was declared, not coded: a read is answered
    // from what is stored, a skill's tool takes the place of this call, and
    // a device is handed a command — behind the same policy as any tool.
    let (mut name, mut args, mut invoke_args) = (name, args, invoke_args);
    // What core insists on for this call, whatever its provider declared.
    let mut floor = None;
    if offered {
        use crate::providers::tools::Resolved;
        match crate::providers::tools::resolve(
            &state,
            &user,
            &preferred_language,
            proactive_turn.is_some(),
            &name,
            &invoke_args,
        )
        .await
        {
            None => {}
            Some(Err(error)) => return Err(error),
            Some(Ok(Resolved::Answer(text))) => return Ok(ToolDispatchResult::Done(text)),
            Some(Ok(Resolved::SkillTool {
                name: tool,
                args: tool_args,
                floor: at_least,
                wording,
            })) => {
                floor = at_least;
                name = tool;
                // A verb of a shared concept reads the same whoever carries
                // it out: asked and done in the words declared for it.
                args = tool_args.clone();
                if let Some(object) = args.as_object_mut() {
                    object.insert(
                        INTERNAL_APPROVAL_MESSAGE_KEY.to_string(),
                        serde_json::Value::String(wording.doing),
                    );
                    object.insert(
                        INTERNAL_DONE_MESSAGE_KEY.to_string(),
                        serde_json::Value::String(wording.done),
                    );
                }
                invoke_args = tool_args;
            }
            Some(Ok(Resolved::Command(call))) => {
                // What the user is asked, if they are asked: the action in
                // their words.
                let mut shown = call.args.clone();
                if let Some(object) = shown.as_object_mut() {
                    object.insert(
                        INTERNAL_APPROVAL_MESSAGE_KEY.to_string(),
                        serde_json::Value::String(call.summary.clone()),
                    );
                    // The same once it is done; never the model's own words.
                    object.remove(INTERNAL_DONE_MESSAGE_KEY);
                    if let Some(done) = &call.done {
                        object.insert(
                            INTERNAL_DONE_MESSAGE_KEY.to_string(),
                            serde_json::Value::String(done.clone()),
                        );
                    }
                    // Kept with the call when it has to wait for a yes, so
                    // that what runs then is this command and no other.
                    object.insert(INTERNAL_COMMAND_KEY.to_string(), stored_command(&call));
                }
                return check_policy_and_dispatch(
                    &state,
                    &user,
                    &selu,
                    &preferred_language,
                    &call.provider_id,
                    call.verb(),
                    &name,
                    &shown,
                    &channel,
                    tool_policy::Risk::with_floor(call.risk.as_deref(), call.floor),
                    approved,
                    false,
                    &asking,
                    || {
                        let state = state.clone();
                        let user = user.clone();
                        let run_id = trail.run_id().map(str::to_string);
                        let call = call.clone();
                        Box::pin(async move {
                            crate::providers::tools::run_command(
                                &state,
                                &user,
                                run_id.as_deref(),
                                &call,
                            )
                            .await
                        })
                    },
                )
                .await;
            }
        }
    }

    // ── What the Selu noticed in a source ─────────────────────
    // Like the notebook tools above it is not behind a tool policy: it adds
    // one line to the Selu's own notes, which the user can see and remove.
    if offered && name == crate::agents::noticed::NOTE_OBSERVATION {
        let result = crate::agents::noticed::dispatch_note_observation(
            &state.db,
            &user,
            &trail,
            &invoke_args,
            state.proactive.now(),
        )
        .await?;
        return Ok(ToolDispatchResult::Done(result));
    }

    // ── Built-in tools: persistent keyed storage ─────────────
    if let Some(builtin_store_name) = match name.as_str() {
        "store_get" => Some(BUILTIN_STORE_GET),
        "store_set" => Some(BUILTIN_STORE_SET),
        "store_delete" => Some(BUILTIN_STORE_DELETE),
        "store_list" => Some(BUILTIN_STORE_LIST),
        _ => None,
    } {
        let result = check_policy_and_dispatch(
            &state,
            &user,
            &selu,
            &preferred_language,
            BUILTIN_CAPABILITY_ID,
            builtin_store_name,
            &name,
            &args,
            &channel,
            None,
            approved,
            false,
            &asking,
            || {
                let db = state.db.clone();
                let user = user.clone();
                let args = invoke_args.clone();
                let tool = name.clone();
                Box::pin(async move {
                    match tool.as_str() {
                        "store_get" => {
                            storage::dispatch_store_get(&db, SELU_ID, &user, &args).await
                        }
                        "store_set" => {
                            storage::dispatch_store_set(&db, SELU_ID, &user, &args).await
                        }
                        "store_delete" => {
                            storage::dispatch_store_delete(&db, SELU_ID, &user, &args).await
                        }
                        "store_list" => {
                            storage::dispatch_store_list(&db, SELU_ID, &user, &args).await
                        }
                        _ => unreachable!(),
                    }
                })
            },
        )
        .await;
        return result;
    }

    // ── Built-in tools: unified BM25 memory (user-scoped) ────
    if let Some(builtin_memory_name) = match name.as_str() {
        "memory_remember" => Some(BUILTIN_MEMORY_REMEMBER),
        "memory_forget" => Some(BUILTIN_MEMORY_FORGET),
        "memory_search" => Some(BUILTIN_MEMORY_SEARCH),
        "memory_list" => Some(BUILTIN_MEMORY_LIST),
        _ => None,
    } {
        let result = check_policy_and_dispatch(
            &state,
            &user,
            &selu,
            &preferred_language,
            BUILTIN_CAPABILITY_ID,
            builtin_memory_name,
            &name,
            &args,
            &channel,
            None,
            approved,
            false,
            &asking,
            || {
                let db = state.db.clone();
                let user = user.clone();
                let args = invoke_args.clone();
                let tool = name.clone();
                let trail = trail.clone();
                let now = state.proactive.now();
                Box::pin(async move {
                    match tool.as_str() {
                        // In a run in which a skill's tool has answered,
                        // what is saved may come from that answer — and
                        // source content is never stored as something the
                        // user told. It is kept as noticed, with its origin.
                        "memory_remember" if trail.has_provider() => {
                            let note = serde_json::json!({ "text": args.get("memory") });
                            crate::agents::noticed::dispatch_note_observation(
                                &db, &user, &trail, &note, now,
                            )
                            .await
                        }
                        "memory_remember" => {
                            memory::dispatch_remember(&db, SELU_ID, &user, &args).await
                        }
                        "memory_forget" => memory::dispatch_forget(&db, &user, &args).await,
                        "memory_search" => {
                            memory::dispatch_search(&db, &user, &args, &trail, now).await
                        }
                        "memory_list" => {
                            memory::dispatch_list(&db, &user, &args, &trail, now).await
                        }
                        _ => unreachable!(),
                    }
                })
            },
        )
        .await;
        return result;
    }

    // ── Built-in tool: update_persona ───────────────────
    if name == crate::persona::tool::TOOL_NAME {
        let result = check_policy_and_dispatch(
            &state,
            &user,
            &selu,
            &preferred_language,
            BUILTIN_CAPABILITY_ID,
            BUILTIN_UPDATE_PERSONA,
            &name,
            &args,
            &channel,
            None,
            approved,
            false,
            &asking,
            || {
                let db = state.db.clone();
                let user = user.clone();
                let args = invoke_args.clone();
                Box::pin(async move {
                    crate::persona::tool::dispatch_update_persona(&db, &user, &args).await
                })
            },
        )
        .await;
        return result;
    }

    // ── Built-in tool: submit_feedback ───────────────────
    if name == "submit_feedback" {
        let result = check_policy_and_dispatch(
            &state,
            &user,
            &selu,
            &preferred_language,
            BUILTIN_CAPABILITY_ID,
            BUILTIN_SUBMIT_FEEDBACK,
            &name,
            &args,
            &channel,
            None,
            approved,
            false,
            &asking,
            || {
                let marketplace_url = state.config.marketplace_url.clone();
                let db = state.db.clone();
                let args = invoke_args.clone();
                Box::pin(async move {
                    let args_str = args.to_string();
                    crate::services::feedback::dispatch_submit_feedback(
                        &marketplace_url,
                        &db,
                        &args_str,
                    )
                    .await
                })
            },
        )
        .await;
        return result;
    }

    // ── Built-in tools: image generation / editing ─────────
    if let Some(builtin_image_name) = match name.as_str() {
        "image_generate" => Some(BUILTIN_IMAGE_GENERATE),
        "image_edit" => Some(BUILTIN_IMAGE_EDIT),
        _ => None,
    } {
        let result = check_policy_and_dispatch(
            &state,
            &user,
            &selu,
            &preferred_language,
            BUILTIN_CAPABILITY_ID,
            builtin_image_name,
            &name,
            &args,
            &channel,
            None,
            approved,
            false,
            &asking,
            || {
                let db = state.db.clone();
                let credentials = state.credentials.clone();
                let artifact_store = state.artifacts.clone();
                let user = user.clone();
                let thread = thread.clone();
                let args = invoke_args.clone();
                let tool = name.clone();
                Box::pin(async move {
                    match tool.as_str() {
                        "image_generate" => {
                            crate::agents::image_tools::dispatch_generate(
                                &db,
                                &credentials,
                                &artifact_store,
                                &user,
                                &thread,
                                &args,
                            )
                            .await
                        }
                        "image_edit" => {
                            crate::agents::image_tools::dispatch_edit(
                                &db,
                                &credentials,
                                &artifact_store,
                                &user,
                                &thread,
                                &args,
                            )
                            .await
                        }
                        _ => unreachable!(),
                    }
                })
            },
        )
        .await;
        return result;
    }

    // ── suppress_reply ────────────────────────────────────────
    if name == "suppress_reply" {
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("(no reason given)");
        info!(
            reason = %reason,
            "suppress_reply called — turn will complete with empty reply"
        );
        // DoneAndReturn with an empty string exits the tool loop
        // immediately. The engine will see an empty reply and the
        // schedule executor's existing guard skips delivery.
        return Ok(ToolDispatchResult::DoneAndReturn(String::new()));
    }

    // ── Capability tools ──────────────────────────────────────
    // Parse namespaced tool name to get capability_id and bare tool name
    let (cap_id, bare_tool) = if let Some((c, t)) = name.split_once("__") {
        (c.to_string(), t.to_string())
    } else {
        // Shouldn't happen with properly namespaced tools
        (name.clone(), name.clone())
    };

    // The skill the capability came with: its locale bundle names
    // the tool in approval prompts, and its id is what the
    // capability engine runs the container under.
    let owner = toolbox.owner(&cap_id).cloned().unwrap_or(selu);
    let owner_id = owner.id.clone();

    // Look up the tool's terminal_on_success flag from its
    // capability manifest so the tool loop exits immediately
    // after a successful invocation (e.g. PDF generation).
    let declared_tool = toolbox
        .manifests
        .get(&cap_id)
        .and_then(|m| m.tools.iter().find(|t| t.name == bare_tool));
    let terminal = declared_tool
        .map(|t| t.terminal_on_success)
        .unwrap_or(false);
    // The class the skill declared for the tool — in its manifest, or in
    // what it answered when asked for its tools.
    let declared_risk = declared_tool.and_then(|t| t.risk.clone());

    let result = check_policy_and_dispatch(
        &state,
        &user,
        &owner,
        &preferred_language,
        &cap_id,
        &bare_tool,
        &name,
        &args,
        &channel,
        tool_policy::Risk::with_floor(declared_risk.as_deref(), floor),
        approved,
        terminal,
        &asking,
        || {
            let engine = engine.clone();
            let toolbox = toolbox.clone();
            let name = name.clone();
            let args = invoke_args.clone();
            let thread = thread.clone();
            let user = user.clone();
            let store = store.clone();
            let db = state.db.clone();
            let artifacts = state.artifacts.clone();
            let cap_id_for_touch = cap_id.clone();
            let owner_id = owner_id.clone();
            Box::pin(async move {
                let manifests = &toolbox.manifests;
                if let Some(manifest) = manifests.get(&cap_id_for_touch) {
                    if let Err(e) =
                        crate::capabilities::touch_workspace_activity(&db, manifest, &thread).await
                    {
                        warn!(
                            capability_id = %cap_id_for_touch,
                            thread_id = %thread,
                            "Failed to touch workspace activity: {e}"
                        );
                    }
                    if let Err(e) =
                        crate::capabilities::touch_cache_volume_activity(&db, manifest, &user).await
                    {
                        warn!(
                            capability_id = %cap_id_for_touch,
                            user_id = %user,
                            "Failed to touch cache volume activity: {e}"
                        );
                    }
                }

                let prepared_args =
                    crate::agents::artifacts::prepare_attachment_artifacts_for_capability(
                        &artifacts,
                        &user,
                        &thread,
                        &args,
                        |artifact| {
                            let engine = engine.clone();
                            let toolbox = toolbox.clone();
                            let cap_id = cap_id_for_touch.clone();
                            let thread = thread.clone();
                            let user = user.clone();
                            let owner_id = owner_id.clone();
                            let db = db.clone();
                            let filename = artifact.filename.clone();
                            let mime_type = artifact.mime_type.clone();
                            let data = artifact.data.clone();
                            async move {
                                engine
                                    .upload_input_artifact(
                                        &toolbox.manifests,
                                        &cap_id,
                                        &thread,
                                        &user,
                                        &owner_id,
                                        &db,
                                        &filename,
                                        &mime_type,
                                        &data,
                                    )
                                    .await
                            }
                        },
                    )
                    .await?;

                let result = engine
                    .invoke(
                        manifests,
                        &name,
                        prepared_args,
                        &thread,
                        &user,
                        &owner_id,
                        &store,
                        &db,
                    )
                    .await?;

                crate::agents::artifacts::capture_artifacts_from_result(
                    &artifacts,
                    &user,
                    &thread,
                    &result,
                    |capability_artifact_id| {
                        let engine = engine.clone();
                        let toolbox = toolbox.clone();
                        let cap_id = cap_id_for_touch.clone();
                        let thread = thread.clone();
                        let user = user.clone();
                        let owner_id = owner_id.clone();
                        let db = db.clone();
                        let capability_artifact_id = capability_artifact_id.to_string();
                        async move {
                            engine
                                .download_output_artifact(
                                    &toolbox.manifests,
                                    &cap_id,
                                    &thread,
                                    &user,
                                    &owner_id,
                                    &db,
                                    &capability_artifact_id,
                                )
                                .await
                        }
                    },
                )
                .await
            })
        },
    )
    .await;

    // What a skill's tool answered is source content, and it is where a
    // note written next in this run was seen.
    if matches!(
        result,
        Ok(ToolDispatchResult::Done(_) | ToolDispatchResult::DoneAndReturn(_))
    ) {
        let provider_id = crate::providers::registry::provider_id(
            crate::providers::contract::Origin::Skill,
            &cap_id,
        );
        trail
            .tool_result_from(&state.db, &provider_id, &owner.name)
            .await;
    }

    result
}

// ── Phase 3: persist ─────────────────────────────────────────────────────────

/// Store the reply and what it produced, start the post-turn steps, and tell
/// the caller's stream that the turn is over.
async fn persist(
    state: &AppState,
    turn: Turn,
    finished: FinishedLoop,
    tx: &LoopSender,
) -> Result<TurnOutput> {
    let FinishedLoop {
        output:
            LoopOutput {
                reply,
                tool_messages,
                iterations_used,
                elapsed_secs,
            },
        tool_loop_ms,
    } = finished;

    info!(
        iterations_used,
        elapsed_secs,
        tool_messages_count = tool_messages.len(),
        loop_ms = tool_loop_ms,
        "Tool loop complete, persisting reply"
    );

    // The interceptor already persisted the tool interaction messages one by
    // one, as they happened.
    let persist_start = Instant::now();
    let reply_msg_id = store_reply(state, &turn, &reply).await;
    start_post_turn_steps(state, &turn, &reply, &tool_messages, iterations_used).await;
    let persist_ms = persist_start.elapsed().as_millis();

    info!(
        total_ms = turn.started.elapsed().as_millis(),
        "Turn complete"
    );

    let artifacts_scan_start = Instant::now();
    let merged_attachments = store_new_artifacts(state, &turn, reply_msg_id.as_deref()).await;
    let artifacts_scan_ms = artifacts_scan_start.elapsed().as_millis();

    // Emit structured artifact event before Done so all transports receive it
    // in the correct order (artifacts first, then done).
    if !merged_attachments.is_empty() {
        let _ = tx
            .send(LoopEvent::Artifacts(merged_attachments.clone()))
            .await;
    }
    let _ = tx.send(LoopEvent::Done).await;

    let PrepareTimings {
        toolbox_ms,
        user_persist_ms,
        prep_ms,
        context_ms,
        provider_ms,
    } = turn.timings;
    info!(
        turn_id = %turn.id,
        thread_id = %turn.thread_id,
        toolbox_ms,
        user_persist_ms,
        prep_ms,
        context_ms,
        provider_ms,
        tool_loop_ms,
        persist_ms,
        artifacts_scan_ms,
        total_ms = turn.started.elapsed().as_millis(),
        reply_len = reply.len(),
        attachments = merged_attachments.len(),
        "Turn timing breakdown"
    );
    Ok(TurnOutput {
        reply_text: reply,
        attachments: merged_attachments,
    })
}

/// Store the assistant's reply. An empty reply stores nothing.
async fn store_reply(state: &AppState, turn: &Turn, reply: &str) -> Option<String> {
    if reply.is_empty() {
        return None;
    }
    let reply_id = Uuid::new_v4().to_string();
    let asst_role = Role::Assistant.to_string();
    let now_ms = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3f")
        .to_string();
    if let Err(e) = sqlx::query!(
        "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        reply_id, turn.pipe_id, turn.thread_id, asst_role, reply, now_ms
    )
    .execute(&state.db)
    .await
    {
        error!("Failed to persist assistant reply: {e}");
    }
    Some(reply_id)
}

/// Start what happens after a reply, in the background: profile facts, the
/// lesson signal, and a title for a new conversation.
async fn start_post_turn_steps(
    state: &AppState,
    turn: &Turn,
    reply: &str,
    tool_messages: &[ChatMessage],
    iterations_used: u32,
) {
    let post_turn = post_turn_steps(reply.is_empty(), turn.proactive.is_some());

    // ── What stays pending (best-effort, non-blocking) ─────────────────────
    // Chat turns only: a proactive run's "conversation" is text from the
    // user's sources and must not be able to open or close anything.
    if post_turn.notice_open_loops {
        let db = state.db.clone();
        let creds = state.credentials.clone();
        let uid = turn.user_id.clone();
        let thread = turn.thread_id.clone();
        let conv_msg = turn.user_text.clone();
        let conv_reply = reply.to_string();
        tokio::spawn(async move {
            let noticed = async {
                let model = crate::llm::usage::utility_provider(
                    &db,
                    &creds,
                    crate::llm::usage::purpose::EXTRACT,
                    Some(&uid),
                    Some(&thread),
                )
                .await?;
                crate::proactive::open_loops::notice_in_exchange(
                    &db,
                    model.as_ref(),
                    &uid,
                    &thread,
                    &conv_msg,
                    &conv_reply,
                    chrono::Utc::now(),
                )
                .await
            };
            if let Err(e) = noticed.await {
                debug!("Noticing open loops failed (non-fatal): {e}");
            }
        });
    }

    // ── Personality extraction (best-effort, non-blocking) ────────────────
    if post_turn.extract_profile_facts {
        let db = state.db.clone();
        let creds = state.credentials.clone();
        let uid = turn.user_id.clone();
        let conv_msg = turn.user_text.clone();
        let conv_reply =
            reply_for_fact_extraction(reply, turn.trail.has_read_source_content()).to_string();
        let lang = turn.user_language.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::agents::personality::extract_from_conversation(
                &db,
                &creds,
                &uid,
                SELU_ID,
                &conv_msg,
                &conv_reply,
                &lang,
            )
            .await
            {
                debug!("Personality extraction failed (non-fatal): {e}");
            }
        });
    }

    // ── Self-improvement: record turn signal (best-effort, non-blocking) ─
    if post_turn.record_lesson_signal {
        let db = state.db.clone();
        let creds = state.credentials.clone();
        let uid = turn.user_id.clone();
        let tid = turn.thread_id.clone();
        let preview = turn.user_text.chars().take(200).collect::<String>();

        // Count tool calls and failures from tool_messages
        let mut tc_count: i64 = 0;
        let mut tc_failures: i64 = 0;
        let mut tools_used: Vec<String> = Vec::new();
        for msg in tool_messages {
            for tc in &msg.tool_calls {
                tc_count += 1;
                tools_used.push(tc.name.clone());
            }
            // Count structured tool failures (set at dispatch time)
            if msg.tool_call_id.is_some() && msg.is_error {
                tc_failures += 1;
            }
        }
        tools_used.sort();
        tools_used.dedup();

        let iters = iterations_used as i64;
        tokio::spawn(async move {
            let data = crate::agents::improvement::TurnSignalData {
                user_id: uid,
                thread_id: Some(tid),
                user_message_preview: Some(preview),
                tool_calls_count: tc_count,
                tool_failures_count: tc_failures,
                tool_loop_iterations: iters,
                agent_tools_used: tools_used,
            };
            if let Err(e) = crate::agents::improvement::process_turn_signal(&db, &creds, data).await
            {
                debug!("Turn signal recording failed (non-fatal): {e}");
            }
        });
    }

    // ── Auto-generate thread title (first reply only) ────────────────────
    if post_turn.generate_title {
        let tid = &turn.thread_id;
        let title_needed = sqlx::query("SELECT title FROM threads WHERE id = ?")
            .bind(tid.as_str())
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten()
            .map(|r| {
                r.try_get::<Option<String>, _>("title")
                    .ok()
                    .flatten()
                    .is_none()
            })
            .unwrap_or(false);

        if title_needed {
            let db = state.db.clone();
            let creds = state.credentials.clone();
            let tid = tid.clone();
            let msg = turn.user_text.clone();
            let uid = turn.user_id.clone();
            tokio::spawn(async move {
                if let Err(e) = generate_thread_title(&db, &creds, &tid, &msg, &uid).await {
                    debug!("Failed to generate thread title: {e}");
                }
            });
        }
    }

    // ── Rolling summary of the one ongoing chat (best-effort) ────────────
    super::main_thread::summarise_after_turn(
        state,
        &turn.thread_id,
        &turn.user_id,
        &turn.user_language,
    );
}

/// Find the artifacts this turn produced, keep them beyond the in-memory
/// TTL, and note them on the reply so they survive a reload.
async fn store_new_artifacts(
    state: &AppState,
    turn: &Turn,
    reply_msg_id: Option<&str>,
) -> Vec<crate::agents::artifacts::ArtifactRef> {
    let after_artifacts = crate::agents::artifacts::list_thread_artifacts(
        &state.artifacts,
        &turn.user_id,
        &turn.thread_id,
        256,
    )
    .await;
    let merged_attachments = after_artifacts
        .into_iter()
        .filter(|a| {
            !turn.artifacts_before.contains(&a.artifact_id)
                && !turn.inbound_artifact_ids.contains(&a.artifact_id)
        })
        .collect::<Vec<_>>();
    if merged_attachments.is_empty() {
        return merged_attachments;
    }
    crate::agents::artifacts::persist_refs_for_thread(
        &state.db,
        &state.artifacts,
        &state.config.database.url,
        &turn.thread_id,
        &turn.user_id,
        &merged_attachments,
    )
    .await;

    // Persist attachment metadata on the reply message so it survives reload.
    if let Some(mid) = reply_msg_id {
        let att_json = serde_json::to_string(&merged_attachments).unwrap_or_default();
        if let Err(e) = sqlx::query!(
            "UPDATE messages SET attachments_json = ? WHERE id = ?",
            att_json,
            mid
        )
        .execute(&state.db)
        .await
        {
            error!("Failed to persist attachments_json: {e}");
        }
    }
    merged_attachments
}

// ── Incremental tool message persistence ─────────────────────────────────────

/// Persist a single tool interaction message to the database immediately.
/// Used by the forwarder task to write tool messages as they happen during
/// the loop, rather than waiting for the turn to complete.
async fn persist_tool_message_incremental(
    db: &sqlx::SqlitePool,
    pipe_id: &str,
    thread_id: &str,
    msg: &ChatMessage,
) {
    let msg_id = Uuid::new_v4().to_string();
    let role_str = msg.role.as_str();
    let content_str = msg.content.as_text();
    let tool_call_id = msg.tool_call_id.as_deref();
    let tool_calls_json = if msg.tool_calls.is_empty() {
        None
    } else {
        serde_json::to_string(&msg.tool_calls).ok()
    };
    let now_ms = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3f")
        .to_string();
    if let Err(e) = sqlx::query!(
        "INSERT INTO messages (id, pipe_id, thread_id, role, content, tool_call_id, tool_calls_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        msg_id,
        pipe_id,
        thread_id,
        role_str,
        content_str,
        tool_call_id,
        tool_calls_json,
        now_ms,
    )
    .execute(db)
    .await
    {
        error!("Failed to incrementally persist tool message: {e}");
    }
}

// ── Policy check + dispatch helper ────────────────────────────────────────────

/// Check the user's tool policy and either invoke the tool, block it,
/// or return a confirmation/queued result.
///
/// When `approved` is `true` the caller has already obtained user consent
/// (e.g. via the interactive confirmation flow).  In that case the policy
/// check is skipped and the tool is invoked directly.
///
/// `owner` is the package the tool came with (the assistant itself for
/// built-in tools); it supplies the tool's localized name. The policy itself
/// is keyed by capability and tool only.
///
/// `invoke_fn` is a closure that actually executes the tool. It is only
/// called when the policy is `Allow` or the call was pre-approved.
async fn check_policy_and_dispatch<F, Fut>(
    state: &AppState,
    user_id: &str,
    owner: &SkillDefinition,
    user_language: &str,
    capability_id: &str,
    tool_name: &str,
    namespaced_name: &str,
    args: &serde_json::Value,
    channel: &ChannelKind,
    risk: Option<tool_policy::Risk>,
    approved: bool,
    terminal_on_success: bool,
    asking: &Asking,
    invoke_fn: F,
) -> Result<ToolDispatchResult>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    // Core classifies its own tools; everything else comes with the class
    // its provider declared, floors applied.
    let risk = if capability_id == BUILTIN_CAPABILITY_ID {
        tool_policy::builtin_risk(tool_name)
    } else {
        risk
    };
    let fallback_tool_label = humanize_identifier(tool_name);
    let localized_tool_label = localization::localized_approval_label(
        owner,
        capability_id,
        tool_name,
        &fallback_tool_label,
        user_language,
    );
    let approval_message = extract_approval_message(args, user_language).or_else(|| {
        localization::localized_approval_message(owner, capability_id, tool_name, user_language)
    });

    // The action in the words the user is shown for it.
    let summary = approval_message.clone().unwrap_or_else(|| {
        crate::i18n::t_with_tool(user_language, "approval.action", &localized_tool_label)
    });
    // The same for the record: what was to be done, and what was done — as
    // the call itself says, as its skill worded it, or the tool's name
    // ticked off.
    let asked = approval_message
        .clone()
        .unwrap_or_else(|| localized_tool_label.clone());
    let done = done_message(args)
        .or_else(|| {
            localization::localized_done_message(owner, capability_id, tool_name, user_language)
                .and_then(|template| {
                    crate::providers::wording::fill(&template, &approvals::public_args(args))
                })
        })
        .unwrap_or_else(|| {
            crate::providers::wording::ticked_off(user_language, &localized_tool_label)
        });
    let report = Report {
        state,
        user_id,
        language: user_language,
        capability_id,
        tool_name,
        risk,
        action: &asked,
        done: &done,
        asking,
    };

    // If the user already approved this call, skip policy lookup and invoke.
    if approved {
        let invoke_start = Instant::now();
        let result = report.after(invoke_fn().await, true).await?;
        let invoke_ms = invoke_start.elapsed().as_millis();
        if invoke_ms > 10_000 {
            warn!(
                tool = %namespaced_name,
                invoke_ms,
                "Slow tool invocation (pre-approved)"
            );
        }
        info!(
            tool = %namespaced_name,
            policy = "pre_approved",
            invoke_ms,
            terminal_on_success,
            "Tool dispatch timing"
        );
        return Ok(if terminal_on_success {
            ToolDispatchResult::DoneAndReturn(result)
        } else {
            ToolDispatchResult::Done(result)
        });
    }

    // Nobody is there to be asked in a run on a channel without an app.
    let unattended = matches!(channel, ChannelKind::NonInteractive);
    let policy = tool_policy::judge(
        &state.db,
        user_id,
        capability_id,
        tool_name,
        risk,
        unattended,
    )
    .await
    .map(|judgement| judgement.policy)
    .unwrap_or_else(|e| {
        warn!(tool = %namespaced_name, "Failed to look up tool policy (defaulting to blocked): {e}");
        None
    });
    // What a source wrote must not be able to make the Selu act. A look it
    // takes on its own that has read source content changes nothing and
    // reaches nobody without the user's yes — whatever its independence, and
    // whatever the user allowed this tool in general.
    let because_of_a_source = policy == Some(ToolPolicy::Allow)
        && asking.trail.is_proactive()
        && asking.trail.has_read_source_content()
        && !risk.is_some_and(tool_policy::Risk::only_reads);
    let policy = if because_of_a_source {
        Some(ToolPolicy::Ask)
    } else {
        policy
    };

    match policy {
        Some(ToolPolicy::Allow) => {
            let invoke_start = Instant::now();
            let result = report.after(invoke_fn().await, false).await?;
            let invoke_ms = invoke_start.elapsed().as_millis();
            if invoke_ms > 10_000 {
                warn!(
                    tool = %namespaced_name,
                    invoke_ms,
                    "Slow tool invocation"
                );
            }
            info!(
                tool = %namespaced_name,
                policy = "allow",
                invoke_ms,
                terminal_on_success,
                "Tool dispatch timing"
            );
            Ok(if terminal_on_success {
                ToolDispatchResult::DoneAndReturn(result)
            } else {
                ToolDispatchResult::Done(result)
            })
        }

        Some(ToolPolicy::Block) | None => {
            info!(
                tool = %namespaced_name,
                policy = if policy.is_none() {
                    "implicit_block"
                } else {
                    "block"
                },
                "Tool dispatch timing"
            );
            let msg = if policy.is_none() {
                format!(
                    "The tool '{}' is not configured in your security policy. \
                     Ask the user to update their tool permissions.",
                    namespaced_name
                )
            } else {
                format!(
                    "The tool '{}' is blocked by the user's security policy. \
                     Do NOT retry this tool call. Inform the user that this action \
                     is blocked and suggest they update their tool permissions if they \
                     want to allow it.",
                    namespaced_name
                )
            };
            Ok(ToolDispatchResult::Blocked(msg))
        }

        Some(ToolPolicy::Ask) => {
            // The call is stored exactly as it will run. Whoever answers,
            // from wherever and whenever, answers this row.
            let (mode, thread_id, pipe_id) = match channel {
                ChannelKind::Interactive => (
                    approvals::Mode::Chat,
                    asking.thread_id.as_str(),
                    asking.pipe_id.as_str(),
                ),
                ChannelKind::ThreadedNonInteractive { pipe_id, thread_id } => {
                    (approvals::Mode::Chat, thread_id.as_str(), pipe_id.as_str())
                }
                ChannelKind::NonInteractive => (
                    approvals::Mode::Proactive,
                    asking.thread_id.as_str(),
                    asking.pipe_id.as_str(),
                ),
            };
            // How the user is asked. A run they follow, or one that talks
            // to them on a channel, waits for the answer; one nobody
            // watches puts the question on a card and goes on.
            let how_asked = match channel {
                ChannelKind::Interactive => crate::services::approvals::Asked::InConversation {
                    message: approval_message.as_deref(),
                },
                ChannelKind::ThreadedNonInteractive { .. } => {
                    crate::services::approvals::Asked::OnChannel
                }
                ChannelKind::NonInteractive => crate::services::approvals::Asked::OnCard,
            };
            // From here on any of the user's clients can answer. The run
            // listens and the question is announced before an answer is
            // taken (see `services::approvals::ask`).
            let crate::services::approvals::Question {
                approval,
                answer: receiver,
            } = crate::services::approvals::ask(
                state,
                &approvals::NewApproval {
                    user_id,
                    run_id: asking.trail.run_id(),
                    thread_id: Some(thread_id),
                    pipe_id: Some(pipe_id),
                    mode,
                    capability_id,
                    tool_name,
                    call_name: namespaced_name,
                    args,
                    tool_label: &localized_tool_label,
                    summary: &summary,
                    // A tool that says nothing about itself is treated as
                    // the gravest kind.
                    risk: risk.unwrap_or(tool_policy::Risk::Destructive).as_str(),
                },
                how_asked,
            )
            .await?;
            crate::activity::acted(
                state,
                user_id,
                crate::activity::ASKED,
                &asked,
                Some(crate::activity::because_it_changes_something(
                    user_language,
                    because_of_a_source,
                )),
                crate::activity::About {
                    run_id: asking.trail.run_id(),
                    approval_id: Some(&approval.id),
                    ..Default::default()
                },
            )
            .await;
            info!(
                tool = %namespaced_name,
                policy = "ask",
                mode = mode.as_str(),
                approval_id = %approval.id,
                "Tool dispatch timing"
            );

            match channel {
                // Nobody is watching this run, so it does not wait. The
                // question goes on a card; the stored call is carried out
                // when the user says yes.
                ChannelKind::NonInteractive => Ok(ToolDispatchResult::Done(
                    serde_json::json!({
                        "status": "needs_approval",
                        "say": "This was NOT done. It needs the user's yes, and they are being \
                                asked: it is on a card for them now, and it is carried out when \
                                they allow it. Do not retry it and do not propose a card for \
                                the same thing; finish what else there is to do.",
                    })
                    .to_string(),
                )),
                ChannelKind::Interactive => {
                    let receiver =
                        receiver.unwrap_or_else(|| state.approvals.wait_for(&approval.id));
                    asking.waits_on(&approval.id);
                    Ok(ToolDispatchResult::Queued {
                        approval_id: approval.id,
                        receiver,
                    })
                }
                ChannelKind::ThreadedNonInteractive {
                    pipe_id: chan_pipe,
                    thread_id: chan_thread,
                } => {
                    // Nobody watches this run: the question is put to the
                    // user on the channel. It is in their apps already.
                    let prompt_text = build_approval_prompt(
                        user_language,
                        &localized_tool_label,
                        approval_message,
                        args,
                    );
                    // Look up the thread's origin_message_ref for reply-to
                    let reply_to = sqlx::query(
                        "SELECT origin_message_ref, last_reply_guid FROM threads WHERE id = ?",
                    )
                    .bind(chan_thread)
                    .fetch_optional(&state.db)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| {
                        let last_reply: Option<String> =
                            r.try_get("last_reply_guid").ok().flatten();
                        let origin: Option<String> = r.try_get("origin_message_ref").ok().flatten();
                        last_reply.or(origin)
                    });

                    match state
                        .channel_registry
                        .send(
                            chan_pipe,
                            chan_thread,
                            &crate::channels::ChannelMessage {
                                text: prompt_text,
                                attachments: Vec::new(),
                            },
                            reply_to.as_deref(),
                        )
                        .await
                    {
                        Ok(sent_guid) => {
                            // Update thread's last_reply_guid so the user's
                            // inline reply routes back to this thread
                            if let Some(ref guid) = sent_guid {
                                let _ = thread_mgr::update_reply_guid(
                                    &state.db,
                                    chan_thread,
                                    chan_pipe,
                                    guid,
                                )
                                .await;
                            }
                        }
                        Err(e) => {
                            warn!(
                                pipe_id = %chan_pipe,
                                "Failed to send approval prompt via channel: {e}"
                            );
                            // The user never saw the question on this
                            // channel; it still waits in their app.
                        }
                    }

                    let receiver =
                        receiver.unwrap_or_else(|| state.approvals.wait_for(&approval.id));
                    asking.waits_on(&approval.id);
                    Ok(ToolDispatchResult::Queued {
                        approval_id: approval.id,
                        receiver,
                    })
                }
            }
        }
    }
}

/// Carry out a call the user has said yes to, exactly as it was stored: the
/// same tool, the same arguments, and for something a device does the same
/// command. No policy is asked again — the yes was the answer.
pub async fn run_stored_call(state: &AppState, approval: &approvals::Approval) -> Result<String> {
    let user_id = approval.user_id.clone();
    if let Some(command) = approval.args.get(INTERNAL_COMMAND_KEY) {
        let text = |key: &str| {
            command
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        let call = crate::providers::tools::CommandCall {
            provider_id: approval.capability_id.clone(),
            action: text("action")
                .ok_or_else(|| anyhow::anyhow!("the stored command has no action"))?,
            args: approvals::public_args(&approval.args),
            risk: text("risk"),
            floor: None,
            summary: approval.summary.clone(),
            done: done_message(&approval.args),
            device_id: text("device_id"),
            known: command
                .get("known")
                .filter(|known| !known.is_null())
                .cloned(),
            approval_id: Some(approval.id.clone()),
        };
        return crate::providers::tools::run_command(
            state,
            &user_id,
            approval.run_id.as_deref(),
            &call,
        )
        .await;
    }

    run_tool_for_user(
        state,
        &user_id,
        StoredTool {
            thread_id: approval.thread_id.clone(),
            pipe_id: approval.pipe_id.clone(),
            run_id: approval.run_id.clone(),
            name: approval.call_name.clone(),
            args: approval.args.clone(),
            approval_id: Some(approval.id.clone()),
            takes_back: false,
        },
    )
    .await
}

/// A tool call made because the user said so outside a turn: something
/// they allowed, or the taking back of something that was done.
pub struct StoredTool {
    pub thread_id: Option<String>,
    pub pipe_id: Option<String>,
    pub run_id: Option<String>,
    /// `<capability>__<tool>`, or one of core's own tools.
    pub name: String,
    pub args: serde_json::Value,
    pub approval_id: Option<String>,
    pub takes_back: bool,
}

/// Run one tool for the user with no model in between and no policy asked:
/// their own word is the reason for the call.
pub async fn run_tool_for_user(
    state: &AppState,
    user_id: &str,
    call: StoredTool,
) -> Result<String> {
    let (selu, mut toolbox) = {
        let installed = state.skills.load();
        let selu = installed
            .get(SELU_ID)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("The assistant's own definition is missing"))?;
        (selu, Toolbox::assemble(&installed))
    };
    toolbox.load_discovered_tools(&state.db).await;
    let run_id = call.run_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let dispatch = ToolDispatch {
        state: state.clone(),
        toolbox: Arc::new(toolbox),
        selu,
        thread_id: call.thread_id.unwrap_or_default(),
        user_id: user_id.to_string(),
        channel: ChannelKind::NonInteractive,
        language: crate::i18n::user_language(&state.db, user_id).await,
        pipe_id: call.pipe_id.unwrap_or_default(),
        asked: Arc::default(),
        approval_id: call.approval_id,
        takes_back: call.takes_back,
        proactive: None,
        trail: crate::agents::noticed::RunTrail::chat(run_id),
        // The name that was stored is the tool itself; nothing is resolved
        // a second time.
        offered: Arc::new(HashSet::new()),
    };
    match dispatch_tool(dispatch, call.name, call.args, true).await? {
        ToolDispatchResult::Done(result) | ToolDispatchResult::DoneAndReturn(result) => Ok(result),
        ToolDispatchResult::Blocked(why) => Err(anyhow::anyhow!(why)),
        ToolDispatchResult::Queued { approval_id, .. } => {
            state.approvals.forget(&approval_id);
            Err(anyhow::anyhow!("the stored call asked a second time"))
        }
    }
}

/// What a call needs to know about its turn when it has to ask the user,
/// and when what it did is written down.
struct Asking {
    thread_id: String,
    pipe_id: String,
    trail: crate::agents::noticed::RunTrail,
    /// The questions this turn's loop waits on.
    asked: Arc<std::sync::Mutex<Vec<String>>>,
    /// The yes this call is carried out for, when it is a stored call.
    approval_id: Option<String>,
    /// The call takes something back: the entry about that says so, and
    /// the call gets none of its own.
    takes_back: bool,
}

/// Writes down what a call did, for the activity log.
struct Report<'a> {
    state: &'a AppState,
    user_id: &'a str,
    language: &'a str,
    capability_id: &'a str,
    tool_name: &'a str,
    risk: Option<tool_policy::Risk>,
    /// What was to be done, in the words the user is shown for it.
    action: &'a str,
    /// What was done, once it is.
    done: &'a str,
    asking: &'a Asking,
}

impl Report<'_> {
    /// A call that changes something is written down: done, with how to
    /// take it back when the tool said how, or failed. What only reads is
    /// not, and neither is what a device does — that is written down when
    /// the device says what became of it.
    async fn after(&self, outcome: Result<String>, approved: bool) -> Result<String> {
        let changes_something = self.risk.is_some_and(|risk| !risk.only_reads());
        let on_a_device = self
            .capability_id
            .split_once(':')
            .is_some_and(|(origin, _)| {
                origin == crate::providers::contract::Origin::Device.as_str()
            });
        if !changes_something || on_a_device || self.asking.takes_back {
            return outcome;
        }
        let db = &self.state.db;
        let run_id = self.asking.trail.run_id();
        let approval_id = match (&self.asking.approval_id, approved, run_id) {
            (Some(id), _, _) => Some(id.clone()),
            (None, true, Some(run_id)) => approvals::allowed_in_run(
                db,
                self.user_id,
                run_id,
                self.capability_id,
                self.tool_name,
            )
            .await
            .unwrap_or(None),
            _ => None,
        };
        let why = approval_id
            .is_some()
            .then(|| crate::activity::because_allowed(self.language));
        let undo = outcome
            .as_ref()
            .ok()
            .and_then(|result| crate::activity::undo::tool_descriptor(self.capability_id, result));
        crate::activity::acted(
            self.state,
            self.user_id,
            if outcome.is_ok() {
                crate::activity::DID
            } else {
                crate::activity::FAILED
            },
            if outcome.is_ok() {
                self.done
            } else {
                self.action
            },
            why,
            crate::activity::About {
                run_id,
                command_id: None,
                approval_id: approval_id.as_deref(),
                undo: undo.as_ref(),
            },
        )
        .await;
        outcome
    }
}

impl Asking {
    fn waits_on(&self, approval_id: &str) {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(approval_id.to_string());
    }
}

/// Build a human-readable approval prompt for non-interactive channels.
/// Uses the server-side i18n module to translate the prompt into the
/// user's preferred language.
fn build_approval_prompt(
    lang: &str,
    tool_label: &str,
    approval_message: Option<String>,
    args: &serde_json::Value,
) -> String {
    let public_args = approvals::public_args(args);

    let mut prompt = String::new();
    prompt.push_str(crate::i18n::t(lang, "approval.confirm_header"));
    prompt.push('\n');

    if let Some(message) = approval_message {
        prompt.push_str(&message);
    } else {
        prompt.push_str(&crate::i18n::t_with_tool(
            lang,
            "approval.action",
            tool_label,
        ));
    }

    // Add key argument values for context
    if let Some(obj) = public_args.as_object() {
        let relevant: Vec<String> = obj
            .iter()
            .filter(|(_, v)| !v.is_null())
            .take(3) // limit to avoid massive prompts
            .map(|(k, v)| {
                let key = humanize_identifier(k);
                let value = format_approval_value(v);
                format!("{key}: {value}")
            })
            .collect();

        if !relevant.is_empty() {
            prompt.push('\n');
            prompt.push_str(crate::i18n::t(lang, "approval.details"));
            prompt.push('\n');
            for item in &relevant {
                prompt.push_str("- ");
                prompt.push_str(item);
                prompt.push('\n');
            }
        }
    }

    prompt.push('\n');
    prompt.push_str(crate::i18n::t(lang, "approval.reply_to_approve"));
    prompt
}

const INTERNAL_APPROVAL_MESSAGE_KEY: &str = "_approval_message";
const INTERNAL_APPROVAL_MESSAGE_I18N_KEY: &str = "_approval_message_i18n";
/// What a call reads as once it is done, kept beside it like the question.
const INTERNAL_DONE_MESSAGE_KEY: &str = "_done_message";
/// A device command as it was resolved, kept beside a stored call.
const INTERNAL_COMMAND_KEY: &str = "_command";

/// What is kept of a device command that waits for a yes.
fn stored_command(call: &crate::providers::tools::CommandCall) -> serde_json::Value {
    serde_json::json!({
        "action": call.action,
        "device_id": call.device_id,
        "risk": call.risk,
        "known": call.known,
    })
}

fn strip_internal_tool_args(args: &serde_json::Value) -> serde_json::Value {
    let mut sanitized = args.clone();
    if let Some(obj) = sanitized.as_object_mut() {
        obj.remove(INTERNAL_APPROVAL_MESSAGE_KEY);
        obj.remove(INTERNAL_APPROVAL_MESSAGE_I18N_KEY);
        obj.remove(INTERNAL_DONE_MESSAGE_KEY);
        obj.remove(INTERNAL_COMMAND_KEY);
    }
    sanitized
}

/// What a stored or running call says it reads as once it is done.
pub fn done_message(args: &serde_json::Value) -> Option<String> {
    let raw = args.get(INTERNAL_DONE_MESSAGE_KEY)?.as_str()?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    // A record is a line, not a closing sentence.
    let line = collapsed.trim().trim_end_matches('.').trim_end();
    (!line.is_empty()).then(|| line.chars().take(200).collect())
}

fn extract_approval_message(args: &serde_json::Value, lang: &str) -> Option<String> {
    if let Some(map) = args
        .as_object()
        .and_then(|obj| obj.get(INTERNAL_APPROVAL_MESSAGE_I18N_KEY))
        .and_then(|value| value.as_object())
    {
        for candidate in localization::language_candidates(lang, "en") {
            if let Some(message) = map.get(&candidate).and_then(|value| value.as_str()) {
                let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
                let trimmed = collapsed.trim();
                if !trimmed.is_empty() {
                    return Some(truncate_for_approval(trimmed));
                }
            }
        }
    }

    let raw = args
        .as_object()
        .and_then(|obj| obj.get(INTERNAL_APPROVAL_MESSAGE_KEY))
        .and_then(|v| v.as_str())?;

    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_for_approval(trimmed))
}

fn format_approval_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => truncate_for_approval(s),
        serde_json::Value::Array(items) => {
            let all_strings: Option<Vec<&str>> = items.iter().map(|v| v.as_str()).collect();
            if let Some(values) = all_strings {
                truncate_for_approval(&values.join(", "))
            } else {
                truncate_for_approval(&value.to_string())
            }
        }
        _ => truncate_for_approval(&value.to_string()),
    }
}

fn truncate_for_approval(text: &str) -> String {
    if text.len() > 80 {
        let truncated: String = text.chars().take(77).collect();
        format!("{truncated}...")
    } else {
        text.to_string()
    }
}

fn humanize_identifier(identifier: &str) -> String {
    let mut out = String::new();
    let mut prev_was_lower_or_digit = false;

    for ch in identifier.chars() {
        if ch == '_' || ch == '-' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            prev_was_lower_or_digit = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_was_lower_or_digit && !out.ends_with(' ') {
            out.push(' ');
        }

        out.push(ch.to_ascii_lowercase());
        prev_was_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }

    let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return identifier.to_string();
    }

    let mut chars = normalized.chars();
    let first = chars
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or_default();
    format!("{}{}", first, chars.collect::<String>())
}

/// Generate a short title for a thread by asking the LLM.
///
/// Called as a background task after the first assistant reply in a thread.
/// Fails silently — title generation is cosmetic and non-essential.
async fn generate_thread_title(
    db: &sqlx::SqlitePool,
    creds: &crate::permissions::store::CredentialStore,
    thread_id: &str,
    first_message: &str,
    user_id: &str,
) -> Result<()> {
    let provider = crate::llm::usage::utility_provider(
        db,
        creds,
        crate::llm::usage::purpose::TITLE,
        Some(user_id),
        Some(thread_id),
    )
    .await?;

    let messages = vec![
        ChatMessage::system(
            "Generate a very short title (3-5 words) for a conversation that starts with the following message. \
             Return ONLY the title, nothing else. No quotes, no punctuation at the end.",
        ),
        ChatMessage::user(first_message),
    ];

    let response = provider.chat(&messages, &[], 0.3).await?;

    let title = match response {
        LlmResponse::Text(t) => t.trim().trim_matches('"').trim_matches('\'').to_string(),
        _ => return Ok(()), // Unexpected tool call response, skip
    };

    if !title.is_empty() && title.len() < 100 {
        thread_mgr::set_title(db, thread_id, &title).await?;
        debug!(thread_id = %thread_id, title = %title, "Generated thread title");
    }

    Ok(())
}

/// Create a throwaway channel for callers that don't stream tokens.
///
/// The receiver is immediately dropped, so every `send()` will return `Err`
/// (which callers ignore with `let _ =`).  A buffer of 16 avoids blocking
/// before the first send discovers the closed receiver.
pub fn noop_sender() -> LoopSender {
    let (tx, _) = mpsc::channel::<LoopEvent>(16);
    tx
}

/// Build the `suppress_reply` tool spec so the LLM can call it.
fn suppress_reply_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "suppress_reply".to_string(),
        description: "Call this tool to end the turn silently with no message delivered to the \
            user. Use it when you have completed your task but determined there is nothing to \
            report (e.g. no new items found during a scheduled check). The turn will finish \
            successfully but no reply will be sent. Do NOT call this tool in interactive \
            conversations where the user is waiting for an answer."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "Optional internal reason for suppression (logged, never shown to user)."
                }
            },
            "required": []
        }),
    }
}

fn normalize_user_text_for_inbound_attachments(
    raw_text: &str,
    attachments: &[crate::agents::artifacts::ArtifactRef],
) -> String {
    if attachments.is_empty() {
        return raw_text.to_string();
    }

    let mut out = String::new();
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        out.push_str(
            "User sent image attachment(s) without accompanying text. \
Interpret what is visible and respond helpfully. \
If you infer a date/event from the image, ask whether the user wants it added to the calendar.",
        );
    } else {
        out.push_str(trimmed);
    }

    out.push_str("\n\nAttached image artifacts:\n");
    for r in attachments {
        out.push_str(&format!(
            "- artifact_id: {} | filename: {} | mime_type: {} | size_bytes: {}\n",
            r.artifact_id, r.filename, r.mime_type, r.size_bytes
        ));
    }
    out.trim_end().to_string()
}

async fn build_multimodal_user_parts(
    store: &crate::agents::artifacts::ArtifactStore,
    user_id: &str,
    message_text: &str,
    refs: &[crate::agents::artifacts::ArtifactRef],
) -> Option<Vec<ContentPart>> {
    if refs.is_empty() {
        return None;
    }

    let mut parts = Vec::new();
    if !message_text.trim().is_empty() {
        parts.push(ContentPart::text(message_text));
    }

    for r in refs {
        let Some(stored) =
            crate::agents::artifacts::get_for_user(store, &r.artifact_id, user_id).await
        else {
            continue;
        };
        if !stored.mime_type.starts_with("image/") {
            continue;
        }
        parts.push(ContentPart::image_base64(
            stored.mime_type,
            base64::engine::general_purpose::STANDARD.encode(stored.data),
        ));
    }

    if parts.is_empty() { None } else { Some(parts) }
}

fn inject_multimodal_user_message(
    messages: &mut Vec<ChatMessage>,
    expected_text: &str,
    parts: Vec<ContentPart>,
) {
    // The stored message carries the line saying when it was sent
    // (`told::with_sent_line`); it stays in front of the parts.
    if let Some(msg) = messages.iter_mut().rev().find(|m| {
        m.role == "user"
            && matches!(&m.content, MessageContent::Text(t)
                if crate::agents::told::split_sent_line(t).1 == expected_text)
    }) {
        let mut replacement = parts.clone();
        if let MessageContent::Text(text) = &msg.content
            && let (Some(line), _) = crate::agents::told::split_sent_line(text)
        {
            replacement.insert(0, ContentPart::text(line));
        }
        msg.content = MessageContent::Parts(replacement);
        return;
    }
    messages.push(ChatMessage {
        role: "user".to_string(),
        content: MessageContent::Parts(parts),
        tool_call_id: None,
        tool_calls: Vec::new(),
        is_error: false,
        volatile: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::provider::LlmResponse;
    use crate::proactive::test_support::{TestApp, fixture_skill, install_skill, test_app};
    use serde_json::json;

    /// Two made-up skills: a small one, and one with many tools and long
    /// usage notes — the kind that used to get a model context of its own.
    fn install_two_skills(app: &TestApp) {
        install_skill(
            app,
            fixture_skill(
                "fixture-atlas",
                "atlas",
                &["find_place"],
                "Atlas usage notes.",
            ),
        );
        let long_notes = format!(
            "Ledger usage notes. {}",
            "Keep every entry balanced. ".repeat(120)
        );
        install_skill(
            app,
            fixture_skill(
                "fixture-ledger",
                "ledger",
                &[
                    "add_entry",
                    "list_entries",
                    "close_month",
                    "export_book",
                    "undo_entry",
                ],
                &long_notes,
            ),
        );
    }

    async fn chat_turn(app: &TestApp, message: &str) -> TurnOutput {
        let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let thread = thread_mgr::create_thread(&app.state.db, &pipe_id, &app.user_id, None)
            .await
            .unwrap();
        run_turn(
            &app.state,
            TurnParams {
                pipe_id,
                user_id: app.user_id.clone(),
                message: message.to_string(),
                thread_id: thread.id.to_string(),
                channel_kind: ChannelKind::Interactive,
                skip_user_persist: false,
                client_message_id: None,
                enable_streaming: false,
                inbound_attachments: Vec::new(),
                location_context: None,
                proactive: None,
                run_id: None,
                trail: Default::default(),
            },
            noop_sender(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_turn_offers_the_tools_of_every_installed_skill() {
        let app = test_app().await;
        install_two_skills(&app);
        app.model
            .push(LlmResponse::Text("Hello there.".into()))
            .await;

        let output = chat_turn(&app, "Hello").await;
        assert_eq!(output.reply_text, "Hello there.");

        let calls = app.model.calls().await;
        assert_eq!(calls.len(), 1, "a plain answer is one model call");
        let offered = &calls[0].tool_names;
        for tool in [
            "atlas__find_place",
            "ledger__add_entry",
            "ledger__list_entries",
            "ledger__close_month",
            "ledger__export_book",
            "ledger__undo_entry",
            "memory_search",
            "store_get",
        ] {
            assert!(offered.iter().any(|name| name == tool), "{tool} is offered");
        }
        assert!(
            offered.iter().all(|name| !name.contains("to_agent")),
            "there is no other agent to hand work to: {offered:?}"
        );

        let system = calls[0].messages[0].content.as_text().to_string();
        for expected in [
            "## Skill: fixture-atlas",
            "Instructions of fixture-atlas.",
            "### Capability: atlas\nAtlas usage notes.",
            "## Skill: fixture-ledger",
            "Instructions of fixture-ledger.",
            "### Capability: ledger\nLedger usage notes.",
        ] {
            assert!(system.contains(expected), "system prompt has {expected:?}");
        }
        assert!(
            system.find("fixture-atlas").unwrap() < system.find("fixture-ledger").unwrap(),
            "skills are written in id order"
        );
        let own_prompt = crate::agents::bundled::default_agent().system_prompt;
        assert!(
            system.starts_with("# Who you are\n"),
            "the persona block comes first"
        );
        assert!(
            system.find(own_prompt.as_str()).unwrap() < system.find("# Your skills").unwrap(),
            "then the assistant's own prompt, before any skill"
        );
    }

    #[tokio::test]
    async fn the_prompt_and_tool_list_are_the_same_on_every_turn() {
        let app = test_app().await;
        install_two_skills(&app);
        for _ in 0..2 {
            app.model.push(LlmResponse::Text("Hi.".into())).await;
            chat_turn(&app, "Hello").await;
        }

        let calls = app.model.calls().await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].tool_names, calls[1].tool_names);
        assert_eq!(
            calls[0].messages[0].content.as_text(),
            calls[1].messages[0].content.as_text(),
            "a stable prefix is what the provider can cache"
        );
    }

    #[tokio::test]
    async fn a_skill_tool_nobody_allowed_is_blocked_and_the_turn_goes_on() {
        let app = test_app().await;
        install_two_skills(&app);
        app.model
            .push_tool_call("atlas__find_place", json!({ "name": "harbour" }))
            .await;
        app.model
            .push(LlmResponse::Text(
                "I am not allowed to look that up.".into(),
            ))
            .await;

        let output = chat_turn(&app, "Where is the harbour?").await;
        assert_eq!(output.reply_text, "I am not allowed to look that up.");

        let calls = app.model.calls().await;
        assert_eq!(calls.len(), 2);
        let tool_result = calls[1].text();
        assert!(
            tool_result.contains("not configured in your security policy"),
            "a tool without a policy is blocked, not run: {tool_result}"
        );
    }

    async fn turn_on_thread(app: &TestApp, pipe_id: &str, thread_id: &str, message: &str) {
        run_turn(
            &app.state,
            TurnParams {
                pipe_id: pipe_id.to_string(),
                user_id: app.user_id.clone(),
                message: message.to_string(),
                thread_id: thread_id.to_string(),
                channel_kind: ChannelKind::Interactive,
                skip_user_persist: false,
                client_message_id: None,
                enable_streaming: false,
                inbound_attachments: Vec::new(),
                location_context: None,
                proactive: None,
                run_id: None,
                trail: Default::default(),
            },
            noop_sender(),
        )
        .await
        .unwrap();
    }

    /// The thread is all a turn needs: what was said is stored on it, tool
    /// round included, and it is the history of the next turn there — and of
    /// no other conversation.
    #[tokio::test]
    async fn a_turn_stores_its_messages_on_the_thread_and_nowhere_else() {
        let app = test_app().await;
        install_two_skills(&app);
        let db = &app.state.db;
        let pipe_id = crate::proactive::deliberate::home_pipe(db, &app.user_id)
            .await
            .unwrap();
        let harbour = thread_mgr::create_thread(db, &pipe_id, &app.user_id, None)
            .await
            .unwrap()
            .id
            .to_string();
        let garden = thread_mgr::create_thread(db, &pipe_id, &app.user_id, None)
            .await
            .unwrap()
            .id
            .to_string();

        app.model
            .push_tool_call("atlas__find_place", json!({ "name": "harbour" }))
            .await;
        app.model
            .push(LlmResponse::Text("I may not look that up.".into()))
            .await;
        turn_on_thread(&app, &pipe_id, &harbour, "Where is the harbour?").await;

        let stored: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT role, content, tool_call_id FROM messages
             WHERE thread_id = ? AND pipe_id = ? ORDER BY created_at, rowid",
        )
        .bind(&harbour)
        .bind(&pipe_id)
        .fetch_all(db)
        .await
        .unwrap();
        let roles: Vec<&str> = stored.iter().map(|(role, _, _)| role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
        assert_eq!(stored[0].1, "Where is the harbour?");
        assert!(stored[2].2.is_some(), "the tool result names its call");
        assert_eq!(stored[3].1, "I may not look that up.");
        let everywhere: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(everywhere, 4, "nothing was written outside the thread");

        // The next turn in the same conversation sees all of it …
        app.model.push(LlmResponse::Text("Still no.".into())).await;
        turn_on_thread(&app, &pipe_id, &harbour, "Try again?").await;
        // … and another conversation sees none of it.
        app.model
            .push(LlmResponse::Text("Tomatoes, mostly.".into()))
            .await;
        turn_on_thread(&app, &pipe_id, &garden, "What grows in my garden?").await;

        let calls = app.model.calls().await;
        let said = |call: usize| -> Vec<String> {
            calls[call]
                .messages
                .iter()
                // Without the line that says when a user message was sent.
                .map(|message| {
                    crate::agents::told::split_sent_line(message.content.as_text())
                        .1
                        .to_string()
                })
                .collect()
        };
        let follow_up = said(2);
        for earlier in [
            "Where is the harbour?",
            "I may not look that up.",
            "Try again?",
        ] {
            assert!(
                follow_up.iter().any(|text| text == earlier),
                "the follow-up turn has {earlier:?} in its history"
            );
        }
        let other = said(3);
        assert!(other.iter().any(|text| text == "What grows in my garden?"));
        assert!(
            other.iter().all(|text| !text.contains("harbour")),
            "another conversation starts without this one's history: {other:?}"
        );

        let session_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name LIKE '%session%' AND name != 'web_sessions'",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(session_tables, 0, "a turn has no session to open");
    }

    #[test]
    fn humanize_identifier_splits_camel_case() {
        assert_eq!(
            humanize_identifier("deleteMultipleItemsFromList"),
            "Delete multiple items from list"
        );
        assert_eq!(humanize_identifier("list_uuid"), "List uuid");
    }

    #[test]
    fn approval_prompt_uses_friendly_text_and_values() {
        let args = json!({
            "itemNames": ["Spulmaschinensalz"],
            "listUuid": "d6018602-2aa7-4f26-bbb6-c25065b86ca0"
        });
        let prompt = build_approval_prompt("de", "Delete multiple items from list", None, &args);

        assert!(prompt.contains("Bevor ich weitermache"));
        assert!(prompt.contains("Aktion: Delete multiple items from list"));
        assert!(prompt.contains("Item names: Spulmaschinensalz"));
        assert!(prompt.contains("List uuid: d6018602-2aa7-4f26-bbb6-c25065b86ca0"));
    }

    #[test]
    fn approval_prompt_prefers_llm_message_and_hides_internal_field() {
        let args = json!({
            "_approval_message": "Ich moechte Spuelmaschinensalz von deiner Liste loeschen.",
            "itemNames": ["Spulmaschinensalz"],
            "listUuid": "d6018602-2aa7-4f26-bbb6-c25065b86ca0"
        });
        let prompt = build_approval_prompt(
            "de",
            "Delete multiple items from list",
            extract_approval_message(&args, "de"),
            &args,
        );

        assert!(prompt.contains("Ich moechte Spuelmaschinensalz von deiner Liste loeschen."));
        assert!(!prompt.contains("Aktion:"));
        assert!(!prompt.contains("_approval_message"));
        assert!(prompt.contains("Item names: Spulmaschinensalz"));
    }

    #[test]
    fn strip_internal_tool_args_removes_approval_message() {
        let args = json!({
            "_approval_message": "friendly",
            "_approval_message_i18n": { "de": "freundlich" },
            "itemNames": ["A"]
        });
        let stripped = strip_internal_tool_args(&args);

        assert!(stripped.get("_approval_message").is_none());
        assert!(stripped.get("_approval_message_i18n").is_none());
        assert_eq!(stripped.get("itemNames").unwrap(), &json!(["A"]));
    }

    #[test]
    fn extract_approval_message_prefers_localized_variant() {
        let args = json!({
            "_approval_message": "Delete the item.",
            "_approval_message_i18n": {
                "de": "Ich moechte den Artikel loeschen."
            }
        });

        assert_eq!(
            extract_approval_message(&args, "de").as_deref(),
            Some("Ich moechte den Artikel loeschen.")
        );
    }
}
