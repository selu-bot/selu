//! Who has which skill.
//!
//! An installed skill is for everyone on this Selu, or only for the people
//! chosen for it (`skills.audience`, `skill_people`). This module is the one
//! place that answers "does this person have this skill", and everything
//! that acts for a person asks it: the turn engine for tools and
//! instructions, the watches, the routing of things to create, the lists a
//! person sees, and the routes they call.
//!
//! Administrators are not exempt: a skill for chosen people is not theirs
//! unless they are among them. The Selu's own abilities are not a skill and
//! are everyone's, always.
//!
//! Taking a skill from a person deletes nothing they entered. What they
//! typed for it and what it brought stay where they are, unused, and are
//! there again when the skill is given back. The one exception is what a
//! skill kept for them by itself — its private store, and a link to an
//! account it made in a connect step: that is removed at once, and is made
//! again when they connect the skill anew.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use sqlx::SqlitePool;

use crate::agents::bundled::SELU_ID;
use crate::agents::loader::SkillDefinition;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::{AppState, SkillMap};

pub const EVERYONE: &str = "everyone";
pub const CHOSEN: &str = "chosen";

/// Which skills are only for chosen people, and who they are. A skill that
/// is not named here is for everyone.
#[derive(Debug, Clone, Default)]
pub struct Access {
    chosen: HashMap<String, HashSet<String>>,
}

