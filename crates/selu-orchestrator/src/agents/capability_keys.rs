//! One key for every capability of every installed skill.
//!
//! A skill package names its capabilities itself (`id` in `manifest.yaml`),
//! and anyone can publish a package, so two installed skills can have picked
//! the same name: two mail skills for two kinds of mailbox that both call
//! theirs `inbox`. Everything core keeps for a capability is kept under one
//! string — which tools may run, what people entered for it, its private
//! store, what it watches, its containers, the names of its tools in front of
//! the model. With the package's own name as that string, two such skills
//! read and wrote each other's.
//!
//! So the string is not the package's name but a key this Selu gives out
//! (`skill_capabilities`), and no two skills have the same one:
//!
//! * the skill that had a name first keeps it as its key, so nothing stored
//!   changes for it;
//! * a skill that comes with a name that is taken gets a key of its own
//!   (`inbox-2`);
//! * a skill keeps its keys for as long as it is installed, whatever else is
//!   installed or removed, and gives them up when it is removed.
//!
//! A loaded [`SkillDefinition`] carries its capabilities under their keys
//! ([`apply`]): `CapabilityManifest::id` is the key, and the rest of core
//! never sees the package's own name except where it reads the package
//! (translations, the manifest on disk) — see
//! `CapabilityManifest::declared_id`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use sqlx::{Row, SqliteConnection, SqlitePool};
use tracing::{info, warn};

use crate::agents::loader::{self, SkillDefinition};
use crate::capabilities::manifest::{CapabilityManifest, CredentialScope};
use crate::permissions::tool_policy::BUILTIN_CAPABILITY_ID;

/// The keys of one skill: the name its package gives a capability → the key
/// it is stored under.
pub type Keys = HashMap<String, String>;

/// A capability as a package declares it: its own name for it, and the
/// names it says it had in earlier versions of the package (`formerly`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub id: String,
    pub formerly: Vec<String>,
}

impl Declared {
    pub fn of(manifests: &HashMap<String, CapabilityManifest>) -> Vec<Declared> {
        let mut declared: Vec<Declared> = manifests
            .values()
            .map(|manifest| Declared {
                id: manifest.declared_id().to_string(),
                formerly: manifest.formerly.clone(),
            })
            .collect();
        declared.sort_by(|a, b| a.id.cmp(&b.id));
        declared
    }
}

/// What a package gets when it is installed or replaces the one before it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Every capability the package declares, with its key.
    pub keys: Keys,
    /// Keys the skill held for capabilities the package no longer has. What
    /// is stored under them goes when the plan is stored.
    pub released: Vec<String>,
}

/// The keys a skill holds.
pub async fn of_skill(db: &SqlitePool, skill_id: &str) -> Result<Keys> {
    let mut conn = db.acquire().await?;
    keys_in(&mut conn, skill_id).await
}

async fn keys_in(conn: &mut SqliteConnection, skill_id: &str) -> Result<Keys> {
    let rows = sqlx::query!(
        "SELECT declared_id, key FROM skill_capabilities WHERE skill_id = ?",
        skill_id
    )
    .fetch_all(&mut *conn)
    .await
    .context("Could not read the capability keys of a skill")?;
    Ok(rows
        .into_iter()
        .map(|row| (row.declared_id, row.key))
        .collect())
}

/// The keys that are not free for a skill: the ones other skills hold, and
/// the name core keeps its own tools under.
async fn taken_by_others(conn: &mut SqliteConnection, skill_id: &str) -> Result<HashSet<String>> {
    let mut taken: HashSet<String> = sqlx::query_scalar!(
        "SELECT key FROM skill_capabilities WHERE skill_id <> ?",
        skill_id
    )
    .fetch_all(&mut *conn)
    .await
    .context("Could not read the capability keys of the other skills")?
    .into_iter()
    .collect();
    taken.insert(BUILTIN_CAPABILITY_ID.to_string());
    Ok(taken)
}

/// A free key for a name that is taken: the name with the lowest number
/// from 2 that nobody holds.
fn free_key(declared_id: &str, taken: &HashSet<String>) -> String {
    // A key is the first half of a tool's name in front of the model
    // (`<key>__<tool>`), so it never carries the separator itself.
    let base = declared_id.replace("__", "-");
    let base = base.trim_matches(|c| c == '_' || c == '-');
    let base = if base.is_empty() { "capability" } else { base };
    if !taken.contains(base) {
        return base.to_string();
    }
    // With its number the key stays as short as a name may be (48).
    let base: String = base.chars().take(44).collect();
    (2u32..)
        .map(|number| format!("{base}-{number}"))
        .find(|candidate| !taken.contains(candidate))
        .expect("there is always a free number")
}

