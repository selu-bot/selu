//! A person's skills: what each one needs from them, giving it, and whether
//! it worked.
//!
//! Everything here is generated from what a skill's package declares. A
//! person only ever fills in what is theirs alone (credentials of scope
//! `user`); what the whole Selu shares (scope `system`) stays with whoever
//! looks after it, and a skill missing one of those is said to be waiting
//! for them. Values go into the one credential store and never come back.

use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use serde::Serialize;

use crate::agents::bundled::SELU_ID;
use crate::agents::loader::SkillDefinition;
use crate::agents::localization;
use crate::capabilities::manifest::{CapabilityManifest, CredentialDeclaration, CredentialScope};
use crate::providers::watch::{self, causes, errors};
use crate::services::timestamps::canonical_utc;
use crate::state::AppState;

/// The longest value a person may store for one field.
pub const MAX_VALUE_LEN: usize = 4096;

/// How long saving waits for the first look before it answers.
pub const CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(25);

/// Who is asking, and how to word the answer.
#[derive(Debug, Clone, Copy)]
pub struct Viewer<'a> {
    pub user_id: &'a str,
    pub language: &'a str,
    pub is_admin: bool,
}

impl Viewer<'_> {
    fn german(&self) -> bool {
        self.language.starts_with("de")
    }

    fn say(&self, english: &str, german: &str) -> String {
        if self.german() { german } else { english }.to_string()
    }
}

/// Where a skill stands for one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Everything it needs from this person is there.
    Connected,
    /// Something only this person can give is missing.
    NeedsYou,
    /// Something the whole Selu shares is missing.
    Waiting,
    /// It asks nothing of this person.
    NothingNeeded,
    /// The other side paused it until a moment it named. Nothing for the
    /// person to do; it goes on by itself.
    Paused,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::NeedsYou => "needs_you",
            Self::Waiting => "waiting",
            Self::NothingNeeded => "nothing_needed",
            Self::Paused => "paused",
        }
    }
}

/// One thing a person fills in. `capability_id` and `name` say which one it
/// is when it is sent back; nobody reads or types them.
#[derive(Debug, Clone, Serialize)]
pub struct Field {
    pub capability_id: String,
    pub name: String,
    pub label: String,
    pub hint: Option<String>,
    pub required: bool,
    /// Hidden while typing. A stored value is never shown either way.
    pub secret: bool,
    pub is_set: bool,
    pub set_at: Option<String>,
}

/// Whether what a person gave a skill worked, in one sentence.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Check {
    /// `worked`, `failed`, `unsure`, `checking`, `incomplete`, `waiting`,
    /// `blocked` or `none`.
    pub outcome: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillView {
    pub id: String,
    pub name: String,
    pub status: &'static str,
    pub status_line: String,
    pub fields: Vec<Field>,
    /// The groups of "What I watch" that come with this skill.
    pub provider_ids: Vec<String>,
    /// Whether there is something to try the sign-in on.
    pub can_check: bool,
    /// How the last look went, when there was one.
    pub check: Option<Check>,
    /// What this skill connects by a step it drives itself, and where each
    /// stands. Empty for a skill that only has fields.
    pub connections: Vec<Linked>,
}

/// Where one thing a skill connects by its own step stands for a person.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Linked {
    pub capability_id: String,
    /// `not_connected`, `connected`, `needs_connecting` or `paused`.
    pub state: &'static str,
    /// What the skill calls the connected account.
    pub account: Option<String>,
    /// Why it ended, in the skill's words.
    pub message: Option<String>,
    /// `paused`: when it goes on by itself.
    pub until: Option<String>,
    /// Whether starting the connect step makes sense right now.
    pub can_connect: bool,
    /// Whether there is something to disconnect.
    pub can_disconnect: bool,
}

