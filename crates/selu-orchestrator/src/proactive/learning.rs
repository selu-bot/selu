//! Getting quieter and more accurate with use (M7).
//!
//! Once a day the Selu looks back at what became of what it said:
//!
//! - **Habits.** A kind of thing the user keeps putting aside, or said
//!   "less like this" to three times, becomes a rule — but a rule that would
//!   silence something is only *proposed*: the user is asked once, on a
//!   card, and it applies only after a yes. A no is remembered and not asked
//!   again.
//! - **The user's day.** When their day usually starts is read from when
//!   they first write on a day.
//! - **People.** Someone whose things the user opens and acts on matters a
//!   little more; someone whose things are always put aside, a little less.
//!   Nobody is made "matters most" or taken from there by this.
//! - **How did I do.** Once a week, one quiet card with the week in numbers.
//!
//! Nothing here names a skill or a kind: the keys are the ones cards and
//! signals carry, and the words come from what providers declared.

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, Timelike, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::activity::{self, NewEntry};
use crate::notifications::outbox;
use crate::proactive::cards::{self, Card, Proposal};
use crate::proactive::delivery::Decision;
use crate::proactive::user_time_zone;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// "Less like this" this often on one kind of thing is a habit.
pub const LESS_LIKE_THIS_TIMES: i64 = 3;
/// Shown this often before "always put aside" counts as a habit.
const PUT_ASIDE_MIN_SHOWN: i64 = 6;
/// A week, for the "how did I do" card.
const WEEK_DAYS: i64 = 7;
/// Days looked back at for the start of the day, and how many of them must
/// have something to go by.
const ROUTINE_DAYS: i64 = 21;
const ROUTINE_MIN_DAYS: usize = 5;
/// Days looked back at for who matters, and between two changes for one
/// person.
const PEOPLE_DAYS: i64 = 30;

/// The action kind of a button that answers a question core itself asked.
/// What the answer means is stored with the action (`value`).
pub const ACTION_ANSWER: &str = "answer";
const TOPIC_RULE: &str = "rule:";
const TOPIC_TRUST: &str = "trust:";
const TOPIC_WEEK: &str = "week:how-did-i-do";

/// What one pass did, for the log and the tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub rules_proposed: usize,
    pub rules_made: usize,
    pub days_learned: usize,
    pub people_changed: usize,
    pub weeks_told: usize,
}

/// One pass over every user. A failure for one user is logged and does not
/// stop the others.
pub async fn run(state: &AppState, now: DateTime<Utc>) -> Report {
    let mut report = Report::default();
    let users: Vec<String> = match sqlx::query_scalar!(r#"SELECT id as "id!" FROM users"#)
        .fetch_all(&state.db)
        .await
    {
        Ok(users) => users,
        Err(error) => {
            tracing::warn!("Could not list users to learn from: {error:#}");
            return report;
        }
    };
    for user_id in users {
        match reflect(state, &user_id, now).await {
            Ok(one) => {
                report.rules_proposed += one.rules_proposed;
                report.rules_made += one.rules_made;
                report.days_learned += one.days_learned;
                report.people_changed += one.people_changed;
                report.weeks_told += one.weeks_told;
            }
            Err(error) => tracing::warn!(user_id, "Could not learn from the day: {error:#}"),
        }
    }
    report
}

/// One pass for one user.
pub async fn reflect(state: &AppState, user_id: &str, now: DateTime<Utc>) -> Result<Report> {
    let mut report = Report::default();
    let (proposed, made) = learn_habits(state, user_id).await?;
    report.rules_proposed = proposed;
    report.rules_made = made;
    if learn_day_start(&state.db, user_id, now).await? {
        report.days_learned = 1;
    }
    report.people_changed = learn_people(&state.db, user_id, now).await?;
    if tell_week(state, user_id, now).await? {
        report.weeks_told = 1;
    }
    Ok(report)
}

// ── Habits ───────────────────────────────────────────────────────────────────

struct Habit {
    key: String,
    delivered: i64,
    engaged: i64,
    put_aside: i64,
    not_useful: i64,
}

impl Habit {
    /// The user keeps putting this aside, or said so.
    fn unwanted(&self) -> bool {
        self.not_useful >= LESS_LIKE_THIS_TIMES
            || (self.delivered >= PUT_ASIDE_MIN_SHOWN
                && self.engaged == 0
                && self.put_aside * 5 >= self.delivered * 4)
    }

    /// The user nearly always takes this up.
    fn wanted(&self) -> bool {
        self.delivered >= PUT_ASIDE_MIN_SHOWN
            && self.not_useful == 0
            && self.engaged * 5 >= self.delivered * 4
    }
}

/// The words for a kind: what its provider declared, or the key itself.
async fn kind_label(db: &SqlitePool, kind: &str, language: &str) -> String {
    match crate::proactive::triage::load_kinds(db, [kind.to_string()], language).await {
        Ok(kinds) => kinds
            .get(kind)
            .map(|info| info.label.trim().to_string())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| kind.replace(['_', '.'], " ")),
        Err(_) => kind.replace(['_', '.'], " "),
    }
}

