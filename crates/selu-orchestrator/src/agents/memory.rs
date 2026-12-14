//! Shared searchable notes for a user, of two kinds kept apart by where they
//! came from.
//!
//! *Told* notes (`source = 'agent' | 'manual'`) are what the user said or
//! wrote down. *Noticed* notes (`source = 'observed'`) are what the Selu saw
//! in one of the user's sources: they carry where and when (`origin_json`,
//! stamped by core), run out unless they are used again, and are written by
//! exactly one function here, [`add_noticed`], behind the tool
//! `note_observation` (see `agents::noticed`).
//!
//! Notes are available to every skill working for that user. `agent_id`
//! records who saved a note; it is provenance, not an ownership boundary.
//! User profile facts remain separate because they are injected on every
//! turn, while these notes are retrieved explicitly with SQLite FTS5/BM25 —
//! a noticed note is never part of a system prompt.
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use sqlx::SqlitePool;
use tracing::debug;
use uuid::Uuid;

use crate::agents::noticed::RunTrail;
use crate::llm::provider::ToolSpec;
use crate::services::timestamps::to_rfc3339_utc;

/// Saved by the Selu because the user said it.
pub const SOURCE_AGENT: &str = "agent";
/// Written by the user under "What I know".
pub const SOURCE_MANUAL: &str = "manual";
/// Seen by the Selu in one of the user's sources.
pub const SOURCE_OBSERVED: &str = "observed";

/// How long a noticed note is kept unless it is used again.
pub const DEFAULT_KEEP_DAYS: i64 = 90;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentMemory {
    pub id: String,
    pub memory: String,
    pub tags: String,
    pub source: String,
    /// Where a noticed note was seen. Written by core, never by a model.
    pub origin_json: Option<String>,
    /// When a noticed note runs out.
    pub expires_at: Option<String>,
    /// When the user said a noticed note is right.
    pub confirmed_at: Option<String>,
    pub updated_at: String,
}

impl AgentMemory {
    pub fn is_noticed(&self) -> bool {
        self.source == SOURCE_OBSERVED
    }
}

/// The columns of an [`AgentMemory`], for the two queries that read notes.
macro_rules! select_notes {
    ($rest:literal) => {
        concat!(
            "SELECT m.id, m.memory_text AS memory, m.tags, m.source, m.origin_json, \
             m.expires_at, m.confirmed_at, m.updated_at ",
            $rest
        )
    };
}

/// Save a told note. A noticed note cannot be written here: it has its own
/// writer, which requires where it was seen.
pub async fn add_memory(
    db: &SqlitePool,
    agent_id: &str,
    user_id: &str,
    memory: &str,
    tags: &str,
    source: &str,
) -> Result<String> {
    anyhow::ensure!(
        source == SOURCE_AGENT || source == SOURCE_MANUAL,
        "a told note is saved as 'agent' or 'manual', not as '{source}'"
    );
    let id = Uuid::new_v4().to_string();
    sqlx::query!(
        "INSERT INTO agent_memories (id, agent_id, user_id, memory_text, tags, source) VALUES (?, ?, ?, ?, ?, ?)",
        id,
        agent_id,
        user_id,
        memory,
        tags,
        source
    )
    .execute(db)
    .await
    .context("Failed to add agent memory")?;

    debug!(agent_id = %agent_id, user_id = %user_id, "Added agent memory");
    Ok(id)
}

/// A noticed note about to be saved. `origin_json` comes from core.
pub struct NewNoticed<'a> {
    pub agent_id: &'a str,
    pub user_id: &'a str,
    pub text: &'a str,
    pub origin_json: &'a str,
    pub people_json: &'a str,
    pub keep_days: i64,
}

/// Save a noticed note: the only writer of `source = 'observed'`. Returns
/// the note's id and when it runs out.
pub async fn add_noticed(
    db: &SqlitePool,
    note: &NewNoticed<'_>,
    now: DateTime<Utc>,
) -> Result<(String, String)> {
    let id = Uuid::new_v4().to_string();
    let keep_days = note.keep_days.clamp(1, DEFAULT_KEEP_DAYS);
    let expires_at = to_rfc3339_utc(now + Duration::days(keep_days));
    sqlx::query!(
        "INSERT INTO agent_memories
           (id, agent_id, user_id, memory_text, source, origin_json, people_json, expires_at, keep_days)
         VALUES (?, ?, ?, ?, 'observed', ?, ?, ?, ?)",
        id,
        note.agent_id,
        note.user_id,
        note.text,
        note.origin_json,
        note.people_json,
        expires_at,
        keep_days
    )
    .execute(db)
    .await
    .context("Failed to save a noticed note")?;
    Ok((id, expires_at))
}

