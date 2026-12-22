//! The connect step a skill drives itself.
//!
//! A capability that declares `connect.tool` is not set up by filling in
//! fields: the person goes through steps the skill decides on — it asks for
//! something, shows a code, a picture or a link, waits for the other side,
//! shows a fresh one when the old one ran out — until it ends well or says
//! plainly that it did not. Core knows nothing about what is being linked;
//! it carries steps from the skill to whatever client the person uses and
//! answers back.
//!
//! One round trip with the skill is one call of its connect tool, in the
//! person's own container, with `{ action, session, language, values }`:
//!
//! - `start` — begin; the answer is the first step
//! - `submit` — what the person typed into the step's fields
//! - `poll` — "anything new?", asked by core while a step is being shown
//! - `refresh` — the person asked for a fresh code
//! - `cancel` — the person gave up, or core did
//! - `disconnect` — the person disconnects: undo the link on the other side
//!
//! and every answer is a step: `input`, `show`, `done` or `failed`.
//!
//! A session lives in memory only, for at most [`SESSION_MAX`]. A restart
//! of the server ends it; the person starts again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::agents::loader::SkillDefinition;
use crate::capabilities::manifest::CapabilityManifest;
use crate::permissions::{connection, declared_credentials};
use crate::providers::connection::words;
use crate::services::skills::{self, SkillError, SkillView, Viewer};
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// How long one call of the connect tool may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the skill gets to undo the link on its side when the person
/// disconnects. After that the store is wiped whatever it did.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(20);
/// The longest a session lasts from start to end.
pub const SESSION_MAX: Duration = Duration::from_secs(20 * 60);
/// How long a finished session can still be read.
const KEPT_AFTER_END: Duration = Duration::from_secs(120);
/// Polls in a row that may fail before the session is given up.
const POLL_STRIKES: u32 = 3;
/// The longest a client's request waits for something new.
pub const MAX_WAIT: Duration = Duration::from_secs(25);

const MAX_TITLE_CHARS: usize = 120;
const MAX_TEXT_CHARS: usize = 2000;
const MAX_CODE_CHARS: usize = 64;
const MAX_LABEL_CHARS: usize = 80;
const MAX_HINT_CHARS: usize = 300;
const MAX_ACCOUNT_CHARS: usize = 120;
const MAX_URL_CHARS: usize = 2000;
const MAX_FIELDS: usize = 8;
/// The largest picture a step may show, decoded.
pub const MAX_IMAGE_BYTES: usize = 256 * 1024;
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
const FIELD_TYPES: &[&str] = &["text", "secret", "phone", "email", "number", "code"];

// ── What a step is ───────────────────────────────────────────────────────────

/// One thing the person types in a step.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StepField {
    pub name: String,
    pub label: String,
    /// `text`, `secret`, `phone`, `email`, `number` or `code`.
    #[serde(rename = "type")]
    pub kind: String,
    pub hint: Option<String>,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StepImage {
    pub media_type: String,
    /// Base64, standard alphabet.
    pub data: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StepLink {
    pub url: String,
    pub label: Option<String>,
}

/// One step, as the skill gave it and after core checked it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Step {
    /// `input`: the person fills in `fields`. `show`: something is shown
    /// and core waits for the other side. `done`: connected. `failed`: it
    /// did not work; `text` says why in plain words.
    pub state: &'static str,
    pub title: Option<String>,
    pub text: Option<String>,
    /// Something to type or compare somewhere else, shown large.
    pub code: Option<String>,
    pub image: Option<StepImage>,
    pub link: Option<StepLink>,
    pub fields: Vec<StepField>,
    /// When what is shown stops being of use.
    pub expires_at: Option<String>,
    /// Whether the person can ask for a fresh one.
    pub can_refresh: bool,
    /// `done`: what the skill calls the account that is now connected.
    pub account: Option<String>,
    /// `failed`: whether starting again can help.
    pub can_retry: bool,
    /// `failed`: the skill's own stable word for why, for the log only. It
    /// is passed through as the skill gave it and never shown.
    #[serde(skip)]
    failure_code: Option<String>,
    #[serde(skip)]
    poll_after: Duration,
}

impl Step {
    fn is_over(&self) -> bool {
        matches!(self.state, "done" | "failed")
    }

    fn failed(text: String, can_retry: bool) -> Self {
        Step {
            state: "failed",
            title: None,
            text: Some(text),
            code: None,
            image: None,
            link: None,
            fields: Vec::new(),
            expires_at: None,
            can_refresh: false,
            account: None,
            can_retry,
            failure_code: None,
            poll_after: Duration::from_secs(2),
        }
    }
}