/// Give every declared capability its key, from what the skill holds
/// already and what others hold.
///
/// A capability the skill already holds a key for keeps it. A capability
/// that only changed its name — its manifest says what it was called
/// before (`formerly`), the skill holds a key for that name and the package
/// no longer uses it — keeps the key it had, so that nothing a person set
/// up for it is lost by the rename. A name that is new and free is its own
/// key. A name that is new and taken gets a key of its own.
fn plan_with(held: &Keys, taken: &HashSet<String>, declared: &[Declared]) -> Plan {
    let mut plan = Plan::default();
    let mut taken = taken.clone();
    let names: HashSet<&str> = declared.iter().map(|d| d.id.as_str()).collect();

    for capability in declared {
        if let Some(key) = held.get(&capability.id) {
            plan.keys.insert(capability.id.clone(), key.clone());
            taken.insert(key.clone());
        }
    }
    for capability in declared {
        if plan.keys.contains_key(&capability.id) {
            continue;
        }
        let carried = capability
            .formerly
            .iter()
            .filter(|former| !names.contains(former.as_str()))
            .filter_map(|former| held.get(former))
            .find(|key| !plan.keys.values().any(|kept| &kept == key));
        if let Some(key) = carried {
            plan.keys.insert(capability.id.clone(), key.clone());
            taken.insert(key.clone());
        }
    }
    for capability in declared {
        if plan.keys.contains_key(&capability.id) {
            continue;
        }
        let key = free_key(&capability.id, &taken);
        taken.insert(key.clone());
        plan.keys.insert(capability.id.clone(), key);
    }

    let kept: HashSet<&String> = plan.keys.values().collect();
    plan.released = held
        .values()
        .filter(|key| !kept.contains(key))
        .cloned()
        .collect();
    plan.released.sort();
    plan
}

/// The keys a package gets as this skill, without storing anything: for a
/// package that is still being checked, new or to replace the installed one.
pub async fn plan(db: &SqlitePool, skill_id: &str, declared: &[Declared]) -> Result<Plan> {
    let mut conn = db.acquire().await?;
    let held = keys_in(&mut conn, skill_id).await?;
    let taken = taken_by_others(&mut conn, skill_id).await?;
    Ok(plan_with(&held, &taken, declared))
}

/// Store a plan: the skill holds exactly these keys from here on. What was
/// stored under a key it gave up is removed.
pub async fn store(conn: &mut SqliteConnection, skill_id: &str, plan: &Plan) -> Result<()> {
    sqlx::query!(
        "DELETE FROM skill_capabilities WHERE skill_id = ?",
        skill_id
    )
    .execute(&mut *conn)
    .await
    .context("Could not replace the capability keys of a skill")?;
    for (declared_id, key) in &plan.keys {
        sqlx::query!(
            "INSERT INTO skill_capabilities (skill_id, declared_id, key) VALUES (?, ?, ?)",
            skill_id,
            declared_id,
            key
        )
        .execute(&mut *conn)
        .await
        .with_context(|| format!("Could not store the capability key '{key}'"))?;
    }
    for key in &plan.released {
        forget_stored(conn, key).await?;
    }
    Ok(())
}

/// Give up every key of a skill that is being removed, with what is stored
/// under them. Returns the keys.
pub async fn release_all(conn: &mut SqliteConnection, skill_id: &str) -> Result<Vec<String>> {
    let keys: Vec<String> = sqlx::query_scalar!(
        "SELECT key FROM skill_capabilities WHERE skill_id = ?",
        skill_id
    )
    .fetch_all(&mut *conn)
    .await
    .context("Could not read the capability keys of the skill to remove")?;
    for key in &keys {
        forget_stored(conn, key).await?;
    }
    sqlx::query!(
        "DELETE FROM skill_capabilities WHERE skill_id = ?",
        skill_id
    )
    .execute(&mut *conn)
    .await
    .context("Could not give up the capability keys of a skill")?;
    Ok(keys)
}

/// Whatever is stored under a capability's key goes with the capability:
/// tool policies, what people and the administrator entered, the network
/// log, what people allowed for single recipients. Every person's private
/// store of it is removed by the reaper's next round; nothing can use one
/// from here on.
async fn forget_stored(conn: &mut SqliteConnection, key: &str) -> Result<()> {
    for statement in [
        "DELETE FROM tool_policies WHERE capability_id = ?",
        "DELETE FROM global_tool_policies WHERE capability_id = ?",
        "DELETE FROM system_credentials WHERE capability_id = ?",
        "DELETE FROM user_credentials WHERE capability_id = ?",
        "DELETE FROM egress_log WHERE capability_id = ?",
        "UPDATE skill_stores SET status = 'wiping' WHERE capability_id = ?",
        "DELETE FROM skill_connections WHERE capability_id = ?",
        "DELETE FROM recipient_trust WHERE capability_id = ?",
        "DELETE FROM trust_offers WHERE capability_id = ?",
    ] {
        sqlx::query(statement)
            .bind(key)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("Failed to remove what a capability stored: {statement}"))?;
    }
    Ok(())
}

