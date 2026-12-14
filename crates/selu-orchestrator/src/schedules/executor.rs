/// Schedule executor: background task that fires due schedules.
///
/// Runs every 30 seconds, finds schedules where `next_run_at <= now()`,
/// creates or reuses a schedule thread for each target pipe, and runs the schedule's
/// prompt through the agent engine.  The agent's reply is then delivered
/// to the pipe via the channel registry (iMessage, webhooks, etc.).
use tracing::{debug, error, info, warn};

use crate::agents::engine::ChannelKind;
use crate::agents::thread as thread_mgr;
use crate::channels::ChannelMessage;
use crate::services::runs::{RunInput, RunMode, RunRequest, RunTrigger, RunWatch, start_run};
use crate::state::AppState;

/// Check for and execute all due schedules.
///
/// Called by the background interval task in main.rs.
/// Also cleans up fired one-shot reminders older than 7 days.
pub async fn tick(state: &AppState) {
    // Clean up stale fired reminders (cheap no-op most of the time)
    super::cleanup_fired_reminders(&state.db).await;

    let due = match super::fetch_due_schedules(&state.db).await {
        Ok(d) => d,
        Err(e) => {
            error!("Failed to fetch due schedules: {e}");
            return;
        }
    };

    if due.is_empty() {
        return;
    }

    info!("Executing {} due schedule(s)", due.len());

    for schedule in due {
        // Advance the schedule immediately so it won't re-fire if execution is slow
        super::mark_executed(
            &state.db,
            &schedule.id,
            &schedule.timezone,
            &schedule.cron_expression,
            schedule.one_shot,
        )
        .await;

        if schedule.pipe_ids.is_empty() {
            error!("Schedule {} has no pipes assigned, skipping", schedule.id);
            continue;
        }

        for pipe_id in &schedule.pipe_ids {
            let state = state.clone();
            let pipe_id = pipe_id.clone();
            let user_id = schedule.user_id.clone();
            let schedule_id = schedule.id.clone();
            let schedule_name = schedule.name.clone();
            let prompt = schedule.prompt.clone();

            tokio::spawn(async move {
                execute_on_pipe(
                    &state,
                    &pipe_id,
                    &user_id,
                    &schedule_id,
                    &schedule_name,
                    &prompt,
                )
                .await;
            });
        }
    }
}

