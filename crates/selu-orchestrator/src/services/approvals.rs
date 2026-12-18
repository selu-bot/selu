//! Answering what waits for the user's yes or no — from the web, the phone
//! or a messaging channel — and carrying out what they said yes to.
//!
//! A question is a row in `approvals`. A run that is still waiting is told
//! the answer and goes on. When no run waits any more (it had nobody
//! watching, it gave up waiting, or the server was restarted), the stored
//! call is carried out here exactly as it was approved, and the Selu is told
//! what became of it so it can follow up.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::notifications::outbox;
use crate::permissions::approvals::{self, Approval, NewApproval};
use crate::proactive::cards::{self, Card, Proposal, ProposedAction, UserState};
use crate::proactive::delivery::Decision;
use crate::providers::ingest::{SignalEnvelope, write_core_signal};
use crate::services::runs::{self, RunStatus};
use crate::state::AppState;

/// The kinds of a card's buttons that answer its question. Core puts them
/// on the card; a model cannot.
pub const ACTION_APPROVE: &str = "approve";
pub const ACTION_DENY: &str = "deny";

/// The kinds of signal an answered question leaves behind.
pub const KIND_DONE: &str = "approval.carried_out";
pub const KIND_FAILED: &str = "approval.not_carried_out";

/// Whether a signal says what became of something the user allowed.
pub fn is_result_kind(kind: &str) -> bool {
    matches!(kind, KIND_DONE | KIND_FAILED)
}

/// What an answer led to.
pub struct Decided {
    /// The approvals this answer settled, as they are now. Empty when there
    /// was nothing left to answer: somebody was quicker, or it ran out.
    pub settled: Vec<Approval>,
    /// The stored calls being carried out, when no run was waiting for them.
    #[cfg(test)]
    pub work: Option<JoinHandle<()>>,
}

impl Decided {
    pub fn is_settled(&self) -> bool {
        !self.settled.is_empty()
    }
}

/// How a question a run has is put to the user.
pub enum Asked<'a> {
    /// In the conversation somebody follows: the run waits for the answer,
    /// and says the question in the tool's own words when it has some.
    InConversation { message: Option<&'a str> },
    /// On a messaging channel: the run waits there, and the question shows
    /// up in the user's apps too.
    OnChannel,
    /// On a card, once the run is over. The run does not wait.
    OnCard,
}

/// A question that has been put to the user.
pub struct Question {
    pub approval: Approval,
    /// The answer, for a run that waits for it.
    pub answer: Option<oneshot::Receiver<bool>>,
}

/// Put a question to the user: store the call and announce it.
///
/// The row is what makes a question answerable — any client that lists what
/// waits can answer it from then on. So two things are in place before the
/// row is: the run already listens (an answer that found no run would be
/// carried out without it, and the run would wait for good), and answers
/// are held back until `approval.requested` is on the events stream (so
/// nobody hears the answer before the question).
pub async fn ask(state: &AppState, new: &NewApproval<'_>, asked: Asked<'_>) -> Result<Question> {
    let id = Uuid::new_v4().to_string();
    let _asking = state.approvals.asking(&id);
    let answer = (!matches!(asked, Asked::OnCard)).then(|| state.approvals.wait_for(&id));
    let approval = match approvals::create_as(&state.db, &id, new, state.proactive.now()).await {
        Ok(approval) => approval,
        Err(error) => {
            state.approvals.forget(&id);
            return Err(error);
        }
    };
    match asked {
        Asked::InConversation { message } => {
            if let (Some(thread_id), Some(run_id)) = (&approval.thread_id, &approval.run_id) {
                let _ = runs::set_run_status(
                    state,
                    &approval.user_id,
                    thread_id,
                    run_id,
                    RunStatus::WaitingForApproval,
                    None,
                )
                .await;
            }
            publish_requested(state, &approval, message).await;
        }
        Asked::OnChannel => publish_requested(state, &approval, Some(&approval.summary)).await,
        // Its card announces it.
        Asked::OnCard => {}
    }
    Ok(Question { approval, answer })
}

/// Record the user's yes or no to one question.
pub async fn decide(
    state: &AppState,
    user_id: &str,
    approval_id: &str,
    approved: bool,
    via: &str,
) -> Result<Decided> {
    let ids = [approval_id.to_string()];
    decide_all(state, user_id, &ids, approved, via).await
}

/// Record the user's yes or no to everything a card asks.
pub async fn decide_card(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    approved: bool,
    via: &str,
) -> Result<Decided> {
    let ids: Vec<String> = approvals::on_card(&state.db, user_id, card_id)
        .await?
        .into_iter()
        .filter(Approval::is_pending)
        .map(|approval| approval.id)
        .collect();
    decide_all(state, user_id, &ids, approved, via).await
}