/// The keys of an installed skill for the package it has on disk, stored.
/// A capability that has none yet gets one now.
pub async fn ensure(db: &SqlitePool, skill_id: &str, declared: &[Declared]) -> Result<Keys> {
    let mut tx = db.begin().await?;
    let keys = ensure_in(&mut tx, skill_id, declared).await?;
    tx.commit().await?;
    Ok(keys)
}

async fn ensure_in(
    conn: &mut SqliteConnection,
    skill_id: &str,
    declared: &[Declared],
) -> Result<Keys> {
    let mut keys = keys_in(conn, skill_id).await?;
    if declared.iter().all(|d| keys.contains_key(&d.id)) {
        return Ok(keys);
    }
    let mut taken = taken_by_others(conn, skill_id).await?;
    taken.extend(keys.values().cloned());
    for capability in declared {
        if keys.contains_key(&capability.id) {
            continue;
        }
        let key = free_key(&capability.id, &taken);
        sqlx::query!(
            "INSERT INTO skill_capabilities (skill_id, declared_id, key) VALUES (?, ?, ?)",
            skill_id,
            capability.id,
            key
        )
        .execute(&mut *conn)
        .await
        .with_context(|| format!("Could not store the capability key '{key}'"))?;
        taken.insert(key.clone());
        keys.insert(capability.id.clone(), key);
    }
    Ok(keys)
}

/// Whether a character can be part of a capability's name.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Rewrite the tool names a package's own text uses (`<name>__<tool>`) to
/// the names the tools have in front of the model (`<key>__<tool>`).
fn retarget(text: &str, renamed: &[(&str, &str)]) -> String {
    if renamed.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous: Option<char> = None;
    'scan: while let Some(c) = rest.chars().next() {
        if previous.is_none_or(|p| !is_name_char(p)) {
            for (declared, key) in renamed {
                let Some(after) = rest
                    .strip_prefix(declared)
                    .and_then(|after| after.strip_prefix("__"))
                else {
                    continue;
                };
                // `inbox__` only names a tool when a tool's name follows.
                if !after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    continue;
                }
                out.push_str(key);
                out.push_str("__");
                previous = Some('_');
                rest = after;
                continue 'scan;
            }
        }
        out.push(c);
        previous = Some(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Put one manifest under its key.
pub fn apply_to_manifest(manifest: &mut CapabilityManifest, key: &str) {
    let declared = manifest.declared_id().to_string();
    if declared != key {
        let renamed = [(declared.as_str(), key)];
        manifest.prompt = retarget(&manifest.prompt, &renamed);
        for prompt in manifest.localized_prompts.values_mut() {
            *prompt = retarget(prompt, &renamed);
        }
    }
    manifest.declared_id = declared;
    manifest.id = key.to_string();
}

/// Put a package's capabilities under their keys: the manifests, the tool
/// names in the package's own instructions, and where its set-up steps
/// store what the administrator enters. A capability without a key is left
/// out: nothing may be stored under a name that can be another skill's.
pub fn apply(skill: &mut SkillDefinition, keys: &Keys) {
    let renamed: Vec<(&str, &str)> = {
        let mut renamed: Vec<(&str, &str)> = keys
            .iter()
            .filter(|(declared, key)| declared != key)
            .map(|(declared, key)| (declared.as_str(), key.as_str()))
            .collect();
        // The longest name first: of two names that begin alike, the whole one.
        renamed.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)));
        renamed
    };

    let manifests = std::mem::take(&mut skill.capability_manifests);
    for (_, mut manifest) in manifests {
        let declared = manifest.declared_id().to_string();
        let Some(key) = keys.get(&declared) else {
            warn!(
                skill = %skill.id,
                capability = %declared,
                "A capability has no key and is left out"
            );
            continue;
        };
        manifest.declared_id = declared;
        manifest.id = key.clone();
        manifest.prompt = retarget(&manifest.prompt, &renamed);
        for prompt in manifest.localized_prompts.values_mut() {
            *prompt = retarget(prompt, &renamed);
        }
        skill.capability_manifests.insert(key.clone(), manifest);
    }

    skill.system_prompt = retarget(&skill.system_prompt, &renamed);
    for prompt in skill.localized_system_prompts.values_mut() {
        *prompt = retarget(prompt, &renamed);
    }
    for step in &mut skill.install_steps {
        if let Some(target) = &mut step.store_as {
            if let Some(key) = keys.get(&target.capability_id) {
                target.capability_id = key.clone();
            }
        }
    }
    for capability in &mut skill.capabilities {
        if let Some(key) = keys.get(&capability.id) {
            capability.id = key.clone();
        }
    }
}