/// Execute a schedule's prompt on a single pipe.
///
/// Creates a new thread, runs the prompt as a turn of the assistant, and delivers
/// the reply via the channel registry (iMessage, webhook, etc.).
async fn execute_on_pipe(
    state: &AppState,
    pipe_id: &str,
    user_id: &str,
    schedule_id: &str,
    schedule_name: &str,
    prompt: &str,
) {
    // Reuse one thread per schedule and pipe so scheduled activity stays in
    // one predictable place instead of flooding the main conversation list.
    let thread =
        match thread_mgr::find_or_create_schedule_thread(&state.db, pipe_id, user_id, schedule_id)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                error!(
                    "Failed to create or reuse thread for schedule on pipe {}: {}",
                    pipe_id, e
                );
                return;
            }
        };

    let thread_id = thread.id.to_string();

    // Pre-set the thread title from the schedule prompt so the sidebar shows
    // something meaningful instead of falling back to the first message content
    // (which would be the raw tool-call summary like "[calling set_reminder]").
    let title_source = if schedule_name.trim().is_empty() {
        prompt
    } else {
        schedule_name
    };
    let title: String = title_source.chars().take(60).collect::<String>();
    let title = title.trim();
    if !title.is_empty() {
        let _ = thread_mgr::set_title(&state.db, &thread_id, title).await;
    }

    // No label row is written for the run. One used to be inserted here with
    // the role `status`, which `messages.role` has never allowed (CHECK), so
    // the insert always failed and the error was discarded. The prompt is
    // not stored as a "user" message either; the engine appends it to what
    // the model sees, which has to end with one.
    // Determine the channel kind: if a sender is registered for this pipe
    // (e.g. BlueBubbles/iMessage), use ThreadedNonInteractive so that
    // "Ask" tool policies trigger async approval prompts. Otherwise fall
    // back to NonInteractive (Ask → Block).
    let has_sender = state.channel_registry.has_sender(pipe_id).await;
    let channel_kind = if has_sender {
        ChannelKind::ThreadedNonInteractive {
            pipe_id: pipe_id.to_string(),
            thread_id: thread_id.clone(),
        }
    } else {
        ChannelKind::NonInteractive
    };

    // Determine the user's preferred language so we can instruct the agent
    // to respond in that language even though the prompt may have been stored
    // in a different language (e.g. English).
    let user_lang = crate::i18n::user_language(&state.db, user_id).await;
    let lang_instruction = match user_lang.as_str() {
        "de" => "Antworte auf Deutsch. ",
        "en" => "",
        _ => "Antworte auf Deutsch. ",
    };
    // Tell the agent that the output will be delivered to the pipe automatically.
    // Without this, words like "schicke" in schedule prompts make it reach for
    // a tool that sends something instead of simply replying.
    let delivery_hint = match user_lang.as_str() {
        "de" => {
            "Deine Antwort wird automatisch in diesem Kanal zugestellt. \
                 Antworte direkt mit dem Text — sende KEINE E-Mail, \
                 es sei denn, der Prompt verlangt es ausdrücklich. "
        }
        _ => {
            "Your reply will be delivered to this channel automatically. \
              Reply with the text directly — do NOT send email \
              unless the prompt explicitly asks for it. "
        }
    };
    let full_prompt = format!("{}{}{}", lang_instruction, delivery_hint, prompt);

    let request = RunRequest {
        user_id: user_id.to_string(),
        thread_id: thread_id.clone(),
        pipe_id: pipe_id.to_string(),
        trigger: RunTrigger::Schedule,
        trigger_ref: Some(schedule_id.to_string()),
        mode: RunMode::Chat,
        input: RunInput {
            text: full_prompt,
            // The prompt is the schedule's, not something the user wrote here.
            skip_user_persist: true,
            ..RunInput::default()
        },
        channel_kind,
        watch: RunWatch::Status,
    };

    let turn_result = start_run(state, request).await;
    // Nothing is streamed for a scheduled turn, so tell connected chat
    // clients that the schedule thread changed and they should refetch it.
    if let Err(e) = state
        .conversation_events
        .publish(
            &state.db,
            user_id,
            &thread_id,
            None,
            "conversation.changed",
            Some(&thread_id),
            serde_json::json!({ "source": "schedule", "schedule_id": schedule_id }),
        )
        .await
    {
        warn!(pipe_id = %pipe_id, "Could not publish schedule thread change: {e:#}");
    }
    let output = match turn_result {
        Ok(t) if !t.reply_text.is_empty() || !t.attachments.is_empty() => t,
        Ok(_) => {
            warn!(pipe_id = %pipe_id, "Schedule agent turn returned empty reply");
            return;
        }
        Err(e) => {
            error!("Schedule execution failed on pipe {}: {}", pipe_id, e);
            let _ = thread_mgr::fail_thread(&state.db, &thread_id).await;
            return;
        }
    };

    debug!(
        pipe_id = %pipe_id,
        reply_len = output.reply_text.len(),
        "Schedule executed, delivering reply"
    );

    let attachments = crate::agents::artifacts::to_outbound_attachments(
        &state.artifacts,
        &output.attachments,
        user_id,
        &state.public_base_url(),
        &state.config.encryption_key,
        true,
    )
    .await;
    let outbound_msg = ChannelMessage {
        text: output.reply_text,
        attachments,
    };

    // Deliver the reply via the channel registry.
    // Bot-initiated messages don't reply to any prior external message,
    // so reply_to_guid is None — this starts a new conversation thread
    // in the external channel (e.g. a new iMessage).
    match state
        .channel_registry
        .send(pipe_id, &thread_id, &outbound_msg, None)
        .await
    {
        Ok(sent_guid) => {
            info!(pipe_id = %pipe_id, "Schedule reply delivered");
            // Store the outbound GUID so future user replies are matched
            // back to this thread.
            if let Some(ref guid) = sent_guid {
                let _ = thread_mgr::update_reply_guid(&state.db, &thread_id, pipe_id, guid).await;
            }
        }
        Err(e) => {
            // No sender registered (e.g. web-only pipe) — the reply is
            // already persisted in the messages table by run_turn, so
            // it will be visible in the web UI.  This is not an error.
            debug!(
                pipe_id = %pipe_id,
                error = %e,
                "No channel sender for pipe, reply visible in web UI only"
            );
        }
    }

    // Notify the schedule owner's mobile device(s) via push only when the
    // schedule targets a "web" (mobile) pipe.  Schedules on iMessage/webhook
    // pipes already deliver via their channel — no extra push needed.
    let pipe_transport: Option<String> =
        sqlx::query_scalar!("SELECT transport FROM pipes WHERE id = ?", pipe_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
    if pipe_transport.as_deref() != Some("web") {
        debug!(pipe_id = %pipe_id, transport = ?pipe_transport, "Skipping push — not a mobile pipe");
        return;
    }

    if crate::services::system_updates::push_notifications_enabled(&state).await {
        let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
            Ok(id) => id,
            Err(e) => {
                warn!(error = %e, "Failed to load instance_id for schedule push");
                return;
            }
        };

        let tokens = crate::devices::registry::push_tokens(&state.db, user_id)
            .await
            .unwrap_or_default();

        if tokens.is_empty() {
            debug!(user_id = %user_id, "No device tokens for schedule push");
            return;
        }

        let push_body = if user_lang.starts_with("de") {
            "Zeitplan abgeschlossen"
        } else {
            "Schedule completed"
        };
        let client = reqwest::Client::new();
        for token in &tokens {
            let payload = serde_json::json!({
                "instance_id": instance_id,
                "device_token": token,
                "pipe_id": pipe_id,
                "thread_id": thread_id,
                "title": "selu",
                "body": push_body,
            });
            match client
                .post("https://selu.bot/api/relay/push-device")
                .header("X-Instance-Id", &instance_id)
                .json(&payload)
                .send()
                .await
            {
                Ok(resp) => info!(status = %resp.status(), "Schedule push sent to device"),
                Err(e) => warn!(error = %e, "Schedule push to device failed"),
            }
        }
    }
}
