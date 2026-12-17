//! Adding and removing core's own watches.
//!
//! A user adds a feed or a page by hand, or their Selu does it for them
//! ("tell me when the tickets go on sale"). Either way the result is one
//! `sources` row of a `core:` provider, paced and polled like everything
//! else that is watched. Whoever adds it gives an address and nothing more:
//! core looks once and sees for itself whether it is a feed or a page.
//!
//! A watch the Selu only suggested waits for the user's yes. Their "No
//! thanks" does not delete it: it is kept as declined, out of sight and never
//! looked at, so the Selu does not come up with the same address again. The
//! user asking for that address themselves makes it an ordinary watch.

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::providers::core::fetch::{self, FetchError, Fetched, Validators};
use crate::providers::core::{feed, feed_provider_id, page_provider_id, text, web_watch};

/// A guard against a run that adds watches in a loop, far above what a
/// person follows. Not a limit on the Selu.
pub const MAX_OWN_WATCHES: i64 = 200;
const MAX_NAME_CHARS: usize = 80;
/// How long a watch the Selu only suggested waits for a yes.
const SUGGESTION_DAYS: i64 = 14;

/// Which of core's two watches something is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Feed,
    Page,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feed => "feed",
            Self::Page => "page",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "feed" => Some(Self::Feed),
            "page" => Some(Self::Page),
            _ => None,
        }
    }

    fn provider_id(self) -> String {
        match self {
            Self::Feed => feed_provider_id(),
            Self::Page => page_provider_id(),
        }
    }

    fn decl_id(self) -> &'static str {
        match self {
            Self::Feed => feed::WATCHER,
            Self::Page => web_watch::WATCHER,
        }
    }

    fn of_provider(provider_id: &str) -> Option<Self> {
        if provider_id == feed_provider_id() {
            Some(Self::Feed)
        } else if provider_id == page_provider_id() {
            Some(Self::Page)
        } else {
            None
        }
    }
}

/// Why a watch could not be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddError {
    BadAddress,
    NotPublic,
    Unreachable,
    TooLarge,
    /// A feed was asked for and the address is not one.
    NotAFeed,
    TooMany,
}

impl From<FetchError> for AddError {
    fn from(error: FetchError) -> Self {
        match error {
            FetchError::BadAddress => Self::BadAddress,
            FetchError::NotPublic => Self::NotPublic,
            FetchError::Unreachable => Self::Unreachable,
            FetchError::TooLarge => Self::TooLarge,
        }
    }
}

pub struct NewWatch<'a> {
    pub url: &'a str,
    /// What to call it; the feed's or page's own title when absent.
    pub name: Option<&'a str>,
    /// Only when whoever adds it insists; core sees for itself otherwise.
    pub kind: Option<Kind>,
    /// `user` or `selu`.
    pub created_by: &'a str,
    /// `false`: only suggested. Nothing is fetched and nothing is watched
    /// until the user says yes.
    pub start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnWatch {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub url: String,
    /// Watched now; `false` for something the Selu only suggested.
    pub started: bool,
    pub added_by_selu: bool,
    pub stopped_by_user: bool,
    /// The Selu suggested it and the user said no thanks. It is not shown,
    /// nothing is looked at, and the Selu must not suggest it again.
    pub declined: bool,
}

impl OwnWatch {
    /// The Selu's idea, still waiting for the user's yes or no.
    pub fn is_suggestion(&self) -> bool {
        !self.started && !self.stopped_by_user && !self.declined
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    pub watch: OwnWatch,
    /// It was there already — watched, or only suggested; nothing was added.
    pub existed: bool,
    /// It was being watched before this: nothing changed at all.
    pub already_watched: bool,
}

fn tidy_name(name: &str) -> Option<String> {
    let name: String = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Look at an address once: what it is, and what it calls itself.
async fn look(url: &str, wanted: Option<Kind>) -> Result<(Kind, Option<String>), AddError> {
    let Fetched::Body { text: body, .. } = fetch::get(url, &Validators::default()).await? else {
        return Err(AddError::Unreachable);
    };
    match (feed::parse(&body), wanted) {
        (Some(found), None | Some(Kind::Feed)) => Ok((Kind::Feed, found.title)),
        (None, Some(Kind::Feed)) => Err(AddError::NotAFeed),
        _ => Ok((Kind::Page, text::page_text(&body).0)),
    }
}

async fn find_by_target(db: &SqlitePool, user_id: &str, target: &str) -> Result<Option<OwnWatch>> {
    let (feeds, pages) = (feed_provider_id(), page_provider_id());
    let id = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM sources
           WHERE user_id = ? AND target = ? AND mode = 'watch' AND provider_id IN (?, ?)"#,
        user_id,
        target,
        feeds,
        pages
    )
    .fetch_optional(db)
    .await?;
    match id {
        Some(id) => get(db, user_id, &id).await,
        None => Ok(None),
    }
}

/// One of the user's own watches, by its id.
pub async fn get(db: &SqlitePool, user_id: &str, source_id: &str) -> Result<Option<OwnWatch>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", provider_id, name, target, created_by,
                  enabled as "enabled: bool", stopped_by_user as "stopped: bool",
                  declined_at IS NOT NULL as "declined!: bool"
           FROM sources WHERE id = ? AND user_id = ? AND mode = 'watch'"#,
        source_id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|row| {
        Some(OwnWatch {
            kind: Kind::of_provider(&row.provider_id)?,
            id: row.id,
            name: row.name,
            url: row.target,
            started: row.enabled,
            added_by_selu: row.created_by == "selu",
            stopped_by_user: row.stopped,
            declined: row.declined,
        })
    }))
}

