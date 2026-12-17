//! The rules the Selu follows about what to tell: reading them, stating
//! one, switching one off, removing one.
//!
//! "How I decide" in the apps and the chat tool `attention_rule_set` both go
//! through here, so a rule said in chat and one switched off on the screen
//! are the same rows.

use anyhow::Result;
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::services::timestamps::to_rfc3339_utc;

pub const EFFECTS: &[&str] = &["always_tell", "never_tell", "digest_only", "boost", "damp"];
const MAX_RULE_CHARS: usize = 300;
/// More rules than this are not read by the tiers anyway.
const MAX_RULES: i64 = 200;

/// A rule as the user is shown it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RuleView {
    pub id: String,
    /// `always_tell`, `never_tell`, `digest_only`, `boost` (more of this) or
    /// `damp` (less of this).
    pub effect: String,
    /// What the rule is about, in the user's language.
    pub text: String,
    /// `stated`: the user said so. `feedback`: from "less / more like this"
    /// on a card. `learned`: the Selu noticed a habit.
    pub origin: String,
    /// `active`, `off`, or `proposed` (the Selu asked and waits for the answer).
    pub state: String,
    /// The card that asks, while `proposed`; the card "less / more like this"
    /// was said on, for `feedback`.
    pub card_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RuleError {
    /// The words are missing or the effect is not one of `EFFECTS`.
    Invalid,
    TooMany,
    NotFound,
}

fn clean(text: &str) -> Option<String> {
    let text: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_RULE_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// The rules the user can see: the ones that apply, the ones switched off,
/// and the one the Selu is asking about. Newest first.
pub async fn list(db: &SqlitePool, user_id: &str) -> Result<Vec<RuleView>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", effect, rule_text, shown_text, origin, state, card_id, created_at
           FROM attention_rules
           WHERE user_id = ? AND state IN ('active', 'off', 'proposed')
           ORDER BY created_at DESC, id LIMIT ?"#,
        user_id,
        MAX_RULES
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| RuleView {
            id: row.id,
            effect: row.effect,
            text: row
                .shown_text
                .filter(|text| !text.trim().is_empty())
                .unwrap_or(row.rule_text),
            origin: row.origin,
            state: row.state,
            card_id: row.card_id,
            created_at: row.created_at,
        })
        .collect())
}

pub async fn get(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<RuleView>> {
    Ok(list(db, user_id)
        .await?
        .into_iter()
        .find(|rule| rule.id == id))
}

/// Write down something the user said about what to tell them. It applies
/// from the next thing that comes in.
pub async fn state_rule(
    db: &SqlitePool,
    user_id: &str,
    effect: &str,
    text: &str,
) -> Result<Result<RuleView, RuleError>> {
    let (Some(text), true) = (clean(text), EFFECTS.contains(&effect)) else {
        return Ok(Err(RuleError::Invalid));
    };
    let count: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM attention_rules
           WHERE user_id = ? AND state IN ('active', 'off')"#,
        user_id
    )
    .fetch_one(db)
    .await?;
    if count >= MAX_RULES {
        return Ok(Err(RuleError::TooMany));
    }
    let id = Uuid::new_v4().to_string();
    sqlx::query!(
        "INSERT INTO attention_rules (id, user_id, effect, rule_text, origin, active, state)
         VALUES (?, ?, ?, ?, 'stated', 1, 'active')",
        id,
        user_id,
        effect,
        text
    )
    .execute(db)
    .await?;
    Ok(get(db, user_id, &id).await?.ok_or(RuleError::NotFound))
}

/// What can be changed about a rule. `None` leaves a thing as it is.
#[derive(Debug, Default)]
pub struct Change<'a> {
    pub on: Option<bool>,
    pub effect: Option<&'a str>,
    pub text: Option<&'a str>,
}

/// Switch a rule on or off, or reword it. A rule the Selu is still asking
/// about is answered on its card, not here.
pub async fn change(
    db: &SqlitePool,
    user_id: &str,
    id: &str,
    change: &Change<'_>,
) -> Result<Result<RuleView, RuleError>> {
    let Some(rule) = get(db, user_id, id).await? else {
        return Ok(Err(RuleError::NotFound));
    };
    if rule.state == "proposed" {
        return Ok(Err(RuleError::NotFound));
    }
    let effect = match change.effect {
        Some(effect) if EFFECTS.contains(&effect) => effect.to_string(),
        Some(_) => return Ok(Err(RuleError::Invalid)),
        None => rule.effect.clone(),
    };
    let text = match change.text {
        Some(text) => match clean(text) {
            Some(text) => Some(text),
            None => return Ok(Err(RuleError::Invalid)),
        },
        None => None,
    };
    let on = change.on.unwrap_or(rule.state == "active");
    let (state, active) = if on { ("active", 1) } else { ("off", 0) };
    let now = to_rfc3339_utc(chrono::Utc::now());
    sqlx::query!(
        "UPDATE attention_rules SET effect = ?, state = ?, active = ?, updated_at = ? WHERE id = ? AND user_id = ?",
        effect,
        state,
        active,
        now,
        id,
        user_id
    )
    .execute(db)
    .await?;
    if let Some(text) = text {
        // Reworded by the user: from now on these are their own words, and
        // they are what the model reads.
        sqlx::query!(
            "UPDATE attention_rules SET rule_text = ?, shown_text = NULL, topic_key = NULL, cel_filter = NULL
             WHERE id = ? AND user_id = ?",
            text,
            id,
            user_id
        )
        .execute(db)
        .await?;
    }
    Ok(get(db, user_id, id).await?.ok_or(RuleError::NotFound))
}

/// Remove a rule. One the Selu learned is kept as "no": it is gone from the
/// list and the same habit is not asked about again.
pub async fn remove(db: &SqlitePool, user_id: &str, id: &str) -> Result<bool> {
    let Some(rule) = get(db, user_id, id).await? else {
        return Ok(false);
    };
    if rule.state == "proposed" {
        return Ok(false);
    }
    if rule.origin == "learned" {
        let now = to_rfc3339_utc(chrono::Utc::now());
        sqlx::query!(
            "UPDATE attention_rules SET state = 'declined', active = 0, updated_at = ? WHERE id = ? AND user_id = ?",
            now,
            id,
            user_id
        )
        .execute(db)
        .await?;
    } else {
        sqlx::query!(
            "DELETE FROM attention_rules WHERE id = ? AND user_id = ?",
            id,
            user_id
        )
        .execute(db)
        .await?;
    }
    Ok(true)
}
