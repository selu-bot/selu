use anyhow::{Result, anyhow};
use futures::StreamExt;
use futures::future::join_all;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, timeout};
use tracing::{debug, info, warn};

use super::allowance::{self, Allowance, CallOutcome, Paused, Progress};
use super::image_normalizer::normalize_messages_for_provider;
use super::provider::{ChatMessage, LlmProvider, LlmResponse, StreamChunk, ToolCall, ToolSpec};
use super::tool_pictures::PictureShelf;

// ── Tool dispatch result ──────────────────────────────────────────────────────

/// The result of a tool dispatch attempt, returned by the dispatcher closure.
///
/// This replaces the previous `Result<String>` return type and the separate
/// `confirmation_tools` set, unifying policy enforcement into the dispatch path.
/// The argument a call is dispatched with once the user has said yes to
/// it: the id of the approval that was the yes. Never sent to a tool.
pub const APPROVAL_ID_ARGUMENT: &str = "_approval_id";

pub enum ToolDispatchResult {
    /// Tool executed successfully (or failed with a tool-level error).
    /// The string is the tool result to feed back to the LLM.
    Done(String),
    /// Tool executed successfully and should complete the turn immediately
    /// (skip another LLM round-trip).
    DoneAndReturn(String),

    /// The tool ran and answered with an error. The string is what the
    /// model is given for it: the tool's own words and what else it sent,
    /// marked as a failed call and as content from outside (see
    /// `agents::failed_call`). Never logged.
    Failed(String),

    /// User's policy says "block" (or no policy is set — secure default).
    /// The string is a denial message for the LLM.
    Blocked(String),

    /// The user's policy says "ask". The call is stored as an approval and
    /// the user has been asked — in their apps, with `approval.requested` on
    /// the events stream.
    /// The loop waits on the receiver; when nobody answers in time the
    /// question stays open and the stored call is carried out whenever the
    /// user says yes.
    Queued {
        approval_id: String,
        receiver: oneshot::Receiver<bool>,
    },
}

// ── Stopping a loop ───────────────────────────────────────────────────────────

/// The word that a turn should stop. Whoever holds a clone can say it; the
/// loop hears it between its steps: a model that is still writing is cut
/// off, a tool that is already running is let finish (what it did cannot be
/// taken back by not listening), and nothing new is started.
#[derive(Clone, Default)]
pub struct StopSignal(Arc<StopInner>);

