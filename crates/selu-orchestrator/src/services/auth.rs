use anyhow::{Context, Result, anyhow};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use chrono::{DateTime, Duration, Utc};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

pub const SESSION_COOKIE: &str = "selu_session";
/// A sign-in on the web ends after this many days without any use. Every use
/// pushes the end out again, so somebody who keeps using Selu stays signed in.
pub const SESSION_IDLE_DAYS: i64 = 90;
/// How often a sign-in in use is pushed out. Once a day keeps the write (and
/// the fresh cookie) off almost every request.
const SESSION_EXTEND_EVERY_HOURS: i64 = 24;
const SESSION_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

tokio::task_local! {
    /// Set while a request is being answered when that request's sign-in was
    /// pushed out, so the answer can carry the cookie with its new lifetime.
    static SESSION_EXTENDED: std::cell::Cell<bool>;
}

/// Run `work` and report whether a sign-in was extended while it ran. The
/// caller then sends the session cookie again: the browser's copy must live as
/// long as the row does.
pub async fn noting_extension<F: Future>(work: F) -> (F::Output, bool) {
    SESSION_EXTENDED
        .scope(std::cell::Cell::new(false), async move {
            let output = work.await;
            (output, SESSION_EXTENDED.with(std::cell::Cell::get))
        })
        .await
}

/// User information resolved from a valid session.
/// Shared by page, JSON API, and mobile authentication.
#[derive(Debug, Clone, Serialize)]
pub struct SessionUser {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
    pub language: String,
    pub timezone: String,
}

#[derive(Debug)]
pub struct SessionGrant {
    pub session_id: String,
    pub user: SessionUser,
}

#[derive(Debug)]
pub enum SetupOutcome {
    Created(SessionGrant),
    AlreadyConfigured,
}

/// Resolve a session ID against the database. A valid sign-in that was not
/// extended within the last day is pushed out to [`SESSION_IDLE_DAYS`] from
/// now, so use keeps it alive.
pub async fn resolve_session(db: &SqlitePool, session_id: &str) -> Result<Option<SessionUser>> {
    resolve_session_at(db, session_id, Utc::now()).await
}

async fn resolve_session_at(
    db: &SqlitePool,
    session_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<SessionUser>> {
    let now_text = now.format(SESSION_TIME_FORMAT).to_string();
    let row = sqlx::query(
        r#"SELECT ws.user_id, ws.expires_at, u.username, u.display_name, u.is_admin,
                  u.language, u.timezone
           FROM web_sessions ws
           JOIN users u ON u.id = ws.user_id
           WHERE ws.id = ? AND ws.expires_at > ?"#,
    )
    .bind(session_id)
    .bind(&now_text)
    .fetch_optional(db)
    .await
    .context("failed to validate web session")?;

    use sqlx::Row;
    let Some(row) = row else {
        return Ok(None);
    };
    let user = SessionUser {
        user_id: row.try_get("user_id")?,
        username: row.try_get("username")?,
        display_name: row.try_get("display_name")?,
        is_admin: row.try_get::<i64, _>("is_admin")? != 0,
        language: row.try_get("language")?,
        timezone: row.try_get("timezone")?,
    };
    let expires_at: String = row.try_get("expires_at")?;

    // The end of a sign-in is always "last extension + idle days", so a row
    // ending sooner than this was last extended more than a day ago. The
    // timestamps are fixed-width, so comparing the text compares the time.
    let extend_if_before = (now + Duration::days(SESSION_IDLE_DAYS)
        - Duration::hours(SESSION_EXTEND_EVERY_HOURS))
    .format(SESSION_TIME_FORMAT)
    .to_string();
    if expires_at < extend_if_before {
        // The conditions are repeated in the statement: of several requests
        // arriving together only one extends, and a sign-in that was removed
        // in the meantime is not brought back.
        let extended = sqlx::query(
            "UPDATE web_sessions SET expires_at = ?
             WHERE id = ? AND expires_at > ? AND expires_at < ?",
        )
        .bind(session_expiry_from(now))
        .bind(session_id)
        .bind(&now_text)
        .bind(&extend_if_before)
        .execute(db)
        .await;
        match extended {
            Ok(done) if done.rows_affected() > 0 => {
                // Outside a request (no scope) there is no cookie to renew.
                let _ = SESSION_EXTENDED.try_with(|flag| flag.set(true));
            }
            Ok(_) => {}
            // The person is signed in either way; the next request tries again.
            Err(error) => tracing::warn!("Could not extend a web session: {error:#}"),
        }
    }
    Ok(Some(user))
}

pub async fn users_exist(db: &SqlitePool) -> Result<bool> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await
        .context("failed to inspect authentication setup state")?;
    Ok(count > 0)
}