async fn decide_all(
    state: &AppState,
    user_id: &str,
    ids: &[String],
    approved: bool,
    via: &str,
) -> Result<Decided> {
    let db = &state.db;
    let now = state.proactive.now();
    let mut settled = Vec::new();
    // What no run waits for any more, and so is carried out here.
    let mut stored = Vec::new();
    for id in ids {
        // A question that is being asked this moment is answered once it
        // has been announced.
        state.approvals.announced(id).await;
        // Only one answer settles a question, however many arrive.
        let Some(approval) = approvals::settle(db, user_id, id, approved, via, now).await? else {
            continue;
        };
        let claimed = approved && approvals::claim_execution(db, &approval.id, now).await?;
        match state.approvals.waiter(&approval.id) {
            // The run that asked goes on and makes the call itself. It is
            // told last: what it does next comes after the answer on the
            // stream, and it may be finished the moment it hears.
            Some(waiter) => {
                if let (Some(thread_id), Some(run_id)) = (&approval.thread_id, &approval.run_id)
                    && !approvals::run_still_asks(db, run_id).await?
                {
                    let _ = runs::set_run_status(
                        state,
                        user_id,
                        thread_id,
                        run_id,
                        RunStatus::Running,
                        None,
                    )
                    .await;
                }
                publish_decided(state, &approval).await;
                // It stopped waiting in the meantime: carried out here.
                if waiter.send(approved).is_err() && claimed {
                    stored.push(approval.clone());
                }
            }
            None => {
                if claimed {
                    stored.push(approval.clone());
                }
                publish_decided(state, &approval).await;
            }
        }
        // The third yes to the same reversible thing: ask once whether to
        // just do it from now on.
        if approved
            && let Err(error) =
                crate::proactive::learning::offer_trust(state, user_id, &approval).await
        {
            tracing::warn!("Could not ask whether to do this unasked from now on: {error:#}");
        }
        settled.push(approval);
    }

    // A card whose questions are all answered is done with.
    let mut cards_seen: Vec<&str> = Vec::new();
    for approval in &settled {
        let Some(card_id) = approval.card_id.as_deref() else {
            continue;
        };
        if cards_seen.contains(&card_id) {
            continue;
        }
        cards_seen.push(card_id);
        if let Err(error) = close_card_if_answered(state, user_id, card_id).await {
            tracing::warn!(card_id, "Could not close an answered card: {error:#}");
        }
    }

    // Whoever answered is not kept waiting for a tool or a phone.
    let work: Option<JoinHandle<()>> = (!stored.is_empty()).then(|| {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = carry_out(&state, stored).await {
                tracing::error!("Could not carry out what was allowed: {error:#}");
            }
        })
    });
    #[cfg(not(test))]
    drop(work);
    Ok(Decided {
        settled,
        #[cfg(test)]
        work,
    })
}

/// What both events about a question carry: its id, where it stands, its
/// card when it is on one, and the question itself as
/// `GET /api/v1/approvals` lists it — so a client can put it into its list
/// or take it out without reading the list again.
pub fn event_payload(approval: &Approval) -> Value {
    json!({
        "approval_id": approval.id,
        "status": approval.status,
        "card_id": approval.card_id,
        "approval": approval.view(),
    })
}

/// Tell every open client that a question waits: `approval.requested` on
/// the events stream, with the question as the list of what waits shows
/// it, so a client can add it without reading the list again. `message` is
/// the question in words. What the Selu asks on its own is not announced
/// here: its card is.
async fn publish_requested(state: &AppState, approval: &Approval, message: Option<&str>) {
    let mut payload = event_payload(approval);
    payload["tool_name"] = json!(approval.tool_label);
    payload["message"] = json!(message);
    payload["arguments"] = approvals::public_args(&approval.args);
    publish(state, approval, "approval.requested", payload).await;
}

/// Tell every open client that a question was answered: `approval.decided`
/// on the events stream, on the conversation it was asked in. One that was
/// asked in no conversation — on a card — is announced on the Selu chat, so
/// that it leaves every list at once too.
async fn publish_decided(state: &AppState, approval: &Approval) {
    publish(state, approval, "approval.decided", event_payload(approval)).await;
}

async fn publish(state: &AppState, approval: &Approval, event_type: &str, payload: Value) {
    let published = async {
        // A run belongs to its own conversation, so it is only named there.
        let (thread_id, run_id) = match approval.thread_id.clone() {
            Some(thread_id) => (thread_id, approval.run_id.as_deref()),
            None => (
                outbox::main_thread(&state.db, &approval.user_id).await?.1,
                None,
            ),
        };
        state
            .conversation_events
            .publish(
                &state.db,
                &approval.user_id,
                &thread_id,
                run_id,
                event_type,
                Some(&approval.id),
                payload,
            )
            .await
    };
    if let Err(error) = published.await {
        tracing::warn!(approval_id = %approval.id, "Could not publish {event_type}: {error:#}");
    }
}

