//! Replay: a recorded day played through the real funnel.
//!
//! `selu-orchestrator proactive replay <fixture.json>` loads recorded signals
//! and the picture of their user (open loops, people, rules, what was told)
//! into a scratch database and runs them through the rule tier, the cheap
//! model and the closer look — the same code the server runs, at the moment
//! the fixture says it is. Delivery is a dry run: cards are made and the
//! policy decides what would happen to them, but the users of a replay have
//! no phone and no messaging channel, so nothing is ever sent.
//!
//! Without `--live` no model is called: the cheap model's answers come from
//! the fixture (`recorded`), and so do the closer looks (`closer_look`) when
//! the fixture has them. With `--live` the instance's own models are asked;
//! the scratch database is then a copy of the real one, so the model setup
//! and its credentials are there. The real database is never written to.
//!
//! This is the tool for tuning prompts and thresholds without waiting for
//! real life: change something, replay, read what changed.
//!
//! A fixture (`"version": 1`) has three parts:
//! - `kinds`: what each kind of signal is, as its provider would declare it
//!   (`provider_label`, `label`, `description`, `importance`, `urgency`,
//!   optionally `prior`: "shown 9 / opened 4 / dismissed 3").
//! - `users`: per user `name`, `language`, `timezone`, `now` (RFC 3339 — the
//!   moment everything is decided at), `proactivity`, and the picture of
//!   them: `open_loops` (`id`, `kind`, `title`, `since`, `awaited`),
//!   `people` (`name`, `relation`, `importance`), `interests`, `rules`
//!   (`text`, optionally `effect`, `topic_key`, `cel_filter`, and `match` —
//!   what a stated rule matches, as `proactive::matching` stores it), `told`.
//! - `signals`: `id`, `user`, `kind`, `title`, `hints`, `people`, `recall`,
//!   optionally `payload` and `refs`; `expected` (`decision`, `also_ok`,
//!   `loop`) is the label a result is compared with; `recorded` (`decision`,
//!   `score`, `reason`, `loop`) is the cheap model's answer to play back;
//!   `closer_look` is the closer look's — `{"card": {…}}` with the arguments
//!   of `propose_card`, or `{"stay_quiet": "why"}`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::capabilities::{CapabilityEngine, egress_proxy, runner::CapabilityRunner};
use crate::channels::ChannelRegistry;
use crate::config::AppConfig;
use crate::llm::provider::{
    ChatMessage, ChunkStream, LlmProvider, LlmResponse, ToolCall, ToolSpec,
};
use crate::permissions::CredentialStore;
use crate::proactive::tools::{PROPOSE_CARD, STAY_QUIET};
use crate::proactive::{deliberate, triage};
use crate::services::docker_storage::DockerStorage;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

const RECORDED: &str = "recorded";
/// A user's closer looks end after this many runs, whatever is still waiting.
const MAX_RUNS_PER_USER: usize = 25;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub fixture: PathBuf,
    /// Ask the instance's own models instead of playing back recorded answers.
    pub live: bool,
    /// Stop after triage.
    pub no_closer_look: bool,
    /// Only this user of the fixture.
    pub user: Option<String>,
    /// Only the first `limit` signals of each user.
    pub limit: Option<usize>,
    /// Print every signal, not only the ones worth reading.
    pub all: bool,
    /// Keep the scratch database and say where it is.
    pub keep: bool,
}

/// What became of one signal in triage.
#[derive(Debug, Clone)]
pub struct SignalOutcome {
    pub fixture_id: String,
    pub user: String,
    pub title: String,
    /// 0 = the rule tier decided, 1 = the cheap model.
    pub tier: i64,
    /// `drop`, `hold`, `escalate` — or `waiting` when nothing judged it.
    pub decision: String,
    pub reason: String,
    /// The open loop the cheap model tied it to, as the fixture names it.
    pub open_loop: Option<String>,
    pub expected: Option<Expected>,
}

#[derive(Debug, Clone)]
pub struct Expected {
    pub decisions: Vec<String>,
    pub open_loop: Option<String>,
}

impl SignalOutcome {
    /// Whether the decision is one the fixture's label accepts. `None` when
    /// the signal carries no label.
    pub fn acceptable(&self) -> Option<bool> {
        self.expected
            .as_ref()
            .map(|expected| expected.decisions.iter().any(|ok| *ok == self.decision))
    }

    pub fn wrong_drop(&self) -> bool {
        self.decision == "drop" && self.acceptable() == Some(false)
    }
}

/// One closer look and what it led to.
#[derive(Debug, Clone)]
pub struct LookOutcome {
    pub user: String,
    pub about: Vec<String>,
    /// Title, the delivery policy's decision, its note.
    pub cards: Vec<(String, String, Option<String>)>,
    /// How the look ended, in core's words ("stayed quiet: …").
    pub ended: String,
}

#[derive(Debug, Clone, Default)]
pub struct ModelUse {
    pub purpose: String,
    pub model: String,
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Debug, Default)]
pub struct Report {
    pub live: bool,
    pub users: Vec<(String, String, String)>,
    pub signals: Vec<SignalOutcome>,
    pub looks: Vec<LookOutcome>,
    /// Why closer looks were not played, when they were not.
    pub looks_skipped: Option<&'static str>,
    pub model_use: Vec<ModelUse>,
    /// Notifications queued for anybody of the replay. Always 0.
    pub notifications_queued: i64,
    pub kept_at: Option<PathBuf>,
}