/// Every feed and page this user's Selu watches or has suggested —
/// including what the user said no thanks to, so that the Selu knows.
pub async fn list(db: &SqlitePool, user_id: &str) -> Result<Vec<OwnWatch>> {
    let (feeds, pages) = (feed_provider_id(), page_provider_id());
    let ids = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM sources
           WHERE user_id = ? AND mode = 'watch' AND provider_id IN (?, ?)
           ORDER BY created_at, id"#,
        user_id,
        feeds,
        pages
    )
    .fetch_all(db)
    .await?;
    let mut found = Vec::new();
    for id in ids {
        if let Some(watch) = get(db, user_id, &id).await? {
            found.push(watch);
        }
    }
    Ok(found)
}

/// Start watching something that was only suggested: look at it once, see
/// what it is, and let core pace it from now on. This is the user's yes —
/// also to something they had said no thanks to before. `None` when it is
/// not one of the user's own watches.
pub async fn start(db: &SqlitePool, user_id: &str, source_id: &str) -> Result<Option<OwnWatch>> {
    let Some(watch) = get(db, user_id, source_id).await? else {
        return Ok(None);
    };
    if watch.started {
        return Ok(Some(watch));
    }
    // If it cannot be looked at right now it starts as what it was taken
    // for; the first poll says what is wrong.
    let kind = look(&watch.url, None)
        .await
        .map_or(watch.kind, |(kind, _)| kind);
    let (provider_id, decl_id) = (kind.provider_id(), kind.decl_id());
    sqlx::query!(
        "UPDATE sources SET enabled = 1, declined_at = NULL, provider_id = ?, decl_id = ?,
                cursor_json = NULL, next_poll_at = NULL, poll_every_s = NULL, failures = 0,
                last_error = NULL
         WHERE id = ? AND user_id = ?",
        provider_id,
        decl_id,
        source_id,
        user_id
    )
    .execute(db)
    .await?;
    get(db, user_id, source_id).await
}

/// Add a feed or a page for a user. Adding the same address twice changes
/// nothing; adding one that was only suggested starts it, and so does
/// adding one the user had said no thanks to — but only suggesting that one
/// again changes nothing: it stays declined.
pub async fn add(
    db: &SqlitePool,
    user_id: &str,
    new: &NewWatch<'_>,
) -> Result<Result<Added, AddError>> {
    let url = match fetch::normalise(new.url) {
        Ok(url) => url.to_string(),
        Err(error) => return Ok(Err(error.into())),
    };
    crate::providers::core::ensure(db).await?;
    if let Some(existing) = find_by_target(db, user_id, &url).await? {
        if existing.started || !new.start {
            return Ok(Ok(Added {
                already_watched: existing.started,
                watch: existing,
                existed: true,
            }));
        }
        if existing.declined {
            // Asked for after all: it is whoever asks now who added it.
            let created_by = created_by_of(new);
            sqlx::query!(
                "UPDATE sources SET created_by = ? WHERE id = ? AND user_id = ?",
                created_by,
                existing.id,
                user_id
            )
            .execute(db)
            .await?;
        }
        let watch = start(db, user_id, &existing.id)
            .await?
            .context("the watch that was just started")?;
        return Ok(Ok(Added {
            watch,
            existed: true,
            already_watched: false,
        }));
    }
    let (feeds, pages) = (feed_provider_id(), page_provider_id());
    let have = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM sources
         WHERE user_id = ? AND mode = 'watch' AND provider_id IN (?, ?) AND declined_at IS NULL",
        user_id,
        feeds,
        pages
    )
    .fetch_one(db)
    .await?;
    if have >= MAX_OWN_WATCHES {
        return Ok(Err(AddError::TooMany));
    }

    // Something only suggested is not fetched: the address may come from
    // text someone else wrote, and nothing leaves before the user says yes.
    let (kind, title) = if new.start {
        match look(&url, new.kind).await {
            Ok(found) => found,
            Err(error) => return Ok(Err(error)),
        }
    } else {
        (new.kind.unwrap_or(Kind::Page), None)
    };
    let name = new
        .name
        .and_then(tidy_name)
        .or_else(|| title.as_deref().and_then(tidy_name))
        .or_else(|| {
            reqwest::Url::parse(&url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string))
        })
        .unwrap_or_else(|| url.clone());
    let id = Uuid::new_v4().to_string();
    let (provider_id, decl_id) = (kind.provider_id(), kind.decl_id());
    let config = json!({ "url": url }).to_string();
    let created_by = created_by_of(new);
    sqlx::query!(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, target, config_json, enabled, created_by)
         VALUES (?, ?, ?, ?, 'watch', ?, ?, ?, ?, ?)",
        id,
        user_id,
        provider_id,
        decl_id,
        name,
        url,
        config,
        new.start,
        created_by
    )
    .execute(db)
    .await
    .context("store the watch")?;
    Ok(Ok(Added {
        watch: get(db, user_id, &id)
            .await?
            .context("the watch that was just added")?,
        existed: false,
        already_watched: false,
    }))
}