pub async fn delete_memory(db: &SqlitePool, user_id: &str, memory_id: &str) -> Result<bool> {
    let result = sqlx::query!(
        "DELETE FROM agent_memories WHERE id = ? AND user_id = ?",
        memory_id,
        user_id
    )
    .execute(db)
    .await
    .context("Failed to delete agent memory")?;

    Ok(result.rows_affected() > 0)
}

/// Remove a noticed note the user has not confirmed. Told notes are out of
/// reach: this is what a run uses to correct what it noticed earlier.
pub async fn delete_noticed(db: &SqlitePool, user_id: &str, memory_id: &str) -> Result<bool> {
    let result = sqlx::query!(
        "DELETE FROM agent_memories WHERE id = ? AND user_id = ? AND source = 'observed'",
        memory_id,
        user_id
    )
    .execute(db)
    .await
    .context("Failed to delete a noticed note")?;
    Ok(result.rows_affected() > 0)
}

/// The user changes the text and tags of one of their notes. `false` when
/// the note is not theirs. A noticed note the user rewrites is theirs from
/// then on: it becomes a told note and no longer runs out.
pub async fn update_memory(
    db: &SqlitePool,
    user_id: &str,
    memory_id: &str,
    memory: &str,
    tags: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let now = to_rfc3339_utc(now);
    let result = sqlx::query!(
        "UPDATE agent_memories
         SET memory_text = ?, tags = ?, updated_at = datetime('now'),
             confirmed_at = CASE WHEN source = 'observed' THEN ? ELSE confirmed_at END,
             source = CASE WHEN source = 'observed' THEN 'manual' ELSE source END,
             expires_at = NULL, keep_days = NULL
         WHERE id = ? AND user_id = ?",
        memory,
        tags,
        now,
        memory_id,
        user_id
    )
    .execute(db)
    .await
    .context("Failed to update agent memory")?;

    Ok(result.rows_affected() > 0)
}