// ── Recorded answers ─────────────────────────────────────────────────────────

/// What the fixture recorded for one signal, by its title.
#[derive(Debug, Clone, Default)]
struct Recording {
    triage: Option<Value>,
    /// The title of the open loop the recorded answer names.
    loop_title: Option<String>,
    closer_look: Option<Value>,
}

/// A model that answers from the fixture. It reads the prompt it is given —
/// which signals, numbered how; which open loops, numbered how — so the
/// answers fit whatever the real prompt builder made of the batch.
struct RecordedModel {
    by_title: HashMap<String, Recording>,
}

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `- L3 · waiting_on · Title · since 9 Dec · awaited: …` → (3, "Title").
fn loop_line(line: &str) -> Option<(usize, String)> {
    let rest = line.strip_prefix("- L")?;
    let (number, rest) = rest.split_once(" · ")?;
    let (_, rest) = rest.split_once(" · ")?;
    let title = &rest[..rest.rfind(" · since ")?];
    Some((number.parse().ok()?, title.to_string()))
}

/// `s4 · kind · Title · hints: normal, today · people: …` → (4, "Title").
fn signal_line(line: &str) -> Option<(usize, String)> {
    let rest = line.strip_prefix('s')?;
    let (number, rest) = rest.split_once(" · ")?;
    let (_, rest) = rest.split_once(" · ")?;
    let title = &rest[..rest.rfind(" · hints: ")?];
    Some((number.parse().ok()?, title.to_string()))
}

impl RecordedModel {
    fn triage_reply(&self, prompt: &str) -> String {
        let loops: HashMap<String, usize> = prompt
            .lines()
            .filter_map(loop_line)
            .map(|(number, title)| (title, number))
            .collect();
        let fenced = prompt
            .split_once("<signals>")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let results: Vec<Value> = fenced
            .lines()
            .filter_map(signal_line)
            .filter_map(|(number, title)| {
                let recording = self.by_title.get(&title)?;
                let recorded = recording.triage.as_ref()?;
                let open_loop = recording
                    .loop_title
                    .as_ref()
                    .and_then(|title| loops.get(title))
                    .map(|number| format!("L{number}"));
                Some(json!({
                    "id": format!("s{number}"),
                    "score": recorded["score"],
                    "decision": recorded["decision"],
                    "reason": recorded["reason"],
                    "loop": open_loop,
                }))
            })
            .collect();
        json!({ "results": results }).to_string()
    }

    fn closer_look(&self, prompt: &str) -> LlmResponse {
        let mut calls = Vec::new();
        let mut reasons = Vec::new();
        for (title, recording) in &self.by_title {
            let Some(recorded) = &recording.closer_look else {
                continue;
            };
            if !prompt.contains(title.as_str()) {
                continue;
            }
            if let Some(card) = recorded.get("card").filter(|card| card.is_object()) {
                calls.push(ToolCall {
                    id: Uuid::new_v4().to_string(),
                    name: PROPOSE_CARD.to_string(),
                    arguments: card.clone(),
                });
            } else if let Some(reason) = recorded.get("stay_quiet").and_then(Value::as_str) {
                reasons.push(reason.to_string());
            }
        }
        if calls.is_empty() {
            reasons.sort();
            let reason = if reasons.is_empty() {
                "nothing was recorded for this look".to_string()
            } else {
                reasons.join(" ")
            };
            calls.push(ToolCall {
                id: Uuid::new_v4().to_string(),
                name: STAY_QUIET.to_string(),
                arguments: json!({ "reason": reason }),
            });
        }
        // A stable order, whatever the map's.
        calls.sort_by(|a, b| a.arguments.to_string().cmp(&b.arguments.to_string()));
        LlmResponse::ToolCalls(calls)
    }
}

#[async_trait]
impl LlmProvider for RecordedModel {
    fn id(&self) -> &str {
        RECORDED
    }

    async fn chat(
        &self,
        messages: &[ChatMessage],
        _tools: &[ToolSpec],
        _temperature: f32,
    ) -> Result<LlmResponse> {
        let last_user = messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.as_text())
            .unwrap_or("");
        let is_triage = messages
            .first()
            .is_some_and(|first| first.content.as_text() == triage::TIER1_SYSTEM);
        if is_triage {
            return Ok(LlmResponse::Text(self.triage_reply(last_user)));
        }
        // A closer look: propose or stay quiet once, then say nothing more.
        if messages.iter().any(|message| message.role == "tool") {
            return Ok(LlmResponse::Text(String::new()));
        }
        Ok(self.closer_look(last_user))
    }

    async fn chat_stream(
        &self,
        _messages: &[ChatMessage],
        _tools: &[ToolSpec],
        _temperature: f32,
    ) -> Result<ChunkStream> {
        bail!("recorded answers do not stream")
    }
}

// ── The scratch database ─────────────────────────────────────────────────────

fn sqlite_path(database_url: &str) -> Option<PathBuf> {
    let rest = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))?;
    let path = rest.split('?').next().unwrap_or(rest);
    (!path.is_empty() && path != ":memory:").then(|| PathBuf::from(path))
}

