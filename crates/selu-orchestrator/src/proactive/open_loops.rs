//! Open loops: what is pending between the user and their Selu — something
//! they wait for, something they promised, something to be reminded of,
//! something the Selu said it would check.
//!
//! Loops are written three ways: by the Selu with a tool, by core when a
//! wake-up is planned, and by a short pass over each chat exchange that
//! notices what the Selu did not write down itself. That pass runs after
//! chat turns only — never after a proactive run, whose "conversation" is
//! text from the user's sources.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::llm::provider::{ChatMessage, LlmProvider, LlmResponse};
use crate::proactive::context_store::local_time;
use crate::proactive::user_time_zone;
use crate::services::timestamps::to_rfc3339_utc;

pub const LOOP_KINDS: &[&str] = &[
    "reminder",
    "follow_up",
    "waiting_on",
    "watch",
    "question",
    "commitment",
];
/// How many open loops a user's picture ever shows a model.
pub const MAX_LISTED: i64 = 30;

/// A loop to open.
#[derive(Debug, Clone, Default)]
pub struct NewLoop {
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
    /// Names of the people it is about or who are awaited.
    pub people: Vec<String>,
    pub refs: Vec<String>,
    /// A few words recall can find the loop by later.
    pub keywords: Option<String>,
    pub due: Option<DateTime<Utc>>,
    /// Where it came from: `{message_id}`, `{signal_id}`, `{card_id}` or `{thread_id}`.
    pub origin: Option<Value>,
    /// `user` or `selu`.
    pub created_by: String,
}

/// An open loop as it is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenLoop {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
    pub due_at: Option<String>,
    pub created_at: String,
}

fn clip(text: &str, max_chars: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

/// Names as `people_json`: with the person's id when `people` knows the
/// name, as a bare name otherwise. A name match is only ever a name match —
/// what a signal's sender is matched by is decided at triage.
pub(crate) async fn people_json(
    db: &SqlitePool,
    user_id: &str,
    names: &[String],
) -> Result<String> {
    let mut people = Vec::new();
    for name in names.iter().take(8) {
        let name = clip(name, 80);
        if name.is_empty() {
            continue;
        }
        let known = sqlx::query_scalar!(
            r#"SELECT id as "id!" FROM people WHERE user_id = ? AND lower(name) = lower(?) LIMIT 1"#,
            user_id,
            name
        )
        .fetch_optional(db)
        .await?;
        people.push(match known {
            Some(person_id) => json!({ "person_id": person_id, "name": name }),
            None => json!({ "name": name }),
        });
    }
    Ok(Value::Array(people).to_string())
}

/// Open a loop. One that is already open under the same title is not opened
/// twice: its id comes back and `false`.
pub async fn add(db: &SqlitePool, user_id: &str, new: &NewLoop) -> Result<(String, bool)> {
    let title = clip(&new.title, 160);
    anyhow::ensure!(!title.is_empty(), "an open loop needs a title");
    let kind = if LOOP_KINDS.contains(&new.kind.as_str()) {
        new.kind.as_str()
    } else {
        "follow_up"
    };
    if let Some(existing) = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM open_loops
           WHERE user_id = ? AND status = 'open' AND lower(title) = lower(?) LIMIT 1"#,
        user_id,
        title
    )
    .fetch_optional(db)
    .await?
    {
        return Ok((existing, false));
    }
    let id = Uuid::new_v4().to_string();
    let detail = new
        .detail
        .as_deref()
        .map(|detail| clip(detail, 600))
        .filter(|detail| !detail.is_empty());
    let people = people_json(db, user_id, &new.people).await?;
    let refs = serde_json::to_string(
        &new.refs
            .iter()
            .take(8)
            .map(|reference| clip(reference, 200))
            .collect::<Vec<_>>(),
    )?;
    let keywords = new
        .keywords
        .as_deref()
        .map(|keywords| clip(keywords, 200))
        .filter(|keywords| !keywords.is_empty());
    let origin = new.origin.as_ref().map(Value::to_string);
    let due_at = new.due.map(to_rfc3339_utc);
    let created_by = if new.created_by == "user" {
        "user"
    } else {
        "selu"
    };
    sqlx::query!(
        "INSERT INTO open_loops (id, user_id, kind, title, detail, origin_json, people_json, refs_json,
                                 keywords, due_at, created_by)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        kind,
        title,
        detail,
        origin,
        people,
        refs,
        keywords,
        due_at,
        created_by
    )
    .execute(db)
    .await?;
    Ok((id, true))
}