/// The skill's stable word for why a step failed: `reason_code`, or `code`
/// (which a failed step has no other use for). Only a word that can be
/// nothing a person typed is kept — it starts with a lowercase letter and
/// holds lowercase letters, digits and `_`, 64 at most — so a number, a
/// pairing code or a sentence never reaches the log. Which words there are
/// is the skill's business: none is known here.
fn failure_code(answer: &Value) -> Option<String> {
    ["reason_code", "code"]
        .into_iter()
        .filter_map(|key| answer.get(key).and_then(Value::as_str))
        .find(|code| {
            code.len() <= 64
                && code.starts_with(|c: char| c.is_ascii_lowercase())
                && code
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .map(str::to_string)
}

/// A step as a client reads it: which session it belongs to and a number
/// that goes up whenever the step changed.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StepView {
    pub session: String,
    pub capability_id: String,
    pub rev: u64,
    #[serde(flatten)]
    pub step: Step,
}

/// Read a step from what the connect tool answered. `Err` names what is
/// wrong with it, for the log — never anything the skill wrote.
pub fn read_step(answer: &Value, language: &str) -> Result<Step, &'static str> {
    let state = match answer.get("state").and_then(Value::as_str) {
        Some("input") => "input",
        Some("show") => "show",
        Some("done") => "done",
        Some("failed") => "failed",
        _ => return Err("unknown_state"),
    };
    let say = |key: &str, max: usize| {
        answer
            .get(key)
            .and_then(|value| words(value, language, max))
    };
    let mut fields = Vec::new();
    if state == "input" {
        let declared = answer
            .get("fields")
            .and_then(Value::as_array)
            .ok_or("fields_missing")?;
        if declared.is_empty() || declared.len() > MAX_FIELDS {
            return Err("fields_count");
        }
        for field in declared {
            let name = field
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 40
                        && name
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                })
                .ok_or("field_name")?;
            if fields.iter().any(|known: &StepField| known.name == name) {
                return Err("field_twice");
            }
            let kind = field.get("type").and_then(Value::as_str).unwrap_or("text");
            if !FIELD_TYPES.contains(&kind) {
                return Err("field_type");
            }
            let label = field
                .get("label")
                .and_then(|label| words(label, language, MAX_LABEL_CHARS))
                .ok_or("field_label")?;
            fields.push(StepField {
                name: name.to_string(),
                label,
                kind: kind.to_string(),
                hint: field
                    .get("hint")
                    .and_then(|hint| words(hint, language, MAX_HINT_CHARS)),
                required: field
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            });
        }
    }
    let image = match answer.get("image").filter(|image| !image.is_null()) {
        None => None,
        Some(image) => {
            let media_type = image
                .get("media_type")
                .and_then(Value::as_str)
                .filter(|media_type| IMAGE_TYPES.contains(media_type))
                .ok_or("image_type")?;
            let data = image
                .get("data")
                .and_then(Value::as_str)
                .ok_or("image_data")?;
            // Longer than the largest picture could be in base64: not decoded.
            if data.len() > MAX_IMAGE_BYTES / 3 * 4 + 4 {
                return Err("image_too_large");
            }
            let decoded = B64.decode(data).map_err(|_| "image_data")?;
            if decoded.is_empty() || decoded.len() > MAX_IMAGE_BYTES {
                return Err("image_too_large");
            }
            Some(StepImage {
                media_type: media_type.to_string(),
                data: data.to_string(),
            })
        }
    };
    let link = match answer.get("link").filter(|link| !link.is_null()) {
        None => None,
        Some(link) => {
            let url = link
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| {
                    url.starts_with("https://")
                        && url.len() <= MAX_URL_CHARS
                        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
                })
                .ok_or("link_url")?;
            Some(StepLink {
                url: url.to_string(),
                label: link
                    .get("label")
                    .and_then(|label| words(label, language, MAX_LABEL_CHARS)),
            })
        }
    };
    let expires_at = match answer.get("expires_at").filter(|at| !at.is_null()) {
        None => None,
        Some(at) => Some(
            at.as_str()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|at| to_rfc3339_utc(at.with_timezone(&Utc)))
                .ok_or("expires_at")?,
        ),
    };
    let text = match state {
        // Why it did not work, in the skill's words — `reason` or `text`.
        "failed" => say("reason", MAX_TEXT_CHARS).or_else(|| say("text", MAX_TEXT_CHARS)),
        _ => say("text", MAX_TEXT_CHARS),
    };
    Ok(Step {
        state,
        title: say("title", MAX_TITLE_CHARS),
        text,
        code: say("code", MAX_CODE_CHARS).filter(|_| state == "show"),
        image: image.filter(|_| state == "show"),
        link: link.filter(|_| state != "done"),
        fields,
        expires_at: expires_at.filter(|_| state == "show"),
        can_refresh: state == "show"
            && answer
                .get("can_refresh")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        account: say("account", MAX_ACCOUNT_CHARS).filter(|_| state == "done"),
        can_retry: state == "failed"
            && answer.get("retry").and_then(Value::as_bool).unwrap_or(true),
        failure_code: failure_code(answer).filter(|_| state == "failed"),
        poll_after: Duration::from_secs(
            answer
                .get("poll_after_s")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 30),
        ),
    })
}

