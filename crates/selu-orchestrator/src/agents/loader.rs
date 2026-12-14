use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::Path;
use tokio::fs;

use crate::agents::localization::{self, AgentI18nConfig, AgentLocaleBundle};
use crate::capabilities::manifest::{CapabilityManifest, load_for_agent, load_for_agent_strict};

// ── Skill definition ──────────────────────────────────────────────────────────

/// A skill package as loaded from disk: `agent.yaml`, `agent.md`, locale
/// bundles and capability manifests.
///
/// A skill is a pack of tools and instructions for the one assistant. It has
/// no model, no session settings and no say in who answers; keys that older
/// packages still carry for those (`routing`, `session`, `model`) are ignored
/// like any other unknown key.
///
/// The bundled `default` definition has the same shape and is the assistant
/// itself: its `agent.md` is the base system prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDefinition {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub i18n: AgentI18nConfig,
    /// The skill's instructions, loaded from agent.md
    #[serde(skip_deserializing)]
    pub system_prompt: String,
    #[serde(default)]
    pub capabilities: Vec<CapabilityRef>,
    /// Capability manifests loaded from the skill's capabilities/ subdirectory
    #[serde(skip)]
    pub capability_manifests: HashMap<String, CapabilityManifest>,
    /// Installation steps for the setup wizard (optional, defined in agent.yaml)
    #[serde(default)]
    pub install_steps: Vec<InstallStep>,
    /// Optional schedule presets the skill ships (opt-in per user from settings).
    #[serde(default)]
    pub automation: AgentAutomationConfig,
    #[serde(skip_deserializing, default)]
    pub locales: HashMap<String, AgentLocaleBundle>,
    #[serde(skip_deserializing, default)]
    pub localized_system_prompts: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityRef {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentAutomationConfig {
    #[serde(default)]
    pub schedules: Vec<AgentSchedulePreset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSchedulePreset {
    /// Stable identifier used for deterministic schedule naming.
    pub id: String,
    /// Human-readable label for settings UI.
    pub label: String,
    /// Prompt executed on each run.
    pub prompt: String,
    /// Cron expression in Selu 6-field format.
    pub cron_expression: String,
    /// Human-readable timing text shown in schedules UI.
    pub cron_description: String,
}

// ── Install steps (generic wizard framework) ──────────────────────────────────

/// A single step in the post-install setup wizard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallStep {
    /// Unique step ID (used in template variable substitution, e.g. `{{step_id}}`)
    pub id: String,
    /// Step type: `input` (user fills in a value) or `test` (run a verification check)
    #[serde(rename = "type")]
    pub step_type: StepType,
    /// Human-readable label shown in the wizard
    pub label: String,
    /// Longer description / help text
    #[serde(default)]
    pub description: String,
    /// Default value for input steps
    #[serde(default)]
    pub default: Option<String>,
    /// Validation hint: "url", "not_empty", etc.
    #[serde(default)]
    pub validation: Option<String>,
    /// Where to store the value (for input steps)
    #[serde(default)]
    pub store_as: Option<CredentialTarget>,
    /// HTTP request to execute (for test steps)
    #[serde(default)]
    pub request: Option<TestRequest>,
    /// Step ID that must be completed before this step can run
    #[serde(default)]
    pub depends_on: Option<String>,
}

/// Where to persist a step's value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialTarget {
    /// "system_credential" or "user_credential"
    pub scope: String,
    pub capability_id: String,
    pub credential_name: String,
}

/// HTTP request for a test step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRequest {
    pub method: String,
    /// URL template — supports `{{step_id}}` for variable substitution
    pub url: String,
    pub expect_status: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum StepType {
    Input,
    Test,
}

// ── Loading ───────────────────────────────────────────────────────────────────

