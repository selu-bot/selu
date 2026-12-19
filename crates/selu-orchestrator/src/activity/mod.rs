//! The activity log: what the Selu looked at, decided and did, and why.
//!
//! One plain sentence per entry, written in the user's language at the time
//! it happens. It is the answer to "what did my Selu do, and why?" — so an
//! entry is written where the decision is taken, never reconstructed later.

pub mod origins;
pub mod retention;
pub mod undo;

use anyhow::Result;
use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::proactive::cards::Card;
use crate::proactive::planner::TIME_PROVIDER;
use crate::services::conversations::ConversationEventBus;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// The Selu looked through what came in (one entry a day, kept up to date).
pub const LOOKED: &str = "looked";
/// It took a closer look and decided not to say anything.
pub const STAYED_QUIET: &str = "stayed_quiet";
/// It told the user something.
pub const TOLD: &str = "told";
/// It kept something for the next briefing.
pub const HELD: &str = "held";

/// It did something that changes something.
pub const DID: &str = "did";
/// It asked the user before doing something.
pub const ASKED: &str = "asked";
/// Something it did was taken back.
pub const UNDONE: &str = "undone";
/// Something it set out to do did not happen.
pub const FAILED: &str = "failed";

/// On the events stream: a new entry, as `{ "entry": … }`.
pub const EVENT_CREATED: &str = "activity.created";
/// On the events stream: an entry that reads differently now — taken back,
/// being taken back, or today's "looked through" line brought up to date.
pub const EVENT_UPDATED: &str = "activity.updated";
/// What [`Entry::undo`] says while a device still has to take it back.
pub const UNDO_UNDERWAY: &str = "underway";

const MAX_SUMMARY_CHARS: usize = 300;
const MAX_WHY_CHARS: usize = 500;
pub const DEFAULT_PAGE: i64 = 50;
pub const MAX_PAGE: i64 = 200;

/// What it takes to write the log and tell every open client about it: the
/// database, and the events stream. `&AppState` is one.
#[derive(Clone, Copy)]
pub struct Log<'a> {
    pub db: &'a SqlitePool,
    pub events: &'a ConversationEventBus,
}

impl<'a> From<&'a AppState> for Log<'a> {
    fn from(state: &'a AppState) -> Self {
        Self {
            db: &state.db,
            events: &state.conversation_events,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewEntry<'a> {
    pub kind: &'a str,
    pub summary: &'a str,
    pub why: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub card_id: Option<&'a str>,
    /// The device command the entry is about.
    pub command_id: Option<&'a str>,
    /// The approval the entry is about.
    pub approval_id: Option<&'a str>,
    /// How to take back what the entry says was done (see `undo`).
    pub undo: Option<&'a serde_json::Value>,
    /// What is left to say once the entry's text is no longer kept: what
    /// was done in the tool's own words ("Send a message"), never what was
    /// said or to whom.
    pub plain: Option<&'a str>,
    /// The provider whose content the entry quotes, beyond what its look,
    /// its card and its question already rest on.
    pub from: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Entry {
    pub id: String,
    pub kind: String,
    pub summary: String,
    pub why: Option<String>,
    pub run_id: Option<String>,
    pub card_id: Option<String>,
    pub command_id: Option<String>,
    pub approval_id: Option<String>,
    /// What the entry says was done can be taken back with
    /// `POST /api/v1/activity/{id}/undo`. `false` once that was asked for.
    pub can_undo: bool,
    /// `underway`: taking it back was asked for and waits for the device
    /// that has to do it. `null` otherwise.
    pub undo: Option<String>,
    /// When it was taken back.
    pub undone_at: Option<String>,
    /// What it said in detail is no longer kept: `summary` only says what
    /// kind of thing happened.
    pub text_removed: bool,
    pub created_at: String,
}

fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let mut clipped: String = text.chars().take(max - 1).collect();
    clipped.push('…');
    clipped
}

fn german(language: &str) -> bool {
    language.starts_with("de")
}

/// Write one entry and tell every open client. Returns its id.
pub async fn record<'a>(
    log: impl Into<Log<'a>>,
    user_id: &str,
    entry: &NewEntry<'_>,
) -> Result<String> {
    let log = log.into();
    let id = record_at(log.db, user_id, entry, Utc::now()).await?;
    announce(log, user_id, &id, EVENT_CREATED).await;
    Ok(id)
}