// ── Sessions ─────────────────────────────────────────────────────────────────

enum Command {
    Submit(Map<String, Value>),
    Refresh,
    /// Give the attempt up; the word says why, for the log.
    Cancel(&'static str),
}

/// Why a session is given up without the skill having said so.
const BY_PERSON: &str = "cancelled_by_person";
const BY_NEW_ATTEMPT: &str = "replaced_by_new_attempt";
const BY_DISCONNECT: &str = "link_ended";

struct Session {
    id: String,
    user_id: String,
    skill_id: String,
    capability_id: String,
    view: watch::Sender<StepView>,
    commands: mpsc::Sender<Command>,
}

/// The connect steps that are under way. In memory only.
#[derive(Clone, Default)]
pub struct Sessions {
    open: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// What was written down, for the tests to read.
    #[cfg(test)]
    noted: Arc<Mutex<Vec<Noted>>>,
}

impl Sessions {
    fn add(&self, session: Arc<Session>) {
        self.open
            .lock()
            .expect("connect sessions")
            .insert(session.id.clone(), session);
    }

    fn remove(&self, id: &str) {
        self.open.lock().expect("connect sessions").remove(id);
    }

    /// A session, for the person and the skill it belongs to and nobody
    /// else.
    fn find(&self, user_id: &str, skill_id: &str, id: &str) -> Option<Arc<Session>> {
        self.open
            .lock()
            .expect("connect sessions")
            .get(id)
            .filter(|session| session.user_id == user_id && session.skill_id == skill_id)
            .cloned()
    }

