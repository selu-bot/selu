//! The Selu itself: one persona per user.
//!
//! Its name, what it calls the user, its tone, and how and when it may get
//! in touch. A user without a row has the defaults; the row is written on
//! the first change. The settings API and the built-in tool `update_persona`
//! go through the same validation and write the same row.

pub mod prompt;
pub mod tool;
#[cfg(test)]
mod turn_tests;

use anyhow::Result;
use chrono::NaiveTime;
use serde_json::{Map, Value};
use sqlx::SqlitePool;

pub use prompt::prompt_parts;

pub const DEFAULT_NAME: &str = "Selu";
const DEFAULT_QUIET_START: &str = "22:00";
const DEFAULT_QUIET_END: &str = "07:00";

const MAX_NAME_CHARS: usize = 40;
const MAX_NICKNAME_CHARS: usize = 40;
const MAX_CUSTOM_INSTRUCTIONS_CHARS: usize = 2000;
/// `look` and `voice` are stored as sent, up to this many bytes each.
const MAX_JSON_BYTES: usize = 8 * 1024;

pub const PROACTIVITY_LEVELS: [&str; 3] = ["quiet", "balanced", "eager"];
const INDEPENDENCE_LEVELS: [&str; 3] = ["careful", "balanced", "trusted"];
const BRIEFING_MODES: [&str; 3] = ["always", "when_useful", "never"];
pub const TASK_LENGTHS: [&str; 3] = ["short", "normal", "long"];
/// How cards show in the Selu chat: each whole, folded into one small line
/// where they arrived by themselves, or only on Today.
pub const CHAT_CARDS: [&str; 3] = ["full", "line", "today"];

/// What may be changed by talking. Everything else changes what the Selu may
/// do or where the user's data goes, so it is changed in the settings only.
pub const CHAT_FIELDS: [&str; 11] = [
    "name",
    "user_nickname",
    "warmth",
    "humour",
    "brevity",
    "formality",
    "custom_instructions",
    "proactivity",
    "quiet_start_local",
    "quiet_end_local",
    "briefing_mode",
];
const SETTINGS_ONLY_FIELDS: [&str; 9] = [
    // How far one turn may go: never something a turn decides for itself.
    "task_length",
    "task_extend",
    "task_stop_when_stuck",
    // How the chat looks is for the person to choose on its settings page.
    "chat_cards",
    "independence",
    "private_mode",
    "look",
    "voice",
    "day_start_local",
];
/// Part of the answer, never of a change: sent back unchanged by a client
/// that edits the object it was given. Both are left over from the
/// messengers ("also reach me on …"): always `null` and empty, kept so an
/// app that still knows them reads the answer and may send them back.
const READ_ONLY_FIELDS: [&str; 2] = ["reach_options", "reach_pipe_id"];

/// One user's Selu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    /// What the user calls it.
    pub name: String,
    /// What it calls the user; `None` = by their own name.
    pub user_nickname: Option<String>,
    /// A JSON object, stored as sent and never read by the server.
    pub look_json: String,
    /// A JSON object, stored as sent and never read by the server.
    pub voice_json: String,
    /// 0..3: matter-of-fact … affectionate.
    pub warmth: i64,
    /// 0..3.
    pub humour: i64,
    /// 0..3: chatty … terse.
    pub brevity: i64,
    /// `du` or `sie`. In English: casual or polite.
    pub formality: String,
    pub custom_instructions: Option<String>,
    /// `quiet`, `balanced` or `eager`.
    pub proactivity: String,
    /// `careful`, `balanced` or `trusted`.
    pub independence: String,
    pub quiet_start_local: String,
    pub quiet_end_local: String,
    /// `None` = the day starts when quiet hours end.
    pub day_start_local: Option<String>,
    /// `always`, `when_useful` or `never`.
    pub briefing_mode: String,
    pub private_mode: bool,
    /// How long it keeps at one thing: `short`, `normal` or `long`.
    pub task_length: String,
    /// It is given a little more when it is visibly getting somewhere.
    pub task_extend: bool,
    /// It stops early when it goes in circles.
    pub task_stop_when_stuck: bool,
    /// How cards show in the Selu chat: `full`, `line` or `today`. Only
    /// kept here; the apps read it and fold the chat themselves.
    pub chat_cards: String,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            name: DEFAULT_NAME.to_string(),
            user_nickname: None,
            look_json: "{}".to_string(),
            voice_json: "{}".to_string(),
            warmth: 2,
            humour: 1,
            brevity: 2,
            formality: "du".to_string(),
            custom_instructions: None,
            proactivity: "balanced".to_string(),
            independence: "careful".to_string(),
            quiet_start_local: DEFAULT_QUIET_START.to_string(),
            quiet_end_local: DEFAULT_QUIET_END.to_string(),
            day_start_local: None,
            briefing_mode: "when_useful".to_string(),
            private_mode: false,
            task_length: "normal".to_string(),
            task_extend: true,
            task_stop_when_stuck: true,
            chat_cards: "line".to_string(),
        }
    }
}

/// From how many rounds left on a turn is told how many are left.
pub const TASK_WARN_AT: u32 = 5;
/// How often a turn that is getting somewhere is given more, a quarter of
/// its rounds each time.
pub const TASK_EXTENSIONS: u32 = 2;