/// Load all installed skill definitions.
///
/// Reads the `skills` DB table to find installed skills with `setup_complete = 1`,
/// then loads each skill's files from the `installed_dir`.
///
/// The bundled default definition is NOT loaded here — it is injected separately by
/// `agents::bundled::default_agent()`.
pub async fn load_installed(
    db: &SqlitePool,
    installed_dir: &str,
) -> Result<HashMap<String, SkillDefinition>> {
    let mut agents = HashMap::new();

    let rows =
        sqlx::query_scalar!("SELECT id FROM skills WHERE setup_complete = 1 AND is_bundled = 0")
            .fetch_all(db)
            .await
            .context("Failed to query installed skills")?;

    let dir = Path::new(installed_dir);

    for agent_id in rows.into_iter().flatten() {
        let agent_dir = dir.join(&agent_id);
        match load_one(&agent_dir).await {
            Ok(mut agent) => {
                // The DB ID (= marketplace ID) is authoritative.  Override the
                // YAML id so the in-memory map is keyed consistently with the
                // DB and filesystem.
                if agent.id != agent_id {
                    tracing::warn!(
                        db_id = %agent_id,
                        yaml_id = %agent.id,
                        "agent.yaml id differs from DB id — using DB id"
                    );
                    agent.id = agent_id.clone();
                }
                tracing::info!(agent = %agent.id, "Loaded installed agent");
                agents.insert(agent.id.clone(), agent);
            }
            Err(e) => {
                tracing::warn!(
                    agent = %agent_id,
                    dir = %agent_dir.display(),
                    "Failed to load installed agent: {e}"
                );
            }
        }
    }

    Ok(agents)
}

/// Load a single agent definition from a directory.
///
/// Public so that the marketplace installer can use it after extracting an
/// agent archive.
pub async fn load_one(dir: &Path) -> Result<SkillDefinition> {
    load_one_with_mode(dir, false).await
}

pub async fn load_one_strict(dir: &Path) -> Result<SkillDefinition> {
    load_one_with_mode(dir, true).await
}

async fn load_one_with_mode(dir: &Path, strict_capabilities: bool) -> Result<SkillDefinition> {
    let yaml_path = dir.join("agent.yaml");
    let md_path = dir.join("agent.md");

    let yaml_content = fs::read_to_string(&yaml_path)
        .await
        .with_context(|| format!("Missing agent.yaml in {}", dir.display()))?;

    let mut agent: SkillDefinition = serde_yaml::from_str(&yaml_content)
        .with_context(|| format!("Invalid agent.yaml in {}", dir.display()))?;

    if md_path.exists() {
        agent.system_prompt = fs::read_to_string(&md_path)
            .await
            .with_context(|| format!("Failed to read agent.md in {}", dir.display()))?;
    }

    agent.locales = localization::load_locale_bundles(dir).await?;
    agent.localized_system_prompts =
        localization::load_localized_markdown_files(dir, "agent").await?;

    // Startup remains tolerant for already-installed packages, while staged
    // marketplace revisions fail closed on every malformed or duplicate manifest.
    let cap_list = if strict_capabilities {
        load_for_agent_strict(dir).await?
    } else {
        load_for_agent(dir).await.unwrap_or_default()
    };
    agent.capability_manifests = cap_list.into_iter().map(|m| (m.id.clone(), m)).collect();

    Ok(agent)
}

#[cfg(test)]
mod tests {
    use super::{load_one, load_one_strict};

    #[tokio::test]
    async fn keys_of_the_multi_agent_days_are_ignored() {
        let dir = std::env::temp_dir().join(format!("selu-loader-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(
            dir.join("agent.yaml"),
            "id: fixture-ledger\n\
             name: Fixture Ledger\n\
             routing: inline\n\
             model:\n  provider: someone\n  model_id: some-model\n  temperature: 0.2\n\
             session:\n  trigger: mention\n  idle_timeout_minutes: 5\n  isolation: per_thread\n\
             capabilities:\n  - id: ledger\n",
        )
        .await
        .unwrap();
        tokio::fs::write(dir.join("agent.md"), "Keep the ledger tidy.")
            .await
            .unwrap();

        let skill = load_one_strict(&dir)
            .await
            .expect("a package with the old keys still loads");
        assert_eq!(skill.id, "fixture-ledger");
        assert_eq!(skill.name, "Fixture Ledger");
        assert_eq!(skill.system_prompt, "Keep the ledger tidy.");
        assert_eq!(skill.capabilities.len(), 1);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn staged_loading_is_strict_while_startup_loading_remains_tolerant() {
        let dir = std::env::temp_dir().join(format!("selu-loader-test-{}", uuid::Uuid::new_v4()));
        let capability_dir = dir.join("capabilities").join("broken");
        tokio::fs::create_dir_all(&capability_dir).await.unwrap();
        tokio::fs::write(dir.join("agent.yaml"), "id: test-agent\nname: Test Agent\n")
            .await
            .unwrap();
        tokio::fs::write(capability_dir.join("manifest.yaml"), "id: [broken")
            .await
            .unwrap();

        let tolerant = load_one(&dir)
            .await
            .expect("startup loading should skip a malformed existing capability");
        assert!(tolerant.capability_manifests.is_empty());
        assert!(load_one_strict(&dir).await.is_err());

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