/// A consistent copy of the real database, made through a read-only
/// connection: the real one is not written to, not even to migrate it.
async fn copy_database(database_url: &str, to: &Path) -> Result<()> {
    use sqlx::ConnectOptions;
    let from = sqlite_path(database_url).context("the database is not a SQLite file")?;
    if !from.exists() {
        bail!(
            "There is no database at {} to take the model setup from.",
            from.display()
        );
    }
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(database_url)?
        .read_only(true)
        .create_if_missing(false);
    let mut connection = options
        .connect()
        .await
        .context("open the database read-only")?;
    let target = to.display().to_string();
    sqlx::query("VACUUM INTO ?")
        .bind(target)
        .execute(&mut connection)
        .await
        .context("copy the database")?;
    Ok(())
}

/// An application state on the scratch database: the bundled assistant only,
/// no channels, no devices.
fn scratch_state(config: &AppConfig, db: SqlitePool, root: &Path, live: bool) -> Result<AppState> {
    let mut config = config.clone();
    config.installed_agents_dir = root.display().to_string();
    let docker_storage = DockerStorage::new(db.clone(), root.to_path_buf());
    let runner = CapabilityRunner::new(
        egress_proxy::new_registry(),
        &config.egress_proxy_addr,
        docker_storage.clone(),
        "replay",
    )?;
    let mut skills = HashMap::new();
    skills.insert(
        crate::agents::bundled::SELU_ID.to_string(),
        crate::agents::bundled::default_agent(),
    );
    // Recorded answers need no credentials; live ones are read with the
    // instance's own key.
    let key = match crate::permissions::store::parse_key(&config.encryption_key) {
        Ok(key) => key,
        Err(error) if live => return Err(error),
        Err(_) => [0u8; 32],
    };
    Ok(AppState::new(
        db.clone(),
        config,
        skills,
        docker_storage,
        CapabilityEngine::new(runner),
        ChannelRegistry::new(),
        CredentialStore::new(db, key),
    ))
}

// ── Loading a fixture ────────────────────────────────────────────────────────

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// "9 Dec", "9. Dez", "2026-12-09" → that day at noon, in the year of `now`
/// (the year before when that would be in the future).
fn since_date(raw: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let at_noon = |date: NaiveDate| Utc.from_utc_datetime(&date.and_hms_opt(12, 0, 0)?).into();
    if let Ok(date) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d") {
        return at_noon(date);
    }
    let mut parts = raw.split_whitespace();
    let day: u32 = parts.next()?.trim_end_matches('.').parse().ok()?;
    let month_name = parts.next()?.trim_end_matches('.').to_lowercase();
    let month = [
        "jan", "feb", "m", "apr", "ma", "jun", "jul", "aug", "sep", "o", "nov", "de",
    ]
    .iter()
    .position(|prefix| match *prefix {
        // "mar"/"mär" against "may"/"mai".
        "m" => month_name.starts_with("mar") || month_name.starts_with("mä"),
        "ma" => month_name.starts_with("may") || month_name.starts_with("mai"),
        "o" => month_name.starts_with("oct") || month_name.starts_with("okt"),
        "de" => month_name.starts_with("dec") || month_name.starts_with("dez"),
        prefix => month_name.starts_with(prefix),
    })? as u32
        + 1;
    let this_year = NaiveDate::from_ymd_opt(now.year(), month, day)?;
    let date = if at_noon(this_year)? > now {
        NaiveDate::from_ymd_opt(now.year() - 1, month, day)?
    } else {
        this_year
    };
    at_noon(date)
}

struct LoadedUser {
    key: String,
    user_id: String,
    name: String,
    now: DateTime<Utc>,
    /// Fixture loop id ↔ row id.
    loops: Vec<(String, String, String)>,
    people: HashMap<String, String>,
}

/// Split a kind into the provider that owns it and the name it declared:
/// `skill:letters.message` → (`skill:letters`, `message`). Kinds core raises itself
/// (`event.added`) have no provider of their own.
fn kind_owner(kind: &str) -> Option<(&str, &str)> {
    if crate::providers::concepts::is_core_kind(kind) {
        return None;
    }
    kind.rsplit_once('.')
}

