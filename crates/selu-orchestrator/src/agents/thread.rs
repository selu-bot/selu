use anyhow::Result;
use sqlx::SqlitePool;
use tracing::{debug, info};
use uuid::Uuid;

use selu_core::types::{Thread, ThreadStatus};

/// Creates a new thread for a conversation.
///
/// Threads are long-lived conversations that accumulate message history.
/// A thread is also the runtime scope of a turn: its messages, artifacts,
/// exclusive capability containers and workspaces all hang off the thread id.
pub async fn create_thread(db: &SqlitePool, pipe_id: &str, user_id: &str) -> Result<Thread> {
    create_thread_of_kind(db, pipe_id, user_id, "conversation").await
}

/// The one thread of a kind a user has exactly one of: `main` (the Selu
/// chat, where cards land) or `notebook` (hidden; proactive runs write here).
///
/// Neither is a conversation on the list: they are created without a start
/// marker and the list leaves them out.
pub async fn find_or_create_singleton_thread(
    db: &SqlitePool,
    pipe_id: &str,
    user_id: &str,
    thread_kind: &str,
) -> Result<String> {
    anyhow::ensure!(
        matches!(thread_kind, "main" | "notebook"),
        "'{thread_kind}' is not a one-per-user thread kind"
    );
    let find = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM threads WHERE user_id = ? AND thread_kind = ? LIMIT 1",
        )
        .bind(user_id)
        .bind(thread_kind)
        .fetch_optional(db)
        .await
    };
    if let Some(id) = find().await? {
        return Ok(id);
    }
    match create_thread_of_kind(db, pipe_id, user_id, thread_kind).await {
        Ok(thread) => Ok(thread.id.to_string()),
        // Two callers raced for the one allowed row: use the winner's.
        Err(error) => find().await?.ok_or(error),
    }
}

async fn create_thread_of_kind(
    db: &SqlitePool,
    pipe_id: &str,
    user_id: &str,
    thread_kind: &str,
) -> Result<Thread> {
    let thread_id = Uuid::new_v4().to_string();

    debug!(
        thread_id = %thread_id,
        pipe_id = %pipe_id,
        "Creating new thread"
    );

    sqlx::query!(
        "INSERT INTO threads (id, pipe_id, user_id, status, thread_kind)
         VALUES (?, ?, ?, 'active', ?)",
        thread_id,
        pipe_id,
        user_id,
        thread_kind,
    )
    .execute(db)
    .await?;

    let now = chrono::Utc::now();
    Ok(Thread {
        id: Uuid::parse_str(&thread_id)?,
        pipe_id: Uuid::parse_str(pipe_id)?,
        user_id: Uuid::parse_str(user_id)?,
        status: ThreadStatus::Active,
        title: None,
        created_at: now,
        completed_at: None,
    })
}

/// Set the thread title (e.g. LLM-generated from first message).
pub async fn set_title(db: &SqlitePool, thread_id: &str, title: &str) -> Result<()> {
    sqlx::query!(
        "UPDATE threads SET title = ? WHERE id = ?",
        title,
        thread_id,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Close idle threads whose last message is older than `idle_hours`.
///
/// Completed threads remain visible in the UI as history. The Selu chat
/// (`main`) and the notebook are ongoing by nature and never close.
///
/// Returns the number of threads closed.
pub async fn close_idle_threads(db: &SqlitePool, idle_hours: u32) -> Result<u64> {
    let threshold = format!("-{} hours", idle_hours);

    let result = sqlx::query!(
        r#"UPDATE threads SET status = 'completed', completed_at = datetime('now')
           WHERE status = 'active'
             AND thread_kind NOT IN ('main', 'notebook')
             AND id NOT IN (
                 SELECT DISTINCT thread_id FROM messages
                 WHERE thread_id IS NOT NULL
                   AND created_at > datetime('now', ?)
             )
             AND created_at < datetime('now', ?)"#,
        threshold,
        threshold,
    )
    .execute(db)
    .await?;

    let count = result.rows_affected();
    if count > 0 {
        info!(
            count = count,
            idle_hours = idle_hours,
            "Closed idle threads"
        );
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn setup_db() -> SqlitePool {
        let db = SqlitePool::connect(":memory:").await.unwrap();
        sqlx::query(
            r#"CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                pipe_id TEXT NOT NULL,
                user_id TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                title TEXT,
                thread_kind TEXT NOT NULL DEFAULT 'conversation',
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                completed_at TEXT
            )"#,
        )
        .execute(&db)
        .await
        .unwrap();

        sqlx::query(
            r#"CREATE TABLE messages (
                id TEXT PRIMARY KEY,
                pipe_id TEXT NOT NULL,
                thread_id TEXT,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                tool_call_id TEXT,
                tool_calls_json TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            )"#,
        )
        .execute(&db)
        .await
        .unwrap();

        db
    }

    #[tokio::test]
    async fn a_new_thread_is_an_ordinary_conversation_on_its_pipe() {
        let db = setup_db().await;
        let pipe_id = Uuid::new_v4().to_string();
        let user_id = Uuid::new_v4().to_string();

        let thread = create_thread(&db, &pipe_id, &user_id).await.unwrap();

        let stored: (String, String) =
            sqlx::query_as("SELECT pipe_id, thread_kind FROM threads WHERE id = ?")
                .bind(thread.id.to_string())
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(stored, (pipe_id, "conversation".to_string()));
    }

    #[tokio::test]
    async fn idle_closing_leaves_the_selu_chat_and_the_notebook_open() {
        let db = setup_db().await;
        for (id, kind) in [
            ("t-main", "main"),
            ("t-notes", "notebook"),
            ("t-old", "conversation"),
        ] {
            sqlx::query(
                "INSERT INTO threads (id, pipe_id, user_id, thread_kind, created_at)
                 VALUES (?, 'p', 'u', ?, datetime('now', '-10 days'))",
            )
            .bind(id)
            .bind(kind)
            .execute(&db)
            .await
            .unwrap();
        }

        assert_eq!(close_idle_threads(&db, 48).await.unwrap(), 1);
        let open: Vec<String> =
            sqlx::query_scalar("SELECT id FROM threads WHERE status = 'active' ORDER BY id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(open, vec!["t-main".to_string(), "t-notes".to_string()]);
    }
}