/// Close a loop as `done` or `dropped`, and call off what was planned for
/// it. Returns whether a loop was closed.
pub async fn close(db: &SqlitePool, user_id: &str, loop_id: &str, outcome: &str) -> Result<bool> {
    let status = if outcome == "dropped" {
        "dropped"
    } else {
        "done"
    };
    let closed = sqlx::query!(
        "UPDATE open_loops SET status = ?, closed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ? AND user_id = ? AND status = 'open'",
        status,
        loop_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0;
    if closed {
        crate::proactive::wakeups::cancel_for_loop(db, user_id, loop_id).await?;
    }
    Ok(closed)
}

/// A user's open loops: what is due first, then the newest.
pub async fn list(db: &SqlitePool, user_id: &str, limit: i64) -> Result<Vec<OpenLoop>> {
    let limit = limit.clamp(1, MAX_LISTED);
    let rows = sqlx::query!(
        r#"SELECT id as "id!", kind, title, detail, due_at, created_at FROM open_loops
           WHERE user_id = ? AND status = 'open'
           ORDER BY COALESCE(due_at, '9999'), created_at DESC LIMIT ?"#,
        user_id,
        limit
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| OpenLoop {
            id: row.id,
            kind: row.kind,
            title: row.title,
            detail: row.detail,
            due_at: row.due_at,
            created_at: row.created_at,
        })
        .collect())
}

/// How long something has to have been open before a look the Selu takes
/// by itself is shown it: what was just talked about is not a reminder yet.
pub const UNPROMPTED_AFTER_HOURS: i64 = 8;

/// What a look the Selu takes by itself (a look around, a briefing) is shown
/// as pending: what has been open for a while or falls due within a day,
/// and has not been put before such a look yet. Each point gets there once
/// (`mark_considered`); in a chat the whole list stays readable with
/// `open_loop_list`.
pub async fn for_unprompted_look(
    db: &SqlitePool,
    user_id: &str,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<OpenLoop>> {
    let limit = limit.clamp(1, MAX_LISTED);
    let open_since = to_rfc3339_utc(now - chrono::Duration::hours(UNPROMPTED_AFTER_HOURS));
    let due_until = to_rfc3339_utc(now + chrono::Duration::hours(24));
    let rows = sqlx::query!(
        r#"SELECT id as "id!", kind, title, detail, due_at, created_at FROM open_loops
           WHERE user_id = ? AND status = 'open' AND considered_at IS NULL
             AND (julianday(created_at) <= julianday(?)
                  OR (due_at IS NOT NULL AND julianday(due_at) <= julianday(?)))
           ORDER BY COALESCE(due_at, '9999'), created_at DESC LIMIT ?"#,
        user_id,
        open_since,
        due_until,
        limit
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| OpenLoop {
            id: row.id,
            kind: row.kind,
            title: row.title,
            detail: row.detail,
            due_at: row.due_at,
            created_at: row.created_at,
        })
        .collect())
}

