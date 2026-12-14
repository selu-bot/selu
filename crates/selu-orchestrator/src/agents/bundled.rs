/// The assistant itself: the bundled `default` definition, always available
/// regardless of which skills are installed.
///
/// Its definition is embedded into the binary at compile time using
/// `include_str!()`, so it works even with an empty installed skills
/// directory.
use crate::agents::loader::SkillDefinition;
use crate::permissions::tool_policy::{
    self, BUILTIN_CAPABILITY_ID, BUILTIN_MEMORY_FORGET, BUILTIN_MEMORY_LIST,
    BUILTIN_MEMORY_REMEMBER, BUILTIN_MEMORY_SEARCH, BUILTIN_SET_REMINDER, BUILTIN_SET_SCHEDULE,
    BUILTIN_STORE_DELETE, BUILTIN_STORE_GET, BUILTIN_STORE_LIST, BUILTIN_STORE_SET,
    BUILTIN_UPDATE_PERSONA, ToolPolicy,
};

const DEFAULT_AGENT_YAML: &str = include_str!("../../../../agents/default/agent.yaml");
const DEFAULT_AGENT_MD: &str = include_str!("../../../../agents/default/agent.md");
const DEFAULT_AGENT_DE_MD: &str = include_str!("../../../../agents/default/agent.de.md");

/// The id of the one assistant.
///
/// Rows that belong to the assistant rather than to a skill package — keyed
/// storage, notes, lessons, schedules it set for itself — carry this id, so
/// rows written before there was only one assistant stay valid.
pub const SELU_ID: &str = "default";

/// Build the bundled definition of the assistant.
///
/// It cannot be uninstalled. It is always injected into the in-memory skills
/// map at startup, overriding any installed package with the same id; its
/// `agent.md` is the base system prompt of every turn.
pub fn default_agent() -> SkillDefinition {
    let mut agent: SkillDefinition = serde_yaml::from_str(DEFAULT_AGENT_YAML)
        .expect("bundled default agent.yaml is invalid — this is a build error");
    agent.system_prompt = DEFAULT_AGENT_MD.to_string();
    agent
        .localized_system_prompts
        .insert("de".to_string(), DEFAULT_AGENT_DE_MD.to_string());
    agent
}

/// Ensure the bundled definition has a row in the `skills` DB table, so it is
/// listed with the installed skills.
pub async fn ensure_db_row(db: &sqlx::SqlitePool) -> anyhow::Result<()> {
    sqlx::query!(
        "INSERT INTO skills (id, display_name, version, is_bundled, setup_complete) \
         VALUES (?, 'Selu Assistant', '0.1.0', 1, 1) \
         ON CONFLICT(id) DO UPDATE SET is_bundled = 1",
        SELU_ID
    )
    .execute(db)
    .await?;

    Ok(())
}

/// The built-in tools that get a global policy of Allow when none exists.
const BUILTINS_ALLOWED_BY_DEFAULT: [&str; 11] = [
    BUILTIN_STORE_GET,
    BUILTIN_STORE_SET,
    BUILTIN_STORE_DELETE,
    BUILTIN_STORE_LIST,
    BUILTIN_SET_SCHEDULE,
    BUILTIN_SET_REMINDER,
    BUILTIN_MEMORY_REMEMBER,
    BUILTIN_MEMORY_FORGET,
    BUILTIN_MEMORY_SEARCH,
    BUILTIN_MEMORY_LIST,
    BUILTIN_UPDATE_PERSONA,
];

/// Ensure every built-in tool has a global policy.
///
/// Built-in tools never go through a setup wizard, so nothing else would
/// give them one. Missing rows are seeded with Allow at startup — which also
/// covers built-in tools added by an upgrade. Rows that exist are left as the
/// admin set them.
pub async fn ensure_global_policies(db: &sqlx::SqlitePool) -> anyhow::Result<()> {
    let existing: std::collections::HashSet<String> = tool_policy::get_global_policies(db)
        .await?
        .into_iter()
        .filter(|record| record.capability_id == BUILTIN_CAPABILITY_ID)
        .map(|record| record.tool_name)
        .collect();

    let missing: Vec<_> = BUILTINS_ALLOWED_BY_DEFAULT
        .iter()
        .filter(|tool_name| !existing.contains(**tool_name))
        .map(|tool_name| {
            (
                BUILTIN_CAPABILITY_ID.to_string(),
                tool_name.to_string(),
                ToolPolicy::Allow,
            )
        })
        .collect();

    if missing.is_empty() {
        return Ok(());
    }

    tracing::info!(
        "Seeding {} missing built-in tool policy/policies",
        missing.len()
    );
    tool_policy::set_global_policies(db, &missing).await?;
    Ok(())
}