fn created_by_of(new: &NewWatch<'_>) -> &'static str {
    if new.created_by == "selu" {
        "selu"
    } else {
        "user"
    }
}

/// The user's "No thanks" to something the Selu suggested: it is kept as
/// declined, so the Selu does not suggest that address again. Returns
/// whether it was a suggestion that is now declined.
pub async fn decline(
    db: &SqlitePool,
    user_id: &str,
    source_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let declined_at = crate::services::timestamps::to_rfc3339_utc(now);
    let (feeds, pages) = (feed_provider_id(), page_provider_id());
    let declined = sqlx::query!(
        "UPDATE sources SET declined_at = ?
         WHERE id = ? AND user_id = ? AND mode = 'watch' AND provider_id IN (?, ?)
           AND enabled = 0 AND stopped_by_user = 0 AND declined_at IS NULL",
        declined_at,
        source_id,
        user_id,
        feeds,
        pages
    )
    .execute(db)
    .await?
    .rows_affected();
    Ok(declined > 0)
}

/// Remove one of the user's own watches. With `only_selus` (a run the Selu
/// started itself), only one the Selu added, and it is gone without a
/// trace. When the user takes a watch away it is kept as declined, exactly
/// like a "No thanks" to a suggestion: out of sight, never looked at, and
/// the Selu does not suggest that address again by itself. Asking for it —
/// in a chat or through the add sheet — starts it again. Returns whether
/// something was removed.
pub async fn remove(
    db: &SqlitePool,
    user_id: &str,
    source_id: &str,
    only_selus: bool,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(watch) = get(db, user_id, source_id).await? else {
        return Ok(false);
    };
    if watch.declined || (only_selus && !watch.added_by_selu) {
        return Ok(false);
    }
    // What came from there and has not been looked at yet goes with it.
    sqlx::query!(
        "UPDATE signals SET status = 'dropped', reason = 'its source was removed'
         WHERE source_id = ? AND user_id = ? AND run_id IS NULL AND status IN ('new', 'escalated')",
        source_id,
        user_id
    )
    .execute(db)
    .await?;
    let removed = if only_selus {
        sqlx::query!(
            "DELETE FROM sources WHERE id = ? AND user_id = ?",
            source_id,
            user_id
        )
        .execute(db)
        .await?
        .rows_affected()
    } else {
        let declined_at = crate::services::timestamps::to_rfc3339_utc(now);
        sqlx::query!(
            "UPDATE sources SET declined_at = ?, enabled = 0, stopped_by_user = 0,
                    cursor_json = NULL, next_poll_at = NULL, poll_every_s = NULL,
                    failures = 0, last_error = NULL
             WHERE id = ? AND user_id = ?",
            declined_at,
            source_id,
            user_id
        )
        .execute(db)
        .await?
        .rows_affected()
    };
    Ok(removed > 0)
}

/// Forget what the Selu suggested and nobody answered. What the user said
/// no thanks to is kept: that is how the Selu knows not to suggest it again.
pub async fn forget_old_suggestions(db: &SqlitePool, now: DateTime<Utc>) -> Result<u64> {
    let (feeds, pages) = (feed_provider_id(), page_provider_id());
    // `created_at` is written by SQLite as `YYYY-MM-DD HH:MM:SS`.
    let before = (now - Duration::days(SUGGESTION_DAYS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let removed = sqlx::query!(
        "DELETE FROM sources
         WHERE mode = 'watch' AND provider_id IN (?, ?) AND enabled = 0 AND stopped_by_user = 0
           AND declined_at IS NULL AND created_at < ?",
        feeds,
        pages,
        before
    )
    .execute(db)
    .await?
    .rows_affected();
    Ok(removed)
}
