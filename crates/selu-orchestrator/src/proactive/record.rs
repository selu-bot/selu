//! Record: the signals of the last days, written out as a replay fixture.
//!
//! `selu-orchestrator proactive record <out.json> [--days 14] [--user <username>]`
//! reads what really came in — the signals, what the cheap model made of each,
//! and the picture of the user at this moment (open loops, people, interests,
//! rules) — and writes a fixture `proactive replay` can play. Where the user
//! did something with the card a signal led to, that becomes the label the
//! replay compares with: opened, acted on or marked useful means telling was
//! right; put aside unopened or "less like this" means it was not.
//!
//! This is how thresholds and prompts are tuned on real days: record two
//! weeks, change something, replay, read what changed. The file holds what
//! the signals said — it is the user's own data and stays on their machine.
//! The database is only read.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::proactive::triage;
use crate::services::timestamps::to_rfc3339_utc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub out: PathBuf,
    pub days: i64,
    /// Only this user (by username). Everybody when not given.
    pub user: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            out: PathBuf::new(),
            days: 14,
            user: None,
        }
    }
}

fn parsed(raw: Option<&str>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Null)
}

/// What the user did with the cards a signal led to, as the decisions a
/// replay should accept for it. `None` when they did nothing telling.
fn label(cards: &[(String, Option<String>)]) -> Option<Value> {
    let wanted = cards.iter().any(|(status, feedback)| {
        matches!(status.as_str(), "opened" | "acted") || feedback.as_deref() == Some("useful")
    });
    let unwanted = cards.iter().any(|(status, feedback)| {
        status == "dismissed" || matches!(feedback.as_deref(), Some("not_useful" | "less"))
    });
    match (wanted, unwanted) {
        (true, false) => Some(json!({ "decision": "escalate" })),
        (false, true) => Some(json!({ "decision": "drop", "also_ok": ["hold"] })),
        _ => None,
    }
}

