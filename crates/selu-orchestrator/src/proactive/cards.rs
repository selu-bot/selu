//! Cards: what the user sees of a proactive run.

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

pub const CARD_KINDS: &[&str] = &[
    "heads_up",
    "briefing",
    "suggestion",
    "approval",
    "done",
    "question",
];
pub const URGENCIES: &[&str] = &["now", "today", "whenever"];

/// What a deliberation run proposes. The model proposes; the delivery policy
/// disposes.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub kind: String,
    pub title: String,
    pub body_md: String,
    pub why: String,
    pub topic_key: String,
    pub importance: i64,
    pub urgency: String,
}

fn text(args: &Value, key: &str, max_chars: usize) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|value| value.trim().chars().take(max_chars).collect::<String>())
        .filter(|value| !value.is_empty())
}

impl Proposal {
    /// Read the arguments of `propose_card`. The error names what is missing
    /// so the model can correct itself.
    pub fn from_args(args: &Value) -> Result<Self, String> {
        let title = text(args, "title", 120).ok_or("`title` is required")?;
        let body_md = text(args, "body_md", 2000).ok_or("`body_md` is required")?;
        let why = text(args, "why", 300).ok_or("`why` is required")?;
        let kind = text(args, "kind", 20).unwrap_or_else(|| "heads_up".to_string());
        if !CARD_KINDS.contains(&kind.as_str()) {
            return Err(format!("`kind` must be one of {}", CARD_KINDS.join(", ")));
        }
        let urgency = text(args, "urgency", 20).unwrap_or_else(|| "today".to_string());
        if !URGENCIES.contains(&urgency.as_str()) {
            return Err(format!("`urgency` must be one of {}", URGENCIES.join(", ")));
        }
        let importance = args
            .get("importance")
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_f64().map(|v| v.round() as i64))
            })
            .ok_or("`importance` must be a number from 0 to 100")?
            .clamp(0, 100);
        // The topic key groups cards about the same thing. Without one the
        // title stands in, so the same headline is still not announced twice.
        let topic_key = text(args, "topic_key", 120)
            .unwrap_or_else(|| title.clone())
            .to_lowercase();
        Ok(Self {
            kind,
            title,
            body_md,
            why,
            topic_key,
            importance,
            urgency,
        })
    }
}

/// A card as clients see it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Card {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body_md: String,
    pub why: String,
    pub importance: i64,
    pub urgency: String,
    pub decision: String,
    pub status: String,
    pub actions: Value,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub seen_at: Option<String>,
}

const CARD_COLUMNS: &str = "id, kind, title, body_md, why, importance, urgency, decision, status, actions_json, created_at, delivered_at, seen_at";

fn card_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Card> {
    Ok(Card {
        id: row.try_get("id")?,
        kind: row.try_get("kind")?,
        title: row.try_get("title")?,
        body_md: row.try_get("body_md")?,
        why: row.try_get("why")?,
        importance: row.try_get("importance")?,
        urgency: row.try_get("urgency")?,
        decision: row.try_get("decision")?,
        status: row.try_get("status")?,
        actions: serde_json::from_str(&row.try_get::<String, _>("actions_json")?)
            .unwrap_or_else(|_| json!([])),
        created_at: row.try_get("created_at")?,
        delivered_at: row.try_get("delivered_at")?,
        seen_at: row.try_get("seen_at")?,
    })
}

pub async fn get(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<Option<Card>> {
    let sql = format!("SELECT {CARD_COLUMNS} FROM cards WHERE id = ? AND user_id = ?");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(card_id)
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    row.as_ref().map(card_from_row).transpose()
}

/// Store a proposal as a card with the decision the delivery policy made.
pub async fn insert(
    db: &SqlitePool,
    user_id: &str,
    proposal: &Proposal,
    decision: &str,
    decision_note: Option<&str>,
    run_id: &str,
    signal_ids: &[String],
) -> Result<Card> {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                            decision, decision_note, signal_ids, run_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(&proposal.kind)
    .bind(&proposal.title)
    .bind(&proposal.body_md)
    .bind(&proposal.why)
    .bind(&proposal.topic_key)
    .bind(proposal.importance)
    .bind(&proposal.urgency)
    .bind(decision)
    .bind(decision_note)
    .bind(serde_json::to_string(signal_ids)?)
    .bind(run_id)
    .execute(db)
    .await?;
    get(db, user_id, &id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("card vanished after insert"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposals_are_read_strictly_and_clamped() {
        let proposal = Proposal::from_args(&json!({
            "title": " Two things at 9 ", "body_md": "Dentist and stand-up overlap.",
            "why": "They cannot both happen.", "importance": 140, "urgency": "now",
            "topic_key": "Concept:Event:Clash"
        }))
        .unwrap();
        assert_eq!(proposal.title, "Two things at 9");
        assert_eq!(proposal.kind, "heads_up");
        assert_eq!(proposal.importance, 100);
        assert_eq!(proposal.topic_key, "concept:event:clash");

        let missing =
            Proposal::from_args(&json!({ "title": "x", "body_md": "y", "importance": 5 }));
        assert_eq!(missing.unwrap_err(), "`why` is required");
        let bad = Proposal::from_args(&json!({
            "title": "x", "body_md": "y", "why": "z", "importance": 5, "urgency": "immediately"
        }));
        assert!(bad.unwrap_err().contains("urgency"));
        let no_topic = Proposal::from_args(&json!({
            "title": "Hello There", "body_md": "y", "why": "z", "importance": 5
        }))
        .unwrap();
        assert_eq!(no_topic.topic_key, "hello there");
    }
}