/// Where everything a skill connects by its own step stands for a person.
async fn linked(
    state: &AppState,
    user_id: &str,
    skill: &SkillDefinition,
    fields_missing: bool,
) -> Result<Vec<Linked>> {
    let now = Utc::now();
    let mut all = Vec::new();
    for manifest in manifests(skill) {
        if manifest.connect.is_none() {
            continue;
        }
        let connection =
            crate::permissions::connection::get(&state.db, user_id, &manifest.id).await?;
        let state_now = match &connection {
            None => "not_connected",
            Some(connection) if connection.is_usable(now) => "connected",
            Some(connection) if connection.is_resting(now) => "paused",
            Some(_) => "needs_connecting",
        };
        let ended = matches!(state_now, "needs_connecting" | "paused");
        all.push(Linked {
            capability_id: manifest.id.clone(),
            state: state_now,
            account: connection
                .as_ref()
                .and_then(|connection| connection.account.clone()),
            message: connection
                .as_ref()
                .filter(|_| ended)
                .and_then(|connection| connection.reason_text.clone()),
            until: connection
                .as_ref()
                .filter(|_| state_now == "paused")
                .and_then(|connection| connection.until.clone()),
            can_connect: !fields_missing
                && matches!(state_now, "not_connected" | "needs_connecting"),
            can_disconnect: connection.is_some(),
        });
    }
    Ok(all)
}