/// Turn the counts into rules. Returns how many were proposed and how many
/// were made outright.
async fn learn_habits(state: &AppState, user_id: &str) -> Result<(usize, usize)> {
    let db = &state.db;
    // Only keys that are a kind of signal: those are what a rule can match.
    let rows = sqlx::query!(
        r#"SELECT topic_key as "key!", delivered, opened, acted, dismissed, ignored, useful, not_useful
           FROM attention_stats
           WHERE user_id = ?1
             AND topic_key IN (SELECT DISTINCT kind FROM signals WHERE user_id = ?1)
             AND topic_key NOT IN (SELECT topic_key FROM attention_rules
                                   WHERE user_id = ?1 AND topic_key IS NOT NULL
                                     AND state IN ('active', 'off', 'proposed', 'declined'))
           ORDER BY not_useful DESC, delivered DESC"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let language = crate::i18n::user_language(db, user_id).await;
    let waiting: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM attention_rules WHERE user_id = ? AND state = 'proposed'"#,
        user_id
    )
    .fetch_one(db)
    .await?;
    let (mut proposed, mut made) = (0, 0);
    for row in rows {
        let habit = Habit {
            key: row.key,
            delivered: row.delivered,
            engaged: row.opened + row.acted + row.useful,
            put_aside: row.dismissed + row.ignored,
            not_useful: row.not_useful,
        };
        let label = kind_label(db, &habit.key, &language).await;
        if habit.unwanted() {
            // One question at a time: the rest wait for the next day.
            if waiting > 0 || proposed > 0 {
                continue;
            }
            propose_rule(state, user_id, &habit, &label, &language).await?;
            proposed += 1;
        } else if habit.wanted() {
            // A rule that makes the Selu say more of what is wanted needs
            // no question; it can be switched off under "How I decide".
            let id = Uuid::new_v4().to_string();
            let rule_text = format!(
                "The user nearly always takes up what they are told about \"{label}\" \
                 ({} of {} times)",
                habit.engaged, habit.delivered
            );
            let shown = crate::i18n::t(&language, "learning.shown_boost").replace("{what}", &label);
            sqlx::query!(
                "INSERT INTO attention_rules (id, user_id, effect, rule_text, shown_text, topic_key, origin, confidence, active, state)
                 VALUES (?, ?, 'boost', ?, ?, ?, 'learned', 0.7, 1, 'active')",
                id,
                user_id,
                rule_text,
                shown,
                habit.key
            )
            .execute(db)
            .await?;
            let summary =
                crate::i18n::t(&language, "learning.activity_boost").replace("{what}", &label);
            activity::record_or_log(
                state,
                user_id,
                &NewEntry {
                    kind: "learned",
                    summary: &summary,
                    ..Default::default()
                },
            )
            .await;
            made += 1;
        }
    }
    Ok((proposed, made))
}

/// The actions of a card core asks a question on: each button carries the
/// answer it stands for.
fn answers(options: &[(&str, String)]) -> String {
    Value::Array(
        options
            .iter()
            .enumerate()
            .map(|(index, (value, label))| {
                json!({ "id": format!("a{}", index + 1), "kind": ACTION_ANSWER, "label": label, "value": value })
            })
            .collect(),
    )
    .to_string()
}

