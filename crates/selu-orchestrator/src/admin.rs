use anyhow::{Context, Result, bail};
use argon2::{Argon2, password_hash::PasswordHasher};
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::SqlitePool;
use std::io::{self, BufRead};

pub enum AdminCommand {
    Help,
    ResetPassword {
        username: String,
    },
    /// Play a recorded day through the proactive funnel in a scratch database.
    Replay(crate::proactive::replay::Options),
    /// Write the signals of the last days out as a fixture a replay can play.
    Record(crate::proactive::record::Options),
}

pub fn parse(args: &[String]) -> Result<Option<AdminCommand>> {
    if args.is_empty() {
        return Ok(None);
    }

    Ok(Some(parse_args(args)?))
}

pub async fn run(cmd: AdminCommand, db: &SqlitePool) -> Result<()> {
    match cmd {
        AdminCommand::Help => Ok(()),
        AdminCommand::ResetPassword { username } => reset_password(db, &username).await,
        AdminCommand::Replay(_) => bail!("a replay runs on its own scratch database"),
        AdminCommand::Record(options) => {
            println!("{}", crate::proactive::record::run(db, &options).await?);
            Ok(())
        }
    }
}

pub fn print_usage() {
    println!("{}", usage());
}

fn parse_args(args: &[String]) -> Result<AdminCommand> {
    if args.is_empty() {
        bail!(usage());
    }

    if args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return Ok(AdminCommand::Help);
    }

    if args[0] == "proactive" {
        return parse_proactive(&args[1..]);
    }

    if args[0] != "reset-password" {
        bail!(usage());
    }

    let mut username: Option<String> = None;
    let mut password_stdin = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--username" | "-u" => {
                i += 1;
                if i >= args.len() {
                    bail!("Missing value for --username\n\n{}", usage());
                }
                username = Some(args[i].trim().to_string());
            }
            "--password-stdin" => {
                password_stdin = true;
            }
            "--help" | "-h" => return Ok(AdminCommand::Help),
            other => bail!("Unknown option: {other}\n\n{}", usage()),
        }
        i += 1;
    }

    let username = username
        .filter(|u| !u.is_empty())
        .context("Missing required --username")?;

    if !password_stdin {
        bail!("Missing required --password-stdin\n\n{}", usage());
    }

    Ok(AdminCommand::ResetPassword { username })
}

fn parse_record(args: &[String]) -> Result<AdminCommand> {
    let mut options = crate::proactive::record::Options::default();
    let mut out: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--days" => {
                i += 1;
                let days = args
                    .get(i)
                    .and_then(|days| days.parse::<i64>().ok())
                    .filter(|days| (1..=90).contains(days));
                let Some(days) = days else {
                    bail!("--days needs a number from 1 to 90\n\n{}", usage());
                };
                options.days = days;
            }
            "--user" => {
                i += 1;
                let Some(user) = args.get(i) else {
                    bail!("Missing value for --user\n\n{}", usage());
                };
                options.user = Some(user.trim().to_string());
            }
            "--help" | "-h" => return Ok(AdminCommand::Help),
            other if other.starts_with("--") => bail!("Unknown option: {other}\n\n{}", usage()),
            path if out.is_none() => out = Some(path.to_string()),
            other => bail!("Unexpected argument: {other}\n\n{}", usage()),
        }
        i += 1;
    }
    let Some(out) = out else {
        bail!("Missing the file to write\n\n{}", usage());
    };
    options.out = out.into();
    Ok(AdminCommand::Record(options))
}

fn parse_proactive(args: &[String]) -> Result<AdminCommand> {
    if args.first().map(String::as_str) == Some("record") {
        return parse_record(&args[1..]);
    }
    if args.first().map(String::as_str) != Some("replay") {
        bail!(usage());
    }
    let mut options = crate::proactive::replay::Options::default();
    let mut fixture: Option<String> = None;
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--live" => options.live = true,
            "--no-closer-look" => options.no_closer_look = true,
            "--all" => options.all = true,
            "--keep" => options.keep = true,
            "--user" => {
                i += 1;
                let Some(user) = args.get(i) else {
                    bail!("Missing value for --user\n\n{}", usage());
                };
                options.user = Some(user.trim().to_string());
            }
            "--limit" => {
                i += 1;
                let limit = args
                    .get(i)
                    .and_then(|limit| limit.parse::<usize>().ok())
                    .filter(|limit| *limit > 0);
                let Some(limit) = limit else {
                    bail!("--limit needs a number above zero\n\n{}", usage());
                };
                options.limit = Some(limit);
            }
            "--help" | "-h" => return Ok(AdminCommand::Help),
            other if other.starts_with("--") => bail!("Unknown option: {other}\n\n{}", usage()),
            path if fixture.is_none() => fixture = Some(path.to_string()),
            other => bail!("Unexpected argument: {other}\n\n{}", usage()),
        }
        i += 1;
    }
    let Some(fixture) = fixture else {
        bail!("Missing the fixture file\n\n{}", usage());
    };
    options.fixture = fixture.into();
    Ok(AdminCommand::Replay(options))
}

fn usage() -> &'static str {
    "Usage:
  selu-orchestrator reset-password --username <username> --password-stdin
  selu-orchestrator proactive replay <fixture.json> [--live] [--no-closer-look]
                                     [--user <name>] [--limit <n>] [--all] [--keep]
  selu-orchestrator proactive record <out.json> [--days <1-90>] [--user <username>]