/// Read `HH:MM` (an hour without a leading zero is accepted too).
pub fn parse_local_time(text: &str) -> Option<NaiveTime> {
    let (hour, minute) = text.trim().split_once(':')?;
    let well_formed = |part: &str, max_len: usize| {
        !part.is_empty() && part.len() <= max_len && part.bytes().all(|b| b.is_ascii_digit())
    };
    if !well_formed(hour, 2) || minute.len() != 2 || !well_formed(minute, 2) {
        return None;
    }
    NaiveTime::from_hms_opt(hour.parse().ok()?, minute.parse().ok()?, 0)
}

fn stored_time(text: &str, fallback: &str) -> NaiveTime {
    parse_local_time(text)
        .or_else(|| parse_local_time(fallback))
        .unwrap_or(NaiveTime::MIN)
}

impl Persona {
    /// When quiet hours begin, in the user's local time.
    pub fn quiet_start(&self) -> NaiveTime {
        stored_time(&self.quiet_start_local, DEFAULT_QUIET_START)
    }

    /// When quiet hours end, in the user's local time.
    pub fn quiet_end(&self) -> NaiveTime {
        stored_time(&self.quiet_end_local, DEFAULT_QUIET_END)
    }

    /// When the user's day starts: its own time when there is one, otherwise
    /// the end of quiet hours.
    pub fn day_start(&self) -> NaiveTime {
        self.day_start_local
            .as_deref()
            .and_then(parse_local_time)
            .unwrap_or_else(|| self.quiet_end())
    }

    /// How far one of this person's turns may go (see `llm::allowance`).
    ///
    /// | `task_length` | rounds | with more, at most | time |
    /// |---|---|---|---|
    /// | `short`  | 30  | 44  | 15 minutes |
    /// | `normal` | 60  | 90  | 30 minutes |
    /// | `long`   | 120 | 180 | 60 minutes |
    ///
    /// The time does not count waiting for the person's yes. A word that is
    /// not known is read as `normal`.
    pub fn allowance(&self) -> crate::llm::allowance::Allowance {
        let (rounds, minutes) = match self.task_length.as_str() {
            "short" => (30, 15),
            "long" => (120, 60),
            _ => (60, 30),
        };
        crate::llm::allowance::Allowance {
            rounds,
            extend_by: rounds / 4,
            extensions: if self.task_extend { TASK_EXTENSIONS } else { 0 },
            wall_time: Some(std::time::Duration::from_secs(minutes * 60)),
            warn_at: TASK_WARN_AT,
            stop_when_stuck: self.task_stop_when_stuck,
            wrap_up: true,
        }
    }

    /// The JSON every client gets: the columns by name, `look` and `voice`
    /// as objects, `private_mode` as a boolean.
    pub fn to_json(&self) -> Value {
        let object = |stored: &str| {
            serde_json::from_str::<Value>(stored)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| Value::Object(Map::new()))
        };
        serde_json::json!({
            "name": self.name,
            "user_nickname": self.user_nickname,
            "look": object(&self.look_json),
            "voice": object(&self.voice_json),
            "warmth": self.warmth,
            "humour": self.humour,
            "brevity": self.brevity,
            "formality": self.formality,
            "custom_instructions": self.custom_instructions,
            "proactivity": self.proactivity,
            "independence": self.independence,
            "quiet_start_local": self.quiet_start_local,
            "quiet_end_local": self.quiet_end_local,
            "day_start_local": self.day_start_local,
            "briefing_mode": self.briefing_mode,
            "private_mode": self.private_mode,
            "task_length": self.task_length,
            "task_extend": self.task_extend,
            "task_stop_when_stuck": self.task_stop_when_stuck,
            "chat_cards": self.chat_cards,
        })
    }
}

/// The user's persona; the defaults when nothing was ever changed.
pub async fn load(db: &SqlitePool, user_id: &str) -> Result<Persona> {
    let row = sqlx::query!(
        r#"SELECT name, user_nickname, look_json, voice_json, warmth, humour, brevity, formality,
                  custom_instructions, proactivity, independence,
                  quiet_start_local, quiet_end_local, day_start_local, briefing_mode, private_mode,
                  task_length, task_extend, task_stop_when_stuck, chat_cards
           FROM selu_persona WHERE user_id = ?"#,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(match row {
        Some(row) => Persona {
            name: row.name,
            user_nickname: row.user_nickname,
            look_json: row.look_json,
            voice_json: row.voice_json,
            warmth: row.warmth,
            humour: row.humour,
            brevity: row.brevity,
            formality: row.formality,
            custom_instructions: row.custom_instructions,
            proactivity: row.proactivity,
            independence: row.independence,
            quiet_start_local: row.quiet_start_local,
            quiet_end_local: row.quiet_end_local,
            day_start_local: row.day_start_local,
            briefing_mode: row.briefing_mode,
            private_mode: row.private_mode != 0,
            task_length: row.task_length,
            task_extend: row.task_extend != 0,
            task_stop_when_stuck: row.task_stop_when_stuck != 0,
            chat_cards: row.chat_cards,
        },
        None => Persona::default(),
    })
}