impl Access {
    /// Read who has what, as it is right now.
    pub async fn load(db: &SqlitePool) -> Result<Self> {
        let mut chosen: HashMap<String, HashSet<String>> = HashMap::new();
        let restricted =
            sqlx::query_scalar!(r#"SELECT id as "id!" FROM skills WHERE audience = 'chosen'"#)
                .fetch_all(db)
                .await?;
        for skill_id in restricted {
            chosen.entry(skill_id).or_default();
        }
        let people = sqlx::query!("SELECT skill_id, user_id FROM skill_people")
            .fetch_all(db)
            .await?;
        for row in people {
            // A row left from when the skill was for chosen people does not
            // restrict a skill that is for everyone.
            if let Some(users) = chosen.get_mut(&row.skill_id) {
                users.insert(row.user_id);
            }
        }
        Ok(Self { chosen })
    }

    /// Whether this person has this skill.
    pub fn allows(&self, skill_id: &str, user_id: &str) -> bool {
        if skill_id == SELU_ID {
            return true;
        }
        self.chosen
            .get(skill_id)
            .is_none_or(|users| users.contains(user_id))
    }

    /// How many people have a skill that is for chosen people.
    pub fn people_count(&self, skill_id: &str) -> usize {
        self.chosen.get(skill_id).map_or(0, HashSet::len)
    }

    /// Whether the skill is only for chosen people.
    pub fn is_restricted(&self, skill_id: &str) -> bool {
        skill_id != SELU_ID && self.chosen.contains_key(skill_id)
    }

    /// The installed skills this person has, with the Selu's own abilities.
    pub fn skills_of(&self, installed: &SkillMap, user_id: &str) -> SkillMap {
        installed
            .iter()
            .filter(|(skill_id, _)| self.allows(skill_id, user_id))
            .map(|(skill_id, skill)| (skill_id.clone(), skill.clone()))
            .collect()
    }
}

/// Whether this person has this skill.
pub async fn allows(db: &SqlitePool, skill_id: &str, user_id: &str) -> Result<bool> {
    Ok(Access::load(db).await?.allows(skill_id, user_id))
}

/// The installed skills this person has, with the Selu's own abilities.
pub async fn skills_of(state: &AppState, user_id: &str) -> Result<SkillMap> {
    let installed = state.skills.load_full();
    Ok(Access::load(&state.db)
        .await?
        .skills_of(&installed, user_id))
}

/// The names of the installed skills this person used and no longer has:
/// something of theirs is still stored for it. The Selu is told, so that it
/// says so plainly instead of acting as if it had never heard of it.
pub async fn taken_from(
    state: &AppState,
    access: &Access,
    user_id: &str,
    language: &str,
) -> Result<Vec<String>> {
    let installed = state.skills.load_full();
    let mut names = Vec::new();
    for skill in installed.values() {
        if access.allows(&skill.id, user_id) {
            continue;
        }
        if has_something_stored(&state.db, skill, user_id).await? {
            names.push(skill.localized_name(language));
        }
    }
    names.sort();
    Ok(names)
}

/// Whether a person entered something for a skill or it watched something
/// for them.
async fn has_something_stored(
    db: &SqlitePool,
    skill: &SkillDefinition,
    user_id: &str,
) -> Result<bool> {
    for capability_id in skill.capability_manifests.keys() {
        let provider_id = format!("skill:{capability_id}");
        let stored = sqlx::query_scalar!(
            r#"SELECT (SELECT COUNT(*) FROM user_credentials WHERE user_id = ?1 AND capability_id = ?2)
                    + (SELECT COUNT(*) FROM sources WHERE user_id = ?1 AND provider_id = ?3) as "count!: i64""#,
            user_id,
            capability_id,
            provider_id
        )
        .fetch_one(db)
        .await?;
        if stored > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One person, and whether they have a skill.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub display_name: String,
    pub has: bool,
}

/// Who a skill is for.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct Audience {
    /// `everyone` or `chosen`.
    pub audience: String,
    /// Every person on this Selu, and whether they have the skill.
    pub people: Vec<Person>,
    /// Whether it can be restricted at all: the Selu's own abilities cannot.
    pub can_restrict: bool,
}

/// Who a skill is for, with every person on this Selu.
pub async fn audience_of(db: &SqlitePool, skill_id: &str) -> Result<Audience> {
    let access = Access::load(db).await?;
    let users = sqlx::query!(
        r#"SELECT id as "id!", display_name FROM users ORDER BY display_name COLLATE NOCASE, id"#
    )
    .fetch_all(db)
    .await?;
    Ok(Audience {
        audience: if access.is_restricted(skill_id) {
            CHOSEN
        } else {
            EVERYONE
        }
        .to_string(),
        people: users
            .into_iter()
            .map(|user| Person {
                has: access.allows(skill_id, &user.id),
                id: user.id,
                display_name: user.display_name,
            })
            .collect(),
        can_restrict: skill_id != SELU_ID,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("skill not found")]
    SkillNotFound,
    #[error("person not found")]
    PersonNotFound,
    /// The Selu's own abilities are everyone's.
    #[error("not a skill that can be restricted")]
    NotRestrictable,
    #[error("unknown audience")]
    UnknownAudience,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for AccessError {
    fn from(error: sqlx::Error) -> Self {
        Self::Other(error.into())
    }
}

/// Who gained and who lost a skill through one change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub given: Vec<String>,
    pub taken: Vec<String>,
}

pub async fn person_exists(db: &SqlitePool, user_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT 1 as "found!: i64" FROM users WHERE id = ?"#,
        user_id
    )
    .fetch_optional(db)
    .await?
    .is_some())
}

/// Whether a skill is installed here, set up or not.
pub async fn installed(db: &SqlitePool, skill_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT 1 as "found!: i64" FROM skills WHERE id = ?"#,
        skill_id
    )
    .fetch_optional(db)
    .await?
    .is_some())
}

async fn everybody(db: &SqlitePool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar!(r#"SELECT id as "id!" FROM users"#)
        .fetch_all(db)
        .await?)
}

async fn skill_exists(db: &SqlitePool, skill_id: &str) -> Result<bool, AccessError> {
    if skill_id == SELU_ID {
        return Err(AccessError::NotRestrictable);
    }
    let found = sqlx::query_scalar!(
        r#"SELECT is_bundled as "is_bundled!: i64" FROM skills WHERE id = ?"#,
        skill_id
    )
    .fetch_optional(db)
    .await?;
    match found {
        None => Err(AccessError::SkillNotFound),
        Some(bundled) if bundled != 0 => Err(AccessError::NotRestrictable),
        Some(_) => Ok(true),
    }
}