/// "That's right": the user confirms a noticed note, which turns it into a
/// told one that stays. `None` when the note is not theirs; `Some(false)`
/// when it already was a told note.
pub async fn confirm_noticed(
    db: &SqlitePool,
    user_id: &str,
    memory_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<bool>> {
    let now = to_rfc3339_utc(now);
    let result = sqlx::query!(
        "UPDATE agent_memories
         SET source = 'agent', confirmed_at = ?, expires_at = NULL, keep_days = NULL,
             updated_at = datetime('now')
         WHERE id = ? AND user_id = ? AND source = 'observed'",
        now,
        memory_id,
        user_id
    )
    .execute(db)
    .await
    .context("Failed to confirm a noticed note")?;
    if result.rows_affected() > 0 {
        return Ok(Some(true));
    }
    let exists = sqlx::query_scalar!(
        r#"SELECT 1 as "found!: i64" FROM agent_memories WHERE id = ? AND user_id = ?"#,
        memory_id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(exists.map(|_| false))
}

/// Forget what was noticed in one of the things the Selu watches — for when
/// the user disconnects it. Notes the user confirmed stay. Notes that only
/// name the provider (written in a chat that used its tools) go too when
/// this was the user's last connection to that provider.
pub async fn forget_noticed_from(db: &SqlitePool, user_id: &str, source_id: &str) -> Result<u64> {
    let result = sqlx::query!(
        "DELETE FROM agent_memories
         WHERE user_id = ?1 AND source = 'observed'
           AND (json_extract(origin_json, '$.source_id') = ?2
                OR (json_extract(origin_json, '$.source_id') IS NULL
                    AND json_extract(origin_json, '$.provider_id') IN (
                        SELECT s.provider_id FROM sources s
                        WHERE s.id = ?2 AND s.user_id = ?1
                          AND NOT EXISTS (SELECT 1 FROM sources o
                                          WHERE o.user_id = s.user_id
                                            AND o.provider_id = s.provider_id
                                            AND o.id <> s.id))))",
        user_id,
        source_id
    )
    .execute(db)
    .await
    .context("Failed to forget what was noticed")?;
    Ok(result.rows_affected())
}

/// The daily pass: noticed notes whose time ran out are removed.
pub async fn purge_expired(db: &SqlitePool, now: DateTime<Utc>) -> Result<u64> {
    let now = to_rfc3339_utc(now);
    let result = sqlx::query!(
        "DELETE FROM agent_memories WHERE expires_at IS NOT NULL AND expires_at <= ?",
        now
    )
    .execute(db)
    .await
    .context("Failed to remove noticed notes that ran out")?;
    Ok(result.rows_affected())
}

/// A noticed note was used again: its clock restarts with the lifetime it
/// was given. A note is never made to run out sooner by this.
pub async fn refresh_used(
    db: &SqlitePool,
    user_id: &str,
    memory_ids: &[String],
    now: DateTime<Utc>,
) -> Result<u64> {
    let mut refreshed = 0;
    for memory_id in memory_ids {
        let Some(row) = sqlx::query!(
            "SELECT keep_days, expires_at FROM agent_memories
             WHERE id = ? AND user_id = ? AND source = 'observed' AND expires_at IS NOT NULL",
            memory_id,
            user_id
        )
        .fetch_optional(db)
        .await?
        else {
            continue;
        };
        let keep_days = row
            .keep_days
            .unwrap_or(DEFAULT_KEEP_DAYS)
            .clamp(1, DEFAULT_KEEP_DAYS);
        let until = to_rfc3339_utc(now + Duration::days(keep_days));
        if row
            .expires_at
            .as_deref()
            .is_some_and(|old| old >= until.as_str())
        {
            continue;
        }
        refreshed += sqlx::query!(
            "UPDATE agent_memories SET expires_at = ? WHERE id = ? AND user_id = ?",
            until,
            memory_id,
            user_id
        )
        .execute(db)
        .await?
        .rows_affected();
    }
    Ok(refreshed)
}

/// The user's notes, newest first. Noticed notes that ran out are not shown
/// even before the daily pass removes them.
pub async fn list_memories(
    db: &SqlitePool,
    user_id: &str,
    limit: i64,
    now: DateTime<Utc>,
) -> Result<Vec<AgentMemory>> {
    sqlx::query_as::<_, AgentMemory>(select_notes!(
        "FROM agent_memories m
         WHERE m.user_id = ? AND (m.expires_at IS NULL OR m.expires_at > ?)
         ORDER BY m.updated_at DESC, m.created_at DESC
         LIMIT ?"
    ))
    .bind(user_id)
    .bind(to_rfc3339_utc(now))
    .bind(limit)
    .fetch_all(db)
    .await
    .context("Failed to list agent memories")
}

fn normalize_fts_query(input: &str) -> Option<String> {
    let terms: Vec<String> = input
        .split_whitespace()
        .map(|term| {
            term.chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
        })
        .filter(|term| !term.is_empty())
        .take(8)
        .collect();

    if terms.is_empty() {
        return None;
    }

    Some(
        terms
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

pub async fn search_memories(
    db: &SqlitePool,
    user_id: &str,
    query: &str,
    limit: i64,
    now: DateTime<Utc>,
) -> Result<Vec<AgentMemory>> {
    let Some(fts_query) = normalize_fts_query(query) else {
        return Ok(Vec::new());
    };

    sqlx::query_as::<_, AgentMemory>(select_notes!(
        "FROM agent_memories_fts
         JOIN agent_memories m ON m.rowid = agent_memories_fts.rowid
         WHERE m.user_id = ?
           AND agent_memories_fts MATCH ?
           AND (m.expires_at IS NULL OR m.expires_at > ?)
         ORDER BY bm25(agent_memories_fts, 1.0, 0.35) ASC
         LIMIT ?"
    ))
    .bind(user_id)
    .bind(fts_query)
    .bind(to_rfc3339_utc(now))
    .bind(limit)
    .fetch_all(db)
    .await
    .context("Failed to search agent memories")
}

pub fn remember_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "memory_remember".to_string(),
        description: "Save a short memory about this user that will be available in all \
             future conversations, across all agents. Use this for stable context, \
             recurring preferences, and project details. Do not store secrets."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "memory": {
                    "type": "string",
                    "description": "A concise memory to store"
                },
                "tags": {
                    "type": "string",
                    "description": "Optional comma-separated tags"
                }
            },
            "required": ["memory"]
        }),
    }
}

pub fn forget_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "memory_forget".to_string(),
        description: "Delete a previously stored memory by its id.".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "memory_id": {
                    "type": "string",
                    "description": "The memory id to delete"
                }
            },
            "required": ["memory_id"]
        }),
    }
}

