//! Learning what deserves attention from what the user does with cards.
//!
//! Every card outcome is counted under the card's topic and under the kinds
//! of the signals it came from — the cheap tier reads those counts as priors
//! ("shown 9 / opened 1 / dismissed 7"). "Less like this" and "More like
//! this" also become a rule in plain words that the cheap tier is shown.
//! Nothing here names a skill or a kind: the keys come from the card.

use anyhow::Result;
use sqlx::SqlitePool;
use uuid::Uuid;

/// What happened to a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The card was put in front of the user.
    Delivered,
    Opened,
    Acted,
    Dismissed,
    /// The card's time passed without the user ever looking at it.
    Ignored,
}

/// The keys a card's outcomes are counted under.
async fn topic_keys(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<Vec<String>> {
    let Some(card) = sqlx::query!(
        "SELECT topic_key, signal_ids FROM cards WHERE id = ? AND user_id = ?",
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(Vec::new());
    };
    let mut keys = vec![card.topic_key];
    let kinds = sqlx::query_scalar!(
        r#"SELECT DISTINCT kind as "kind!" FROM signals
           WHERE user_id = ? AND id IN (SELECT value FROM json_each(?))"#,
        user_id,
        card.signal_ids
    )
    .fetch_all(db)
    .await?;
    for kind in kinds {
        if !keys.contains(&kind) {
            keys.push(kind);
        }
    }
    Ok(keys)
}

async fn bump(db: &SqlitePool, user_id: &str, card_id: &str, column: &str, by: i64) -> Result<()> {
    for key in topic_keys(db, user_id, card_id).await? {
        sqlx::query!(
            "INSERT OR IGNORE INTO attention_stats (user_id, topic_key) VALUES (?, ?)",
            user_id,
            key
        )
        .execute(db)
        .await?;
        // One statement per column keeps every query checked at compile time.
        match column {
            "delivered" => sqlx::query!(
                "UPDATE attention_stats SET delivered = MAX(0, delivered + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "opened" => sqlx::query!(
                "UPDATE attention_stats SET opened = MAX(0, opened + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "acted" => sqlx::query!(
                "UPDATE attention_stats SET acted = MAX(0, acted + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "dismissed" => sqlx::query!(
                "UPDATE attention_stats SET dismissed = MAX(0, dismissed + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "ignored" => sqlx::query!(
                "UPDATE attention_stats SET ignored = MAX(0, ignored + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "useful" => sqlx::query!(
                "UPDATE attention_stats SET useful = MAX(0, useful + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            "not_useful" => sqlx::query!(
                "UPDATE attention_stats SET not_useful = MAX(0, not_useful + ?) WHERE user_id = ? AND topic_key = ?",
                by, user_id, key
            ).execute(db).await?,
            other => anyhow::bail!("unknown attention column {other}"),
        };
    }
    Ok(())
}

/// Count what happened to a card. Learning must never break what the user
/// just did, so a failure is logged and nothing else.
pub async fn note(db: &SqlitePool, user_id: &str, card_id: &str, outcome: Outcome) {
    let column = match outcome {
        Outcome::Delivered => "delivered",
        Outcome::Opened => "opened",
        Outcome::Acted => "acted",
        Outcome::Dismissed => "dismissed",
        Outcome::Ignored => "ignored",
    };
    if let Err(error) = bump(db, user_id, card_id, column, 1).await {
        tracing::warn!(card_id, "Could not count a card outcome: {error:#}");
    }
}

/// What was counted for a card no longer holds: the person took back what
/// the count stood for.
pub async fn take_back(db: &SqlitePool, user_id: &str, card_id: &str, outcome: Outcome) {
    let column = match outcome {
        Outcome::Delivered => "delivered",
        Outcome::Opened => "opened",
        Outcome::Acted => "acted",
        Outcome::Dismissed => "dismissed",
        Outcome::Ignored => "ignored",
    };
    if let Err(error) = bump(db, user_id, card_id, column, -1).await {
        tracing::warn!(card_id, "Could not take back a card outcome: {error:#}");
    }
}

fn feedback_column(feedback: &str) -> Option<&'static str> {
    match feedback {
        "useful" | "more_like_this" => Some("useful"),
        "not_useful" | "less_like_this" => Some("not_useful"),
        _ => None,
    }
}

/// The rule a piece of feedback stands for, if any.
fn feedback_effect(feedback: &str) -> Option<&'static str> {
    match feedback {
        "less_like_this" => Some("damp"),
        "more_like_this" => Some("boost"),
        _ => None,
    }
}

/// Take in what the user said about a card: the counts follow the latest
/// answer (changing one's mind moves the count, it does not add to it), and
/// "less / more like this" becomes a rule in words for the cheap tier.
pub async fn feedback_given(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    title: &str,
    feedback: &str,
    before: Option<&str>,
) -> Result<()> {
    if before == Some(feedback) {
        return Ok(());
    }
    if let Some(column) = before.and_then(feedback_column) {
        bump(db, user_id, card_id, column, -1).await?;
    }
    if let Some(column) = feedback_column(feedback) {
        bump(db, user_id, card_id, column, 1).await?;
    }
    // A rule made by this card's earlier feedback no longer holds.
    sqlx::query!(
        "UPDATE attention_rules SET active = 0, state = 'replaced'
         WHERE user_id = ? AND origin = 'feedback' AND card_id = ?",
        user_id,
        card_id
    )
    .execute(db)
    .await?;
    if let Some(effect) = feedback_effect(feedback) {
        let about = topic_keys(db, user_id, card_id).await?.join(", ");
        let title: String = title.chars().take(120).collect();
        // Words only: it is the cheap model that judges what is "like this".
        let rule_text = if effect == "damp" {
            format!("The user wants to hear less of things like \"{title}\" (about: {about})")
        } else {
            format!("The user wants to hear more of things like \"{title}\" (about: {about})")
        };
        let id = Uuid::new_v4().to_string();
        // What the user reads under "How I decide": the card's own title.
        let shown = format!("\u{201c}{title}\u{201d}");
        sqlx::query!(
            "INSERT INTO attention_rules (id, user_id, effect, rule_text, shown_text, origin, card_id)
             VALUES (?, ?, ?, ?, ?, 'feedback', ?)",
            id,
            user_id,
            effect,
            rule_text,
            shown,
            card_id
        )
        .execute(db)
        .await?;
    }
    Ok(())
}
