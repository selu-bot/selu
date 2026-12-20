//! Putting a card away when what it needed from the person is dealt with.
//!
//! Two ways lead here, and both end in the state a person's own "done"
//! uses, so every list, the chat and the number on the app's icon follow.
//!
//! - **After a reply to a card.** The Selu is the one who knows what
//!   happened in the turn, so it says so with a tool — for exactly the card
//!   the exchange is about, by id. What it says is checked against what
//!   core itself saw: a question that still waits, a call that failed, a
//!   turn in which nothing was carried out all leave the card where it is.
//! - **Without a reply.** The person may deal with it elsewhere. Where the
//!   skill a card came from can say so (`detail.dealt_with` in its
//!   declaration), core asks its read-only detail tool now and then — no
//!   model is involved — and puts the card away when every item the card
//!   came from says it is dealt with.
//!
//! Wrongly put away is worse than left open: every doubt leaves the card.
//! Nothing here knows a skill.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::agents::noticed::RunTrail;
use crate::llm::provider::ToolSpec;
use crate::llm::tool_loop::ToolDispatchResult;
use crate::permissions::approvals;
use crate::proactive::cards::{self, OPEN_STATES};
use crate::providers::paths::Path;
use crate::services::timestamps::{parse_utc, to_rfc3339_utc};
use crate::state::AppState;

pub const PUT_CARD_AWAY: &str = "put_card_away";

/// Why the Selu put a card away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Because {
    /// What the card asked for was done in a reply to it.
    CarriedOut,
    /// The person said it needs nothing (any more).
    NotNeeded,
    /// Where the card came from says the person has dealt with it.
    DealtWithElsewhere,
}

impl Because {
    pub fn code(self) -> &'static str {
        match self {
            Self::CarriedOut => "carried_out",
            Self::NotNeeded => "not_needed",
            Self::DealtWithElsewhere => "dealt_with_elsewhere",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "carried_out" => Some(Self::CarriedOut),
            "not_needed" => Some(Self::NotNeeded),
            "dealt_with_elsewhere" => Some(Self::DealtWithElsewhere),
            _ => None,
        }
    }

    /// What the Selu itself may say. That the person dealt with it somewhere
    /// else is for the place it came from to say, not for a model.
    fn said_by_the_selu(code: &str) -> Option<Self> {
        Self::parse(code).filter(|because| *because != Self::DealtWithElsewhere)
    }
}

// ── After a reply to a card ──────────────────────────────────────────────────

/// A card stays within reach of the exchange it was answered in for this
/// many of the person's messages (the answer itself and what follows it,
/// like the "yes" to a draft) …
const REACH_MESSAGES: i64 = 3;
/// … and for this long.
const REACH_MINUTES: i64 = 60;

/// The card the exchange in this conversation is about: the one the
/// person's latest message answers, or the one a message of theirs shortly
/// before answered, when nothing else was answered since. `None`: the
/// exchange is about no card, and none can be put away from it.
pub async fn card_in_reach(
    db: &SqlitePool,
    user_id: &str,
    thread_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let rows = sqlx::query!(
        "SELECT about_card_id, created_at FROM messages
         WHERE thread_id = ? AND role = 'user'
         ORDER BY created_at DESC, rowid DESC LIMIT ?",
        thread_id,
        REACH_MESSAGES
    )
    .fetch_all(db)
    .await?;
    let Some(latest) = rows.into_iter().find(|row| row.about_card_id.is_some()) else {
        return Ok(None);
    };
    let recent = parse_utc(&latest.created_at)
        .is_ok_and(|sent| now - sent <= Duration::minutes(REACH_MINUTES));
    let card_id = latest.about_card_id.unwrap_or_default();
    // Only the person's own card, and only in the chat their cards live in.
    let (_, main) = crate::notifications::outbox::main_thread(db, user_id).await?;
    if !recent || main != thread_id || cards::get(db, user_id, &card_id).await?.is_none() {
        return Ok(None);
    }
    Ok(Some(card_id))
}