pub async fn login(
    db: &SqlitePool,
    username: &str,
    password: &str,
) -> Result<Option<SessionGrant>> {
    use sqlx::Row;

    let username = username.trim();
    let row = sqlx::query(
        "SELECT id, username, display_name, password_hash, is_admin, language, timezone FROM users WHERE username = ?",
    )
    .bind(username)
    .fetch_optional(db)
    .await
    .context("failed to look up login user")?;

    let Some(row) = row else {
        return Ok(None);
    };
    let password_hash: String = row
        .try_get("password_hash")
        .context("failed to decode password hash")?;
    let Ok(hash) = PasswordHash::new(&password_hash) else {
        return Ok(None);
    };
    if Argon2::default()
        .verify_password(password.as_bytes(), &hash)
        .is_err()
    {
        return Ok(None);
    }

    let user = SessionUser {
        user_id: row.try_get("id").context("failed to decode user id")?,
        username: row
            .try_get("username")
            .context("failed to decode username")?,
        display_name: row
            .try_get("display_name")
            .context("failed to decode display name")?,
        is_admin: row
            .try_get::<i64, _>("is_admin")
            .context("failed to decode admin flag")?
            != 0,
        language: row
            .try_get("language")
            .context("failed to decode language")?,
        timezone: row
            .try_get("timezone")
            .context("failed to decode timezone")?,
    };
    let session_id = create_session(db, &user.user_id).await?;
    Ok(Some(SessionGrant { session_id, user }))
}