/// Where a skill stands once its links are counted in: anything that still
/// has to be linked needs the person; a pause needs nobody.
fn with_links(status: Status, links: &[Linked]) -> Status {
    if links.is_empty() || matches!(status, Status::NeedsYou | Status::Waiting) {
        return status;
    }
    if links
        .iter()
        .any(|link| matches!(link.state, "not_connected" | "needs_connecting"))
    {
        Status::NeedsYou
    } else if links.iter().any(|link| link.state == "paused") {
        Status::Paused
    } else {
        Status::Connected
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    /// Not installed, or not one of this person's skills. One answer for
    /// both: what a person may not use is not there for them.
    #[error("skill not found")]
    NotFound,
    /// Not something this person fills in for this skill.
    #[error("field not found")]
    FieldNotFound,
    #[error("value too long")]
    ValueTooLong,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for SkillError {
    fn from(error: sqlx::Error) -> Self {
        Self::Other(error.into())
    }
}

/// A value for one field, as a form sends it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct FieldValue {
    pub capability_id: String,
    pub name: String,
    #[serde(default)]
    pub value: String,
}

/// The installed skills this person has, by name. The Selu's own abilities
/// are not a skill and are never among them.
pub async fn available(state: &AppState, user_id: &str) -> Result<Vec<Arc<SkillDefinition>>> {
    let loaded = crate::agents::access::skills_of(state, user_id).await?;
    let mut skills: Vec<Arc<SkillDefinition>> = loaded
        .values()
        .filter(|skill| skill.id != SELU_ID)
        .cloned()
        .collect();
    skills.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(skills)
}

pub(crate) async fn find(
    state: &AppState,
    user_id: &str,
    skill_id: &str,
) -> Result<Arc<SkillDefinition>, SkillError> {
    available(state, user_id)
        .await?
        .into_iter()
        .find(|skill| skill.id == skill_id)
        .ok_or(SkillError::NotFound)
}

/// A skill's parts in a fixed order.
fn manifests(skill: &SkillDefinition) -> Vec<&CapabilityManifest> {
    let mut manifests: Vec<&CapabilityManifest> = skill.capability_manifests.values().collect();
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    manifests
}

/// The field a person sees for one declared credential. A package that
/// names the field gets its description as the hint underneath; one that
/// only describes it gets the description as the name.
fn field_wording(
    skill: &SkillDefinition,
    manifest: &CapabilityManifest,
    credential: &CredentialDeclaration,
    language: &str,
) -> (String, Option<String>) {
    let label = localization::localized_credential_label(
        skill,
        &manifest.id,
        &credential.name,
        &credential.label,
        language,
    );
    let description = localization::localized_credential_description(
        skill,
        &manifest.id,
        &credential.name,
        &credential.description,
        language,
    );
    let description = description.trim().to_string();
    match (label.is_empty(), description.is_empty()) {
        (false, false) => (label, Some(description)),
        (false, true) => (label, None),
        (true, false) => (description, None),
        // Nothing declared to call it by: its own name, made readable.
        (true, true) => (credential.name.replace(['_', '-'], " "), None),
    }
}

/// When a stored value was saved, as a timestamp clients read.
fn saved_at(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    canonical_utc(&raw).ok().or(Some(raw))
}

/// What one skill looks like for one person.
pub async fn view(
    state: &AppState,
    viewer: Viewer<'_>,
    skill: &SkillDefinition,
) -> Result<SkillView> {
    let db = &state.db;
    let mut fields = Vec::new();
    let mut needs_you = false;
    let mut shared_missing = false;
    for manifest in manifests(skill) {
        for credential in &manifest.credentials {
            match credential.scope {
                CredentialScope::User => {
                    let set_at = sqlx::query_scalar!(
                        r#"SELECT created_at as "created_at: String" FROM user_credentials
                           WHERE user_id = ? AND capability_id = ? AND credential_name = ?
                             AND (expires_at IS NULL OR expires_at > datetime('now'))"#,
                        viewer.user_id,
                        manifest.id,
                        credential.name
                    )
                    .fetch_optional(db)
                    .await?;
                    let is_set = set_at.is_some();
                    needs_you |= credential.required && !is_set;
                    let (label, hint) = field_wording(skill, manifest, credential, viewer.language);
                    fields.push(Field {
                        capability_id: manifest.id.clone(),
                        name: credential.name.clone(),
                        label,
                        hint,
                        required: credential.required,
                        secret: credential.is_secret(),
                        is_set,
                        set_at: saved_at(set_at),
                    });
                }
                CredentialScope::System => {
                    if credential.required
                        && state
                            .credentials
                            .get_system(&manifest.id, &credential.name)
                            .await?
                            .is_none()
                    {
                        shared_missing = true;
                    }
                }
            }
        }
    }
    let given = fields.iter().any(|field| field.is_set || field.required);
    let status = if needs_you {
        Status::NeedsYou
    } else if shared_missing {
        Status::Waiting
    } else if given {
        Status::Connected
    } else {
        Status::NothingNeeded
    };
    let connections = linked(state, viewer.user_id, skill, needs_you).await?;
    let status = with_links(status, &connections);
    let provider_ids = provider_ids(skill);
    let watched = check_source(state, viewer.user_id, &provider_ids).await?;
    let check = match (&watched, status) {
        (Some(source), Status::Connected) => last_look(state, viewer, &source.id).await?,
        _ => None,
    };
    Ok(SkillView {
        id: skill.id.clone(),
        name: skill.localized_name(viewer.language),
        status: status.as_str(),
        status_line: status_line(viewer, status, !fields.is_empty()),
        fields,
        can_check: status == Status::Connected && (watched.is_some() || declares_watch(skill)),
        provider_ids,
        check,
        connections,
    })
}

/// Where a skill stands for one person, without its fields.
pub async fn status_of(state: &AppState, user_id: &str, skill: &SkillDefinition) -> Result<Status> {
    let mut needs_you = false;
    let mut shared_missing = false;
    let mut given = false;
    for manifest in manifests(skill) {
        for credential in &manifest.credentials {
            let is_set = match credential.scope {
                CredentialScope::User => state
                    .credentials
                    .get_user(user_id, &manifest.id, &credential.name)
                    .await?
                    .is_some(),
                CredentialScope::System => state
                    .credentials
                    .get_system(&manifest.id, &credential.name)
                    .await?
                    .is_some(),
            };
            match credential.scope {
                CredentialScope::User => {
                    needs_you |= credential.required && !is_set;
                    given |= credential.required || is_set;
                }
                CredentialScope::System => shared_missing |= credential.required && !is_set,
            }
        }
    }
    let status = if needs_you {
        Status::NeedsYou
    } else if shared_missing {
        Status::Waiting
    } else if given {
        Status::Connected
    } else {
        Status::NothingNeeded
    };
    let links = linked(state, user_id, skill, needs_you).await?;
    Ok(with_links(status, &links))
}

/// The sentence under a skill's name.
fn status_line(viewer: Viewer<'_>, status: Status, has_fields: bool) -> String {
    match status {
        Status::Connected => viewer.say("Connected.", "Verbunden."),
        Status::NeedsYou => viewer.say(
            "I need something from you before I can use this.",
            "Ich brauche noch etwas von dir, bevor ich das nutzen kann.",
        ),
        Status::Waiting if viewer.is_admin => viewer.say(
            "Something everyone on this Selu shares is still missing. You can add it under System → Skills.",
            "Etwas, das alle auf diesem Selu gemeinsam nutzen, fehlt noch. Du kannst es unter System → Skills eintragen.",
        ),
        Status::Waiting => viewer.say(
            "This is waiting for the person who looks after this Selu. There is nothing for you to do.",
            "Das wartet auf die Person, die sich um dieses Selu kümmert. Du musst hier nichts tun.",
        ),
        Status::Paused => viewer.say(
            "Paused for now. There is nothing you need to do — I'll carry on by myself.",
            "Macht gerade Pause. Du musst nichts tun – ich mache von selbst weiter.",
        ),
        Status::NothingNeeded if has_fields => viewer.say(
            "Ready. You can add something here, but I don't need it.",
            "Bereit. Du kannst hier etwas eintragen, ich brauche es aber nicht.",
        ),
        Status::NothingNeeded => viewer.say(
            "Ready. I don't need anything from you for this.",
            "Bereit. Dafür brauche ich nichts von dir.",
        ),
    }
}

/// The provider ids a skill's parts go by in "What I watch".
fn provider_ids(skill: &SkillDefinition) -> Vec<String> {
    manifests(skill)
        .into_iter()
        .filter(|manifest| manifest.proactivity.is_some())
        .map(|manifest| format!("skill:{}", manifest.id))
        .collect()
}

fn declares_watch(skill: &SkillDefinition) -> bool {
    skill.capability_manifests.values().any(|manifest| {
        manifest.proactivity.as_ref().is_some_and(|block| {
            ["watchers", "context"].iter().any(|key| {
                block
                    .get(*key)
                    .and_then(|entries| entries.as_sequence())
                    .is_some_and(|entries| !entries.is_empty())
            })
        })
    })
}

struct Watched {
    id: String,
    poll_every_s: Option<i64>,
}

/// The thing a skill's sign-in is tried on: the first of this person's
/// watches for it that they did not stop.
async fn check_source(
    state: &AppState,
    user_id: &str,
    provider_ids: &[String],
) -> Result<Option<Watched>> {
    for provider_id in provider_ids {
        let row = sqlx::query!(
            r#"SELECT id as "id!", poll_every_s FROM sources
               WHERE user_id = ? AND provider_id = ? AND mode = 'watch'
                 AND enabled = 1 AND stopped_by_user = 0 AND declined_at IS NULL
               ORDER BY created_at, id LIMIT 1"#,
            user_id,
            provider_id
        )
        .fetch_optional(&state.db)
        .await?;
        if let Some(row) = row {
            return Ok(Some(Watched {
                id: row.id,
                poll_every_s: row.poll_every_s,
            }));
        }
    }
    Ok(None)
}

/// How the last look at a watched thing went, as a check. `None` when it
/// was never looked at.
async fn last_look(state: &AppState, viewer: Viewer<'_>, source_id: &str) -> Result<Option<Check>> {
    let Some(row) = sqlx::query!(
        "SELECT last_error, last_error_cause, last_ok_at FROM sources WHERE id = ?",
        source_id
    )
    .fetch_optional(&state.db)
    .await?
    else {
        return Ok(None);
    };
    if watch::is_polling(&state.db, source_id).await? {
        return Ok(Some(Check {
            outcome: "checking",
            message: viewer.say(
                "I'm still trying. Look again in a moment.",
                "Ich versuche es noch. Schau gleich noch einmal nach.",
            ),
        }));
    }
    Ok(match (row.last_error.as_deref(), row.last_ok_at) {
        (None, Some(_)) => Some(Check {
            outcome: "worked",
            message: viewer.say(
                "That worked. I can read what I need.",
                "Das hat geklappt. Ich kann lesen, was ich brauche.",
            ),
        }),
        (None, None) => None,
        (Some(code), _) => Some(failed_look(viewer, code, row.last_error_cause.as_deref())),
    })
}

/// A look that did not work, in the person's words. Core only knows which
/// case it was, never what the skill or the service said: when the skill ran
/// and answered with an error right after new details were given, the
/// details are the likeliest reason, and that is what is said.
fn failed_look(viewer: Viewer<'_>, code: &str, cause: Option<&str>) -> Check {
    let cause = cause.unwrap_or_default();
    if code == errors::BLOCKED {
        return Check {
            outcome: "blocked",
            message: viewer.say(
                "Saved. I can't check it, because what I would need for that is blocked.",
                "Gespeichert. Prüfen kann ich es nicht, weil gesperrt ist, was ich dafür bräuchte.",
            ),
        };
    }
    if code == errors::NOT_SET_UP {
        return Check {
            outcome: "incomplete",
            message: viewer.say(
                "Something I need for this is still missing.",
                "Dafür fehlt mir noch etwas.",
            ),
        };
    }
    if code == errors::TOOL_FAILED && cause == causes::TOOL_ERROR {
        return Check {
            outcome: "failed",
            message: viewer.say(
                "That didn't work. I couldn't sign in with what you entered. Please check it and try again.",
                "Das hat nicht geklappt. Mit dem, was du eingetragen hast, konnte ich mich nicht anmelden. Bitte prüfe es und versuche es noch einmal.",
            ),
        };
    }
    Check {
        outcome: "unsure",
        message: viewer.say(
            "Saved. I couldn't check it just now and will try again by myself.",
            "Gespeichert. Ich konnte es gerade nicht prüfen und versuche es von selbst noch einmal.",
        ),
    }
}

/// The skills a person has, each with what it needs from them.
pub async fn list(state: &AppState, viewer: Viewer<'_>) -> Result<Vec<SkillView>> {
    let mut views = Vec::new();
    for skill in available(state, viewer.user_id).await? {
        views.push(view(state, viewer, &skill).await?);
    }
    views.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(views)
}

/// One of a person's skills.
pub async fn get(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
) -> Result<SkillView, SkillError> {
    let skill = find(state, viewer.user_id, skill_id).await?;
    Ok(view(state, viewer, &skill).await?)
}

/// The declared per-person credential a field stands for. Anything else —
/// a field of another skill, a name nobody declared, something the whole
/// Selu shares — is not there.
fn own_field<'a>(
    skill: &'a SkillDefinition,
    capability_id: &str,
    name: &str,
) -> Result<&'a CredentialDeclaration, SkillError> {
    skill
        .capability_manifests
        .get(capability_id)
        .and_then(|manifest| {
            manifest
                .credentials
                .iter()
                .find(|credential| credential.name == name)
        })
        .filter(|credential| credential.scope == CredentialScope::User)
        .ok_or(SkillError::FieldNotFound)
}

