//! Cards: what the user sees of a proactive run.

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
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

/// The columns a `Card` is built from.
struct CardRow {
    id: String,
    kind: String,
    title: String,
    body_md: String,
    why: String,
    importance: i64,
    urgency: String,
    decision: String,
    status: String,
    actions_json: String,
    created_at: String,
    delivered_at: Option<String>,
    seen_at: Option<String>,
}

impl From<CardRow> for Card {
    fn from(row: CardRow) -> Self {
        Card {
            id: row.id,
            kind: row.kind,
            title: row.title,
            body_md: row.body_md,
            why: row.why,
            importance: row.importance,
            urgency: row.urgency,
            decision: row.decision,
            status: row.status,
            actions: serde_json::from_str(&row.actions_json).unwrap_or_else(|_| json!([])),
            created_at: row.created_at,
            delivered_at: row.delivered_at,
            seen_at: row.seen_at,
        }
    }
}

pub async fn get(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<Option<Card>> {
    let row = sqlx::query_as!(
        CardRow,
        r#"SELECT id as "id!", kind, title, body_md, why, importance, urgency, decision, status,
                  actions_json, created_at, delivered_at, seen_at
           FROM cards WHERE id = ? AND user_id = ?"#,
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(Card::from))
}

/// Store a proposal as a card with the decision the delivery policy made.
pub async fn insert(
    db: &SqlitePool,
    user_id: &str,
    proposal: &Proposal,
    decision: &str,
    decision_note: Option<&str>,
    run_id: Option<&str>,
    signal_ids: &[String],
) -> Result<Card> {
    let id = Uuid::new_v4().to_string();
    let signal_ids = serde_json::to_string(signal_ids)?;
    sqlx::query!(
        "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                            decision, decision_note, signal_ids, run_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        proposal.kind,
        proposal.title,
        proposal.body_md,
        proposal.why,
        proposal.topic_key,
        proposal.importance,
        proposal.urgency,
        decision,
        decision_note,
        signal_ids,
        run_id
    )
    .execute(db)
    .await?;
    get(db, user_id, &id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("card vanished after insert"))
}

/// The same thing was already said: bring that card up to date instead of
/// making a second one.
pub async fn merge(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    proposal: &Proposal,
) -> Result<Option<Card>> {
    sqlx::query!(
        "UPDATE cards SET title = ?, body_md = ?, why = ?, importance = MAX(importance, ?)
         WHERE id = ? AND user_id = ?",
        proposal.title,
        proposal.body_md,
        proposal.why,
        proposal.importance,
        card_id,
        user_id
    )
    .execute(db)
    .await?;
    get(db, user_id, card_id).await
}

/// States in which a card is still in front of the user.
pub const OPEN_STATES: &[&str] = &["pending", "delivered", "seen", "opened"];
const ALL_STATES: &[&str] = &[
    "pending",
    "delivered",
    "seen",
    "opened",
    "acted",
    "dismissed",
    "snoozed",
    "expired",
];

/// Read the `status` filter of the cards list: `open` (the default), `all`,
/// or one or more states separated by commas. `None` for anything else.
pub fn parse_status_filter(raw: Option<&str>) -> Option<Vec<&'static str>> {
    match raw.map(str::trim).filter(|raw| !raw.is_empty()) {
        None | Some("open") => Some(OPEN_STATES.to_vec()),
        Some("all") => Some(ALL_STATES.to_vec()),
        Some(list) => list
            .split(',')
            .map(|state| {
                ALL_STATES
                    .iter()
                    .copied()
                    .find(|known| *known == state.trim())
            })
            .collect(),
    }
}

/// A user's cards in the given states, newest first.
pub async fn list(
    db: &SqlitePool,
    user_id: &str,
    states: &[&str],
    limit: i64,
) -> Result<Vec<Card>> {
    if states.is_empty() {
        return Ok(Vec::new());
    }
    // The states travel as one JSON list, so the statement stays the same
    // however many there are.
    let states = serde_json::to_string(states)?;
    let limit = limit.clamp(1, 100);
    let rows = sqlx::query_as!(
        CardRow,
        r#"SELECT id as "id!", kind, title, body_md, why, importance, urgency, decision, status,
                  actions_json, created_at, delivered_at, seen_at
           FROM cards WHERE user_id = ? AND status IN (SELECT value FROM json_each(?))
           ORDER BY created_at DESC, id LIMIT ?"#,
        user_id,
        states,
        limit
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Card::from).collect())
}

/// What a user can do to a card in this milestone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserState {
    Seen,
    Opened,
    Dismissed,
}