#[derive(Default)]
struct StopInner {
    stopped: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl StopSignal {
    pub fn stop(&self) {
        self.0
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_stopped(&self) -> bool {
        self.0.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns once somebody said stop; never, if nobody does.
    pub async fn stopped(&self) {
        loop {
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

impl std::fmt::Debug for StopSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StopSignal({})", self.is_stopped())
    }
}

// ── Loop events ───────────────────────────────────────────────────────────────

/// Status updates sent back to the caller during the agentic loop
#[derive(Debug)]
pub enum LoopEvent {
    /// A text token (streamed)
    Token(String),
    /// The model completed one visible text segment before beginning tool work.
    /// A client must close the current assistant part instead of concatenating
    /// this text with the model's post-tool answer.
    AssistantPartFinished,
    /// The LLM is invoking a capability
    CapabilityStatus(String), // e.g. "Using google-calendar..."
    /// A photo-bearing user message and its stable artifact references have
    /// been persisted and are ready for live clients to render.
    UserMessagePersisted {
        id: String,
        content: String,
        created_at: String,
        attachments: Vec<crate::agents::artifacts::ArtifactRef>,
        /// The card the message is about, when it answers one.
        about_card: Option<crate::agents::engine::AboutCard>,
    },
    /// A tool interaction message was added to the conversation.
    /// Used for incremental persistence so reconnecting clients see
    /// in-progress tool calls without waiting for the turn to complete.
    ToolMessage(ChatMessage),
    /// Artifacts produced during this turn (delivered before Done).
    Artifacts(Vec<crate::agents::artifacts::ArtifactRef>),
    /// Final complete text response
    Done,
    /// An error occurred
    Error(String),
}

pub type LoopSender = mpsc::Sender<LoopEvent>;

/// Output from the agentic tool loop containing the final reply text and any
/// tool interaction messages that were exchanged during the loop. The caller
/// can persist the `tool_messages` so that future conversation history includes
/// the full tool call/result sequence.
pub struct LoopOutput {
    pub reply: String,
    /// Tool interaction messages (assistant-with-tool-calls + tool results)
    /// added during the loop, in chronological order.
    pub tool_messages: Vec<ChatMessage>,
    /// Number of loop iterations consumed.
    pub iterations_used: u32,
    /// Wall-clock seconds elapsed during the loop.
    pub elapsed_secs: f64,
    /// The loop was told to stop before it was done: `reply` is what had
    /// been written until then, which may be nothing.
    pub stopped: bool,
    /// The turn's allowance was used up before its task was done: `reply`
    /// is the last answer that says how far it got.
    pub paused: Option<Paused>,
}

/// Runs the agentic tool-call loop.
///
/// Every iteration streams the LLM response in real-time. Text deltas are
/// forwarded immediately as `LoopEvent::Token`. Tool-call arguments are
/// accumulated from `ToolCallDelta` chunks during the stream, then dispatched
/// when the stream completes.
///
/// This means both pure-text and tool-call responses use a **single** streaming
/// call per iteration — no redundant non-streaming fallback.
///
/// The `tool_dispatcher` closure is responsible for:
///   1. Checking the user's tool policy (unless `approved` is `true`)
///   2. If `Allow` (or `approved`): invoking the tool and returning `ToolDispatchResult::Done`
///   3. If `Block` / no policy: returning `ToolDispatchResult::Blocked`
///   4. If `Ask`: storing the call as an approval and returning
///      `ToolDispatchResult::Queued` (a run nobody watches does not wait and
///      gets a plain result saying the question was put)
///
/// The third parameter (`approved: bool`) is `true` when the user has already
/// approved this specific call via the confirmation flow.  In that case the
/// dispatcher should skip the policy check and invoke the tool directly.
///
/// The turns of the app go through [`run_loop_with_pictures`]; this is the
/// same loop without a shelf for pictures, as this file's tests drive it.
#[cfg(test)]
pub async fn run_loop(
    provider: Arc<dyn LlmProvider>,
    messages: Vec<ChatMessage>,
    tools: Vec<ToolSpec>,
    temperature: f32,
    allowance: Allowance,
    tx: LoopSender,
    enable_streaming: bool,
    status_language: String,
    stop: StopSignal,
    tool_status_labeler: impl Fn(&str) -> String + Send + Sync + 'static,
    tool_dispatcher: impl Fn(
        String,
        serde_json::Value,
        bool,
    ) -> futures::future::BoxFuture<'static, Result<ToolDispatchResult>>
    + Send
    + Sync
    + 'static,
) -> Result<LoopOutput> {
    run_loop_with_pictures(
        provider,
        messages,
        tools,
        temperature,
        allowance,
        tx,
        enable_streaming,
        status_language,
        stop,
        super::meanwhile::Meanwhile::default(),
        PictureShelf::default(),
        tool_status_labeler,
        tool_dispatcher,
    )
    .await
}

/// [`run_loop`] for a turn whose tools may send pictures for the model to
/// look at: whatever the calls of a step put on `pictures` is shown to the
/// model right after that step's results (see `tool_pictures`). What the
/// person writes while the turn runs waits on `meanwhile` and is given to
/// the model at the top of the next round (see `meanwhile`).
#[allow(clippy::too_many_arguments)]
pub async fn run_loop_with_pictures(
    provider: Arc<dyn LlmProvider>,
    mut messages: Vec<ChatMessage>,
    tools: Vec<ToolSpec>,
    temperature: f32,
    allowance: Allowance,
    tx: LoopSender,
    enable_streaming: bool,
    status_language: String,
    stop: StopSignal,
    meanwhile: super::meanwhile::Meanwhile,
    pictures: PictureShelf,
    tool_status_labeler: impl Fn(&str) -> String + Send + Sync + 'static,
    tool_dispatcher: impl Fn(
        String,
        serde_json::Value,
        bool,
    ) -> futures::future::BoxFuture<'static, Result<ToolDispatchResult>>
    + Send
    + Sync
    + 'static,
) -> Result<LoopOutput> {
    let loop_start = Instant::now();
    let initial_message_count = messages.len();
    let mut iteration: u32 = 0;
    // Tool definitions are the very start of the prompt a provider caches.
    // They are collected from maps, so pin their order: the same tools must
    // produce the same bytes on every call.
    let mut tools = tools;
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    // How far this turn may go (see `allowance`): the rounds it has right
    // now, how often it may still be given more, what its rounds brought,
    // and how long it waited for the person rather than worked.
    let mut limit = allowance.rounds;
    let mut extensions_left = allowance.extensions;
    let mut progress = Progress::default();
    let mut waited = Duration::ZERO;
    let mut told_steps_left = false;
    let mut told_little_time = false;

    loop {
        if !allowance.wrap_up {
            if limit > 0 && iteration >= limit {
                return Err(anyhow!(
                    "Tool loop exceeded {} iterations without completion",
                    limit
                ));
            }
        } else {
            let worked = loop_start.elapsed().saturating_sub(waited);
            let mut why = None;
            if allowance.stop_when_stuck && progress.stuck() {
                why = Some(Paused::Stuck);
            } else if allowance.wall_time.is_some_and(|most| worked >= most) {
                why = Some(Paused::OutOfTime);
            } else if limit > 0 {
                let mut left = limit.saturating_sub(iteration);
                // Near the end, a turn that is getting somewhere is given
                // more instead of being told to finish.
                let given_more = left <= allowance.warn_at
                    && extensions_left > 0
                    && allowance.extend_by > 0
                    && progress.getting_somewhere();
                if given_more {
                    limit += allowance.extend_by;
                    extensions_left -= 1;
                    left = limit.saturating_sub(iteration);
                    info!(
                        iteration,
                        rounds_allowed = limit,
                        extensions_left,
                        "Tool loop is getting somewhere and was given more rounds"
                    );
                }
                if left == 0 {
                    why = Some(Paused::OutOfSteps);
                } else if given_more {
                    if told_steps_left {
                        messages.push(ChatMessage::user(allowance::more_steps_note(left)));
                    }
                    told_steps_left = false;
                } else if left <= allowance.warn_at {
                    messages.push(ChatMessage::user(allowance::steps_left_note(left)));
                    told_steps_left = true;
                }
            }
            if why.is_none()
                && !told_little_time
                && allowance
                    .wall_time
                    .is_some_and(|most| worked >= most.mul_f32(0.85))
            {
                messages.push(ChatMessage::user(allowance::little_time_left_note()));
                told_little_time = true;
            }
            // Told to stop meanwhile: that is how the turn ends, below.
            if let Some(why) = why.filter(|_| !stop.is_stopped()) {
                let (same_failure, stale_rounds, fruitless_rounds) = progress.counts();
                info!(
                    iteration,
                    rounds_allowed = limit,
                    worked_s = worked.as_secs(),
                    reason = why.as_str(),
                    same_failure,
                    stale_rounds,
                    fruitless_rounds,
                    "Tool loop used up its allowance — asking for a last answer"
                );
                let reply = wrap_up(
                    why,
                    &provider,
                    &mut messages,
                    &tools,
                    temperature,
                    &tx,
                    enable_streaming,
                    &status_language,
                    &stop,
                )
                .await;
                return Ok(LoopOutput {
                    reply,
                    tool_messages: messages[initial_message_count..].to_vec(),
                    iterations_used: iteration,
                    elapsed_secs: loop_start.elapsed().as_secs_f64(),
                    stopped: stop.is_stopped(),
                    paused: Some(why),
                });
            }
        }
        let stopped_output = |reply: String, messages: &[ChatMessage], iteration: u32| LoopOutput {
            reply,
            tool_messages: messages[initial_message_count..].to_vec(),
            iterations_used: iteration,
            elapsed_secs: loop_start.elapsed().as_secs_f64(),
            stopped: true,
            paused: None,
        };
        if stop.is_stopped() {
            info!(iteration, "Tool loop stopped before calling the model");
            return Ok(stopped_output(String::new(), &messages, iteration));
        }
        // What the person wrote while the turn worked reaches the model
        // here: after the results of the step before, before it is asked
        // again. Several messages are taken together, in order.
        let said = meanwhile.take();
        if !said.is_empty() {
            info!(
                iteration,
                messages = said.len(),
                "The person wrote meanwhile — handed to the running turn"
            );
            messages.push(super::meanwhile::steering_message(&said));
        }
        let iteration_start = Instant::now();
        info!(
            iteration,
            message_count = messages.len(),
            tool_count = tools.len(),
            streaming = enable_streaming,
            "Tool loop iteration started — calling LLM"
        );
        normalize_messages_for_provider(&mut messages, provider.as_ref());
        super::context_budget::trim_to_budget(&mut messages, provider.as_ref());

        // Tell the user we're waiting for the model; in a long turn, also
        // that it is still at it and how far along.
        let thinking_status = if iteration >= STILL_WORKING_FROM_ROUND {
            crate::i18n::t_fill(
                &status_language,
                "chat.still_working",
                &[("step", &(iteration + 1).to_string())],
            )
        } else {
            crate::i18n::t(&status_language, "chat.thinking").to_string()
        };
        let _ = tx.send(LoopEvent::CapabilityStatus(thinking_status)).await;

        // ── State for accumulating tool calls from the stream ─────────────
        // Each entry: (id, name, accumulated_arguments_json)
        let mut pending_tool_calls: Vec<(String, String, String)> = Vec::new();
        // Track which tool-call indices already had a CapabilityStatus
        // emitted during streaming, so we don't duplicate at dispatch time.
        let mut status_sent: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut streamed_text = String::new();
        let mut stream_ok = true;
        let mut stream_reason = "completed";

        // ── Stream the response ──────────────────────────────────────────
        if !enable_streaming {
            info!(iteration, "Streaming disabled, using non-streaming call");
            stream_ok = false;
            stream_reason = "disabled";
        } else {
            let stream_req_start = Instant::now();
            info!(iteration, "Opening streaming connection to LLM");
            match provider.chat_stream(&messages, &tools, temperature).await {
                Ok(mut stream) => {
                    let stream_start = Instant::now();
                    let mut got_first_token = false;
                    let mut first_token_ms: Option<u128> = None;
                    let mut last_progress_log = Instant::now();

                    loop {
                        // Choose timeout based on stream state:
                        //  - No tool calls yet → full stream timeout (45s)
                        //  - Have tool calls but JSON is still structurally
                        //    incomplete (unclosed braces) → full stream timeout
                        //    (the LLM is still generating a large argument)
                        //  - Have tool calls with structurally complete JSON →
                        //    short idle timeout to catch the missing Done signal
                        //    without waiting the full 45s
                        let chunk_timeout = STREAM_CHUNK_TIMEOUT_SECS;

                        let next = tokio::select! {
                            next = timeout(Duration::from_secs(chunk_timeout), stream.next()) => next,
                            _ = stop.stopped() => {
                                stream_reason = "stopped";
                                break;
                            }
                        };
                        let Some(chunk) = (match next {
                            Ok(item) => item,
                            Err(_) => {
                                warn!(
                                    iteration,
                                    pending_tool_calls = pending_tool_calls.len(),
                                    "Streaming response timed out waiting for next chunk, falling back to non-streaming"
                                );
                                stream_ok = false;
                                stream_reason = "chunk_timeout";
                                break;
                            }
                        }) else {
                            break;
                        };

                        let chunk = match chunk {
                            Ok(chunk) => chunk,
                            Err(error) => {
                                warn!(
                                    iteration,
                                    error = %error,
                                    "Streaming response failed, falling back to non-streaming"
                                );
                                stream_ok = false;
                                stream_reason = "chunk_error";
                                break;
                            }
                        };

                        match chunk {
                            StreamChunk::Text(t) => {
                                if !got_first_token {
                                    let elapsed = stream_start.elapsed().as_millis();
                                    info!(
                                        iteration,
                                        elapsed_ms = elapsed,
                                        "First text token received from LLM"
                                    );
                                    got_first_token = true;
                                    first_token_ms = Some(elapsed);
                                }
                                streamed_text.push_str(&t);
                                let _ = tx.send(LoopEvent::Token(t)).await;
                            }
                            StreamChunk::ToolCallDelta {
                                index,
                                id,
                                name,
                                arguments_delta,
                            } => {
                                if !got_first_token {
                                    let elapsed = stream_start.elapsed().as_millis();
                                    info!(
                                        iteration,
                                        elapsed_ms = elapsed,
                                        "First token received (tool call delta)"
                                    );
                                    got_first_token = true;
                                    first_token_ms = Some(elapsed);
                                }
                                // Grow the vec if needed
                                while pending_tool_calls.len() <= index {
                                    pending_tool_calls.push((
                                        String::new(),
                                        String::new(),
                                        String::new(),
                                    ));
                                }
                                if let Some(id) = id {
                                    pending_tool_calls[index].0 = id;
                                }
                                if let Some(ref tool_name) = name {
                                    // Emit a status event as soon as we know the tool name,
                                    // so the UI shows "Preparing X..." immediately — not just
                                    // after all arguments are fully accumulated.
                                    // The labeler may return empty for a tool that should
                                    // not show a status line.
                                    if pending_tool_calls[index].1.is_empty() {
                                        info!(
                                            iteration,
                                            tool = %tool_name,
                                            "LLM chose tool, streaming arguments"
                                        );
                                        let status_label = tool_status_labeler(tool_name);
                                        if !status_label.is_empty() {
                                            let status = crate::i18n::t_with_tool(
                                                &status_language,
                                                "chat.tool.preparing",
                                                &status_label,
                                            );
                                            let _ =
                                                tx.send(LoopEvent::CapabilityStatus(status)).await;
                                            status_sent.insert(index);
                                        }
                                    }
                                }
                                if let Some(name) = name {
                                    pending_tool_calls[index].1 = name;
                                }
                                pending_tool_calls[index].2.push_str(&arguments_delta);

                                // Periodic progress logging every 10s so operators can
                                // see the model is still generating large tool arguments
                                if last_progress_log.elapsed().as_secs() >= 10 {
                                    let total_args_bytes: usize =
                                        pending_tool_calls.iter().map(|(_, _, a)| a.len()).sum();
                                    info!(
                                        iteration,
                                        elapsed_s = stream_start.elapsed().as_secs(),
                                        total_args_bytes,
                                        tool = %pending_tool_calls[index].1,
                                        "Still streaming tool arguments"
                                    );
                                    last_progress_log = Instant::now();
                                }
                            }
                            // Accounting only; the metered provider
                            // records it (see `llm::usage`).
                            StreamChunk::Usage(_) => {}
                            StreamChunk::Done => {
                                stream_reason = "completed";
                                info!(
                                    iteration,
                                    elapsed_ms = stream_start.elapsed().as_millis(),
                                    text_len = streamed_text.len(),
                                    tool_calls = pending_tool_calls.len(),
                                    "LLM stream complete"
                                );
                                break;
                            }
                        }
                    }
                    info!(
                        iteration,
                        stream_request_ms = stream_req_start.elapsed().as_millis(),
                        stream_duration_ms = stream_start.elapsed().as_millis(),
                        first_token_ms = ?first_token_ms,
                        stream_ok,
                        reason = stream_reason,
                        streamed_text_len = streamed_text.len(),
                        streamed_tool_calls = pending_tool_calls.len(),
                        "Tool loop stream phase complete"
                    );
                }
                Err(e) => {
                    warn!(iteration, "Streaming failed, falling back: {e}");
                    stream_ok = false;
                    stream_reason = "provider_stream_error";
                }
            }
        }

        // Told to stop while the model was writing: what it wrote so far is
        // the reply, and a tool it was about to call is not called.
        if stop.is_stopped() {
            info!(
                iteration,
                text_len = streamed_text.len(),
                "Tool loop stopped while the model was answering"
            );
            return Ok(stopped_output(streamed_text, &messages, iteration));
        }

        // ── Handle the streamed result ───────────────────────────────────

        if stream_ok && pending_tool_calls.is_empty() {
            // Pure text response — we're done
            if !streamed_text.is_empty() {
                info!(
                    iteration,
                    iteration_ms = iteration_start.elapsed().as_millis(),
                    total_ms = loop_start.elapsed().as_millis(),
                    text_len = streamed_text.len(),
                    "Tool loop complete — returning streamed text"
                );
                // Done is sent by the engine after artifact computation.
                return Ok(LoopOutput {
                    reply: streamed_text,
                    tool_messages: messages[initial_message_count..].to_vec(),
                    iterations_used: iteration,
                    elapsed_secs: loop_start.elapsed().as_secs_f64(),
                    stopped: false,
                    paused: None,
                });
            }
            // Stream completed but returned no text and no tool calls — fall through to non-streaming
            debug!(
                iteration,
                "Stream returned no content, falling back to non-streaming"
            );
        }

        // ── Build ToolCall objects from stream deltas (or fall back) ─────

        let calls: Vec<ToolCall> = if !pending_tool_calls.is_empty() {
            let mut parsed_calls: Vec<ToolCall> = Vec::new();
            let mut parse_failed = false;

            for (id, name, args_json) in pending_tool_calls
                .into_iter()
                .filter(|(_, name, _)| !name.is_empty())
            {
                let arguments: serde_json::Value = if args_json.trim().is_empty() {
                    // Tool calls with no arguments (e.g. tools that take no params):
                    // the LLM may emit contentBlockStart but no contentBlockDelta,
                    // leaving the accumulated string empty. Default to `{}`.
                    serde_json::json!({})
                } else {
                    match parse_streamed_tool_args(&args_json) {
                        Ok(v) => v,
                        Err(e) => {
                            warn!(
                                tool = %name,
                                raw_len = args_json.len(),
                                error = %e,
                                "Failed to parse streamed tool args, retrying with non-streaming call"
                            );
                            parse_failed = true;
                            break;
                        }
                    }
                };

                parsed_calls.push(ToolCall {
                    id: if id.is_empty() {
                        format!("call_{}", uuid::Uuid::new_v4())
                    } else {
                        id
                    },
                    name,
                    arguments,
                });
            }

            // Guard against partially streamed args where JSON is syntactically valid
            // but missing required fields from the tool schema.
            if !parse_failed {
                for call in &parsed_calls {
                    if missing_required_tool_args(call, &tools) {
                        warn!(
                            tool = %call.name,
                            args = %call.arguments,
                            "Streamed tool args missing required fields, retrying with non-streaming call"
                        );
                        parse_failed = true;
                        break;
                    }
                }
            }

            if !parse_failed {
                parsed_calls
            } else {
                // Streamed tool-call args can arrive incomplete with some providers.
                // Fall back to one non-streaming round rather than dispatching malformed args.
                info!(
                    iteration,
                    "Streamed tool args incomplete, falling back to non-streaming LLM call"
                );
                let llm_start = Instant::now();
                let response =
                    fallback_chat(&provider, &messages, &tools, temperature, &stop).await?;
                let fallback_ms = llm_start.elapsed().as_millis();
                debug!(
                    iteration,
                    elapsed_ms = fallback_ms,
                    "LLM non-streaming fallback completed"
                );
                info!(
                    iteration,
                    fallback_ms,
                    reason = "parse_streamed_args_failed",
                    "Tool loop fallback chat complete"
                );

                match response {
                    LlmResponse::Text(text) => {
                        info!(iteration, fallback_ms, "LLM returned text via fallback");
                        if !text.is_empty() {
                            let _ = tx.send(LoopEvent::Token(text.clone())).await;
                        }
                        return Ok(LoopOutput {
                            reply: text,
                            tool_messages: messages[initial_message_count..].to_vec(),
                            iterations_used: iteration,
                            elapsed_secs: loop_start.elapsed().as_secs_f64(),
                            stopped: stop.is_stopped(),
                            paused: None,
                        });
                    }
                    LlmResponse::ToolCalls(c) => {
                        info!(
                            iteration,
                            fallback_ms,
                            tool_calls = c.len(),
                            "LLM returned tool calls via fallback"
                        );
                        c
                    }
                }
            }
        } else {
            // Fallback: streaming failed entirely or returned nothing useful.
            // Use a non-streaming call as last resort.
            info!(
                iteration,
                reason = stream_reason,
                "Using non-streaming LLM call"
            );
            let llm_start = Instant::now();
            let response = if enable_streaming {
                fallback_chat(&provider, &messages, &tools, temperature, &stop).await?
            } else {
                fallback_chat(&provider, &messages, &tools, temperature, &stop).await?
            };
            let fallback_ms = llm_start.elapsed().as_millis();
            info!(
                iteration,
                fallback_ms,
                reason = stream_reason,
                "Non-streaming LLM call complete"
            );

            match response {
                LlmResponse::Text(text) => {
                    info!(iteration, fallback_ms, "LLM returned text (non-streaming)");
                    if !text.is_empty() {
                        let _ = tx.send(LoopEvent::Token(text.clone())).await;
                    }
                    return Ok(LoopOutput {
                        reply: text,
                        tool_messages: messages[initial_message_count..].to_vec(),
                        iterations_used: iteration,
                        elapsed_secs: loop_start.elapsed().as_secs_f64(),
                        stopped: stop.is_stopped(),
                        paused: None,
                    });
                }
                LlmResponse::ToolCalls(c) => {
                    info!(
                        iteration,
                        fallback_ms,
                        tool_calls = c.len(),
                        "LLM returned tool calls (non-streaming)"
                    );
                    c
                }
            }
        };

        // ── Dispatch tool calls (parallel where possible) ─────────────

        // Add the assistant's tool call message with the actual
        // ToolCall data so providers can emit proper toolUse blocks.
        let summary = calls
            .iter()
            .map(|c| format!("[calling {}]", c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let round_start = messages.len();
        messages.push(ChatMessage::assistant_with_tool_calls(
            summary,
            calls.clone(),
        ));
        let _ = tx
            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
            .await;

        // Send status events for tools that didn't already get one during streaming.
        // Tools that got an early streaming status (tracked in `status_sent`) are
        // skipped to avoid duplicate UI entries. Tools with an empty label show
        // no status line.
        for (idx, call) in calls.iter().enumerate() {
            let mut arg_keys: Vec<String> = call
                .arguments
                .as_object()
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            arg_keys.sort();
            let content_len = call
                .arguments
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.len())
                .unwrap_or(0);
            let files_count = call
                .arguments
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            info!(
                tool = %call.name,
                arg_keys = ?arg_keys,
                content_len,
                files_count,
                "LLM requesting tool call"
            );
            if !status_sent.contains(&idx) {
                let status_label = tool_status_labeler(&call.name);
                if !status_label.is_empty() {
                    let status = crate::i18n::t_with_tool(
                        &status_language,
                        "chat.tool.using",
                        &status_label,
                    );
                    let _ = tx.send(LoopEvent::CapabilityStatus(status)).await;
                }
            }
        }

        // Validate tool args against schema before dispatch. This catches
        // semantically invalid payloads (wrong types/shapes) and lets the LLM
        // self-correct on the next loop turn.
        let mut dispatch_calls: Vec<ToolCall> = Vec::new();
        for call in &calls {
            if let Some(validation_err) = validate_tool_call_args_against_schema(call, &tools) {
                warn!(
                    tool = %call.name,
                    args = %call.arguments,
                    validation_error = %validation_err,
                    "Tool args failed schema validation, skipping dispatch"
                );
                messages.push(ChatMessage::tool_error(
                    &call.id,
                    format!(
                        "{INVALID_ARGUMENTS}'{}': {}. Regenerate this tool call with a valid argument shape.",
                        call.name, validation_err
                    ),
                ));
                let _ = tx
                    .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                    .await;
            } else {
                dispatch_calls.push(call.clone());
            }
        }

        if dispatch_calls.is_empty() {
            info!(
                iteration,
                "All tool calls were invalid after schema validation; continuing loop for regeneration"
            );
            if allowance.wrap_up {
                take_in_round(&mut progress, &calls, &mut messages, round_start);
            }
            iteration += 1;
            continue;
        }

        // Dispatch all valid tool calls in parallel. The dispatcher checks policy
        // and invokes the tool (for Allow) or returns Queued
        // immediately (for Ask) — so parallel dispatch is safe.
        //
        // No per-dispatch timeout: tools like coding agents or PDF generation
        // can legitimately run for minutes. Safety comes from
        // the iteration cap, stream-level timeouts, and external
        // cancellation by the caller.
        let tool_names: Vec<&str> = dispatch_calls.iter().map(|c| c.name.as_str()).collect();
        info!(
            iteration,
            tools = ?tool_names,
            "Dispatching {} tool call(s)",
            dispatch_calls.len()
        );
        let dispatch_start = Instant::now();
        let dispatch_futures: Vec<_> = dispatch_calls
            .iter()
            .map(|call| tool_dispatcher(call.name.clone(), call.arguments.clone(), false))
            .collect();
        let dispatch_results = join_all(dispatch_futures).await;
        let dispatch_ms = dispatch_start.elapsed().as_millis();

        info!(
            iteration,
            tool_calls = dispatch_calls.len(),
            dispatch_ms,
            "Tool dispatch phase complete"
        );

        // Process results: Done/Blocked are pushed immediately, while
        // Queued calls are collected for sequential handling (they wait for
        // the user, which is inherently serial).
        struct DeferredQueued<'a> {
            call: &'a ToolCall,
            approval_id: String,
            receiver: oneshot::Receiver<bool>,
        }
        let mut deferred_queued: Vec<DeferredQueued<'_>> = Vec::new();

        let mut terminal_reply: Option<String> = None;
        // When multiple tools are dispatched in parallel, downgrade
        // DoneAndReturn → Done so the LLM sees every result before
        // the loop exits. This prevents orphaned tool_result messages
        // that would otherwise be persisted but never consumed.
        let force_non_terminal = dispatch_calls.len() > 1;

        for (call, result) in dispatch_calls.iter().zip(dispatch_results) {
            match result {
                Err(e) => {
                    warn!(tool = %call.name, "Tool dispatch failed: {e}");
                    messages.push(ChatMessage::tool_error(
                        &call.id,
                        format!("Tool error: {}", e),
                    ));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                    continue;
                }
                Ok(dispatch_result) => match dispatch_result {
                    ToolDispatchResult::Done(result) => {
                        info!(
                            tool = %call.name,
                            "Tool call completed"
                        );
                        messages.push(ChatMessage::tool_result(&call.id, result));
                        let _ = tx
                            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                            .await;
                    }
                    ToolDispatchResult::DoneAndReturn(result) if force_non_terminal => {
                        info!(
                            tool = %call.name,
                            "Tool call completed (terminal downgraded — parallel batch)"
                        );
                        messages.push(ChatMessage::tool_result(&call.id, result));
                        let _ = tx
                            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                            .await;
                    }
                    ToolDispatchResult::DoneAndReturn(result) => {
                        info!(tool = %call.name, "Tool call completed (terminal)");
                        // The call is in the history: so is a result.
                        let (kept, said) = terminal_result(&result, &status_language);
                        messages.push(ChatMessage::tool_result(&call.id, kept));
                        let _ = tx
                            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                            .await;
                        if terminal_reply.is_none() {
                            terminal_reply = Some(said);
                        }
                    }

                    ToolDispatchResult::Failed(said) => {
                        // What the tool said is for the model, not the log.
                        warn!(tool = %call.name, "Tool call failed: the tool answered with an error");
                        messages.push(ChatMessage::tool_error(&call.id, said));
                        let _ = tx
                            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                            .await;
                    }

                    ToolDispatchResult::Blocked(msg) => {
                        warn!(tool = %call.name, "Tool call blocked by policy");
                        messages.push(ChatMessage::tool_error(&call.id, msg));
                        let _ = tx
                            .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                            .await;
                    }

                    ToolDispatchResult::Queued {
                        approval_id,
                        receiver,
                    } => {
                        deferred_queued.push(DeferredQueued {
                            call,
                            approval_id,
                            receiver,
                        });
                    }
                }, // match dispatch_result
            } // Ok(dispatch_result)
        }

        // Wait for the user's answers one after the other.
        for deferred in deferred_queued {
            let call = deferred.call;
            // The user has been asked already: the question was announced
            // when it was stored.
            info!(
                tool = %call.name,
                approval_id = %deferred.approval_id,
                "Waiting for the user's answer"
            );

            let asked_at = Instant::now();
            let answer = tokio::select! {
                waited = timeout(
                    Duration::from_secs(CONFIRMATION_TIMEOUT_SECS),
                    deferred.receiver,
                ) => match waited {
                    Ok(Ok(approved)) => Some(approved),
                    // Nobody will answer this run any more.
                    Ok(Err(_)) => None,
                    Err(_) => {
                        info!(
                            tool = %call.name,
                            approval_id = %deferred.approval_id,
                            timeout_s = CONFIRMATION_TIMEOUT_SECS,
                            "No answer yet; the question stays open"
                        );
                        None
                    }
                },
                // Told to stop while waiting: like nobody answering, the
                // question stays open and nothing is done now.
                _ = stop.stopped() => None,
            };
            // Waiting for the person is not time the turn worked.
            waited += asked_at.elapsed();

            match answer {
                Some(true) => {}
                Some(false) => {
                    warn!(tool = %call.name, "Tool call denied by the user");
                    messages.push(ChatMessage::tool_error(&call.id, DENIED_RESULT.to_string()));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                    continue;
                }
                None => {
                    messages.push(ChatMessage::tool_result(
                        &call.id,
                        "The user has not answered yet, so this was not done. The question \
                         stays open for them: if they say yes later, it is carried out then \
                         and they are told. Do NOT retry it, and say that it waits for their yes."
                            .to_string(),
                    ));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                    continue;
                }
            }

            info!(tool = %call.name, "Tool call approved (async)");

            // Re-dispatch after approval. The dispatcher is told which yes
            // this is, so that it runs the call as the user allowed it —
            // with the text they changed, when they changed one.
            let mut allowed_arguments = call.arguments.clone();
            if let Some(arguments) = allowed_arguments.as_object_mut() {
                arguments.insert(
                    APPROVAL_ID_ARGUMENT.to_string(),
                    serde_json::Value::String(deferred.approval_id.clone()),
                );
            }
            let result = tool_dispatcher(call.name.clone(), allowed_arguments, true).await;

            match result {
                Err(e) => {
                    warn!(tool = %call.name, "Tool dispatch failed after async approval: {e}");
                    messages.push(ChatMessage::tool_error(
                        &call.id,
                        format!("Tool error: {}", e),
                    ));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                }
                Ok(ToolDispatchResult::Done(r)) => {
                    info!(tool = %call.name, "Tool call completed after async approval");
                    messages.push(ChatMessage::tool_result(&call.id, r));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                }
                Ok(ToolDispatchResult::DoneAndReturn(r)) => {
                    info!(
                        tool = %call.name,
                        "Tool call completed after async approval (terminal)"
                    );
                    let (kept, said) = terminal_result(&r, &status_language);
                    messages.push(ChatMessage::tool_result(&call.id, kept));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                    if terminal_reply.is_none() {
                        terminal_reply = Some(said);
                    }
                }
                Ok(ToolDispatchResult::Failed(said)) => {
                    warn!(tool = %call.name, "Tool call failed after async approval: the tool answered with an error");
                    messages.push(ChatMessage::tool_error(&call.id, said));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                }
                _ => {
                    messages.push(ChatMessage::tool_error(
                        &call.id,
                        "Internal error: tool dispatch failed after approval.".to_string(),
                    ));
                    let _ = tx
                        .send(LoopEvent::ToolMessage(messages.last().unwrap().clone()))
                        .await;
                }
            }
        }

        if let Some(reply) = terminal_reply {
            let _ = tx.send(LoopEvent::Token(reply.clone())).await;
            info!(
                iteration,
                iteration_ms = iteration_start.elapsed().as_millis(),
                total_ms = loop_start.elapsed().as_millis(),
                "Tool loop complete — terminal tool result"
            );
            return Ok(LoopOutput {
                reply,
                tool_messages: messages[initial_message_count..].to_vec(),
                iterations_used: iteration,
                elapsed_secs: loop_start.elapsed().as_secs_f64(),
                stopped: false,
                paused: None,
            });
        }
        if stop.is_stopped() {
            info!(iteration, "Tool loop stopped after its tools had run");
            return Ok(stopped_output(String::new(), &messages, iteration + 1));
        }
        info!(
            iteration,
            iteration_ms = iteration_start.elapsed().as_millis(),
            "Tool loop iteration done, continuing to next iteration"
        );
        // Pictures the tools of this step sent for the model to look at come
        // right after the step's results. They are for this request only:
        // not stored, and older ones make room for newer ones.
        let shown = pictures.take();
        if !shown.is_empty() {
            messages.push(super::tool_pictures::message(shown));
            super::tool_pictures::keep_newest(&mut messages, initial_message_count);
        }
        if allowance.wrap_up {
            take_in_round(&mut progress, &calls, &mut messages, round_start);
        }
        iteration += 1;
        // Continue loop — next iteration will stream the post-tool response
    }
}

/// From this round on the status line says that the turn is still at it.
const STILL_WORKING_FROM_ROUND: u32 = 8;

/// Take in what a round's calls answered (`messages[round_start..]`), and
/// tell the model when the same call has failed twice in a row — before a
/// third time ends the turn.
fn take_in_round(
    progress: &mut Progress,
    calls: &[ToolCall],
    messages: &mut Vec<ChatMessage>,
    round_start: usize,
) {
    let outcomes: Vec<CallOutcome<'_>> = messages[round_start..]
        .iter()
        .filter_map(|message| {
            let id = message.tool_call_id.as_deref()?;
            let call = calls.iter().find(|call| call.id == id)?;
            Some(CallOutcome {
                name: &call.name,
                arguments: &call.arguments,
                result: message.content.as_text(),
                failed: message.is_error,
            })
        })
        .collect();
    let failed_in_a_row = progress.round(&outcomes);
    if failed_in_a_row + 1 == allowance::SAME_FAILURE_STOPS_AT {
        messages.push(ChatMessage::user(allowance::same_failure_note(
            failed_in_a_row,
        )));
    }
}

/// The one last answer of a turn whose allowance is used up: the model is
/// told why it has to stop and asked to say how far it got, and nothing it
/// asks for now is carried out. Whatever happens, the person gets a reply:
/// when the model gives none, core's own sentence in their language.
#[allow(clippy::too_many_arguments)]
async fn wrap_up(
    why: Paused,
    provider: &Arc<dyn LlmProvider>,
    messages: &mut Vec<ChatMessage>,
    tools: &[ToolSpec],
    temperature: f32,
    tx: &LoopSender,
    enable_streaming: bool,
    status_language: &str,
    stop: &StopSignal,
) -> String {
    let status = crate::i18n::t(status_language, "chat.wrapping_up").to_string();
    let _ = tx.send(LoopEvent::CapabilityStatus(status)).await;
    messages.push(ChatMessage::user(allowance::wrap_up_note(why)));
    normalize_messages_for_provider(messages, provider.as_ref());
    super::context_budget::trim_to_budget(messages, provider.as_ref());

    // The tools stay on the table (a provider refuses a history of tool
    // calls without them), but a call made now is not carried out.
    let mut text = String::new();
    let mut cut_short = false;
    let mut streamed = false;
    if enable_streaming {
        if let Ok(mut stream) = provider.chat_stream(messages, tools, temperature).await {
            streamed = true;
            loop {
                let next = tokio::select! {
                    next = timeout(Duration::from_secs(STREAM_CHUNK_TIMEOUT_SECS), stream.next()) => next,
                    _ = stop.stopped() => break,
                };
                match next {
                    Ok(Some(Ok(StreamChunk::Text(token)))) => {
                        text.push_str(&token);
                        let _ = tx.send(LoopEvent::Token(token)).await;
                    }
                    Ok(Some(Ok(StreamChunk::ToolCallDelta { .. }))) => cut_short = true,
                    Ok(Some(Ok(StreamChunk::Usage(_)))) => {}
                    Ok(Some(Ok(StreamChunk::Done))) | Ok(None) => break,
                    // What came so far is kept; core's sentence follows.
                    Ok(Some(Err(_))) | Err(_) => {
                        cut_short = true;
                        break;
                    }
                }
            }
        }
    }
    if !streamed {
        match fallback_chat(provider, messages, tools, temperature, stop).await {
            Ok(LlmResponse::Text(answer)) => {
                if !answer.is_empty() {
                    let _ = tx.send(LoopEvent::Token(answer.clone())).await;
                }
                text = answer;
            }
            Ok(LlmResponse::ToolCalls(_)) => cut_short = true,
            Err(error) => {
                warn!("The last answer of a paused turn could not be asked for: {error:#}");
            }
        }
    }
    if stop.is_stopped() {
        return text;
    }
    // No answer, or one that broke off for a tool call: the person is told
    // by core that the work stopped here and how to go on.
    if text.trim().is_empty() || cut_short {
        let key = match why {
            Paused::Stuck => "chat.paused.stuck",
            Paused::OutOfSteps | Paused::OutOfTime => "chat.paused.not_done",
        };
        let own = crate::i18n::t(status_language, key);
        let own = if text.trim().is_empty() {
            own.to_string()
        } else {
            format!("\n\n{own}")
        };
        let _ = tx.send(LoopEvent::Token(own.clone())).await;
        text.push_str(&own);
        warn!(
            reason = why.as_str(),
            cut_short,
            "A paused turn got no last answer from the model; the person was told by core"
        );
    }
    text
}

/// A call whose answer ends the loop: what is kept as its result, and what
/// goes to the person as the reply.
///
/// Words are the reply as they are. A result that is data (a skill that
/// made a file answers with JSON) is never shown to the person as it is:
/// the reply is the sentence the result carries, or the names of the files
/// it handed over, and the result itself is kept as the call's result, so
/// that a later turn still finds the files' ids there.
fn terminal_result(result: &str, language: &str) -> (String, String) {
    let note = |said: &str| {
        if said.trim().is_empty() {
            "Done.".to_string()
        } else {
            "Done. What it answered was given to the user as the reply that follows.".to_string()
        }
    };
    let Ok(serde_json::Value::Object(data)) = serde_json::from_str::<serde_json::Value>(result)
    else {
        return (note(result), result.to_string());
    };
    let words = ["message", "text", "summary", "reply"]
        .iter()
        .filter_map(|key| data.get(*key).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|text| !text.is_empty());
    let files: Vec<&str> = data
        .get("artifact")
        .into_iter()
        .chain(
            data.get("artifacts")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten(),
        )
        .filter(|file| file.get("artifact_id").is_some())
        .filter_map(|file| file.get("filename").and_then(|v| v.as_str()))
        .collect();
    let said = match (words, files.is_empty()) {
        (Some(words), _) => words.to_string(),
        (None, false) => format!(
            "{}\n{}",
            crate::i18n::t(language, "artifact.generated_files"),
            files
                .iter()
                .map(|name| format!("- {name}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        // Data nobody can name: as before, rather than nothing.
        (None, true) => return (note(result), result.to_string()),
    };
    (result.to_string(), said)
}

const STREAM_CHUNK_TIMEOUT_SECS: u64 = 45;
/// What the model reads as the result of a call the person said no to.
pub const DENIED_RESULT: &str = "The user denied this action. Do NOT retry it. \
     Acknowledge the denial and ask how they'd like to proceed.";

/// How the result of a call begins whose arguments did not fit the tool:
/// the model's slip, made again at once.
pub(crate) const INVALID_ARGUMENTS: &str = "Tool argument validation failed for ";

/// Whether this tool result is a step that did not work, as the person
/// sees it (`messages.failed`): the call was made and went wrong, was
/// blocked, or could not be made. Not a call the person said no to — that
/// was their decision — and not one whose arguments the model got wrong and
/// then gave again.
pub fn step_failed(message: &ChatMessage) -> bool {
    let text = message.content.as_text();
    message.tool_call_id.is_some()
        && message.is_error
        && text != DENIED_RESULT
        && !text.starts_with(INVALID_ARGUMENTS)
}

/// How long to wait for user confirmation before treating as denied.
/// Generous because the user may be reading the approval prompt on their phone.
const CONFIRMATION_TIMEOUT_SECS: u64 = 600;

/// Non-streaming fallback for when streaming fails or produces incomplete data.
/// No artificial timeout — the provider's HTTP client handles connection-level
/// timeouts. Large content generation (PDF, coding agents) can legitimately
/// take minutes.
async fn fallback_chat(
    provider: &Arc<dyn LlmProvider>,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    temperature: f32,
    stop: &StopSignal,
) -> Result<LlmResponse> {
    tokio::select! {
        response = provider.chat(messages, tools, temperature) => response,
        // Nothing was written: the loop ends with an empty reply.
        _ = stop.stopped() => Ok(LlmResponse::Text(String::new())),
    }
}

fn parse_streamed_tool_args(args_json: &str) -> Result<serde_json::Value> {
    if args_json.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(args_json) {
        return Ok(v);
    }

    // Providers can occasionally truncate streamed JSON args at EOF.
    // Repair by appending missing closing braces/brackets.
    let repaired = append_missing_json_closers(args_json);
    serde_json::from_str::<serde_json::Value>(&repaired).map_err(|e| anyhow!(e))
}

fn append_missing_json_closers(input: &str) -> String {
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for c in input.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string && c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            in_string = !in_string;
            continue;
        }
        if in_string {
            continue;
        }
        match c {
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.last() == Some(&c) {
                    stack.pop();
                }
            }
            _ => {}
        }
    }

    let mut out = input.to_string();
    while let Some(ch) = stack.pop() {
        out.push(ch);
    }
    out
}

/// Check if a parsed tool call is missing required fields defined in the tool's
/// JSON Schema.  Returns `true` when at least one required field is absent from
/// the arguments object, which indicates the streamed JSON was syntactically
/// valid but semantically incomplete (e.g. `{"title":"Hello"}` when `count` is
/// also required).
fn missing_required_tool_args(call: &ToolCall, tools: &[ToolSpec]) -> bool {
    let spec = match tools.iter().find(|t| t.name == call.name) {
        Some(s) => s,
        None => return false, // Unknown tool — can't validate, let dispatch handle it
    };

    let required = match spec.parameters.get("required").and_then(|v| v.as_array()) {
        Some(arr) => arr,
        None => return false, // No required fields in schema
    };

    let args_obj = match call.arguments.as_object() {
        Some(o) => o,
        None => return !required.is_empty(), // Non-object args but required fields exist
    };

    for field in required {
        if let Some(name) = field.as_str() {
            // Treat both missing and explicit null as absent
            if !args_obj.contains_key(name) || args_obj[name].is_null() {
                debug!(
                    tool = %call.name,
                    missing_field = %name,
                    "Required tool argument missing from streamed args"
                );
                return true;
            }
        }
    }

    false
}

fn validate_tool_call_args_against_schema(call: &ToolCall, tools: &[ToolSpec]) -> Option<String> {
    let spec = tools.iter().find(|t| t.name == call.name)?;
    validate_value_against_schema(&call.arguments, &spec.parameters, "$")
}

fn validate_value_against_schema(
    value: &serde_json::Value,
    schema: &serde_json::Value,
    path: &str,
) -> Option<String> {
    let expected_type = schema.get("type").and_then(|v| v.as_str());
    if let Some(t) = expected_type {
        let type_ok = match t {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "number" => value.is_number(),
            _ => true,
        };
        if !type_ok {
            return Some(format!("{path} expected {t}"));
        }
    }

    if value.is_object() {
        let obj = value.as_object().expect("checked above");
        if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
            for field in required {
                if let Some(name) = field.as_str() {
                    if !obj.contains_key(name) || obj[name].is_null() {
                        return Some(format!("{path}.{name} is required"));
                    }
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(|v| v.as_object()) {
            for (key, child_schema) in properties {
                let Some(child_value) = obj.get(key) else {
                    continue;
                };
                if child_value.is_null() {
                    continue;
                }
                let child_path = format!("{path}.{key}");
                if let Some(err) =
                    validate_value_against_schema(child_value, child_schema, &child_path)
                {
                    return Some(err);
                }
            }
        }
    }

    if value.is_array() {
        if let Some(item_schema) = schema.get("items") {
            let arr = value.as_array().expect("checked above");
            for (idx, item) in arr.iter().enumerate() {
                let item_path = format!("{path}[{idx}]");
                if let Some(err) = validate_value_against_schema(item, item_schema, &item_path) {
                    return Some(err);
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tools_data_is_never_the_reply() {
        use super::terminal_result;
        // A skill that made a file answers with data: the person reads the
        // file's name, the history keeps the data with the file's id.
        let made = r#"{"artifact":{"artifact_id":"a-1","filename":"snacks.pdf","mime_type":"application/pdf","size_bytes":9},"meta":{"images_added":6},"ok":true}"#;
        let (kept, said) = terminal_result(made, "de");
        assert_eq!(said, "Erstellte Dateien:\n- snacks.pdf");
        assert_eq!(kept, made);
        assert!(!said.contains('{') && !said.contains("artifact"));
        let (_, said) = terminal_result(
            r#"{"artifacts":[{"artifact_id":"a","filename":"one.jpg"},{"artifact_id":"b","filename":"two.jpg"}]}"#,
            "en",
        );
        assert_eq!(said, "Generated files:\n- one.jpg\n- two.jpg");
        // A sentence the result carries is the reply.
        let (kept, said) = terminal_result(r#"{"ok":true,"message":" The list is saved. "}"#, "en");
        assert_eq!(said, "The list is saved.");
        assert!(kept.contains("\"ok\":true"));
        // Words stay words.
        let (kept, said) = terminal_result("Here you are.", "en");
        assert_eq!(said, "Here you are.");
        assert!(kept.starts_with("Done. What it answered"));
        assert_eq!(terminal_result("", "en").0, "Done.");
    }

    #[test]
    fn a_step_that_did_not_work_is_told_from_a_no_and_from_a_slip() {
        // What went wrong, was blocked or could not be made did not work.
        assert!(step_failed(&ChatMessage::tool_error(
            "c1",
            "Tool error: no route"
        )));
        assert!(step_failed(&ChatMessage::tool_error(
            "c1",
            r#"{"status":"failed","error":"busy"}"#
        )));
        // The person's own no is not a failure, and neither is a call the
        // model worded wrongly and made again.
        assert!(!step_failed(&ChatMessage::tool_error("c1", DENIED_RESULT)));
        assert!(!step_failed(&ChatMessage::tool_error(
            "c1",
            format!("{INVALID_ARGUMENTS}'calendar__find': missing `from`. Regenerate")
        )));
        // A result is a result, and only a tool's answer is a step.
        assert!(!step_failed(&ChatMessage::tool_result("c1", "done")));
        assert!(!step_failed(&ChatMessage::assistant("Tool error: x")));
    }

    use super::parse_streamed_tool_args;
    use super::*;

    #[test]
    fn parses_complete_json_args() {
        let v = parse_streamed_tool_args(r#"{"title":"Hello","count":1}"#).unwrap();
        assert_eq!(v["title"], "Hello");
    }

    #[test]
    fn repairs_truncated_json_args() {
        let v = parse_streamed_tool_args(r#"{"title":"Hello","opts":{"a":1"#).unwrap();
        assert_eq!(v["opts"]["a"], 1);
    }

    fn make_tool_spec(name: &str, required: &[&str]) -> ToolSpec {
        let required_json: Vec<serde_json::Value> =
            required.iter().map(|s| serde_json::json!(s)).collect();
        ToolSpec {
            name: name.to_string(),
            description: String::new(),
            parameters: serde_json::json!({
                "type": "object",
                "required": required_json,
                "properties": {}
            }),
        }
    }

    #[test]
    fn detects_missing_required_args() {
        let tools = vec![make_tool_spec("send_email", &["to", "subject", "body"])];
        let call = ToolCall {
            id: "c1".to_string(),
            name: "send_email".to_string(),
            arguments: serde_json::json!({"to": "a@b.com"}),
        };
        assert!(missing_required_tool_args(&call, &tools));
    }

    #[test]
    fn passes_when_all_required_present() {
        let tools = vec![make_tool_spec("send_email", &["to", "subject", "body"])];
        let call = ToolCall {
            id: "c1".to_string(),
            name: "send_email".to_string(),
            arguments: serde_json::json!({"to": "a@b.com", "subject": "hi", "body": "hello"}),
        };
        assert!(!missing_required_tool_args(&call, &tools));
    }

    #[test]
    fn unknown_tool_passes_validation() {
        let tools = vec![make_tool_spec("send_email", &["to"])];
        let call = ToolCall {
            id: "c1".to_string(),
            name: "unknown_tool".to_string(),
            arguments: serde_json::json!({}),
        };
        assert!(!missing_required_tool_args(&call, &tools));
    }

    #[test]
    fn null_required_arg_treated_as_missing() {
        let tools = vec![make_tool_spec("send_email", &["to"])];
        let call = ToolCall {
            id: "c1".to_string(),
            name: "send_email".to_string(),
            arguments: serde_json::json!({"to": null}),
        };
        assert!(missing_required_tool_args(&call, &tools));
    }

    // ── How far a loop goes (`allowance`) ────────────────────────────────

    use crate::proactive::test_support::ScriptedModel;

    /// Run the loop against a scripted model with one tool, `look`, that
    /// answers something new every time.
    async fn run_with(model: Arc<ScriptedModel>, allowance: Allowance) -> Result<LoopOutput> {
        let (tx, mut rx) = mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        run_loop(
            model,
            vec![
                ChatMessage::system("sys"),
                ChatMessage::user("Look around."),
            ],
            vec![ToolSpec {
                name: "look".to_string(),
                description: String::new(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            }],
            0.0,
            allowance,
            tx,
            false,
            "en".to_string(),
            StopSignal::default(),
            |name| name.to_string(),
            move |_, _, _| {
                let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move { Ok(ToolDispatchResult::Done(format!("seen {n}"))) })
            },
        )
        .await
    }

    async fn looks(model: &ScriptedModel, count: usize) {
        for n in 0..count {
            model
                .push_tool_call("look", serde_json::json!({ "n": n }))
                .await;
        }
    }

    #[tokio::test]
    async fn a_fixed_allowance_fails_at_its_limit_as_a_run_nobody_watches_always_did() {
        let model = Arc::new(ScriptedModel::default());
        looks(&model, 5).await;
        let failed = run_with(model.clone(), Allowance::fixed(2)).await;
        assert!(
            failed
                .err()
                .is_some_and(|error| error.to_string().contains("exceeded 2 iterations"))
        );
        // Two rounds and nothing after them: no note, no last answer.
        let calls = model.calls().await;
        assert_eq!(calls.len(), 2);
        assert!(!calls[1].text().contains(allowance::NOTE_MARK));
    }

    #[tokio::test]
    async fn a_turn_whose_time_is_used_up_ends_with_a_last_answer() {
        let model = Arc::new(ScriptedModel::default());
        model
            .push(LlmResponse::Text("This is how far I got.".into()))
            .await;
        let output = run_with(
            model.clone(),
            Allowance {
                rounds: 60,
                extend_by: 15,
                extensions: 2,
                // Used up before the first round.
                wall_time: Some(Duration::from_nanos(1)),
                warn_at: 5,
                stop_when_stuck: true,
                wrap_up: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(output.reply, "This is how far I got.");
        assert_eq!(output.paused, Some(Paused::OutOfTime));
        assert!(!output.stopped);
        let calls = model.calls().await;
        assert_eq!(
            calls
                .last()
                .unwrap()
                .messages
                .last()
                .unwrap()
                .content
                .as_text(),
            allowance::wrap_up_note(Paused::OutOfTime)
        );
    }

    #[tokio::test]
    async fn a_turn_that_ends_in_time_is_told_nothing_and_is_not_paused() {
        let model = Arc::new(ScriptedModel::default());
        looks(&model, 3).await;
        model.push(LlmResponse::Text("Done.".into())).await;
        let output = run_with(
            model.clone(),
            Allowance {
                rounds: 60,
                extend_by: 15,
                extensions: 2,
                wall_time: Some(Duration::from_secs(1800)),
                warn_at: 5,
                stop_when_stuck: true,
                wrap_up: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(output.reply, "Done.");
        assert_eq!(output.paused, None);
        assert_eq!(output.iterations_used, 3);
        for call in model.calls().await {
            assert!(!call.text().contains(allowance::NOTE_MARK));
        }
    }

    #[tokio::test]
    async fn waiting_for_the_persons_answer_is_not_time_the_turn_worked() {
        let model = Arc::new(ScriptedModel::default());
        looks(&model, 1).await;
        model.push(LlmResponse::Text("Done.".into())).await;
        let (tx, mut rx) = mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let output = run_loop(
            model.clone(),
            vec![ChatMessage::system("sys"), ChatMessage::user("Do it.")],
            vec![ToolSpec {
                name: "look".to_string(),
                description: String::new(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            }],
            0.0,
            Allowance {
                rounds: 60,
                extend_by: 0,
                extensions: 0,
                // Less than the person takes to answer.
                wall_time: Some(Duration::from_millis(300)),
                warn_at: 5,
                stop_when_stuck: true,
                wrap_up: true,
            },
            tx,
            false,
            "en".to_string(),
            StopSignal::default(),
            |name| name.to_string(),
            |_, _, approved| {
                Box::pin(async move {
                    if approved {
                        return Ok(ToolDispatchResult::Done("done".to_string()));
                    }
                    // The person is asked, and says yes after a while.
                    let (answer, receiver) = oneshot::channel();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        let _ = answer.send(true);
                    });
                    Ok(ToolDispatchResult::Queued {
                        approval_id: "a1".to_string(),
                        receiver,
                    })
                })
            },
        )
        .await
        .unwrap();
        assert!(output.elapsed_secs >= 0.6);
        assert_eq!(output.reply, "Done.");
        assert_eq!(output.paused, None);
    }
}