pub async fn create_session(db: &SqlitePool, user_id: &str) -> Result<String> {
    let session_id = Uuid::new_v4().to_string();
    let expires_at = session_expiry();
    sqlx::query("INSERT INTO web_sessions (id, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(&session_id)
        .bind(user_id)
        .bind(expires_at)
        .execute(db)
        .await
        .context("failed to create web session")?;
    Ok(session_id)
}

pub async fn delete_session(db: &SqlitePool, session_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM web_sessions WHERE id = ?")
        .bind(session_id)
        .execute(db)
        .await
        .context("failed to delete web session")?;
    Ok(())
}

/// Atomically creates the first administrator, their default web pipe, provider
/// catalogue entries, and the automatic login session. `BEGIN IMMEDIATE`
/// acquires SQLite's write lock before checking the user table, so concurrent
/// setup attempts serialize and only one can create the first user.
pub async fn setup_first_admin(
    db: &SqlitePool,
    username: &str,
    display_name: &str,
    password: &str,
    language: &str,
) -> Result<SetupOutcome> {
    let username = username.trim();
    if username.is_empty() || password.is_empty() {
        return Err(anyhow!("username and password are required"));
    }
    let display_name = if display_name.trim().is_empty() {
        username
    } else {
        display_name.trim()
    };
    let language = if language.eq_ignore_ascii_case("de") {
        "de"
    } else {
        "en"
    };
    let password_hash = hash_password(password)?;
    let user_id = Uuid::new_v4().to_string();
    let session_id = Uuid::new_v4().to_string();
    let expires_at = session_expiry();

    let mut tx = db
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin first-admin setup transaction")?;

    let inserted = sqlx::query(
        r#"INSERT INTO users (id, username, display_name, password_hash, is_admin, language)
           SELECT ?, ?, ?, ?, 1, ?
           WHERE NOT EXISTS (SELECT 1 FROM users)"#,
    )
    .bind(&user_id)
    .bind(username)
    .bind(display_name)
    .bind(password_hash)
    .bind(language)
    .execute(&mut *tx)
    .await
    .context("failed to create first administrator")?;

    if inserted.rows_affected() == 0 {
        tx.rollback()
            .await
            .context("failed to close rejected setup transaction")?;
        return Ok(SetupOutcome::AlreadyConfigured);
    }

    let pipe_id = Uuid::new_v4().to_string();
    let pipe_name = format!("{}'s Chat", display_name);
    sqlx::query(
        r#"INSERT INTO pipes
           (id, user_id, name, transport, inbound_token, outbound_url, default_agent_id)
           VALUES (?, ?, ?, 'web', ?, 'internal://web', NULL)"#,
    )
    .bind(pipe_id)
    .bind(&user_id)
    .bind(pipe_name)
    .bind("")
    .execute(&mut *tx)
    .await
    .context("failed to create first administrator web pipe")?;

    for (id, name, base_url) in [
        ("bedrock", "Amazon Bedrock", ""),
        ("anthropic", "Anthropic Claude", ""),
        ("openai", "OpenAI", ""),
        ("grok", "xAI Grok", "https://api.x.ai"),
    ] {
        sqlx::query(
            r#"INSERT OR IGNORE INTO llm_providers
               (id, display_name, api_key_encrypted, base_url, active)
               VALUES (?, ?, '', ?, 1)"#,
        )
        .bind(id)
        .bind(name)
        .bind(base_url)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to seed provider {id}"))?;
    }

    sqlx::query("INSERT INTO web_sessions (id, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(&session_id)
        .bind(&user_id)
        .bind(expires_at)
        .execute(&mut *tx)
        .await
        .context("failed to create first administrator session")?;

    tx.commit()
        .await
        .context("failed to commit first-admin setup")?;

    Ok(SetupOutcome::Created(SessionGrant {
        session_id,
        user: SessionUser {
            user_id,
            username: username.to_string(),
            display_name: display_name.to_string(),
            is_admin: true,
            language: language.to_string(),
            timezone: "UTC".to_string(),
        },
    }))
}

fn hash_password(password: &str) -> Result<String> {
    let rng = SystemRandom::new();
    let mut salt = [0_u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| anyhow!("failed to generate password salt"))?;
    Argon2::default()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| anyhow!("failed to hash password: {error}"))
}

fn session_expiry() -> String {
    session_expiry_from(Utc::now())
}

fn session_expiry_from(now: DateTime<Utc>) -> String {
    (now + Duration::days(SESSION_IDLE_DAYS))
        .format(SESSION_TIME_FORMAT)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_db() -> SqlitePool {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn setup_creates_complete_first_admin_and_session() {
        let db = test_db().await;
        let SetupOutcome::Created(grant) = setup_first_admin(&db, "owner", "Owner", "secret", "en")
            .await
            .unwrap()
        else {
            panic!("setup should create the first user")
        };

        assert!(grant.user.is_admin);
        assert_eq!(grant.user.username, "owner");
        assert_eq!(grant.user.language, "en");
        assert!(
            resolve_session(&db, &grant.session_id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM pipes WHERE user_id = ? AND transport = 'web' AND active = 1",
            )
            .bind(&grant.user.user_id)
            .fetch_one(&db)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM llm_providers")
                .fetch_one(&db)
                .await
                .unwrap(),
            4
        );
    }

    #[tokio::test]
    async fn setup_never_creates_a_second_admin() {
        let db = test_db().await;
        assert!(matches!(
            setup_first_admin(&db, "first", "First", "secret", "en")
                .await
                .unwrap(),
            SetupOutcome::Created(_)
        ));
        assert!(matches!(
            setup_first_admin(&db, "second", "Second", "secret", "de")
                .await
                .unwrap(),
            SetupOutcome::AlreadyConfigured
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
                .fetch_one(&db)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn login_rejects_bad_password_and_creates_valid_session() {
        let db = test_db().await;
        setup_first_admin(&db, "owner", "Owner", "secret", "en")
            .await
            .unwrap();

        assert!(login(&db, "owner", "wrong").await.unwrap().is_none());
        let grant = login(&db, "owner", "secret").await.unwrap().unwrap();
        assert_eq!(grant.user.username, "owner");
        assert!(
            resolve_session(&db, &grant.session_id)
                .await
                .unwrap()
                .is_some()
        );
    }

    async fn signed_in(db: &SqlitePool) -> String {
        let SetupOutcome::Created(grant) = setup_first_admin(db, "owner", "Owner", "secret", "de")
            .await
            .unwrap()
        else {
            panic!("setup should create the first user")
        };
        grant.session_id
    }

    async fn expires_at(db: &SqlitePool, session_id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT expires_at FROM web_sessions WHERE id = ?")
            .bind(session_id)
            .fetch_optional(db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn somebody_who_keeps_using_selu_is_never_signed_out() {
        let db = test_db().await;
        let session = signed_in(&db).await;
        let start = Utc::now();

        // Once a week for two years: far beyond any fixed lifetime.
        for week in 1..=104 {
            let now = start + Duration::weeks(week);
            assert!(
                resolve_session_at(&db, &session, now)
                    .await
                    .unwrap()
                    .is_some(),
                "signed out in week {week}"
            );
            assert_eq!(
                expires_at(&db, &session).await.unwrap(),
                session_expiry_from(now)
            );
        }
    }

    #[tokio::test]
    async fn a_sign_in_ends_after_ninety_days_without_use() {
        let db = test_db().await;
        let session = signed_in(&db).await;
        let start = Utc::now();

        let last_use = start + Duration::days(30);
        assert!(
            resolve_session_at(&db, &session, last_use)
                .await
                .unwrap()
                .is_some()
        );
        // Still there on the 89th day without use; that look counts as use…
        let day_89 = last_use + Duration::days(89);
        assert!(
            resolve_session_at(&db, &session, day_89)
                .await
                .unwrap()
                .is_some()
        );
        // …and 91 days of nothing after it end the sign-in.
        let too_late = day_89 + Duration::days(91);
        assert!(
            resolve_session_at(&db, &session, too_late)
                .await
                .unwrap()
                .is_none()
        );
        // A sign-in that ran out is not revived by being asked about.
        assert_eq!(
            expires_at(&db, &session).await.unwrap(),
            session_expiry_from(day_89)
        );
    }

    #[tokio::test]
    async fn a_sign_in_is_extended_at_most_once_a_day() {
        let db = test_db().await;
        let session = signed_in(&db).await;
        let start = Utc::now();
        let at_sign_in = expires_at(&db, &session).await.unwrap();

        // Use during the first day writes nothing and renews no cookie.
        for hours in [0, 1, 12, 23] {
            let (user, extended) = noting_extension(resolve_session_at(
                &db,
                &session,
                start + Duration::hours(hours),
            ))
            .await;
            assert!(user.unwrap().is_some());
            assert!(!extended, "extended after {hours}h");
            assert_eq!(expires_at(&db, &session).await.unwrap(), at_sign_in);
        }

        // The first use after a day extends, and says so for the cookie.
        let next_day = start + Duration::hours(25);
        let (user, extended) = noting_extension(resolve_session_at(&db, &session, next_day)).await;
        assert!(user.unwrap().is_some());
        assert!(extended);
        assert_eq!(
            expires_at(&db, &session).await.unwrap(),
            session_expiry_from(next_day)
        );

        // A second request right behind it does not extend again.
        let (user, extended) = noting_extension(resolve_session_at(
            &db,
            &session,
            next_day + Duration::seconds(5),
        ))
        .await;
        assert!(user.unwrap().is_some());
        assert!(!extended);
    }

    #[tokio::test]
    async fn a_sign_in_from_before_the_change_is_carried_over_on_its_next_use() {
        let db = test_db().await;
        let session = signed_in(&db).await;
        // What the old seven-day sign-in looked like, two days before its end.
        sqlx::query("UPDATE web_sessions SET expires_at = datetime('now', '+2 days') WHERE id = ?")
            .bind(&session)
            .execute(&db)
            .await
            .unwrap();
        let now = Utc::now();

        let (user, extended) = noting_extension(resolve_session_at(&db, &session, now)).await;
        assert!(user.unwrap().is_some());
        assert!(extended);
        assert_eq!(
            expires_at(&db, &session).await.unwrap(),
            session_expiry_from(now)
        );
    }

    #[tokio::test]
    async fn signing_in_elsewhere_keeps_the_first_sign_in_and_signing_out_ends_only_one() {
        let db = test_db().await;
        let first = signed_in(&db).await;
        let second = login(&db, "owner", "secret")
            .await
            .unwrap()
            .unwrap()
            .session_id;

        assert!(resolve_session(&db, &first).await.unwrap().is_some());
        assert!(resolve_session(&db, &second).await.unwrap().is_some());

        delete_session(&db, &second).await.unwrap();
        assert!(resolve_session(&db, &second).await.unwrap().is_none());
        assert!(resolve_session(&db, &first).await.unwrap().is_some());
    }
}