/// The persona for places that must carry on whatever happens (a prompt, a
/// notification): the defaults when it cannot be read.
pub async fn load_or_default(db: &SqlitePool, user_id: &str) -> Persona {
    match load(db, user_id).await {
        Ok(persona) => persona,
        Err(error) => {
            tracing::warn!(
                user_id,
                "Could not read the persona, using the defaults: {error:#}"
            );
            Persona::default()
        }
    }
}

pub(crate) async fn store(db: &SqlitePool, user_id: &str, persona: &Persona) -> Result<()> {
    let private_mode = i64::from(persona.private_mode);
    let task_extend = i64::from(persona.task_extend);
    let task_stop_when_stuck = i64::from(persona.task_stop_when_stuck);
    sqlx::query!(
        "INSERT INTO selu_persona
             (user_id, name, user_nickname, look_json, voice_json, warmth, humour, brevity,
              formality, custom_instructions, proactivity, independence,
              quiet_start_local, quiet_end_local, day_start_local, briefing_mode, private_mode,
              task_length, task_extend, task_stop_when_stuck, chat_cards)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET
             name = excluded.name, user_nickname = excluded.user_nickname,
             look_json = excluded.look_json, voice_json = excluded.voice_json,
             warmth = excluded.warmth, humour = excluded.humour, brevity = excluded.brevity,
             formality = excluded.formality, custom_instructions = excluded.custom_instructions,
             proactivity = excluded.proactivity, independence = excluded.independence,
             quiet_start_local = excluded.quiet_start_local,
             quiet_end_local = excluded.quiet_end_local,
             day_start_local = excluded.day_start_local,
             -- A start of the day the user set themselves is no longer a learned one.
             routine_learned_at = CASE WHEN excluded.day_start_local IS selu_persona.day_start_local
                                       THEN selu_persona.routine_learned_at END,
             briefing_mode = excluded.briefing_mode, private_mode = excluded.private_mode,
             task_length = excluded.task_length, task_extend = excluded.task_extend,
             task_stop_when_stuck = excluded.task_stop_when_stuck,
             chat_cards = excluded.chat_cards,
             updated_at = datetime('now')",
        user_id,
        persona.name,
        persona.user_nickname,
        persona.look_json,
        persona.voice_json,
        persona.warmth,
        persona.humour,
        persona.brevity,
        persona.formality,
        persona.custom_instructions,
        persona.proactivity,
        persona.independence,
        persona.quiet_start_local,
        persona.quiet_end_local,
        persona.day_start_local,
        persona.briefing_mode,
        private_mode,
        persona.task_length,
        task_extend,
        task_stop_when_stuck,
        persona.chat_cards
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Why a change was refused: a stable code and a plain sentence in both
/// languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub en: &'static str,
    pub de: &'static str,
}

impl Problem {
    pub fn message(&self, language: &str) -> &'static str {
        if language == "de" { self.de } else { self.en }
    }
}

const fn problem(code: &'static str, en: &'static str, de: &'static str) -> Problem {
    Problem { code, en, de }
}

pub const NOT_AN_OBJECT: Problem = problem(
    "persona.not_an_object",
    "That is not something that can be changed about your Selu.",
    "Das lässt sich an deinem Selu nicht ändern.",
);
pub const FIELD_UNKNOWN: Problem = problem(
    "persona.field_unknown",
    "That is not something that can be changed about your Selu.",
    "Das lässt sich an deinem Selu nicht ändern.",
);
pub const SETTINGS_ONLY: Problem = problem(
    "persona.settings_only",
    "This cannot be changed in chat. Please change it under Your Selu.",
    "Das lässt sich nicht im Chat ändern. Bitte ändere es unter Dein Selu.",
);
pub const CANNOT_BE_EMPTY: Problem = problem(
    "persona.cannot_be_empty",
    "This cannot be left empty.",
    "Das darf nicht leer bleiben.",
);
pub const NAME_INVALID: Problem = problem(
    "persona.name_invalid",
    "Please choose a name with 1 to 40 characters.",
    "Bitte wähle einen Namen mit 1 bis 40 Zeichen.",
);
pub const NICKNAME_INVALID: Problem = problem(
    "persona.nickname_invalid",
    "Please choose a nickname with at most 40 characters.",
    "Bitte wähle einen Spitznamen mit höchstens 40 Zeichen.",
);
pub const LEVEL_INVALID: Problem = problem(
    "persona.level_invalid",
    "Please choose a step from 0 to 3.",
    "Bitte wähle eine Stufe von 0 bis 3.",
);
pub const FORMALITY_INVALID: Problem = problem(
    "persona.formality_invalid",
    "Please choose between casual and polite.",
    "Bitte wähle zwischen Du und Sie.",
);
pub const CUSTOM_INSTRUCTIONS_INVALID: Problem = problem(
    "persona.custom_instructions_invalid",
    "That is a bit long. Please keep it under 2000 characters.",
    "Das ist etwas lang. Bitte bleib unter 2000 Zeichen.",
);
pub const PROACTIVITY_INVALID: Problem = problem(
    "persona.proactivity_invalid",
    "Please choose quiet, balanced or eager.",
    "Bitte wähle zurückhaltend, ausgewogen oder aufmerksam.",
);
pub const INDEPENDENCE_INVALID: Problem = problem(
    "persona.independence_invalid",
    "Please choose careful, balanced or trusted.",
    "Bitte wähle vorsichtig, ausgewogen oder selbstständig.",
);
pub const TIME_INVALID: Problem = problem(
    "persona.time_invalid",
    "Please give the time as hours and minutes, like 07:30.",
    "Bitte gib die Uhrzeit mit Stunden und Minuten an, zum Beispiel 07:30.",
);
pub const BRIEFING_MODE_INVALID: Problem = problem(
    "persona.briefing_mode_invalid",
    "Please choose always, when useful or never.",
    "Bitte wähle immer, wenn es etwas gibt oder nie.",
);
pub const PRIVATE_MODE_INVALID: Problem = problem(
    "persona.private_mode_invalid",
    "Private mode can only be on or off.",
    "Der private Modus kann nur an oder aus sein.",
);
pub const TASK_LENGTH_INVALID: Problem = problem(
    "persona.task_length_invalid",
    "Please choose short, normal or long.",
    "Bitte wähle kurz, normal oder lang.",
);
pub const CHAT_CARDS_INVALID: Problem = problem(
    "persona.chat_cards_invalid",
    "Please choose one of the three ways cards can show in the chat.",
    "Bitte wähle eine der drei Arten, wie Karten im Chat erscheinen.",
);
pub const SWITCH_INVALID: Problem = problem(
    "persona.switch_invalid",
    "This can only be on or off.",
    "Das kann nur an oder aus sein.",
);
pub const LOOK_INVALID: Problem = problem(
    "persona.look_invalid",
    "This look could not be saved. Please try a simpler one.",
    "Dieses Aussehen ließ sich nicht speichern. Bitte versuch ein einfacheres.",
);
pub const VOICE_INVALID: Problem = problem(
    "persona.voice_invalid",
    "This voice could not be saved. Please choose another one.",
    "Diese Stimme ließ sich nicht speichern. Bitte wähle eine andere.",
);