/// Store what a person typed for one of their skills, then try it. Blank
/// values are left out: what is stored for them stays.
pub async fn save(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    values: &[FieldValue],
    wait: std::time::Duration,
) -> Result<(SkillView, Check), SkillError> {
    let skill = find(state, viewer.user_id, skill_id).await?;
    // Everything is checked before anything is stored.
    let mut given = Vec::new();
    for entry in values {
        own_field(&skill, &entry.capability_id, &entry.name)?;
        let value = entry.value.trim();
        if value.is_empty() {
            continue;
        }
        if value.len() > MAX_VALUE_LEN {
            return Err(SkillError::ValueTooLong);
        }
        given.push((entry, value));
    }
    for (entry, value) in given {
        state
            .credentials
            .set_user(viewer.user_id, &entry.capability_id, &entry.name, value)
            .await?;
    }
    let check = run_check(state, viewer, &skill, wait).await?;
    Ok((view(state, viewer, &skill).await?, check))
}

/// Take away one stored value of a person's own.
pub async fn remove(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    capability_id: &str,
    name: &str,
) -> Result<SkillView, SkillError> {
    let skill = find(state, viewer.user_id, skill_id).await?;
    own_field(&skill, capability_id, name)?;
    state
        .credentials
        .delete_user(viewer.user_id, capability_id, name)
        .await?;
    Ok(view(state, viewer, &skill).await?)
}