/// A card is done with once nothing on it waits any more: used when the
/// user said yes to something on it, put away when they said no to all.
async fn close_card_if_answered(state: &AppState, user_id: &str, card_id: &str) -> Result<()> {
    let on_card = approvals::on_card(&state.db, user_id, card_id).await?;
    if on_card.iter().any(Approval::is_pending) {
        return Ok(());
    }
    if on_card
        .iter()
        .any(|approval| approval.status == approvals::APPROVED)
    {
        if cards::mark_acted(&state.db, user_id, card_id).await? {
            crate::proactive::attention::note(
                &state.db,
                user_id,
                card_id,
                crate::proactive::attention::Outcome::Acted,
            )
            .await;
            if let Some(card) = cards::get(&state.db, user_id, card_id).await? {
                outbox::publish_card(state, user_id, "card.updated", &card).await;
            }
        }
    } else if let Some((card, changed)) =
        cards::set_state(&state.db, user_id, card_id, UserState::Dismissed).await?
    {
        if changed {
            outbox::publish_card(state, user_id, "card.updated", &card).await;
        }
    }
    Ok(())
}

/// Carry out stored calls the user allowed, one after the other, and tell
/// the Selu what became of them — one signal for all of them, so that one
/// short look follows up.
async fn carry_out(state: &AppState, allowed: Vec<Approval>) -> Result<()> {
    let db = &state.db;
    let Some(first) = allowed.first() else {
        return Ok(());
    };
    let user_id = first.user_id.clone();
    let mut outcomes = Vec::new();
    let mut failed = 0;
    for approval in &allowed {
        let outcome = crate::agents::engine::run_stored_call(state, approval).await;
        let (result, error_code) = match &outcome {
            Ok(text) => {
                let value =
                    serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!(text.as_str()));
                // A device that could not do it says so in its answer.
                let said_failed = value.get("status").and_then(Value::as_str) == Some("failed");
                (Some(value), said_failed.then_some("approval.call_failed"))
            }
            Err(error) => {
                tracing::warn!(approval_id = %approval.id, "An allowed call failed: {error:#}");
                (None, Some("approval.call_failed"))
            }
        };
        approvals::record_outcome(db, &approval.id, result.as_ref(), error_code).await?;
        if error_code.is_some() {
            failed += 1;
        }
        outcomes.push(json!({
            "approval_id": approval.id,
            "what_was_allowed": approval.summary,
            // How the record words it once it is done: the words to use
            // when telling the user that it was.
            "once_done_it_reads": crate::agents::engine::done_message(&approval.args),
            "outcome": if error_code.is_some() {
                "It could not be done."
            } else {
                "It was carried out."
            },
            "result": result,
        }));
        publish_decided(
            state,
            &approvals::get(db, &user_id, &approval.id)
                .await?
                .unwrap_or_else(|| approval.clone()),
        )
        .await;
    }

    let provider_id = crate::devices::commands::hands_provider(db).await?;
    let title = allowed
        .iter()
        .map(|approval| approval.summary.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    write_core_signal(
        db,
        &user_id,
        &provider_id,
        &SignalEnvelope {
            kind: if failed == allowed.len() {
                KIND_FAILED
            } else {
                KIND_DONE
            }
            .to_string(),
            dedup_key: format!("approval:{}", first.id),
            title: title.chars().take(300).collect(),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: None,
            hint_urgency: None,
            payload: json!({
                "the_user_allowed": outcomes,
                "asked_in_run": first.run_id,
                "card_id": first.card_id,
            }),
            occurred_at: state.proactive.now(),
            expires_at: None,
        },
    )
    .await
    .context("tell the Selu what became of what was allowed")?;
    Ok(())
}

// ── A messaging channel ──────────────────────────────────────────────────────

/// What a message on a messaging channel did to an open question.
pub struct ChannelAnswer {
    /// What to say back, in the user's language.
    pub reply: String,
    #[cfg(test)]
    pub decided: Decided,
}

