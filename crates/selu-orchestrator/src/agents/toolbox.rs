//! What the one assistant has to work with in a turn: every installed skill.
//!
//! A skill contributes its instructions (`agent.md`) and its capabilities —
//! tools plus a prompt each. All of it is on the table in every turn; nothing
//! is routed to a skill and no skill runs a turn of its own.

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::SqlitePool;
use tracing::warn;

use crate::agents::bundled::SELU_ID;
use crate::agents::loader::SkillDefinition;
use crate::capabilities::discovery::load_discovered_tools;
use crate::capabilities::manifest::{CapabilityManifest, ToolSource};
use crate::state::SkillMap;

#[derive(Default)]
pub struct Toolbox {
    /// Installed skills in id order, without the assistant's own definition.
    pub skills: Vec<Arc<SkillDefinition>>,
    /// Every capability by id.
    pub manifests: HashMap<String, CapabilityManifest>,
    /// The package each capability came with (which can be the assistant's own).
    owners: HashMap<String, Arc<SkillDefinition>>,
    /// The names of skills this person used and no longer has. They bring
    /// nothing to the turn; the Selu is only told that they are gone.
    pub taken: Vec<String>,
    /// Whether the person is an administrator of this Selu: one who can
    /// give themselves a skill, and is told so instead of being sent to
    /// "the person who looks after this Selu".
    pub person_is_admin: bool,
}

impl Toolbox {
    /// Collect the capabilities of everything in the skills map.
    ///
    /// A loaded skill has its capabilities under keys no other skill has
    /// (`agents::capability_keys`), also when two packages call theirs by
    /// the same name. Should two ever arrive under one key all the same,
    /// the first skill in id order keeps it and the other one's capability
    /// is left out, with a warning: nothing is ever handed to the wrong one.
    pub fn assemble(installed: &SkillMap) -> Self {
        let mut packages: Vec<&Arc<SkillDefinition>> = installed.values().collect();
        packages.sort_by(|a, b| a.id.cmp(&b.id));

        let mut toolbox = Toolbox::default();
        for package in packages {
            for (capability_id, manifest) in &package.capability_manifests {
                if let Some(first) = toolbox.owners.get(capability_id) {
                    warn!(
                        capability_id = %capability_id,
                        kept = %first.id,
                        ignored = %package.id,
                        "Two skills declare the same capability id; keeping the first"
                    );
                    continue;
                }
                toolbox
                    .manifests
                    .insert(capability_id.clone(), manifest.clone());
                toolbox
                    .owners
                    .insert(capability_id.clone(), package.clone());
            }
            if package.id != SELU_ID {
                toolbox.skills.push(package.clone());
            }
        }
        toolbox
    }

    /// Fill in the tools of capabilities that discover them at runtime.
    pub async fn load_discovered_tools(&mut self, db: &SqlitePool) {
        for (capability_id, manifest) in &mut self.manifests {
            if manifest.tool_source != ToolSource::Dynamic {
                continue;
            }
            let Some(owner) = self.owners.get(capability_id) else {
                continue;
            };
            match load_discovered_tools(db, &owner.id, capability_id).await {
                Ok(tools) => manifest.tools = tools,
                Err(error) => warn!(
                    capability_id = %capability_id,
                    skill_id = %owner.id,
                    "Failed to load discovered tools: {error}"
                ),
            }
        }
    }

    /// The package a capability came with.
    pub fn owner(&self, capability_id: &str) -> Option<&Arc<SkillDefinition>> {
        self.owners.get(capability_id)
    }

    /// The capabilities a package contributes, in id order. A capability that
    /// lost its id to another package is not among them.
    pub fn capabilities_of(&self, package_id: &str) -> Vec<&CapabilityManifest> {
        let mut manifests: Vec<&CapabilityManifest> = self
            .manifests
            .iter()
            .filter(|(capability_id, _)| {
                self.owners
                    .get(*capability_id)
                    .is_some_and(|owner| owner.id == package_id)
            })
            .map(|(_, manifest)| manifest)
            .collect();
        manifests.sort_by(|a, b| a.id.cmp(&b.id));
        manifests
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::fixture_skill;

    fn map(skills: Vec<SkillDefinition>) -> SkillMap {
        skills
            .into_iter()
            .map(|skill| (skill.id.clone(), Arc::new(skill)))
            .collect()
    }

    #[test]
    fn every_installed_capability_is_in_the_toolbox() {
        let toolbox = Toolbox::assemble(&map(vec![
            crate::agents::bundled::default_agent(),
            fixture_skill("fixture-ledger", "ledger", &["add_entry"], "Ledger rules."),
            fixture_skill("fixture-atlas", "atlas", &["find_place"], "Atlas rules."),
        ]));

        let skill_ids: Vec<&str> = toolbox.skills.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            skill_ids,
            ["fixture-atlas", "fixture-ledger"],
            "in id order, without the assistant itself"
        );
        assert_eq!(toolbox.manifests.len(), 2);
        assert_eq!(toolbox.owner("ledger").unwrap().id, "fixture-ledger");
        assert_eq!(toolbox.capabilities_of("fixture-atlas")[0].id, "atlas");
        assert!(toolbox.owner("unknown").is_none());
    }

    #[test]
    fn a_capability_id_declared_twice_belongs_to_the_first_skill() {
        let toolbox = Toolbox::assemble(&map(vec![
            fixture_skill("fixture-b", "shared", &["from_b"], "B."),
            fixture_skill("fixture-a", "shared", &["from_a"], "A."),
        ]));

        assert_eq!(toolbox.owner("shared").unwrap().id, "fixture-a");
        assert_eq!(toolbox.manifests["shared"].tools[0].name, "from_a");
        assert!(toolbox.capabilities_of("fixture-b").is_empty());
        assert_eq!(toolbox.skills.len(), 2, "both keep their instructions");
    }
}
