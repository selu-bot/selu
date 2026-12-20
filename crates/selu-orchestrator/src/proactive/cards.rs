//! Cards: what the user sees of a proactive run.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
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
    /// Up to three things the user can do about it with one tap.
    pub actions: Vec<ProposedAction>,
}

/// What a card offers to do. `tool`: the Selu does what the label says, in
/// the Selu chat, with the user's permissions. `reply`: the user answers in
/// the chat. What the user reads on the button is exactly what happens —
/// there is no hidden instruction behind a label.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedAction {
    pub kind: String,
    pub label: String,
}

pub const ACTION_KINDS: &[&str] = &["tool", "reply"];
pub const MAX_ACTIONS: usize = 3;
const MAX_ACTION_LABEL_CHARS: usize = 60;

fn read_actions(args: &Value) -> Result<Vec<ProposedAction>, String> {
    let Some(raw) = args.get("actions").filter(|raw| !raw.is_null()) else {
        return Ok(Vec::new());
    };
    let list = raw.as_array().ok_or("`actions` must be a list")?;
    if list.len() > MAX_ACTIONS {
        return Err(format!("a card has at most {MAX_ACTIONS} actions"));
    }
    list.iter()
        .map(|action| {
            let label = action
                .get("label")
                .and_then(Value::as_str)
                .map(|label| label.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|label| !label.is_empty())
                .ok_or("every action needs a `label`")?;
            if label.chars().count() > MAX_ACTION_LABEL_CHARS {
                return Err(format!(
                    "an action's `label` has at most {MAX_ACTION_LABEL_CHARS} characters"
                ));
            }
            let kind = action
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            if !ACTION_KINDS.contains(&kind.as_str()) {
                return Err(format!(
                    "an action's `kind` must be one of {}",
                    ACTION_KINDS.join(", ")
                ));
            }
            Ok(ProposedAction { kind, label })
        })
        .collect()
}

/// The actions as they are stored and sent to clients. Core numbers them.
fn actions_json(actions: &[ProposedAction]) -> String {
    Value::Array(
        actions
            .iter()
            .enumerate()
            .map(|(index, action)| {
                json!({ "id": format!("a{}", index + 1), "kind": action.kind, "label": action.label })
            })
            .collect(),
    )
    .to_string()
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
        let actions = read_actions(args)?;
        Ok(Self {
            kind,
            title,
            body_md,
            why,
            topic_key,
            importance,
            urgency,
            actions,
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
    /// `useful`, `not_useful`, `less_like_this` or `more_like_this`.
    pub feedback: Option<String>,
    /// When a snoozed card comes back.
    pub snoozed_until: Option<String>,
    /// When the card stops being of use and leaves "For you" by itself.
    /// `None`: it stays until the user has dealt with it.
    pub expires_at: Option<String>,
    /// Set when the Selu put the card away itself because what it needed
    /// was dealt with: `carried_out`, `not_needed` or
    /// `dealt_with_elsewhere`. `None` for every other card, also one the
    /// person put away or brought back.
    pub put_away_because: Option<String>,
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
    feedback: Option<String>,
    deliver_after: Option<String>,
    expires_at: Option<String>,
    put_away_by: Option<String>,
    put_away_because: Option<String>,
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
            actions: serde_json::from_str(&row.actions_json).unwrap_or_else(|_| json!([])),
            created_at: row.created_at,
            delivered_at: row.delivered_at,
            seen_at: row.seen_at,
            feedback: row.feedback,
            snoozed_until: row.deliver_after.filter(|_| row.status == "snoozed"),
            expires_at: row.expires_at,
            put_away_because: row
                .put_away_because
                .filter(|_| row.status == "dismissed" && row.put_away_by.is_some()),
            status: row.status,
        }
    }
}