/// The kinds the fixture describes, as provider declarations — the only
/// place core ever learns what a kind is.
async fn load_kinds(db: &SqlitePool, fixture: &Value) -> Result<()> {
    let Some(kinds) = fixture.get("kinds").and_then(Value::as_object) else {
        return Ok(());
    };
    let mut providers: HashMap<String, (String, Vec<Value>)> = HashMap::new();
    for (kind, info) in kinds {
        let Some((provider, declared)) = kind_owner(kind) else {
            continue;
        };
        let entry = providers
            .entry(provider.to_string())
            .or_insert_with(|| (text(info, "provider_label").to_string(), Vec::new()));
        let mut signal = json!({
            "kind": declared,
            "label": { "en": text(info, "label") },
            "description": text(info, "description"),
        });
        for key in ["importance", "urgency", "may_interrupt"] {
            if let Some(value) = info.get(key) {
                signal[key] = value.clone();
            }
        }
        entry.1.push(signal);
    }
    for (provider, (label, signals)) in providers {
        let declaration = json!({ "label": { "en": label }, "signals": signals }).to_string();
        sqlx::query!(
            "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash, status)
             VALUES (?, 'skill', 1, ?, 'replay', 'ok')
             ON CONFLICT(id) DO UPDATE SET declaration_json = excluded.declaration_json, status = 'ok'",
            provider,
            declaration
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn load_user(
    db: &SqlitePool,
    fixture: &Value,
    run: &str,
    key: &str,
    user: &Value,
) -> Result<LoadedUser> {
    let user_id = format!("replay-{run}-{key}");
    let name = text(user, "name").to_string();
    let language = if text(user, "language").starts_with("de") {
        "de"
    } else {
        "en"
    };
    let timezone = Some(text(user, "timezone"))
        .filter(|zone| zone.parse::<chrono_tz::Tz>().is_ok())
        .unwrap_or("UTC");
    let now = DateTime::parse_from_rfc3339(text(user, "now"))
        .map(|now| now.with_timezone(&Utc))
        .with_context(|| format!("user `{key}` needs `now` as an RFC 3339 time"))?;
    sqlx::query!(
        "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
         VALUES (?, ?, ?, 'replay', ?, ?)",
        user_id,
        user_id,
        name,
        language,
        timezone
    )
    .execute(db)
    .await?;
    // The Selu chat and the notebook live on the browser pipe; there is no
    // phone and no messaging channel, so nothing can be sent.
    crate::services::pipes::ensure_web_pipe(db, &user_id, &name).await;
    if let Some(proactivity) = user.get("proactivity").and_then(Value::as_str) {
        if let Err(crate::persona::UpdateError::Storage(error)) = crate::persona::update(
            db,
            &user_id,
            &json!({ "proactivity": proactivity }),
            crate::persona::Scope::Settings,
        )
        .await
        {
            return Err(error);
        }
    }

    let mut people = HashMap::new();
    for person in user
        .get("people")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = Uuid::new_v4().to_string();
        let (name, relation) = (
            text(person, "name"),
            person.get("relation").and_then(Value::as_str),
        );
        let importance = person
            .get("importance")
            .and_then(Value::as_i64)
            .unwrap_or(1);
        sqlx::query!(
            "INSERT INTO people (id, user_id, name, relation, importance, source) VALUES (?, ?, ?, ?, ?, 'replay')",
            id,
            user_id,
            name,
            relation,
            importance
        )
        .execute(db)
        .await?;
        people.insert(name.to_string(), id);
    }
    // People only signals name are known too, with what the signal says.
    for signal in fixture["signals"].as_array().into_iter().flatten() {
        if text(signal, "user") != key {
            continue;
        }
        for person in signal
            .get("people")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = text(person, "name");
            let Some(importance) = person.get("importance").and_then(Value::as_i64) else {
                continue;
            };
            if name.is_empty() || people.contains_key(name) {
                continue;
            }
            let id = Uuid::new_v4().to_string();
            let relation = person.get("relation").and_then(Value::as_str);
            sqlx::query!(
                "INSERT INTO people (id, user_id, name, relation, importance, source) VALUES (?, ?, ?, ?, ?, 'replay')",
                id,
                user_id,
                name,
                relation,
                importance
            )
            .execute(db)
            .await?;
            people.insert(name.to_string(), id);
        }
    }

    let mut loops = Vec::new();
    for (index, open_loop) in user
        .get("open_loops")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let id = Uuid::new_v4().to_string();
        let awaited = text(open_loop, "awaited");
        let people_json = if awaited.is_empty() {
            "[]".to_string()
        } else {
            json!([{ "name": awaited, "person_id": people.get(awaited) }]).to_string()
        };
        let since = since_date(text(open_loop, "since"), now)
            .unwrap_or(now - Duration::days(index as i64 + 1));
        // Same day: the order of the fixture.
        let created_at = to_rfc3339_utc(since - Duration::seconds(index as i64));
        let (kind, title) = (text(open_loop, "kind"), text(open_loop, "title"));
        sqlx::query!(
            "INSERT INTO open_loops (id, user_id, kind, title, people_json, created_by, created_at)
             VALUES (?, ?, ?, ?, ?, 'user', ?)",
            id,
            user_id,
            kind,
            title,
            people_json,
            created_at
        )
        .execute(db)
        .await?;
        loops.push((text(open_loop, "id").to_string(), id, title.to_string()));
    }

    for interest in user
        .get("interests")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(interest) = interest.as_str() else {
            continue;
        };
        let id = Uuid::new_v4().to_string();
        sqlx::query!(
            "INSERT INTO user_profile (id, user_id, fact_text, category) VALUES (?, ?, ?, 'interests')",
            id,
            user_id,
            interest
        )
        .execute(db)
        .await?;
    }
    for rule in user
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = Uuid::new_v4().to_string();
        let rule_text = text(rule, "text");
        // Words only unless the fixture says more: the cheap model reads them.
        let effect = Some(text(rule, "effect"))
            .filter(|effect| !effect.is_empty())
            .unwrap_or("boost");
        let topic_key = rule.get("topic_key").and_then(Value::as_str);
        let cel_filter = rule.get("cel_filter").and_then(Value::as_str);
        let stated_match = rule
            .get("match")
            .filter(|stated| stated.is_object())
            .map(Value::to_string);
        sqlx::query!(
            "INSERT INTO attention_rules (id, user_id, effect, rule_text, topic_key, cel_filter, origin, match_json)
             VALUES (?, ?, ?, ?, ?, ?, 'stated', ?)",
            id,
            user_id,
            effect,
            rule_text,
            topic_key,
            cel_filter,
            stated_match
        )
        .execute(db)
        .await?;
    }
    // What was told lately: cards of yesterday.
    for (index, told) in user
        .get("told")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .enumerate()
    {
        let id = Uuid::new_v4().to_string();
        let title = told
            .rsplit_once(" (")
            .map(|(title, _)| title)
            .unwrap_or(told);
        let created_at =
            to_rfc3339_utc(now - Duration::hours(20) - Duration::minutes(index as i64));
        sqlx::query!(
            "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                                decision, status, created_at)
             VALUES (?, ?, 'heads_up', ?, '', '', ?, 70, 'today', 'notify', 'seen', ?)",
            id,
            user_id,
            title,
            id,
            created_at
        )
        .execute(db)
        .await?;
    }
    // How this user has treated each kind so far ("shown 41 / opened 17 / dismissed 12").
    for (kind, info) in fixture
        .get("kinds")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let numbers: Vec<i64> = text(info, "prior")
            .split('/')
            .filter_map(|part| part.split_whitespace().last()?.parse().ok())
            .collect();
        if let [delivered, opened, dismissed] = numbers[..] {
            sqlx::query!(
                "INSERT INTO attention_stats (user_id, topic_key, delivered, opened, dismissed) VALUES (?, ?, ?, ?, ?)",
                user_id,
                kind,
                delivered,
                opened,
                dismissed
            )
            .execute(db)
            .await?;
        }
    }
    Ok(LoadedUser {
        key: key.to_string(),
        user_id,
        name,
        now,
        loops,
        people,
    })
}