Examples:
  echo 'new-very-long-password' | selu-orchestrator reset-password --username alice --password-stdin

  # Play recorded signals through triage and the closer look. Nothing is sent
  # and the real database is not changed. Without --live no AI service is asked.
  selu-orchestrator proactive replay tests/fixtures/replay/s5-triage.json
  selu-orchestrator proactive replay day.json --live --user maya --limit 30

  # Write what really came in during the last two weeks, with what was done
  # with it, as a file a replay can play. The database is only read.
  selu-orchestrator proactive record two-weeks.json --days 14"
}

async fn reset_password(db: &SqlitePool, username: &str) -> Result<()> {
    let password = read_password_from_stdin()?;
    if password.len() < 8 {
        bail!("Password must be at least 8 characters long.");
    }

    let hash = hash_password(&password)?;

    let mut tx = db.begin().await.context("Failed to start DB transaction")?;

    let row = sqlx::query!("SELECT id FROM users WHERE username = ?", username)
        .fetch_optional(&mut *tx)
        .await
        .context("Failed to load user")?;

    let Some(row) = row else {
        bail!("User '{username}' not found.");
    };
    let user_id = row.id.context("User record missing ID")?;

    sqlx::query!(
        "UPDATE users SET password_hash = ? WHERE id = ?",
        hash,
        user_id
    )
    .execute(&mut *tx)
    .await
    .context("Failed to update password")?;

    let deleted = sqlx::query!("DELETE FROM web_sessions WHERE user_id = ?", user_id)
        .execute(&mut *tx)
        .await
        .context("Failed to revoke web sessions")?
        .rows_affected();

    tx.commit()
        .await
        .context("Failed to commit password reset")?;

    println!("Password reset for user '{username}'. Revoked {deleted} active web session(s).");
    Ok(())
}

fn read_password_from_stdin() -> Result<String> {
    let mut line = String::new();
    let mut stdin = io::stdin().lock();
    let bytes = stdin
        .read_line(&mut line)
        .context("Failed to read password from stdin")?;
    if bytes == 0 {
        bail!("No password received on stdin.");
    }
    Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
}

fn hash_password(password: &str) -> Result<String> {
    let sys_rng = SystemRandom::new();
    let mut salt_bytes = [0u8; 16];
    if sys_rng.fill(&mut salt_bytes).is_err() {
        bail!("Failed to generate random salt");
    }
    match Argon2::default().hash_password_with_salt(password.as_bytes(), &salt_bytes) {
        Ok(h) => Ok(h.to_string()),
        Err(_) => bail!("Argon2 password hashing failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::{hash_password, parse_args};
    use argon2::{
        Argon2,
        password_hash::{PasswordVerifier, phc::PasswordHash},
    };

    #[test]
    fn parse_proactive_replay_args() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let Ok(super::AdminCommand::Replay(options)) = parse_args(&args(&[
            "proactive",
            "replay",
            "day.json",
            "--live",
            "--user",
            "maya",
            "--limit",
            "30",
            "--no-closer-look",
            "--all",
            "--keep",
        ])) else {
            panic!("a replay command");
        };
        assert_eq!(options.fixture, std::path::PathBuf::from("day.json"));
        assert!(options.live && options.no_closer_look && options.all && options.keep);
        assert_eq!(options.user.as_deref(), Some("maya"));
        assert_eq!(options.limit, Some(30));

        // The plain form asks no AI service and plays everything.
        let Ok(super::AdminCommand::Replay(plain)) =
            parse_args(&args(&["proactive", "replay", "day.json"]))
        else {
            panic!("a replay command");
        };
        assert!(!plain.live && !plain.no_closer_look && plain.limit.is_none());

        let Ok(super::AdminCommand::Record(record)) = parse_args(&args(&[
            "proactive",
            "record",
            "out.json",
            "--days",
            "7",
            "--user",
            "maya",
        ])) else {
            panic!("a record command");
        };
        assert_eq!(record.out, std::path::PathBuf::from("out.json"));
        assert_eq!((record.days, record.user.as_deref()), (7, Some("maya")));
        assert!(parse_args(&args(&["proactive", "record"])).is_err());
        assert!(parse_args(&args(&["proactive", "record", "o.json", "--days", "0"])).is_err());

        for bad in [
            &["proactive"][..],
            &["proactive", "replay"],
            &["proactive", "replay", "a.json", "b.json"],
            &["proactive", "replay", "a.json", "--limit", "0"],
            &["proactive", "replay", "a.json", "--user"],
            &["proactive", "replay", "a.json", "--send"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn password_hashes_remain_verifiable_and_use_random_salts() {
        let first = hash_password("dependency-regression-password").unwrap();
        let second = hash_password("dependency-regression-password").unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with("$argon2id$v=19$"));
        let parsed = PasswordHash::new(&first).unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"dependency-regression-password", &parsed)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong-password", &parsed)
                .is_err()
        );
    }

    #[test]
    fn verifies_legacy_argon2id_phc_hash() {
        // Known-answer vector also supported by argon2 0.5; existing stored
        // PHC strings must remain usable without forcing password resets.
        let hash = PasswordHash::new(
            "$argon2id$v=19$m=256,t=2,p=1$c29tZXNhbHQ$nf65EOgLrQMR/uIPnA4rEsF5h7TKyQwu9U1bMCHGi/4",
        )
        .unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"password", &hash)
                .is_ok()
        );
    }

    #[test]
    fn parse_reset_password_args() {
        let args = vec![
            "reset-password".to_string(),
            "--username".to_string(),
            "alice".to_string(),
            "--password-stdin".to_string(),
        ];
        let res = parse_args(&args);
        assert!(res.is_ok());
    }

    #[test]
    fn parse_requires_password_stdin() {
        let args = vec![
            "reset-password".to_string(),
            "--username".to_string(),
            "alice".to_string(),
        ];
        let res = parse_args(&args);
        assert!(res.is_err());
    }
}