pub async fn get(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<Option<Card>> {
    let row = sqlx::query_as!(
        CardRow,
        r#"SELECT id as "id!", kind, title, body_md, why, importance, urgency, decision, status,
                  actions_json, created_at, delivered_at, seen_at, feedback, deliver_after,
                  expires_at, put_away_by, put_away_because
           FROM cards WHERE id = ? AND user_id = ?"#,
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(Card::from))
}

/// How long a card stays in front of the user when nothing it is about says
/// when it stops being of use: by how soon it wanted to be read.
const LIFETIME_HOURS: &[(&str, i64)] = &[("now", 24), ("today", 48), ("whenever", 7 * 24)];

/// When a new card stops being of use.
///
/// - A card that waits for an answer never expires by itself.
/// - A card for right now is about the moment: when everything it came from
///   says until when it is worth a look, the card lasts as long as the last
///   of those (a heads-up before something begins ends when it begins).
/// - Anything else lasts for the lifetime of its urgency.
///
/// `signal_expiries` has one entry per signal the card came from: `None` for
/// a signal that does not say until when it matters.
pub fn expiry(
    kind: &str,
    urgency: &str,
    signal_expiries: &[Option<DateTime<Utc>>],
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if matches!(kind, "approval" | "question") {
        return None;
    }
    if urgency == "now" && !signal_expiries.is_empty() {
        let all: Option<Vec<DateTime<Utc>>> = signal_expiries.iter().copied().collect();
        if let Some(latest) = all
            .and_then(|all| all.into_iter().max())
            .filter(|latest| *latest > now)
        {
            return Some(latest);
        }
    }
    let hours = LIFETIME_HOURS
        .iter()
        .find(|(known, _)| *known == urgency)
        .map(|(_, hours)| *hours)
        .unwrap_or(48);
    Some(now + Duration::hours(hours))
}

/// Until when each of the given signals is worth a look, one entry per id.
async fn signal_expiries(
    db: &SqlitePool,
    user_id: &str,
    signal_ids: &[String],
) -> Result<Vec<Option<DateTime<Utc>>>> {
    let ids = serde_json::to_string(signal_ids)?;
    let rows = sqlx::query!(
        r#"SELECT id as "id!", expires_at FROM signals
           WHERE user_id = ? AND id IN (SELECT value FROM json_each(?))"#,
        user_id,
        ids
    )
    .fetch_all(db)
    .await?;
    Ok(signal_ids
        .iter()
        .map(|id| {
            rows.iter()
                .find(|row| &row.id == id)
                .and_then(|row| row.expires_at.as_deref())
                .and_then(|raw| crate::services::timestamps::parse_utc(raw).ok())
        })
        .collect())
}

/// What a card is about, taken from the signals it came from: every
/// reference they carry, a reference to every item of a shared concept one
/// of them is about (`ctx:<concept>:<match key>`), and the people they name.
/// Recall finds a later signal's way back to the card through these.
async fn about(db: &SqlitePool, user_id: &str, signal_ids: &[String]) -> Result<(String, String)> {
    let ids = serde_json::to_string(signal_ids)?;
    let rows = sqlx::query!(
        r#"SELECT refs_json, people_json, payload_json FROM signals
           WHERE user_id = ? AND id IN (SELECT value FROM json_each(?))"#,
        user_id,
        ids
    )
    .fetch_all(db)
    .await?;
    let mut refs: Vec<Value> = Vec::new();
    let mut people: Vec<Value> = Vec::new();
    let mut add_ref = |reference: Value| {
        if !refs.contains(&reference) && refs.len() < 24 {
            refs.push(reference);
        }
    };
    for row in rows {
        if let Ok(Value::Array(found)) = serde_json::from_str::<Value>(&row.refs_json) {
            found
                .into_iter()
                .filter(Value::is_string)
                .for_each(&mut add_ref);
        }
        let payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
        for about in [Some(&payload), payload.get("ref")].into_iter().flatten() {
            if let (Some(concept), Some(match_key)) = (
                about.get("concept").and_then(Value::as_str),
                about.get("match_key").and_then(Value::as_str),
            ) {
                add_ref(json!(format!("ctx:{concept}:{match_key}")));
            }
        }
        if let Ok(Value::Array(named)) = serde_json::from_str::<Value>(&row.people_json) {
            for person in named {
                let Some(person_id) = person.get("person_id").and_then(Value::as_str) else {
                    continue;
                };
                if people.len() < 12 && !people.iter().any(|known| known["person_id"] == person_id)
                {
                    people.push(json!({ "person_id": person_id, "name": person.get("name") }));
                }
            }
        }
    }
    Ok((
        Value::Array(refs).to_string(),
        Value::Array(people).to_string(),
    ))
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
    let actions = actions_json(&proposal.actions);
    let expires_at = expiry(
        &proposal.kind,
        &proposal.urgency,
        &signal_expiries(db, user_id, signal_ids).await?,
        Utc::now(),
    )
    .map(crate::services::timestamps::to_rfc3339_utc);
    let (refs_json, people_json) = about(db, user_id, signal_ids).await?;
    let from = crate::activity::origins::of_signals(db, user_id, signal_ids).await?;
    let signal_ids = serde_json::to_string(signal_ids)?;
    sqlx::query!(
        "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                            decision, decision_note, signal_ids, run_id, actions_json, expires_at,
                            refs_json, people_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
        run_id,
        actions,
        expires_at,
        refs_json,
        people_json
    )
    .execute(db)
    .await?;
    // Where its text came from: what it was made from, and what the look
    // that made it was shown.
    {
        use crate::activity::origins;
        origins::tag(db, user_id, origins::CARD, &id, &from).await?;
        if let Some(run_id) = run_id {
            origins::inherit(db, user_id, (origins::RUN, run_id), (origins::CARD, &id)).await?;
        }
    }
    // Where everything it came from can say whether the person has dealt
    // with it themselves, core asks now and then.
    crate::proactive::settling::plan_first_check(
        db,
        user_id,
        &id,
        &proposal.kind,
        &signal_ids,
        Utc::now(),
    )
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
    let actions = actions_json(&proposal.actions);
    sqlx::query!(
        "UPDATE cards SET title = ?, body_md = ?, why = ?, importance = MAX(importance, ?),
                          actions_json = ?
         WHERE id = ? AND user_id = ?",
        proposal.title,
        proposal.body_md,
        proposal.why,
        proposal.importance,
        actions,
        card_id,
        user_id
    )
    .execute(db)
    .await?;
    get(db, user_id, card_id).await
}

/// States in which a card is still in front of the user.
pub const OPEN_STATES: &[&str] = &["pending", "delivered", "seen", "opened"];

/// How many things are in front of the user under "For you": the number on
/// the app's icon. Counted the way the app shows them, so the number never
/// stands for something that cannot be seen or acted on any more:
///
/// - cards that are open and not past the moment they leave at, whether or
///   not the sweep has closed them yet, and
/// - questions a conversation waits on (asked there, not on a card, by a
///   run somebody started), until they are answered or run out.
pub async fn count_waiting(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<i64> {
    let now = crate::services::timestamps::to_rfc3339_utc(now);
    let cards = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM cards
         WHERE user_id = ? AND status IN ('pending', 'delivered', 'seen', 'opened')
           AND (expires_at IS NULL OR expires_at > ?)",
        user_id,
        now
    )
    .fetch_one(db)
    .await?;
    let questions = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM approvals
         WHERE user_id = ? AND status = 'pending' AND mode <> 'proactive'
           AND card_id IS NULL AND expires_at > ?",
        user_id,
        now
    )
    .fetch_one(db)
    .await?;
    Ok(cards + questions)
}