/// Take a message on a messaging channel as the answer to an open question
/// — when it is one. Only a plain yes or no counts (see
/// [`approvals::answer_in`]), and only while the question is the last thing
/// the user was asked there: once they have written something else on the
/// channel, a later "yes" is a message like any other and the question
/// waits in their app. `None`: treat the message as a normal one.
pub async fn answer_from_channel(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    text: &str,
) -> Result<Option<ChannelAnswer>> {
    let Some(approved) = approvals::answer_in(text) else {
        return Ok(None);
    };
    let db = &state.db;
    // The newest question put to the user on this channel: by a run that
    // talks to them here, or on a card that was sent here.
    let asked = sqlx::query!(
        r#"SELECT a.id as "id!", a.card_id, a.created_at as "asked_at!: String"
           FROM approvals a
           WHERE a.user_id = ?1 AND a.status = 'pending' AND a.card_id IS NULL AND a.pipe_id = ?2
           UNION ALL
           SELECT a.id as "id!", a.card_id, o.sent_at as "asked_at!: String"
           FROM approvals a
           JOIN notification_outbox o
             ON o.card_id = a.card_id AND o.user_id = a.user_id
            AND o.channel = 'messaging' AND o.pipe_id = ?2 AND o.status = 'sent'
           WHERE a.user_id = ?1 AND a.status = 'pending'
           ORDER BY 3 DESC, 1 LIMIT 1"#,
        user_id,
        pipe_id
    )
    .fetch_optional(db)
    .await?;
    let Some(asked) = asked else {
        return Ok(None);
    };
    let written_since = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM messages
           WHERE pipe_id = ? AND role = 'user' AND datetime(created_at) > datetime(?)"#,
        pipe_id,
        asked.asked_at
    )
    .fetch_one(db)
    .await?;
    if written_since > 0 {
        return Ok(None);
    }

    let decided = match asked.card_id.as_deref() {
        Some(card_id) => decide_card(state, user_id, card_id, approved, "channel").await?,
        None => decide(state, user_id, &asked.id, approved, "channel").await?,
    };
    if !decided.is_settled() {
        return Ok(None);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let what = decided
        .settled
        .iter()
        .map(|approval| approval.summary.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let key = if approved {
        "approval.channel_allowed"
    } else {
        "approval.channel_denied"
    };
    let reply = format!("{}\n{what}", crate::i18n::t(&language, key));
    Ok(Some(ChannelAnswer {
        reply,
        #[cfg(test)]
        decided,
    }))
}

// ── The card of a run nobody watches ─────────────────────────────────────────

/// Put what a run asked for on one card: every call it stored that is not
/// on a card yet. A run nobody watches does not wait; this card is how the
/// user is asked. `None` when the run asked for nothing.
pub async fn card_for_run(
    state: &AppState,
    user_id: &str,
    run_id: &str,
    signal_ids: &[String],
) -> Result<Option<Card>> {
    let db = &state.db;
    let waiting = approvals::of_run_without_card(db, user_id, run_id).await?;
    if waiting.is_empty() {
        return Ok(None);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let t = |key: &str| crate::i18n::t(&language, key).to_string();
    let body_md = match waiting.as_slice() {
        [only] => only.summary.clone(),
        several => several
            .iter()
            .map(|approval| format!("- {}", approval.summary))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let proposal = Proposal {
        kind: "approval".to_string(),
        title: t(if waiting.len() == 1 {
            "approval.card_title"
        } else {
            "approval.card_title_several"
        }),
        body_md,
        why: t("approval.card_why"),
        topic_key: format!("approval:{run_id}"),
        importance: 80,
        urgency: "today".to_string(),
        actions: vec![
            ProposedAction {
                kind: ACTION_APPROVE.to_string(),
                label: t("approval.card_allow"),
            },
            ProposedAction {
                kind: ACTION_DENY.to_string(),
                label: t("approval.card_deny"),
            },
        ],
    };
    // A question is always put to the user; it does not count against how
    // often the Selu may speak up.
    let card = cards::insert(
        db,
        user_id,
        &proposal,
        Decision::Ask.as_str(),
        None,
        Some(run_id),
        signal_ids,
    )
    .await?;
    let ids: Vec<String> = waiting.iter().map(|approval| approval.id.clone()).collect();
    approvals::attach_card(db, &ids, &card.id).await?;
    outbox::announce(state, user_id, &card, Decision::Ask).await;
    Ok(Some(card))
}

// ── Running out ──────────────────────────────────────────────────────────────

/// Close the questions nobody answered in time, and the cards that asked
/// them.
pub async fn expire_due(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let expired = approvals::expire_due(&state.db, now).await?;
    for approval in &expired {
        state.approvals.forget(&approval.id);
        publish_decided(state, approval).await;
        if let Some(card_id) = approval.card_id.as_deref() {
            if let Err(error) = close_card_if_answered(state, &approval.user_id, card_id).await {
                tracing::warn!(card_id, "Could not close a card that ran out: {error:#}");
            }
        }
    }
    Ok(expired.len())
}

#[cfg(test)]
mod tests;