/// Put a question core asks in front of the user: a card whose buttons are
/// the answers.
pub(crate) async fn ask(
    state: &AppState,
    user_id: &str,
    proposal: &Proposal,
    options: &[(&str, String)],
) -> Result<Card> {
    let db = &state.db;
    let card = cards::insert(
        db,
        user_id,
        proposal,
        Decision::Ask.as_str(),
        None,
        None,
        &[],
    )
    .await?;
    let actions = answers(options);
    sqlx::query!(
        "UPDATE cards SET actions_json = ? WHERE id = ? AND user_id = ?",
        actions,
        card.id,
        user_id
    )
    .execute(db)
    .await?;
    let card = cards::get(db, user_id, &card.id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("card vanished after insert"))?;
    // A question about how the Selu should behave can wait: it is shown,
    // and never rings.
    outbox::announce_quietly(state, user_id, &card).await;
    Ok(card)
}

async fn propose_rule(
    state: &AppState,
    user_id: &str,
    habit: &Habit,
    label: &str,
    language: &str,
) -> Result<()> {
    let db = &state.db;
    let t = |key: &str| crate::i18n::t(language, key).to_string();
    let id = Uuid::new_v4().to_string();
    let rule_text = format!("The user does not want to be told about \"{label}\"");
    let shown = t("learning.shown_stop").replace("{what}", label);
    sqlx::query!(
        "INSERT INTO attention_rules (id, user_id, effect, rule_text, shown_text, topic_key, origin, confidence, active, state)
         VALUES (?, ?, 'never_tell', ?, ?, ?, 'learned', 0.7, 0, 'proposed')",
        id,
        user_id,
        rule_text,
        shown,
        habit.key
    )
    .execute(db)
    .await?;
    let body = if habit.not_useful >= LESS_LIKE_THIS_TIMES {
        t("learning.rule_body_less")
            .replace("{what}", label)
            .replace("{times}", &habit.not_useful.to_string())
    } else {
        t("learning.rule_body_aside")
            .replace("{what}", label)
            .replace("{aside}", &habit.put_aside.to_string())
            .replace("{shown}", &habit.delivered.to_string())
    };
    let proposal = Proposal {
        kind: "question".to_string(),
        title: t("learning.rule_title").replace("{what}", label),
        body_md: body,
        why: t("learning.rule_why"),
        topic_key: format!("{TOPIC_RULE}{id}"),
        importance: 40,
        urgency: "whenever".to_string(),
        actions: Vec::new(),
    };
    let card = ask(
        state,
        user_id,
        &proposal,
        &[
            ("yes", t("learning.rule_yes")),
            ("digest", t("learning.rule_digest")),
            ("no", t("learning.rule_no")),
        ],
    )
    .await?;
    sqlx::query!(
        "UPDATE attention_rules SET card_id = ? WHERE id = ?",
        card.id,
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The user answered a question about a habit. Returns `false` when the card
/// asked no such question.
pub async fn rule_answered(
    state: &AppState,
    user_id: &str,
    card_topic: &str,
    answer: &str,
) -> Result<bool> {
    let Some(rule_id) = card_topic.strip_prefix(TOPIC_RULE) else {
        return Ok(false);
    };
    let db = &state.db;
    let (effect, rule_state, active) = match answer {
        "yes" => ("never_tell", "active", 1),
        "digest" => ("digest_only", "active", 1),
        _ => ("never_tell", "declined", 0),
    };
    let now = to_rfc3339_utc(Utc::now());
    let changed = sqlx::query!(
        "UPDATE attention_rules SET effect = ?, state = ?, active = ?, updated_at = ?
         WHERE id = ? AND user_id = ? AND state = 'proposed'",
        effect,
        rule_state,
        active,
        now,
        rule_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected();
    if changed == 0 {
        return Ok(true);
    }
    if active == 1 {
        let language = crate::i18n::user_language(db, user_id).await;
        let what: Option<String> = sqlx::query_scalar!(
            "SELECT topic_key FROM attention_rules WHERE id = ?",
            rule_id
        )
        .fetch_optional(db)
        .await?
        .flatten();
        let label = kind_label(db, what.as_deref().unwrap_or(""), &language).await;
        let (key, shown_key) = if effect == "digest_only" {
            ("learning.activity_digest", "learning.shown_digest")
        } else {
            ("learning.activity_stop", "learning.shown_stop")
        };
        let shown = crate::i18n::t(&language, shown_key).replace("{what}", &label);
        sqlx::query!(
            "UPDATE attention_rules SET shown_text = ? WHERE id = ?",
            shown,
            rule_id
        )
        .execute(db)
        .await?;
        let summary = crate::i18n::t(&language, key).replace("{what}", &label);
        activity::record_or_log(
            state,
            user_id,
            &NewEntry {
                kind: "learned",
                summary: &summary,
                ..Default::default()
            },
        )
        .await;
    }
    Ok(true)
}

// ── The user's day ───────────────────────────────────────────────────────────

/// The middle one of the given minutes of the day.
fn median_minutes(mut minutes: Vec<u32>) -> Option<u32> {
    if minutes.is_empty() {
        return None;
    }
    minutes.sort_unstable();
    Some(minutes[minutes.len() / 2])
}

/// When the user's day usually starts, from when they first wrote on a day:
/// the middle one of the last weeks, rounded down to a quarter of an hour.
/// Only mornings count (04:00 up to 12:00) — someone who first writes in the
/// evening has not just got up.
pub fn day_start(first_of_day: &[NaiveTime]) -> Option<String> {
    let mornings: Vec<u32> = first_of_day
        .iter()
        .map(|time| time.hour() * 60 + time.minute())
        .filter(|minutes| (4 * 60..12 * 60).contains(minutes))
        .collect();
    if mornings.len() < ROUTINE_MIN_DAYS {
        return None;
    }
    let minutes = median_minutes(mornings)? / 15 * 15;
    Some(format!("{:02}:{:02}", minutes / 60, minutes % 60))
}

async fn learn_day_start(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<bool> {
    let tz = user_time_zone(db, user_id).await;
    let since = to_rfc3339_utc(now - Duration::days(ROUTINE_DAYS));
    let written: Vec<String> = sqlx::query_scalar!(
        r#"SELECT m.created_at as "at!" FROM messages m JOIN threads t ON t.id = m.thread_id
           WHERE t.user_id = ? AND m.role = 'user' AND m.created_at >= ?
           ORDER BY m.created_at"#,
        user_id,
        since
    )
    .fetch_all(db)
    .await?;
    let mut first_of_day: Vec<(chrono::NaiveDate, NaiveTime)> = Vec::new();
    for at in written {
        let Ok(at) = crate::services::timestamps::parse_utc(&at) else {
            continue;
        };
        let local = at.with_timezone(&tz);
        if first_of_day.last().map(|(day, _)| *day) != Some(local.date_naive()) {
            first_of_day.push((local.date_naive(), local.time()));
        }
    }
    let times: Vec<NaiveTime> = first_of_day.into_iter().map(|(_, time)| time).collect();
    let Some(learned) = day_start(&times) else {
        return Ok(false);
    };
    let known = sqlx::query!(
        "SELECT day_start_local, routine_learned_at FROM selu_persona WHERE user_id = ?",
        user_id
    )
    .fetch_optional(db)
    .await?;
    if let Some(known) = known {
        // A time the user set themselves stands.
        let set_by_user = known.day_start_local.is_some() && known.routine_learned_at.is_none();
        if set_by_user || known.day_start_local.as_deref() == Some(learned.as_str()) {
            return Ok(false);
        }
    }
    let stamp = to_rfc3339_utc(now);
    // A user who never changed anything about their Selu has no row yet.
    sqlx::query!(
        "INSERT INTO selu_persona (user_id, day_start_local, routine_learned_at) VALUES (?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET day_start_local = excluded.day_start_local,
                                            routine_learned_at = excluded.routine_learned_at",
        user_id,
        learned,
        stamp
    )
    .execute(db)
    .await?;
    Ok(true)
}

// ── People ───────────────────────────────────────────────────────────────────

/// Where a person's importance goes from what became of the cards that
/// named them: up one when the user mostly took those up, down one when they
/// were always put aside. 3 ("matters most") is the user's to give and to
/// take.
pub fn learned_importance(current: i64, engaged: i64, put_aside: i64) -> i64 {
    if current >= 3 {
        return current;
    }
    if engaged >= 3 && engaged >= put_aside * 2 {
        (current + 1).min(2)
    } else if put_aside >= 4 && engaged == 0 {
        (current - 1).max(0)
    } else {
        current
    }
}

async fn learn_people(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<usize> {
    let since = to_rfc3339_utc(now - Duration::days(PEOPLE_DAYS));
    let rows = sqlx::query!(
        r#"SELECT p.id as "id!", p.importance,
                  COALESCE(SUM(c.status IN ('opened', 'acted') OR c.feedback IN ('useful', 'more_like_this')), 0) as "engaged!: i64",
                  COALESCE(SUM(c.status IN ('dismissed', 'expired') OR c.feedback IN ('not_useful', 'less_like_this')), 0) as "put_aside!: i64"
           FROM people p
           JOIN cards c ON c.user_id = p.user_id AND c.created_at >= ?1
            AND EXISTS (SELECT 1 FROM json_each(c.people_json) j
                        WHERE json_extract(j.value, '$.person_id') = p.id)
           WHERE p.user_id = ?2
             AND (p.importance_learned_at IS NULL OR p.importance_learned_at < ?1)
           GROUP BY p.id, p.importance"#,
        since,
        user_id
    )
    .fetch_all(db)
    .await?;
    let stamp = to_rfc3339_utc(now);
    let mut changed = 0;
    for row in rows {
        let next = learned_importance(row.importance, row.engaged, row.put_aside);
        if next == row.importance {
            continue;
        }
        sqlx::query!(
            "UPDATE people SET importance = ?, importance_learned_at = ? WHERE id = ? AND user_id = ?",
            next,
            stamp,
            row.id,
            user_id
        )
        .execute(db)
        .await?;
        changed += 1;
    }
    Ok(changed)
}

// ── How did I do ─────────────────────────────────────────────────────────────

/// A week in numbers, counted the way `attention_stats` counts: every card
/// the Selu made once, and what became of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Week {
    pub told: i64,
    pub opened: i64,
    pub acted: i64,
    pub put_aside: i64,
    pub not_looked_at: i64,
    pub useful: i64,
    pub less_like_this: i64,
}

/// What became of the cards of the seven days before `now`. Questions core
/// asks about itself are left out: they are not something it "told".
pub async fn week(db: &SqlitePool, user_id: &str, now: DateTime<Utc>) -> Result<Week> {
    let since = to_rfc3339_utc(now - Duration::days(WEEK_DAYS));
    let until = to_rfc3339_utc(now);
    let row = sqlx::query!(
        r#"SELECT COUNT(*) as "told!: i64",
                  COALESCE(SUM(status = 'opened'), 0) as "opened!: i64",
                  COALESCE(SUM(status = 'acted'), 0) as "acted!: i64",
                  COALESCE(SUM(status = 'dismissed'), 0) as "put_aside!: i64",
                  COALESCE(SUM(status = 'expired' AND seen_at IS NULL), 0) as "not_looked_at!: i64",
                  COALESCE(SUM(feedback IN ('useful', 'more_like_this')), 0) as "useful!: i64",
                  COALESCE(SUM(feedback IN ('not_useful', 'less_like_this')), 0) as "less_like_this!: i64"
           FROM cards
           WHERE user_id = ? AND created_at >= ? AND created_at < ?
             AND topic_key NOT LIKE 'rule:%' AND topic_key NOT LIKE 'trust:%'
             AND topic_key NOT LIKE 'week:%' AND kind <> 'approval'"#,
        user_id,
        since,
        until
    )
    .fetch_one(db)
    .await?;
    Ok(Week {
        told: row.told,
        opened: row.opened,
        acted: row.acted,
        put_aside: row.put_aside,
        not_looked_at: row.not_looked_at,
        useful: row.useful,
        less_like_this: row.less_like_this,
    })
}

/// The week in one or two plain sentences.
pub fn week_words(week: &Week, language: &str) -> String {
    let t = |key: &str| crate::i18n::t(language, key).to_string();
    let mut parts = vec![
        t(if week.told == 1 {
            "learning.week_told_one"
        } else {
            "learning.week_told"
        })
        .replace("{told}", &week.told.to_string()),
    ];
    let mut became = Vec::new();
    for (count, key) in [
        (week.opened, "learning.week_opened"),
        (week.acted, "learning.week_acted"),
        (week.put_aside, "learning.week_put_aside"),
        (week.not_looked_at, "learning.week_not_looked_at"),
    ] {
        if count > 0 {
            became.push(t(key).replace("{n}", &count.to_string()));
        }
    }
    if !became.is_empty() {
        parts.push(format!("{}.", became.join(", ")));
    }
    if week.less_like_this > 0 {
        parts.push(t("learning.week_less").replace("{n}", &week.less_like_this.to_string()));
    }
    parts.join(" ")
}

/// Once a week, when there was something to tell about: one quiet card.
async fn tell_week(state: &AppState, user_id: &str, now: DateTime<Utc>) -> Result<bool> {
    let db = &state.db;
    let since = to_rfc3339_utc(now - Duration::days(WEEK_DAYS));
    let recent: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM cards
           WHERE user_id = ? AND topic_key = ? AND created_at >= ?"#,
        user_id,
        TOPIC_WEEK,
        since
    )
    .fetch_one(db)
    .await?;
    if recent > 0 {
        return Ok(false);
    }
    // Not before the Selu has been at it for a week.
    let first: Option<String> = sqlx::query_scalar!(
        "SELECT MIN(created_at) FROM cards WHERE user_id = ?",
        user_id
    )
    .fetch_one(db)
    .await?;
    if first.is_none_or(|first| first > since) {
        return Ok(false);
    }
    let numbers = week(db, user_id, now).await?;
    if numbers.told == 0 {
        return Ok(false);
    }
    let language = crate::i18n::user_language(db, user_id).await;
    let t = |key: &str| crate::i18n::t(&language, key).to_string();
    let proposal = Proposal {
        // Not a question that waits for ever: it leaves by itself.
        kind: "heads_up".to_string(),
        title: t("learning.week_title"),
        body_md: format!(
            "{}\n\n{}",
            week_words(&numbers, &language),
            t("learning.week_ask")
        ),
        why: t("learning.week_why"),
        topic_key: TOPIC_WEEK.to_string(),
        importance: 20,
        urgency: "whenever".to_string(),
        actions: vec![cards::ProposedAction {
            kind: "reply".to_string(),
            label: t("learning.week_reply"),
        }],
    };
    let card = cards::insert(
        db,
        user_id,
        &proposal,
        Decision::Silent.as_str(),
        None,
        None,
        &[],
    )
    .await?;
    outbox::announce_quietly(state, user_id, &card).await;
    Ok(true)
}

// ── Earned trust ─────────────────────────────────────────────────────────────

/// The user said yes to something. When that was the third yes to the same
/// reversible action, ask once whether to just do it from now on. Returns
/// whether the question was asked.
pub async fn offer_trust(
    state: &AppState,
    user_id: &str,
    approval: &crate::permissions::approvals::Approval,
) -> Result<bool> {
    use crate::permissions::tool_policy::{self, EARNED_AFTER_APPROVALS};
    let db = &state.db;
    if approval.risk != "write" {
        return Ok(false);
    }
    // A tool that reaches someone earns trust for that someone, never for
    // the action as a whole (`proactive::recipients`) — also when this
    // call did not say whom it reaches.
    if approval.notes.per_recipient || approval.notes.recipient.is_some() {
        return Ok(false);
    }
    let (capability_id, tool_name) = (&approval.capability_id, &approval.tool_name);
    // Whoever set this tool themselves has already decided.
    if tool_policy::get_user_override(db, user_id, capability_id, tool_name)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    let times =
        crate::permissions::approvals::times_approved(db, user_id, capability_id, tool_name)
            .await?;
    if times < EARNED_AFTER_APPROVALS {
        return Ok(false);
    }
    let id = Uuid::new_v4().to_string();
    // Once per action: the row is the memory of having asked.
    let asked = sqlx::query!(
        "INSERT OR IGNORE INTO trust_offers (id, user_id, capability_id, tool_name) VALUES (?, ?, ?, ?)",
        id,
        user_id,
        capability_id,
        tool_name
    )
    .execute(db)
    .await?
    .rows_affected();
    let id = if asked == 0 {
        // The user took the choice back at some point: it is earned again
        // by as many further yeses, and then asked about once more.
        let earned_again = sqlx::query_scalar!(
            r#"UPDATE trust_offers SET answer = NULL, answered_at = NULL, card_id = NULL
               WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND answer = 'withdrawn'
                 AND (SELECT COUNT(*) FROM approvals a
                      WHERE a.user_id = trust_offers.user_id
                        AND a.capability_id = trust_offers.capability_id
                        AND a.tool_name = trust_offers.tool_name
                        AND a.status = 'approved'
                        AND a.decided_at >= trust_offers.answered_at) >= ?
               RETURNING id as "id!""#,
            user_id,
            capability_id,
            tool_name,
            EARNED_AFTER_APPROVALS
        )
        .fetch_optional(db)
        .await?;
        match earned_again {
            Some(id) => id,
            None => return Ok(false),
        }
    } else {
        id
    };
    let language = crate::i18n::user_language(db, user_id).await;
    let t = |key: &str| crate::i18n::t(&language, key).to_string();
    let what = approval.tool_label.trim();
    let proposal = Proposal {
        kind: "question".to_string(),
        title: t("trust.offer_title"),
        body_md: t("trust.offer_body")
            .replace("{what}", what)
            .replace("{times}", &times.to_string()),
        why: t("trust.offer_why"),
        topic_key: format!("{TOPIC_TRUST}{id}"),
        importance: 40,
        urgency: "whenever".to_string(),
        actions: Vec::new(),
    };
    let card = ask(
        state,
        user_id,
        &proposal,
        &[("yes", t("trust.offer_yes")), ("no", t("trust.offer_no"))],
    )
    .await?;
    sqlx::query!(
        "UPDATE trust_offers SET card_id = ? WHERE id = ?",
        card.id,
        id
    )
    .execute(db)
    .await?;
    Ok(true)
}

/// The user answered "shall I just do it from now on?". The answer becomes
/// their own setting for that action — the same one "Skills" shows — so it
/// can be changed there at any time. Returns `false` when the card asked no
/// such question.
pub async fn trust_answered(
    state: &AppState,
    user_id: &str,
    card_topic: &str,
    answer: &str,
) -> Result<bool> {
    use crate::permissions::tool_policy::{self, ToolPolicy};
    let Some(offer_id) = card_topic.strip_prefix(TOPIC_TRUST) else {
        return Ok(false);
    };
    let db = &state.db;
    let yes = answer == "yes";
    let stored = if yes { "yes" } else { "no" };
    let now = to_rfc3339_utc(Utc::now());
    let Some(offer) = sqlx::query!(
        "UPDATE trust_offers SET answer = ?, answered_at = ?
         WHERE id = ? AND user_id = ? AND answer IS NULL
         RETURNING capability_id, tool_name",
        stored,
        now,
        offer_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(true);
    };
    let policy = if yes {
        ToolPolicy::Allow
    } else {
        ToolPolicy::Ask
    };
    tool_policy::set_policies(
        db,
        user_id,
        &[(offer.capability_id, offer.tool_name, policy)],
    )
    .await?;
    if yes {
        let language = crate::i18n::user_language(db, user_id).await;
        let title: Option<String> = sqlx::query_scalar!(
            "SELECT body_md FROM cards WHERE user_id = ? AND topic_key = ?",
            user_id,
            card_topic
        )
        .fetch_optional(db)
        .await?;
        let summary = crate::i18n::t(&language, "trust.activity_yes").to_string();
        activity::record_or_log(
            state,
            user_id,
            &NewEntry {
                kind: "learned",
                summary: &summary,
                why: title.as_deref(),
                ..Default::default()
            },
        )
        .await;
    }
    Ok(true)
}

/// Something the user told the Selu to just do from now on.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct StandingChoice {
    pub id: String,
    /// What is done without asking, as the user was asked about it.
    pub what: String,
    /// The skill it belongs to, when it is still installed.
    pub skill: Option<String>,
    /// When the user said so.
    pub since: String,
    /// Set when it only holds for one recipient: the name they are known by.
    pub recipient: Option<String>,
}

/// The user's own "just do it from now on" choices that are in effect:
/// they said yes to the question, and the action is still allowed for them.
/// Newest first.
pub async fn standing_choices(state: &AppState, user_id: &str) -> Result<Vec<StandingChoice>> {
    let rows = sqlx::query!(
        r#"SELECT o.id as "id!", o.capability_id, o.tool_name, o.answered_at,
                  (SELECT a.tool_label FROM approvals a
                   WHERE a.user_id = o.user_id AND a.capability_id = o.capability_id
                     AND a.tool_name = o.tool_name
                   ORDER BY a.created_at DESC, a.id DESC LIMIT 1) as "label?: String"
           FROM trust_offers o
           JOIN tool_policies p ON p.user_id = o.user_id AND p.capability_id = o.capability_id
                               AND p.tool_name = o.tool_name AND p.policy = 'allow'
           WHERE o.user_id = ? AND o.answer = 'yes'
           ORDER BY o.answered_at DESC, o.id"#,
        user_id
    )
    .fetch_all(&state.db)
    .await?;
    let skills = state.skills.load_full();
    // A choice about a skill this person no longer has is kept for when
    // they get it back, and not listed until then.
    let theirs = crate::agents::access::Access::load(&state.db).await?;
    let skill_of = |capability_id: &str| {
        skills
            .values()
            .find(|skill| skill.capability_manifests.contains_key(capability_id))
    };
    let wording = |label: Option<String>, tool_name: &str| {
        label
            .map(|label| label.trim().to_string())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| tool_name.replace('_', " "))
    };
    let mut choices: Vec<StandingChoice> = rows
        .into_iter()
        .filter(|row| {
            skill_of(&row.capability_id).is_none_or(|skill| theirs.allows(&skill.id, user_id))
        })
        .map(|row| StandingChoice {
            id: row.id,
            what: wording(row.label, &row.tool_name),
            skill: skill_of(&row.capability_id).map(|skill| skill.name.clone()),
            since: row.answered_at.unwrap_or_default(),
            recipient: None,
        })
        .collect();
    // What was allowed for one recipient only is listed with the rest.
    for one in crate::proactive::recipients::standing(&state.db, user_id).await? {
        let skill = skill_of(&one.capability_id);
        if skill.is_some_and(|skill| !theirs.allows(&skill.id, user_id)) {
            continue;
        }
        // A recipient the skill has since marked as never eligible is not
        // allowed any more, and not listed as if it were.
        let ruled_out = skill
            .and_then(|skill| skill.capability_manifests.get(&one.capability_id))
            .and_then(|manifest| {
                manifest
                    .tools
                    .iter()
                    .find(|tool| tool.name == one.tool_name)
            })
            .is_some_and(|tool| {
                tool.recipient
                    .as_ref()
                    .is_none_or(|recipient| recipient.never_for(&one.recipient_key))
            });
        if ruled_out {
            continue;
        }
        choices.push(StandingChoice {
            id: one.id,
            what: wording(one.label, &one.tool_name),
            skill: skill.map(|skill| skill.name.clone()),
            since: one.since,
            recipient: Some(one.recipient_name.unwrap_or_default()),
        });
    }
    choices.sort_by(|a, b| b.since.cmp(&a.since));
    Ok(choices)
}

/// Take a "just do it from now on" back: from the next time on the Selu
/// asks again. Returns `false` when the user has no such choice.
pub async fn withdraw_standing_choice(
    state: &AppState,
    user_id: &str,
    choice_id: &str,
) -> Result<bool> {
    let db = &state.db;
    let now = to_rfc3339_utc(Utc::now());
    let mut tx = db.begin().await?;
    let Some(offer) = sqlx::query!(
        "UPDATE trust_offers SET answer = 'withdrawn', answered_at = ?
         WHERE id = ? AND user_id = ? AND answer = 'yes'
         RETURNING capability_id, tool_name",
        now,
        choice_id,
        user_id
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        drop(tx);
        // Not one for a whole action: perhaps one for a single recipient.
        return crate::proactive::recipients::withdraw(state, user_id, choice_id).await;
    };
    // Only the "just do it" itself is taken back: a stricter setting made
    // elsewhere since stays as it is.
    sqlx::query!(
        "DELETE FROM tool_policies
         WHERE user_id = ? AND capability_id = ? AND tool_name = ? AND policy = 'allow'",
        user_id,
        offer.capability_id,
        offer.tool_name
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let language = crate::i18n::user_language(db, user_id).await;
    let summary = crate::i18n::t(&language, "trust.activity_withdrawn").to_string();
    let label: Option<String> = sqlx::query_scalar!(
        "SELECT tool_label FROM approvals
         WHERE user_id = ? AND capability_id = ? AND tool_name = ?
         ORDER BY created_at DESC, id DESC LIMIT 1",
        user_id,
        offer.capability_id,
        offer.tool_name
    )
    .fetch_optional(db)
    .await?;
    activity::record_or_log(
        state,
        user_id,
        &NewEntry {
            kind: "learned",
            summary: &summary,
            why: label.as_deref(),
            ..Default::default()
        },
    )
    .await;
    Ok(true)
}

#[cfg(test)]
mod tests;