/// Load the package of an installed skill with its capabilities under
/// their keys. Only a skill that is installed has keys: a folder that is
/// merely there is not loaded.
pub async fn load(db: &SqlitePool, skill_id: &str, dir: &Path) -> Result<SkillDefinition> {
    let installed = sqlx::query_scalar!(
        r#"SELECT 1 as "found!: i64" FROM skills WHERE id = ? AND is_bundled = 0"#,
        skill_id
    )
    .fetch_optional(db)
    .await?
    .is_some();
    if !installed {
        anyhow::bail!("Skill '{skill_id}' is not installed");
    }
    let mut skill = loader::load_one(dir).await?;
    if skill.id != skill_id {
        warn!(
            db_id = %skill_id,
            yaml_id = %skill.id,
            "agent.yaml id differs from DB id — using DB id"
        );
        skill.id = skill_id.to_string();
    }
    let keys = ensure(db, skill_id, &Declared::of(&skill.capability_manifests)).await?;
    apply(&mut skill, &keys);
    Ok(skill)
}

// ── Skills that were installed before there were keys ───────────────────────

/// What a skill was given of what had been stored under a name it shared
/// with another skill, or under a name its capability had before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Split {
    pub skill_id: String,
    /// The name everything was stored under.
    pub from: String,
    /// The key the skill has now.
    pub key: String,
    /// The skill that keeps the name as its key, if one does.
    pub keeps: Option<String>,
    pub credentials_moved: u64,
    pub credentials_copied: u64,
    pub policies_moved: u64,
    pub policies_copied: u64,
    /// Links to an account and watches that went with the people they are for.
    pub people_moved: u64,
}

/// Give every installed skill its keys, in the order the skills were
/// installed, and — for skills from before there were keys — give each
/// what is its own of what is stored under a name it shared with another
/// skill, or under the name its capability had before it was renamed.
///
/// Runs when Selu starts, before any skill is loaded. It changes nothing for
/// a skill that holds its keys already, so it does its work once. All of it
/// happens or none of it: a start that fails half-way leaves everything as
/// it was, for the next start to do.
pub async fn settle(db: &SqlitePool, installed_dir: &str) -> Result<Vec<Split>> {
    let mut tx = db.begin().await?;
    let splits = settle_in(&mut tx, installed_dir).await?;
    tx.commit().await?;
    Ok(splits)
}

async fn settle_in(db: &mut SqliteConnection, installed_dir: &str) -> Result<Vec<Split>> {
    let skills: Vec<String> = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM skills WHERE is_bundled = 0 ORDER BY installed_at, rowid"#
    )
    .fetch_all(&mut *db)
    .await
    .context("Could not list the installed skills")?;

    // First every skill gets its keys, so that it is known who has which
    // name before anything stored is told apart.
    let mut packages: Vec<(String, SkillDefinition, Keys)> = Vec::new();
    for skill_id in skills {
        let dir = Path::new(installed_dir).join(&skill_id);
        let package = match loader::load_one(&dir).await {
            Ok(package) => package,
            Err(error) => {
                warn!(skill = %skill_id, "Could not read an installed skill to give it its keys: {error:#}");
                continue;
            }
        };
        let held = keys_in(db, &skill_id).await?;
        ensure_in(db, &skill_id, &Declared::of(&package.capability_manifests)).await?;
        packages.push((skill_id, package, held));
    }

    let mut splits = Vec::new();
    for (skill_id, package, held) in &packages {
        let keys = keys_in(db, skill_id).await?;
        let declared = Declared::of(&package.capability_manifests);
        let names: HashSet<&str> = declared.iter().map(|d| d.id.as_str()).collect();
        for capability in &declared {
            if held.contains_key(&capability.id) {
                continue;
            }
            let key = &keys[&capability.id];
            let mine = &package.capability_manifests[&capability.id];
            // Where things of this capability can be: under its own name
            // when that is not its key, and under a name it had before.
            let mut places: Vec<&str> = Vec::new();
            if key != &capability.id {
                places.push(&capability.id);
            }
            for former in &capability.formerly {
                if !names.contains(former.as_str()) && former != key {
                    places.push(former);
                }
            }
            for from in places {
                // What core keeps under its own name is never a skill's.
                if from == BUILTIN_CAPABILITY_ID {
                    continue;
                }
                let keeper = holder_of(db, from).await?;
                let theirs = keeper.as_ref().and_then(|keeper| {
                    packages
                        .iter()
                        .find(|(id, _, _)| id == keeper)
                        .and_then(|(_, package, _)| {
                            package
                                .capability_manifests
                                .values()
                                .find(|manifest| manifest.declared_id() == from)
                        })
                });
                if keeper.is_some() && theirs.is_none() {
                    // The skill that has the name cannot be read, or has it
                    // for a capability it calls something else: nothing can
                    // be told apart, so nothing is touched.
                    continue;
                }
                let split =
                    split_stored(db, skill_id, keeper.as_deref(), mine, theirs, from, key).await?;
                info!(
                    skill = %split.skill_id,
                    from = %split.from,
                    key = %split.key,
                    keeps = ?split.keeps,
                    credentials_moved = split.credentials_moved,
                    credentials_copied = split.credentials_copied,
                    policies_moved = split.policies_moved,
                    policies_copied = split.policies_copied,
                    people_moved = split.people_moved,
                    "A skill was given what is its own of what was stored under a shared or former name"
                );
                splits.push(split);
            }
        }
    }
    Ok(splits)
}