    fn of(&self, user_id: &str, capability_id: &str) -> Vec<Arc<Session>> {
        self.open
            .lock()
            .expect("connect sessions")
            .values()
            .filter(|session| session.user_id == user_id && session.capability_id == capability_id)
            .cloned()
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn noted(&self) -> Vec<Noted> {
        self.noted.lock().expect("connect notes").clone()
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.open.lock().expect("connect sessions").len()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// Not one of this person's skills, or no such session of theirs.
    #[error("not found")]
    NotFound,
    /// The skill has no connect step (for that capability).
    #[error("nothing to connect")]
    NoConnectStep,
    /// A field the skill needs first is still empty.
    #[error("fields first")]
    FieldsFirst,
    /// Paused until a moment the skill named: connecting cannot help.
    #[error("resting")]
    Resting,
    /// The step does not take that right now.
    #[error("not expected")]
    NotExpected,
    /// What was typed does not fit the step's fields.
    #[error("bad values")]
    BadValues,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<SkillError> for ConnectError {
    fn from(error: SkillError) -> Self {
        match error {
            SkillError::Other(error) => Self::Other(error),
            _ => Self::NotFound,
        }
    }
}

/// What a session needs to call the skill.
#[derive(Clone)]
struct Target {
    session: String,
    user_id: String,
    language: String,
    skill_id: String,
    manifest: CapabilityManifest,
    tool: String,
}

fn say(language: &str, english: &str, german: &str) -> String {
    if language.starts_with("de") {
        german
    } else {
        english
    }
    .to_string()
}

fn did_not_work(language: &str) -> Step {
    Step::failed(
        say(
            language,
            "That didn't work just now. Please try again.",
            "Das hat gerade nicht geklappt. Bitte versuche es noch einmal.",
        ),
        true,
    )
}

/// One thing written down about a connect session: that it ended without
/// connecting, or that the skill answered a step with a failure of its own.
/// It holds what the log line holds and nothing else — never anything the
/// person typed or was shown: no number, no code, no sentence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Noted {
    /// The log line's sentence.
    pub what: &'static str,
    pub capability: String,
    pub user_id: String,
    pub session: String,
    /// `ENDED`: the state the session was in (`start` before the first
    /// step). `SKILL_FAILED`: the action the skill answered.
    pub at: &'static str,
    /// `ENDED`: a stable word for why.
    pub reason: &'static str,
    /// The skill's own code, or the word for a call that failed; `none`
    /// where there is neither.
    pub code: String,
    /// `SKILL_FAILED`: whether the skill said that trying again can help.
    pub retry: bool,
}

pub(crate) const ENDED: &str = "A connect session ended without connecting";
pub(crate) const SKILL_FAILED: &str = "A skill answered a connect step with a failure";

impl Noted {
    /// A session ended without connecting.
    fn ended(target: &Target, was: &'static str, reason: &'static str, code: Option<&str>) -> Self {
        Noted {
            what: ENDED,
            capability: target.manifest.id.clone(),
            user_id: target.user_id.clone(),
            session: target.session.clone(),
            at: was,
            reason,
            code: code.unwrap_or("none").to_string(),
            retry: false,
        }
    }

    /// The skill answered a step with a failure of its own. Its code is
    /// what tells which of its sentences the person saw.
    fn skill_failed(target: &Target, action: &'static str, step: &Step) -> Self {
        Noted {
            what: SKILL_FAILED,
            capability: target.manifest.id.clone(),
            user_id: target.user_id.clone(),
            session: target.session.clone(),
            at: action,
            reason: "skill_failed",
            code: step.failure_code.as_deref().unwrap_or("none").to_string(),
            retry: step.can_retry,
        }
    }

    fn write(&self) {
        if self.what == ENDED {
            tracing::info!(
                capability = %self.capability,
                user_id = %self.user_id,
                session = %self.session,
                state = self.at,
                reason = self.reason,
                code = %self.code,
                "A connect session ended without connecting"
            );
        } else {
            tracing::info!(
                capability = %self.capability,
                user_id = %self.user_id,
                session = %self.session,
                action = self.at,
                code = %self.code,
                retry = self.retry,
                "A skill answered a connect step with a failure"
            );
        }
    }
}

/// Write one thing down about a connect session.
fn note(state: &AppState, noted: Noted) {
    noted.write();
    #[cfg(test)]
    state
        .connects
        .noted
        .lock()
        .expect("connect notes")
        .push(noted);
    #[cfg(not(test))]
    let _ = state;
}

/// A step the skill answered with a failure of its own ends the session:
/// both are written down.
fn note_skill_failure(
    state: &AppState,
    target: &Target,
    was: &'static str,
    action: &'static str,
    step: &Step,
) {
    note(state, Noted::skill_failed(target, action, step));
    note(
        state,
        Noted::ended(target, was, "skill_failed", step.failure_code.as_deref()),
    );
}

/// Call the connect tool once. `Err` is a stable word for the log.
async fn ask(
    state: &AppState,
    target: &Target,
    action: &str,
    values: Option<Map<String, Value>>,
    timeout: Duration,
) -> Result<Value, &'static str> {
    let credentials = declared_credentials(&state.credentials, &target.manifest, &target.user_id)
        .await
        .map_err(|_| "fields_missing")?;
    let mut args = json!({
        "action": action,
        "session": target.session,
        "language": target.language,
    });
    if let Some(values) = values {
        args["values"] = Value::Object(values);
    }
    let manifests = HashMap::from([(target.manifest.id.clone(), target.manifest.clone())]);
    let call = state.capabilities.invoke_for_connect(
        &manifests,
        &target.manifest.id,
        &target.tool,
        args,
        credentials,
        &target.user_id,
        &target.skill_id,
        &state.credentials,
        &state.db,
    );
    match tokio::time::timeout(timeout, call).await {
        // The error may quote the skill, and what was typed: not kept.
        Ok(Ok(text)) => serde_json::from_str(&text).map_err(|_| "not_json"),
        Ok(Err(_)) => Err("call_failed"),
        Err(_) => Err("timed_out"),
    }
}

/// Ask the skill for the next step. A step that cannot be read is a failed
/// call.
async fn next_step(
    state: &AppState,
    target: &Target,
    action: &str,
    values: Option<Map<String, Value>>,
) -> Result<Step, &'static str> {
    // Never for someone who does not have the skill (any more).
    if !crate::agents::access::allows(&state.db, &target.skill_id, &target.user_id)
        .await
        .unwrap_or(false)
    {
        return Err("no_access");
    }
    let answer = ask(state, target, action, values, CALL_TIMEOUT).await?;
    read_step(&answer, &target.language)
}

/// The capability of a skill that is connected by a step: the one asked
/// for, or the only one there is.
fn connecting<'a>(
    skill: &'a SkillDefinition,
    capability_id: Option<&str>,
) -> Result<(&'a CapabilityManifest, &'a str), ConnectError> {
    let mut with_step: Vec<&CapabilityManifest> = skill
        .capability_manifests
        .values()
        .filter(|manifest| manifest.connect.is_some())
        .collect();
    with_step.sort_by(|a, b| a.id.cmp(&b.id));
    let manifest = match capability_id {
        Some(id) => with_step.into_iter().find(|manifest| manifest.id == id),
        None => with_step.into_iter().next(),
    }
    .ok_or(ConnectError::NoConnectStep)?;
    let tool = manifest
        .connect
        .as_ref()
        .map(|connect| connect.tool.as_str())
        .ok_or(ConnectError::NoConnectStep)?;
    Ok((manifest, tool))
}