/// Who is changing the persona.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The settings: every field.
    Settings,
    /// The Selu itself, asked in chat: only `CHAT_FIELDS`.
    Chat,
}

#[derive(Debug)]
pub enum UpdateError {
    /// The change was refused; nothing was written.
    Invalid(Problem),
    Storage(anyhow::Error),
}

impl From<Problem> for UpdateError {
    fn from(problem: Problem) -> Self {
        Self::Invalid(problem)
    }
}

/// A text value: `null` is `None`; surrounding space is dropped.
fn text(value: &Value, problem: Problem) -> Result<Option<String>, Problem> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.trim().to_string())),
        _ => Err(problem),
    }
}

fn required_text(value: &Value, problem: Problem) -> Result<String, Problem> {
    if value.is_null() {
        return Err(CANNOT_BE_EMPTY);
    }
    text(value, problem)?.ok_or(problem)
}

/// A text that may be cleared: `null` and an empty text are both "none".
fn optional_text(
    value: &Value,
    max_chars: usize,
    single_line: bool,
    problem: Problem,
) -> Result<Option<String>, Problem> {
    let Some(text) = text(value, problem)?.filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let bad_character = |c: char| c.is_control() && (single_line || !matches!(c, '\n' | '\t'));
    if text.chars().count() > max_chars || text.chars().any(bad_character) {
        return Err(problem);
    }
    Ok(Some(text))
}

fn level(value: &Value) -> Result<i64, Problem> {
    if value.is_null() {
        return Err(CANNOT_BE_EMPTY);
    }
    value
        .as_i64()
        .filter(|level| (0..=3).contains(level))
        .ok_or(LEVEL_INVALID)
}

fn one_of(value: &Value, allowed: &[&str], problem: Problem) -> Result<String, Problem> {
    let text = required_text(value, problem)?.to_ascii_lowercase();
    if allowed.contains(&text.as_str()) {
        Ok(text)
    } else {
        Err(problem)
    }
}

fn local_time(value: &Value) -> Result<String, Problem> {
    let text = required_text(value, TIME_INVALID)?;
    parse_local_time(&text)
        .map(|time| time.format("%H:%M").to_string())
        .ok_or(TIME_INVALID)
}

/// A JSON object, kept exactly as it is.
fn stored_object(value: &Value, problem: Problem) -> Result<String, Problem> {
    if value.is_null() {
        return Ok("{}".to_string());
    }
    if !value.is_object() {
        return Err(problem);
    }
    let stored = value.to_string();
    if stored.len() > MAX_JSON_BYTES {
        return Err(problem);
    }
    Ok(stored)
}