/// Try a person's sign-in again without changing anything.
pub async fn check(
    state: &AppState,
    viewer: Viewer<'_>,
    skill_id: &str,
    wait: std::time::Duration,
) -> Result<(SkillView, Check), SkillError> {
    let skill = find(state, viewer.user_id, skill_id).await?;
    let check = run_check(state, viewer, &skill, wait).await?;
    Ok((view(state, viewer, &skill).await?, check))
}

/// Try what a person gave a skill: one look at the first thing the skill
/// lets the Selu watch for them, right now. A skill that lets it watch
/// nothing has nothing to try it on; that is said too.
async fn run_check(
    state: &AppState,
    viewer: Viewer<'_>,
    skill: &SkillDefinition,
    wait: std::time::Duration,
) -> Result<Check> {
    match status_of(state, viewer.user_id, skill).await? {
        Status::NeedsYou => {
            return Ok(Check {
                outcome: "incomplete",
                message: viewer.say(
                    "Saved. I still need the rest before I can use this.",
                    "Gespeichert. Ich brauche noch den Rest, bevor ich das nutzen kann.",
                ),
            });
        }
        Status::Waiting => {
            return Ok(Check {
                outcome: "waiting",
                message: if viewer.is_admin {
                    viewer.say(
                        "Saved. Something everyone on this Selu shares is still missing. You can add it under System → Skills.",
                        "Gespeichert. Etwas, das alle auf diesem Selu gemeinsam nutzen, fehlt noch. Du kannst es unter System → Skills eintragen.",
                    )
                } else {
                    viewer.say(
                        "Saved. The rest is with the person who looks after this Selu.",
                        "Gespeichert. Der Rest liegt bei der Person, die sich um dieses Selu kümmert.",
                    )
                },
            });
        }
        Status::Paused => {
            return Ok(Check {
                outcome: "waiting",
                message: viewer.say(
                    "Saved. This is paused for now; I'll carry on by myself.",
                    "Gespeichert. Das macht gerade Pause; ich mache von selbst weiter.",
                ),
            });
        }
        Status::Connected | Status::NothingNeeded => {}
    }
    // What the skill lets the Selu watch starts existing for this person now,
    // not with the next tick.
    watch::reconcile(state).await?;
    let now = Utc::now();
    let tz = crate::proactive::user_time_zone(&state.db, viewer.user_id).await;
    crate::proactive::watching::refresh(&state.db, viewer.user_id, tz, now).await?;
    let nothing_to_try = || Check {
        outcome: "none",
        message: viewer.say(
            "Saved. I'll use it the next time I need it.",
            "Gespeichert. Ich nutze es, sobald ich es das nächste Mal brauche.",
        ),
    };
    let Some(source) = check_source(state, viewer.user_id, &provider_ids(skill)).await? else {
        return Ok(nothing_to_try());
    };
    watch::look_now(state, &source.id, source.poll_every_s, wait).await?;
    // Something that reports by itself can be listened to from now on.
    if let Err(error) = crate::providers::listen::supervise(state).await {
        tracing::error!("Could not follow a skill being connected: {error:#}");
    }
    Ok(last_look(state, viewer, &source.id)
        .await?
        .unwrap_or_else(nothing_to_try))
}

