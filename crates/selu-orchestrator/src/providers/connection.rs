//! A skill says the link it keeps for a person is gone.
//!
//! A capability that drives its own connect step can answer any call — a
//! tool call in chat, a poll, a chunk of a stream — with the reserved
//! top-level key `needs_connecting`:
//!
//! ```json
//! { "needs_connecting": { "reason": "logged_out", "text": "…", "until": "…" } }
//! ```
//!
//! Core then stops calling that capability for that person — no retries, no
//! three strikes and a six-hour rest — and puts one card in front of them
//! that leads to the connect step. With `until` it is a pause instead:
//! nothing is called before that moment and everything goes on after it,
//! without the person doing anything.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::agents::loader::SkillDefinition;
use crate::capabilities::manifest::CapabilityManifest;
use crate::notifications::outbox;
use crate::permissions::connection;
use crate::proactive::cards::{self, OPEN_STATES, Proposal};
use crate::proactive::delivery::Decision;
use crate::providers::contract::Origin;
use crate::providers::registry;
use crate::state::AppState;

/// The reserved top-level key of a result or a stream's chunk.
pub const KEY: &str = "needs_connecting";

/// The kind of the card's action: the client opens the skill's connect
/// step. The action carries `skill_id` and `capability_id`.
pub const ACTION_CONNECT: &str = "connect";

/// Why a link ended. Anything else a skill says is `other`.
pub const REASONS: &[&str] = &[
    "logged_out",
    "removed",
    "banned",
    "temporarily_banned",
    "expired",
    "other",
];

/// The longest sentence of a skill that is shown.
const MAX_TEXT_CHARS: usize = 300;

/// What a skill said about a link that ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub reason: &'static str,
    /// The skill's own sentence: one string, or one per language.
    text: Value,
    /// Set when it comes back by itself.
    pub until: Option<DateTime<Utc>>,
}

impl Notice {
    /// The skill's sentence in a language, if it gave one.
    pub fn text(&self, language: &str) -> Option<String> {
        words(&self.text, language, MAX_TEXT_CHARS)
    }
}

/// A sentence a skill gave: a string, or an object with one per language
/// (`en` is the fallback). Trimmed, without control characters, cut to
/// `max` characters; `None` when nothing readable is left.
pub fn words(value: &Value, language: &str, max: usize) -> Option<String> {
    let raw = match value {
        Value::String(text) => text.as_str(),
        Value::Object(by_language) => {
            let short = language.split(['-', '_']).next().unwrap_or(language);
            by_language
                .get(short)
                .or_else(|| by_language.get("en"))
                .or_else(|| by_language.values().next())
                .and_then(Value::as_str)?
        }
        _ => return None,
    };
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    Some(clean.chars().take(max).collect())
}

/// What a result says about the link, if it says anything.
pub fn notice_in(result: &Value) -> Option<Notice> {
    let said = result.get(KEY)?;
    if said.is_null() || said == &Value::Bool(false) {
        return None;
    }
    let reason = said
        .get("reason")
        .and_then(Value::as_str)
        .and_then(|reason| REASONS.iter().find(|known| **known == reason))
        .copied()
        .unwrap_or("other");
    let until = said
        .get("until")
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|until| until.with_timezone(&Utc));
    Some(Notice {
        reason,
        text: said.get("text").cloned().unwrap_or(Value::Null),
        until,
    })
}

/// As [`notice_in`], for a result that is still text.
pub fn notice_in_text(result: &str) -> Option<Notice> {
    // Nearly every result says nothing of the kind: not parsed for that.
    if !result.contains(KEY) {
        return None;
    }
    notice_in(&serde_json::from_str::<Value>(result).ok()?)
}

/// The installed skill a capability came with, when that capability drives
/// its own connect step.
fn connecting_skill(
    state: &AppState,
    capability_id: &str,
) -> Option<(std::sync::Arc<SkillDefinition>, CapabilityManifest)> {
    let loaded = state.skills.load();
    loaded.values().find_map(|skill| {
        let manifest = skill.capability_manifests.get(capability_id)?;
        manifest.connect.as_ref()?;
        Some((skill.clone(), manifest.clone()))
    })
}

/// Whether a capability drives its own connect step — the only kind whose
/// link core knows of, and so the only kind that can say it is gone.
pub fn has_link(state: &AppState, capability_id: &str) -> bool {
    connecting_skill(state, capability_id).is_some()
}

fn default_text(language: &str, reason: &str) -> String {
    crate::i18n::t(language, &format!("connection.reason.{reason}")).to_string()
}