/// Begin connecting one of the person's skills. A step that was under way
/// for the same capability is given up first. The answer is the first
/// step.
pub async fn start(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    capability_id: Option<&str>,
) -> Result<StepView, ConnectError> {
    let skill = skills::find(state, viewer.user_id, skill_id).await?;
    let (manifest, tool) = connecting(&skill, capability_id)?;
    if declared_credentials(&state.credentials, manifest, viewer.user_id)
        .await
        .is_err()
    {
        return Err(ConnectError::FieldsFirst);
    }
    if connection::get(&state.db, viewer.user_id, &manifest.id)
        .await?
        .is_some_and(|connection| connection.is_resting(Utc::now()))
    {
        return Err(ConnectError::Resting);
    }
    let sessions = &state.connects;
    for old in sessions.of(viewer.user_id, &manifest.id) {
        // The skill hears that the old one is over before the new one
        // starts.
        let _ = old.commands.send(Command::Cancel(BY_NEW_ATTEMPT)).await;
        let mut view = old.view.subscribe();
        let _ = tokio::time::timeout(MAX_WAIT, view.wait_for(|view| view.step.is_over())).await;
        sessions.remove(&old.id);
    }

    let target = Target {
        session: Uuid::new_v4().to_string(),
        user_id: viewer.user_id.to_string(),
        language: viewer.language.to_string(),
        skill_id: skill.id.clone(),
        manifest: manifest.clone(),
        tool: tool.to_string(),
    };
    let step = match next_step(state, &target, "start", None).await {
        // A skill that finds the link still there says so at once.
        Ok(step) if step.state == "done" => {
            connected(state, &target, step.account.as_deref()).await?;
            step
        }
        Ok(step) => {
            if step.state == "failed" {
                note_skill_failure(state, &target, "start", "start", &step);
            }
            step
        }
        Err(code) => {
            tracing::warn!(capability = %target.manifest.id, code, "A connect step could not be started");
            note(
                state,
                Noted::ended(&target, "start", "call_failed", Some(code)),
            );
            // The skill may have begun something before its answer was
            // lost or turned out unusable: it is told to let go of it.
            let _ = ask(state, &target, "cancel", None, CLEANUP_TIMEOUT).await;
            did_not_work(&target.language)
        }
    };
    let first = StepView {
        session: target.session.clone(),
        capability_id: target.manifest.id.clone(),
        rev: 1,
        step,
    };
    let (view, _) = watch::channel(first.clone());
    let (commands, inbox) = mpsc::channel(4);
    let session = Arc::new(Session {
        id: target.session.clone(),
        user_id: target.user_id.clone(),
        skill_id: skill.id.clone(),
        capability_id: target.manifest.id.clone(),
        view,
        commands,
    });
    sessions.add(session.clone());
    tokio::spawn(drive(state.clone(), target, session, inbox));
    Ok(first)
}

/// Put a new step in front of whoever follows the session. The number only
/// goes up when something a person would see changed.
fn show(session: &Session, step: Step) {
    session.view.send_if_modified(|view| {
        if view.step == step {
            return false;
        }
        view.rev += 1;
        view.step = step;
        true
    });
}