/// End what a skill kept for one person by itself: for every capability
/// with a connect step the skill is asked to undo the link on its side, the
/// connection is forgotten, and every private store is wiped. Used when the
/// person loses the skill. A store that cannot be removed this moment stays
/// marked — nothing can use it — and is removed by the reaper.
pub async fn forget_person(state: &AppState, skill: &SkillDefinition, user_id: &str) {
    for manifest in manifests(skill) {
        if manifest.store.enabled || manifest.connect.is_some() {
            crate::services::connect::end(state, skill, manifest, user_id).await;
        } else {
            // Nothing of its own to end, but what was allowed for single
            // recipients was allowed while the person had the skill …
            if let Err(error) =
                crate::proactive::recipients::forget(state, user_id, &manifest.id).await
            {
                tracing::error!(capability = %manifest.id, "Could not end what was allowed for recipients: {error:#}");
            }
            // … and what it reported was quoted.
            crate::services::connect::left_behind(state, user_id, &manifest.id).await;
        }
    }
}

/// Where one provider of "What I watch" stands for a person.
pub enum Provided {
    /// Not a skill's: a phone's, or the Selu's own.
    NotASkill,
    /// A skill's that this person does not have. It is not there for them.
    NotTheirs,
    /// One of their skills, and where it stands.
    Theirs(String, Status),
}