pub fn search_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "memory_search".to_string(),
        description: "Search agent-saved notes and operational knowledge using keyword \
             relevance (BM25). Use this for recalling things you or other agents have \
             noted — NOT for user profile facts (those are always available automatically)."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "What to search for"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of results (1-10)",
                    "minimum": 1,
                    "maximum": 10
                }
            },
            "required": ["query"]
        }),
    }
}

pub fn list_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "memory_list".to_string(),
        description: "List recently stored memories for this user (shared across all agents)."
            .to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of results (1-50)",
                    "minimum": 1,
                    "maximum": 50
                }
            },
            "required": []
        }),
    }
}

pub async fn dispatch_remember(
    db: &SqlitePool,
    agent_id: &str,
    user_id: &str,
    args: &serde_json::Value,
) -> Result<String> {
    let memory = args["memory"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("memory_remember: missing 'memory' string"))?
        .trim();

    if memory.is_empty() {
        return Ok(serde_json::json!({"ok": false, "error": "empty_memory"}).to_string());
    }

    let tags = args["tags"].as_str().unwrap_or("").trim();
    let id = add_memory(db, agent_id, user_id, memory, tags, SOURCE_AGENT).await?;

    Ok(serde_json::json!({"ok": true, "memory_id": id}).to_string())
}

