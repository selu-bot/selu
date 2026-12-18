//! Core decides what is watched and how often.
//!
//! Everything an installed, set-up skill declared is *available*. This module
//! gives each of those things a pace — fast, normal, slow or resting — from
//! the needs that exist right now: something the user waits for, something
//! they asked to be told about, and how eager their Selu is. It needs no
//! model and names no provider: a need points at a source, and a source's
//! bounds come from its declaration.
//!
//! The user has one thing to press: stop (and start again). Core never
//! restarts what the user stopped.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::providers::contract::Declaration;
use crate::providers::declared::MIN_INTERVAL_FLOOR_S;
use crate::providers::registry;
use crate::services::timestamps::to_rfc3339_utc;

/// How fast something is looked at. The interval follows from the pace and
/// the bounds the provider declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pace {
    Rest,
    Slow,
    Normal,
    Fast,
}

impl Pace {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::Slow => "slow",
            Self::Normal => "normal",
            Self::Fast => "fast",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "rest" => Some(Self::Rest),
            "slow" => Some(Self::Slow),
            "normal" => Some(Self::Normal),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }
}

/// The lowest, highest and starting interval for a pace inside declared
/// bounds: fast is the declared minimum, slow the maximum, normal between.
/// Adaptive polling moves inside the returned range. `None` for resting.
pub fn interval_range(pace: Pace, min_s: i64, max_s: i64) -> Option<(i64, i64, i64)> {
    let min = min_s.max(MIN_INTERVAL_FLOOR_S);
    let max = max_s.max(min);
    let middle = (((min as f64) * (max as f64)).sqrt().round() as i64).clamp(min, max);
    match pace {
        Pace::Rest => None,
        Pace::Fast => Some((min, min, min)),
        Pace::Normal => Some(((middle / 2).max(min), (middle * 2).min(max), middle)),
        Pace::Slow => Some((middle, max, max)),
    }
}

/// The floor for everything available: how eager the user's Selu is.
pub fn floor_for(proactivity: &str) -> Pace {
    match proactivity {
        "eager" => Pace::Normal,
        "quiet" => Pace::Rest,
        _ => Pace::Slow,
    }
}

/// The declared polling bounds of the entry a source stands for.
pub fn declared_bounds(declaration: &Declaration, decl_id: &str) -> Option<(i64, i64)> {
    declaration
        .watchers
        .iter()
        .find(|watcher| watcher.id == decl_id)
        .map(|watcher| (watcher.min_interval_s, watcher.max_interval_s))
        .or_else(|| {
            declaration
                .context
                .iter()
                .find(|feed| feed.id == decl_id)
                .and_then(|feed| Some((feed.min_interval_s?, feed.max_interval_s?)))
        })
}

fn german(language: &str) -> bool {
    language.starts_with("de")
}

/// The plain sentence for a pace nobody gave a reason for.
fn plain_reason(pace: Pace, because_of_rule: bool, language: &str) -> &'static str {
    let de = german(language);
    match (pace, because_of_rule) {
        (_, true) if de => "Du möchtest davon hören.",
        (_, true) => "You asked to hear about this.",
        (Pace::Rest, _) if de => "Hier ist gerade nichts los.",
        (Pace::Rest, _) => "Nothing is going on here at the moment.",
        _ if de => "Ich schaue ab und zu nach, damit mir nichts entgeht.",
        _ => "I look in now and then so I don't miss anything.",
    }
}

/// Why the Selu looks more often because of something pending, when the
/// model gave no sentence of its own.
pub fn reason_for_loop(title: &str, language: &str) -> String {
    let title: String = title.chars().take(80).collect();
    if german(language) {
        format!("Ich schaue wegen „{title}“ öfter nach.")
    } else {
        format!("I look more often because of “{title}”.")
    }
}

/// Why the Selu looks more often when it decided so itself and said nothing.
pub fn reason_for_own_choice(language: &str) -> &'static str {
    if german(language) {
        "Das ist gerade wichtig."
    } else {
        "This matters right now."
    }
}

/// A reason as one finished sentence. A model is asked for a sentence and
/// sometimes writes a clause ("because you're waiting …"); a clause is
/// completed in its own language, anything else gets a capital and a full
/// stop. The same text comes back when it is already a sentence.
pub fn finished_sentence(reason: &str) -> String {
    let text: String = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect();
    let Some(first) = text.chars().next() else {
        return text;
    };
    let rest = &text[first.len_utf8()..];
    let first_word = text
        .split(' ')
        .next()
        .unwrap_or_default()
        .trim_end_matches(',')
        .to_lowercase();
    let lowered = || format!("{}{rest}", first.to_lowercase());
    let mut sentence = match first_word.as_str() {
        "because" | "so" | "since" | "until" | "while" => {
            format!("I look more often {}", lowered())
        }
        "weil" | "damit" | "wegen" | "bis" | "solange" | "falls" => {
            format!("Ich schaue öfter nach, {}", lowered())
        }
        _ => format!("{}{rest}", first.to_uppercase()),
    };
    let last = sentence
        .trim_end_matches(['"', '”', '“', '\'', '’', '»', '«', ')'])
        .chars()
        .last();
    if !matches!(last, Some('.' | '!' | '?' | '…')) {
        sentence.push('.');
    }
    sentence
}

pub struct NewNeed<'a> {
    pub source_id: &'a str,
    pub pace: Pace,
    pub reason: &'a str,
    /// What the need lives as long as: `{open_loop_id}`, `{attention_rule_id}` …
    pub reference: Option<Value>,
    pub until: Option<DateTime<Utc>>,
}