fn topic(capability_id: &str) -> String {
    format!("connection:{capability_id}")
}

/// A skill said the link of one person is gone. Returns whether that was
/// news; said twice, it changes nothing and raises nothing.
pub async fn ended(
    state: &AppState,
    user_id: &str,
    capability_id: &str,
    notice: &Notice,
) -> Result<bool> {
    let db = &state.db;
    // Only a capability with a connect step has a link core knows of.
    let Some((skill, manifest)) = connecting_skill(state, capability_id) else {
        return Ok(false);
    };
    let language = crate::i18n::user_language(db, user_id).await;
    let text = notice
        .text(&language)
        .unwrap_or_else(|| default_text(&language, notice.reason));
    // A moment that has passed already is no pause.
    let until = notice.until.filter(|until| *until > Utc::now());
    if !connection::mark_needs_connecting(
        db,
        user_id,
        &manifest.id,
        notice.reason,
        Some(&text),
        until,
    )
    .await?
    {
        return Ok(false);
    }
    // The reason is one of a fixed set; the skill's sentence is not logged.
    tracing::info!(capability = %manifest.id, reason = notice.reason, pause = until.is_some(), "A skill's link ended");

    // Nothing of it is looked at or listened to from here on.
    stop_watching(state, user_id, &manifest.id).await?;
    crate::providers::listen::supervise_soon(state);

    if let Err(error) = say(state, user_id, &skill, &manifest, &language, &text, until).await {
        tracing::error!(capability = %manifest.id, "Could not say that a skill's link ended: {error:#}");
    }
    Ok(true)
}

