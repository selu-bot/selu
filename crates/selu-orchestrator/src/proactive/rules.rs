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

use crate::proactive::matching::{self, RuleMatch};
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
    /// What the rule matches, when it says so: then the rule decides and no
    /// model does. `None`: words only, read by the cheap model.
    #[serde(rename = "match")]
    pub matches: Option<MatchView>,
}

/// What a rule matches, as the user is shown it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MatchView {
    /// One line in the user's language: "Every time: Arriving at a place,
    /// Leaving a place · Place: Home · During quiet hours it waits for the
    /// morning".
    pub summary: String,
    /// Each time gets its own notification.
    pub each_time: bool,
    /// Told at once in quiet hours and while a Focus is on as well.
    pub even_in_quiet_hours: bool,
    /// Something the rule names is gone (a place removed or renamed on
    /// the phone, a person, a watched thing). The rule stays and fits
    /// nothing until it is there again; `summary` says what is missing.
    pub no_longer_there: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RuleError {
    /// The words are missing or the effect is not one of `EFFECTS`.
    Invalid,
    /// The rule says what it matches. Other words would no longer say what
    /// it does, so it is changed where it was made: in the chat.
    HasMatch,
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
        r#"SELECT id as "id!", effect, rule_text, shown_text, origin, state, card_id, created_at,
                  match_json
           FROM attention_rules
           WHERE user_id = ? AND state IN ('active', 'off', 'proposed')
           ORDER BY created_at DESC, id LIMIT ?"#,
        user_id,
        MAX_RULES
    )
    .fetch_all(db)
    .await?;
    let language = crate::i18n::user_language(db, user_id).await;
    let mut rules = Vec::with_capacity(rows.len());
    for row in rows {
        let matches = match RuleMatch::from_stored(row.match_json.as_deref()) {
            Some(found) => {
                let said = matching::described(db, user_id, &language, &row.effect, &found).await?;
                Some(MatchView {
                    summary: said.summary,
                    each_time: found.each_time,
                    even_in_quiet_hours: found.even_in_quiet_hours,
                    no_longer_there: said.no_longer_there,
                })
            }
            None => None,
        };
        rules.push(RuleView {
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
            matches,
        });
    }
    Ok(rules)
}

pub async fn get(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<RuleView>> {
    Ok(list(db, user_id)
        .await?
        .into_iter()
        .find(|rule| rule.id == id))
}

/// Write down something the user said about what to tell them. It applies
/// from the next thing that comes in. With `matches` the rule tier decides
/// what it applies to; without, the words are read by the cheap model.
pub async fn state_rule(
    db: &SqlitePool,
    user_id: &str,
    effect: &str,
    text: &str,
    matches: Option<&RuleMatch>,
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
    let match_json = matches.map(serde_json::to_string).transpose()?;
    sqlx::query!(
        "INSERT INTO attention_rules (id, user_id, effect, rule_text, origin, active, state, match_json)
         VALUES (?, ?, ?, ?, 'stated', 1, 'active', ?)",
        id,
        user_id,
        effect,
        text,
        match_json
    )
    .execute(db)
    .await?;
    Ok(get(db, user_id, &id).await?.ok_or(RuleError::NotFound))
}

/// Why a rule that says what it matches was not written down.
#[derive(Debug, PartialEq, Eq)]
pub enum NotKept {
    Rule(RuleError),
    /// What was given cannot be matched, in words for whoever built it:
    /// a kind that is not declared, a place no phone has, …
    Match(String),
}

/// A rule that says what it matches, as it is asked for.
#[derive(Debug, Clone, Copy)]
pub struct Stating<'a> {
    pub effect: &'a str,
    /// The user's own words, if they gave any.
    pub text: Option<&'a str>,
    /// `{ kinds, where?, person?, watch? }`.
    pub given: &'a serde_json::Value,
    pub each_time: bool,
    pub even_in_quiet_hours: bool,
}

/// Write down a rule that says what it matches: the one way in for the
/// chat tool and for the sheet in the apps. `given` is `{ kinds, where?,
/// person?, watch? }`, checked against what is declared. Without words
/// of the user's own the rule is named after what it matches.
pub async fn state_matching(
    db: &SqlitePool,
    user_id: &str,
    language: &str,
    stating: &Stating<'_>,
) -> Result<Result<RuleView, NotKept>> {
    let Stating {
        effect,
        text,
        given,
        each_time,
        even_in_quiet_hours,
    } = *stating;
    if !EFFECTS.contains(&effect) {
        return Ok(Err(NotKept::Rule(RuleError::Invalid)));
    }
    // "Every time" and "even at night" are about telling; they mean
    // nothing for a rule that keeps things back.
    let tell = effect == "always_tell";
    let found = match matching::read(
        db,
        user_id,
        language,
        given,
        tell && each_time,
        tell && even_in_quiet_hours,
    )
    .await?
    {
        Ok(found) => found,
        Err(problem) => return Ok(Err(NotKept::Match(problem))),
    };
    let text = match text.and_then(clean) {
        Some(text) => text,
        None => {
            matching::described(db, user_id, language, effect, &found)
                .await?
                .about
        }
    };
    Ok(state_rule(db, user_id, effect, &text, Some(&found))
        .await?
        .map_err(NotKept::Rule))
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
    if rule.matches.is_some() && (change.text.is_some() || change.effect.is_some()) {
        return Ok(Err(RuleError::HasMatch));
    }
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
