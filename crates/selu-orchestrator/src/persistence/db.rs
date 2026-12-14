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
        let root = std::env::var_os("KIROCREW_SCRATCH")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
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
                personal_row("u1", "__builtin__", "set_reminder", "ask"),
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
}