/// A recall line of the fixture ("open loop · Title · since 6 Dec (text)") as
/// core stores what recall found.
fn recall_entry(line: &str, user: &LoadedUser, fixture_user: &Value) -> Value {
    let (body, strength) = line
        .rsplit_once(" (")
        .map(|(body, strength)| (body, strength.trim_end_matches(')')))
        .unwrap_or((line, "text"));
    if body.starts_with("open loop") {
        let found = user
            .loops
            .iter()
            .find(|(_, _, title)| body.contains(title.as_str()));
        let kind = found.and_then(|(fixture_id, _, _)| {
            fixture_user["open_loops"]
                .as_array()?
                .iter()
                .find(|open_loop| text(open_loop, "id") == fixture_id)
                .map(|open_loop| text(open_loop, "kind").to_string())
        });
        return json!({
            "type": "open_loop", "id": found.map(|(_, id, _)| id.clone()).unwrap_or_default(),
            "line": body, "strength": strength, "loop_kind": kind,
        });
    }
    let item_type = match body.split(" · ").next().unwrap_or("") {
        "card" => "card",
        "event" | "task" | "person" | "thing" | "place" | "media" => "context_item",
        _ => "note",
    };
    json!({ "type": item_type, "id": "", "line": body, "strength": strength })
}

/// Put a user's signals in, as if they had just arrived and waited out the
/// debounce. Returns fixture id → row id, in order.
async fn load_signals(
    db: &SqlitePool,
    fixture: &Value,
    user: &LoadedUser,
    limit: Option<usize>,
) -> Result<Vec<(String, String)>> {
    let fixture_user = &fixture["users"][&user.key];
    let mut loaded = Vec::new();
    let signals = fixture["signals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|signal| text(signal, "user") == user.key)
        .take(limit.unwrap_or(usize::MAX));
    for (index, signal) in signals.enumerate() {
        let fixture_id = text(signal, "id").to_string();
        let id = format!("{}:{fixture_id}", user.user_id);
        let kind = text(signal, "kind");
        let provider = kind_owner(kind)
            .map(|(provider, _)| provider)
            .unwrap_or("device:replay");
        let people: Vec<Value> = signal
            .get("people")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|person| {
                let name = text(person, "name");
                json!({ "name": name, "person_id": user.people.get(name),
                        "match": person.get("match").and_then(Value::as_str).unwrap_or("name") })
            })
            .collect();
        let people_json = Value::Array(people).to_string();
        let recall: Vec<Value> = signal
            .get("recall")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|line| recall_entry(line, user, fixture_user))
            .collect();
        // A recording says what recall found then — also when that was
        // nothing: a replay never looks things up afresh.
        let recall_json = Some(Value::Array(recall).to_string());
        let refs_json = signal
            .get("refs")
            .filter(|refs| refs.is_array())
            .map(Value::to_string)
            .unwrap_or_else(|| "[]".to_string());
        let payload_json = signal
            .get("payload")
            .filter(|payload| payload.is_object())
            .map(Value::to_string)
            .unwrap_or_else(|| "{}".to_string());
        let hint_importance = signal["hints"].get("importance").and_then(Value::as_str);
        let hint_urgency = signal["hints"].get("urgency").and_then(Value::as_str);
        let title = text(signal, "title");
        // Ten minutes old, in the fixture's order.
        let at =
            to_rfc3339_utc(user.now - Duration::minutes(10) + Duration::milliseconds(index as i64));
        sqlx::query!(
            "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, people_json, refs_json,
                                  hint_importance, hint_urgency, recall_json, payload_json,
                                  occurred_at, received_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            id,
            user.user_id,
            provider,
            kind,
            id,
            title,
            people_json,
            refs_json,
            hint_importance,
            hint_urgency,
            recall_json,
            payload_json,
            at,
            at
        )
        .execute(db)
        .await?;
        loaded.push((fixture_id, id));
    }
    Ok(loaded)
}