/// One user's part of a fixture: (their entry under `users`, their signals).
async fn user_part(
    db: &SqlitePool,
    user_id: &str,
    key: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    kinds: &mut BTreeMap<String, Value>,
) -> Result<(Value, Vec<Value>)> {
    let user = sqlx::query!(
        r#"SELECT display_name as "display_name!", language as "language!", timezone as "timezone!"
           FROM users WHERE id = ?"#,
        user_id
    )
    .fetch_one(db)
    .await?;
    let persona = crate::persona::load(db, user_id).await?;

    let loops = sqlx::query!(
        r#"SELECT id as "id!", kind as "kind!", title as "title!", people_json as "people_json!",
                  created_at as "created_at!"
           FROM open_loops WHERE user_id = ? AND status = 'open' ORDER BY created_at"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let mut loop_names = HashMap::new();
    let open_loops: Vec<Value> = loops
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let name = format!("L{}", index + 1);
            loop_names.insert(row.id.clone(), name.clone());
            let awaited = parsed(Some(&row.people_json))[0]["name"]
                .as_str()
                .unwrap_or("")
                .to_string();
            json!({ "id": name, "kind": row.kind, "title": row.title,
                    "since": row.created_at.get(..10).unwrap_or(""), "awaited": awaited })
        })
        .collect();

    let people: Vec<Value> = sqlx::query!(
        r#"SELECT name as "name!", relation, importance as "importance!"
           FROM people WHERE user_id = ? ORDER BY importance DESC, name"#,
        user_id
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|row| json!({ "name": row.name, "relation": row.relation, "importance": row.importance }))
    .collect();
    let interests: Vec<String> = sqlx::query_scalar!(
        r#"SELECT fact_text as "fact_text!" FROM user_profile
           WHERE user_id = ? AND category = 'interests' ORDER BY created_at"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    let rules: Vec<Value> = sqlx::query!(
        r#"SELECT effect as "effect!", rule_text as "rule_text!", topic_key, cel_filter, match_json
           FROM attention_rules WHERE user_id = ? AND state = 'active' ORDER BY created_at"#,
        user_id
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|row| {
        // What a stated rule matches goes along as it is stored. One
        // narrowed to a person or a watched thing names them by an id of
        // this database, which a replay does not have: there it fits nothing.
        let stated_match = row
            .match_json
            .and_then(|stored| serde_json::from_str::<Value>(&stored).ok());
        json!({ "text": row.rule_text, "effect": row.effect,
                "topic_key": row.topic_key, "cel_filter": row.cel_filter,
                "match": stated_match })
    })
    .collect();

    // What the user did with each card, by the signals it came from.
    let since_text = to_rfc3339_utc(since);
    let mut outcomes: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    for card in sqlx::query!(
        r#"SELECT signal_ids as "signal_ids!", status as "status!", feedback
           FROM cards WHERE user_id = ? AND created_at >= ?"#,
        user_id,
        since_text
    )
    .fetch_all(db)
    .await?
    {
        for id in parsed(Some(&card.signal_ids))
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            outcomes
                .entry(id.to_string())
                .or_default()
                .push((card.status.clone(), card.feedback.clone()));
        }
    }

    let rows = sqlx::query!(
        r#"SELECT id as "id!", kind as "kind!", title as "title!", people_json as "people_json!",
                  refs_json as "refs_json!", hint_importance, hint_urgency, recall_json,
                  payload_json as "payload_json!", status as "status!", tier, score, reason
           FROM signals WHERE user_id = ? AND received_at >= ? ORDER BY received_at, id"#,
        user_id,
        since_text
    )
    .fetch_all(db)
    .await?;
    let described = triage::load_kinds(db, rows.iter().map(|row| row.kind.clone()), "en").await?;
    for (kind, info) in described {
        kinds.entry(kind).or_insert_with(|| {
            json!({ "provider_label": info.provider_label, "label": info.label,
                    "description": info.description, "importance": info.importance,
                    "urgency": info.urgency, "may_interrupt": info.may_interrupt })
        });
    }

    let mut signals = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let recall = parsed(row.recall_json.as_deref());
        let recall_lines: Vec<String> = recall
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|hit| {
                let line = hit["line"].as_str()?;
                Some(format!(
                    "{line} ({})",
                    hit["strength"].as_str().unwrap_or("text")
                ))
            })
            .collect();
        let tied_to = recall
            .as_array()
            .into_iter()
            .flatten()
            .filter(|hit| hit["type"] == "open_loop")
            .find_map(|hit| loop_names.get(hit["id"].as_str()?));
        let people: Vec<Value> = parsed(Some(&row.people_json))
            .as_array()
            .into_iter()
            .flatten()
            .map(|person| json!({ "name": person["name"], "match": person["match"] }))
            .collect();
        let mut signal = json!({
            "id": format!("{key}-{}", index + 1),
            "user": key,
            "kind": row.kind,
            "title": row.title,
            "hints": { "importance": row.hint_importance, "urgency": row.hint_urgency },
            "people": people,
            "recall": recall_lines,
            "refs": parsed(Some(&row.refs_json)),
            "payload": parsed(Some(&row.payload_json)),
        });
        // Only the cheap model's answers are played back; what a rule
        // decided is decided again by the rules of the fixture.
        let decision = match row.status.as_str() {
            "dropped" => Some("drop"),
            "held" => Some("hold"),
            "escalated" | "handled" => Some("escalate"),
            _ => None,
        };
        if let (Some(1), Some(decision)) = (row.tier, decision) {
            signal["recorded"] = json!({ "decision": decision, "score": row.score.unwrap_or(0),
                                         "reason": row.reason, "loop": tied_to });
        }
        if let Some(expected) = outcomes.get(&row.id).and_then(|cards| label(cards)) {
            signal["expected"] = expected;
        }
        signals.push(signal);
    }

    Ok((
        json!({
            "name": user.display_name, "language": user.language, "timezone": user.timezone,
            "now": to_rfc3339_utc(now), "proactivity": persona.proactivity,
            "open_loops": open_loops, "people": people, "interests": interests, "rules": rules,
        }),
        signals,
    ))
}