/// Carry one session from its first step to its end.
async fn drive(
    state: AppState,
    target: Target,
    session: Arc<Session>,
    mut inbox: mpsc::Receiver<Command>,
) {
    let deadline = tokio::time::Instant::now() + SESSION_MAX;
    let mut strikes = 0;
    loop {
        let step = session.view.borrow().step.clone();
        if step.is_over() {
            break;
        }
        // While something is shown core asks by itself whether the other
        // side has done its part; while the person is asked it waits.
        let waits = step.state == "show";
        // The state the session is in, for what is written down if it ends.
        let was = step.state;
        let (action, asked) = tokio::select! {
            command = inbox.recv() => match command {
                Some(Command::Submit(values)) => ("submit", next_step(&state, &target, "submit", Some(values)).await),
                Some(Command::Refresh) => ("refresh", next_step(&state, &target, "refresh", None).await),
                cancelled @ (Some(Command::Cancel(_)) | None) => {
                    let why = match cancelled {
                        Some(Command::Cancel(why)) => why,
                        _ => "session_dropped",
                    };
                    note(&state, Noted::ended(&target, was, why, None));
                    let _ = ask(&state, &target, "cancel", None, CLEANUP_TIMEOUT).await;
                    show(&session, Step::failed(
                        say(&target.language, "Stopped. Nothing was connected.", "Abgebrochen. Es wurde nichts verbunden."),
                        true,
                    ));
                    break;
                }
            },
            _ = tokio::time::sleep(step.poll_after), if waits => {
                match next_step(&state, &target, "poll", None).await {
                    Ok(step) => ("poll", Ok(step)),
                    // One poll that did not get through is not the end.
                    Err(code) => {
                        strikes += 1;
                        if strikes < POLL_STRIKES {
                            continue;
                        }
                        ("poll", Err(code))
                    }
                }
            },
            _ = tokio::time::sleep_until(deadline) => {
                note(&state, Noted::ended(&target, was, "expired", None));
                let _ = ask(&state, &target, "cancel", None, CLEANUP_TIMEOUT).await;
                show(&session, Step::failed(
                    say(
                        &target.language,
                        "This took too long, so I stopped. You can start again any time.",
                        "Das hat zu lange gedauert, deshalb habe ich aufgehört. Du kannst jederzeit neu anfangen.",
                    ),
                    true,
                ));
                break;
            }
        };
        match asked {
            Ok(step) => {
                strikes = 0;
                if step.state == "done" {
                    if let Err(error) = connected(&state, &target, step.account.as_deref()).await {
                        tracing::error!(capability = %target.manifest.id, "A finished connect step could not be written down: {error:#}");
                        note(&state, Noted::ended(&target, was, "not_written_down", None));
                        show(&session, did_not_work(&target.language));
                        break;
                    }
                }
                if step.state == "failed" {
                    note_skill_failure(&state, &target, was, action, &step);
                }
                show(&session, step);
            }
            Err(code) => {
                tracing::warn!(capability = %target.manifest.id, code, "A connect step ended because the skill could not be asked");
                note(
                    &state,
                    Noted::ended(&target, was, "call_failed", Some(code)),
                );
                let _ = ask(&state, &target, "cancel", None, CLEANUP_TIMEOUT).await;
                show(&session, did_not_work(&target.language));
            }
        }
    }
    // The end can still be read for a while, then the session is gone.
    let sessions = state.connects.clone();
    let id = session.id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(KEPT_AFTER_END).await;
        sessions.remove(&id);
    });
}

/// The step ended well: the person is connected, and what the skill lets
/// the Selu watch for them starts from now.
async fn connected(state: &AppState, target: &Target, account: Option<&str>) -> Result<()> {
    let db = &state.db;
    let (user_id, capability_id) = (&target.user_id, &target.manifest.id);
    // Linked again, but to another account: whom "just do it" was given
    // for may be somebody else there.
    let before = connection::get(db, user_id, capability_id)
        .await?
        .and_then(|connection| connection.account);
    if let (Some(before), Some(now)) = (before.as_deref(), account)
        && before != now
    {
        crate::proactive::recipients::forget(state, user_id, capability_id).await?;
    }
    connection::mark_connected(db, user_id, capability_id, account).await?;
    crate::providers::connection::look_again(db, user_id, capability_id).await?;
    crate::providers::connection::settle_card(state, user_id, capability_id).await;
    follow(state, user_id).await;
    Ok(())
}

/// Bring what is watched and listened to in line after a link was made or
/// ended.
async fn follow(state: &AppState, user_id: &str) {
    if let Err(error) = crate::providers::watch::reconcile(state).await {
        tracing::error!("Could not follow a skill being connected: {error:#}");
    }
    let tz = crate::proactive::user_time_zone(&state.db, user_id).await;
    if let Err(error) =
        crate::proactive::watching::refresh(&state.db, user_id, tz, Utc::now()).await
    {
        tracing::error!("Could not set how often to look: {error:#}");
    }
    crate::providers::listen::supervise_soon(state);
}

