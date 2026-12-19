//! "Just do it" for one recipient.
//!
//! A tool that reaches someone can say whom (`recipient` in its manifest).
//! For such a tool the trust the person gives is not for the tool as a
//! whole — "send messages without asking" — but for the tool and one
//! recipient: after the third yes to the same action for the same
//! recipient, core asks once whether to just do it for them from now on.
//! A yes is an allowance for exactly that pair. Everyone else is asked
//! about as before.
//!
//! This is the only way such a tool runs without a question. Whatever is
//! set for the tool as a whole — the person's level of independence, a
//! policy of Allow by them or by the administrator — it asks until the
//! allowance for the recipient exists (`agents::engine`).
//!
//! Recipients a skill marks as never eligible (a group, a list) — by a
//! pattern in its manifest, or in the answer of a call — are never asked
//! about here and never allowed: a call that reaches them is a question
//! every time.
//!
//! What this does not touch: a tool somebody blocked stays blocked, an
//! administrator's choice that everybody is asked stands, and a look the
//! Selu takes on its own that has read outside content still asks for
//! everything that is not read-only — an allowance here changes nothing
//! about that.

use anyhow::Result;
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::activity::{self, NewEntry};
use crate::permissions::approvals::{self, Approval};
use crate::permissions::tool_policy::EARNED_AFTER_APPROVALS;
use crate::proactive::cards::Proposal;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The topic of the card that asks, followed by the offer's id.
pub const TOPIC: &str = "trust-for:";

/// The risk classes "just do it" can be earned for per recipient: what
/// changes something that can be put right, and what reaches someone.
/// Never what cannot be undone.
fn can_be_earned(risk: &str) -> bool {
    matches!(risk, "write" | "external")
}

/// Whether the person said "just do it" for this tool and this recipient.
pub async fn is_trusted(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    recipient_key: &str,
) -> Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM recipient_trust
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND recipient_key = ?
             AND answer = 'yes'"#,
        user_id,
        capability_id,
        tool_name,
        recipient_key
    )
    .fetch_one(db)
    .await?
        > 0)
}