/// The fixture for the signals since `since`, for one user or for everybody.
pub async fn fixture(
    db: &SqlitePool,
    username: Option<&str>,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Value> {
    let people =
        sqlx::query!(r#"SELECT id as "id!", username as "username!" FROM users ORDER BY username"#)
            .fetch_all(db)
            .await?;
    let mut kinds = BTreeMap::new();
    let (mut users, mut signals) = (serde_json::Map::new(), Vec::new());
    for person in people
        .iter()
        .filter(|person| username.is_none_or(|name| name == person.username))
    {
        let (user, mut theirs) =
            user_part(db, &person.id, &person.username, since, now, &mut kinds).await?;
        if theirs.is_empty() && username.is_none() {
            continue;
        }
        users.insert(person.username.clone(), user);
        signals.append(&mut theirs);
    }
    if let (Some(name), true) = (username, users.is_empty()) {
        bail!("There is nobody called `{name}` here.");
    }
    Ok(json!({ "version": 1, "kinds": kinds, "users": users, "signals": signals }))
}

/// Write the fixture and say what is in it.
pub async fn run(db: &SqlitePool, options: &Options) -> Result<String> {
    let now = Utc::now();
    let days = options.days.clamp(1, 90);
    let fixture = fixture(db, options.user.as_deref(), now - Duration::days(days), now).await?;
    let signals = fixture["signals"].as_array().map_or(0, Vec::len);
    let labelled = fixture["signals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|signal| signal.get("expected").is_some())
        .count();
    std::fs::write(&options.out, serde_json::to_string_pretty(&fixture)?)
        .with_context(|| format!("write {}", options.out.display()))?;
    Ok(format!(
        "Wrote {signals} signals of the last {days} days to {} ({labelled} with a label from what was done with their card).\n\
         Play them with: selu-orchestrator proactive replay {} --no-closer-look",
        options.out.display(),
        options.out.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::test_app;

    #[test]
    fn what_was_done_with_a_card_becomes_the_label() {
        let card = |status: &str, feedback: Option<&str>| {
            (status.to_string(), feedback.map(str::to_string))
        };
        assert_eq!(
            label(&[card("opened", None)]),
            Some(json!({ "decision": "escalate" }))
        );
        assert_eq!(
            label(&[card("seen", Some("useful"))]),
            Some(json!({ "decision": "escalate" }))
        );
        assert_eq!(
            label(&[card("dismissed", None)]),
            Some(json!({ "decision": "drop", "also_ok": ["hold"] }))
        );
        // Seen and left alone, or both at once, says nothing.
        assert_eq!(label(&[card("seen", None)]), None);
        assert_eq!(
            label(&[card("opened", None), card("dismissed", None)]),
            None
        );
        assert_eq!(label(&[]), None);
    }

    #[tokio::test]
    async fn the_signals_of_the_last_days_become_a_fixture_a_replay_can_read() {
        let app = test_app().await;
        let db = &app.state.db;
        let now = Utc::now();
        let recent = to_rfc3339_utc(now - Duration::days(2));
        let old = to_rfc3339_utc(now - Duration::days(30));
        for (id, at, status, tier) in [
            ("sig-new", &recent, "escalated", Some(1)),
            ("sig-rule", &recent, "dropped", Some(0)),
            ("sig-old", &old, "dropped", Some(1)),
        ] {
            sqlx::query(
                "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                                      hint_importance, occurred_at, received_at, status, tier, score, reason)
                 VALUES (?, ?, 'device:test', 'event.added', ?, ?, '{\"a\":1}', 'high', ?, ?, ?, ?, 80, 'matters')",
            )
            .bind(id)
            .bind(&app.user_id)
            .bind(id)
            .bind(format!("Title {id}"))
            .bind(at)
            .bind(at)
            .bind(status)
            .bind(tier)
            .execute(db)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                                decision, status, signal_ids)
             VALUES ('c1', ?, 'heads_up', 'T', '', '', 't', 70, 'today', 'notify', 'opened', '[\"sig-new\"]')",
        )
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO attention_rules (id, user_id, effect, rule_text, origin, match_json, created_at)
             VALUES ('r1', ?1, 'boost', 'anything from school', 'stated', NULL, '2026-01-01T00:00:00Z'),
                    ('r2', ?1, 'always_tell', 'every new appointment', 'stated',
                     '{\"kinds\":[\"event.added\"],\"each_time\":true,\"even_in_quiet_hours\":false}',
                     '2026-01-02T00:00:00Z')",
        )
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();

        let made = fixture(db, None, now - Duration::days(14), now)
            .await
            .unwrap();
        assert_eq!(made["version"], 1);
        let signals = made["signals"].as_array().unwrap();
        assert_eq!(signals.len(), 2, "the old one is left out");
        let new = signals
            .iter()
            .find(|s| s["title"] == "Title sig-new")
            .unwrap();
        assert_eq!(new["recorded"]["decision"], "escalate");
        assert_eq!(new["recorded"]["score"], 80);
        assert_eq!(new["expected"]["decision"], "escalate");
        assert_eq!(new["hints"]["importance"], "high");
        assert_eq!(new["payload"]["a"], 1);
        let by_rule = signals
            .iter()
            .find(|s| s["title"] == "Title sig-rule")
            .unwrap();
        assert!(by_rule.get("recorded").is_none(), "rules decide again");
        let user = &made["users"][new["user"].as_str().unwrap()];
        assert!(user["now"].as_str().is_some());
        // A rule goes along with what it matches; one in words only has none.
        assert_eq!(
            user["rules"],
            json!([
                { "text": "anything from school", "effect": "boost", "topic_key": null,
                  "cel_filter": null, "match": null },
                { "text": "every new appointment", "effect": "always_tell", "topic_key": null,
                  "cel_filter": null,
                  "match": { "kinds": ["event.added"], "each_time": true, "even_in_quiet_hours": false } },
            ])
        );
        assert!(made["kinds"].get("event.added").is_some());

        assert!(fixture(db, Some("nobody-here"), now, now).await.is_err());
    }
}