/// The step a session is at. With `after`, waits up to `wait` for a step
/// newer than that number — so a client can follow without asking in a
/// tight loop.
pub async fn current(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    session_id: &str,
    after: Option<u64>,
    wait: Duration,
) -> Result<StepView, ConnectError> {
    let session = state
        .connects
        .find(viewer.user_id, skill_id, session_id)
        .ok_or(ConnectError::NotFound)?;
    let mut view = session.view.subscribe();
    if let Some(after) = after {
        let _ = tokio::time::timeout(
            wait.min(MAX_WAIT),
            view.wait_for(|view| view.rev > after || view.step.is_over()),
        )
        .await;
    }
    let now = view.borrow().clone();
    Ok(now)
}

/// Send a command to a session and wait for what the skill makes of it.
async fn command(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    session_id: &str,
    command: impl FnOnce(&Step) -> Result<Command, ConnectError>,
) -> Result<StepView, ConnectError> {
    let session = state
        .connects
        .find(viewer.user_id, skill_id, session_id)
        .ok_or(ConnectError::NotFound)?;
    let before = session.view.borrow().clone();
    if before.step.is_over() {
        return Err(ConnectError::NotExpected);
    }
    let command = command(&before.step)?;
    session
        .commands
        .send(command)
        .await
        .map_err(|_| ConnectError::NotExpected)?;
    let mut view = session.view.subscribe();
    let _ = tokio::time::timeout(
        CALL_TIMEOUT + Duration::from_secs(5),
        view.wait_for(|view| view.rev > before.rev),
    )
    .await;
    let now = view.borrow().clone();
    Ok(now)
}

/// What the person typed into the step's fields.
pub async fn submit(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    session_id: &str,
    values: &Map<String, Value>,
) -> Result<StepView, ConnectError> {
    command(state, viewer, skill_id, session_id, |step| {
        if step.state != "input" {
            return Err(ConnectError::NotExpected);
        }
        let mut given = Map::new();
        for field in &step.fields {
            let value = values
                .get(&field.name)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if value.len() > skills::MAX_VALUE_LEN || (field.required && value.is_empty()) {
                return Err(ConnectError::BadValues);
            }
            if !value.is_empty() {
                given.insert(field.name.clone(), Value::String(value.to_string()));
            }
        }
        // Only what the step asked for goes to the skill.
        if values
            .keys()
            .any(|name| !step.fields.iter().any(|field| &field.name == name))
        {
            return Err(ConnectError::BadValues);
        }
        Ok(Command::Submit(given))
    })
    .await
}

/// The person asks for a fresh code.
pub async fn refresh(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    session_id: &str,
) -> Result<StepView, ConnectError> {
    command(state, viewer, skill_id, session_id, |step| {
        if step.state == "show" && step.can_refresh {
            Ok(Command::Refresh)
        } else {
            Err(ConnectError::NotExpected)
        }
    })
    .await
}

/// The person gives up. Cancelling what is over already changes nothing.
pub async fn cancel(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    session_id: &str,
) -> Result<StepView, ConnectError> {
    let session = state
        .connects
        .find(viewer.user_id, skill_id, session_id)
        .ok_or(ConnectError::NotFound)?;
    if session.view.borrow().step.is_over() {
        let now = session.view.borrow().clone();
        return Ok(now);
    }
    command(state, viewer, skill_id, session_id, |_| {
        Ok(Command::Cancel(BY_PERSON))
    })
    .await
}

// ── Ending a link ────────────────────────────────────────────────────────────