pub fn tool_spec() -> ToolSpec {
    ToolSpec {
        name: PUT_CARD_AWAY.to_string(),
        description: "Put away the card this exchange is about, because what it needed from the \
            user has been dealt with. It then no longer waits for them, exactly as when they tap \
            done themselves. `card_id` is the id in the line in front of their message (\"About \
            your card …\"); no other card can be put away, and never one you only know by its \
            title.\n\
            Call it last in the turn, after everything else, and only when you are sure — judge \
            by what the card asked for and by what actually happened, not by how the message is \
            worded:\n\
            - `carried_out`: everything the card needed has been done in this exchange, and the \
            tools you called said so themselves: the answer was sent, the entry was made, the \
            reminder the card was about was set.\n\
            - `not_needed`: the user said it needs nothing more: it has sorted itself out, they \
            took care of it themselves, or they want it ignored.\n\
            Leave the card where it is, and do not call this, when the user only asked something \
            about it; when you wrote a draft or made a suggestion that still waits for their \
            yes; when a question to them is still open; when what you tried failed, is only \
            queued, or they said no; when they want to deal with it later (a reminder to come \
            back to it is not having dealt with it); or when only part of what the card needs \
            is done. A card about several things is dealt with only when all of them are. When \
            in doubt, leave it: a card wrongly put away is worse than one left open."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "card_id": { "type": "string", "description": "The card's id, exactly as the line in front of the user's message gives it." },
                "because": { "type": "string", "enum": ["carried_out", "not_needed"] },
                "reason": { "type": "string", "description": "Why, in the user's language, as the words that complete \"I put this card away because …\": addressed to the user, without \"because\" and without a full stop. For example \"you answered her\" — in German with the verb at the end, \"du ihr geantwortet hast\"." }
            },
            "required": ["card_id", "because", "reason"]
        }),
    }
}

/// What the Selu is told when the card stays.
fn stays(why: &str) -> Result<ToolDispatchResult> {
    Ok(ToolDispatchResult::Done(
        json!({ "put_away": false, "card_stays": why }).to_string(),
    ))
}

/// The Selu says the card of this exchange is dealt with. `asked`: the
/// questions this turn has put to the person.
pub async fn dispatch(
    state: &AppState,
    user_id: &str,
    thread_id: &str,
    trail: &RunTrail,
    asked: &[String],
    args: &Value,
) -> Result<ToolDispatchResult> {
    let db = &state.db;
    let now = state.proactive.now();
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim);
    let Some(because) = text("because").and_then(Because::said_by_the_selu) else {
        return stays("`because` must be `carried_out` or `not_needed`. Nothing was put away.");
    };
    let card_id = text("card_id").unwrap_or_default();
    // Exactly the card the exchange is about — whatever id the call names.
    let in_reach = card_in_reach(db, user_id, thread_id, now).await?;
    if card_id.is_empty() || in_reach.as_deref() != Some(card_id) {
        return stays(
            "That is not the card this exchange is about. Only the card named by its id in the \
             line in front of the user's message can be put away. Nothing was put away.",
        );
    }
    let Some(card) = cards::get(db, user_id, card_id).await? else {
        return stays("That card is no longer kept. Nothing was put away.");
    };
    if !OPEN_STATES.contains(&card.status.as_str()) {
        return stays(
            "The card is no longer in front of the user, so there is nothing to put away. Do \
             not mention it.",
        );
    }
    if cards::kept_after(db, user_id, card_id, because).await? {
        return stays(
            "You put this card away for this reason before and the user brought it back. Leave \
             it where it is; they put it away themselves when they want to. Do not mention it.",
        );
    }
    // A question that still waits — on the card, in this conversation, or
    // asked in this very turn — is not answered by a model saying so.
    if question_open(db, user_id, card_id, thread_id, asked, now).await? {
        return stays(
            "A question to the user about this still waits for their answer, so nothing is \
             done yet. The card stays until they have answered and it was carried out.",
        );
    }
    if because == Because::CarriedOut {
        if refused_in_turn(db, user_id, asked).await? {
            return stays(
                "The user said no to something in this turn, or has not answered. The card \
                 stays.",
            );
        }
        let (worked, failed) = trail.changes();
        if failed {
            return stays(
                "Something you tried in this turn did not work or is only queued. The card \
                 stays until it has really been done.",
            );
        }
        if worked == 0 {
            return stays(
                "Nothing was carried out in this turn: no tool that changes something has run \
                 and confirmed it. A draft, a suggestion or an answer in words leaves the card \
                 where it is. If the user says it needs nothing more, that is `not_needed`.",
            );
        }
    }
    let put_away = crate::services::cards::put_away(
        state,
        user_id,
        card_id,
        because,
        text("reason"),
        trail.run_id(),
    )
    .await?;
    if put_away.is_none() {
        return stays("The card was dealt with in the meantime. Do not mention it.");
    }
    Ok(ToolDispatchResult::Done(
        json!({
            "put_away": true,
            "say": "The card is put away and no longer waits for the user. Say so in one short \
                    clause inside the answer you are giving anyway — never as a message of its \
                    own, and do not explain how it works.",
        })
        .to_string(),
    ))
}

/// Something still waits for the person's yes or no: on the card itself, in
/// this conversation, or among what this turn asked.
async fn question_open(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    thread_id: &str,
    asked: &[String],
    now: DateTime<Utc>,
) -> Result<bool> {
    let now = to_rfc3339_utc(now);
    let asked = serde_json::to_string(asked)?;
    let open = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM approvals
           WHERE user_id = ? AND status = 'pending' AND expires_at > ?
             AND (card_id = ? OR thread_id = ? OR id IN (SELECT value FROM json_each(?)))"#,
        user_id,
        now,
        card_id,
        thread_id,
        asked
    )
    .fetch_one(db)
    .await?;
    Ok(open > 0)
}