fn recordings(fixture: &Value) -> HashMap<String, Recording> {
    let mut by_title = HashMap::new();
    for signal in fixture["signals"].as_array().into_iter().flatten() {
        let user = &fixture["users"][text(signal, "user")];
        let triage = signal
            .get("recorded")
            .filter(|recorded| recorded.is_object())
            .cloned();
        let loop_title = triage
            .as_ref()
            .and_then(|recorded| recorded.get("loop"))
            .and_then(Value::as_str)
            .and_then(|loop_id| {
                user["open_loops"]
                    .as_array()?
                    .iter()
                    .find(|open_loop| text(open_loop, "id") == loop_id)
                    .map(|open_loop| squeeze(text(open_loop, "title")))
            });
        by_title.insert(
            squeeze(text(signal, "title")),
            Recording {
                triage,
                loop_title,
                closer_look: signal
                    .get("closer_look")
                    .filter(|recorded| recorded.is_object())
                    .cloned(),
            },
        );
    }
    by_title
}

// ── Running ──────────────────────────────────────────────────────────────────

/// What triage made of a user's signals, read before any closer look changes
/// the rows.
async fn triage_outcomes(
    db: &SqlitePool,
    fixture: &Value,
    user: &LoadedUser,
    loaded: &[(String, String)],
) -> Result<Vec<SignalOutcome>> {
    let labels: HashMap<&str, &Value> = fixture["signals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|signal| text(signal, "user") == user.key)
        .map(|signal| (text(signal, "id"), signal))
        .collect();
    let mut outcomes = Vec::new();
    for (fixture_id, id) in loaded {
        let row = sqlx::query!(
            "SELECT title, status, tier, reason, recall_json FROM signals WHERE id = ?",
            id
        )
        .fetch_one(db)
        .await?;
        let decision = match (row.status.as_str(), row.tier) {
            ("dropped", _) => "drop",
            ("held", _) => "hold",
            ("escalated", _) => "escalate",
            _ => "waiting",
        };
        // The loop the cheap model named is the first thing recall lists,
        // marked as found by meaning.
        let open_loop = row
            .recall_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|recall| {
                let first = recall.get(0)?;
                // The cheap model's own link — or, when the rules passed it
                // on, the loop recall had already found.
                let linked = text(first, "strength") == "meaning"
                    || (row.tier == Some(0)
                        && decision == "escalate"
                        && text(first, "type") == "open_loop");
                linked.then(|| text(first, "id").to_string())
            })
            .and_then(|loop_id| {
                user.loops
                    .iter()
                    .find(|(_, id, _)| *id == loop_id)
                    .map(|(fixture_id, _, _)| fixture_id.clone())
            });
        let expected = labels
            .get(fixture_id.as_str())
            .and_then(|signal| signal.get("expected"))
            .filter(|expected| expected.is_object())
            .map(|expected| {
                let mut decisions = vec![text(expected, "decision").to_string()];
                decisions.extend(
                    expected
                        .get("also_ok")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string),
                );
                Expected {
                    decisions,
                    open_loop: expected
                        .get("loop")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }
            });
        outcomes.push(SignalOutcome {
            fixture_id: fixture_id.clone(),
            user: user.key.clone(),
            title: row.title,
            tier: row.tier.unwrap_or(0),
            decision: decision.to_string(),
            reason: row.reason.unwrap_or_default(),
            open_loop,
            expected,
        });
    }
    Ok(outcomes)
}

async fn closer_looks(state: &AppState, user: &LoadedUser) -> Result<Vec<LookOutcome>> {
    let db = &state.db;
    let mut looks = Vec::new();
    for _ in 0..MAX_RUNS_PER_USER {
        let Some(run_id) = deliberate::run_for_user(state, &user.user_id).await? else {
            break;
        };
        let signals = sqlx::query!(
            "SELECT title, reason FROM signals WHERE run_id = ? ORDER BY received_at",
            run_id
        )
        .fetch_all(db)
        .await?;
        let cards = sqlx::query!(
            "SELECT title, decision, decision_note FROM cards WHERE run_id = ? ORDER BY created_at, rowid",
            run_id
        )
        .fetch_all(db)
        .await?;
        looks.push(LookOutcome {
            user: user.key.clone(),
            ended: signals
                .first()
                .and_then(|signal| signal.reason.clone())
                .unwrap_or_default(),
            about: signals.into_iter().map(|signal| signal.title).collect(),
            cards: cards
                .into_iter()
                .map(|card| (card.title, card.decision, card.decision_note))
                .collect(),
        });
    }
    Ok(looks)
}