/// Write one entry without telling anyone, where no client is there to tell.
#[cfg(test)]
pub async fn write(db: &SqlitePool, user_id: &str, entry: &NewEntry<'_>) -> Result<String> {
    record_at(db, user_id, entry, Utc::now()).await
}

/// Tell every open client about an entry: `activity.created` or
/// `activity.updated` on the events stream, on the Selu chat's thread, with
/// the entry as the list shows it. The log is what lasts; a client that
/// missed this reads the list again.
pub async fn announce<'a>(
    log: impl Into<Log<'a>>,
    user_id: &str,
    entry_id: &str,
    event_type: &str,
) {
    let Log { db, events } = log.into();
    let published = async {
        let Some(entry) = get(db, user_id, entry_id).await? else {
            return Ok(());
        };
        let (_, thread_id) = crate::notifications::outbox::main_thread(db, user_id).await?;
        events
            .publish(
                db,
                user_id,
                &thread_id,
                None,
                event_type,
                Some(entry_id),
                serde_json::json!({ "entry": entry }),
            )
            .await?;
        anyhow::Ok(())
    };
    if let Err(error) = published.await {
        tracing::warn!(entry_id, "Could not publish {event_type}: {error:#}");
    }
}

async fn record_at(
    db: &SqlitePool,
    user_id: &str,
    entry: &NewEntry<'_>,
    at: DateTime<Utc>,
) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let summary = clip(entry.summary, MAX_SUMMARY_CHARS);
    let why = entry
        .why
        .map(|why| clip(why, MAX_WHY_CHARS))
        .filter(|why| !why.is_empty());
    let created_at = to_rfc3339_utc(at);
    let undo_json = entry.undo.map(serde_json::Value::to_string);
    let plain = entry
        .plain
        .map(|plain| clip(plain, 80))
        .filter(|plain| !plain.is_empty());
    sqlx::query!(
        "INSERT INTO activity_log
            (id, user_id, kind, summary, why, run_id, card_id, command_id, approval_id,
             undo_json, created_at, plain)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        entry.kind,
        summary,
        why,
        entry.run_id,
        entry.card_id,
        entry.command_id,
        entry.approval_id,
        undo_json,
        created_at,
        plain
    )
    .execute(db)
    .await?;
    // Where its text came from: the look that wrote it, the card and the
    // question it is about, and whoever did what it says.
    for (what, row_id) in [
        (origins::RUN, entry.run_id),
        (origins::CARD, entry.card_id),
        (origins::APPROVAL, entry.approval_id),
    ] {
        if let Some(row_id) = row_id {
            origins::inherit(db, user_id, (what, row_id), (origins::ACTIVITY, &id)).await?;
        }
    }
    if let Some(provider_id) = entry.from {
        origins::tag(
            db,
            user_id,
            origins::ACTIVITY,
            &id,
            &[provider_id.to_string()],
        )
        .await?;
    }
    Ok(id)
}

/// Write an entry where a failure must not undo what was decided: the
/// decision stands, the missing entry is logged.
pub async fn record_or_log<'a>(log: impl Into<Log<'a>>, user_id: &str, entry: &NewEntry<'_>) {
    if let Err(error) = record(log, user_id, entry).await {
        tracing::error!(
            user_id,
            kind = entry.kind,
            "Could not write to the activity log: {error:#}"
        );
    }
}

/// A card was made: the user was told, or it is kept for the briefing.
/// `quietly` is a card that arrives without a sound.
pub async fn card_decided(
    state: &AppState,
    user_id: &str,
    card: &Card,
    run_id: Option<&str>,
    note: Option<&str>,
    quietly: bool,
) {
    let db = &state.db;
    let language = crate::i18n::user_language(db, user_id).await;
    let de = german(&language);
    let (kind, summary) = match card.decision.as_str() {
        "digest" => (
            HELD,
            if de {
                format!("Für deinen nächsten Überblick aufgehoben: {}", card.title)
            } else {
                format!("Kept for your next briefing: {}", card.title)
            },
        ),
        "notify" | "ask" if !quietly => (
            TOLD,
            if de {
                format!("Dir Bescheid gegeben: {}", card.title)
            } else {
                format!("Told you: {}", card.title)
            },
        ),
        _ => (
            TOLD,
            if de {
                format!("Dir ohne Ton gezeigt: {}", card.title)
            } else {
                format!("Showed you without a sound: {}", card.title)
            },
        ),
    };
    // Why it matters is the card's own sentence; why it was held is ours.
    let held_because = note.and_then(|note| held_reason(note, de));
    let why = match (kind, held_because) {
        (HELD, Some(reason)) => format!("{} {}", card.why.trim(), reason),
        _ => card.why.trim().to_string(),
    };
    record_or_log(
        state,
        user_id,
        &NewEntry {
            kind,
            summary: &summary,
            why: Some(&why),
            run_id,
            card_id: Some(&card.id),
            ..NewEntry::default()
        },
    )
    .await;
}