/// Apply `changes` (a JSON object; absent = unchanged, `null` clears what can
/// be empty) to `persona`. Returns the fields named.
fn apply(
    persona: &mut Persona,
    changes: &Value,
    scope: Scope,
) -> Result<Vec<&'static str>, Problem> {
    let changes = changes.as_object().ok_or(NOT_AN_OBJECT)?;
    let mut named = Vec::new();
    for (field, value) in changes {
        let field = field.as_str();
        // `_approval_message` and its kind travel with every tool call.
        if field.starts_with('_') || READ_ONLY_FIELDS.contains(&field) {
            continue;
        }
        let known = CHAT_FIELDS
            .iter()
            .chain(SETTINGS_ONLY_FIELDS.iter())
            .find(|known| **known == field)
            .ok_or(FIELD_UNKNOWN)?;
        if scope == Scope::Chat && SETTINGS_ONLY_FIELDS.contains(known) {
            return Err(SETTINGS_ONLY);
        }
        match *known {
            "name" => {
                if value.is_null() {
                    return Err(CANNOT_BE_EMPTY);
                }
                persona.name = optional_text(value, MAX_NAME_CHARS, true, NAME_INVALID)?
                    .ok_or(NAME_INVALID)?;
            }
            "user_nickname" => {
                persona.user_nickname =
                    optional_text(value, MAX_NICKNAME_CHARS, true, NICKNAME_INVALID)?;
            }
            "warmth" => persona.warmth = level(value)?,
            "humour" => persona.humour = level(value)?,
            "brevity" => persona.brevity = level(value)?,
            "formality" => {
                persona.formality =
                    match one_of(value, &["du", "sie", "casual", "polite"], FORMALITY_INVALID)?
                        .as_str()
                    {
                        "sie" | "polite" => "sie".to_string(),
                        _ => "du".to_string(),
                    };
            }
            "custom_instructions" => {
                persona.custom_instructions = optional_text(
                    value,
                    MAX_CUSTOM_INSTRUCTIONS_CHARS,
                    false,
                    CUSTOM_INSTRUCTIONS_INVALID,
                )?;
            }
            "proactivity" => {
                persona.proactivity = one_of(value, &PROACTIVITY_LEVELS, PROACTIVITY_INVALID)?;
            }
            "independence" => {
                persona.independence = one_of(value, &INDEPENDENCE_LEVELS, INDEPENDENCE_INVALID)?;
            }
            "quiet_start_local" => persona.quiet_start_local = local_time(value)?,
            "quiet_end_local" => persona.quiet_end_local = local_time(value)?,
            "day_start_local" => {
                persona.day_start_local = if value.is_null() {
                    None
                } else {
                    Some(local_time(value)?)
                };
            }
            "briefing_mode" => {
                persona.briefing_mode = one_of(value, &BRIEFING_MODES, BRIEFING_MODE_INVALID)?;
            }
            "private_mode" => {
                persona.private_mode = value.as_bool().ok_or(PRIVATE_MODE_INVALID)?;
            }
            "task_length" => {
                persona.task_length = one_of(value, &TASK_LENGTHS, TASK_LENGTH_INVALID)?;
            }
            "chat_cards" => {
                persona.chat_cards = one_of(value, &CHAT_CARDS, CHAT_CARDS_INVALID)?;
            }
            "task_extend" => persona.task_extend = value.as_bool().ok_or(SWITCH_INVALID)?,
            "task_stop_when_stuck" => {
                persona.task_stop_when_stuck = value.as_bool().ok_or(SWITCH_INVALID)?;
            }
            "look" => persona.look_json = stored_object(value, LOOK_INVALID)?,
            "voice" => persona.voice_json = stored_object(value, VOICE_INVALID)?,
            _ => return Err(FIELD_UNKNOWN),
        }
        named.push(*known);
    }
    Ok(named)
}

/// What a change did.
#[derive(Debug)]
pub struct Updated {
    pub persona: Persona,
    /// The fields whose value is different now.
    pub changed: Vec<&'static str>,
}

