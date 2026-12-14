//! Home: one snapshot of what the Selu has for its user right now.
//!
//! It feeds the Selu chat's header, "For you", the day rows on Today and the
//! widgets, so those never disagree. Everything in it comes from core's own
//! tables: nothing here knows a skill or a device.

use anyhow::Result;
use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use serde_json::Value;
use sqlx::SqlitePool;

use crate::activity::{self, Entry};
use crate::proactive::cards::{self, Card, OPEN_STATES};
use crate::proactive::context_store;
use crate::proactive::user_time_zone;
use crate::proactive::wakeups::KIND_REMINDER;
use crate::services::timestamps::to_rfc3339_utc;

const MAX_CARDS: i64 = 30;
const MAX_EVENTS: usize = 40;
const MAX_REMINDERS: i64 = 40;
const RECENT_ACTIVITY: i64 = 5;

#[derive(Debug, Serialize)]
pub struct Home {
    pub selu: SeluNow,
    /// Cards still in front of the user: what needs an answer first, then
    /// the newest.
    pub cards: Vec<Card>,
    pub today: Today,
    /// The newest entries of the activity log.
    pub activity: Vec<Entry>,
    /// Where the events stream stood when this was read: open
    /// `/api/v1/events?after=<event_cursor>` to hear of every later change.
    pub event_cursor: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeluNow {
    pub name: String,
    pub look: Value,
    /// `quiet` (nothing open), `has_news` (cards are open) or `needs_you`
    /// (a card waits for an answer).
    pub state: &'static str,
    /// One short sentence in the user's language.
    pub status_line: String,
}

#[derive(Debug, Serialize)]
pub struct Today {
    /// The user's local date, `YYYY-MM-DD`.
    pub date: String,
    pub timezone: String,
    pub events: Vec<DayEvent>,
    pub reminders: Vec<DayReminder>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DayEvent {
    pub id: String,
    pub title: String,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub all_day: bool,
    /// Where it is known from, in the user's words ("Calendar").
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct DayReminder {
    pub id: String,
    pub title: String,
    pub due_at: String,
    pub repeats: bool,
}

/// The user's local day around `now`, in UTC.
fn local_day(tz: Tz, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let date = now.with_timezone(&tz).date_naive();
    let at = |date: chrono::NaiveDate| {
        tz.from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight is a time"))
            .earliest()
            .map(|local| local.with_timezone(&Utc))
    };
    let start = at(date).unwrap_or(now - Duration::hours(12));
    let end = date
        .succ_opt()
        .and_then(at)
        .unwrap_or(start + Duration::hours(24));
    (start, end)
}

fn needs_answer(card: &Card) -> bool {
    matches!(card.kind.as_str(), "approval" | "question")
}

pub fn status_line(
    language: &str,
    open: usize,
    waiting_for_answer: usize,
) -> (&'static str, String) {
    let de = language.starts_with("de");
    match (waiting_for_answer, open) {
        (0, 0) => (
            "quiet",
            if de { "Alles ruhig." } else { "All quiet." }.to_string(),
        ),
        (0, 1) => (
            "has_news",
            if de {
                "Eine Sache für dich."
            } else {
                "One thing for you."
            }
            .to_string(),
        ),
        (0, n) => (
            "has_news",
            if de {
                format!("{n} Sachen für dich.")
            } else {
                format!("{n} things for you.")
            },
        ),
        (1, _) => (
            "needs_you",
            if de {
                "Ich brauche eine Antwort von dir."
            } else {
                "I need an answer from you."
            }
            .to_string(),
        ),
        (n, _) => (
            "needs_you",
            if de {
                format!("Ich brauche {n} Antworten von dir.")
            } else {
                format!("I need {n} answers from you.")
            },
        ),
    }
}

/// The Selu as it is right now and the cards in front of its user: what
/// needs an answer first, then the newest.
async fn selu_and_cards(db: &SqlitePool, user_id: &str) -> Result<(SeluNow, Vec<Card>)> {
    let mut open = cards::list(db, user_id, OPEN_STATES, MAX_CARDS).await?;
    // Newest first already; what needs an answer moves to the front.
    open.sort_by_key(|card| !needs_answer(card));
    let waiting = open.iter().filter(|card| needs_answer(card)).count();

    let persona = crate::persona::load_or_default(db, user_id).await;
    let language = crate::i18n::user_language(db, user_id).await;
    let (state, line) = status_line(&language, open.len(), waiting);
    let look = serde_json::from_str::<Value>(&persona.look_json)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()));
    Ok((
        SeluNow {
            name: persona.name,
            look,
            state,
            status_line: line,
        },
        open,
    ))
}

/// What is known to take place during `[from, until)`, whoever reported it.
async fn events_between(
    db: &SqlitePool,
    user_id: &str,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<DayEvent>> {
    Ok(
        context_store::query(db, user_id, "event", from, until, MAX_EVENTS)
            .await?
            .into_iter()
            .map(|item| DayEvent {
                all_day: item
                    .data
                    .get("all_day")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                id: item.match_key,
                title: item.title,
                starts_at: item.starts_at,
                ends_at: item.ends_at,
                source: item.source_name,
            })
            .collect(),
    )
}

pub async fn snapshot(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<Home> {
    // The cursor first: whatever changes while this is read is then also on
    // the stream, never lost between the two.
    let event_cursor = sqlx::query_scalar!(
        r#"SELECT MAX(id) as "cursor?: i64" FROM conversation_events WHERE user_id = ?"#,
        user_id
    )
    .fetch_one(db)
    .await?
    .unwrap_or(0);

    let (selu, open) = selu_and_cards(db, user_id).await?;

    let tz = user_time_zone(db, user_id).await;
    let (day_start, day_end) = local_day(tz, now);
    let events = events_between(db, user_id, day_start, day_end).await?;
    let until = to_rfc3339_utc(day_end);
    let reminders = sqlx::query!(
        r#"SELECT id as "id!", reason, due_at, recurrence FROM wakeups
           WHERE user_id = ? AND kind = ? AND status = 'pending' AND due_at < ?
           ORDER BY due_at LIMIT ?"#,
        user_id,
        KIND_REMINDER,
        until,
        MAX_REMINDERS
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|row| DayReminder {
        id: row.id,
        title: row.reason,
        due_at: row.due_at,
        repeats: row.recurrence.is_some(),
    })
    .collect();

    Ok(Home {
        selu,
        cards: open,
        today: Today {
            date: now.with_timezone(&tz).date_naive().to_string(),
            timezone: tz.name().to_string(),
            events,
            reminders,
        },
        activity: activity::list(db, user_id, None, RECENT_ACTIVITY).await?,
        event_cursor,
    })
}

/// How far ahead the next thing on the calendar is looked for.
const NEXT_EVENT_DAYS: i64 = 7;

/// Home in small: what a widget shows. It is the same Selu, the same cards
/// in the same order and the same events as [`snapshot`] — only less of each.
#[derive(Debug, Clone, Serialize)]
pub struct CompactHome {
    pub selu: SeluNow,
    /// The cards in front of the user, as one line each.
    pub cards: Vec<CardLine>,
    /// The next thing with a time that has not ended yet, within a week.
    /// Whole-day entries are not "next": they have no moment to wait for.
    pub next_event: Option<DayEvent>,
    /// When this was put together.
    pub as_of: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CardLine {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub urgency: String,
    pub status: String,
    pub created_at: String,
    pub expires_at: Option<String>,
}

pub async fn compact(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<CompactHome> {
    let (selu, open) = selu_and_cards(db, user_id).await?;
    let next_event = events_between(db, user_id, now, now + Duration::days(NEXT_EVENT_DAYS))
        .await?
        .into_iter()
        .find(|event| !event.all_day);
    Ok(CompactHome {
        selu,
        cards: open
            .into_iter()
            .map(|card| CardLine {
                id: card.id,
                kind: card.kind,
                title: card.title,
                urgency: card.urgency,
                status: card.status,
                created_at: card.created_at,
                expires_at: card.expires_at,
            })
            .collect(),
        next_event,
        as_of: to_rfc3339_utc(now),
    })
}