/// The delivery policy's note in words for the user.
fn held_reason(note: &str, de: bool) -> Option<&'static str> {
    let reason = if note.contains("quiet hours") {
        if de {
            "Es ist gerade Ruhezeit."
        } else {
            "It is your quiet time right now."
        }
    } else if note.contains("can wait") || note.contains("not urgent") || note.contains("held") {
        if de {
            "Es kann bis zum nächsten Überblick warten."
        } else {
            "It can wait until your next briefing."
        }
    } else {
        return None;
    };
    Some(reason)
}

// ── What the Selu did ────────────────────────────────────────────────────────

/// What an entry about an action is tied to.
#[derive(Debug, Clone, Copy, Default)]
pub struct About<'a> {
    pub run_id: Option<&'a str>,
    pub command_id: Option<&'a str>,
    pub approval_id: Option<&'a str>,
    /// How to take it back, when whoever did it said how.
    pub undo: Option<&'a serde_json::Value>,
    /// What was done in the tool's own words, for when the text is gone.
    pub plain: Option<&'a str>,
    /// The provider of the tool that did it.
    pub from: Option<&'a str>,
}

/// The entry that takes back what a card says was done: what the run that
/// made the card did itself, or what the results it was told about say was
/// done (something the user allowed, something a device did). `None` when
/// nothing can be taken back, or when more than one thing could — then the
/// user picks in the activity list.
pub async fn undoable_for_card(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
) -> Result<Option<String>> {
    let mut entries = sqlx::query_scalar!(
        r#"SELECT a.id as "id!" FROM activity_log a
           JOIN cards c ON c.user_id = a.user_id
           WHERE c.id = ? AND a.user_id = ? AND a.kind = 'did'
             AND a.undo_json IS NOT NULL AND a.undone_at IS NULL
             AND ((a.run_id IS NOT NULL AND a.run_id = c.run_id)
                  -- Only what core itself reported counts: a provider's
                  -- signal cannot point an Undo at something else.
                  OR EXISTS (
                    SELECT 1 FROM json_each(c.signal_ids) i
                    JOIN signals s ON s.id = i.value AND s.user_id = a.user_id
                    JOIN providers p ON p.id = s.provider_id AND p.origin = 'core'
                    WHERE json_extract(s.payload_json, '$.command_id') = a.command_id
                       OR EXISTS (
                         SELECT 1 FROM json_each(s.payload_json, '$.the_user_allowed') o
                         WHERE json_extract(o.value, '$.approval_id') = a.approval_id)))
           ORDER BY a.created_at LIMIT 2"#,
        card_id,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(match entries.len() {
        1 => entries.pop(),
        _ => None,
    })
}

/// The words an entry about an action used to begin with, when every kind
/// had some. Entries written then still carry them.
fn opening(kind: &str, de: bool) -> &'static str {
    match (kind, de) {
        (DID, false) => "Done: ",
        (DID, true) => "Erledigt: ",
        (ASKED, false) => "Asked you: ",
        (ASKED, true) => "Dich gefragt: ",
        (UNDONE, false) => "Taken back: ",
        (UNDONE, true) => "Rückgängig gemacht: ",
        (_, false) => "Didn't work: ",
        (_, true) => "Hat nicht geklappt: ",
    }
}

/// The action an entry is about, without the entry's own opening words.
pub fn action_of(summary: &str) -> &str {
    for kind in [DID, ASKED, UNDONE, FAILED] {
        for de in [false, true] {
            if let Some(action) = summary.strip_prefix(opening(kind, de)) {
                return action;
            }
        }
    }
    summary
}

/// How an entry about an action reads. Something done is its own sentence
/// ("Switched on the hall light") and stands alone; the other kinds say
/// what became of it, in front of what it was.
fn entry_line(kind: &str, de: bool, action: &str) -> String {
    match kind {
        DID => action.to_string(),
        _ => format!("{}{}", opening(kind, de), action_of(action)),
    }
}