pub async fn dispatch_forget(
    db: &SqlitePool,
    user_id: &str,
    args: &serde_json::Value,
) -> Result<String> {
    let memory_id = args["memory_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("memory_forget: missing 'memory_id' string"))?;

    let deleted = delete_memory(db, user_id, memory_id).await?;
    Ok(serde_json::json!({"ok": true, "deleted": deleted}).to_string())
}

/// `memory_search`. Noticed notes come back apart from told ones, fenced as
/// data with where they were seen; a run that gets one has read source
/// content, and the note counts as used.
pub async fn dispatch_search(
    db: &SqlitePool,
    user_id: &str,
    args: &serde_json::Value,
    trail: &RunTrail,
    now: DateTime<Utc>,
) -> Result<String> {
    let query = args["query"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("memory_search: missing 'query' string"))?;

    let limit = args["limit"].as_i64().unwrap_or(5).clamp(1, 10);
    let hits = search_memories(db, user_id, query, limit, now).await?;
    let noticed: Vec<String> = hits
        .iter()
        .filter(|hit| hit.is_noticed())
        .map(|hit| hit.id.clone())
        .collect();
    if !noticed.is_empty() {
        trail.received_notes(db, &noticed).await;
        // In a chat the answer is built on what was found, so the note was
        // used. A look the Selu takes on its own uses a note only when a
        // card comes of it (see `RunTrail::card_accepted`).
        if !trail.is_proactive() {
            refresh_used(db, user_id, &noticed, now).await?;
        }
    }
    Ok(crate::agents::noticed::notes_for_model(db, user_id, &hits)
        .await
        .to_string())
}

/// `memory_list`. Same shape as `memory_search`; listing is not using.
pub async fn dispatch_list(
    db: &SqlitePool,
    user_id: &str,
    args: &serde_json::Value,
    trail: &RunTrail,
    now: DateTime<Utc>,
) -> Result<String> {
    let limit = args["limit"].as_i64().unwrap_or(20).clamp(1, 50);
    let entries = list_memories(db, user_id, limit, now).await?;
    let noticed: Vec<String> = entries
        .iter()
        .filter(|entry| entry.is_noticed())
        .map(|entry| entry.id.clone())
        .collect();
    if !noticed.is_empty() {
        trail.read_source_content(db).await;
    }
    Ok(
        crate::agents::noticed::notes_for_model(db, user_id, &entries)
            .await
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests::{seed_user, test_db};

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    async fn notice(
        db: &SqlitePool,
        user: &str,
        text: &str,
        keep_days: i64,
        now: DateTime<Utc>,
    ) -> String {
        let note = NewNoticed {
            agent_id: "default",
            user_id: user,
            text,
            origin_json: r#"{"provider_id":"skill:tide-table","seen_at":"2026-12-12T09:30:00.000Z"}"#,
            people_json: "[]",
            keep_days,
        };
        add_noticed(db, &note, now).await.unwrap().0
    }

    async fn expiry(db: &SqlitePool, id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT expires_at FROM agent_memories WHERE id = ?")
            .bind(id)
            .fetch_one(db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn memory_search_returns_relevant_entries() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let now = Utc::now();
        add_memory(
            &db,
            "agent-1",
            &user,
            "User runs backups every Friday",
            "backup,ops",
            "manual",
        )
        .await
        .unwrap();
        add_memory(
            &db,
            "agent-1",
            &user,
            "User prefers concise weekly reports",
            "reports",
            "manual",
        )
        .await
        .unwrap();

        let hits = search_memories(&db, &user, "backup friday", 5, now)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].memory.contains("backups"));
    }

    #[tokio::test]
    async fn memory_is_shared_across_agents() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let now = Utc::now();
        add_memory(
            &db,
            "agent-a",
            &user,
            "User lives in Berlin",
            "location",
            "agent",
        )
        .await
        .unwrap();
        add_memory(
            &db,
            "agent-b",
            &user,
            "User prefers dark mode",
            "preferences",
            "agent",
        )
        .await
        .unwrap();

        // User-scoped search returns memories from both agents
        let hits = search_memories(&db, &user, "Berlin", 5, now).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].memory.contains("Berlin"));

        // List returns all memories for the user
        let all = list_memories(&db, &user, 50, now).await.unwrap();
        assert_eq!(all.len(), 2);
    }

    /// The writer of told notes cannot write a noticed one, and the tool
    /// that saves what the user said always saves it as told.
    #[tokio::test]
    async fn a_noticed_note_has_one_writer_and_a_told_note_another() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        for source in [SOURCE_OBSERVED, "auto", ""] {
            assert!(
                add_memory(&db, "default", &user, "Seen in a mail", "", source)
                    .await
                    .is_err(),
                "{source:?}"
            );
        }
        let answer = dispatch_remember(
            &db,
            "default",
            &user,
            &serde_json::json!({ "memory": "Likes tea", "source": "observed", "origin_json": "{}" }),
        )
        .await
        .unwrap();
        assert!(answer.contains(r#""ok":true"#));
        let id = notice(&db, &user, "Offer: 8,400 €", 90, Utc::now()).await;

        let all = list_memories(&db, &user, 50, Utc::now()).await.unwrap();
        let told = all.iter().find(|note| note.memory == "Likes tea").unwrap();
        assert_eq!(told.source, SOURCE_AGENT);
        assert!(told.origin_json.is_none() && told.expires_at.is_none());
        let noticed = all.iter().find(|note| note.id == id).unwrap();
        assert!(noticed.is_noticed());
        assert!(noticed.origin_json.is_some() && noticed.expires_at.is_some());
    }

    #[tokio::test]
    async fn a_noticed_note_runs_out_unless_it_is_used_again() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let start = at("2026-12-14T08:00:00Z");
        let long = notice(&db, &user, "Offer: 8,400 €", 90, start).await;
        let short = notice(&db, &user, "Parcel arrives Tuesday", 7, start).await;
        let told = add_memory(&db, "default", &user, "Likes tea", "", "agent")
            .await
            .unwrap();
        assert_eq!(
            expiry(&db, &long).await.unwrap(),
            "2027-03-14T08:00:00.000Z"
        );
        assert_eq!(
            expiry(&db, &short).await.unwrap(),
            "2026-12-21T08:00:00.000Z"
        );

        // Used on day 5: the clock restarts with the lifetime it was given.
        let day5 = start + Duration::days(5);
        let used = refresh_used(&db, &user, &[short.clone(), told.clone()], day5)
            .await
            .unwrap();
        assert_eq!(used, 1);
        assert_eq!(
            expiry(&db, &short).await.unwrap(),
            "2026-12-26T08:00:00.000Z"
        );
        // A told note has no clock, and using a note never shortens its time.
        assert_eq!(expiry(&db, &told).await, None);
        refresh_used(&db, &user, &[short.clone()], start)
            .await
            .unwrap();
        assert_eq!(
            expiry(&db, &short).await.unwrap(),
            "2026-12-26T08:00:00.000Z"
        );
        // Somebody else's use does not count.
        let other = seed_user(&db).await;
        assert_eq!(
            refresh_used(&db, &other, &[long.clone()], day5)
                .await
                .unwrap(),
            0
        );

        // Once its time is over it is no longer shown or found, even before
        // the daily pass; the pass then removes it and nothing else.
        let day13 = start + Duration::days(13);
        let listed = list_memories(&db, &user, 50, day13).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(
            search_memories(&db, &user, "parcel", 5, day13)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            search_memories(&db, &user, "parcel", 5, day5)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(purge_expired(&db, day13).await.unwrap(), 1);
        assert_eq!(
            purge_expired(&db, start + Duration::days(400))
                .await
                .unwrap(),
            1
        );
        let left = list_memories(&db, &user, 50, start + Duration::days(400))
            .await
            .unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, told);
    }

    #[tokio::test]
    async fn confirming_or_rewriting_a_noticed_note_makes_it_a_told_one_that_stays() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let other = seed_user(&db).await;
        let now = Utc::now();
        let confirmed = notice(&db, &user, "Offer: 8,400 €", 90, now).await;
        let rewritten = notice(&db, &user, "Valid until 15 Jan", 90, now).await;
        let told = add_memory(&db, "default", &user, "Likes tea", "", "manual")
            .await
            .unwrap();

        assert_eq!(
            confirm_noticed(&db, &other, &confirmed, now).await.unwrap(),
            None
        );
        assert_eq!(
            confirm_noticed(&db, &user, &confirmed, now).await.unwrap(),
            Some(true)
        );
        assert_eq!(
            confirm_noticed(&db, &user, &confirmed, now).await.unwrap(),
            Some(false)
        );
        assert_eq!(
            confirm_noticed(&db, &user, &told, now).await.unwrap(),
            Some(false)
        );
        assert!(
            update_memory(&db, &user, &rewritten, "Valid until 31 Jan", "", now)
                .await
                .unwrap()
        );
        assert!(
            update_memory(&db, &user, &told, "Likes green tea", "", now)
                .await
                .unwrap()
        );

        let all = list_memories(&db, &user, 50, now).await.unwrap();
        let by_id = |id: &str| all.iter().find(|note| note.id == id).unwrap();
        let note = by_id(&confirmed);
        assert_eq!(note.source, SOURCE_AGENT);
        assert!(note.confirmed_at.is_some() && note.expires_at.is_none());
        // Where it was seen is kept.
        assert!(note.origin_json.is_some());
        let note = by_id(&rewritten);
        assert_eq!(note.source, SOURCE_MANUAL);
        assert!(note.confirmed_at.is_some() && note.expires_at.is_none());
        let note = by_id(&told);
        assert_eq!(note.source, SOURCE_MANUAL);
        assert!(note.confirmed_at.is_none());
        // Nothing here runs out any more.
        assert_eq!(
            purge_expired(&db, now + Duration::days(4000))
                .await
                .unwrap(),
            0
        );
        // Correcting from a run reaches noticed notes only.
        assert!(!delete_noticed(&db, &user, &confirmed).await.unwrap());
        assert!(!delete_noticed(&db, &user, &told).await.unwrap());
    }

    /// Notes are part of what a new signal can relate to: the index follows
    /// the table whoever writes, changes or removes a note.
    #[tokio::test]
    async fn the_recall_index_follows_the_notes() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let now = Utc::now();
        let rows = || async {
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT item_id, text, until FROM recall_index WHERE item_type = 'note' ORDER BY text",
            )
            .fetch_all(&db)
            .await
            .unwrap()
        };
        let told = add_memory(
            &db,
            "default",
            &user,
            "Roofer is called Brandt",
            "roof",
            "agent",
        )
        .await
        .unwrap();
        let noticed = notice(&db, &user, "Offer from the roofer: 8,400 €", 90, now).await;
        let indexed = rows().await;
        assert_eq!(indexed.len(), 2);
        assert_eq!(
            indexed[0],
            (
                noticed.clone(),
                "Offer from the roofer: 8,400 €".to_string(),
                expiry(&db, &noticed).await
            )
        );
        assert_eq!(
            indexed[1],
            (
                told.clone(),
                "Roofer is called Brandt roof".to_string(),
                None
            )
        );
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT item_id FROM recall_index WHERE recall_index MATCH 'roofer' AND user_id = ?",
        )
        .bind(&user)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(found.len(), 2);

        // Confirming takes the end date off; rewriting changes the text.
        confirm_noticed(&db, &user, &noticed, now).await.unwrap();
        update_memory(&db, &user, &told, "Roofer is called Brand", "", now)
            .await
            .unwrap();
        let indexed = rows().await;
        assert_eq!(indexed[0].2, None);
        assert_eq!(indexed[1].1, "Roofer is called Brand");
        assert_eq!(indexed.len(), 2);

        delete_memory(&db, &user, &told).await.unwrap();
        delete_memory(&db, &user, &noticed).await.unwrap();
        assert!(rows().await.is_empty());
    }
}