/// Record why something should be looked at more often. Returns `false`
/// when the source is not one of the user's, cannot be paced, or the user
/// stopped it — core never restarts what the user stopped.
pub async fn add_need(db: &SqlitePool, user_id: &str, need: &NewNeed<'_>) -> Result<bool> {
    if need.pace == Pace::Rest {
        return Ok(false);
    }
    let watchable = sqlx::query_scalar!(
        r#"SELECT COUNT(*) FROM sources
           WHERE id = ? AND user_id = ? AND stopped_by_user = 0 AND declined_at IS NULL
             AND (enabled = 1 OR provider_id NOT LIKE 'skill:%')
             AND (mode = 'watch'
                  OR (mode = 'listen' AND json_extract(config_json, '$.instead_of') IS NULL))"#,
        need.source_id,
        user_id
    )
    .fetch_one(db)
    .await?;
    if watchable == 0 {
        return Ok(false);
    }
    let id = Uuid::new_v4().to_string();
    let pace = need.pace.as_str();
    let reason = finished_sentence(need.reason);
    let ref_json = need.reference.as_ref().map(Value::to_string);
    let until = need.until.map(to_rfc3339_utc);
    // One need per source and reference: saying it again replaces it.
    sqlx::query!(
        "DELETE FROM watch_needs WHERE user_id = ? AND source_id = ? AND ref_json IS ?",
        user_id,
        need.source_id,
        ref_json
    )
    .execute(db)
    .await?;
    sqlx::query!(
        "INSERT INTO watch_needs (id, user_id, source_id, pace, reason, ref_json, until)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        need.source_id,
        pace,
        reason,
        ref_json,
        until
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// One thing the Selu could look at more often, as a model is shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watchable {
    pub source_id: String,
    /// The provider's and the entry's label in the user's language.
    pub label: String,
    /// What it brings, in the provider's own words. English.
    pub description: String,
}

/// What can be watched for this user, one line each: the declared label and
/// description. Things the user stopped are not offered.
pub async fn watchable(db: &SqlitePool, user_id: &str, language: &str) -> Result<Vec<Watchable>> {
    let rows = sqlx::query!(
        r#"SELECT s.id as "id!", s.provider_id, s.decl_id, s.name
           FROM sources s
           WHERE s.user_id = ? AND s.stopped_by_user = 0 AND s.declined_at IS NULL
             -- Not what came with a skill this person no longer has.
             AND (s.enabled = 1 OR s.provider_id NOT LIKE 'skill:%')
             -- A stream that stands in for a watcher is the same thing
             -- arriving sooner: only the watcher is offered.
             AND (s.mode = 'watch'
                  OR (s.mode = 'listen' AND json_extract(s.config_json, '$.instead_of') IS NULL))
           ORDER BY s.created_at, s.id LIMIT 40"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut found = Vec::new();
    for row in rows {
        let Some(declaration) = registry::get_declaration(db, &row.provider_id).await? else {
            continue;
        };
        let emits = declaration
            .watchers
            .iter()
            .find(|watcher| watcher.id == row.decl_id)
            .map(|watcher| &watcher.emits)
            .or_else(|| {
                declaration
                    .listeners
                    .iter()
                    .find(|listener| listener.id == row.decl_id)
                    .map(|listener| &listener.emits)
            });
        let description = emits
            .and_then(|emits| declaration.signals.iter().find(|kind| &kind.kind == emits))
            .map(|kind| kind.description.clone())
            .unwrap_or_default();
        found.push(Watchable {
            source_id: row.id,
            label: format!(
                "{} — {}",
                declaration.label.for_language(language),
                row.name
            ),
            description,
        });
    }
    Ok(found)
}

/// The lines a model is shown, numbered `W1`, `W2`, …
pub fn watchable_lines(watchable: &[Watchable]) -> String {
    watchable
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let description: String = entry.description.chars().take(200).collect();
            if description.is_empty() {
                format!("- W{} · {}", index + 1, entry.label)
            } else {
                format!("- W{} · {} · {}", index + 1, entry.label, description)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Resolve what a model named — `W2`, or a source id — to a source.
pub fn resolve_named<'a>(watchable: &'a [Watchable], named: &str) -> Option<&'a Watchable> {
    let named = named.trim();
    let by_number = named
        .strip_prefix(['W', 'w'])
        .and_then(|number| number.parse::<usize>().ok())
        .and_then(|number| watchable.get(number.checked_sub(1)?));
    by_number.or_else(|| watchable.iter().find(|entry| entry.source_id == named))
}

/// Bring the pace of everything one user's Selu can watch in line with the
/// needs that exist now. Called from the tick; calls no model.
pub async fn refresh(db: &SqlitePool, user_id: &str, tz: Tz, now: DateTime<Utc>) -> Result<()> {
    let now_text = to_rfc3339_utc(now);
    // A need ends with its date, or with the thing it was for.
    sqlx::query!(
        "DELETE FROM watch_needs
         WHERE user_id = ?1 AND (
           (until IS NOT NULL AND until <= ?2)
           OR (json_extract(ref_json, '$.open_loop_id') IS NOT NULL AND NOT EXISTS (
                 SELECT 1 FROM open_loops l
                 WHERE l.id = json_extract(watch_needs.ref_json, '$.open_loop_id') AND l.status = 'open'))
           OR (json_extract(ref_json, '$.attention_rule_id') IS NOT NULL AND NOT EXISTS (
                 SELECT 1 FROM attention_rules r
                 WHERE r.id = json_extract(watch_needs.ref_json, '$.attention_rule_id') AND r.active = 1)))",
        user_id,
        now_text
    )
    .execute(db)
    .await?;

    let sources = sqlx::query!(
        r#"SELECT id as "id!", provider_id, decl_id, pace, pace_reason, poll_every_s, next_poll_at, paused_until
           FROM sources WHERE user_id = ? AND mode = 'watch'"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let persona = crate::persona::load_or_default(db, user_id).await;
    let language = crate::i18n::user_language(db, user_id).await;
    let floor = floor_for(&persona.proactivity);

    for source in sources {
        let Some(declaration) = registry::get_declaration(db, &source.provider_id).await? else {
            continue;
        };
        let Some((min, max)) = declared_bounds(&declaration, &source.decl_id) else {
            continue;
        };
        let (pace, reason) = wanted_pace(
            db,
            user_id,
            &source.id,
            &source.provider_id,
            floor,
            &language,
            now,
        )
        .await?;

        let range = interval_range(pace, min, max);
        let pace_text = pace.as_str();
        let (every, next) = match range {
            // Resting: one look before the day starts, so the morning
            // briefing knows what came in.
            None => {
                let day_start = crate::proactive::planner::next_day_start(
                    now + Duration::minutes(REST_LOOK_LEAD_MINUTES),
                    tz,
                    persona.day_start(),
                ) - Duration::minutes(REST_LOOK_LEAD_MINUTES);
                let planned = source
                    .next_poll_at
                    .as_deref()
                    .filter(|_| source.pace == pace_text)
                    .map(str::to_string);
                (None, planned.unwrap_or_else(|| to_rfc3339_utc(day_start)))
            }
            Some((lowest, highest, start)) => {
                let unchanged = source.pace == pace_text;
                let every = match source.poll_every_s {
                    Some(every) if unchanged => every.clamp(lowest, highest),
                    _ => start,
                };
                let soonest = to_rfc3339_utc(now + Duration::seconds(every));
                // A faster pace takes effect at once, not after the old wait.
                let paused = source
                    .paused_until
                    .as_deref()
                    .is_some_and(|until| until > now_text.as_str());
                let next = match (&source.next_poll_at, unchanged || paused) {
                    (Some(planned), true) => planned.clone(),
                    (Some(planned), false) => planned.clone().min(soonest),
                    // Never looked at yet: look now.
                    (None, _) if source.poll_every_s.is_none() => now_text.clone(),
                    (None, _) => soonest,
                };
                (Some(every), next)
            }
        };
        if source.pace != pace_text
            || source.pace_reason.as_deref() != Some(reason.as_str())
            || source.poll_every_s != every
            || source.next_poll_at.as_deref() != Some(next.as_str())
        {
            sqlx::query!(
                "UPDATE sources SET pace = ?, pace_reason = ?, poll_every_s = ?, next_poll_at = ? WHERE id = ?",
                pace_text,
                reason,
                every,
                next,
                source.id
            )
            .execute(db)
            .await?;
        }
    }
    refresh_listeners(db, user_id, floor, &language, now).await
}

/// How eagerly one thing should be watched, and why: how eager the Selu
/// is, raised by what the user asked to be told about and by the needs that
/// exist for it.
async fn wanted_pace(
    db: &SqlitePool,
    user_id: &str,
    source_id: &str,
    provider_id: &str,
    floor: Pace,
    language: &str,
    now: DateTime<Utc>,
) -> Result<(Pace, String)> {
    let mut pace = floor;
    let mut reason = plain_reason(floor, false, language).to_string();
    // What it has learned: plenty came in from here and none of it was
    // worth opening, so it rests until a rule or a need says otherwise.
    if pace > Pace::Rest && led_nowhere(db, source_id, now).await? {
        pace = Pace::Rest;
        reason = if german(language) {
            "Von hier war zuletzt nichts dabei, das du dir angesehen hast. Ich schaue nur noch einmal am Tag nach."
        } else {
            "Nothing from here was worth a look to you lately, so I only check once a day."
        }
        .to_string();
    }

    // Something the user asked to be told about: a rule whose topic is a
    // kind of this provider.
    let kind_prefix = format!("{provider_id}.%");
    let asked_about = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM attention_rules
         WHERE user_id = ? AND active = 1 AND effect IN ('always_tell', 'boost')
           AND topic_key LIKE ?",
        user_id,
        kind_prefix
    )
    .fetch_one(db)
    .await?;
    if asked_about > 0 && pace < Pace::Normal {
        pace = Pace::Normal;
        reason = plain_reason(pace, true, language).to_string();
    }
    // Something the user wants solved: the fastest need wins.
    let needs = sqlx::query!(
        "SELECT pace, reason FROM watch_needs WHERE user_id = ? AND source_id = ? ORDER BY created_at",
        user_id,
        source_id
    )
    .fetch_all(db)
    .await?;
    for need in needs {
        if let Some(wanted) = Pace::parse(&need.pace).filter(|wanted| *wanted > pace) {
            pace = wanted;
            reason = need.reason;
        }
    }
    Ok((pace, reason))
}

/// For this long back the Selu looks at what came of a watched thing.
const LEARNING_WINDOW_DAYS: i64 = 14;
/// With fewer things than this from one place it has not seen enough to judge.
const ENOUGH_TO_JUDGE: i64 = 20;

/// Whether a watched thing brought plenty in the last two weeks — over at
/// least a week — and none of it led to a card the user opened, acted on or
/// called useful.
async fn led_nowhere(db: &SqlitePool, source_id: &str, now: DateTime<Utc>) -> Result<bool> {
    let since = to_rfc3339_utc(now - Duration::days(LEARNING_WINDOW_DAYS));
    let seen = sqlx::query!(
        r#"SELECT COUNT(*) as "count!: i64", MIN(received_at) as "first: String"
           FROM signals WHERE source_id = ? AND received_at >= ?"#,
        source_id,
        since
    )
    .fetch_one(db)
    .await?;
    let week_ago = to_rfc3339_utc(now - Duration::days(LEARNING_WINDOW_DAYS / 2));
    if seen.count < ENOUGH_TO_JUDGE || seen.first.is_none_or(|first| first > week_ago) {
        return Ok(false);
    }
    let wanted = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "count!: i64" FROM cards c, json_each(c.signal_ids) used
           JOIN signals s ON s.id = used.value
           WHERE s.source_id = ? AND s.received_at >= ?
             AND (c.status IN ('opened', 'acted') OR c.feedback = 'useful')"#,
        source_id,
        since
    )
    .fetch_one(db)
    .await?;
    Ok(wanted == 0)
}

/// Decide which of the user's listeners core wants open; `providers::listen`
/// opens and closes them accordingly.
///
/// A listener that stands in for a watcher is the same thing arriving
/// sooner. It is wanted exactly while that watcher is asked to be fast, and
/// rests otherwise: the watcher's timer is enough for everything slower. A
/// listener that stands alone is the only way its things arrive, so it is
/// paced like a watcher and listened to whenever it is not resting.
async fn refresh_listeners(
    db: &SqlitePool,
    user_id: &str,
    floor: Pace,
    language: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let listeners = sqlx::query!(
        r#"SELECT id as "id!", provider_id, pace, pace_reason,
                  json_extract(config_json, '$.instead_of') as "instead_of: String"
           FROM sources WHERE user_id = ? AND mode = 'listen'"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    for listener in listeners {
        let (pace, reason) = match &listener.instead_of {
            Some(watcher_id) => {
                let watcher = sqlx::query!(
                    r#"SELECT pace, pace_reason FROM sources
                       WHERE user_id = ? AND provider_id = ? AND decl_id = ? AND mode = 'watch'
                         AND enabled = 1 AND stopped_by_user = 0"#,
                    user_id,
                    listener.provider_id,
                    watcher_id
                )
                .fetch_optional(db)
                .await?;
                match watcher {
                    Some(watcher) if watcher.pace == Pace::Fast.as_str() => {
                        (Pace::Fast, watcher.pace_reason)
                    }
                    _ => (Pace::Rest, None),
                }
            }
            None => {
                let (pace, reason) = wanted_pace(
                    db,
                    user_id,
                    &listener.id,
                    &listener.provider_id,
                    floor,
                    language,
                    now,
                )
                .await?;
                (pace, Some(reason))
            }
        };
        if listener.pace != pace.as_str() || listener.pace_reason != reason {
            let pace = pace.as_str();
            sqlx::query!(
                "UPDATE sources SET pace = ?, pace_reason = ? WHERE id = ?",
                pace,
                reason,
                listener.id
            )
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// How long before the day starts a resting watch takes its one look.
const REST_LOOK_LEAD_MINUTES: i64 = 15;

/// Name the watches a pending thing could be answered by, as a model named
/// them, and make each look more often for as long as the thing is open.
pub async fn need_for_loop(
    db: &SqlitePool,
    user_id: &str,
    loop_id: &str,
    loop_title: &str,
    watchable: &[Watchable],
    named: &[String],
    soon: bool,
    reason: Option<&str>,
    until: Option<DateTime<Utc>>,
) -> Result<usize> {
    let language = crate::i18n::user_language(db, user_id).await;
    let fallback = reason_for_loop(loop_title, &language);
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(&fallback);
    let mut added = 0;
    for name in named.iter().take(5) {
        let Some(found) = resolve_named(watchable, name) else {
            continue;
        };
        if add_need(
            db,
            user_id,
            &NewNeed {
                source_id: &found.source_id,
                pace: if soon { Pace::Fast } else { Pace::Normal },
                reason,
                reference: Some(json!({ "open_loop_id": loop_id })),
                until,
            },
        )
        .await?
        {
            added += 1;
        }
    }
    Ok(added)
}

// ── "What I watch": the generated list ───────────────────────────────────────

/// How often, in plain words.
fn how_often(mode: &str, pace: Pace, every_s: Option<i64>, language: &str) -> String {
    let de = german(language);
    match (mode, pace, every_s) {
        ("sync", _, _) if de => "immer wenn sich dein Gerät meldet".to_string(),
        ("sync", _, _) => "whenever your device checks in".to_string(),
        ("live", _, _) if de => "sofort, wenn etwas passiert".to_string(),
        ("live", _, _) => "the moment something happens".to_string(),
        ("listen", Pace::Rest, _) if de => "gerade nicht".to_string(),
        ("listen", Pace::Rest, _) => "not at the moment".to_string(),
        ("listen", _, _) if de => "sofort, wenn etwas passiert".to_string(),
        ("listen", _, _) => "the moment something happens".to_string(),
        ("inbound", _, _) if de => "sobald etwas ankommt".to_string(),
        ("inbound", _, _) => "as soon as something arrives".to_string(),
        (_, Pace::Rest, _) | (_, _, None) if de => {
            "einmal am Tag, bevor dein Tag beginnt".to_string()
        }
        (_, Pace::Rest, _) | (_, _, None) => "once a day, before your day starts".to_string(),
        (_, _, Some(every)) if every < 90 => {
            if de { "jede Minute" } else { "every minute" }.to_string()
        }
        (_, _, Some(every)) if every < 3300 => {
            let minutes = (every + 30) / 60;
            if de {
                format!("alle {minutes} Minuten")
            } else {
                format!("every {minutes} minutes")
            }
        }
        (_, _, Some(every)) if every < 5400 => if de {
            "etwa einmal pro Stunde"
        } else {
            "about once an hour"
        }
        .to_string(),
        (_, _, Some(every)) if every <= 4 * 3600 => {
            let hours = (every + 1800) / 3600;
            if de {
                format!("etwa alle {hours} Stunden")
            } else {
                format!("about every {hours} hours")
            }
        }
        _ if de => "ein paar Mal am Tag".to_string(),
        _ => "a few times a day".to_string(),
    }
}

/// A poll's stable error code in plain words.
fn problem_message(code: &str, language: &str) -> &'static str {
    let de = german(language);
    match code {
        "not_set_up" if de => "Das muss noch einmal eingerichtet werden.",
        "not_set_up" => "This needs to be set up again.",
        "blocked" if de => "Du hast gesperrt, was ich dafür bräuchte.",
        "blocked" => "You have blocked what I would need for this.",
        _ if de => "Das kann ich gerade nicht lesen.",
        _ => "I can't read this at the moment.",
    }
}

/// What could not be used in what a provider says about itself, in plain
/// words. No code and no place in the declaration: those stay in `code` and
/// `at` for whoever made the skill.
fn declaration_problem_message(code: &str, language: &str) -> &'static str {
    use crate::providers::contract::codes;
    let (en, de) = match code {
        codes::CONTRACT_TOO_NEW => (
            "This was made for a newer Selu.",
            "Das wurde für ein neueres Selu gemacht.",
        ),
        codes::UNKNOWN_KEY => (
            "It has a setting I don't know, which I skipped.",
            "Eine Einstellung darin kenne ich nicht und habe sie übergangen.",
        ),
        codes::TOOL_NOT_FOUND | codes::TOOL_MISSING => (
            "It points at something this skill cannot do.",
            "Es verweist auf etwas, das dieser Skill nicht kann.",
        ),
        codes::TOOL_NOT_READ_ONLY => (
            "It would use something that can change things. On my own, I only use what just reads.",
            "Es würde etwas verwenden, das Dinge verändern kann. Von mir aus nutze ich nur, was bloß liest.",
        ),
        codes::LABEL_MISSING_LANGUAGE => (
            "A name is missing in English or in German.",
            "Ein Name fehlt auf Englisch oder auf Deutsch.",
        ),
        codes::BAD_PATH
        | codes::MAP_MISSING
        | codes::MAP_FIELD_MISSING
        | codes::ITEM_MISSING
        | codes::SYNC_MISSING => (
            "It does not say properly where to find what is needed.",
            "Es sagt nicht richtig, wo das Nötige zu finden ist.",
        ),
        codes::UNKNOWN_CONCEPT | codes::CONCEPT_NOT_AVAILABLE_YET => (
            "It is about a kind of thing I don't know.",
            "Es geht um eine Art von Dingen, die ich nicht kenne.",
        ),
        codes::UNKNOWN_KIND => (
            "It refers to something that was never described.",
            "Es verweist auf etwas, das nirgends beschrieben ist.",
        ),
        codes::BAD_ID | codes::DUPLICATE_ID | codes::KIND_RESERVED => (
            "A name in it is not allowed or is used twice.",
            "Ein Name darin ist nicht erlaubt oder kommt doppelt vor.",
        ),
        codes::BAD_VALUE => (
            "One of its settings has a value I cannot use.",
            "Eine Einstellung hat einen Wert, den ich nicht verwenden kann.",
        ),
        codes::NOT_AN_OBJECT
        | codes::CONTRACT_MISSING
        | codes::CONTRACT_UNSUPPORTED
        | codes::DESCRIPTOR_MISSING => (
            "It is not written the way I expect.",
            "Es ist nicht so geschrieben, wie ich es erwarte.",
        ),
        _ => (
            "Part of it could not be read.",
            "Ein Teil davon war nicht lesbar.",
        ),
    };
    if german(language) { de } else { en }
}

/// What has to be said about a provider as a whole, before (or instead of)
/// its rows: a stable code and one sentence.
fn provider_notice(
    origin: &str,
    status: &str,
    too_new: bool,
    has_items: bool,
    language: &str,
) -> Option<(&'static str, &'static str)> {
    let (code, en, de) = if too_new {
        (
            "needs_newer_selu",
            "Needs a newer Selu to watch things for you.",
            "Braucht ein neueres Selu, um für dich aufzupassen.",
        )
    } else if status == "ignored" {
        (
            "unreadable",
            "I can't watch anything here at the moment, because I couldn't make sense of how this is described.",
            "Hier kann ich gerade auf nichts achten, weil ich nicht verstanden habe, wie das beschrieben ist.",
        )
    } else if !has_items && origin == "skill" {
        (
            "not_set_up",
            "Not set up yet. Once it is, I can keep an eye on things here.",
            "Noch nicht eingerichtet. Danach kann ich hier für dich aufpassen.",
        )
    } else if !has_items {
        (
            "nothing_here",
            "Nothing here to keep an eye on at the moment.",
            "Hier gibt es gerade nichts, worauf ich achten kann.",
        )
    } else if status == "partial" {
        (
            "partial",
            "Something that could be watched here is missing, because part of how it is described didn't make sense to me.",
            "Etwas, worauf ich hier achten könnte, fehlt, weil ich einen Teil der Beschreibung nicht verstanden habe.",
        )
    } else {
        return None;
    };
    Some((code, if german(language) { de } else { en }))
}

/// Everything a provider declares it can watch — what is polled, what it
/// keeps up to date and what it reports by itself the moment it happens —
/// named in `language`. Read from the declaration alone, so it is there
/// before the skill is set up. A stream that stands in for a watcher is not
/// named again: it is the same thing arriving sooner.
fn declared_things(declaration: &Value, provider_name: &str, language: &str) -> Vec<Value> {
    let lang = if german(language) { "de" } else { "en" };
    let mut declared = Vec::new();
    for key in ["watchers", "context", "listeners"] {
        for entry in declaration
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            // A stream that stands in for a watcher is that watcher, not a
            // second thing to watch.
            if entry.get("instead_of").is_some_and(|of| !of.is_null()) {
                continue;
            }
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            // An entry without a name of its own goes by the provider's.
            let name = entry
                .get("label")
                .and_then(|label| label.get(lang))
                .and_then(Value::as_str)
                .unwrap_or(provider_name);
            declared.push(json!({ "id": id, "name": name }));
        }
    }
    declared
}

/// One row of "What I watch", as the list shows it.
pub async fn item(
    db: &SqlitePool,
    source_id: &str,
    language: &str,
    now: DateTime<Utc>,
) -> Result<Option<Value>> {
    list_item(db, source_id, language, now).await
}

/// One row of "What I watch", built from the source's state alone.
async fn list_item(
    db: &SqlitePool,
    source_id: &str,
    language: &str,
    now: DateTime<Utc>,
) -> Result<Option<Value>> {
    let Some(row) = sqlx::query!(
        r#"SELECT s.id as "id!", s.name, s.mode, s.pace, s.pace_reason, s.poll_every_s, s.last_ok_at,
                  s.last_error, s.paused_until, s.first_failed_at, s.next_poll_at, s.sensitivity, s.created_by, s.provider_id, s.target,
                  s.enabled as "enabled: bool", s.stopped_by_user as "stopped: bool",
                  s.user_id, s.decl_id, s.listen_state, p.origin as "origin?"
           FROM sources s LEFT JOIN providers p ON p.id = s.provider_id WHERE s.id = ?"#,
        source_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };
    let now_text = to_rfc3339_utc(now);
    let polled = row.mode == "watch";
    let listened = row.mode == "listen";
    let paced = polled || listened;
    let pace = Pace::parse(&row.pace).unwrap_or(Pace::Slow);
    // Whether this arrives the moment it happens right now: its own stream,
    // or the stream that stands in for this watcher.
    let stream_state = if listened {
        row.listen_state.clone()
    } else if polled && !row.stopped {
        sqlx::query_scalar!(
            r#"SELECT listen_state FROM sources
               WHERE user_id = ? AND provider_id = ? AND mode = 'listen' AND stopped_by_user = 0
                 AND json_extract(config_json, '$.instead_of') = ?"#,
            row.user_id,
            row.provider_id,
            row.decl_id
        )
        .fetch_optional(db)
        .await?
        .flatten()
    } else {
        None
    };
    let live = match stream_state.as_deref() {
        Some("open") => Some("listening"),
        Some("retrying") => Some("reconnecting"),
        Some("waiting") => Some("waiting"),
        _ => None,
    };
    let live_now = live == Some("listening");
    let paused = row
        .paused_until
        .as_deref()
        .is_some_and(|until| until > now_text.as_str());
    let very_busy = crate::providers::watch::is_very_busy(db, &row.id, now).await?;
    // A page or a feed the user or their Selu added: it can be taken away
    // again, and it says who added it.
    let own_watch = polled && crate::providers::core::is_own_watch(&row.provider_id);
    let state = if own_watch && !row.enabled && !row.stopped {
        // The Selu's idea; nothing is looked at until the user says yes.
        "suggested"
    } else if row.stopped || !row.enabled {
        "stopped"
    } else if paused {
        "paused"
    } else if paced && pace == Pace::Rest {
        "resting"
    } else if very_busy {
        "busy"
    } else {
        "watching"
    };
    // What is wrong, in one sentence — and for something that is looked at
    // on a timer: whether looking again can help, whether a look is running
    // right now, since when it could not be read and when the next try is.
    let problem_code = row
        .last_error
        .as_deref()
        .filter(|_| polled || (listened && live != Some("listening")));
    let problem = match problem_code {
        None => None,
        Some(code) => {
            let watched = polled && row.enabled && !row.stopped;
            let can_retry = watched && crate::providers::watch::can_try_again(code);
            let retrying = watched && crate::providers::watch::is_polling(db, &row.id).await?;
            Some(json!({
                "code": code,
                "message": problem_message(code, language),
                "can_retry": can_retry,
                "retrying": retrying,
                "since": row.first_failed_at.as_deref().filter(|_| polled),
                // Only said where a try by itself can work, and not while one runs.
                "next_try_at": row.next_poll_at.as_deref().filter(|_| can_retry && !retrying),
            }))
        }
    };
    Ok(Some(json!({
        "id": row.id,
        "name": row.name,
        // How things arrive: looked at on a timer, sent by a device, or posted from outside.
        "arrives": match row.mode.as_str() { "watch" => "polled", "sync" => "device", "listen" => "live", other => other },
        "state": state,
        "pace": paced.then_some(pace.as_str()),
        "every_seconds": if polled && !live_now { row.poll_every_s } else { None },
        "how_often": how_often(if live_now { "live" } else { &row.mode }, pace, row.poll_every_s, language),
        // One finished sentence, also for a row written before reasons were sentences.
        "reason": row.pace_reason.as_deref().filter(|_| paced).map(finished_sentence).filter(|reason| !reason.is_empty()),
        // Whether it arrives the moment it happens right now: "listening",
        // "reconnecting" (trying again; the timer covers meanwhile) or
        // "waiting" (as many as this Selu holds open are open).
        "live": if state == "watching" || state == "busy" { live } else { None },
        "last_checked_at": row.last_ok_at,
        "problem": problem,
        "stopped_by_user": row.stopped,
        "only_on_my_machine": row.sensitivity == "private",
        "added_by_selu": row.created_by == "selu" && row.origin.as_deref() == Some("core") && row.mode != "inbound",
        "added_by": own_watch.then_some(if row.created_by == "selu" { "selu" } else { "user" }),
        "address": own_watch.then_some(row.target),
        "removable": own_watch,
        "very_busy": very_busy,
    })))
}

/// `GET /api/v1/watching`: every provider that offers this user something
/// to watch, with what is watched, how often and why. Generated entirely
/// from declarations and state.
pub async fn list(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<Value> {
    let language = crate::i18n::user_language(db, user_id).await;
    let providers = sqlx::query!(
        r#"SELECT p.id as "id!", p.origin, p.status, p.declaration_json, p.problems_json
           FROM providers p
           WHERE p.origin = 'skill' OR EXISTS (SELECT 1 FROM sources s WHERE s.provider_id = p.id AND s.user_id = ?)
           ORDER BY CASE p.origin WHEN 'skill' THEN 0 WHEN 'core' THEN 1 ELSE 2 END, p.id"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut groups = Vec::new();
    for provider in providers {
        let declaration: Value =
            serde_json::from_str(&provider.declaration_json).unwrap_or(Value::Null);
        let label = declaration.get("label");
        let name = label
            .and_then(|label| label.get(if german(&language) { "de" } else { "en" }))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                provider
                    .id
                    .split_once(':')
                    .map_or(provider.id.as_str(), |(_, id)| id)
                    .to_string()
            });
        let mut problems: Vec<Value> =
            serde_json::from_str(&provider.problems_json).unwrap_or_default();
        for problem in &mut problems {
            let message = declaration_problem_message(
                problem
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &language,
            );
            if let Some(problem) = problem.as_object_mut() {
                problem.insert("message".to_string(), json!(message));
            }
        }
        let too_new = problems
            .iter()
            .any(|problem| problem.get("code").and_then(Value::as_str) == Some("contract_too_new"));
        let source_ids = sqlx::query_scalar!(
            r#"SELECT id as "id!" FROM sources WHERE provider_id = ? AND user_id = ?
                 -- What the user said no thanks to is kept, not shown.
                 AND declined_at IS NULL
                 -- A stream that stands in for a watcher is not a second
                 -- thing to watch: it shows on the watcher's row.
                 AND NOT (mode = 'listen' AND json_extract(config_json, '$.instead_of') IS NOT NULL)
               ORDER BY created_at, id"#,
            provider.id,
            user_id
        )
        .fetch_all(db)
        .await?;
        let mut items = Vec::new();
        for source_id in source_ids {
            if let Some(item) = list_item(db, &source_id, &language, now).await? {
                items.push(item);
            }
        }
        let notice = provider_notice(
            &provider.origin,
            &provider.status,
            too_new,
            !items.is_empty(),
            &language,
        );
        groups.push(json!({
            "provider": {
                "id": provider.id,
                "origin": provider.origin,
                "name": name,
                "status": provider.status,
                "needs_newer_selu": too_new,
                // What is to be said about the provider as a whole, if anything.
                "problem": notice.map(|(code, message)| json!({ "code": code, "message": message })),
                // What in its description could not be used: `code` and `at`
                // for its maker, `message` for everyone else.
                "problems": problems,
                "declared": declared_things(&declaration, &name, &language),
            },
            "items": items,
        }));
    }
    Ok(json!({ "watching": groups }))
}

/// `GET /api/v1/system/checks`: everything anyone's Selu watches on a timer
/// that could not be read last time, for whoever looks after this Selu.
/// Which case it was is a code core knows by itself; what a tool or the
/// outside world said is not kept anywhere and so is not here either.
pub async fn failing_checks(db: &SqlitePool, language: &str, now: DateTime<Utc>) -> Result<Value> {
    let now_text = to_rfc3339_utc(now);
    let rows = sqlx::query!(
        r#"SELECT s.id as "id!", s.name, s.provider_id, s.decl_id, s.last_error as "code!",
                  s.last_error_cause, s.first_failed_at, s.last_failed_at, s.failed_polls,
                  s.failures, s.paused_until, s.next_poll_at, s.last_ok_at,
                  p.origin as "origin?", p.declaration_json as "declaration_json?",
                  u.display_name as "person?"
           FROM sources s
           LEFT JOIN providers p ON p.id = s.provider_id
           LEFT JOIN users u ON u.id = s.user_id
           WHERE s.mode = 'watch' AND s.last_error IS NOT NULL
             AND s.enabled = 1 AND s.stopped_by_user = 0 AND s.declined_at IS NULL
           ORDER BY COALESCE(s.last_failed_at, s.created_at) DESC, s.id LIMIT 200"#
    )
    .fetch_all(db)
    .await?;
    let lang = if german(language) { "de" } else { "en" };
    let checks: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let declaration: Value = row
                .declaration_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or(Value::Null);
            let provider_name = declaration
                .get("label")
                .and_then(|label| label.get(lang))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    row.provider_id
                        .split_once(':')
                        .map_or(row.provider_id.as_str(), |(_, id)| id)
                        .to_string()
                });
            // The declared tool, for finding the failed polls in the log.
            let tool = ["watchers", "context"].iter().find_map(|key| {
                declaration
                    .get(key)?
                    .as_array()?
                    .iter()
                    .find(|entry| entry.get("id").and_then(Value::as_str) == Some(&row.decl_id))?
                    .get("tool")?
                    .as_str()
                    .map(str::to_string)
            });
            let resting = row
                .paused_until
                .as_deref()
                .is_some_and(|until| until > now_text.as_str());
            json!({
                "id": row.id,
                "name": row.name,
                "person": row.person,
                "provider": { "id": row.provider_id, "origin": row.origin, "name": provider_name },
                "watch": row.decl_id,
                "tool": tool,
                // The code the person's row is worded from, and which case it was.
                "code": row.code,
                "cause": row.last_error_cause.unwrap_or_else(|| row.code.clone()),
                "first_failed_at": row.first_failed_at,
                "last_failed_at": row.last_failed_at,
                "failed_count": row.failed_polls,
                "in_a_row": row.failures,
                "resting_until": row.paused_until.filter(|_| resting),
                "next_try_at": row.next_poll_at,
                "last_ok_at": row.last_ok_at,
            })
        })
        .collect();
    Ok(json!({ "checks": checks }))
}