/// Something done that nobody worded as done: a command queued before the
/// two forms were told apart. It reads as such entries always did.
pub fn done_unworded(language: &str, action: &str) -> String {
    format!("{}{action}", opening(DID, german(language)))
}

/// Why something was done without a question in between.
pub fn because_allowed(language: &str) -> &'static str {
    if german(language) {
        "Du hast es erlaubt."
    } else {
        "You allowed it."
    }
}

/// Why the user was asked.
pub fn because_it_changes_something(language: &str, read_in_a_source: bool) -> &'static str {
    match (read_in_a_source, german(language)) {
        (true, false) => {
            "I came across this in something I watch for you, so I don't act on it without your yes."
        }
        (true, true) => {
            "Darauf bin ich in etwas gestoßen, das ich für dich im Blick habe – deshalb mache ich es nicht ohne dein Ja."
        }
        (false, false) => "This changes something, so I ask you first.",
        (false, true) => "Das ändert etwas, deshalb frage ich dich vorher.",
    }
}

/// Write down an action: done, asked for, taken back, or failed. `action`
/// is what it was, in the form that fits the kind: for something done the
/// sentence that says so ("Switched on the hall light"), for something
/// asked or failed what was to be done ("Switch on the hall light"), for
/// something taken back the entry that said it was done. Returns the
/// entry's id.
pub async fn acted<'a>(
    log: impl Into<Log<'a>>,
    user_id: &str,
    kind: &str,
    action: &str,
    why: Option<&str>,
    about: About<'_>,
) -> Option<String> {
    let log = log.into();
    let language = crate::i18n::user_language(log.db, user_id).await;
    let summary = entry_line(kind, german(&language), action);
    write_action(log, user_id, kind, &summary, why, about).await
}

/// An entry about taking something back rests on what the entry it is
/// about rests on, and is left with the same words once its text is gone.
pub async fn follows(db: &SqlitePool, user_id: &str, entry_id: Option<&str>, original_id: &str) {
    let Some(entry_id) = entry_id else {
        return;
    };
    let copied = async {
        origins::inherit(
            db,
            user_id,
            (origins::ACTIVITY, original_id),
            (origins::ACTIVITY, entry_id),
        )
        .await?;
        sqlx::query!(
            "UPDATE activity_log SET plain = (SELECT o.plain FROM activity_log o WHERE o.id = ?1)
             WHERE id = ?2 AND user_id = ?3 AND plain IS NULL",
            original_id,
            entry_id,
            user_id
        )
        .execute(db)
        .await?;
        anyhow::Ok(())
    };
    if let Err(error) = copied.await {
        tracing::warn!(
            entry_id,
            "Could not note where an entry came from: {error:#}"
        );
    }
}

/// Write down that something could not be taken back. `what` is the entry
/// that says it was done.
pub async fn take_back_failed<'a>(
    log: impl Into<Log<'a>>,
    user_id: &str,
    what: &str,
    about: About<'_>,
) -> Option<String> {
    let log = log.into();
    let language = crate::i18n::user_language(log.db, user_id).await;
    let summary = if german(&language) {
        format!("Ließ sich nicht rückgängig machen: {}", action_of(what))
    } else {
        format!("Couldn't take back: {}", action_of(what))
    };
    write_action(log, user_id, FAILED, &summary, None, about).await
}

async fn write_action(
    log: Log<'_>,
    user_id: &str,
    kind: &str,
    summary: &str,
    why: Option<&str>,
    about: About<'_>,
) -> Option<String> {
    match record(
        log,
        user_id,
        &NewEntry {
            kind,
            summary,
            why,
            run_id: about.run_id,
            command_id: about.command_id,
            approval_id: about.approval_id,
            undo: about.undo,
            plain: about.plain,
            from: about.from,
            ..NewEntry::default()
        },
    )
    .await
    {
        Ok(id) => Some(id),
        Err(error) => {
            tracing::error!(
                user_id,
                kind,
                "Could not write to the activity log: {error:#}"
            );
            None
        }
    }
}

