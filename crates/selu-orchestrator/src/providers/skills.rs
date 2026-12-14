//! Skills as providers: what an installed skill's package declares under
//! `proactivity` becomes a `providers` row, by the same validation as a
//! device connector's descriptor.
//!
//! This runs over whatever skills are loaded right now, so installing,
//! updating, setting up and removing a skill need no hook of their own — and
//! a problem in a declaration can never stop the skill's tools from loading:
//! by the time this looks at it, they already have.

use std::collections::HashSet;

use anyhow::Result;
use serde_json::Value;
use sqlx::SqlitePool;

use crate::capabilities::manifest::CapabilityManifest;
use crate::providers::contract::Origin;
use crate::providers::declared::ToolInfo;
use crate::providers::registry;
use crate::state::SkillMap;

/// The declaration of one capability as the contract reads it: the block
/// from the manifest, with the capability's id as the provider's id.
pub fn raw_declaration(manifest: &CapabilityManifest) -> Option<Value> {
    let block = manifest.proactivity.as_ref()?;
    // YAML that cannot be read as JSON (a non-string key) is not a declaration.
    let mut raw = serde_json::to_value(block).unwrap_or(Value::Null);
    if let Some(object) = raw.as_object_mut() {
        object.insert("id".to_string(), Value::String(manifest.id.clone()));
    }
    Some(raw)
}

pub fn tools_of(manifest: &CapabilityManifest) -> Vec<ToolInfo> {
    manifest
        .tools
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            risk: tool.risk.clone(),
        })
        .collect()
}

/// Bring the stored skill providers in line with the skills that are loaded.
/// Returns the provider ids that exist afterwards.
pub async fn sync(db: &SqlitePool, skills: &SkillMap) -> Result<HashSet<String>> {
    let mut present = HashSet::new();
    for skill in skills.values() {
        for manifest in skill.capability_manifests.values() {
            let Some(raw) = raw_declaration(manifest) else {
                continue;
            };
            let tools = tools_of(manifest);
            if let Some((provider_id, _)) =
                registry::store_declaration_with_tools(db, Origin::Skill, &raw, Some(&tools))
                    .await?
            {
                present.insert(provider_id);
            }
        }
    }
    // A skill that was removed, or no longer declares anything, takes what it
    // let the Selu watch with it.
    let stored = sqlx::query_scalar!(r#"SELECT id as "id!" FROM providers WHERE origin = 'skill'"#)
        .fetch_all(db)
        .await?;
    for provider_id in stored {
        if !present.contains(&provider_id) {
            sqlx::query!("DELETE FROM providers WHERE id = ?", provider_id)
                .execute(db)
                .await?;
        }
    }
    Ok(present)
}

/// The loaded skill and manifest behind a provider id (`skill:<capability id>`).
pub fn find<'a>(
    skills: &'a SkillMap,
    provider_id: &str,
) -> Option<(&'a str, &'a CapabilityManifest)> {
    let capability_id = provider_id.strip_prefix("skill:")?;
    skills.iter().find_map(|(skill_id, skill)| {
        skill
            .capability_manifests
            .get(capability_id)
            .map(|manifest| (skill_id.as_str(), manifest))
    })
}