/// Put a skill back in use that was only waiting to be set up because what
/// had been set up for it was stored under another name: an older Selu
/// switches a skill off when its package renames a capability, since it
/// finds no settings under the new name. `given` is what [`settle`] just
/// handed out. A skill that still misses something stays as it is, and a
/// skill that cannot be looked at is left for its administrator.
pub async fn resume(
    db: &SqlitePool,
    credentials: &crate::permissions::CredentialStore,
    installed_dir: &str,
    given: &[Split],
) -> Vec<String> {
    let mut resumed: Vec<String> = Vec::new();
    for split in given {
        if resumed.contains(&split.skill_id) {
            continue;
        }
        let outcome: Result<bool> = async {
            let waiting = sqlx::query_scalar!(
                r#"SELECT 1 as "one!: i64" FROM skills
                   WHERE id = ? AND is_bundled = 0 AND setup_complete = 0"#,
                split.skill_id
            )
            .fetch_optional(db)
            .await?
            .is_some();
            if !waiting {
                return Ok(false);
            }
            let dir = Path::new(installed_dir).join(&split.skill_id);
            let skill = load(db, &split.skill_id, &dir).await?;
            if crate::agents::marketplace::agent_requires_setup(
                db,
                credentials,
                &split.skill_id,
                &skill,
            )
            .await?
            {
                return Ok(false);
            }
            sqlx::query!(
                "UPDATE skills SET setup_complete = 1 WHERE id = ? AND setup_complete = 0",
                split.skill_id
            )
            .execute(db)
            .await?;
            Ok(true)
        }
        .await;
        match outcome {
            Ok(true) => {
                info!(skill = %split.skill_id, "A skill is in use again: what was set up for it is under its own key now");
                resumed.push(split.skill_id.clone());
            }
            Ok(false) => {}
            Err(error) => {
                warn!(skill = %split.skill_id, "Could not tell whether a skill is set up again: {error:#}");
            }
        }
    }
    resumed
}

/// The skill that holds a key.
async fn holder_of(db: &mut SqliteConnection, key: &str) -> Result<Option<String>> {
    Ok(
        sqlx::query_scalar!("SELECT skill_id FROM skill_capabilities WHERE key = ?", key)
            .fetch_optional(&mut *db)
            .await?,
    )
}

/// The names of what a capability asks for, per scope.
fn credential_names(
    manifest: Option<&CapabilityManifest>,
    scope: CredentialScope,
) -> HashSet<&str> {
    manifest
        .into_iter()
        .flat_map(|manifest| &manifest.credentials)
        .filter(|credential| credential.scope == scope)
        .map(|credential| credential.name.as_str())
        .collect()
}

/// Move rows to another capability key. A row that is there already stays
/// as it is — it is the newer one — and the old one is removed.
async fn move_rows(
    conn: &mut SqliteConnection,
    table: &str,
    filter: &str,
    from: &str,
    key: &str,
    binds: &[&str],
) -> Result<u64> {
    let update = format!(
        "UPDATE OR IGNORE {table} SET capability_id = ?1 WHERE capability_id = ?2 {filter}"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(key)
        .bind(from);
    for bind in binds {
        query = query.bind(*bind);
    }
    let moved = query.execute(&mut *conn).await?.rows_affected();
    let delete = format!("DELETE FROM {table} WHERE capability_id = ?2 AND ?1 = ?1 {filter}");
    let mut query = sqlx::query(sqlx::AssertSqlSafe(delete))
        .bind(key)
        .bind(from);
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&mut *conn).await?;
    Ok(moved)
}