/// A closer look ended without anything to say.
pub async fn stayed_quiet(
    state: &AppState,
    user_id: &str,
    run_id: &str,
    looked_at: &[String],
    why: Option<&str>,
) {
    let language = crate::i18n::user_language(&state.db, user_id).await;
    let de = german(&language);
    let summary = match looked_at {
        [] => {
            if de {
                "Mich umgesehen – nichts, was du wissen musst.".to_string()
            } else {
                "Looked around — nothing you need to hear about.".to_string()
            }
        }
        [one] => {
            if de {
                format!("„{one}“ angesehen – nichts, was du wissen musst.")
            } else {
                format!("Looked at “{one}” — nothing you need to hear about.")
            }
        }
        [first, rest @ ..] => {
            let more = rest.len();
            if de {
                format!("„{first}“ und {more} weitere angesehen – nichts, was du wissen musst.")
            } else {
                format!("Looked at “{first}” and {more} more — nothing you need to hear about.")
            }
        }
    };
    record_or_log(
        state,
        user_id,
        &NewEntry {
            kind: STAYED_QUIET,
            summary: &summary,
            why,
            run_id: Some(run_id),
            ..NewEntry::default()
        },
    )
    .await;
}

/// Something the Selu wanted to say was not worth a card.
pub async fn not_worth_telling(state: &AppState, user_id: &str, run_id: &str, title: &str) {
    let language = crate::i18n::user_language(&state.db, user_id).await;
    let (summary, why) = if german(&language) {
        (
            format!("Nicht gemeldet: {title}"),
            "Es war nicht wichtig genug, um dich damit zu stören.",
        )
    } else {
        (
            format!("Not passed on: {title}"),
            "It was not important enough to bother you with.",
        )
    };
    record_or_log(
        state,
        user_id,
        &NewEntry {
            kind: STAYED_QUIET,
            summary: &summary,
            why: Some(why),
            run_id: Some(run_id),
            ..NewEntry::default()
        },
    )
    .await;
}

/// The start of the user's day, in UTC.
fn local_day_start(tz: Tz, now: DateTime<Utc>) -> DateTime<Utc> {
    let midnight = now
        .with_timezone(&tz)
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight exists as a naive time");
    tz.from_local_datetime(&midnight)
        .earliest()
        .map(|local| local.with_timezone(&Utc))
        // A day that starts in a clock change: the last 24 hours will do.
        .unwrap_or(now - Duration::hours(24))
}