impl UserState {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "seen" => Some(Self::Seen),
            "opened" => Some(Self::Opened),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// Move a card forward. A card never moves backwards: marking an opened card
/// as seen, or anything on a dismissed card, changes nothing. Returns the
/// card and whether it changed; `None` when it is not the caller's.
pub async fn set_state(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    state: UserState,
) -> Result<Option<(Card, bool)>> {
    let (status, from): (&str, &[&str]) = match state {
        UserState::Seen => ("seen", &["pending", "delivered"]),
        UserState::Opened => ("opened", &["pending", "delivered", "seen"]),
        UserState::Dismissed => ("dismissed", OPEN_STATES),
    };
    let from = serde_json::to_string(from)?;
    let changed = sqlx::query!(
        "UPDATE cards SET status = ?, seen_at = COALESCE(seen_at, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         WHERE id = ? AND user_id = ? AND status IN (SELECT value FROM json_each(?))",
        status,
        card_id,
        user_id,
        from
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    Ok(get(db, user_id, card_id).await?.map(|card| (card, changed)))
}

/// A notification for the card went out.
pub async fn mark_delivered(db: &SqlitePool, card_id: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE cards SET delivered_at = COALESCE(delivered_at, strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                          status = CASE WHEN status = 'pending' THEN 'delivered' ELSE status END
         WHERE id = ?",
        card_id
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;

    fn proposal(title: &str) -> Proposal {
        Proposal {
            kind: "heads_up".into(),
            title: title.into(),
            body_md: "Body".into(),
            why: "Why".into(),
            topic_key: title.to_lowercase(),
            importance: 70,
            urgency: "now".into(),
        }
    }

    /// What the phone asks for with `GET /api/v1/cards?status=open`.
    #[tokio::test]
    async fn open_includes_held_cards_and_cards_whose_push_never_went_out() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let add = |title: &'static str, decision: &'static str| {
            let db = db.clone();
            let user = user.clone();
            async move {
                insert(
                    &db,
                    &user,
                    &proposal(title),
                    decision,
                    None,
                    Some("run"),
                    &[],
                )
                .await
                .unwrap()
            }
        };
        // Held for the next briefing: never pushed, still pending.
        add("Held", "digest").await;
        // Meant to notify, but the push never went out (no phone, relay down).
        add("Unsent", "notify").await;
        // Shown without a notification.
        add("Done quietly", "silent").await;
        let delivered = add("Delivered", "notify").await;
        mark_delivered(&db, &delivered.id).await.unwrap();
        let seen = add("Seen", "notify").await;
        set_state(&db, &user, &seen.id, UserState::Seen)
            .await
            .unwrap();
        let dismissed = add("Dismissed", "notify").await;
        set_state(&db, &user, &dismissed.id, UserState::Dismissed)
            .await
            .unwrap();

        let open = parse_status_filter(Some("open")).unwrap();
        assert_eq!(open, parse_status_filter(None).unwrap());
        let mut titles: Vec<String> = list(&db, &user, &open, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|card| card.title)
            .collect();
        titles.sort();
        assert_eq!(
            titles,
            vec!["Delivered", "Done quietly", "Held", "Seen", "Unsent"]
        );
        let held = list(&db, &user, &open, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|card| card.title == "Held")
            .unwrap();
        assert_eq!(
            (held.decision.as_str(), held.status.as_str()),
            ("digest", "pending")
        );
        assert!(held.delivered_at.is_none());
    }

    #[tokio::test]
    async fn cards_move_forward_only_and_stay_with_their_owner() {
        let db = fixtures::test_db().await;
        let owner = fixtures::seed_user(&db).await;
        let stranger = fixtures::seed_user(&db).await;
        let card = insert(
            &db,
            &owner,
            &proposal("Clash"),
            "notify",
            None,
            Some("run"),
            &["s1".into()],
        )
        .await
        .unwrap();
        assert_eq!(card.status, "pending");
        assert!(
            set_state(&db, &stranger, &card.id, UserState::Seen)
                .await
                .unwrap()
                .is_none()
        );

        mark_delivered(&db, &card.id).await.unwrap();
        let (seen, changed) = set_state(&db, &owner, &card.id, UserState::Seen)
            .await
            .unwrap()
            .unwrap();
        assert!(changed);
        assert_eq!(seen.status, "seen");
        assert!(seen.seen_at.is_some() && seen.delivered_at.is_some());

        let (opened, _) = set_state(&db, &owner, &card.id, UserState::Opened)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(opened.status, "opened");
        let (still_opened, changed) = set_state(&db, &owner, &card.id, UserState::Seen)
            .await
            .unwrap()
            .unwrap();
        assert!(!changed);
        assert_eq!(still_opened.status, "opened");

        assert_eq!(list(&db, &owner, OPEN_STATES, 50).await.unwrap().len(), 1);
        let (dismissed, _) = set_state(&db, &owner, &card.id, UserState::Dismissed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(dismissed.status, "dismissed");
        assert!(list(&db, &owner, OPEN_STATES, 50).await.unwrap().is_empty());
        assert_eq!(
            list(&db, &owner, &["dismissed"], 50).await.unwrap().len(),
            1
        );
        assert!(
            list(&db, &stranger, OPEN_STATES, 50)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn merging_updates_the_text_and_keeps_the_card() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let card = insert(
            &db,
            &user,
            &proposal("Clash"),
            "notify",
            None,
            Some("run"),
            &[],
        )
        .await
        .unwrap();
        let mut update = proposal("Clash, now three");
        update.importance = 40;
        let merged = merge(&db, &user, &card.id, &update).await.unwrap().unwrap();
        assert_eq!(merged.id, card.id);
        assert_eq!(merged.title, "Clash, now three");
        assert_eq!(merged.importance, 70);
        assert_eq!(merged.decision, "notify");
    }

    #[test]
    fn the_status_filter_accepts_open_all_and_lists() {
        assert_eq!(parse_status_filter(None).unwrap(), OPEN_STATES);
        assert_eq!(parse_status_filter(Some("open")).unwrap(), OPEN_STATES);
        assert_eq!(parse_status_filter(Some("all")).unwrap().len(), 8);
        assert_eq!(
            parse_status_filter(Some("seen, dismissed")).unwrap(),
            vec!["seen", "dismissed"]
        );
        assert!(parse_status_filter(Some("seen,bogus")).is_none());
    }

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