/// The skill a group of "What I watch" comes with, and where it stands for
/// this person.
pub async fn of_provider(state: &AppState, user_id: &str, provider_id: &str) -> Result<Provided> {
    if !provider_id.starts_with("skill:") {
        return Ok(Provided::NotASkill);
    }
    let theirs = crate::agents::access::skills_of(state, user_id).await?;
    let Some((skill_id, _)) = crate::providers::skills::find(&theirs, provider_id) else {
        return Ok(Provided::NotTheirs);
    };
    let Some(skill) = theirs.get(skill_id) else {
        return Ok(Provided::NotTheirs);
    };
    Ok(Provided::Theirs(
        skill.id.clone(),
        status_of(state, user_id, skill).await?,
    ))
}

/// Say on each group of "What I watch" that comes with a skill which skill
/// it is and where it stands for this person, so the list can offer the way
/// to connect it; and word "not set up yet" for who it is waiting for.
pub async fn annotate_watching(
    state: &AppState,
    viewer: Viewer<'_>,
    list: &mut serde_json::Value,
) -> Result<()> {
    let Some(groups) = list
        .get_mut("watching")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    // A skill this person does not have is not in their list at all, not
    // even as something that could be connected.
    let mut theirs = Vec::with_capacity(groups.len());
    for group in groups.drain(..) {
        let provider_id = group
            .get("provider")
            .and_then(|provider| provider.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        match of_provider(state, viewer.user_id, &provider_id).await? {
            Provided::NotTheirs => {}
            Provided::NotASkill => theirs.push((group, None)),
            Provided::Theirs(skill_id, status) => theirs.push((group, Some((skill_id, status)))),
        }
    }
    let mut kept = Vec::with_capacity(theirs.len());
    for (mut group, skill) in theirs {
        let Some((skill_id, status)) = skill else {
            kept.push(group);
            continue;
        };
        kept.push(group.take());
        let group = kept.last_mut().expect("just pushed");
        let Some(provider) = group
            .get_mut("provider")
            .and_then(serde_json::Value::as_object_mut)
        else {
            continue;
        };
        provider.insert(
            "skill".to_string(),
            serde_json::json!({ "id": skill_id, "status": status.as_str() }),
        );
        let not_set_up = provider
            .get("problem")
            .and_then(|problem| problem.get("code"))
            .and_then(serde_json::Value::as_str)
            == Some("not_set_up");
        if !not_set_up {
            continue;
        }
        let message = match status {
            Status::NeedsYou => viewer.say(
                "Not connected yet. Once you connect it, I can keep an eye on things here.",
                "Noch nicht verbunden. Sobald du es verbindest, kann ich hier für dich aufpassen.",
            ),
            Status::Waiting if viewer.is_admin => viewer.say(
                "Something everyone on this Selu shares is still missing. You can add it under System → Skills.",
                "Etwas, das alle auf diesem Selu gemeinsam nutzen, fehlt noch. Du kannst es unter System → Skills eintragen.",
            ),
            Status::Waiting => viewer.say(
                "This is waiting for the person who looks after this Selu. After that I can keep an eye on things here.",
                "Das wartet auf die Person, die sich um dieses Selu kümmert. Danach kann ich hier für dich aufpassen.",
            ),
            Status::Paused => viewer.say(
                "Paused for now. I'll carry on by myself.",
                "Macht gerade Pause. Ich mache von selbst weiter.",
            ),
            Status::Connected | Status::NothingNeeded => continue,
        };
        if let Some(problem) = provider
            .get_mut("problem")
            .and_then(serde_json::Value::as_object_mut)
        {
            problem.insert("message".to_string(), serde_json::json!(message));
        }
    }
    *groups = kept;
    Ok(())
}