/// The matter a card is about, as its run named it.
pub async fn topic_key(db: &SqlitePool, card_id: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar!("SELECT topic_key FROM cards WHERE id = ?", card_id)
            .fetch_optional(db)
            .await?,
    )
}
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
                  actions_json, created_at, delivered_at, seen_at, feedback, deliver_after,
                  expires_at, put_away_by, put_away_because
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

/// Put a card away until `until`. Only a card that is still in front of the
/// user can be snoozed. Returns the card and whether it changed.
pub async fn snooze(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    until: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(Card, bool)>> {
    let until = crate::services::timestamps::to_rfc3339_utc(until);
    let open = serde_json::to_string(OPEN_STATES)?;
    let changed = sqlx::query!(
        "UPDATE cards SET status = 'snoozed', deliver_after = ?,
                          seen_at = COALESCE(seen_at, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         WHERE id = ? AND user_id = ? AND status IN (SELECT value FROM json_each(?))",
        until,
        card_id,
        user_id,
        open
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    Ok(get(db, user_id, card_id).await?.map(|card| (card, changed)))
}

/// Bring back the cards whose snooze is over. Each comes back once — and
/// stays until the user has dealt with it: they asked to see it again.
pub async fn wake_snoozed(
    db: &SqlitePool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(String, Card)>> {
    let now = crate::services::timestamps::to_rfc3339_utc(now);
    let due = sqlx::query!(
        r#"SELECT id as "id!", user_id FROM cards
           WHERE status = 'snoozed' AND deliver_after IS NOT NULL AND deliver_after <= ?
           ORDER BY deliver_after LIMIT 100"#,
        now
    )
    .fetch_all(db)
    .await?;
    let mut woken = Vec::new();
    for row in due {
        let claimed = sqlx::query!(
            "UPDATE cards SET status = 'pending', deliver_after = NULL, expires_at = NULL
             WHERE id = ? AND status = 'snoozed'",
            row.id
        )
        .execute(db)
        .await?
        .rows_affected();
        if claimed == 0 {
            continue;
        }
        if let Some(card) = get(db, &row.user_id, &row.id).await? {
            woken.push((row.user_id, card));
        }
    }
    Ok(woken)
}

/// A card whose time has passed.
#[derive(Debug, Clone)]
pub struct Expired {
    pub user_id: String,
    pub card: Card,
    /// The user never looked at it.
    pub unseen: bool,
}

/// Close the cards that are still in front of their user after the moment
/// they stopped being of use. A card that was put away is left alone: it
/// comes back when the user asked for it. Each card expires once.
pub async fn expire_due(db: &SqlitePool, now: DateTime<Utc>) -> Result<Vec<Expired>> {
    let now = crate::services::timestamps::to_rfc3339_utc(now);
    let open = serde_json::to_string(OPEN_STATES)?;
    let due = sqlx::query!(
        r#"SELECT id as "id!", user_id, seen_at FROM cards
           WHERE expires_at IS NOT NULL AND expires_at <= ?
             AND status IN (SELECT value FROM json_each(?))
           ORDER BY expires_at"#,
        now,
        open
    )
    .fetch_all(db)
    .await?;
    let mut expired = Vec::new();
    for row in due {
        let claimed = sqlx::query!(
            "UPDATE cards SET status = 'expired'
             WHERE id = ? AND status IN (SELECT value FROM json_each(?))",
            row.id,
            open
        )
        .execute(db)
        .await?
        .rows_affected();
        if claimed == 0 {
            continue;
        }
        if let Some(card) = get(db, &row.user_id, &row.id).await? {
            expired.push(Expired {
                user_id: row.user_id,
                unseen: card.seen_at.is_none() && row.seen_at.is_none(),
                card,
            });
        }
    }
    Ok(expired)
}

pub const FEEDBACK: &[&str] = &["useful", "not_useful", "less_like_this", "more_like_this"];

/// Store what the user thinks of a card. Returns the card and what the
/// feedback was before; `None` when the card is not the caller's.
pub async fn set_feedback(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    feedback: &str,
) -> Result<Option<(Card, Option<String>)>> {
    let Some(before) = get(db, user_id, card_id).await? else {
        return Ok(None);
    };
    sqlx::query!(
        "UPDATE cards SET feedback = ?, feedback_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ? AND user_id = ?",
        feedback,
        card_id,
        user_id
    )
    .execute(db)
    .await?;
    Ok(get(db, user_id, card_id)
        .await?
        .map(|card| (card, before.feedback)))
}

/// The user used one of the card's actions. A card is acted on once: `false`
/// when it is no longer in front of the user.
pub async fn mark_acted(db: &SqlitePool, user_id: &str, card_id: &str) -> Result<bool> {
    let open = serde_json::to_string(OPEN_STATES)?;
    Ok(sqlx::query!(
        "UPDATE cards SET status = 'acted', acted_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                          seen_at = COALESCE(seen_at, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         WHERE id = ? AND user_id = ? AND status IN (SELECT value FROM json_each(?))",
        card_id,
        user_id,
        open
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// The person brought the card back after the Selu had put it away for
/// this reason: it is not put away for it again.
pub async fn kept_after(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    because: crate::proactive::settling::Because,
) -> Result<bool> {
    let code = because.code();
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM cards, json_each(cards.put_away_kept) kept
           WHERE cards.id = ? AND cards.user_id = ? AND kept.value = ?"#,
        card_id,
        user_id,
        code
    )
    .fetch_one(db)
    .await?
        > 0)
}

/// The Selu puts a card away because what it needed is dealt with. The
/// state is the one a person's "done" uses; the card remembers who did it,
/// why, and the state it was in, so it can be brought back as it was. Only
/// a card still in front of the person, and never for a reason they took
/// back before. `None` when nothing changed.
pub async fn put_away(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    because: crate::proactive::settling::Because,
) -> Result<Option<Card>> {
    let open = serde_json::to_string(OPEN_STATES)?;
    let code = because.code();
    let changed = sqlx::query!(
        "UPDATE cards SET put_away_from = status, status = 'dismissed', put_away_by = 'selu',
                          put_away_because = ?, dealt_check_at = NULL,
                          seen_at = COALESCE(seen_at, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
         WHERE id = ? AND user_id = ? AND status IN (SELECT value FROM json_each(?))
           AND NOT EXISTS (SELECT 1 FROM json_each(cards.put_away_kept) kept WHERE kept.value = ?)",
        code,
        card_id,
        user_id,
        open,
        code
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    if !changed {
        return Ok(None);
    }
    get(db, user_id, card_id).await
}

/// The person takes back that the Selu put a card away: it is in front of
/// them again in the state it was in, and the reason is kept so the Selu
/// does not put it away for it a second time. Returns the card and the
/// reason; `None` when the card is not one the Selu put away (any more).
pub async fn bring_back(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
) -> Result<Option<(Card, Option<crate::proactive::settling::Because>)>> {
    let Some(because) = sqlx::query_scalar!(
        "SELECT put_away_because FROM cards
         WHERE id = ? AND user_id = ? AND status = 'dismissed' AND put_away_by = 'selu'",
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };
    let code = because.unwrap_or_default();
    let changed = sqlx::query!(
        "UPDATE cards SET status = COALESCE(put_away_from, 'opened'),
                          put_away_kept = json_insert(put_away_kept, '$[#]', ?),
                          put_away_by = NULL, put_away_because = NULL, put_away_from = NULL,
                          dealt_check_at = NULL
         WHERE id = ? AND user_id = ? AND status = 'dismissed' AND put_away_by = 'selu'",
        code,
        card_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    if !changed {
        return Ok(None);
    }
    Ok(get(db, user_id, card_id)
        .await?
        .map(|card| (card, crate::proactive::settling::Because::parse(&code))))
}

/// The reason the Selu put this card away itself, when it did.
pub async fn put_away_by_the_selu(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
) -> Result<Option<crate::proactive::settling::Because>> {
    Ok(sqlx::query_scalar!(
        "SELECT put_away_because FROM cards
         WHERE id = ? AND user_id = ? AND status = 'dismissed' AND put_away_by = 'selu'",
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    .flatten()
    .and_then(|code| crate::proactive::settling::Because::parse(&code)))
}

/// A card a rule of the user asked for that was kept without a
/// notification and is in no summary yet.
pub struct HeldUnderRule {
    pub user_id: String,
    pub card_id: String,
    pub created_at: String,
}

pub async fn held_under_rules(db: &SqlitePool) -> Result<Vec<HeldUnderRule>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", user_id, created_at FROM cards
           WHERE rule_id IS NOT NULL AND decision = 'digest' AND status = 'pending'
             AND digest_card_id IS NULL AND kind <> 'briefing'
           ORDER BY created_at LIMIT 200"#
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| HeldUnderRule {
            user_id: row.user_id,
            card_id: row.id,
            created_at: row.created_at,
        })
        .collect())
}

/// A card that was kept is told after all. `None`: it is no longer waiting
/// (seen, in a summary, gone).
pub async fn release_held(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    note: &str,
) -> Result<Option<Card>> {
    let released = sqlx::query!(
        "UPDATE cards SET decision = 'notify', decision_note = ?
         WHERE id = ? AND user_id = ? AND decision = 'digest' AND status = 'pending'
           AND digest_card_id IS NULL",
        note,
        card_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected();
    if released == 0 {
        return Ok(None);
    }
    get(db, user_id, card_id).await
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
            actions: Vec::new(),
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

    /// The number on the app's icon: only what can still be seen and acted on.
    #[tokio::test]
    async fn the_count_is_what_waits_under_for_you_and_nothing_that_is_gone() {
        use crate::permissions::approvals::{self, Mode, NewApproval};
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let now = Utc::now();
        let count = |at: DateTime<Utc>| {
            let (db, user) = (db.clone(), user.clone());
            async move { count_waiting(&db, &user, at).await.unwrap() }
        };
        assert_eq!(count(now).await, 0);

        let mut ids = Vec::new();
        for title in ["Stays", "Ran out", "Dismissed", "Acted on", "Put away"] {
            let card = insert(&db, &user, &proposal(title), "notify", None, None, &[])
                .await
                .unwrap();
            ids.push(card.id);
        }
        assert_eq!(count(now).await, 5);

        // Past its moment, and the sweep has not closed it yet: it is not
        // under "For you" on any screen, so it is not counted either.
        let past = crate::services::timestamps::to_rfc3339_utc(now - Duration::minutes(5));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(&past)
            .bind(&ids[1])
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(count(now).await, 4);
        // One that leaves later still counts until then.
        let later = crate::services::timestamps::to_rfc3339_utc(now + Duration::hours(1));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE id = ?")
            .bind(&later)
            .bind(&ids[0])
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(count(now).await, 4);
        assert_eq!(count(now + Duration::hours(2)).await, 3);

        set_state(&db, &user, &ids[2], UserState::Dismissed)
            .await
            .unwrap();
        assert!(mark_acted(&db, &user, &ids[3]).await.unwrap());
        snooze(&db, &user, &ids[4], now + Duration::hours(1))
            .await
            .unwrap();
        assert_eq!(count(now).await, 1);

        // A question a conversation waits on is under "For you" too …
        let args = json!({});
        let ask = |mode: Mode, card: bool| {
            let (db, user, args) = (db.clone(), user.clone(), args.clone());
            async move {
                let asked = approvals::create(
                    &db,
                    &NewApproval {
                        user_id: &user,
                        run_id: Some("run-1"),
                        thread_id: Some("thread-1"),
                        pipe_id: None,
                        mode,
                        capability_id: "fixture-cap",
                        tool_name: "send_it",
                        call_name: "fixture-cap__send_it",
                        args: &args,
                        tool_label: "Send it",
                        summary: "Send the offer to Anna",
                        risk: "external",
                    },
                    now,
                )
                .await
                .unwrap();
                if card {
                    approvals::attach_card(&db, std::slice::from_ref(&asked.id), "card-x")
                        .await
                        .unwrap();
                }
                asked
            }
        };
        let waits = ask(Mode::Chat, false).await;
        let answered = ask(Mode::Chat, false).await;
        assert_eq!(count(now).await, 3);
        // … one on a card is counted with its card, and what the Selu asks
        // on its own before its card exists is not shown anywhere yet.
        ask(Mode::Chat, true).await;
        ask(Mode::Proactive, false).await;
        assert_eq!(count(now).await, 3);
        // Answered, or run out without the sweep having noticed: gone.
        approvals::settle(&db, &user, &answered.id, true, "app", now)
            .await
            .unwrap();
        assert_eq!(count(now).await, 2);
        let run_out = crate::services::timestamps::parse_utc(&waits.expires_at).unwrap();
        assert_eq!(count(run_out + Duration::seconds(1)).await, 0);

        // Nobody else's.
        let stranger = fixtures::seed_user(&db).await;
        assert_eq!(count_waiting(&db, &stranger, now).await.unwrap(), 0);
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

    fn at(text: &str) -> DateTime<Utc> {
        crate::services::timestamps::parse_utc(text).unwrap()
    }

    #[test]
    fn a_card_lasts_as_long_as_what_it_is_about_or_for_its_urgency() {
        let now = at("2026-12-14T08:00:00Z");
        let nine = at("2026-12-14T09:00:00Z");
        let ten = at("2026-12-14T10:00:00Z");
        // For right now, and everything it came from says until when.
        assert_eq!(expiry("heads_up", "now", &[Some(nine)], now), Some(nine));
        assert_eq!(
            expiry("heads_up", "now", &[Some(ten), Some(nine)], now),
            Some(ten)
        );
        // One of them does not say: the card may be about that one.
        assert_eq!(
            expiry("heads_up", "now", &[Some(nine), None], now),
            Some(now + Duration::hours(24))
        );
        // Already over when the card is made: the lifetime of its urgency.
        assert_eq!(
            expiry("heads_up", "now", &[Some(now - Duration::minutes(1))], now),
            Some(now + Duration::hours(24))
        );
        // Not for right now: how long a look is worth says nothing about it.
        assert_eq!(
            expiry("suggestion", "today", &[Some(nine)], now),
            Some(now + Duration::hours(48))
        );
        assert_eq!(
            expiry("done", "whenever", &[], now),
            Some(now + Duration::days(7))
        );
        // What waits for an answer waits.
        assert_eq!(expiry("question", "now", &[Some(nine)], now), None);
        assert_eq!(expiry("approval", "today", &[], now), None);
    }

    async fn signal_until(db: &SqlitePool, user: &str, id: &str, expires_at: Option<&str>) {
        sqlx::query(
            "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                                  occurred_at, expires_at)
             VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, 'An entry', '{}',
                     '2026-01-01T00:00:00.000Z', ?)",
        )
        .bind(id)
        .bind(user)
        .bind(id)
        .bind(expires_at)
        .execute(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_new_card_takes_its_expiry_from_its_signals() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        // Whatever the provider wrote, the card stores the one format.
        signal_until(&db, &user, "s1", Some("2999-01-01T09:00:00+01:00")).await;
        signal_until(&db, &user, "s2", None).await;
        let about_one = insert(
            &db,
            &user,
            &proposal("Starts soon"),
            "notify",
            None,
            Some("run"),
            &["s1".into()],
        )
        .await
        .unwrap();
        assert_eq!(
            about_one.expires_at.as_deref(),
            Some("2999-01-01T08:00:00.000Z")
        );
        let about_both = insert(
            &db,
            &user,
            &proposal("Two things"),
            "notify",
            None,
            Some("run"),
            &["s1".into(), "s2".into()],
        )
        .await
        .unwrap();
        let default = at(about_both.expires_at.as_deref().unwrap());
        assert!(default < Utc::now() + Duration::hours(25));
        let mut question = proposal("Shall I?");
        question.kind = "question".into();
        let question = insert(&db, &user, &question, "ask", None, None, &["s1".into()])
            .await
            .unwrap();
        assert_eq!(question.expires_at, None);
    }

    #[tokio::test]
    async fn cards_expire_once_and_only_while_in_front_of_the_user() {
        let db = fixtures::test_db().await;
        let user = fixtures::seed_user(&db).await;
        let mut ids = Vec::new();
        for title in ["Unseen", "Seen", "Dismissed", "Put away", "Not yet"] {
            let card = insert(&db, &user, &proposal(title), "notify", None, None, &[])
                .await
                .unwrap();
            ids.push(card.id);
        }
        let now = Utc::now();
        let past = crate::services::timestamps::to_rfc3339_utc(now - Duration::minutes(5));
        sqlx::query("UPDATE cards SET expires_at = ? WHERE title <> 'Not yet'")
            .bind(&past)
            .execute(&db)
            .await
            .unwrap();
        set_state(&db, &user, &ids[1], UserState::Seen)
            .await
            .unwrap();
        set_state(&db, &user, &ids[2], UserState::Dismissed)
            .await
            .unwrap();
        snooze(&db, &user, &ids[3], now + Duration::hours(1))
            .await
            .unwrap();

        let mut expired: Vec<(String, bool, String)> = expire_due(&db, now)
            .await
            .unwrap()
            .into_iter()
            .map(|expired| (expired.card.title, expired.unseen, expired.card.status))
            .collect();
        expired.sort();
        assert_eq!(
            expired,
            vec![
                ("Seen".to_string(), false, "expired".to_string()),
                ("Unseen".to_string(), true, "expired".to_string()),
            ]
        );
        assert!(expire_due(&db, now).await.unwrap().is_empty());
        // Gone from what is in front of the user; the rest is as it was.
        let open: Vec<String> = list(&db, &user, OPEN_STATES, 50)
            .await
            .unwrap()
            .into_iter()
            .map(|card| card.title)
            .collect();
        assert_eq!(open, vec!["Not yet"]);
        // Nothing can be done to an expired card any more.
        let (still, changed) = set_state(&db, &user, &ids[0], UserState::Opened)
            .await
            .unwrap()
            .unwrap();
        assert!(!changed);
        assert_eq!(still.status, "expired");

        // A card that was put away comes back and then stays.
        let woken = wake_snoozed(&db, now + Duration::hours(2)).await.unwrap();
        assert_eq!(woken.len(), 1);
        assert_eq!(woken[0].1.expires_at, None);
        assert!(
            expire_due(&db, now + Duration::days(400))
                .await
                .unwrap()
                .iter()
                .all(|expired| expired.card.title == "Not yet")
        );
    }
}