/// Say who a skill is for: everyone, or exactly these people. Returns who
/// gained and who lost it. Nothing of anyone's is deleted.
pub async fn set_audience(
    db: &SqlitePool,
    skill_id: &str,
    audience: &str,
    user_ids: &[String],
) -> Result<Change, AccessError> {
    skill_exists(db, skill_id).await?;
    if audience != EVERYONE && audience != CHOSEN {
        return Err(AccessError::UnknownAudience);
    }
    let users = everybody(db).await?;
    if audience == CHOSEN && user_ids.iter().any(|id| !users.contains(id)) {
        return Err(AccessError::PersonNotFound);
    }
    let before = Access::load(db).await?;

    let mut tx = db.begin().await?;
    sqlx::query!(
        "UPDATE skills SET audience = ? WHERE id = ?",
        audience,
        skill_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM skill_people WHERE skill_id = ?", skill_id)
        .execute(&mut *tx)
        .await?;
    if audience == CHOSEN {
        for user_id in user_ids {
            sqlx::query!(
                "INSERT OR IGNORE INTO skill_people (skill_id, user_id) VALUES (?, ?)",
                skill_id,
                user_id
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;

    let after = Access::load(db).await?;
    let mut change = Change::default();
    for user_id in users {
        match (
            before.allows(skill_id, &user_id),
            after.allows(skill_id, &user_id),
        ) {
            (false, true) => change.given.push(user_id),
            (true, false) => change.taken.push(user_id),
            _ => {}
        }
    }
    Ok(change)
}

/// Give one person a skill or take it from them. Taking a skill that is for
/// everyone from one person makes it a skill for chosen people: everyone
/// else who is here now keeps it.
pub async fn set_for_person(
    db: &SqlitePool,
    skill_id: &str,
    user_id: &str,
    has: bool,
) -> Result<Change, AccessError> {
    skill_exists(db, skill_id).await?;
    let users = everybody(db).await?;
    if !users.iter().any(|id| id == user_id) {
        return Err(AccessError::PersonNotFound);
    }
    let access = Access::load(db).await?;
    if access.allows(skill_id, user_id) == has {
        return Ok(Change::default());
    }
    if !access.is_restricted(skill_id) {
        // For everyone, and this person is to lose it.
        let others: Vec<String> = users.into_iter().filter(|id| id != user_id).collect();
        return set_audience(db, skill_id, CHOSEN, &others).await;
    }
    if has {
        sqlx::query!(
            "INSERT OR IGNORE INTO skill_people (skill_id, user_id) VALUES (?, ?)",
            skill_id,
            user_id
        )
        .execute(db)
        .await?;
        Ok(Change {
            given: vec![user_id.to_string()],
            taken: Vec::new(),
        })
    } else {
        sqlx::query!(
            "DELETE FROM skill_people WHERE skill_id = ? AND user_id = ?",
            skill_id,
            user_id
        )
        .execute(db)
        .await?;
        Ok(Change {
            given: Vec::new(),
            taken: vec![user_id.to_string()],
        })
    }
}

/// What stopped for one person when a skill was taken from them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stopped {
    /// Things the Selu watched through the skill.
    pub watches: i64,
    /// Questions that waited for the person's answer.
    pub questions: i64,
    /// Cards that were still in front of them.
    pub cards: i64,
}

/// Make everything follow a change of who has a skill, at once and not with
/// the next tick, and tell each person it concerns in "What I did".
///
/// For someone who lost the skill: what the Selu watched through it stops,
/// questions about its tools that waited for their answer are closed, and
/// cards it brought leave "For you". For someone who got it (back): what it
/// lets the Selu watch starts where they had connected it.
pub async fn follow(state: &AppState, skill: &SkillDefinition, change: &Change) -> Result<()> {
    if change.given.is_empty() && change.taken.is_empty() {
        return Ok(());
    }
    let db = &state.db;
    let capability_ids: Vec<String> = skill.capability_manifests.keys().cloned().collect();
    let now = Utc::now();
    let now_text = to_rfc3339_utc(now);

    let mut stopped: HashMap<String, Stopped> = HashMap::new();
    for user_id in &change.taken {
        let mut what = Stopped::default();
        for capability_id in &capability_ids {
            let provider_id = format!("skill:{capability_id}");
            what.watches += sqlx::query_scalar!(
                r#"SELECT COUNT(*) as "count!: i64" FROM sources
                   WHERE user_id = ? AND provider_id = ? AND enabled = 1 AND stopped_by_user = 0
                     AND declined_at IS NULL
                     AND NOT (mode = 'listen' AND json_extract(config_json, '$.instead_of') IS NOT NULL)"#,
                user_id,
                provider_id
            )
            .fetch_one(db)
            .await?;
            // A question about one of its tools can no longer be answered
            // with a yes that does anything: it runs out now.
            what.questions += i64::try_from(
                sqlx::query!(
                    "UPDATE approvals SET expires_at = ?
                     WHERE user_id = ? AND capability_id = ? AND status = 'pending'",
                    now_text,
                    user_id,
                    capability_id
                )
                .execute(db)
                .await?
                .rows_affected(),
            )
            .unwrap_or(0);
            // What it brought and is still in front of the person leaves
            // "For you": its buttons would lead nowhere.
            what.cards += i64::try_from(
                sqlx::query!(
                    r#"UPDATE cards SET expires_at = ?1
                       WHERE user_id = ?2 AND status IN ('pending', 'delivered', 'seen', 'opened', 'snoozed')
                         AND EXISTS (
                           SELECT 1 FROM json_each(cards.signal_ids) used
                           JOIN signals g ON g.id = used.value
                           JOIN sources s ON s.id = g.source_id
                           WHERE s.provider_id = ?3)"#,
                    now_text,
                    user_id,
                    provider_id
                )
                .execute(db)
                .await?
                .rows_affected(),
            )
            .unwrap_or(0);
        }
        stopped.insert(user_id.clone(), what);
    }

    // Watches stop and start with who has the skill.
    crate::providers::watch::reconcile(state).await?;
    for user_id in change.given.iter().chain(&change.taken) {
        let tz = crate::proactive::user_time_zone(db, user_id).await;
        crate::proactive::watching::refresh(db, user_id, tz, now).await?;
    }
    if let Err(error) = crate::providers::listen::supervise(state).await {
        tracing::error!("Could not follow a change of who has a skill: {error:#}");
    }
    // What the skill kept for someone who lost it is not kept for later:
    // its private store is removed now, after nothing listens on it any more.
    for user_id in &change.taken {
        crate::services::skills::forget_person(state, skill, user_id).await;
    }
    if !change.taken.is_empty() {
        if let Err(error) = crate::services::approvals::expire_due(state, now).await {
            tracing::error!(
                "Could not close the questions of a skill that was taken away: {error:#}"
            );
        }
        if let Err(error) = crate::services::cards::expire_due(state, now).await {
            tracing::error!("Could not close the cards of a skill that was taken away: {error:#}");
        }
    }

    for user_id in &change.taken {
        let language = crate::i18n::user_language(db, user_id).await;
        let name = skill.localized_name(&language);
        let (summary, why) = taken_wording(&name, &stopped[user_id], &language);
        crate::activity::record_or_log(
            state,
            user_id,
            &crate::activity::NewEntry {
                kind: "skill_taken",
                summary: &summary,
                why: Some(&why),
                ..Default::default()
            },
        )
        .await;
    }
    for user_id in &change.given {
        let language = crate::i18n::user_language(db, user_id).await;
        let name = skill.localized_name(&language);
        let had_it = has_something_stored(db, skill, user_id).await?;
        let (summary, why) = given_wording(&name, had_it, &language);
        crate::activity::record_or_log(
            state,
            user_id,
            &crate::activity::NewEntry {
                kind: "skill_given",
                summary: &summary,
                why: Some(&why),
                ..Default::default()
            },
        )
        .await;
    }
    Ok(())
}

fn counted(
    count: i64,
    one_en: &str,
    many_en: &str,
    one_de: &str,
    many_de: &str,
    german: bool,
) -> Option<String> {
    match (count, german) {
        (0, _) => None,
        (1, false) => Some(one_en.to_string()),
        (1, true) => Some(one_de.to_string()),
        (many, false) => Some(many_en.replace("{n}", &many.to_string())),
        (many, true) => Some(many_de.replace("{n}", &many.to_string())),
    }
}

/// What a person reads in "What I did" when a skill was taken from them.
pub fn taken_wording(name: &str, stopped: &Stopped, language: &str) -> (String, String) {
    let german = language.starts_with("de");
    let summary = if german {
        format!("„{name}“ gehört nicht mehr zu deinem Selu")
    } else {
        format!("“{name}” is no longer part of your Selu")
    };
    let parts: Vec<String> = [
        counted(
            stopped.watches,
            "I stopped watching one thing through it.",
            "I stopped watching {n} things through it.",
            "Ich achte darüber auf eine Sache nicht mehr.",
            "Ich achte darüber auf {n} Dinge nicht mehr.",
            german,
        ),
        counted(
            stopped.questions,
            "One question that was waiting for your answer is closed.",
            "{n} questions that were waiting for your answer are closed.",
            "Eine Frage, die auf deine Antwort gewartet hat, ist geschlossen.",
            "{n} Fragen, die auf deine Antwort gewartet haben, sind geschlossen.",
            german,
        ),
        counted(
            stopped.cards,
            "One thing it brought has left “For you”.",
            "{n} things it brought have left “For you”.",
            "Eine Sache, die davon kam, steht nicht mehr unter „Für dich“.",
            "{n} Dinge, die davon kamen, stehen nicht mehr unter „Für dich“.",
            german,
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut why = if german {
        "Wer sich um dieses Selu kümmert, hat geändert, wer diesen Skill hat.".to_string()
    } else {
        "The person who looks after this Selu changed who has this skill.".to_string()
    };
    for part in parts {
        why.push(' ');
        why.push_str(&part);
    }
    why.push(' ');
    why.push_str(if german {
        "Was du dafür eingetragen hast, bleibt gespeichert, falls du ihn wieder bekommst. Was du mir dazu aufgetragen hast, kann ich so lange nicht tun."
    } else {
        "What you entered for it is kept in case you get it back. Until then I can't do what you asked me to do with it."
    });
    (summary, why)
}

/// What a person reads in "What I did" when they were given a skill.
pub fn given_wording(name: &str, had_it: bool, language: &str) -> (String, String) {
    let german = language.starts_with("de");
    let summary = match (german, had_it) {
        (true, true) => format!("„{name}“ gehört wieder zu deinem Selu"),
        (true, false) => format!("„{name}“ gehört jetzt zu deinem Selu"),
        (false, true) => format!("“{name}” is part of your Selu again"),
        (false, false) => format!("“{name}” is now part of your Selu"),
    };
    let why = match (german, had_it) {
        (true, true) => {
            "Wer sich um dieses Selu kümmert, hat ihn dir wieder gegeben. Was du dafür eingetragen hattest, ist noch da."
        }
        (true, false) => {
            "Wer sich um dieses Selu kümmert, hat ihn dir gegeben. Unter „Was ich kann“ siehst du, ob er etwas von dir braucht."
        }
        (false, true) => {
            "The person who looks after this Selu gave it back to you. What you had entered for it is still there."
        }
        (false, false) => {
            "The person who looks after this Selu gave it to you. Under “What I can do” you can see whether it needs anything from you."
        }
    };
    (summary, why.to_string())
}

/// The skill definition of an installed skill, loaded or not: one that is
/// still waiting for its set-up is read from its package.
pub async fn definition(state: &AppState, skill_id: &str) -> Option<Arc<SkillDefinition>> {
    if let Some(skill) = state.skills.load().get(skill_id).cloned() {
        return Some(skill);
    }
    let path = std::path::Path::new(&state.config.installed_agents_dir).join(skill_id);
    crate::agents::capability_keys::load(&state.db, skill_id, &path)
        .await
        .ok()
        .map(Arc::new)
}