/// Change a user's persona. All or nothing: one bad value and nothing is
/// written.
pub async fn update(
    db: &SqlitePool,
    user_id: &str,
    changes: &Value,
    scope: Scope,
) -> Result<Updated, UpdateError> {
    let before = load(db, user_id).await.map_err(UpdateError::Storage)?;
    let mut persona = before.clone();
    let named = apply(&mut persona, changes, scope)?;

    let before_json = before.to_json();
    let after_json = persona.to_json();
    let changed: Vec<&'static str> = named
        .into_iter()
        .filter(|field| before_json.get(*field) != after_json.get(*field))
        .collect();
    if !changed.is_empty() {
        store(db, user_id, &persona)
            .await
            .map_err(UpdateError::Storage)?;
    }
    Ok(Updated { persona, changed })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::proactive::test_support::test_app;
    use serde_json::json;

    fn changed(changes: Value, scope: Scope) -> Result<Persona, Problem> {
        let mut persona = Persona::default();
        apply(&mut persona, &changes, scope).map(|_| persona)
    }

    fn refused(changes: Value) -> &'static str {
        changed(changes, Scope::Settings)
            .expect_err("should be refused")
            .code
    }

    #[test]
    fn the_defaults_are_the_plans() {
        let persona = Persona::default();
        assert_eq!(persona.name, "Selu");
        assert_eq!((persona.warmth, persona.humour, persona.brevity), (2, 1, 2));
        assert_eq!(persona.proactivity, "balanced");
        assert_eq!(persona.independence, "careful");
        assert_eq!(persona.briefing_mode, "when_useful");
        assert_eq!(persona.quiet_start().format("%H:%M").to_string(), "22:00");
        assert_eq!(persona.quiet_end().format("%H:%M").to_string(), "07:00");
        assert_eq!(persona.day_start(), persona.quiet_end());
    }

    #[test]
    fn how_cards_show_in_the_chat_is_one_of_three_and_only_a_setting() {
        // Folded into one small line unless the person says otherwise.
        assert_eq!(Persona::default().chat_cards, "line");
        assert_eq!(Persona::default().to_json()["chat_cards"], "line");
        for choice in CHAT_CARDS {
            let persona = changed(json!({ "chat_cards": choice }), Scope::Settings).unwrap();
            assert_eq!(persona.to_json()["chat_cards"], choice);
        }
        assert_eq!(
            changed(json!({ "chat_cards": "TODAY" }), Scope::Settings)
                .unwrap()
                .chat_cards,
            "today"
        );
        for (changes, code) in [
            (
                json!({"chat_cards": "hidden"}),
                "persona.chat_cards_invalid",
            ),
            (json!({"chat_cards": true}), "persona.chat_cards_invalid"),
            (json!({"chat_cards": null}), "persona.cannot_be_empty"),
        ] {
            assert_eq!(refused(changes.clone()), code, "{changes}");
        }
        // Not something the Selu changes because a chat asked it to.
        assert_eq!(
            changed(json!({ "chat_cards": "full" }), Scope::Chat).unwrap_err(),
            SETTINGS_ONLY
        );
    }

    #[test]
    fn how_long_it_keeps_at_one_thing_is_a_setting_with_bounds() {
        use std::time::Duration;
        // The default goes further than the 32 rounds every turn used to have.
        let normal = Persona::default().allowance();
        assert_eq!(Persona::default().task_length, "normal");
        assert_eq!((normal.rounds, normal.most_rounds()), (60, 90));
        assert_eq!(normal.wall_time, Some(Duration::from_secs(30 * 60)));
        assert_eq!(normal.warn_at, 5);
        assert!(normal.stop_when_stuck && normal.wrap_up);

        let of = |length: &str| {
            changed(json!({ "task_length": length }), Scope::Settings)
                .unwrap()
                .allowance()
        };
        assert_eq!((of("short").rounds, of("short").most_rounds()), (30, 44));
        assert_eq!(of("short").wall_time, Some(Duration::from_secs(15 * 60)));
        assert_eq!((of("LONG").rounds, of("long").most_rounds()), (120, 180));
        assert_eq!(of("long").wall_time, Some(Duration::from_secs(60 * 60)));
        // Every choice has an end: rounds, more at most twice, and time.
        for length in TASK_LENGTHS {
            let allowance = of(length);
            assert!(allowance.rounds > 0 && allowance.most_rounds() <= 180);
            assert!(allowance.wall_time.is_some());
        }

        // Both switches can be turned off, each on its own.
        let plain = changed(
            json!({ "task_extend": false, "task_stop_when_stuck": false }),
            Scope::Settings,
        )
        .unwrap();
        assert_eq!(plain.allowance().most_rounds(), 60);
        assert!(!plain.allowance().stop_when_stuck);
        assert_eq!(plain.to_json()["task_extend"], false);
        assert_eq!(Persona::default().to_json()["task_length"], "normal");
        assert_eq!(Persona::default().to_json()["task_stop_when_stuck"], true);

        for (changes, code) in [
            (
                json!({"task_length": "endless"}),
                "persona.task_length_invalid",
            ),
            (json!({"task_length": 500}), "persona.task_length_invalid"),
            (json!({"task_length": null}), "persona.cannot_be_empty"),
            (json!({"task_extend": "yes"}), "persona.switch_invalid"),
            (json!({"task_stop_when_stuck": 0}), "persona.switch_invalid"),
        ] {
            assert_eq!(refused(changes.clone()), code, "{changes}");
        }
        // The Selu cannot give itself more by being asked to in a chat.
        for (field, value) in [
            ("task_length", json!("long")),
            ("task_extend", json!(true)),
            ("task_stop_when_stuck", json!(false)),
        ] {
            assert_eq!(
                changed(json!({ field: value }), Scope::Chat).unwrap_err(),
                SETTINGS_ONLY,
                "{field}"
            );
        }
    }

    #[test]
    fn good_values_are_taken_and_tidied() {
        let persona = changed(
            json!({
                "name": "  Mira ",
                "user_nickname": " J ",
                "warmth": 3, "humour": 0, "brevity": 1,
                "formality": "polite",
                "custom_instructions": "  Say moin in the morning.\nNo emoji.  ",
                "proactivity": "Eager",
                "independence": "trusted",
                "quiet_start_local": "23:30",
                "quiet_end_local": "8:00",
                "day_start_local": "06:45",
                "briefing_mode": "never",
                "private_mode": true,
                "look": {"body": "round", "accessories": ["scarf"], "made_up": {"x": 1}},
                "voice": {"ios_voice_id": "v1", "rate": 0.5},
                "reach_options": [],
                "reach_pipe_id": "left-over",
            }),
            Scope::Settings,
        )
        .unwrap();
        assert_eq!(persona.name, "Mira");
        assert_eq!(persona.user_nickname.as_deref(), Some("J"));
        assert_eq!((persona.warmth, persona.humour, persona.brevity), (3, 0, 1));
        assert_eq!(persona.formality, "sie");
        assert_eq!(
            persona.custom_instructions.as_deref(),
            Some("Say moin in the morning.\nNo emoji.")
        );
        assert_eq!(persona.proactivity, "eager");
        assert_eq!(persona.independence, "trusted");
        assert_eq!(persona.quiet_start_local, "23:30");
        assert_eq!(persona.quiet_end_local, "08:00");
        assert_eq!(persona.day_start().format("%H:%M").to_string(), "06:45");
        assert_eq!(persona.briefing_mode, "never");
        assert!(persona.private_mode);
        // Look and voice are kept as sent, unknown parts included.
        assert_eq!(
            persona.to_json()["look"],
            json!({"body": "round", "accessories": ["scarf"], "made_up": {"x": 1}})
        );
        assert_eq!(persona.to_json()["voice"]["ios_voice_id"], "v1");
    }

    #[test]
    fn null_clears_what_may_be_empty_and_nothing_else() {
        let mut persona = Persona {
            user_nickname: Some("J".into()),
            custom_instructions: Some("x".into()),
            day_start_local: Some("06:00".into()),
            look_json: r#"{"body":"round"}"#.into(),
            ..Persona::default()
        };
        apply(
            &mut persona,
            &json!({
                "user_nickname": null, "custom_instructions": "", "day_start_local": null,
                "look": null,
            }),
            Scope::Settings,
        )
        .unwrap();
        assert_eq!(persona, Persona::default());

        for field in [
            "name",
            "warmth",
            "formality",
            "proactivity",
            "quiet_end_local",
            "briefing_mode",
        ] {
            assert_eq!(
                refused(json!({ field: null })),
                "persona.cannot_be_empty",
                "{field}"
            );
        }
    }

    #[test]
    fn bad_values_are_refused_with_a_stable_code() {
        let long_name = "n".repeat(41);
        let long_wish = "w".repeat(2001);
        let big_look = json!({ "blob": "x".repeat(MAX_JSON_BYTES) });
        for (changes, code) in [
            (json!("Mira"), "persona.not_an_object"),
            (json!({"shoe_size": 43}), "persona.field_unknown"),
            (json!({"name": "   "}), "persona.name_invalid"),
            (json!({"name": long_name}), "persona.name_invalid"),
            (json!({"name": "Mi\nra"}), "persona.name_invalid"),
            (json!({"name": 7}), "persona.name_invalid"),
            (
                json!({"user_nickname": "j".repeat(41)}),
                "persona.nickname_invalid",
            ),
            (json!({"warmth": 4}), "persona.level_invalid"),
            (json!({"humour": -1}), "persona.level_invalid"),
            (json!({"brevity": 1.5}), "persona.level_invalid"),
            (json!({"brevity": "2"}), "persona.level_invalid"),
            (json!({"formality": "ihr"}), "persona.formality_invalid"),
            (
                json!({"custom_instructions": long_wish}),
                "persona.custom_instructions_invalid",
            ),
            (
                json!({"proactivity": "loud"}),
                "persona.proactivity_invalid",
            ),
            (
                json!({"independence": "reckless"}),
                "persona.independence_invalid",
            ),
            (
                json!({"quiet_start_local": "25:00"}),
                "persona.time_invalid",
            ),
            (json!({"quiet_end_local": "7"}), "persona.time_invalid"),
            (json!({"quiet_end_local": "07:5"}), "persona.time_invalid"),
            (
                json!({"day_start_local": "morning"}),
                "persona.time_invalid",
            ),
            (
                json!({"briefing_mode": "sometimes"}),
                "persona.briefing_mode_invalid",
            ),
            (json!({"private_mode": 1}), "persona.private_mode_invalid"),
            (json!({"look": "round"}), "persona.look_invalid"),
            (json!({"look": big_look}), "persona.look_invalid"),
            (json!({"voice": ["a"]}), "persona.voice_invalid"),
        ] {
            assert_eq!(refused(changes.clone()), code, "{changes}");
        }
        // Every problem can be said in both languages.
        assert_ne!(NAME_INVALID.message("de"), NAME_INVALID.message("en"));
        assert_eq!(NAME_INVALID.message("fr"), NAME_INVALID.en);
    }

    #[test]
    fn in_chat_only_tone_and_timing_can_change() {
        for field in CHAT_FIELDS {
            assert!(!SETTINGS_ONLY_FIELDS.contains(&field));
        }
        for (field, value) in [
            ("independence", json!("trusted")),
            ("private_mode", json!(false)),
            ("look", json!({})),
            ("voice", json!({})),
            ("day_start_local", json!("06:00")),
        ] {
            assert_eq!(
                changed(json!({ field: value }), Scope::Chat).unwrap_err(),
                SETTINGS_ONLY,
                "{field}"
            );
        }
        let persona = changed(
            json!({"name": "Mira", "brevity": 3, "_approval_message": "I'd like to rename myself."}),
            Scope::Chat,
        )
        .unwrap();
        assert_eq!((persona.name.as_str(), persona.brevity), ("Mira", 3));
    }

    #[tokio::test]
    async fn a_user_without_a_row_has_the_defaults_and_the_first_change_writes_it() {
        let app = test_app().await;
        let db = &app.state.db;
        assert_eq!(load(db, &app.user_id).await.unwrap(), Persona::default());

        // Saying what is already so writes nothing.
        let same = update(db, &app.user_id, &json!({"name": "Selu"}), Scope::Chat)
            .await
            .unwrap();
        assert!(same.changed.is_empty());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM selu_persona")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(rows, 0);

        let updated = update(
            db,
            &app.user_id,
            &json!({"name": "Mira", "warmth": 2, "brevity": 3}),
            Scope::Chat,
        )
        .await
        .unwrap();
        assert_eq!(updated.changed, vec!["brevity", "name"]);
        let stored = load(db, &app.user_id).await.unwrap();
        assert_eq!(stored, updated.persona);
        assert_eq!((stored.name.as_str(), stored.brevity), ("Mira", 3));

        // One bad value and nothing of the change is kept.
        let refused = update(
            db,
            &app.user_id,
            &json!({"name": "Nova", "warmth": 9}),
            Scope::Settings,
        )
        .await
        .unwrap_err();
        assert!(matches!(refused, UpdateError::Invalid(problem) if problem == LEVEL_INVALID));
        assert_eq!(load(db, &app.user_id).await.unwrap().name, "Mira");
    }

    /// The look is the clients' own: the Selu keeps whatever object it is
    /// given and hands it back, so a Selu from before a client's new parts
    /// keeps them all the same. These are the two shapes in use: what
    /// version 1.0.0 of the iPhone app writes, and what the clients write
    /// since the catalogue's version 2 (new ids in the same five keys; a
    /// new palette with its two colours beside its id).
    fn look_from_the_first_app() -> Value {
        json!({
            "body": "drop", "ears": "pointed", "palette": "mint",
            "accessories": ["glasses", "scarf"],
        })
    }

    fn look_from_version_two() -> Value {
        json!({
            "body": "star", "ears": "fox", "palette": "galaxy",
            "colors": {"from": "#7b4bd6", "to": "#e0409a"},
            "accessories": [
                "crown", "monocle", "freckles", "moustache", "tie", "earrings",
                "cape", "foxtail", "spots", "sparkles",
            ],
        })
    }

    #[test]
    fn a_look_is_kept_as_sent_whichever_client_made_it() {
        for look in [
            look_from_the_first_app(),
            look_from_version_two(),
            // Free colours, as both clients have always written them.
            json!({"colors": {"from": "#39c6b4", "to": "#2f7de0"}, "accessories": []}),
            // Parts no client knows yet, and a key none of them writes.
            json!({"body": "cube-from-the-future", "accessories": ["hoverboard"], "wheels": 4}),
            json!({}),
        ] {
            let persona = changed(json!({ "look": look }), Scope::Settings).unwrap();
            assert_eq!(persona.to_json()["look"], look);
            // Nothing is added, renamed or put in another order on the way.
            let stored: Value = serde_json::from_str(&persona.look_json).unwrap();
            assert_eq!(stored, look);
            assert_eq!(
                stored["accessories"].as_array().map(Vec::len),
                look["accessories"].as_array().map(Vec::len)
            );
        }
    }

    #[test]
    fn the_fullest_look_a_client_can_make_is_far_below_the_limit() {
        // Something in every one of the ten places, the longest ids, both colours.
        let stored = stored_object(&look_from_version_two(), LOOK_INVALID).unwrap();
        assert!(stored.len() < MAX_JSON_BYTES / 16, "{} bytes", stored.len());
        // Forty times as many things worn would still be kept.
        let many: Vec<String> = (0..400).map(|n| format!("squareglasses-{n}")).collect();
        assert!(stored_object(&json!({ "accessories": many }), LOOK_INVALID).is_ok());
    }

    #[tokio::test]
    async fn a_look_comes_back_from_the_database_as_it_went_in() {
        let app = test_app().await;
        let db = &app.state.db;

        // A newer client saves a look of version 2 …
        let new = look_from_version_two();
        let saved = update(db, &app.user_id, &json!({ "look": new }), Scope::Settings)
            .await
            .unwrap();
        assert_eq!(saved.changed, vec!["look"]);
        assert_eq!(load(db, &app.user_id).await.unwrap().to_json()["look"], new);

        // … an older one changes something else and leaves the look alone …
        update(db, &app.user_id, &json!({"name": "Mira"}), Scope::Settings)
            .await
            .unwrap();
        assert_eq!(load(db, &app.user_id).await.unwrap().to_json()["look"], new);

        // … or sends back the whole look as it read it: nothing changed.
        let again = update(db, &app.user_id, &json!({ "look": new }), Scope::Settings)
            .await
            .unwrap();
        assert!(again.changed.is_empty());

        // The first app puts a hat on: its list, in its order, is what is kept.
        let mut with_hat = new.clone();
        with_hat["accessories"]
            .as_array_mut()
            .unwrap()
            .push(json!("hat"));
        update(
            db,
            &app.user_id,
            &json!({ "look": with_hat }),
            Scope::Settings,
        )
        .await
        .unwrap();
        assert_eq!(
            load(db, &app.user_id).await.unwrap().to_json()["look"],
            with_hat
        );

        // And a look in the first app's shape replaces it whole.
        let old = look_from_the_first_app();
        update(db, &app.user_id, &json!({ "look": old }), Scope::Settings)
            .await
            .unwrap();
        assert_eq!(load(db, &app.user_id).await.unwrap().to_json()["look"], old);
    }
}