/// One of the questions this turn asked did not end in a yes.
async fn refused_in_turn(db: &SqlitePool, user_id: &str, asked: &[String]) -> Result<bool> {
    for id in asked {
        match approvals::get(db, user_id, id).await? {
            Some(approval) if approval.status == approvals::APPROVED => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

// ── Without a reply: asking where the card came from ─────────────────────────

/// The first ask comes this long after the card was made …
const FIRST_CHECK_MINUTES: i64 = 2;
/// … and each further one after one of these waits, the last one for good.
const CHECK_AFTER_MINUTES: &[i64] = &[5, 10, 20, 40, 60];
/// A card is asked about at most this often. With the waits above that is a
/// little under three days; a card that asks for something leaves by
/// itself after two.
const MAX_CHECKS: i64 = 72;
/// How many cards one pass asks about.
const CHECKS_PER_PASS: i64 = 20;

/// The kinds of card that state something the person may deal with
/// elsewhere. A question of the Selu's, a briefing and a report of what it
/// did are not that.
const CHECKED_KINDS: &[&str] = &["heads_up", "suggestion"];

/// How to ask about one item a card came from.
struct Ask {
    provider_id: String,
    tool: String,
    args: Value,
    dealt_with: Path,
}

/// How to ask about every item the card came from. `None` when one of them
/// cannot say whether it is dealt with: then the card is never put away
/// this way, because part of it could still be open.
async fn asks(db: &SqlitePool, user_id: &str, signal_ids: &str) -> Result<Option<Vec<Ask>>> {
    let rows = sqlx::query!(
        "SELECT provider_id, kind, payload_json FROM signals
         WHERE user_id = ? AND id IN (SELECT value FROM json_each(?))",
        user_id,
        signal_ids
    )
    .fetch_all(db)
    .await?;
    let expected = serde_json::from_str::<Vec<String>>(signal_ids)
        .map(|ids| ids.len())
        .unwrap_or(0);
    if rows.is_empty() || rows.len() != expected {
        return Ok(None);
    }
    let mut asks = Vec::new();
    for row in rows {
        let Some(declared) = row
            .kind
            .strip_prefix(row.provider_id.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
        else {
            return Ok(None);
        };
        let Some(declaration) =
            crate::providers::registry::get_declaration(db, &row.provider_id).await?
        else {
            return Ok(None);
        };
        let Some((detail, path)) = declaration
            .signals
            .iter()
            .find(|entry| entry.kind == declared)
            .and_then(|entry| entry.detail.as_ref())
            .and_then(|detail| {
                let path = Path::parse(detail.dealt_with.as_deref()?).ok()?;
                Some((detail, path))
            })
        else {
            return Ok(None);
        };
        let payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
        let scope = payload.get("item").cloned().unwrap_or(Value::Null);
        let args = match crate::providers::declared::render_args(&detail.args, &scope) {
            Value::Null => json!({}),
            args => args,
        };
        asks.push(Ask {
            provider_id: row.provider_id,
            tool: detail.tool.clone(),
            args,
            dealt_with: path,
        });
    }
    Ok(Some(asks))
}

/// A new card: when everything it came from can say whether the person has
/// dealt with it, core starts asking.
pub async fn plan_first_check(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    kind: &str,
    signal_ids: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    if !CHECKED_KINDS.contains(&kind) || asks(db, user_id, signal_ids).await?.is_none() {
        return Ok(());
    }
    let first = to_rfc3339_utc(now + Duration::minutes(FIRST_CHECK_MINUTES));
    sqlx::query!(
        "UPDATE cards SET dealt_check_at = ? WHERE id = ? AND user_id = ?",
        first,
        card_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// When a card is asked about next, after `checks` asks. `None`: never.
fn next_check(checks: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if checks >= MAX_CHECKS {
        return None;
    }
    let index = usize::try_from(checks.max(1) - 1)
        .unwrap_or(0)
        .min(CHECK_AFTER_MINUTES.len() - 1);
    Some(now + Duration::minutes(CHECK_AFTER_MINUTES[index]))
}

/// Ask about the open cards that are due: one read-only call of a skill's
/// own detail tool per item, never a model. A card whose every item says
/// the person has dealt with it is put away, without a word in the chat.
/// Returns how many were put away.
pub async fn check_due(state: &AppState, now: DateTime<Utc>) -> Result<usize> {
    let db = &state.db;
    let at = to_rfc3339_utc(now);
    let due = sqlx::query!(
        r#"SELECT id as "id!", user_id, status, signal_ids, dealt_checks FROM cards
           WHERE dealt_check_at IS NOT NULL AND dealt_check_at <= ?
           ORDER BY dealt_check_at LIMIT ?"#,
        at,
        CHECKS_PER_PASS
    )
    .fetch_all(db)
    .await?;
    let mut put_away = 0;
    for card in due {
        // Planned before anything is asked: a call that hangs or fails is
        // one ask like any other, and the next comes later, not at once.
        let checks = card.dealt_checks + 1;
        let open = OPEN_STATES.contains(&card.status.as_str());
        let next = open
            .then(|| next_check(checks, now))
            .flatten()
            .map(to_rfc3339_utc);
        sqlx::query!(
            "UPDATE cards SET dealt_check_at = ?, dealt_checks = ? WHERE id = ?",
            next,
            checks,
            card.id
        )
        .execute(db)
        .await?;
        if !open
            || cards::kept_after(db, &card.user_id, &card.id, Because::DealtWithElsewhere).await?
        {
            continue;
        }
        let dealt_with = match all_dealt_with(state, &card.user_id, &card.signal_ids).await {
            Ok(dealt_with) => dealt_with,
            Err(error) => {
                tracing::warn!(card_id = %card.id, "Could not ask whether a card is dealt with: {error:#}");
                false
            }
        };
        if !dealt_with {
            continue;
        }
        if crate::services::cards::put_away(
            state,
            &card.user_id,
            &card.id,
            Because::DealtWithElsewhere,
            None,
            None,
        )
        .await?
        .is_some()
        {
            put_away += 1;
        }
    }
    Ok(put_away)
}

/// Every item the card came from says the person has dealt with it. One
/// that cannot be asked, does not answer, or says anything but a plain
/// `true` leaves the card open.
async fn all_dealt_with(state: &AppState, user_id: &str, signal_ids: &str) -> Result<bool> {
    let Some(asks) = asks(&state.db, user_id, signal_ids).await? else {
        return Ok(false);
    };
    for ask in asks {
        let Some(said) = crate::providers::watch::read_for_core(
            state,
            user_id,
            &ask.provider_id,
            &ask.tool,
            ask.args,
        )
        .await
        else {
            return Ok(false);
        };
        let said: Value = serde_json::from_str(&said).unwrap_or(Value::Null);
        if ask.dealt_with.first(&said) != Some(&Value::Bool(true)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One pass at a time: the tick starts it and does not wait for it.
static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Start a pass in the background unless one is still under way.
pub fn check_in_background(state: &AppState, now: DateTime<Utc>) {
    use std::sync::atomic::Ordering;
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = check_due(&state, now).await {
            tracing::error!("Asking whether open cards are dealt with failed: {error:#}");
        }
        CHECKING.store(false, Ordering::SeqCst);
    });
}

// ── What the record says ─────────────────────────────────────────────────────

/// The sentence in "What I did": the card and why it was put away.
/// `reason` completes "because …" in the person's language; without one
/// the reason is said in core's own words.
pub fn sentence(language: &str, title: &str, because: Because, reason: Option<&str>) -> String {
    let de = language.starts_with("de");
    let title = clip(title, 80);
    let reason = reason
        .map(|reason| clean_reason(reason, de))
        .filter(|reason| !reason.is_empty())
        .unwrap_or_else(|| {
            match (because, de) {
                (Because::CarriedOut, false) => "what it asked for is done",
                (Because::CarriedOut, true) => "erledigt ist, worum es ging",
                (Because::NotNeeded, false) => "you said it needs nothing more",
                (Because::NotNeeded, true) => "du gesagt hast, dass es sich erledigt hat",
                (Because::DealtWithElsewhere, false) => "you have dealt with it yourself",
                (Because::DealtWithElsewhere, true) => "du dich selbst darum gekümmert hast",
            }
            .to_string()
        });
    if de {
        format!("\u{201e}{title}\u{201c} weggelegt, weil {reason}.")
    } else {
        format!("Put away \u{201c}{title}\u{201d} because {reason}.")
    }
}

/// What is left of the entry once its text is no longer kept.
pub fn plain(language: &str) -> &'static str {
    if language.starts_with("de") {
        "Eine Karte weggelegt"
    } else {
        "Put a card away"
    }
}

fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut clipped: String = text.chars().take(max - 1).collect();
    clipped.push('…');
    clipped
}

/// The reason as it fits behind "because": one line, without the word
/// itself in front and without a full stop at the end.
fn clean_reason(reason: &str, de: bool) -> String {
    let mut reason = clip(reason, 140);
    let word = if de { "weil " } else { "because " };
    if reason.to_lowercase().starts_with(word) {
        reason = reason[word.len()..].to_string();
    }
    reason
        .trim_end_matches(['.', '!', ' '])
        .trim_start()
        .to_string()
}

#[cfg(test)]
mod tests;