/// Move what is kept once per person under a capability name to another key:
/// the link to their account, whom they let the skill write to, a question
/// that waits for their answer, and what is watched for them. For one person,
/// or for everyone. Returns how many links and watches moved.
async fn move_of_people(
    conn: &mut SqliteConnection,
    mine: &CapabilityManifest,
    user_id: Option<&str>,
    from: &str,
    key: &str,
) -> Result<u64> {
    let (filter, binds): (&str, Vec<&str>) = match user_id {
        Some(user_id) => ("AND user_id = ?3", vec![user_id]),
        None => ("", Vec::new()),
    };
    let mut moved = move_rows(&mut *conn, "skill_connections", filter, from, key, &binds).await?;
    for table in ["recipient_trust", "trust_offers"] {
        move_rows(&mut *conn, table, filter, from, key, &binds).await?;
    }

    // A question that waits is answered for the tool as it is called now.
    let prefix = format!("{from}__");
    sqlx::query(
        "UPDATE approvals
         SET capability_id = ?1, call_name = ?1 || substr(call_name, length(?2) + 1)
         WHERE capability_id = ?2 AND status = 'pending'
           AND substr(call_name, 1, length(?3)) = ?3
           AND (?4 IS NULL OR user_id = ?4)",
    )
    .bind(key)
    .bind(from)
    .bind(&prefix)
    .bind(user_id)
    .execute(&mut *conn)
    .await?;

    // What is watched hangs on what the skill declared. That is stored again
    // from the package when the skills are loaded; until then a copy holds
    // the place, marked as never read so that it is.
    if mine.proactivity.is_some() {
        let old = format!("skill:{from}");
        let new = format!("skill:{key}");
        sqlx::query(
            "INSERT OR IGNORE INTO providers
                (id, origin, contract, declaration_json, declaration_hash, status,
                 problems_json, updated_at)
             SELECT ?1, origin, contract, declaration_json, '', status, problems_json,
                    updated_at
             FROM providers WHERE id = ?2",
        )
        .bind(&new)
        .bind(&old)
        .execute(&mut *conn)
        .await?;
        moved += sqlx::query(
            "UPDATE OR IGNORE sources SET provider_id = ?1
             WHERE provider_id = ?2 AND (?3 IS NULL OR user_id = ?3)
               AND EXISTS (SELECT 1 FROM providers WHERE id = ?1)",
        )
        .bind(&new)
        .bind(&old)
        .bind(user_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(moved)
}

/// Give a skill, under its own key `key`, what is its own of what is stored
/// under the name `from`. `mine` is its capability; `theirs` is the
/// capability of the skill `keeper` that has `from` as its key, when there
/// is one.
///
/// When no skill has the name any more, everything under it is this
/// skill's and moves. When another skill has it:
///
/// * What only this skill asks for (a field the other one does not have) is
///   this skill's: it moves.
/// * A field both ask for cannot be told apart by its name. For a person who
///   entered something only this skill asks for, and nothing only the other
///   one asks for, it is this skill's and moves; for a person who entered
///   both, each skill gets it. For everyone else it stays where it is.
/// * Tool settings applied to both skills, so this skill gets a copy of
///   each one that is about a tool it has; a tool only it has moves.
/// * What is stored per skill already (tools found at runtime, a person's
///   network settings) follows the skill.
/// * What is kept once per person (the link to their account, what is
///   watched for them, whom they let it write to, a question that waits for
///   their answer) follows what they entered: it moves for a person all of
///   whose fields moved, and stays for everyone else. A person who uses
///   both skills keeps it with the skill that keeps the name, and the other
///   skill is linked for them too.
///
/// A skill's own store stays where it is. Something this skill already has
/// under its own key is never overwritten.
async fn split_stored(
    tx: &mut SqliteConnection,
    skill_id: &str,
    keeper: Option<&str>,
    mine: &CapabilityManifest,
    theirs: Option<&CapabilityManifest>,
    from: &str,
    key: &str,
) -> Result<Split> {
    let mut split = Split {
        skill_id: skill_id.to_string(),
        from: from.to_string(),
        key: key.to_string(),
        keeps: keeper.map(str::to_string),
        ..Split::default()
    };

    // ── What people entered ────────────────────────────────────────────────
    let my_user = credential_names(Some(mine), CredentialScope::User);
    let their_user = credential_names(theirs, CredentialScope::User);
    let rows = sqlx::query(
        "SELECT user_id, credential_name FROM user_credentials WHERE capability_id = ?",
    )
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    let mut entered: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        entered
            .entry(row.get("user_id"))
            .or_default()
            .push(row.get("credential_name"));
    }
    // People all of whose fields moved, and people who use both skills.
    let mut only_here: Vec<&str> = Vec::new();
    let mut in_both: Vec<&str> = Vec::new();
    for (user_id, names) in &entered {
        let is_mine = |name: &str| keeper.is_none() || my_user.contains(name);
        let only_mine = names
            .iter()
            .any(|n| is_mine(n) && !their_user.contains(n.as_str()));
        if !only_mine {
            continue;
        }
        let only_theirs = names
            .iter()
            .any(|n| their_user.contains(n.as_str()) && !my_user.contains(n.as_str()));
        if only_theirs {
            in_both.push(user_id);
        } else {
            only_here.push(user_id);
        }
        for credential in names {
            if !is_mine(credential) {
                continue;
            }
            let shared = their_user.contains(credential.as_str());
            if shared && only_theirs {
                split.credentials_copied += sqlx::query(
                    "INSERT OR IGNORE INTO user_credentials
                        (id, user_id, capability_id, credential_name, encrypted_value,
                         expires_at, created_at)
                     SELECT lower(hex(randomblob(16))), user_id, ?, credential_name,
                            encrypted_value, expires_at, created_at
                     FROM user_credentials
                     WHERE user_id = ? AND capability_id = ? AND credential_name = ?",
                )
                .bind(key)
                .bind(user_id)
                .bind(from)
                .bind(credential)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            } else {
                split.credentials_moved += move_rows(
                    &mut *tx,
                    "user_credentials",
                    "AND user_id = ?3 AND credential_name = ?4",
                    from,
                    key,
                    &[user_id, credential],
                )
                .await?;
            }
        }
    }

    // ── What the administrator entered for everyone ────────────────────────
    let my_system = credential_names(Some(mine), CredentialScope::System);
    let their_system = credential_names(theirs, CredentialScope::System);
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT credential_name FROM system_credentials WHERE capability_id = ?",
    )
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    let is_mine = |name: &str| keeper.is_none() || my_system.contains(name);
    let only_mine = stored
        .iter()
        .any(|n| is_mine(n) && !their_system.contains(n.as_str()));
    let only_theirs = stored
        .iter()
        .any(|n| their_system.contains(n.as_str()) && !my_system.contains(n.as_str()));
    if only_mine {
        for credential in &stored {
            if !is_mine(credential) {
                continue;
            }
            let shared = their_system.contains(credential.as_str());
            if shared && only_theirs {
                split.credentials_copied += sqlx::query(
                    "INSERT OR IGNORE INTO system_credentials
                        (id, capability_id, credential_name, encrypted_value, created_at)
                     SELECT lower(hex(randomblob(16))), ?, credential_name, encrypted_value,
                            created_at
                     FROM system_credentials WHERE capability_id = ? AND credential_name = ?",
                )
                .bind(key)
                .bind(from)
                .bind(credential)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            } else {
                split.credentials_moved += move_rows(
                    &mut *tx,
                    "system_credentials",
                    "AND credential_name = ?3",
                    from,
                    key,
                    &[credential],
                )
                .await?;
            }
        }
    }

    // ── Tools found at runtime and network settings: stored per skill ──────
    for table in [
        "discovered_tools",
        "tool_discovery_state",
        "user_network_access_policies",
        "user_network_host_policies",
    ] {
        move_rows(&mut *tx, table, "AND agent_id = ?3", from, key, &[skill_id]).await?;
    }

    // ── Which tools may run ────────────────────────────────────────────────
    let Some(keeper) = keeper else {
        // Nobody else has the name: everything under it is this skill's.
        for table in ["global_tool_policies", "tool_policies"] {
            split.policies_moved += move_rows(&mut *tx, table, "", from, key, &[]).await?;
        }
        split.people_moved += move_of_people(&mut *tx, mine, None, from, key).await?;
        return Ok(split);
    };
    for user_id in only_here {
        split.people_moved += move_of_people(&mut *tx, mine, Some(user_id), from, key).await?;
    }
    for user_id in in_both {
        sqlx::query(
            "INSERT OR IGNORE INTO skill_connections
                (user_id, capability_id, state, account, reason, reason_text, until,
                 connected_at, changed_at)
             SELECT user_id, ?, state, account, reason, reason_text, until, connected_at,
                    changed_at
             FROM skill_connections WHERE user_id = ? AND capability_id = ?",
        )
        .bind(key)
        .bind(user_id)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    }
    let mut my_tools: HashSet<String> = mine.tools.iter().map(|t| t.name.clone()).collect();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT tool_name FROM discovered_tools WHERE agent_id = ? AND capability_id = ?",
    )
    .bind(skill_id)
    .bind(key)
    .fetch_all(&mut *tx)
    .await?;
    my_tools.extend(found);
    let mut their_tools: HashSet<String> = theirs
        .into_iter()
        .flat_map(|manifest| &manifest.tools)
        .map(|t| t.name.clone())
        .collect();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT tool_name FROM discovered_tools WHERE agent_id = ? AND capability_id = ?",
    )
    .bind(keeper)
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    their_tools.extend(found);
    for tool in &my_tools {
        if their_tools.contains(tool) {
            split.policies_copied += sqlx::query(
                "INSERT OR IGNORE INTO global_tool_policies
                    (id, capability_id, tool_name, policy, created_at, updated_at, chosen)
                 SELECT lower(hex(randomblob(16))), ?, tool_name, policy, created_at,
                        updated_at, chosen
                 FROM global_tool_policies WHERE capability_id = ? AND tool_name = ?",
            )
            .bind(key)
            .bind(from)
            .bind(tool)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            split.policies_copied += sqlx::query(
                "INSERT OR IGNORE INTO tool_policies
                    (id, user_id, capability_id, tool_name, policy, created_at, updated_at)
                 SELECT lower(hex(randomblob(16))), user_id, ?, tool_name, policy, created_at,
                        updated_at
                 FROM tool_policies WHERE capability_id = ? AND tool_name = ?",
            )
            .bind(key)
            .bind(from)
            .bind(tool)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        } else {
            for table in ["global_tool_policies", "tool_policies"] {
                split.policies_moved +=
                    move_rows(&mut *tx, table, "AND tool_name = ?3", from, key, &[tool]).await?;
            }
        }
    }

    Ok(split)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(names: &[&str]) -> Vec<Declared> {
        names
            .iter()
            .map(|id| Declared {
                id: id.to_string(),
                formerly: Vec::new(),
            })
            .collect()
    }

    fn renamed(id: &str, formerly: &[&str]) -> Declared {
        Declared {
            id: id.to_string(),
            formerly: formerly.iter().map(|name| name.to_string()).collect(),
        }
    }

    fn keys(pairs: &[(&str, &str)]) -> Keys {
        pairs
            .iter()
            .map(|(declared, key)| (declared.to_string(), key.to_string()))
            .collect()
    }

    fn taken(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_free_name_is_its_own_key_and_a_taken_one_gets_a_number() {
        let plan = plan_with(
            &Keys::new(),
            &taken(&["inbox"]),
            &declared(&["inbox", "notes"]),
        );
        assert_eq!(plan.keys, keys(&[("inbox", "inbox-2"), ("notes", "notes")]));
        assert!(plan.released.is_empty());

        let plan = plan_with(
            &Keys::new(),
            &taken(&["inbox", "inbox-2", "inbox-3"]),
            &declared(&["inbox"]),
        );
        assert_eq!(plan.keys, keys(&[("inbox", "inbox-4")]));
    }

    #[test]
    fn a_skill_keeps_its_keys_whatever_became_free_since() {
        // `inbox` is free now (the skill that had it was removed): the skill
        // that holds `inbox-2` stays where its things are stored.
        let plan = plan_with(
            &keys(&[("inbox", "inbox-2")]),
            &taken(&[]),
            &declared(&["inbox"]),
        );
        assert_eq!(plan.keys, keys(&[("inbox", "inbox-2")]));
        assert!(plan.released.is_empty());
    }

    #[test]
    fn a_capability_that_says_what_it_was_called_keeps_its_key() {
        let plan = plan_with(
            &keys(&[("inbox", "inbox-2")]),
            &taken(&["inbox"]),
            &[renamed("inbox-post", &["letters", "inbox"])],
        );
        assert_eq!(plan.keys, keys(&[("inbox-post", "inbox-2")]));
        assert!(plan.released.is_empty(), "nothing stored is given up");

        // A name the package still uses is not a former one, and one key
        // is never two capabilities'.
        let plan = plan_with(
            &keys(&[("inbox", "inbox")]),
            &taken(&[]),
            &[
                renamed("inbox", &[]),
                renamed("inbox-post", &["inbox"]),
                renamed("inbox-more", &["inbox"]),
            ],
        );
        assert_eq!(
            plan.keys,
            keys(&[
                ("inbox", "inbox"),
                ("inbox-post", "inbox-post"),
                ("inbox-more", "inbox-more")
            ])
        );

        let plan = plan_with(
            &keys(&[("inbox", "inbox")]),
            &taken(&[]),
            &[
                renamed("inbox-post", &["inbox"]),
                renamed("inbox-more", &["inbox"]),
            ],
        );
        assert_eq!(
            plan.keys,
            keys(&[("inbox-post", "inbox"), ("inbox-more", "inbox-more")]),
            "the first one that says so has it"
        );
        assert!(plan.released.is_empty());
    }

    #[test]
    fn a_capability_that_is_gone_gives_up_its_key_and_a_new_one_gets_its_own() {
        let plan = plan_with(
            &keys(&[("inbox", "inbox"), ("notes", "notes")]),
            &taken(&[]),
            &declared(&["mail", "notes"]),
        );
        assert_eq!(plan.keys, keys(&[("mail", "mail"), ("notes", "notes")]));
        assert_eq!(plan.released, ["inbox"]);
    }

    #[test]
    fn the_name_core_keeps_its_own_tools_under_is_never_a_skills_key() {
        let plan = plan_with(
            &Keys::new(),
            &taken(&[BUILTIN_CAPABILITY_ID]),
            &declared(&[BUILTIN_CAPABILITY_ID, "a__b"]),
        );
        assert_eq!(plan.keys[BUILTIN_CAPABILITY_ID], "builtin");
        assert_eq!(
            plan.keys["a__b"], "a-b",
            "a key never carries the separator"
        );
    }

    #[test]
    fn a_packages_own_tool_names_follow_its_key() {
        let renamed = [("inbox", "inbox-2")];
        assert_eq!(
            retarget(
                "Use **inbox__check_email**, then `inbox__get_email`.",
                &renamed
            ),
            "Use **inbox-2__check_email**, then `inbox-2__get_email`."
        );
        // Another capability's tools, and words that only end like the name.
        assert_eq!(
            retarget(
                "other__check_email, xinbox__check_email, web-inbox__x, inbox__",
                &renamed
            ),
            "other__check_email, xinbox__check_email, web-inbox__x, inbox__"
        );
        assert_eq!(retarget("inbox__a", &renamed), "inbox-2__a");
        assert_eq!(retarget("(inbox__a)", &renamed), "(inbox-2__a)");
        assert_eq!(retarget("Größe: inbox__a", &renamed), "Größe: inbox-2__a");

        // Nothing is rewritten twice.
        let renamed = [("inbox-post", "inbox"), ("inbox", "inbox-2")];
        assert_eq!(
            retarget("inbox-post__send_email and inbox__send_email", &renamed),
            "inbox__send_email and inbox-2__send_email"
        );
    }
}

#[cfg(test)]
mod twin_tests;