/// The user said yes to a call that reaches someone. When that was the
/// third yes to the same action for the same recipient, ask once whether to
/// just do it for them from now on. Returns whether the question was asked.
pub async fn offer(state: &AppState, user_id: &str, approval: &Approval) -> Result<bool> {
    let db = &state.db;
    let Some(recipient) = &approval.notes.recipient else {
        return Ok(false);
    };
    // Never for a group, never for what cannot be undone, and never for
    // someone the person could not tell by name.
    let (false, true, Some(name)) = (
        recipient.never,
        can_be_earned(&approval.risk),
        recipient.name.as_deref(),
    ) else {
        return Ok(false);
    };
    let (capability_id, tool_name, key) =
        (&approval.capability_id, &approval.tool_name, &recipient.key);
    // What the skill itself called them the last time it reached them
    // comes before the Selu's own wording of this call.
    let confirmed =
        approvals::confirmed_recipient_name(db, user_id, capability_id, tool_name, key).await?;
    let name = confirmed.as_deref().unwrap_or(name);
    let existing = sqlx::query!(
        r#"SELECT id as "id!", answer, answered_at FROM recipient_trust
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND recipient_key = ?"#,
        user_id,
        capability_id,
        tool_name,
        key
    )
    .fetch_optional(db)
    .await?;
    let (id, since) = match &existing {
        None => (Uuid::new_v4().to_string(), None),
        // Taken back at some point: earned again by as many further yeses.
        Some(row) if row.answer.as_deref() == Some("withdrawn") => {
            (row.id.clone(), row.answered_at.clone())
        }
        // Asked already, whatever the answer was.
        Some(_) => return Ok(false),
    };
    let times =
        approvals::times_approved_for(db, user_id, capability_id, tool_name, key, since.as_deref())
            .await?;
    if times < EARNED_AFTER_APPROVALS {
        return Ok(false);
    }
    // Once per action and recipient: the row is the memory of having asked.
    let asked = sqlx::query!(
        "INSERT INTO recipient_trust (id, user_id, capability_id, tool_name, recipient_key, recipient_name)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT (user_id, capability_id, tool_name, recipient_key) DO UPDATE SET
            answer = NULL, answered_at = NULL, card_id = NULL, recipient_name = excluded.recipient_name
         WHERE recipient_trust.answer = 'withdrawn'",
        id,
        user_id,
        capability_id,
        tool_name,
        key,
        name
    )
    .execute(db)
    .await?
    .rows_affected();
    if asked == 0 {
        return Ok(false);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let t = |key: &str| crate::i18n::t(&language, key).to_string();
    let fill = |text: String| {
        text.replace("{what}", approval.tool_label.trim())
            .replace("{name}", name)
            .replace("{times}", &times.to_string())
    };
    let proposal = Proposal {
        kind: "question".to_string(),
        title: fill(t("trust.recipient_title")),
        body_md: fill(t("trust.recipient_body")),
        why: t("trust.offer_why"),
        topic_key: format!("{TOPIC}{id}"),
        importance: 40,
        urgency: "whenever".to_string(),
        actions: Vec::new(),
    };
    let card = crate::proactive::learning::ask(
        state,
        user_id,
        &proposal,
        &[("yes", t("trust.offer_yes")), ("no", t("trust.offer_no"))],
    )
    .await?;
    // The question names someone the skill reaches: it goes with the skill.
    let from = crate::activity::origins::of_capability(capability_id);
    crate::activity::origins::tag(
        db,
        user_id,
        crate::activity::origins::CARD,
        &card.id,
        std::slice::from_ref(&from),
    )
    .await?;
    sqlx::query!(
        "UPDATE recipient_trust SET card_id = ? WHERE id = ?",
        card.id,
        id
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// The user answered "shall I just do it for them from now on?". Returns
/// `false` when the card asked no such question.
pub async fn answered(
    state: &AppState,
    user_id: &str,
    card_topic: &str,
    answer: &str,
) -> Result<bool> {
    let Some(offer_id) = card_topic.strip_prefix(TOPIC) else {
        return Ok(false);
    };
    let db = &state.db;
    let yes = answer == "yes";
    let stored = if yes { "yes" } else { "no" };
    let now = to_rfc3339_utc(Utc::now());
    let settled = sqlx::query!(
        "UPDATE recipient_trust SET answer = ?, answered_at = ?
         WHERE id = ? AND user_id = ? AND answer IS NULL",
        stored,
        now,
        offer_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        == 1;
    if settled && yes {
        let language = crate::i18n::user_language(db, user_id).await;
        let said: Option<String> = sqlx::query_scalar!(
            "SELECT body_md FROM cards WHERE user_id = ? AND topic_key = ?",
            user_id,
            card_topic
        )
        .fetch_optional(db)
        .await?;
        let summary = crate::i18n::t(&language, "trust.activity_yes").to_string();
        let from = sqlx::query_scalar!(
            "SELECT capability_id FROM recipient_trust WHERE id = ? AND user_id = ?",
            offer_id,
            user_id
        )
        .fetch_optional(db)
        .await?
        .map(|capability_id| crate::activity::origins::of_capability(&capability_id));
        activity::record_or_log(
            state,
            user_id,
            &NewEntry {
                kind: "learned",
                summary: &summary,
                why: said.as_deref(),
                from: from.as_deref(),
                ..Default::default()
            },
        )
        .await;
    }
    Ok(true)
}

/// The skill itself said, after a call ran, that "just do it" can never be
/// offered for this recipient: a question that waits is taken back, an
/// allowance that was given ends, and it is written down — so that it is
/// never asked about, however often the person says yes, for as long as
/// the link it was said under lasts.
pub async fn never_for(
    state: &AppState,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    recipient_key: &str,
) -> Result<()> {
    let db = &state.db;
    let now = to_rfc3339_utc(Utc::now());
    let id = Uuid::new_v4().to_string();
    // The card of a question that waited, or of an allowance that stood.
    let rows = sqlx::query!(
        r#"SELECT card_id FROM recipient_trust
           WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND recipient_key = ?
             AND (answer IS NULL OR answer = 'yes')"#,
        user_id,
        capability_id,
        tool_name,
        recipient_key
    )
    .fetch_all(db)
    .await?;
    sqlx::query!(
        "INSERT INTO recipient_trust (id, user_id, capability_id, tool_name, recipient_key, answer, answered_at)
         VALUES (?, ?, ?, ?, ?, 'never', ?)
         ON CONFLICT (user_id, capability_id, tool_name, recipient_key) DO UPDATE SET
            answer = 'never', answered_at = excluded.answered_at",
        id,
        user_id,
        capability_id,
        tool_name,
        recipient_key,
        now
    )
    .execute(db)
    .await?;
    for row in rows {
        let Some(card_id) = row.card_id else {
            continue;
        };
        if crate::proactive::cards::mark_acted(db, user_id, &card_id).await? {
            if let Some(card) = crate::proactive::cards::get(db, user_id, &card_id).await? {
                crate::notifications::outbox::publish_card(state, user_id, "card.updated", &card)
                    .await;
            }
        }
    }
    Ok(())
}

/// The skill said what it knows a recipient by: that is the name the
/// person reads where their allowance for them is listed.
pub async fn known_as(
    state: &AppState,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    recipient_key: &str,
    name: &str,
) -> Result<()> {
    sqlx::query!(
        "UPDATE recipient_trust SET recipient_name = ?1
         WHERE user_id = ?2 AND capability_id = ?3 AND tool_name = ?4 AND recipient_key = ?5
           AND recipient_name IS NOT ?1",
        name,
        user_id,
        capability_id,
        tool_name,
        recipient_key
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

/// One "just do it for them" that is in effect.
pub struct Standing {
    pub id: String,
    pub capability_id: String,
    pub tool_name: String,
    pub recipient_key: String,
    pub recipient_name: Option<String>,
    pub label: Option<String>,
    pub since: String,
}

/// The person's allowances for single recipients, newest first.
pub async fn standing(db: &SqlitePool, user_id: &str) -> Result<Vec<Standing>> {
    let rows = sqlx::query!(
        r#"SELECT o.id as "id!", o.capability_id, o.tool_name, o.recipient_key, o.recipient_name,
                  o.answered_at,
                  (SELECT a.tool_label FROM approvals a
                   WHERE a.user_id = o.user_id AND a.capability_id = o.capability_id
                     AND a.tool_name = o.tool_name
                   ORDER BY a.created_at DESC, a.id DESC LIMIT 1) as "label?: String"
           FROM recipient_trust o
           WHERE o.user_id = ? AND o.answer = 'yes'
           ORDER BY o.answered_at DESC, o.id"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Standing {
            id: row.id,
            capability_id: row.capability_id,
            tool_name: row.tool_name,
            recipient_key: row.recipient_key,
            recipient_name: row.recipient_name,
            label: row.label,
            since: row.answered_at.unwrap_or_default(),
        })
        .collect())
}

/// The link the allowances were given under is gone — the person
/// disconnected, lost the skill, or linked another account: whom a key
/// stands for may no longer be who it was. Everything given, asked or
/// declined for this capability ends, a question that waits is put away,
/// and "just do it" is earned again from here. Returns how many rows that
/// were.
pub async fn forget(state: &AppState, user_id: &str, capability_id: &str) -> Result<u64> {
    let db = &state.db;
    let now = to_rfc3339_utc(Utc::now());
    let rows = sqlx::query!(
        "UPDATE recipient_trust SET answer = 'withdrawn', answered_at = ?
         WHERE user_id = ? AND capability_id = ?
         RETURNING card_id",
        now,
        user_id,
        capability_id
    )
    .fetch_all(db)
    .await?;
    let ended = rows.len() as u64;
    for row in rows {
        let Some(card_id) = row.card_id else {
            continue;
        };
        if let Some((card, changed)) = crate::proactive::cards::set_state(
            db,
            user_id,
            &card_id,
            crate::proactive::cards::UserState::Dismissed,
        )
        .await?
            && changed
        {
            crate::notifications::outbox::publish_card(state, user_id, "card.updated", &card).await;
        }
    }
    Ok(ended)
}

/// Take one back: from the next time on the Selu asks again for that
/// recipient. Returns `false` when the person has no such allowance.
pub async fn withdraw(state: &AppState, user_id: &str, id: &str) -> Result<bool> {
    let db = &state.db;
    let now = to_rfc3339_utc(Utc::now());
    let Some(row) = sqlx::query!(
        "UPDATE recipient_trust SET answer = 'withdrawn', answered_at = ?
         WHERE id = ? AND user_id = ? AND answer = 'yes'
         RETURNING recipient_name, capability_id",
        now,
        id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(false);
    };
    let language = crate::i18n::user_language(db, user_id).await;
    let summary = crate::i18n::t(&language, "trust.activity_withdrawn").to_string();
    let from = crate::activity::origins::of_capability(&row.capability_id);
    activity::record_or_log(
        state,
        user_id,
        &NewEntry {
            kind: "learned",
            summary: &summary,
            why: row.recipient_name.as_deref(),
            from: Some(&from),
            ..Default::default()
        },
    )
    .await;
    Ok(true)
}