/// What the user may change about something that is watched: stop it (and
/// start it again), and keep it to models on their own machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceChange {
    pub stopped: Option<bool>,
    pub only_on_my_machine: Option<bool>,
}

/// Apply the user's change. `None` when the source is not theirs.
pub async fn change_source(
    db: &SqlitePool,
    user_id: &str,
    source_id: &str,
    change: SourceChange,
    now: DateTime<Utc>,
) -> Result<Option<Value>> {
    let owned = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM sources WHERE id = ? AND user_id = ?",
        source_id,
        user_id
    )
    .fetch_one(db)
    .await?;
    if owned == 0 {
        return Ok(None);
    }
    if let Some(stopped) = change.stopped {
        if stopped {
            sqlx::query!(
                "UPDATE sources SET stopped_by_user = 1 WHERE id = ?",
                source_id
            )
            .execute(db)
            .await?;
        } else {
            // Starting again is a fresh start: what went wrong before is forgotten
            // and the next look is now.
            let now_text = to_rfc3339_utc(now);
            sqlx::query!(
                "UPDATE sources SET stopped_by_user = 0, failures = 0, paused_until = NULL, last_error = NULL,
                        last_error_cause = NULL, first_failed_at = NULL, last_failed_at = NULL, failed_polls = 0,
                        next_poll_at = CASE WHEN mode = 'watch' THEN ? ELSE next_poll_at END
                 WHERE id = ?",
                now_text,
                source_id
            )
            .execute(db)
            .await?;
            // Starting something the Selu only suggested is the user's yes.
            crate::providers::core::watches::start(db, user_id, source_id).await?;
        }
    }
    if let Some(private) = change.only_on_my_machine {
        let sensitivity = if private { "private" } else { "normal" };
        sqlx::query!(
            "UPDATE sources SET sensitivity = ? WHERE id = ?",
            sensitivity,
            source_id
        )
        .execute(db)
        .await?;
    }
    let language = crate::i18n::user_language(db, user_id).await;
    list_item(db, source_id, &language, now).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interval_follows_the_pace_inside_the_declared_bounds() {
        // The plan's mail example: between two minutes and half an hour.
        assert_eq!(interval_range(Pace::Fast, 120, 1800), Some((120, 120, 120)));
        assert_eq!(
            interval_range(Pace::Normal, 120, 1800),
            Some((232, 930, 465))
        );
        assert_eq!(
            interval_range(Pace::Slow, 120, 1800),
            Some((465, 1800, 1800))
        );
        assert_eq!(interval_range(Pace::Rest, 120, 1800), None);
        // Core's floor holds whatever was declared.
        assert_eq!(interval_range(Pace::Fast, 5, 10), Some((60, 60, 60)));
        // One declared interval leaves nothing to choose.
        assert_eq!(
            interval_range(Pace::Normal, 600, 600),
            Some((600, 600, 600))
        );
    }

    #[test]
    fn how_eager_the_selu_is_sets_the_floor() {
        assert_eq!(floor_for("quiet"), Pace::Rest);
        assert_eq!(floor_for("balanced"), Pace::Slow);
        assert_eq!(floor_for("eager"), Pace::Normal);
        assert!(Pace::Fast > Pace::Normal && Pace::Normal > Pace::Slow && Pace::Slow > Pace::Rest);
    }

    #[test]
    fn a_reason_is_always_one_finished_sentence() {
        // A sentence stays as it is.
        for sentence in [
            "You're waiting for the roofer's offer.",
            "Du wartest auf das Angebot vom Dachdecker.",
            "Is the refund in yet?",
            "I look more often because of “the refund”.",
        ] {
            assert_eq!(finished_sentence(sentence), sentence);
        }
        // A clause is completed in its own language.
        assert_eq!(
            finished_sentence("because you're waiting for the roofer's offer"),
            "I look more often because you're waiting for the roofer's offer."
        );
        assert_eq!(
            finished_sentence("Weil du auf das Angebot wartest"),
            "Ich schaue öfter nach, weil du auf das Angebot wartest."
        );
        // Anything else gets a capital and a full stop, on one line.
        assert_eq!(
            finished_sentence("  the offer is \n due today "),
            "The offer is due today."
        );
        assert_eq!(finished_sentence(""), "");
        // Core's own reasons are sentences in both languages.
        for language in ["en", "de"] {
            for (pace, rule) in [
                (Pace::Rest, false),
                (Pace::Slow, false),
                (Pace::Normal, true),
            ] {
                let reason = plain_reason(pace, rule, language);
                assert_eq!(finished_sentence(reason), reason);
            }
            let reason = reason_for_loop("the refund", language);
            assert_eq!(finished_sentence(&reason), reason);
            let reason = reason_for_own_choice(language);
            assert_eq!(finished_sentence(reason), reason);
        }
    }

    #[test]
    fn a_model_names_a_watch_by_its_number_or_its_id() {
        let list = vec![
            Watchable {
                source_id: "s-1".into(),
                label: "Ledger — Movements".into(),
                description: "A booking.".into(),
            },
            Watchable {
                source_id: "s-2".into(),
                label: "Letters — Inbox".into(),
                description: String::new(),
            },
        ];
        assert_eq!(resolve_named(&list, "W2").unwrap().source_id, "s-2");
        assert_eq!(resolve_named(&list, " w1 ").unwrap().source_id, "s-1");
        assert_eq!(resolve_named(&list, "s-2").unwrap().source_id, "s-2");
        assert!(resolve_named(&list, "W3").is_none());
        assert!(resolve_named(&list, "W0").is_none());
        assert_eq!(
            watchable_lines(&list),
            "- W1 · Ledger — Movements · A booking.\n- W2 · Letters — Inbox"
        );
    }

    #[tokio::test]
    async fn a_watched_thing_that_led_nowhere_rests_until_something_is_wanted_from_it() {
        let app = crate::proactive::test_support::test_app().await;
        let db = &app.state.db;
        let now = Utc::now();
        let user: &str = &app.user_id;
        sqlx::query(
            "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash)
             VALUES ('skill:news', 'skill', 1, '{}', 'h')",
        )
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name)
             VALUES ('src', ?, 'skill:news', 'items', 'watch', 'News')",
        )
        .bind(user)
        .execute(db)
        .await
        .unwrap();
        let pace = || async {
            wanted_pace(db, user, "src", "skill:news", Pace::Slow, "en", now)
                .await
                .unwrap()
        };
        let add_signals = |from: i64, count: i64, days_ago: i64| async move {
            for index in from..from + count {
                let at = to_rfc3339_utc(now - Duration::days(days_ago) + Duration::seconds(index));
                sqlx::query(
                    "INSERT INTO signals (id, user_id, source_id, provider_id, kind, dedup_key, title,
                                          payload_json, occurred_at, received_at)
                     VALUES (?, ?, 'src', 'skill:news', 'skill:news.item', ?, 'An item', '{}', ?, ?)",
                )
                .bind(format!("s{index}"))
                .bind(user)
                .bind(format!("s{index}"))
                .bind(&at)
                .bind(&at)
                .execute(db)
                .await
                .unwrap();
            }
        };

        // Plenty, but all of it from the last days: too early to judge.
        add_signals(0, 25, 2).await;
        assert_eq!(pace().await.0, Pace::Slow);

        // Plenty over more than a week and nothing opened: it rests, and says why.
        add_signals(100, 3, 10).await;
        let (rested, why) = pace().await;
        assert_eq!(rested, Pace::Rest);
        assert!(why.contains("once a day"), "{why}");

        // Something the user asked to hear about wins over the habit.
        sqlx::query(
            "INSERT INTO attention_rules (id, user_id, effect, rule_text, topic_key, origin)
             VALUES ('r1', ?, 'always_tell', 'news', 'skill:news.item', 'stated')",
        )
        .bind(user)
        .execute(db)
        .await
        .unwrap();
        assert_eq!(pace().await.0, Pace::Normal);
        sqlx::query("DELETE FROM attention_rules")
            .execute(db)
            .await
            .unwrap();

        // One card from here that was opened: it is worth watching after all.
        sqlx::query(
            "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                                decision, status, signal_ids)
             VALUES ('c1', ?, 'heads_up', 'T', '', '', 't', 70, 'today', 'notify', 'opened', '[\"s3\"]')",
        )
        .bind(user)
        .execute(db)
        .await
        .unwrap();
        assert_eq!(pace().await.0, Pace::Slow);
    }
}
