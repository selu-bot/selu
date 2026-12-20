//! What a user can do with a card, for every client.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::agents::engine::ChannelKind;
use crate::notifications::outbox;
use crate::proactive::attention::{self, Outcome};
use crate::proactive::cards::{self, Card, OPEN_STATES, UserState};
use crate::proactive::delivery::Decision;
use crate::proactive::settling::{self, Because};
use crate::services::conversations::ConversationRun;
use crate::services::runs::{self, RunInput, RunMode, RunRequest, RunTrigger, RunWatch};
use crate::state::AppState;

/// A card can be put away for at most this long.
pub const MAX_SNOOZE_DAYS: i64 = 30;

/// Why something could not be done with a card.
#[derive(Debug)]
pub enum CardError {
    NotFound,
    UnknownAction,
    /// The card is no longer in front of the user.
    NotOpen,
    /// The Selu is in the middle of answering in its chat.
    Busy,
    /// The moment to come back at is missing, past or too far away.
    BadSnooze,
    /// A changed text that cannot be used: empty, too long, or for a
    /// question that has none (any more).
    BadDraft(crate::permissions::approvals::DraftRefused),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for CardError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<sqlx::Error> for CardError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

/// Seen, opened or dismissed. What the user does with a card is counted, so
/// the Selu learns what is worth their time.
pub async fn set_state(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    new_state: UserState,
) -> Result<Card, CardError> {
    let Some((card, changed)) = cards::set_state(&state.db, user_id, card_id, new_state).await?
    else {
        return Err(CardError::NotFound);
    };
    if changed {
        match new_state {
            UserState::Opened => {
                attention::note(&state.db, user_id, card_id, Outcome::Opened).await
            }
            UserState::Dismissed => {
                attention::note(&state.db, user_id, card_id, Outcome::Dismissed).await
            }
            UserState::Seen => {}
        }
        // Every other open client drops or updates the card too.
        outbox::publish_card(state, user_id, "card.updated", &card).await;
    }
    Ok(card)
}

/// What the Selu learns from a card it put away itself, the way it learns
/// from what a person does with one. Carried out in a reply counts like a
/// button that was used: the card led to something. "It needs nothing"
/// counts like the person's own done. That they dealt with it somewhere
/// else counts as nothing either way — the card may or may not have been
/// what made them.
fn learned_from(because: Because) -> Option<Outcome> {
    match because {
        Because::CarriedOut => Some(Outcome::Acted),
        Because::NotNeeded => Some(Outcome::Dismissed),
        Because::DealtWithElsewhere => None,
    }
}

/// The Selu puts a card away because what it needed from the person is
/// dealt with: the state a person's "done" uses, so every open client drops
/// the card and the number on the app's icon goes down. It is written down
/// under "What I did" in a sentence with the reason, and can be taken back
/// there. `reason` completes "because …" in the person's language. `None`
/// when the card was not in front of them (any more), or they brought it
/// back after the same reason before.
pub async fn put_away(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    because: Because,
    reason: Option<&str>,
    run_id: Option<&str>,
) -> Result<Option<Card>> {
    let db = &state.db;
    let Some(card) = cards::put_away(db, user_id, card_id, because).await? else {
        return Ok(None);
    };
    if let Some(outcome) = learned_from(because) {
        attention::note(db, user_id, card_id, outcome).await;
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let summary = settling::sentence(&language, &card.title, because, reason);
    let undo = serde_json::json!({ "card": { "id": card_id } });
    crate::activity::record_or_log(
        state,
        user_id,
        &crate::activity::NewEntry {
            kind: crate::activity::DID,
            summary: &summary,
            run_id,
            card_id: Some(card_id),
            undo: Some(&undo),
            plain: Some(settling::plain(&language)),
            ..Default::default()
        },
    )
    .await;
    outbox::publish_card(state, user_id, "card.updated", &card).await;
    Ok(Some(card))
}

/// The person takes back that the Selu put a card away: it is in front of
/// them again as it was, on every open client and in the number on the
/// app's icon, and what was learned from putting it away is unlearned.
/// `None` when the card is not one the Selu put away (any more).
pub async fn bring_back(state: &AppState, user_id: &str, card_id: &str) -> Result<Option<Card>> {
    let Some((card, because)) = cards::bring_back(&state.db, user_id, card_id).await? else {
        return Ok(None);
    };
    if let Some(outcome) = because.and_then(learned_from) {
        attention::take_back(&state.db, user_id, card_id, outcome).await;
    }
    outbox::publish_card(state, user_id, "card.updated", &card).await;
    Ok(Some(card))
}

/// The card a message written in `conversation_id` may be about: one of the
/// person's own, and only in the conversation their cards live in (the chat
/// with their Selu). `None` for anything else — a card of somebody else is
/// answered like one that does not exist.
pub async fn answerable(
    state: &AppState,
    user_id: &str,
    conversation_id: &str,
    card_id: &str,
) -> Result<Option<Card>> {
    let Some(card) = cards::get(&state.db, user_id, card_id).await? else {
        return Ok(None);
    };
    let (_, thread_id) = outbox::main_thread(&state.db, user_id).await?;
    Ok((thread_id == conversation_id).then_some(card))
}

/// Put a card away until `until`; it comes back by itself.
pub async fn snooze(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Card, CardError> {
    let until = until
        .filter(|until| *until > now && *until <= now + Duration::days(MAX_SNOOZE_DAYS))
        .ok_or(CardError::BadSnooze)?;
    let Some((card, changed)) = cards::snooze(&state.db, user_id, card_id, until).await? else {
        return Err(CardError::NotFound);
    };
    if !changed {
        return Err(CardError::NotOpen);
    }
    outbox::publish_card(state, user_id, "card.updated", &card).await;
    Ok(card)
}

/// Bring back the cards whose snooze is over and tell their users: they
/// asked to hear of it again at this time.
pub async fn wake_snoozed(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let woken = cards::wake_snoozed(&state.db, now).await?;
    for (user_id, card) in &woken {
        outbox::announce_again(state, user_id, card, Decision::Notify).await;
    }
    Ok(woken.len())
}

/// A card a rule asked for waits this long for a summary at most.
const HELD_AT_MOST_HOURS: i64 = 24;

/// What a rule of the user asked to be told about and quiet hours kept
/// back is told once they are over, unless the morning summary carries
/// it. The summary carries it when one goes out; none goes out when the
/// user wants none, or when the look at the start of the day ended
/// without one. Then this tells them, once.
pub async fn announce_held_under_rules(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    use crate::proactive::delivery::{self, Policy};
    use crate::services::timestamps::{parse_utc, to_rfc3339_utc};
    let db = &state.db;
    let mut told = 0;
    for held in cards::held_under_rules(db).await? {
        let user_id = held.user_id.as_str();
        let persona = crate::persona::load_or_default(db, user_id).await;
        let policy = Policy::for_persona(&persona);
        let tz = crate::proactive::user_time_zone(db, user_id).await;
        let moment = delivery::load_state(db, user_id, "", tz, now, &policy).await?;
        if policy.in_quiet_hours(moment.local_minute) {
            continue;
        }
        let kept_at = parse_utc(&held.created_at).unwrap_or(now);
        let waited_long = now - kept_at >= Duration::hours(HELD_AT_MOST_HOURS);
        if persona.briefing_mode != "never" && !waited_long {
            // The start of the day since it was kept has been looked at
            // and is over: had a summary gone out, the card would be in it.
            let since = to_rfc3339_utc(kept_at);
            let summary_is_over = sqlx::query_scalar!(
                r#"SELECT COUNT(*) as "n!: i64" FROM signals
                   WHERE user_id = ? AND kind = 'time.day_start' AND occurred_at >= ?
                     AND status NOT IN ('new', 'escalated')"#,
                user_id,
                since
            )
            .fetch_one(db)
            .await?
                > 0;
            if !summary_is_over {
                continue;
            }
        }
        let Some(card) = cards::release_held(
            db,
            user_id,
            &held.card_id,
            delivery::STATED_TOLD_AFTER_QUIET,
        )
        .await?
        else {
            continue;
        };
        // Someone who asked not to be disturbed right now is shown it
        // without a sound, as with any card.
        let quietly = moment.focus_on;
        crate::activity::card_decided(
            state,
            user_id,
            &card,
            None,
            Some(delivery::STATED_TOLD_AFTER_QUIET),
            quietly,
        )
        .await;
        if quietly {
            outbox::announce_again_quietly(state, user_id, &card).await;
        } else {
            outbox::announce_again(state, user_id, &card, Decision::Notify).await;
        }
        told += 1;
    }
    Ok(told)
}

/// Close the cards whose time has passed. One nobody looked at counts
/// against its topic, so the Selu learns what is not worth telling; every
/// open client drops the card, and it is no longer found when something new
/// is compared with what is already known.
pub async fn expire_due(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let expired = cards::expire_due(&state.db, now).await?;
    for cards::Expired {
        user_id,
        card,
        unseen,
    } in &expired
    {
        if *unseen {
            attention::note(&state.db, user_id, &card.id, Outcome::Ignored).await;
        }
        if let Err(error) = sqlx::query!(
            "DELETE FROM recall_index WHERE item_type = 'card' AND item_id = ? AND user_id = ?",
            card.id,
            user_id
        )
        .execute(&state.db)
        .await
        {
            tracing::warn!(card_id = %card.id, "Could not forget an expired card: {error:#}");
        }
        outbox::publish_card(state, user_id, "card.updated", card).await;
    }
    Ok(expired.len())
}

/// "Useful", "Not useful", "Less like this", "More like this".
pub async fn give_feedback(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    feedback: &str,
) -> Result<Card, CardError> {
    let Some((card, before)) = cards::set_feedback(&state.db, user_id, card_id, feedback).await?
    else {
        return Err(CardError::NotFound);
    };
    attention::feedback_given(
        &state.db,
        user_id,
        card_id,
        &card.title,
        feedback,
        before.as_deref(),
    )
    .await?;
    if before.as_deref() != Some(feedback) {
        outbox::publish_card(state, user_id, "card.updated", &card).await;
    }
    Ok(card)
}

/// What using a card's action led to.
#[derive(Debug, Serialize)]
pub struct ActionDone {
    pub card: Card,
    /// The Selu chat, where the action continues.
    pub conversation_id: String,
    /// The run that does it, for actions the Selu carries out.
    pub run: Option<ConversationRun>,
}

/// Use one of a card's actions.
///
/// `tool`: the Selu does what the button says. It is asked in its chat, in
/// the user's name and with exactly the words on the button, so the user's
/// permissions apply as for anything they type — a tool that has to ask
/// first still asks. `reply`: nothing is done here; the client takes the
/// user to the chat and the card counts as opened. `approve` / `deny`: the
/// answer to what the card asks (see `services::approvals`).
#[cfg(test)]
pub async fn perform_action(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    action_id: &str,
) -> Result<ActionDone, CardError> {
    perform_action_with(state, user_id, card_id, action_id, "app", &[]).await
}

/// As `perform_action`, saying where the button was pressed: `app`,
/// `notification` for one on a notification, or `web` for the browser. An
/// answer to a question is written down with it.
///
/// A yes may come with changed texts: `drafts` is the person's own wording
/// for questions on this card, by approval id. Each replaces the draft of
/// its question before the yes is recorded, and is what the tool gets.
pub async fn perform_action_with(
    state: &AppState,
    user_id: &str,
    card_id: &str,
    action_id: &str,
    via: &str,
    drafts: &[(String, String)],
) -> Result<ActionDone, CardError> {
    let db = &state.db;
    let card = cards::get(db, user_id, card_id)
        .await?
        .ok_or(CardError::NotFound)?;
    let action = card
        .actions
        .as_array()
        .and_then(|actions| {
            actions
                .iter()
                .find(|action| action.get("id").and_then(|id| id.as_str()) == Some(action_id))
        })
        .cloned()
        .ok_or(CardError::UnknownAction)?;
    if !OPEN_STATES.contains(&card.status.as_str()) {
        return Err(CardError::NotOpen);
    }
    let (pipe_id, thread_id) = outbox::main_thread(db, user_id).await?;
    let kind = action
        .get("kind")
        .and_then(|kind| kind.as_str())
        .unwrap_or("");
    // `connect`: the client opens the skill's connect step itself; here the
    // card is only marked as opened, like a reply.
    if kind == "reply" || kind == crate::providers::connection::ACTION_CONNECT {
        let card = set_state(state, user_id, card_id, UserState::Opened).await?;
        return Ok(ActionDone {
            card,
            conversation_id: thread_id,
            run: None,
        });
    }
    // The card asks a question: the button is the answer to everything
    // that waits on it. A yes carries out the calls exactly as stored.
    if kind == crate::services::approvals::ACTION_APPROVE
        || kind == crate::services::approvals::ACTION_DENY
    {
        let approved = kind == crate::services::approvals::ACTION_APPROVE;
        if approved && !drafts.is_empty() {
            use crate::permissions::approvals::DraftRefused;
            let on_card = crate::permissions::approvals::on_card(db, user_id, card_id).await?;
            // Everything is checked before anything is changed: only
            // questions on this very card.
            if drafts
                .iter()
                .any(|(id, _)| !on_card.iter().any(|approval| &approval.id == id))
            {
                return Err(CardError::BadDraft(DraftRefused::NotEditable));
            }
            // And every text: one that cannot be used keeps all of them
            // as they were.
            for (approval_id, text) in drafts {
                crate::permissions::approvals::check_draft(db, user_id, approval_id, text)
                    .await?
                    .map_err(CardError::BadDraft)?;
            }
            for (approval_id, text) in drafts {
                crate::services::approvals::edit_draft(state, user_id, approval_id, text)
                    .await?
                    .map_err(CardError::BadDraft)?;
            }
        }
        let decided =
            crate::services::approvals::decide_card(state, user_id, card_id, approved, via).await?;
        if !decided.is_settled() {
            return Err(CardError::NotOpen);
        }
        let card = cards::get(db, user_id, card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        return Ok(ActionDone {
            card,
            conversation_id: thread_id,
            run: None,
        });
    }
    // A question core itself asked — about a habit it noticed, or whether to
    // just do something from now on: the button is the answer.
    if kind == crate::proactive::learning::ACTION_ANSWER {
        let answer = action
            .get("value")
            .and_then(|value| value.as_str())
            .ok_or(CardError::UnknownAction)?;
        let topic = cards::topic_key(db, card_id).await?.unwrap_or_default();
        if !cards::mark_acted(db, user_id, card_id).await? {
            return Err(CardError::NotOpen);
        }
        let known = crate::proactive::learning::rule_answered(state, user_id, &topic, answer)
            .await?
            || crate::proactive::learning::trust_answered(state, user_id, &topic, answer).await?
            || crate::proactive::recipients::answered(state, user_id, &topic, answer).await?;
        if !known {
            return Err(CardError::UnknownAction);
        }
        let card = cards::get(db, user_id, card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        outbox::publish_card(state, user_id, "card.updated", &card).await;
        return Ok(ActionDone {
            card,
            conversation_id: thread_id,
            run: None,
        });
    }
    let label = action
        .get("label")
        .and_then(|label| label.as_str())
        .filter(|_| kind == "tool")
        .ok_or(CardError::UnknownAction)?;

    let active: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM conversation_runs
           WHERE thread_id = ? AND status IN ('queued','running','waiting_for_approval','cancelling')"#,
        thread_id
    )
    .fetch_one(db)
    .await?;
    if active > 0 {
        return Err(CardError::Busy);
    }
    // Claimed first: two taps, or two devices, start one run.
    if !cards::mark_acted(db, user_id, card_id).await? {
        return Err(CardError::NotOpen);
    }
    attention::note(db, user_id, card_id, Outcome::Acted).await;
    let card = cards::get(db, user_id, card_id)
        .await?
        .ok_or(CardError::NotFound)?;
    outbox::publish_card(state, user_id, "card.updated", &card).await;

    // The words on the button. Which card they belong to is stored beside
    // them (`about_card_id`), not written into them.
    let text = label.to_string();
    let request = RunRequest {
        user_id: user_id.to_string(),
        thread_id: thread_id.clone(),
        pipe_id,
        trigger: RunTrigger::CardAction,
        trigger_ref: Some(card_id.to_string()),
        mode: RunMode::Chat,
        input: RunInput {
            text,
            attachments: Vec::new(),
            location_context: None,
            client_message_id: Some(Uuid::new_v4().to_string()),
            skip_user_persist: false,
            extras: crate::agents::engine::TurnExtras {
                about_card: Some(crate::agents::engine::AboutCard::of(&card)),
                ..Default::default()
            },
        },
        channel_kind: ChannelKind::Interactive,
        watch: RunWatch::Live,
    };
    let run = runs::open_run(state, &request).await?;
    let record = run.record();
    let state = state.clone();
    tokio::spawn(async move {
        // The run records how it ended; clients follow it on the stream.
        let _ = run.drive(&state, request.input).await;
    });
    Ok(ActionDone {
        card,
        conversation_id: thread_id,
        run: Some(record),
    })
}

#[cfg(test)]
mod tests;