/// A look the Selu took by itself was shown these points and decided about
/// them: they are not put before such a look again.
pub async fn mark_considered(
    db: &SqlitePool,
    user_id: &str,
    loop_ids: &[String],
    now: DateTime<Utc>,
) -> Result<()> {
    let at = to_rfc3339_utc(now);
    for loop_id in loop_ids {
        sqlx::query!(
            "UPDATE open_loops SET considered_at = ?
             WHERE id = ? AND user_id = ? AND considered_at IS NULL",
            at,
            loop_id,
            user_id
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Open loops as a model is shown them, with local times.
pub async fn list_for_model(db: &SqlitePool, user_id: &str) -> Result<Vec<Value>> {
    let tz = user_time_zone(db, user_id).await;
    Ok(list(db, user_id, MAX_LISTED)
        .await?
        .into_iter()
        .map(|open_loop| {
            json!({
                "id": open_loop.id,
                "kind": open_loop.kind,
                "title": open_loop.title,
                "detail": open_loop.detail,
                "due": open_loop.due_at.as_deref().and_then(|at| local_time(at, tz)),
                "since": local_time(&open_loop.created_at, tz),
            })
        })
        .collect())
}

// ── Noticing loops in a chat exchange ────────────────────────────────────────

const EXTRACT_SYSTEM: &str = r#"You keep the list of what is pending between a person and their assistant. You read one exchange — what the person wrote and what the assistant answered — and the list as it is now, and say what changes.

Open a loop only for something that stays pending after this exchange:
- waiting_on: the person waits for someone or something ("I'm waiting for the roofer's quote").
- commitment: the person said they will do something and may want to be held to it.
- follow_up: the assistant said it would check or come back to something.
- watch: the person wants an eye kept on something.
- question: the assistant asked something that is still unanswered and matters.
Do not open a loop for small talk, for things that were finished in this exchange, for reminders (those are planned separately), or for anything already on the list. Most exchanges open nothing.

Close a loop when the exchange shows it is done or no longer wanted.

Answer with JSON only, in exactly this shape:
{"open":[{"kind":"waiting_on","title":"...","detail":"...","keywords":"...","people":["..."],"due":null}],"close":[{"id":"...","outcome":"done"}]}
title: a few words in the person's language. detail: one sentence, or null. keywords: three to six words someone would use about this later (names, things, places), in the person's language. people: the names of who is awaited or concerned, as written. due: a local date-time like 2026-03-04T17:00 if one was named, else null. outcome: done or dropped.
If nothing changes: {"open":[],"close":[]}"#;

#[derive(Debug, Deserialize, Default)]
struct Extracted {
    #[serde(default)]
    open: Vec<ExtractedLoop>,
    #[serde(default)]
    close: Vec<ExtractedClose>,
}

#[derive(Debug, Deserialize)]
struct ExtractedLoop {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    keywords: Option<String>,
    #[serde(default)]
    people: Vec<String>,
    #[serde(default)]
    due: Option<Value>,
    /// What could bring the answer, by the names it was shown (`W1`, …).
    #[serde(default)]
    watch: Vec<String>,
    /// The person is waiting for it now.
    #[serde(default)]
    soon: Option<bool>,
    #[serde(default)]
    watch_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ExtractedClose {
    #[serde(default)]
    id: String,
    #[serde(default)]
    outcome: String,
}

/// What one pass over an exchange changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Noticed {
    pub opened: usize,
    pub closed: usize,
}

/// Read one chat exchange for loops that opened or closed. Best effort: an
/// answer that cannot be read changes nothing.
pub async fn notice_in_exchange(
    db: &SqlitePool,
    model: &dyn LlmProvider,
    user_id: &str,
    thread_id: &str,
    user_message: &str,
    assistant_reply: &str,
    now: DateTime<Utc>,
) -> Result<Noticed> {
    // Very short messages hold nothing that stays pending.
    if user_message.trim().chars().count() < 10 {
        return Ok(Noticed::default());
    }
    let tz = user_time_zone(db, user_id).await;
    let current = list(db, user_id, MAX_LISTED).await?;
    let listed = if current.is_empty() {
        "(nothing is pending)".to_string()
    } else {
        current
            .iter()
            .map(|open_loop| {
                format!(
                    "- {} · {} · {}",
                    open_loop.id, open_loop.kind, open_loop.title
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    // What can be watched is handed over only when there is something: the
    // model names what could bring the answer, core decides the rest.
    let language = crate::i18n::user_language(db, user_id).await;
    let watchable = crate::proactive::watching::watchable(db, user_id, &language).await?;
    let can_watch = if watchable.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nWhat the assistant can keep an eye on:\n{}\nFor a loop you open, if one of these could bring the answer, add to that loop \"watch\":[\"W1\"], \"soon\":true (false when it is not pressing) and \"watch_reason\": one whole sentence in the person's language saying why the assistant looks there more often, e.g. \"You're waiting for the roofer's offer.\". Leave them out otherwise.",
            crate::proactive::watching::watchable_lines(&watchable)
        )
    };
    let messages = [
        ChatMessage::system(EXTRACT_SYSTEM),
        ChatMessage::user(format!(
            "Now (the person's local time): {}\n\nPending now:\n{listed}{can_watch}\n\nThe exchange:\nPerson: {}\n\nAssistant: {}",
            now.with_timezone(&tz).format("%a %Y-%m-%dT%H:%M"),
            user_message.chars().take(4000).collect::<String>(),
            assistant_reply.chars().take(4000).collect::<String>(),
        )),
    ];
    let LlmResponse::Text(text) = model.chat(&messages, &[], 0.0).await? else {
        return Ok(Noticed::default());
    };
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return Ok(Noticed::default());
    };
    if end < start {
        return Ok(Noticed::default());
    }
    let Ok(extracted) = serde_json::from_str::<Extracted>(&text[start..=end]) else {
        return Ok(Noticed::default());
    };

    let mut noticed = Noticed::default();
    for found in extracted.open.into_iter().take(3) {
        // Reminders are planned with their time, not noticed afterwards.
        if found.title.trim().is_empty() || found.kind == "reminder" {
            continue;
        }
        let due = found
            .due
            .as_ref()
            .and_then(|due| crate::providers::concepts::parse_time(due, tz))
            .filter(|due| *due > now);
        let (watch, soon, watch_reason) = (found.watch, found.soon, found.watch_reason);
        let title = found.title.clone();
        let (loop_id, opened) = add(
            db,
            user_id,
            &NewLoop {
                kind: found.kind,
                title: found.title,
                detail: found.detail,
                people: found.people,
                refs: Vec::new(),
                keywords: found.keywords,
                due,
                origin: Some(json!({ "thread_id": thread_id })),
                // It is in the list because of what the user said.
                created_by: "user".to_string(),
            },
        )
        .await?;
        if opened {
            noticed.opened += 1;
            if !watch.is_empty() {
                crate::proactive::watching::need_for_loop(
                    db,
                    user_id,
                    &loop_id,
                    &title,
                    &watchable,
                    &watch,
                    soon.unwrap_or(true),
                    watch_reason.as_deref(),
                    due,
                )
                .await?;
            }
        }
    }
    for closing in extracted.close.into_iter().take(5) {
        // Only what was on the list it was shown.
        if current.iter().any(|open_loop| open_loop.id == closing.id)
            && close(db, user_id, &closing.id, &closing.outcome).await?
        {
            noticed.closed += 1;
        }
    }
    Ok(noticed)
}

#[cfg(test)]
mod tests;