/// Keep today's "looked through what came in" entry up to date: one entry a
/// day that says how much came in and what became of it. Returns whether
/// there was anything to say.
pub async fn note_looked(
    state: &AppState,
    user_id: &str,
    tz: Tz,
    now: DateTime<Utc>,
) -> Result<bool> {
    let db = &state.db;
    let since = to_rfc3339_utc(local_day_start(tz, now));
    let counts = sqlx::query!(
        r#"SELECT
             COALESCE(SUM(status = 'dropped'), 0) as "nothing!: i64",
             COALESCE(SUM(status = 'escalated' OR (status = 'handled' AND tier = 2)), 0) as "closer!: i64",
             COALESCE(SUM(status = 'held' OR (status = 'handled' AND COALESCE(tier, 0) < 2)), 0) as "kept!: i64"
           FROM signals
           WHERE user_id = ? AND provider_id <> ? AND received_at >= ?
             AND COALESCE(reason, '') <> ?"#,
        user_id,
        TIME_PROVIDER,
        since,
        // What was there before watching began did not come in today.
        crate::providers::ingest::ALREADY_THERE
    )
    .fetch_one(db)
    .await?;
    let total = counts.nothing + counts.closer + counts.kept;
    if total == 0 {
        return Ok(false);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let summary = looked_summary(
        german(&language),
        total,
        counts.closer,
        counts.kept,
        counts.nothing,
    );
    let existing = sqlx::query!(
        r#"SELECT id as "id!", summary FROM activity_log
           WHERE user_id = ? AND kind = ? AND run_id IS NULL AND created_at >= ?
           ORDER BY created_at DESC LIMIT 1"#,
        user_id,
        LOOKED,
        since
    )
    .fetch_optional(db)
    .await?;
    match existing {
        Some(row) if row.summary == summary => {}
        Some(row) => {
            let at = to_rfc3339_utc(now);
            sqlx::query!(
                "UPDATE activity_log SET summary = ?, created_at = ? WHERE id = ?",
                summary,
                at,
                row.id
            )
            .execute(db)
            .await?;
            announce(state, user_id, &row.id, EVENT_UPDATED).await;
        }
        None => {
            let id = record_at(
                db,
                user_id,
                &NewEntry {
                    kind: LOOKED,
                    summary: &summary,
                    ..NewEntry::default()
                },
                now,
            )
            .await?;
            announce(state, user_id, &id, EVENT_CREATED).await;
        }
    }
    Ok(true)
}

fn looked_summary(de: bool, total: i64, closer: i64, kept: i64, nothing: i64) -> String {
    let mut parts = Vec::new();
    if de {
        if closer > 0 {
            parts.push(format!("{closer} genauer angesehen"));
        }
        if kept > 0 {
            parts.push(format!("{kept} für später aufgehoben"));
        }
        if nothing > 0 {
            parts.push(format!("{nothing} waren nichts für dich"));
        }
        let things = if total == 1 {
            "neue Sache"
        } else {
            "neue Sachen"
        };
        format!("Heute {total} {things} durchgesehen: {}.", parts.join(", "))
    } else {
        if closer > 0 {
            parts.push(format!("{closer} looked at more closely"));
        }
        if kept > 0 {
            parts.push(format!("{kept} kept for later"));
        }
        if nothing > 0 {
            parts.push(format!("{nothing} not for you"));
        }
        let things = if total == 1 {
            "new thing"
        } else {
            "new things"
        };
        format!(
            "Looked through {total} {things} today: {}.",
            parts.join(", ")
        )
    }
}

/// Bring today's entry up to date for everyone something came in for lately.
pub async fn note_looked_for_all(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    let db = &state.db;
    let since = to_rfc3339_utc(now - Duration::hours(1));
    let users = sqlx::query_scalar!(
        r#"SELECT DISTINCT user_id as "user_id!" FROM signals
           WHERE received_at >= ? AND provider_id <> ?"#,
        since,
        TIME_PROVIDER
    )
    .fetch_all(db)
    .await?;
    for user_id in users {
        let tz = crate::proactive::user_time_zone(db, &user_id).await;
        note_looked(state, &user_id, tz, now).await?;
    }
    Ok(())
}

/// A page of the log, newest first. `before` is the `created_at` of the last
/// entry of the page before.
pub async fn list(
    db: &SqlitePool,
    user_id: &str,
    before: Option<&str>,
    limit: i64,
) -> Result<Vec<Entry>> {
    let limit = limit.clamp(1, MAX_PAGE);
    let before = before.unwrap_or("9999");
    let rows = sqlx::query!(
        r#"SELECT id as "id!", kind, summary, why, run_id, card_id, command_id, approval_id,
                  undo_json IS NOT NULL AND undone_at IS NULL as "undoable!: bool",
                  EXISTS (SELECT 1 FROM device_commands c
                          WHERE c.undo_of = activity_log.id
                            AND c.state IN ('pending', 'sent', 'needs_user')) as "underway!: bool",
                  undone_at, text_removed_at IS NOT NULL as "text_removed!: bool", created_at
           FROM activity_log WHERE user_id = ? AND created_at < ?
           ORDER BY created_at DESC, id LIMIT ?"#,
        user_id,
        before,
        limit
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Entry {
            id: row.id,
            kind: row.kind,
            summary: row.summary,
            why: row.why,
            run_id: row.run_id,
            card_id: row.card_id,
            command_id: row.command_id,
            approval_id: row.approval_id,
            can_undo: row.undoable && !row.underway,
            undo: (row.undoable && row.underway).then(|| UNDO_UNDERWAY.to_string()),
            undone_at: row.undone_at,
            text_removed: row.text_removed,
            created_at: row.created_at,
        })
        .collect())
}

/// One entry of the user's log.
pub async fn get(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<Entry>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", kind, summary, why, run_id, card_id, command_id, approval_id,
                  undo_json IS NOT NULL AND undone_at IS NULL as "undoable!: bool",
                  EXISTS (SELECT 1 FROM device_commands c
                          WHERE c.undo_of = activity_log.id
                            AND c.state IN ('pending', 'sent', 'needs_user')) as "underway!: bool",
                  undone_at, text_removed_at IS NOT NULL as "text_removed!: bool", created_at
           FROM activity_log WHERE user_id = ? AND id = ?"#,
        user_id,
        id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| Entry {
        id: row.id,
        kind: row.kind,
        summary: row.summary,
        why: row.why,
        run_id: row.run_id,
        card_id: row.card_id,
        command_id: row.command_id,
        approval_id: row.approval_id,
        can_undo: row.undoable && !row.underway,
        undo: (row.undoable && row.underway).then(|| UNDO_UNDERWAY.to_string()),
        undone_at: row.undone_at,
        text_removed: row.text_removed,
        created_at: row.created_at,
    }))
}

#[cfg(test)]
mod tests;
