//! Where a text came from.
//!
//! A card, an entry of "What I did" and a question quote what a skill or a
//! phone reported. The items themselves are gone after a while, and then
//! nothing leads back from the text to where it came from — so it is
//! written down when the text is: one row per provider it rests on.
//!
//! Two things follow from a row (see `retention`): the text is kept only
//! as long as items are, and it goes at once when the person parts with
//! the skill it came from.

use anyhow::Result;
use sqlx::SqlitePool;

pub const CARD: &str = "card";
pub const ACTIVITY: &str = "activity";
pub const APPROVAL: &str = "approval";
/// A look the Selu takes: everything it writes rests on what it was shown.
pub const RUN: &str = "run";

/// The provider a tool belongs to: a skill's capability, or — for what a
/// device does — the provider the call already names.
pub fn of_capability(capability_id: &str) -> String {
    if capability_id.contains(':') {
        capability_id.to_string()
    } else {
        format!("skill:{capability_id}")
    }
}

/// Write down that a row rests on these providers.
pub async fn tag(
    db: &SqlitePool,
    user_id: &str,
    what: &str,
    row_id: &str,
    provider_ids: &[String],
) -> Result<()> {
    for provider_id in provider_ids {
        sqlx::query!(
            "INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
             VALUES (?, ?, ?, ?)",
            user_id,
            what,
            row_id,
            provider_id
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

/// A row rests on whatever another one rests on.
pub async fn inherit(
    db: &SqlitePool,
    user_id: &str,
    (from_what, from_id): (&str, &str),
    (what, row_id): (&str, &str),
) -> Result<()> {
    sqlx::query!(
        "INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
         SELECT user_id, ?1, ?2, provider_id FROM content_origins
         WHERE user_id = ?3 AND what = ?4 AND row_id = ?5",
        what,
        row_id,
        user_id,
        from_what,
        from_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The providers a set of signals rests on: whoever reported them, and —
/// for what core reports itself about something that went before (what
/// became of a question, of a command) — what that rested on.
pub async fn of_signals(
    db: &SqlitePool,
    user_id: &str,
    signal_ids: &[String],
) -> Result<Vec<String>> {
    if signal_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(signal_ids)?;
    let mut found: Vec<String> = sqlx::query_scalar!(
        r#"SELECT DISTINCT g.provider_id as "provider_id!" FROM signals g
           WHERE g.user_id = ?1 AND g.id IN (SELECT value FROM json_each(?2))"#,
        user_id,
        ids
    )
    .fetch_all(db)
    .await?;
    let earlier: Vec<String> = sqlx::query_scalar!(
        r#"SELECT DISTINCT o.provider_id as "provider_id!" FROM signals g
           JOIN content_origins o ON o.user_id = g.user_id AND (
                (o.what = 'card' AND o.row_id = json_extract(g.payload_json, '$.card_id'))
             OR (o.what = 'run' AND o.row_id = json_extract(g.payload_json, '$.asked_in_run'))
             OR (o.what = 'run' AND o.row_id = (
                    SELECT c.run_id FROM device_commands c
                    WHERE c.id = json_extract(g.payload_json, '$.command_id'))))
           WHERE g.user_id = ?1 AND g.id IN (SELECT value FROM json_each(?2))"#,
        user_id,
        ids
    )
    .fetch_all(db)
    .await?;
    for provider_id in earlier {
        if !found.contains(&provider_id) {
            found.push(provider_id);
        }
    }
    Ok(found)
}

/// A look begins: what it is shown is what everything it writes rests on.
pub async fn note_run(
    db: &SqlitePool,
    user_id: &str,
    run_id: &str,
    signal_ids: &[String],
) -> Result<()> {
    let providers = of_signals(db, user_id, signal_ids).await?;
    tag(db, user_id, RUN, run_id, &providers).await
}