/// End what one capability keeps for one person: the skill is asked to
/// undo the link on its side — it gets [`CLEANUP_TIMEOUT`] for that and is
/// not waited for longer, nor asked twice — then the connection is
/// forgotten, nothing of it is watched any more, and its private store is
/// wiped.
///
/// Used when the person disconnects and when they lose the skill.
pub async fn end(
    state: &AppState,
    skill: &SkillDefinition,
    manifest: &CapabilityManifest,
    user_id: &str,
) {
    let db = &state.db;
    for session in state.connects.of(user_id, &manifest.id) {
        let _ = session.commands.send(Command::Cancel(BY_DISCONNECT)).await;
    }
    let linked = connection::get(db, user_id, &manifest.id)
        .await
        .ok()
        .flatten()
        .is_some();
    if let (true, Some(connect)) = (linked, &manifest.connect) {
        let target = Target {
            session: String::new(),
            user_id: user_id.to_string(),
            language: crate::i18n::user_language(db, user_id).await,
            skill_id: skill.id.clone(),
            manifest: manifest.clone(),
            tool: connect.tool.clone(),
        };
        // Best effort: the other side may be unreachable, and the person
        // still gets what they asked for.
        if let Err(code) = ask(state, &target, "disconnect", None, CLEANUP_TIMEOUT).await {
            tracing::warn!(capability = %manifest.id, code, "A skill could not undo a link on its side");
        }
    }
    // What was allowed for single recipients was allowed for this link.
    if let Err(error) = crate::proactive::recipients::forget(state, user_id, &manifest.id).await {
        tracing::error!(capability = %manifest.id, "Could not end what was allowed for recipients: {error:#}");
    }
    if let Err(error) = connection::forget(db, user_id, &manifest.id).await {
        tracing::error!(capability = %manifest.id, "A connection could not be forgotten: {error:#}");
    }
    if manifest.connect.is_some() {
        if let Err(error) =
            crate::providers::connection::stop_watching(state, user_id, &manifest.id).await
        {
            tracing::error!(capability = %manifest.id, "Could not stop watching: {error:#}");
        }
        // The listener lets go of the container before it is taken away.
        if let Err(error) = crate::providers::listen::supervise(state).await {
            tracing::error!("Could not bring the listeners in line: {error:#}");
        }
        crate::providers::connection::settle_card(state, user_id, &manifest.id).await;
    }
    if manifest.store.enabled {
        if let Err(error) = state
            .capabilities
            .wipe_store(db, user_id, &manifest.id)
            .await
        {
            tracing::error!(capability = %manifest.id, "A private store could not be removed: {error:#}");
        }
    } else if manifest.connect.is_some() {
        state
            .capabilities
            .stop_containers_of(user_id, &manifest.id)
            .await;
    }
    // What its content left in the person's cards, "What I did" and
    // notifications goes with what it kept.
    left_behind(state, user_id, &manifest.id).await;
}

/// Remove what a capability's content left behind for one person.
pub async fn left_behind(state: &AppState, user_id: &str, capability_id: &str) {
    let provider_id = crate::activity::origins::of_capability(capability_id);
    if let Err(error) = crate::activity::retention::wipe(state, user_id, &provider_id).await {
        tracing::error!(capability = %capability_id, "Could not remove what a skill left behind: {error:#}");
    }
}

/// A skill is about to be uninstalled: for everyone who linked something
/// through it, the skill is asked to undo that link on its side while it
/// still can. Best effort, as for one person; what the skill kept is wiped
/// by the uninstall itself.
pub async fn undo_links_of(state: &AppState, skill_id: &str) {
    let Some(skill) = state.skills.load().get(skill_id).cloned() else {
        return;
    };
    for manifest in skill.capability_manifests.values() {
        let Some(connect) = &manifest.connect else {
            continue;
        };
        let linked = sqlx::query_scalar!(
            r#"SELECT user_id as "user_id!" FROM skill_connections WHERE capability_id = ?"#,
            manifest.id
        )
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
        for user_id in linked {
            for session in state.connects.of(&user_id, &manifest.id) {
                let _ = session.commands.send(Command::Cancel(BY_DISCONNECT)).await;
            }
            let target = Target {
                session: String::new(),
                language: crate::i18n::user_language(&state.db, &user_id).await,
                user_id,
                skill_id: skill.id.clone(),
                manifest: manifest.clone(),
                tool: connect.tool.clone(),
            };
            if let Err(code) = ask(state, &target, "disconnect", None, CLEANUP_TIMEOUT).await {
                tracing::warn!(capability = %manifest.id, code, "A skill could not undo a link on its side");
            }
        }
    }
}

/// The person disconnects one of their skills: every capability of it that
/// is connected by a step (or the one named).
pub async fn disconnect(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    capability_id: Option<&str>,
) -> Result<SkillView, ConnectError> {
    let skill = skills::find(state, viewer.user_id, skill_id).await?;
    // Asked for by name, it has to be there.
    if capability_id.is_some() {
        connecting(&skill, capability_id)?;
    }
    let mut ended = false;
    let mut manifests: Vec<&CapabilityManifest> = skill.capability_manifests.values().collect();
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    for manifest in manifests {
        if manifest.connect.is_none() || capability_id.is_some_and(|id| id != manifest.id) {
            continue;
        }
        end(state, &skill, manifest, viewer.user_id).await;
        ended = true;
    }
    if !ended {
        return Err(ConnectError::NoConnectStep);
    }
    follow(state, viewer.user_id).await;
    skills::view(state, viewer, &skill)
        .await
        .context("read the skill after disconnecting")
        .map_err(ConnectError::Other)
}

#[cfg(test)]
mod tests;
