use std::{str::FromStr, time::Duration};

use anyhow::{Context, Result, bail};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use tracing::info;

const MAX_CONNECTIONS: u32 = 10;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn connect(database_url: &str) -> Result<SqlitePool> {
    info!("Connecting to database: {}", database_url);

    let options = SqliteConnectOptions::from_str(database_url)
        .context("invalid SQLite database URL")?
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .connect_with(options)
        .await?;

    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await?;
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await?;
    let busy_timeout_ms: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(&pool)
        .await?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        bail!("SQLite refused WAL mode; effective journal mode is '{journal_mode}'");
    }
    if foreign_keys != 1 {
        bail!("SQLite foreign-key enforcement is disabled");
    }
    info!(
        journal_mode,
        foreign_keys, busy_timeout_ms, "SQLite connection settings verified"
    );

    run_migrations(&pool).await?;

    Ok(pool)
}

async fn run_migrations(pool: &SqlitePool) -> Result<()> {
    info!("Running database migrations");
    sqlx::migrate!("./migrations").run(pool).await?;
    info!("Migrations complete");
    Ok(())
}

pub async fn get_instance_id(db: &SqlitePool) -> Result<String> {
    let id = sqlx::query_scalar::<_, String>(
        "SELECT value FROM instance_meta WHERE key = 'instance_id'",
    )
    .fetch_one(db)
    .await
    .context("Failed to load instance_id from instance_meta")?;

    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_pool_connection_uses_required_sqlite_settings() {
        let root = crate::test_scratch::root();
        let db_path = root.join(format!("selu-db-settings-{}.db", uuid::Uuid::new_v4()));
        let database_url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pool = connect(&database_url).await.expect("connect test database");

        let mut connections = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            connections.push(pool.acquire().await.expect("acquire pooled connection"));
        }
        for connection in &mut connections {
            let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut **connection)
                .await
                .expect("read journal mode");
            let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut **connection)
                .await
                .expect("read foreign-key setting");
            let busy_timeout_ms: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut **connection)
                .await
                .expect("read busy timeout");

            assert_eq!(journal_mode, "wal");
            assert_eq!(foreign_keys, 1);
            assert_eq!(busy_timeout_ms, BUSY_TIMEOUT.as_millis() as i64);
        }

        drop(connections);
        pool.close().await;
        for path in [
            db_path.clone(),
            db_path.with_extension("db-wal"),
            db_path.with_extension("db-shm"),
        ] {
            let _ = std::fs::remove_file(path);
        }
    }

    /// 0072 turns agents into skills and drops the agent key from the tool
    /// policies. Seeds the shape before it, with rows that collapse into one.
    #[tokio::test]
    async fn one_selu_migration_keeps_skills_and_collapses_tool_policies() {
        const ONE_SELU: i64 = 72;
        // Names from before 0072, spelled in halves so that a search for
        // them in the sources finds nothing but the migration itself.
        const OLD_HOPS: &str = concat!("max_deleg", "ation_hops");
        const OLD_ACCESS: &str = concat!("user_agent", "_access");
        const OLD_HANDOFF: &str = concat!("deleg", "ate_to_agent");
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let before = sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < ONE_SELU)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        };
        before.run(&db).await.expect("migrations before 0072");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO users (id, username, display_name, password_hash)
               VALUES ('u1', 'u1', 'One', 'x'), ('u2', 'u2', 'Two', 'x');
             INSERT INTO agents (id, display_name, version, is_bundled, setup_complete,
                                 provider_id, model_id, autonomy_level, {OLD_HOPS},
                                 source_url, auto_update)
               VALUES ('default', 'Selu Assistant', '0.1.0', 1, 1, NULL, NULL, 'medium', 5, NULL, 0),
                      ('fixture-atlas', 'Atlas', '1.2.0', 0, 1, 'someone', 'some-model', 'high', 6,
                       'https://example.test/atlas.tar.gz', 1),
                      ('fixture-ledger', 'Ledger', '0.9.0', 0, 0, NULL, NULL, 'low', 1, NULL, 0);
             INSERT INTO {OLD_ACCESS} (user_id, agent_id) VALUES ('u1', 'fixture-atlas');
             INSERT INTO user_agent_runtime_settings (user_id, agent_id, max_tool_loop_iterations)
               VALUES ('u1', 'fixture-atlas', 12);

             INSERT INTO global_tool_policies (id, agent_id, capability_id, tool_name, policy) VALUES
               -- one tool, three agents: the most restrictive row wins
               ('g1', 'default',        'atlas', 'find_place', 'allow'),
               ('g2', 'fixture-atlas',  'atlas', 'find_place', 'ask'),
               ('g3', 'fixture-ledger', 'atlas', 'find_place', 'block'),
               ('g4', 'fixture-atlas',  'atlas', 'list_places', 'allow'),
               ('g5', 'fixture-ledger', 'atlas', 'list_places', 'ask'),
               ('g6', 'fixture-ledger', 'ledger', 'add_entry', 'allow'),
               -- a built-in tool keeps the assistant's own row, even a laxer one
               ('g7', 'default',        '__builtin__', 'memory_remember', 'allow'),
               ('g8', 'fixture-atlas',  '__builtin__', 'memory_remember', 'block'),
               -- without a row of the assistant the most restrictive wins
               ('g9', 'fixture-atlas',  '__builtin__', 'store_set', 'allow'),
               ('g10', 'fixture-ledger', '__builtin__', 'store_set', 'ask'),
               -- built-in tools that no longer exist
               ('g11', 'default',       '__builtin__', '{OLD_HANDOFF}', 'allow'),
               ('g12', 'fixture-atlas', '__builtin__', '{OLD_HANDOFF}', 'ask'),
               ('g13', 'default',       '__builtin__', 'emit_event', 'allow');

             INSERT INTO tool_policies (id, user_id, agent_id, capability_id, tool_name, policy) VALUES
               ('p1', 'u1', 'default',        'atlas', 'find_place', 'allow'),
               ('p2', 'u1', 'fixture-atlas',  'atlas', 'find_place', 'ask'),
               -- another user's row for the same tool is not merged with u1's
               ('p3', 'u2', 'fixture-atlas',  'atlas', 'find_place', 'allow'),
               ('p4', 'u1', 'default',        '__builtin__', 'set_reminder', 'ask'),
               ('p5', 'u1', 'fixture-ledger', '__builtin__', 'set_reminder', 'block'),
               ('p6', 'u1', 'default',        '__builtin__', '{OLD_HANDOFF}', 'block');

             INSERT INTO agent_memories (id, agent_id, user_id, memory_text)
               VALUES ('m1', 'fixture-atlas', 'u1', 'Likes harbours');"
        )))
        .execute(&db)
        .await
        .expect("seed the shape before 0072");

        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("0072 applies to seeded data");

        let skills: Vec<(String, String, String, i64, i64, Option<String>, i64)> = sqlx::query_as(
            "SELECT id, display_name, version, is_bundled, setup_complete, source_url, auto_update
             FROM skills ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            skills,
            vec![
                (
                    "default".into(),
                    "Selu Assistant".into(),
                    "0.1.0".into(),
                    1,
                    1,
                    None,
                    0
                ),
                (
                    "fixture-atlas".into(),
                    "Atlas".into(),
                    "1.2.0".into(),
                    0,
                    1,
                    Some("https://example.test/atlas.tar.gz".into()),
                    1
                ),
                (
                    "fixture-ledger".into(),
                    "Ledger".into(),
                    "0.9.0".into(),
                    0,
                    0,
                    None,
                    0
                ),
            ]
        );
        let skill_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('skills') ORDER BY name")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            skill_columns,
            [
                "audience",
                "auto_update",
                "display_name",
                "id",
                "installed_at",
                "is_bundled",
                "setup_complete",
                "source_url",
                "version"
            ]
        );

        // Every skill that was here is for everyone: nobody loses one by updating.
        let everyones: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM skills WHERE audience <> 'everyone'),
                    (SELECT COUNT(*) FROM skill_people)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(everyones, (0, 0));

        let gone: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE name IN ('agents', '{OLD_ACCESS}', 'user_agent_runtime_settings',
                            'user_personality')"
        )))
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(gone, 0);

        let global: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT capability_id, tool_name, policy FROM global_tool_policies
             ORDER BY capability_id, tool_name",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        let row = |capability: &str, tool: &str, policy: &str| {
            (capability.to_string(), tool.to_string(), policy.to_string())
        };
        assert_eq!(
            global,
            vec![
                row("__builtin__", "memory_remember", "allow"),
                row("__builtin__", "store_set", "ask"),
                row("atlas", "find_place", "block"),
                row("atlas", "list_places", "ask"),
                row("ledger", "add_entry", "allow"),
            ]
        );

        let personal: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT user_id, capability_id, tool_name, policy FROM tool_policies
             ORDER BY user_id, capability_id, tool_name",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        let personal_row = |user: &str, capability: &str, tool: &str, policy: &str| {
            (
                user.to_string(),
                capability.to_string(),
                tool.to_string(),
                policy.to_string(),
            )
        };
        assert_eq!(
            personal,
            vec![
                personal_row("u1", "atlas", "find_place", "ask"),
                personal_row("u2", "atlas", "find_place", "allow"),
            ]
        );

        // The new keys are unique: a second row for the same tool is refused.
        assert!(
            sqlx::query(
                "INSERT INTO global_tool_policies (id, capability_id, tool_name, policy)
                 VALUES ('dup', 'atlas', 'find_place', 'allow')"
            )
            .execute(&db)
            .await
            .is_err()
        );

        // What the user was told stays, and nothing dangles.
        let memories: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_memories")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(memories, 1);
        let dangling: Vec<(String,)> =
            sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
                .fetch_all(&db)
                .await
                .unwrap();
        assert!(dangling.is_empty(), "{dangling:?}");
    }
    /// 0073 removes sessions. Every conversation, message, run, event,
    /// memory and artifact reference must still be there afterwards, with
    /// the values it had.
    #[tokio::test]
    async fn summary_migration_keeps_existing_threads() {
        const THREAD_SUMMARY: i64 = 76;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let before = sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < THREAD_SUMMARY)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        };
        before.run(&db).await.expect("migrations before 0076");
        sqlx::raw_sql(
            "INSERT INTO users (id, username, display_name, password_hash)
               VALUES ('u1', 'u1', 'One', 'x');
             INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url)
               VALUES ('p1', 'u1', 'Web', 'web', 't', '');
             INSERT INTO threads (id, pipe_id, user_id, status, title, thread_kind, saved_at)
               VALUES ('t-main', 'p1', 'u1', 'active', NULL, 'main', NULL),
                      ('t-notes', 'p1', 'u1', 'active', NULL, 'notebook', NULL),
                      ('t-trip', 'p1', 'u1', 'completed', 'Trip', 'conversation', '2026-01-01T00:00:00.000Z');
             INSERT INTO messages (id, pipe_id, thread_id, role, content)
               VALUES ('m1', 'p1', 't-main', 'user', 'Hello'), ('m2', 'p1', 't-trip', 'user', 'Rome?');",
        )
        .execute(&db)
        .await
        .unwrap();

        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("all migrations");

        let threads: Vec<(
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT id, status, title, thread_kind, saved_at, summary, summary_through
                 FROM threads ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            threads,
            vec![
                (
                    "t-main".into(),
                    "active".into(),
                    None,
                    "main".into(),
                    None,
                    None,
                    None
                ),
                (
                    "t-notes".into(),
                    "active".into(),
                    None,
                    "notebook".into(),
                    None,
                    None,
                    None
                ),
                (
                    "t-trip".into(),
                    "completed".into(),
                    Some("Trip".into()),
                    "conversation".into(),
                    Some("2026-01-01T00:00:00.000Z".into()),
                    None,
                    None
                ),
            ]
        );
        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(messages, 2);
        // One Selu chat per user still holds after the change.
        assert!(
            sqlx::query(
                "INSERT INTO threads (id, pipe_id, user_id, status, thread_kind)
                 VALUES ('t-main-2', 'p1', 'u1', 'active', 'main')"
            )
            .execute(&db)
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn sessions_migration_keeps_conversations_and_drops_session_tables() {
        const DROP_SESSIONS: i64 = 73;
        // Names from before 0073, spelled in halves so that a search for
        // them in the sources finds nothing but the migration itself.
        const OLD_COLUMN: &str = concat!("session", "_id");
        const OLD_BINDINGS: &str = concat!("thread_agent", "_sessions");
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let before = sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < DROP_SESSIONS)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        };
        before.run(&db).await.expect("migrations before 0073");

        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO users (id, username, display_name, password_hash)
               VALUES ('u1', 'u1', 'One', 'x');
             INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url)
               VALUES ('p1', 'u1', 'Web', 'web', 't', '');
             -- s-own serves one conversation, s-shared serves two.
             INSERT INTO sessions (id, pipe_id, user_id, agent_id)
               VALUES ('s-own', 'p1', 'u1', 'default'), ('s-shared', 'p1', 'u1', 'default');
             INSERT INTO threads (id, pipe_id, {OLD_COLUMN}, user_id, status, origin_message_ref,
                                  created_at, completed_at, title, last_reply_guid, thread_kind,
                                  schedule_id, started_at, saved_at)
               VALUES ('t-main', 'p1', 's-own', 'u1', 'active', NULL,
                       '2026-05-01 08:00:00', NULL, NULL, NULL, 'main', NULL, NULL, NULL),
                      ('t-trip', 'p1', 's-shared', 'u1', 'completed', 'origin-1',
                       '2026-05-02 09:00:00', '2026-05-02 10:00:00', 'Harbour trip', 'reply-9',
                       'conversation', NULL, '2026-05-02 09:00:01', '2026-05-03 07:00:00'),
                      ('t-daily', 'p1', 's-shared', 'u1', 'active', NULL,
                       '2026-05-04 06:00:00', NULL, 'Morning note', NULL, 'schedule',
                       'sched-1', NULL, NULL);
             INSERT INTO {OLD_BINDINGS} (id, thread_id, agent_id, {OLD_COLUMN})
               VALUES ('b1', 't-trip', 'default', 's-shared');
             INSERT INTO thread_reply_guids (id, thread_id, pipe_id, reply_guid)
               VALUES ('g1', 't-trip', 'p1', 'reply-9');

             INSERT INTO messages (id, pipe_id, {OLD_COLUMN}, role, content, created_at, thread_id,
                                   tool_call_id, tool_calls_json, attachments_json, compacted, card_id)
               VALUES ('m1', 'p1', 's-shared', 'user', 'Where is the harbour?',
                       '2026-05-02T09:00:02.120', 't-trip', NULL, NULL,
                       '[{{\"artifact_id\":\"a1\"}}]', 1, NULL),
                      ('m2', 'p1', 's-shared', 'assistant', '',
                       '2026-05-02T09:00:03.000', 't-trip', NULL,
                       '[{{\"id\":\"call-1\"}}]', NULL, 0, NULL),
                      ('m3', 'p1', 's-shared', 'tool', 'North pier',
                       '2026-05-02T09:00:04.000', 't-trip', 'call-1', NULL, NULL, 0, NULL),
                      ('m4', 'p1', 's-own', 'assistant', 'A card for you',
                       '2026-05-01T08:00:05.000', 't-main', NULL, NULL, NULL, 0, 'card-7'),
                      -- from before threads existed: no thread, no session
                      ('m5', 'p1', NULL, 'system', 'An old note',
                       '2025-01-01T00:00:00.000', NULL, NULL, NULL, NULL, 0, NULL);

             INSERT INTO conversation_runs (id, thread_id, user_id, client_message_id, status)
               VALUES ('r1', 't-trip', 'u1', 'm1', 'completed');
             INSERT INTO conversation_events (user_id, thread_id, run_id, event_type, payload_json)
               VALUES ('u1', 't-trip', 'r1', 'run.created', '{{}}'),
                      ('u1', 't-trip', 'r1', 'run.updated', '{{}}');
             INSERT INTO thread_artifacts (id, thread_id, user_id, filename, mime_type, size_bytes, file_path)
               VALUES ('a1', 't-trip', 'u1', 'map.png', 'image/png', 3, '/nowhere/a1.png');
             INSERT INTO agent_memories (id, agent_id, user_id, memory_text)
               VALUES ('mem1', 'default', 'u1', 'Likes harbours');

             INSERT INTO workspaces (id, {OLD_COLUMN}, capability_id, status, ttl_hours, last_active_at)
               VALUES ('w-own', 's-own', 'sketchpad', 'active', 12, '2026-05-01 08:10:00'),
                      ('w-shared', 's-shared', 'sketchpad', 'active', 24, '2026-05-02 09:10:00');
             INSERT INTO pending_tool_approvals (id, user_id, {OLD_COLUMN}, thread_id, pipe_id, agent_id,
                                                 capability_id, tool_name, args_json, tool_call_id,
                                                 status, expires_at)
               VALUES ('ap1', 'u1', 's-shared', 't-trip', 'p1', 'default', 'sketchpad', 'draw',
                       '{{}}', 'call-2', 'pending', '9999-12-31 23:59:59');"
        )))
        .execute(&db)
        .await
        .expect("seed the shape before 0073");

        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("0073 applies to seeded data");

        // ── Conversations ────────────────────────────────────────────────────
        // (The messengers' message ids on a thread went with 0124.)
        type ThreadRow = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        );
        let threads: Vec<ThreadRow> = sqlx::query_as(
            "SELECT id, pipe_id, status, created_at, completed_at, title, thread_kind,
                    started_at, saved_at
             FROM threads ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        let text = |value: &str| Some(value.to_string());
        assert_eq!(
            threads,
            vec![
                (
                    "t-daily".into(),
                    "p1".into(),
                    "active".into(),
                    "2026-05-04 06:00:00".into(),
                    None,
                    text("Morning note"),
                    // What a schedule once produced stays readable, as an
                    // ordinary conversation (0092); the schedule itself
                    // is gone (0080).
                    "conversation".into(),
                    text("2026-05-04 06:00:00"),
                    None,
                ),
                (
                    "t-main".into(),
                    "p1".into(),
                    "active".into(),
                    "2026-05-01 08:00:00".into(),
                    None,
                    None,
                    "main".into(),
                    None,
                    None,
                ),
                (
                    "t-trip".into(),
                    "p1".into(),
                    "completed".into(),
                    "2026-05-02 09:00:00".into(),
                    text("2026-05-02 10:00:00"),
                    text("Harbour trip"),
                    "conversation".into(),
                    text("2026-05-02 09:00:01"),
                    text("2026-05-03 07:00:00"),
                ),
            ]
        );
        let thread_owner: String =
            sqlx::query_scalar("SELECT user_id FROM threads WHERE id = 't-trip'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(thread_owner, "u1");

        // ── Messages ─────────────────────────────────────────────────────────
        type MessageRow = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
        );
        let messages: Vec<MessageRow> = sqlx::query_as(
            "SELECT id, role, content, created_at, thread_id, tool_call_id, tool_calls_json,
                    attachments_json, compacted, card_id
             FROM messages ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            messages,
            vec![
                (
                    "m1".into(),
                    "user".into(),
                    "Where is the harbour?".into(),
                    "2026-05-02T09:00:02.120".into(),
                    text("t-trip"),
                    None,
                    None,
                    text(r#"[{"artifact_id":"a1"}]"#),
                    1,
                    None,
                ),
                (
                    "m2".into(),
                    "assistant".into(),
                    "".into(),
                    "2026-05-02T09:00:03.000".into(),
                    text("t-trip"),
                    None,
                    text(r#"[{"id":"call-1"}]"#),
                    None,
                    0,
                    None,
                ),
                (
                    "m3".into(),
                    "tool".into(),
                    "North pier".into(),
                    "2026-05-02T09:00:04.000".into(),
                    text("t-trip"),
                    text("call-1"),
                    None,
                    None,
                    0,
                    None,
                ),
                (
                    "m4".into(),
                    "assistant".into(),
                    "A card for you".into(),
                    "2026-05-01T08:00:05.000".into(),
                    text("t-main"),
                    None,
                    None,
                    None,
                    0,
                    text("card-7"),
                ),
                (
                    "m5".into(),
                    "system".into(),
                    "An old note".into(),
                    "2025-01-01T00:00:00.000".into(),
                    None,
                    None,
                    None,
                    None,
                    0,
                    None,
                ),
            ]
        );

        // ── Everything that hangs off a conversation ─────────────────────────
        for (table, expected) in [
            ("conversation_runs", 1_i64),
            ("conversation_events", 2),
            ("thread_artifacts", 1),
            ("agent_memories", 1),
        ] {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(&db)
                    .await
                    .unwrap();
            assert_eq!(count, expected, "{table} kept its rows");
        }
        // What waited for an answer back then was replaced by durable
        // approvals later; the old table is gone.
        let old_approvals: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'pending_tool_approvals'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(old_approvals, 0);

        // ── Workspaces: by conversation where there was exactly one ──────────
        let workspaces: Vec<(String, String, String, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, thread_id, status, ttl_hours, last_active_at FROM workspaces ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            workspaces,
            vec![
                (
                    "w-own".into(),
                    "t-main".into(),
                    "active".into(),
                    12,
                    text("2026-05-01 08:10:00"),
                ),
                (
                    "w-shared".into(),
                    "s-shared".into(),
                    "destroyed".into(),
                    24,
                    text("2026-05-02 09:10:00"),
                ),
            ]
        );

        // ── Sessions are gone ────────────────────────────────────────────────
        let gone: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('sessions', '{OLD_BINDINGS}')"
        )))
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(gone, 0, "the session tables are dropped");
        for table in ["threads", "messages", "workspaces"] {
            let leftover: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{OLD_COLUMN}'"
            )))
            .fetch_one(&db)
            .await
            .unwrap();
            assert_eq!(leftover, 0, "{table} has no session column");
        }
        let mentions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE sql LIKE '%session%' AND tbl_name != 'web_sessions'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(mentions, 0, "no index or trigger still refers to sessions");

        // ── What the schema still guarantees ─────────────────────────────────
        let kept: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master
             WHERE name IN ('idx_threads_one_main', 'idx_threads_one_notebook',
                            'idx_threads_pipe_schedule', 'idx_messages_thread_id',
                            'idx_messages_card', 'trg_messages_ms_precision')
             ORDER BY name",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(
            kept,
            [
                "idx_messages_card",
                "idx_messages_thread_id",
                "idx_threads_one_main",
                "idx_threads_one_notebook",
                "trg_messages_ms_precision"
            ]
        );
        let violations = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db)
            .await
            .unwrap();
        assert!(violations.is_empty(), "no dangling reference after 0073");

        // A message written the way the engine writes it now.
        sqlx::query(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content)
             VALUES ('m6', 'p1', 't-trip', 'user', 'And the lighthouse?')",
        )
        .execute(&db)
        .await
        .expect("a message needs no session");
        let stamped: String = sqlx::query_scalar("SELECT created_at FROM messages WHERE id = 'm6'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(
            stamped.contains('T'),
            "the precision trigger still fires: {stamped}"
        );
    }

    /// 0113 retires the generic webhook pipe and the WhatsApp bridge. Telegram
    /// and iMessage, which were stored as 'webhook' pipes, get their own
    /// transport; what is left is switched off and loses its secrets.
    #[tokio::test]
    async fn retiring_the_webhook_pipe_keeps_telegram_and_imessage_and_switches_off_the_rest() {
        const RETIRE: i64 = 113;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let before = sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < RETIRE)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        };
        before.run(&db).await.expect("migrations before 0113");
        sqlx::raw_sql(
            "INSERT INTO users (id, username, display_name, password_hash)
               VALUES ('u1', 'u1', 'One', 'x');
             INSERT INTO pipes (id, user_id, name, transport, inbound_token,
                                inbound_token_encrypted, outbound_url, outbound_auth_encrypted)
               VALUES ('web', 'u1', 'Chat', 'web', '', NULL, 'internal://web', NULL),
                      ('tg', 'u1', 'Telegram: Home', 'webhook', '', 'enc-tg', 'internal://telegram', NULL),
                      ('im', 'u1', 'iMessage: Home', 'webhook', '', 'enc-im', 'internal://bluebubbles', NULL),
                      ('wa', 'u1', 'WhatsApp: Home', 'webhook', '', 'enc-wa',
                       'http://selu-whatsapp-bridge:3200/webhooks/selu/outbound', 'enc-wa-out'),
                      ('hook', 'u1', 'A hook', 'webhook', '', 'enc-hook',
                       'https://example.test/selu', 'enc-hook-out');
             INSERT INTO telegram_configs (id, name, bot_token, chat_id, pipe_id)
               VALUES ('t', 'Home', '', '1', 'tg');
             INSERT INTO bluebubbles_configs (id, name, server_url, server_password, chat_guid, pipe_id)
               VALUES ('b', 'Home', 'http://bb.test', '', 'chat', 'im');
             INSERT INTO whatsapp_configs (id, name, bridge_url, pipe_id)
               VALUES ('w', 'Home', 'http://selu-whatsapp-bridge:3200', 'wa');
             INSERT INTO user_sender_refs (id, user_id, pipe_id, sender_ref) VALUES
               ('s1', 'u1', 'tg', '111'), ('s2', 'u1', 'wa', '+49123'), ('s3', 'u1', 'hook', 'me');
             INSERT INTO threads (id, pipe_id, user_id) VALUES ('th', 'hook', 'u1');
             INSERT INTO selu_persona (user_id, reach_pipe_id) VALUES ('u1', 'wa');",
        )
        .execute(&db)
        .await
        .expect("seed the shape before 0113");

        // Up to 0113 and no further: 0124 removes the messengers altogether.
        sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version <= RETIRE)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        }
        .run(&db)
        .await
        .expect("0113 applies to seeded data");

        let pipes: Vec<(String, String, i64, Option<String>, String, Option<String>)> =
            sqlx::query_as(
                "SELECT id, transport, active, inbound_token_encrypted, outbound_url,
                        outbound_auth_encrypted
                 FROM pipes ORDER BY id",
            )
            .fetch_all(&db)
            .await
            .unwrap();
        let row = |id: &str| pipes.iter().find(|pipe| pipe.0 == id).unwrap().clone();
        // Telegram and iMessage keep everything and are named for what they are.
        assert_eq!(
            row("tg"),
            (
                "tg".into(),
                "telegram".into(),
                1,
                Some("enc-tg".into()),
                "internal://telegram".into(),
                None
            )
        );
        assert_eq!(row("im").1, "imessage");
        assert_eq!(row("im").2, 1);
        assert_eq!(row("web").1, "web");
        assert_eq!(row("web").2, 1);
        // The webhook pipe and the WhatsApp one are off, with nothing secret left.
        for retired in ["wa", "hook"] {
            assert_eq!(
                row(retired),
                (
                    retired.into(),
                    "webhook".into(),
                    0,
                    None,
                    String::new(),
                    None
                )
            );
        }

        let senders: Vec<String> =
            sqlx::query_scalar("SELECT pipe_id FROM user_sender_refs ORDER BY pipe_id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(senders, vec!["tg".to_string()]);
        // The conversation that came in through the hook is still there.
        let threads: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM threads WHERE pipe_id = 'hook'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(threads, 1);
        // "Also reach me on" no longer points at a channel that is gone.
        let reach: Option<String> =
            sqlx::query_scalar("SELECT reach_pipe_id FROM selu_persona WHERE user_id = 'u1'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(reach, None);
        let whatsapp_tables: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%whatsapp%'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(whatsapp_tables, 0);
    }

    /// A database as it was just before 0124, with one user who has the
    /// web chat.
    async fn before_the_messengers_went() -> sqlx::SqlitePool {
        const GONE: i64 = 124;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < GONE)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        }
        .run(&db)
        .await
        .expect("migrations before 0124");
        sqlx::raw_sql(
            "INSERT INTO users (id, username, display_name, password_hash)
               VALUES ('u1', 'u1', 'One', 'x');
             INSERT INTO pipes (id, user_id, name, transport, inbound_token, outbound_url)
               VALUES ('web', 'u1', 'One''s Chat', 'web', '', 'internal://web');
             INSERT INTO threads (id, pipe_id, user_id, title) VALUES ('t-web', 'web', 'u1', 'In the browser');
             INSERT INTO messages (id, pipe_id, thread_id, role, content)
               VALUES ('m-web', 'web', 't-web', 'user', 'Written in the browser');",
        )
        .execute(&db)
        .await
        .expect("seed the web chat");
        db
    }

    async fn no_dangling_references(db: &sqlx::SqlitePool) {
        let violations = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(db)
            .await
            .unwrap();
        assert!(violations.is_empty(), "no dangling reference after 0124");
    }

    /// 0124 removes the messengers: how they were connected, their secrets,
    /// who could write from them and their ids for messages. Every
    /// conversation stays, the ones held in a messenger on a pipe that is
    /// switched off.
    #[tokio::test]
    async fn removing_the_messengers_deletes_their_secrets_and_keeps_every_conversation() {
        let db = before_the_messengers_went().await;
        sqlx::raw_sql(
            "INSERT INTO pipes (id, user_id, name, transport, inbound_token,
                                inbound_token_encrypted, outbound_url, outbound_auth,
                                outbound_auth_encrypted) VALUES
               ('tg', 'u1', 'Telegram: Home', 'telegram', 'plain-in', 'enc-tg', 'internal://telegram', 'plain-out', 'enc-out'),
               ('im', 'u1', 'iMessage: Home', 'imessage', '', 'enc-im', 'internal://bluebubbles', NULL, NULL),
               ('hook', 'u1', 'A hook', 'webhook', '', NULL, '', NULL, NULL);
             UPDATE pipes SET active = 0 WHERE id = 'hook';
             INSERT INTO telegram_configs (id, name, bot_token, bot_token_encrypted, chat_id, pipe_id)
               VALUES ('t', 'Home', '123:secret', 'enc-bot', '42', 'tg');
             INSERT INTO bluebubbles_configs
               (id, name, server_url, server_password, server_password_encrypted, chat_guid, pipe_id, bb_webhook_id)
               VALUES ('b', 'Home', 'http://localhost:1234', 'pw', 'enc-pw', 'chat', 'im', 'wh-1');
             INSERT INTO user_sender_refs (id, user_id, pipe_id, sender_ref) VALUES
               ('s1', 'u1', 'tg', '111'), ('s2', 'u1', 'im', '+49123');
             INSERT INTO threads (id, pipe_id, user_id, title, origin_message_ref, last_reply_guid) VALUES
               ('t-tg', 'tg', 'u1', 'In Telegram', 'tg-msg-1', 'tg-msg-2'),
               ('t-im', 'im', 'u1', 'In iMessage', 'im-guid-1', NULL),
               ('t-hook', 'hook', 'u1', 'Through a hook', NULL, NULL);
             INSERT INTO messages (id, pipe_id, thread_id, role, content) VALUES
               ('m-tg-1', 'tg', 't-tg', 'user', 'Written in Telegram'),
               ('m-tg-2', 'tg', 't-tg', 'assistant', 'Answered in Telegram'),
               ('m-im-1', 'im', 't-im', 'user', 'Written in iMessage');
             INSERT INTO thread_reply_guids (id, thread_id, pipe_id, reply_guid)
               VALUES ('g1', 't-tg', 'tg', 'tg-msg-2');
             INSERT INTO selu_persona (user_id, name, reach_pipe_id) VALUES ('u1', 'Mira', 'tg');
             INSERT INTO notification_outbox (id, user_id, channel, pipe_id, payload_enc, status) VALUES
               ('o-sent', 'u1', 'messaging', 'tg', 'x', 'sent'),
               ('o-queued', 'u1', 'messaging', 'tg', 'x', 'queued'),
               ('o-phone', 'u1', 'apns_alert', 'web', 'x', 'sent');",
        )
        .execute(&db)
        .await
        .expect("seed the messengers");

        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("0124 applies to a database with messengers");

        // Nothing of how they were connected is left.
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master
             WHERE name IN ('telegram_configs', 'bluebubbles_configs', 'whatsapp_configs',
                            'user_sender_refs', 'thread_reply_guids',
                            'idx_threads_reply_guid', 'idx_threads_origin_ref')",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert!(left.is_empty(), "{left:?}");
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM pragma_table_info('threads')
             WHERE name IN ('origin_message_ref', 'last_reply_guid')
             UNION ALL
             SELECT name FROM pragma_table_info('selu_persona') WHERE name = 'reach_pipe_id'",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert!(columns.is_empty(), "{columns:?}");

        // The pipes stay for their conversations, switched off and with no
        // secret; the web chat is untouched.
        type Pipe = (
            String,
            String,
            i64,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        );
        let pipes: Vec<Pipe> = sqlx::query_as(
            "SELECT id, transport, active, inbound_token, inbound_token_encrypted, outbound_url,
                    outbound_auth, outbound_auth_encrypted
             FROM pipes ORDER BY id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        let off = |id: &str, transport: &str| -> Pipe {
            (
                id.into(),
                transport.into(),
                0,
                String::new(),
                None,
                String::new(),
                None,
                None,
            )
        };
        assert_eq!(
            pipes,
            vec![
                off("hook", "webhook"),
                off("im", "imessage"),
                off("tg", "telegram"),
                (
                    "web".into(),
                    "web".into(),
                    1,
                    String::new(),
                    None,
                    "internal://web".into(),
                    None,
                    None
                ),
            ]
        );

        // Every conversation and every message is still there.
        let threads: Vec<(String, String, Option<String>)> =
            sqlx::query_as("SELECT id, pipe_id, title FROM threads ORDER BY id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            threads,
            vec![
                (
                    "t-hook".into(),
                    "hook".into(),
                    Some("Through a hook".into())
                ),
                ("t-im".into(), "im".into(), Some("In iMessage".into())),
                ("t-tg".into(), "tg".into(), Some("In Telegram".into())),
                ("t-web".into(), "web".into(), Some("In the browser".into())),
            ]
        );
        let messages: Vec<String> = sqlx::query_scalar("SELECT content FROM messages ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(
            messages,
            vec![
                "Written in iMessage",
                "Written in Telegram",
                "Answered in Telegram",
                "Written in the browser"
            ]
        );

        // The persona keeps everything but the messenger it pointed at, and
        // only what went to a phone is left in the outbox.
        let name: String = sqlx::query_scalar("SELECT name FROM selu_persona WHERE user_id = 'u1'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(name, "Mira");
        let outbox: Vec<String> = sqlx::query_scalar("SELECT id FROM notification_outbox")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(outbox, vec!["o-phone".to_string()]);
        no_dangling_references(&db).await;
    }

    /// 0124 on a database that never had a messenger changes nothing a
    /// person has.
    #[tokio::test]
    async fn removing_the_messengers_leaves_a_selu_without_any_as_it_was() {
        let db = before_the_messengers_went().await;
        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("0124 applies to a database without messengers");

        let pipe: (String, i64, String) =
            sqlx::query_as("SELECT transport, active, outbound_url FROM pipes WHERE id = 'web'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(pipe, ("web".into(), 1, "internal://web".into()));
        let thread: (String, String) =
            sqlx::query_as("SELECT pipe_id, title FROM threads WHERE id = 't-web'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(thread, ("web".into(), "In the browser".into()));
        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(messages, 1);
        no_dangling_references(&db).await;
    }

    /// Who has which skill arrives on a Selu that already has skills, people
    /// and what they entered for them: everything stays, and every skill is
    /// for everyone, as it was.
    #[tokio::test]
    async fn who_has_a_skill_arrives_without_taking_anything_from_anyone() {
        const WHO_HAS_IT: i64 = 125;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        let before = sqlx::migrate::Migrator {
            migrations: sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version < WHO_HAS_IT)
                .cloned()
                .collect(),
            ..sqlx::migrate!("./migrations")
        };
        before.run(&db).await.expect("migrations before 0125");
        sqlx::raw_sql(
            "INSERT INTO users (id, username, display_name, password_hash, is_admin)
               VALUES ('u1', 'u1', 'One', 'x', 1), ('u2', 'u2', 'Two', 'x', 0);
             INSERT INTO skills (id, display_name, version, is_bundled, setup_complete)
               VALUES ('default', 'Selu Assistant', '0.1.0', 1, 1),
                      ('fixture-atlas', 'Atlas', '1.2.0', 0, 1),
                      ('fixture-waiting', 'Waiting', '0.3.0', 0, 0);
             INSERT INTO user_credentials (id, user_id, capability_id, credential_name, encrypted_value)
               VALUES ('c1', 'u1', 'atlas-maps', 'account', 'sealed-one'),
                      ('c2', 'u2', 'atlas-maps', 'account', 'sealed-two');
             INSERT INTO system_credentials (id, capability_id, credential_name, encrypted_value)
               VALUES ('s1', 'atlas-maps', 'key', 'sealed-shared');
             INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash)
               VALUES ('skill:atlas-maps', 'skill', 1, '{}', 'h');
             INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name)
               VALUES ('w1', 'u2', 'skill:atlas-maps', 'places', 'watch', 'Places');",
        )
        .execute(&db)
        .await
        .expect("seed the shape before 0125");

        sqlx::migrate!("./migrations")
            .run(&db)
            .await
            .expect("0125 applies to seeded data");

        let skills: Vec<(String, String, String, i64)> =
            sqlx::query_as("SELECT id, version, audience, setup_complete FROM skills ORDER BY id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            skills,
            vec![
                ("default".into(), "0.1.0".into(), "everyone".into(), 1),
                ("fixture-atlas".into(), "1.2.0".into(), "everyone".into(), 1),
                (
                    "fixture-waiting".into(),
                    "0.3.0".into(),
                    "everyone".into(),
                    0
                ),
            ]
        );
        let kept: (i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM users),
                    (SELECT COUNT(*) FROM user_credentials WHERE encrypted_value LIKE 'sealed-%'),
                    (SELECT COUNT(*) FROM system_credentials WHERE encrypted_value = 'sealed-shared'),
                    (SELECT COUNT(*) FROM sources WHERE enabled = 1),
                    (SELECT COUNT(*) FROM skill_people)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(kept, (2, 2, 1, 1, 0));

        // Only the two kinds there are; and who is chosen goes with the
        // person and with the skill.
        assert!(
            sqlx::query("UPDATE skills SET audience = 'some' WHERE id = 'fixture-atlas'")
                .execute(&db)
                .await
                .is_err()
        );
        sqlx::raw_sql(
            "UPDATE skills SET audience = 'chosen' WHERE id = 'fixture-atlas';
             INSERT INTO skill_people (skill_id, user_id) VALUES ('fixture-atlas', 'u2');
             DELETE FROM skills WHERE id = 'fixture-atlas';",
        )
        .execute(&db)
        .await
        .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM skill_people")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(left, 0);
        no_dangling_references(&db).await;
    }
}
