//! The tools `live_activity_start` and `live_activity_update`: something on
//! the user's Lock Screen for a while — when to leave, or something under
//! way they care about.
//!
//! Showing the user something on their own phone tells them; it changes
//! nothing in the world. So both a chat and a look the Selu takes on its own
//! may use them, and no approval is asked. On its own, though, the Selu may
//! not start one while the user asked not to be disturbed.

use anyhow::Result;
use chrono::Utc;
use serde_json::{Value, json};

use crate::llm::provider::ToolSpec;
use crate::llm::tool_loop::ToolDispatchResult;
use crate::notifications::lock_screen::{self, Change, KINDS, New, Refused};
use crate::providers::concepts::parse_time;
use crate::state::AppState;

pub const LIVE_ACTIVITY_START: &str = "live_activity_start";
pub const LIVE_ACTIVITY_UPDATE: &str = "live_activity_update";

pub fn tool_specs() -> Vec<ToolSpec> {
    let moment = "ISO 8601; without an offset it is the user's local time (2026-03-04T17:00).";
    vec![
        ToolSpec {
            name: LIVE_ACTIVITY_START.to_string(),
            description: "Put something on the user's phone Lock Screen that stays for a while \
                and counts down. `leave_by`: when they have to leave for something with a place \
                — `until` is the moment to leave. `watching`: something under way they care \
                about right now (a delivery arriving, a build, a match) — `until` is when it \
                is expected to be over, if known. Use it sparingly: only for today, and only \
                when a glance at the Lock Screen saves them from asking. It ends by itself \
                shortly after `until`."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": KINDS },
                    "title": { "type": "string", "description": "A few words in the user's language: 'Leave for the dentist'." },
                    "detail": { "type": "string", "description": "One short line under it: '12 min by car'." },
                    "until": { "type": "string", "description": format!("The moment it counts down to. {moment}") },
                    "card_id": { "type": "string", "description": "The card this belongs to, if you made one: tapping opens it." }
                },
                "required": ["kind", "title"]
            }),
        },
        ToolSpec {
            name: LIVE_ACTIVITY_UPDATE.to_string(),
            description: "Change what something you put on the Lock Screen says — a new time, \
                a new line — or end it with `end` when it is over or no longer true."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "activity_id": { "type": "string", "description": "As `live_activity_start` returned it." },
                    "title": { "type": "string" },
                    "detail": { "type": "string" },
                    "until": { "type": "string", "description": moment },
                    "end": { "type": "boolean", "description": "true: take it off the Lock Screen." }
                },
                "required": ["activity_id"]
            }),
        },
    ]
}

pub fn is_lock_screen_tool(name: &str) -> bool {
    name == LIVE_ACTIVITY_START || name == LIVE_ACTIVITY_UPDATE
}

fn why_not(refused: Refused) -> &'static str {
    match refused {
        Refused::Invalid => "give `kind` (leave_by or watching) and a short `title`",
        Refused::NeedsAMoment => {
            "`leave_by` needs `until`: the moment to leave, which must lie ahead"
        }
        Refused::NoPhone => {
            "none of the user's phones can show this right now; tell them in a card or in the chat instead"
        }
        Refused::TooMany => {
            "two things are on the Lock Screen already; end one with live_activity_update first, or tell them another way"
        }
        Refused::NotFound => "there is no such activity, or it is over already",
    }
}

fn done(value: Value) -> Result<ToolDispatchResult> {
    Ok(ToolDispatchResult::Done(value.to_string()))
}

pub async fn dispatch(
    state: &AppState,
    user_id: &str,
    proactive: bool,
    name: &str,
    args: &Value,
) -> Option<Result<ToolDispatchResult>> {
    if !is_lock_screen_tool(name) {
        return None;
    }
    Some(run(state, user_id, proactive, name, args).await)
}

/// Whether the user asked not to be disturbed right now: their quiet hours,
/// or "do not disturb" on a phone. Starting something on the Lock Screen
/// lights the screen, so a look the Selu takes on its own must not do it
/// then — the delivery policy decides that for cards, and this is the same
/// rule for the one thing that does not go through it.
async fn not_to_be_disturbed(state: &AppState, user_id: &str) -> Result<bool> {
    let persona = crate::persona::load_or_default(&state.db, user_id).await;
    let policy = crate::proactive::delivery::Policy::for_persona(&persona);
    let tz = crate::proactive::user_time_zone(&state.db, user_id).await;
    let moment =
        crate::proactive::delivery::load_state(&state.db, user_id, "", tz, Utc::now(), &policy)
            .await?;
    Ok(policy.in_quiet_hours(moment.local_minute) || moment.focus_on)
}

async fn run(
    state: &AppState,
    user_id: &str,
    proactive: bool,
    name: &str,
    args: &Value,
) -> Result<ToolDispatchResult> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim);
    let tz = crate::proactive::user_time_zone(&state.db, user_id).await;
    let until = match args.get("until").filter(|until| !until.is_null()) {
        Some(raw) => match parse_time(raw, tz) {
            Some(until) => Some(until),
            None => {
                return done(
                    json!({ "error": "`until` is not a moment I can read; give it as ISO 8601" }),
                );
            }
        },
        None => None,
    };
    let now = Utc::now();
    if name == LIVE_ACTIVITY_START {
        if proactive && not_to_be_disturbed(state, user_id).await? {
            return done(json!({
                "error": "the user asked not to be disturbed right now (quiet hours or do-not-disturb); put it in a card instead — it reaches them when the moment is right",
            }));
        }
        let new = New {
            kind: text("kind").unwrap_or_default(),
            title: text("title").unwrap_or_default(),
            detail: text("detail"),
            until,
            card_id: text("card_id").filter(|id| !id.is_empty()),
        };
        return match lock_screen::start(state, user_id, &new, now).await? {
            Ok((activity, phones)) => done(json!({
                "activity_id": activity.id,
                "shown_on_phones": phones,
                "say": "It is on the Lock Screen. It ends by itself; change or end it with live_activity_update.",
            })),
            Err(refused) => done(json!({ "error": why_not(refused) })),
        };
    }
    let change = Change {
        title: text("title"),
        detail: text("detail"),
        until,
        end: args.get("end").and_then(Value::as_bool).unwrap_or(false),
    };
    let id = text("activity_id").unwrap_or_default();
    match lock_screen::change(state, user_id, id, &change, now).await? {
        Ok(activity) => done(json!({
            "activity_id": activity.id,
            "ended": activity.ended_at.is_some(),
        })),
        Err(refused) => done(json!({ "error": why_not(refused) })),
    }
}