/// Core's own switch on everything the capability lets the Selu watch for
/// this person. `watch::reconcile` keeps it off for as long as the person
/// is not connected.
pub async fn stop_watching(state: &AppState, user_id: &str, capability_id: &str) -> Result<()> {
    let provider_id = registry::provider_id(Origin::Skill, capability_id);
    sqlx::query!(
        "UPDATE sources SET enabled = 0
         WHERE user_id = ? AND provider_id = ? AND mode IN ('watch', 'listen') AND enabled <> 0",
        user_id,
        provider_id
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The one card about it. A card that is still open is brought up to date
/// instead of a second one being made.
async fn say(
    state: &AppState,
    user_id: &str,
    skill: &SkillDefinition,
    manifest: &CapabilityManifest,
    language: &str,
    text: &str,
    until: Option<DateTime<Utc>>,
) -> Result<()> {
    let db = &state.db;
    let t = |key: &str| crate::i18n::t(language, key).to_string();
    let name = skill.localized_name(language);
    let (title, body, why) = match until {
        None => (
            t("connection.card_title").replace("{skill}", &name),
            text.to_string(),
            t("connection.card_why"),
        ),
        Some(_) => (
            t("connection.paused_title").replace("{skill}", &name),
            format!("{text}\n\n{}", t("connection.paused_body")),
            t("connection.paused_why"),
        ),
    };
    let proposal = Proposal {
        kind: "heads_up".to_string(),
        title,
        body_md: body,
        why,
        topic_key: topic(&manifest.id),
        importance: 85,
        urgency: "today".to_string(),
        actions: Vec::new(),
    };
    // Connecting again only helps where nothing comes back by itself.
    let actions = match until {
        None => json!([{
            "id": "a1",
            "kind": ACTION_CONNECT,
            "label": t("connection.card_action"),
            "skill_id": skill.id,
            "capability_id": manifest.id,
        }]),
        Some(_) => json!([]),
    }
    .to_string();

    let existing = open_card(db, user_id, &manifest.id).await?;
    let card = match &existing {
        Some(card_id) => cards::merge(db, user_id, card_id, &proposal).await?,
        None => Some(
            cards::insert(
                db,
                user_id,
                &proposal,
                Decision::Notify.as_str(),
                None,
                None,
                &[],
            )
            .await?,
        ),
    };
    let Some(card) = card else {
        return Ok(());
    };
    sqlx::query!(
        "UPDATE cards SET actions_json = ? WHERE id = ? AND user_id = ?",
        actions,
        card.id,
        user_id
    )
    .execute(db)
    .await?;
    let Some(card) = cards::get(db, user_id, &card.id).await? else {
        return Ok(());
    };
    match existing {
        Some(_) => outbox::publish_card(state, user_id, "card.updated", &card).await,
        None => outbox::announce(state, user_id, &card, Decision::Notify).await,
    }
    Ok(())
}

async fn open_card(
    db: &sqlx::SqlitePool,
    user_id: &str,
    capability_id: &str,
) -> Result<Option<String>> {
    let topic = topic(capability_id);
    let open = serde_json::to_string(OPEN_STATES)?;
    Ok(sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM cards
           WHERE user_id = ? AND topic_key = ? AND status IN (SELECT value FROM json_each(?))
           ORDER BY created_at DESC LIMIT 1"#,
        user_id,
        topic,
        open
    )
    .fetch_optional(db)
    .await?)
}

/// The link is back, or gone for good by the person's own doing: the card
/// about it has nothing left to say.
pub async fn settle_card(state: &AppState, user_id: &str, capability_id: &str) {
    let db = &state.db;
    let Ok(Some(card_id)) = open_card(db, user_id, capability_id).await else {
        return;
    };
    if let Ok(true) = cards::mark_acted(db, user_id, &card_id).await {
        if let Ok(Some(card)) = cards::get(db, user_id, &card_id).await {
            outbox::publish_card(state, user_id, "card.updated", &card).await;
        }
    }
}

/// Pauses that are over: the capability is used again as if nothing had
/// happened, and the card about the pause is put away.
pub async fn resume_rested(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    for (user_id, capability_id) in connection::resume_rested(&state.db, now).await? {
        tracing::info!(capability = %capability_id, "A skill's pause is over");
        look_again(&state.db, &user_id, &capability_id).await?;
        settle_card(state, &user_id, &capability_id).await;
    }
    Ok(())
}

/// What was looked at before the link ended is looked at again from now,
/// without the failures and the rest that were written down meanwhile.
pub async fn look_again(db: &sqlx::SqlitePool, user_id: &str, capability_id: &str) -> Result<()> {
    let provider_id = registry::provider_id(Origin::Skill, capability_id);
    let now = crate::services::timestamps::to_rfc3339_utc(Utc::now());
    sqlx::query!(
        "UPDATE sources SET failures = 0, paused_until = NULL, last_error = NULL,
                last_error_cause = NULL, first_failed_at = NULL, last_failed_at = NULL,
                failed_polls = 0,
                next_poll_at = CASE WHEN mode = 'watch' AND next_poll_at IS NOT NULL THEN ? ELSE next_poll_at END
         WHERE user_id = ? AND provider_id = ? AND mode IN ('watch', 'listen')",
        now,
        user_id,
        provider_id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_says_the_link_is_gone_only_under_the_reserved_key() {
        assert_eq!(notice_in(&json!({ "items": [] })), None);
        assert_eq!(notice_in(&json!({ "needs_connecting": null })), None);
        assert_eq!(notice_in(&json!({ "needs_connecting": false })), None);
        // Not somewhere inside what was read: only at the top.
        assert_eq!(
            notice_in(&json!({ "items": [{ "needs_connecting": { "reason": "banned" } }] })),
            None
        );
        assert_eq!(
            notice_in_text(r#"{"items":[],"note":"the word needs_connecting in a message"}"#),
            None
        );
        assert_eq!(notice_in_text("needs_connecting, but no JSON"), None);

        let notice = notice_in_text(
            r#"{"needs_connecting":{"reason":"removed","text":{"en":"Removed on the phone.","de":"Am Handy entfernt."}}}"#,
        )
        .unwrap();
        assert_eq!(notice.reason, "removed");
        assert_eq!(notice.text("de").as_deref(), Some("Am Handy entfernt."));
        assert_eq!(notice.text("de-CH").as_deref(), Some("Am Handy entfernt."));
        assert_eq!(notice.text("fr").as_deref(), Some("Removed on the phone."));
        assert_eq!(notice.until, None);
    }

    #[test]
    fn what_a_skill_says_is_cut_and_cleaned_and_an_unknown_reason_is_other() {
        let notice = notice_in(&json!({ "needs_connecting": {
            "reason": "abducted",
            "text": format!("  line\u{0007} one  {}", "x".repeat(500)),
            "until": "2030-01-02T03:04:05Z",
        } }))
        .unwrap();
        assert_eq!(notice.reason, "other");
        let text = notice.text("en").unwrap();
        assert!(text.starts_with("line one") && text.chars().count() == MAX_TEXT_CHARS);
        assert_eq!(
            notice.until.map(|until| until.to_rfc3339()),
            Some("2030-01-02T03:04:05+00:00".to_string())
        );
        // `true` alone is enough to say it.
        let bare = notice_in(&json!({ "needs_connecting": true })).unwrap();
        assert_eq!((bare.reason, bare.text("en")), ("other", None));
        assert_eq!(words(&json!("   "), "en", 10), None);
        assert_eq!(words(&json!(7), "en", 10), None);
    }
}