/// Play a fixture. `config` is the instance's configuration; its database is
/// only read (and only with `--live`).
pub async fn run(config: &AppConfig, options: &Options) -> Result<Report> {
    let raw = tokio::fs::read_to_string(&options.fixture)
        .await
        .with_context(|| format!("read {}", options.fixture.display()))?;
    let fixture: Value = serde_json::from_str(&raw).context("the fixture is not valid JSON")?;
    if fixture.get("version").and_then(Value::as_i64) != Some(1) {
        bail!("This fixture has a version this build cannot read (expected `\"version\": 1`).");
    }
    let Some(users) = fixture.get("users").and_then(Value::as_object) else {
        bail!("The fixture has no `users`.");
    };
    if let Some(wanted) = &options.user {
        if !users.contains_key(wanted) {
            bail!("The fixture has no user `{wanted}`.");
        }
    }

    let run = Uuid::new_v4().simple().to_string()[..8].to_string();
    let root = std::env::temp_dir().join(format!("selu-replay-{run}"));
    tokio::fs::create_dir_all(&root).await?;
    let scratch = root.join("replay.db");
    let result = run_in_scratch(config, options, &fixture, &run, &root, &scratch).await;
    let report = match result {
        Ok(mut report) => {
            if options.keep {
                report.kept_at = Some(scratch.clone());
            }
            Ok(report)
        }
        Err(error) => Err(error),
    };
    // With `--live` the scratch database is a copy of real data: it goes
    // unless somebody asked to keep it.
    if !options.keep {
        let _ = tokio::fs::remove_dir_all(&root).await;
    }
    report
}

async fn run_in_scratch(
    config: &AppConfig,
    options: &Options,
    fixture: &Value,
    run: &str,
    root: &Path,
    scratch: &Path,
) -> Result<Report> {
    if options.live {
        copy_database(&config.database.url, scratch).await?;
    }
    let db = crate::persistence::db::connect(&format!("sqlite://{}?mode=rwc", scratch.display()))
        .await?;
    crate::agents::bundled::ensure_db_row(&db).await?;
    crate::agents::bundled::ensure_global_policies(&db).await?;
    let state = scratch_state(config, db.clone(), root, options.live)?;

    let recorded = recordings(fixture);
    let has_closer_looks = recorded
        .values()
        .any(|recording| recording.closer_look.is_some());
    if !options.live {
        sqlx::query!(
            "INSERT INTO default_model_config (id, provider_id, model_id) VALUES ('global', ?, ?)
             ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id, model_id = excluded.model_id",
            RECORDED,
            RECORDED
        )
        .execute(&db)
        .await?;
        state
            .provider_cache
            .put(
                RECORDED,
                RECORDED,
                Arc::new(RecordedModel { by_title: recorded }),
            )
            .await;
    }
    let started = to_rfc3339_utc(Utc::now() - Duration::seconds(2));

    load_kinds(&db, fixture).await?;
    let mut report = Report {
        live: options.live,
        ..Report::default()
    };
    report.looks_skipped = if options.no_closer_look {
        Some("closer looks were switched off")
    } else if !options.live && !has_closer_looks {
        Some("the fixture records no closer looks; use --live to ask the model")
    } else {
        None
    };

    let mut user_ids = Vec::new();
    for (key, fixture_user) in fixture["users"].as_object().into_iter().flatten() {
        if options.user.as_ref().is_some_and(|wanted| wanted != key) {
            continue;
        }
        let user = load_user(&db, fixture, run, key, fixture_user).await?;
        // Everything is decided at the moment the fixture gives this user.
        state.proactive.fix_now(user.now);
        let loaded = load_signals(&db, fixture, &user, options.limit).await?;
        triage::run_tier0(&db, user.now).await?;
        triage::run_tier1_for_user(&state, &user.user_id, user.now)
            .await
            .context("the cheap model could not be asked")?;
        report
            .signals
            .extend(triage_outcomes(&db, fixture, &user, &loaded).await?);
        if report.looks_skipped.is_none() {
            report.looks.extend(closer_looks(&state, &user).await?);
        }
        let zone = text(fixture_user, "timezone").to_string();
        report.users.push((
            key.clone(),
            user.name.clone(),
            format!("{} {zone}", text(fixture_user, "now")),
        ));
        user_ids.push(user.user_id);
    }

    let ids = serde_json::to_string(&user_ids)?;
    report.notifications_queued = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "n!: i64" FROM notification_outbox
           WHERE user_id IN (SELECT value FROM json_each(?))"#,
        ids
    )
    .fetch_one(&db)
    .await?;
    report.model_use = sqlx::query!(
        r#"SELECT purpose, model_id, COUNT(*) as "calls!: i64",
                  COALESCE(SUM(input_tokens), 0) as "input!: i64",
                  COALESCE(SUM(output_tokens), 0) as "output!: i64"
           FROM llm_usage
           WHERE user_id IN (SELECT value FROM json_each(?)) AND created_at >= datetime(?)
           GROUP BY purpose, model_id ORDER BY purpose"#,
        ids,
        started
    )
    .fetch_all(&db)
    .await?
    .into_iter()
    .map(|row| ModelUse {
        purpose: row.purpose,
        model: row.model_id,
        calls: row.calls,
        input_tokens: row.input,
        output_tokens: row.output,
    })
    .collect();
    db.close().await;
    Ok(report)
}

// ── The printed report ───────────────────────────────────────────────────────

