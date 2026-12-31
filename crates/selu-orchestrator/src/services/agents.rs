//! Native domain operations for agent administration.
//!
//! This module intentionally contains no Axum extractors, responses, redirects,
//! or form handling. Both the versioned API and background update jobs use the
//! same typed operations.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

use crate::agents::{
    loader::StepType,
    marketplace::{self, MarketplaceEntry},
    model,
};
use crate::capabilities::discovery::sync_dynamic_tools_for_capability;
use crate::capabilities::manifest::{CredentialScope, ToolSource};
use crate::permissions::{network_policy, tool_policy};
use crate::state::{AgentUpdateJob, AppState};

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("agent not found")]
    AgentNotFound,
    #[error("capability not found")]
    CapabilityNotFound,
    #[error("agent setup not found")]
    SetupNotFound,
    #[error("agent update job not found")]
    UpdateJobNotFound,
    #[error("agent update job belongs to another user")]
    UpdateJobForbidden,
    #[error("invalid request: {0}")]
    Validation(&'static str),
    #[error("operation cannot be completed: {0}")]
    Conflict(&'static str),
    #[error("the tool asks by itself and cannot be set to allow")]
    AsksByItself,
    #[error("Docker is unavailable")]
    DockerUnavailable,
    #[error("marketplace request failed")]
    Upstream,
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("agent operation failed")]
    Operation(#[source] anyhow::Error),
}

impl ServiceError {
    fn operation(error: impl Into<anyhow::Error>) -> Self {
        Self::Operation(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub skill_id: String,
    pub setup_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDownloadOutcome {
    Downloaded,
    AlreadyAvailable,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpdateJobView {
    pub job_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub target_version: String,
    pub progress: u8,
    pub message_key: String,
    pub done: bool,
    pub success: bool,
    pub redirect_to: Option<String>,
    pub error_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct SubmitRatingRequest {
    rating: u8,
}

pub async fn install_agent(
    state: &AppState,
    entry_json: &str,
) -> Result<InstallOutcome, ServiceError> {
    let entry = parse_marketplace_entry(entry_json)?;
    let docker = bollard::Docker::connect_with_local_defaults()
        .map_err(|_| ServiceError::DockerUnavailable)?;
    let definition = marketplace::install_agent(
        &entry,
        &state.config.installed_agents_dir,
        &state.db,
        &state.skills,
        &docker,
        &state.capabilities,
        &state.credentials,
        &state.docker_storage,
    )
    .await
    .map_err(ServiceError::operation)?;
    let setup_required =
        marketplace::agent_requires_setup(&state.db, &state.credentials, &entry.id, &definition)
            .await
            .map_err(ServiceError::operation)?;
    Ok(InstallOutcome {
        skill_id: entry.id.clone(),
        setup_required,
    })
}

pub async fn complete_setup(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    values: &HashMap<String, String>,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;

    // Setup is fail-closed: a retry or a discovery error must never leave a
    // previously loaded definition active while setup_complete says otherwise.
    sqlx::query!(
        "UPDATE skills SET setup_complete = 0 WHERE id = ?",
        agent_id
    )
    .execute(&state.db)
    .await?;
    let current = state.skills.load();
    let mut inactive = (**current).clone();
    inactive.remove(agent_id);
    state.skills.store(std::sync::Arc::new(inactive));

    let path = std::path::Path::new(&state.config.installed_agents_dir).join(agent_id);
    let definition = crate::agents::capability_keys::load(&state.db, agent_id, &path)
        .await
        .map_err(|_| ServiceError::SetupNotFound)?;

    for step in &definition.install_steps {
        if step.step_type != StepType::Input {
            continue;
        }
        let Some(target) = step.store_as.as_ref() else {
            continue;
        };
        let Some(value) = values.get(&format!("step_{}", step.id)) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match target.scope.as_str() {
            "system_credential" => state
                .credentials
                .set_system(&target.capability_id, &target.credential_name, value)
                .await
                .map_err(ServiceError::operation)?,
            "user_credential" => state
                .credentials
                .set_user(
                    user_id,
                    &target.capability_id,
                    &target.credential_name,
                    value,
                )
                .await
                .map_err(ServiceError::operation)?,
            _ => return Err(ServiceError::Validation("invalid credential target")),
        }
    }

    // Unlike startup synchronization, setup discovery is not best-effort. The
    // agent remains absent from the active map and setup_complete remains false
    // until every runnable dynamic capability has discovered valid tools.
    for (capability_id, manifest) in &definition.capability_manifests {
        if manifest.tool_source != ToolSource::Dynamic {
            continue;
        }
        sync_dynamic_tools_for_capability(
            &state.db,
            &state.capabilities,
            &state.credentials,
            agent_id,
            capability_id,
            manifest,
            &definition.capability_manifests,
        )
        .await
        .map_err(ServiceError::operation)?;
    }

    // Built-in tools belong to the assistant, not to this skill: their policies
    // exist once and are not something a skill's setup may change.
    let mut policies = Vec::new();
    let mut chosen = Vec::new();
    for key in values
        .keys()
        .filter_map(|key| key.strip_prefix("policy_val_"))
    {
        let Some(capability_id) = values.get(&format!("policy_cap_{key}")) else {
            return Err(ServiceError::Validation("missing policy capability"));
        };
        let Some(tool_name) = values.get(&format!("policy_tool_{key}")) else {
            return Err(ServiceError::Validation("missing policy tool"));
        };
        let policy = values
            .get(&format!("policy_val_{key}"))
            .ok_or(ServiceError::Validation("missing policy value"))
            .and_then(|value| {
                tool_policy::ToolPolicy::from_str(value)
                    .map_err(|_| ServiceError::Validation("invalid tool policy"))
            })?;
        let Some(manifest) = definition.capability_manifests.get(capability_id) else {
            continue;
        };
        // A policy that differs from what the package recommends is the
        // admin's choice and stands; one that follows it is a default.
        let recommended = manifest
            .tools
            .iter()
            .find(|tool| &tool.name == tool_name)
            .and_then(|tool| {
                tool_policy::ToolPolicy::from_str(&tool.effective_recommended_policy()).ok()
            });
        // A tool that says whom it reaches asks for each recipient,
        // whatever is set: Allow is never stored for it.
        let asks_by_itself = manifest
            .tools
            .iter()
            .find(|tool| &tool.name == tool_name)
            .is_some_and(|tool| tool.asks().is_some());
        let policy = if asks_by_itself && policy == tool_policy::ToolPolicy::Allow {
            tool_policy::ToolPolicy::Ask
        } else {
            policy
        };
        let entry = (capability_id.clone(), tool_name.clone(), policy);
        if recommended.is_some_and(|recommended| recommended != policy) {
            chosen.push(entry);
        } else {
            policies.push(entry);
        }
    }
    if !policies.is_empty() {
        tool_policy::set_global_policies(&state.db, &policies)
            .await
            .map_err(ServiceError::operation)?;
    }
    if !chosen.is_empty() {
        tool_policy::choose_global_policies(&state.db, &chosen)
            .await
            .map_err(ServiceError::operation)?;
    }

    marketplace::complete_setup(
        agent_id,
        &state.config.installed_agents_dir,
        &state.db,
        &state.skills,
    )
    .await
    .map_err(ServiceError::operation)
}

pub async fn set_default_model(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
    temperature: f32,
) -> Result<(), ServiceError> {
    validate_model(provider_id, model_id, temperature)?;
    model::set_global_default(db, provider_id.trim(), model_id.trim(), temperature)
        .await
        .map_err(ServiceError::operation)
}

/// Choose whether pictures from skills are given to the main model:
/// `auto`, `on` or `off`.
pub async fn set_tool_pictures(db: &SqlitePool, choice: &str) -> Result<(), ServiceError> {
    let showing = crate::llm::tool_pictures::Showing::parse(choice.trim()).ok_or(
        ServiceError::Validation("tool_pictures must be auto, on or off"),
    )?;
    model::set_tool_pictures(db, showing)
        .await
        .map_err(ServiceError::operation)
}

/// Choose how a PDF reaches the main model: `auto`, `text` or `tools`.
pub async fn set_documents(db: &SqlitePool, choice: &str) -> Result<(), ServiceError> {
    let reading = crate::documents::reading::Reading::parse(choice.trim()).ok_or(
        ServiceError::Validation("documents must be auto, text or tools"),
    )?;
    crate::documents::reading::set_reading(db, reading)
        .await
        .map_err(ServiceError::operation)
}

/// Choose the model for small helper jobs (titles, fact extraction, …).
/// Both values empty clears the choice: helper jobs use the main model again.
pub async fn set_default_utility_model(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
) -> Result<(), ServiceError> {
    let provider_id = provider_id.trim();
    let model_id = model_id.trim();
    if provider_id.is_empty() != model_id.is_empty() {
        return Err(ServiceError::Validation(
            "utility provider and model must be set together",
        ));
    }
    model::set_utility_default(db, provider_id, model_id)
        .await
        .map_err(ServiceError::operation)
}

pub async fn set_default_image_model(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
) -> Result<(), ServiceError> {
    let provider_id = provider_id.trim();
    let model_id = model_id.trim();
    if provider_id.is_empty() != model_id.is_empty() {
        return Err(ServiceError::Validation(
            "image provider and model must be set together",
        ));
    }
    model::set_global_image_default(db, provider_id, model_id)
        .await
        .map_err(ServiceError::operation)
}

pub async fn set_auto_update(
    db: &SqlitePool,
    agent_id: &str,
    enabled: bool,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let enabled = i64::from(enabled);
    let result = sqlx::query!(
        "UPDATE skills SET auto_update = ? WHERE id = ? AND is_bundled = 0",
        enabled,
        agent_id
    )
    .execute(db)
    .await?;
    if result.rows_affected() == 0 {
        return match sqlx::query_scalar!("SELECT is_bundled FROM skills WHERE id = ?", agent_id)
            .fetch_optional(db)
            .await?
        {
            Some(_) => Err(ServiceError::Conflict(
                "bundled agents cannot enable automatic updates",
            )),
            None => Err(ServiceError::AgentNotFound),
        };
    }
    Ok(())
}

/// Set the policy of one of a skill's tools, or of a built-in tool. Policies
/// are keyed by capability and tool; the skill id only says whose page the
/// change came from.
pub async fn set_permission(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    tool_name: &str,
    policy: &str,
    scope: &str,
) -> Result<(), ServiceError> {
    ensure_owns_tool_policy(state, agent_id, capability_id)?;
    let policy = tool_policy::ToolPolicy::from_str(policy)
        .map_err(|_| ServiceError::Validation("invalid tool policy"))?;
    // A tool that says whom it reaches asks for each recipient, whatever
    // is set. Nobody is left believing they switched that off.
    if policy == tool_policy::ToolPolicy::Allow
        && tool_asks(state, agent_id, capability_id, tool_name).is_some()
    {
        return Err(ServiceError::AsksByItself);
    }
    let entry = [(capability_id.to_string(), tool_name.to_string(), policy)];
    match scope {
        "global" => tool_policy::choose_global_policies(&state.db, &entry)
            .await
            .map_err(ServiceError::operation),
        "user" => tool_policy::set_policies(&state.db, user_id, &entry)
            .await
            .map_err(ServiceError::operation),
        _ => Err(ServiceError::Validation("invalid permission scope")),
    }
}

pub async fn reset_permission(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<(), ServiceError> {
    ensure_owns_tool_policy(state, agent_id, capability_id)?;
    tool_policy::delete_user_policy(&state.db, user_id, capability_id, tool_name)
        .await
        .map_err(ServiceError::operation)
}

pub async fn set_network_access(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    access: &str,
) -> Result<(), ServiceError> {
    ensure_capability_exists(state, agent_id, capability_id)?;
    let access = network_policy::NetworkAccessPolicy::from_str(access)
        .map_err(|_| ServiceError::Validation("invalid network access policy"))?;
    network_policy::set_user_access_override(&state.db, user_id, agent_id, capability_id, access)
        .await
        .map_err(ServiceError::operation)?;
    state
        .capabilities
        .invalidate_network_policy_cache(user_id, agent_id, capability_id)
        .await;
    Ok(())
}

pub async fn set_network_host(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    host: &str,
    policy: &str,
) -> Result<(), ServiceError> {
    ensure_capability_exists(state, agent_id, capability_id)?;
    let host = network_policy::normalize_host_entry(host)
        .map_err(|_| ServiceError::Validation("invalid network host"))?;
    let policy = network_policy::HostPolicy::from_str(policy)
        .map_err(|_| ServiceError::Validation("invalid network host policy"))?;
    network_policy::set_user_host_override(
        &state.db,
        user_id,
        agent_id,
        capability_id,
        &host,
        policy,
    )
    .await
    .map_err(ServiceError::operation)?;
    state
        .capabilities
        .invalidate_network_policy_cache(user_id, agent_id, capability_id)
        .await;
    Ok(())
}

pub async fn remove_network_host(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    host: &str,
) -> Result<(), ServiceError> {
    ensure_capability_exists(state, agent_id, capability_id)?;
    let host = network_policy::normalize_host_entry(host)
        .map_err(|_| ServiceError::Validation("invalid network host"))?;
    network_policy::delete_user_host_override(&state.db, user_id, agent_id, capability_id, &host)
        .await
        .map_err(ServiceError::operation)?;
    state
        .capabilities
        .invalidate_network_policy_cache(user_id, agent_id, capability_id)
        .await;
    Ok(())
}

fn validate_credential_target(
    state: &AppState,
    agent_id: &str,
    capability_id: &str,
    credential_name: &str,
    scope: &str,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let agents = state.skills.load();
    let agent = agents.get(agent_id).ok_or(ServiceError::AgentNotFound)?;
    let manifest = agent
        .capability_manifests
        .get(capability_id)
        .ok_or(ServiceError::CapabilityNotFound)?;
    let credential = manifest
        .credentials
        .iter()
        .find(|credential| credential.name == credential_name)
        .ok_or(ServiceError::CapabilityNotFound)?;
    let declared_scope = match credential.scope {
        CredentialScope::System => "system",
        CredentialScope::User => "user",
    };
    if scope != declared_scope {
        return Err(ServiceError::Validation(
            "credential scope does not match manifest",
        ));
    }
    Ok(())
}

pub async fn set_credential(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    credential_name: &str,
    scope: &str,
    value: &str,
) -> Result<(), ServiceError> {
    validate_credential_target(state, agent_id, capability_id, credential_name, scope)?;
    if value.is_empty() {
        return Err(ServiceError::Validation("credential value is required"));
    }
    match scope {
        "system" => state
            .credentials
            .set_system(capability_id, credential_name, value)
            .await
            .map_err(ServiceError::operation),
        "user" => state
            .credentials
            .set_user(user_id, capability_id, credential_name, value)
            .await
            .map_err(ServiceError::operation),
        _ => Err(ServiceError::Validation("invalid credential scope")),
    }
}

pub async fn remove_credential(
    state: &AppState,
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    name: &str,
    scope: &str,
) -> Result<(), ServiceError> {
    validate_credential_target(state, agent_id, capability_id, name, scope)?;
    match scope {
        "system" => state
            .credentials
            .delete_system(capability_id, name)
            .await
            .map_err(ServiceError::operation),
        "user" => state
            .credentials
            .delete_user(user_id, capability_id, name)
            .await
            .map_err(ServiceError::operation),
        _ => Err(ServiceError::Validation("invalid credential scope")),
    }
}

pub async fn remove_storage(
    db: &SqlitePool,
    agent_id: &str,
    entry_id: &str,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let result = sqlx::query("DELETE FROM agent_storage WHERE id = ? AND agent_id = ?")
        .bind(entry_id)
        .bind(agent_id)
        .execute(db)
        .await?;
    if result.rows_affected() == 0 {
        return Err(ServiceError::AgentNotFound);
    }
    Ok(())
}

pub async fn remove_memory(
    db: &SqlitePool,
    agent_id: &str,
    memory_id: &str,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let result = sqlx::query("DELETE FROM agent_memories WHERE id = ? AND agent_id = ?")
        .bind(memory_id)
        .bind(agent_id)
        .execute(db)
        .await?;
    if result.rows_affected() == 0 {
        return Err(ServiceError::AgentNotFound);
    }
    Ok(())
}

pub async fn download_capability_image(
    state: &AppState,
    agent_id: &str,
    capability_id: &str,
) -> Result<ImageDownloadOutcome, ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let image = {
        let agents = state.skills.load();
        let agent = agents.get(agent_id).ok_or(ServiceError::AgentNotFound)?;
        agent
            .capability_manifests
            .get(capability_id)
            .ok_or(ServiceError::CapabilityNotFound)?
            .image
            .clone()
    };
    match state
        .capabilities
        .ensure_image_available(agent_id, &image)
        .await
    {
        Ok(true) => Ok(ImageDownloadOutcome::Downloaded),
        Ok(false) => Ok(ImageDownloadOutcome::AlreadyAvailable),
        Err(error) => Err(ServiceError::operation(error)),
    }
}

pub async fn submit_rating(
    state: &AppState,
    agent_id: &str,
    rating: u8,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    if !(1..=5).contains(&rating) {
        return Err(ServiceError::Validation("rating must be between 1 and 5"));
    }
    let installed = sqlx::query_scalar!(
        "SELECT 1 FROM skills WHERE id = ? AND setup_complete = 1 LIMIT 1",
        agent_id
    )
    .fetch_optional(&state.db)
    .await?
    .is_some();
    if !installed {
        return Err(ServiceError::AgentNotFound);
    }
    let instance_id = crate::persistence::db::get_instance_id(&state.db)
        .await
        .map_err(ServiceError::operation)?;
    let base = ratings_api_base_url(&state.config.marketplace_url)
        .ok_or(ServiceError::Conflict("ratings are unavailable"))?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ServiceError::Upstream)?;
    let response = client
        .post(format!("{base}/ratings/agents/{agent_id}"))
        .header("x-instance-id", instance_id)
        .json(&SubmitRatingRequest { rating })
        .send()
        .await
        .map_err(|_| ServiceError::Upstream)?;
    if !response.status().is_success() {
        return Err(ServiceError::Upstream);
    }
    Ok(())
}

pub async fn uninstall_agent(state: &AppState, agent_id: &str) -> Result<(), ServiceError> {
    ensure_agent_exists(&state.db, agent_id).await?;
    // While the skill can still be asked: it undoes what people linked
    // through it on the other side.
    crate::services::connect::undo_links_of(state, agent_id).await;
    let capability_ids: Vec<String> = state
        .skills
        .load()
        .get(agent_id)
        .map(|skill| skill.capability_manifests.keys().cloned().collect())
        .unwrap_or_default();
    marketplace::uninstall_agent(
        agent_id,
        &state.config.installed_agents_dir,
        &state.db,
        &state.skills,
        &state.capabilities,
        &state.docker_storage,
    )
    .await
    .map_err(ServiceError::operation)?;
    // What its content left in people's cards, "What I did" and
    // notifications goes with it — unless another skill that is still
    // here brings the same capability.
    let still_here = state.skills.load();
    for capability_id in capability_ids {
        if still_here
            .values()
            .any(|skill| skill.capability_manifests.contains_key(&capability_id))
        {
            continue;
        }
        let provider_id = crate::activity::origins::of_capability(&capability_id);
        if let Err(error) = crate::activity::retention::wipe_for_everyone(state, &provider_id).await
        {
            tracing::error!(capability = %capability_id, "Could not remove what an uninstalled skill left behind: {error:#}");
        }
    }
    Ok(())
}

pub async fn check_updates(state: &AppState) -> Result<usize, ServiceError> {
    marketplace::auto_update_agents(
        &state.config.marketplace_url,
        &state.config.installed_agents_dir,
        &state.db,
        &state.skills,
        &state.capabilities,
        &state.credentials,
        &state.docker_storage,
    )
    .await
    .map_err(ServiceError::operation)
}

pub async fn start_update(
    state: &AppState,
    owner_user_id: &str,
    language: &str,
    entry_json: &str,
) -> Result<String, ServiceError> {
    let entry = parse_marketplace_entry(entry_json)?;
    ensure_agent_exists(&state.db, &entry.id).await?;
    {
        let jobs = state.agent_update_jobs.lock().await;
        if let Some((job_id, _)) = jobs.iter().find(|(_, job)| {
            job.owner_user_id == owner_user_id && job.agent_id == entry.id && !job.done
        }) {
            return Ok(job_id.clone());
        }
    }

    let job_id = Uuid::new_v4().to_string();
    state.agent_update_jobs.lock().await.insert(
        job_id.clone(),
        AgentUpdateJob {
            owner_user_id: owner_user_id.to_string(),
            agent_id: entry.id.clone(),
            agent_name: entry.localized_name(language),
            target_version: entry.version.clone(),
            progress: 5,
            message_key: "agents.update.phase.preparing".to_string(),
            done: false,
            success: false,
            redirect_to: None,
            error_key: None,
            updated_at: Instant::now(),
        },
    );

    let update_state = state.clone();
    let update_job_id = job_id.clone();
    tokio::spawn(async move {
        run_update_job(update_state, entry, update_job_id).await;
    });
    Ok(job_id)
}

pub async fn update_status(
    state: &AppState,
    owner_user_id: &str,
    job_id: &str,
) -> Result<UpdateJobView, ServiceError> {
    let jobs = state.agent_update_jobs.lock().await;
    let job = jobs.get(job_id).ok_or(ServiceError::UpdateJobNotFound)?;
    if job.owner_user_id != owner_user_id {
        return Err(ServiceError::UpdateJobForbidden);
    }
    Ok(UpdateJobView {
        job_id: job_id.to_string(),
        agent_id: job.agent_id.clone(),
        agent_name: job.agent_name.clone(),
        target_version: job.target_version.clone(),
        progress: job.progress,
        message_key: job.message_key.clone(),
        done: job.done,
        success: job.success,
        redirect_to: job.redirect_to.clone(),
        error_key: job.error_key.clone(),
    })
}

fn parse_marketplace_entry(entry_json: &str) -> Result<MarketplaceEntry, ServiceError> {
    let entry: MarketplaceEntry = serde_json::from_str(entry_json)
        .map_err(|_| ServiceError::Validation("invalid marketplace entry"))?;
    ensure_safe_agent_id(&entry.id)?;
    Ok(entry)
}

fn ensure_safe_agent_id(agent_id: &str) -> Result<(), ServiceError> {
    marketplace::validate_agent_id(agent_id)
        .map_err(|_| ServiceError::Validation("invalid agent id"))
}

fn validate_model(provider_id: &str, model_id: &str, temperature: f32) -> Result<(), ServiceError> {
    if provider_id.trim().is_empty() || model_id.trim().is_empty() {
        return Err(ServiceError::Validation("provider and model are required"));
    }
    if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
        return Err(ServiceError::Validation(
            "temperature must be between 0 and 2",
        ));
    }
    Ok(())
}

async fn ensure_agent_exists(db: &SqlitePool, agent_id: &str) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let exists = sqlx::query_scalar!("SELECT 1 FROM skills WHERE id = ? LIMIT 1", agent_id)
        .fetch_optional(db)
        .await?
        .is_some();
    if exists {
        Ok(())
    } else {
        Err(ServiceError::AgentNotFound)
    }
}

fn ensure_capability_exists(
    state: &AppState,
    agent_id: &str,
    capability_id: &str,
) -> Result<(), ServiceError> {
    ensure_safe_agent_id(agent_id)?;
    let agents = state.skills.load();
    let agent = agents.get(agent_id).ok_or(ServiceError::AgentNotFound)?;
    if agent.capability_manifests.contains_key(capability_id) {
        Ok(())
    } else {
        Err(ServiceError::CapabilityNotFound)
    }
}

/// A skill's page may change the policies of that skill's capabilities — not
/// those of another skill. Built-in tools belong to no skill and exist once.
/// How one of a skill's tools asks by itself, if it does (see
/// `ToolDefinition::asks`).
pub fn tool_asks(
    state: &AppState,
    agent_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Option<crate::capabilities::manifest::Asks> {
    state
        .skills
        .load()
        .get(agent_id)?
        .capability_manifests
        .get(capability_id)?
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)?
        .asks()
}

fn ensure_owns_tool_policy(
    state: &AppState,
    agent_id: &str,
    capability_id: &str,
) -> Result<(), ServiceError> {
    if capability_id == tool_policy::BUILTIN_CAPABILITY_ID {
        ensure_safe_agent_id(agent_id)?;
        return if state.skills.load().contains_key(agent_id) {
            Ok(())
        } else {
            Err(ServiceError::AgentNotFound)
        };
    }
    ensure_capability_exists(state, agent_id, capability_id)
}

fn ratings_api_base_url(marketplace_url: &str) -> Option<String> {
    let trimmed = marketplace_url.trim_end_matches('/');
    let index = trimmed.find("/marketplace/agents")?;
    Some(trimmed[..index].to_string())
}

async fn set_update_progress(state: &AppState, job_id: &str, progress: u8, message_key: &str) {
    if let Some(job) = state.agent_update_jobs.lock().await.get_mut(job_id) {
        if !job.done {
            job.progress = progress;
            job.message_key = message_key.to_string();
            job.updated_at = Instant::now();
        }
    }
}

async fn run_update_job(state: AppState, entry: MarketplaceEntry, job_id: String) {
    set_update_progress(&state, &job_id, 10, "agents.update.phase.preparing").await;
    let docker = match bollard::Docker::connect_with_local_defaults() {
        Ok(docker) => docker,
        Err(error) => {
            tracing::error!(%error, "Failed to connect to Docker for agent update");
            finish_update_error(&state, &job_id, "agents.update.error.docker").await;
            return;
        }
    };

    let (progress_tx, mut progress_rx) =
        tokio::sync::mpsc::unbounded_channel::<marketplace::PullProgress>();
    let progress_state = state.clone();
    let progress_job_id = job_id.clone();
    let progress_task = tokio::spawn(async move {
        while let Some(progress) = progress_rx.recv().await {
            tracing::debug!(
                image = %progress.image,
                overall_fraction = progress.overall_fraction,
                "Agent capability image pull progress"
            );
            let percent = (20.0 + progress.overall_fraction.clamp(0.0, 1.0) * 70.0).round() as u8;
            let mut jobs = progress_state.agent_update_jobs.lock().await;
            let Some(job) = jobs.get_mut(&progress_job_id) else {
                break;
            };
            if job.done {
                break;
            }
            job.progress = job.progress.max(percent.min(90));
            job.message_key = "agents.update.phase.downloading".to_string();
            job.updated_at = Instant::now();
        }
    });

    let result = marketplace::update_agent_with_progress(
        &entry,
        &state.config.installed_agents_dir,
        &state.db,
        &state.skills,
        &docker,
        &state.capabilities,
        &state.credentials,
        &state.docker_storage,
        Some(progress_tx),
    )
    .await;
    progress_task.abort();

    match result {
        Ok(definition) => {
            let setup_required = marketplace::agent_requires_setup(
                &state.db,
                &state.credentials,
                &entry.id,
                &definition,
            )
            .await
            .unwrap_or(true);
            if let Some(job) = state.agent_update_jobs.lock().await.get_mut(&job_id) {
                job.progress = 100;
                job.message_key = if setup_required {
                    "agents.update.success.setup_required"
                } else {
                    "agents.update.success.updated"
                }
                .to_string();
                job.done = true;
                job.success = true;
                job.redirect_to =
                    setup_required.then(|| format!("{}/app/system/skills", state.base_path));
                job.updated_at = Instant::now();
            }
        }
        Err(error) => {
            tracing::error!(%error, agent_id = %entry.id, "Agent update failed");
            finish_update_error(&state, &job_id, "agents.update.error.failed").await;
        }
    }
}

async fn finish_update_error(state: &AppState, job_id: &str, error_key: &str) {
    if let Some(job) = state.agent_update_jobs.lock().await.get_mut(job_id) {
        job.progress = 100;
        job.message_key = error_key.to_string();
        job.done = true;
        job.success = false;
        job.error_key = Some(error_key.to_string());
        job.updated_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn migrated_db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash)
             VALUES ('user-1', 'admin', 'Admin', 'hash')",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO skills (id, display_name, version, is_bundled, setup_complete)
             VALUES ('agent-1', 'Agent', '1.0.0', 0, 1)",
        )
        .execute(&db)
        .await
        .unwrap();
        db
    }

    #[test]
    fn ratings_url_is_derived_only_from_the_marketplace_endpoint() {
        assert_eq!(
            ratings_api_base_url("https://example.test/marketplace/agents"),
            Some("https://example.test".to_string())
        );
        assert_eq!(
            ratings_api_base_url("https://example.test/marketplace/agents/"),
            Some("https://example.test".to_string())
        );
        assert_eq!(ratings_api_base_url("https://example.test/catalogue"), None);
    }

    #[test]
    fn model_validation_rejects_partial_and_unsafe_values() {
        assert!(matches!(
            validate_model("", "model", 0.7),
            Err(ServiceError::Validation(_))
        ));
        assert!(matches!(
            validate_model("provider", "model", f32::NAN),
            Err(ServiceError::Validation(_))
        ));
        assert!(matches!(
            validate_model("provider", "model", 2.1),
            Err(ServiceError::Validation(_))
        ));
        assert!(validate_model("provider", "model", 0.7).is_ok());
    }

    #[tokio::test]
    async fn bundled_agents_cannot_change_auto_update() {
        let db = migrated_db().await;
        sqlx::query("UPDATE skills SET is_bundled = 1 WHERE id = 'agent-1'")
            .execute(&db)
            .await
            .unwrap();
        assert!(matches!(
            set_auto_update(&db, "agent-1", true).await,
            Err(ServiceError::Conflict(_))
        ));
        assert!(matches!(
            set_auto_update(&db, "missing", true).await,
            Err(ServiceError::AgentNotFound)
        ));
    }
}