impl Report {
    pub fn render(&self, all: bool) -> String {
        let mut out = Vec::new();
        out.push(format!(
            "Replay — {}",
            if self.live {
                "asking this instance's models"
            } else {
                "recorded answers, no model was asked"
            }
        ));
        for (key, name, at) in &self.users {
            let signals: Vec<&SignalOutcome> = self
                .signals
                .iter()
                .filter(|signal| signal.user == *key)
                .collect();
            out.push(String::new());
            out.push(format!(
                "{name} ({key}) at {at} — {} signals",
                signals.len()
            ));
            let count = |tier: i64, decision: &str| {
                signals
                    .iter()
                    .filter(|signal| signal.tier == tier && signal.decision == decision)
                    .count()
            };
            out.push(format!(
                "  rules:        {} dropped, {} held, {} passed on for a closer look",
                count(0, "drop"),
                count(0, "hold"),
                count(0, "escalate")
            ));
            out.push(format!(
                "  cheap model:  {} dropped, {} held, {} passed on for a closer look",
                count(1, "drop"),
                count(1, "hold"),
                count(1, "escalate")
            ));
            let waiting = signals
                .iter()
                .filter(|signal| signal.decision == "waiting")
                .count();
            if waiting > 0 {
                out.push(format!("  not judged:   {waiting}"));
            }
            for signal in &signals {
                let mark = match signal.acceptable() {
                    Some(true) => "ok ",
                    Some(false) if signal.wrong_drop() => "!! ",
                    Some(false) => "?? ",
                    None => "   ",
                };
                let worth_reading = all || signal.acceptable() == Some(false);
                if !worth_reading {
                    continue;
                }
                let mut line = format!(
                    "  {mark}{:<8} t{} {} · {} — {}",
                    signal.decision, signal.tier, signal.fixture_id, signal.title, signal.reason
                );
                if let Some(open_loop) = &signal.open_loop {
                    line.push_str(&format!(" [{open_loop}]"));
                }
                if let (Some(false), Some(expected)) = (signal.acceptable(), &signal.expected) {
                    line.push_str(&format!(" (labelled: {})", expected.decisions.join(" or ")));
                }
                out.push(line);
            }
            for look in self.looks.iter().filter(|look| look.user == *key) {
                out.push(format!("  closer look at: {}", look.about.join(" | ")));
                for (title, decision, note) in &look.cards {
                    let what = match decision.as_str() {
                        "notify" => "would notify",
                        "ask" => "would ask",
                        "digest" => "held for the briefing",
                        _ => "shown without a notification",
                    };
                    out.push(format!(
                        "    card: {title} → {what}{}",
                        note.as_deref()
                            .map(|note| format!(" ({note})"))
                            .unwrap_or_default()
                    ));
                }
                if look.cards.is_empty() {
                    out.push(format!("    {}", look.ended));
                }
            }
        }

        out.push(String::new());
        let labelled: Vec<&SignalOutcome> = self
            .signals
            .iter()
            .filter(|signal| signal.expected.is_some())
            .collect();
        if !labelled.is_empty() {
            let acceptable = labelled
                .iter()
                .filter(|s| s.acceptable() == Some(true))
                .count();
            let wrong_drops = labelled.iter().filter(|s| s.wrong_drop()).count();
            out.push(format!(
                "Against the labels: {acceptable} of {} acceptable, {wrong_drops} wrong drop(s).",
                labelled.len()
            ));
            let with_loop: Vec<&&SignalOutcome> = labelled
                .iter()
                .filter(|s| s.expected.as_ref().is_some_and(|e| e.open_loop.is_some()))
                .collect();
            if !with_loop.is_empty() {
                let found = with_loop
                    .iter()
                    .filter(|s| {
                        s.expected.as_ref().and_then(|e| e.open_loop.clone()) == s.open_loop
                    })
                    .count();
                out.push(format!(
                    "Open loops recognised: {found} of {}.",
                    with_loop.len()
                ));
            }
        }
        match self.looks_skipped {
            Some(why) => out.push(format!("Closer looks: not played — {why}.")),
            None => {
                let cards: Vec<&(String, String, Option<String>)> =
                    self.looks.iter().flat_map(|look| &look.cards).collect();
                let would = |decision: &str| cards.iter().filter(|card| card.1 == decision).count();
                out.push(format!(
                    "Closer looks: {} — {} card(s): {} would notify, {} held for the briefing, {} other; {} look(s) ended without a card.",
                    self.looks.len(),
                    cards.len(),
                    would("notify") + would("ask"),
                    would("digest"),
                    cards.len() - would("notify") - would("ask") - would("digest"),
                    self.looks.iter().filter(|look| look.cards.is_empty()).count()
                ));
            }
        }
        if self.model_use.is_empty() {
            out.push("Model use: none.".to_string());
        }
        for line in &self.model_use {
            out.push(format!(
                "Model use: {} — {} call(s) to {}, {} tokens in, {} tokens out.",
                line.purpose, line.calls, line.model, line.input_tokens, line.output_tokens
            ));
        }
        out.push(format!(
            "Delivery was a dry run: {} notification(s) queued, nothing was sent.",
            self.notifications_queued
        ));
        if let Some(path) = &self.kept_at {
            out.push(format!(
                "The scratch database was kept at {}.",
                path.display()
            ));
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests;
