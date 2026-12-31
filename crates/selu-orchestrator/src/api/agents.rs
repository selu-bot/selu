use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{
    agents::{
        loader::StepType,
        localization,
        marketplace::{self},
        model,
    },
    api::auth::ApiAdmin,
    capabilities::{
        discovery::{load_discovered_tools, sync_dynamic_tools_for_capability},
        manifest::{CredentialScope, FilesystemPolicy, NetworkMode, ToolSource},
    },
    services::agents as agent_service,
    state::AppState,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/agents", get(list))
        .route("/api/v1/agents/defaults", patch(set_defaults))
        .route("/api/v1/agents/check-updates", post(check_updates))
        .route("/api/v1/agents/install", post(install))
        .route("/api/v1/agents/{agent_id}", get(detail).delete(uninstall))
        .route(
            "/api/v1/agents/{agent_id}/setup",
            get(setup).post(complete_setup),
        )
        .route(
            "/api/v1/agents/{agent_id}/setup/test/{step_id}",
            post(test_setup_step),
        )
        .route(
            "/api/v1/agents/{agent_id}/auto-update",
            patch(toggle_auto_update),
        )
        .route(
            "/api/v1/agents/{agent_id}/permissions",
            put(set_permission).delete(reset_permission),
        )
        .route(
            "/api/v1/agents/{agent_id}/network/access",
            put(set_network_access),
        )
        .route(
            "/api/v1/agents/{agent_id}/network/hosts",
            put(set_network_host).delete(remove_network_host),
        )
        .route("/api/v1/agents/{agent_id}/credentials", put(set_credential))
        .route(
            "/api/v1/agents/{agent_id}/credentials/{scope}/{capability_id}/{name}",
            delete(remove_credential),
        )
        .route(
            "/api/v1/agents/{agent_id}/storage/{entry_id}",
            delete(remove_storage),
        )
        .route(
            "/api/v1/agents/{agent_id}/memory/{memory_id}",
            delete(remove_memory),
        )
        .route(
            "/api/v1/agents/{agent_id}/capabilities/{capability_id}/image",
            post(download_image),
        )
        .route("/api/v1/agents/{agent_id}/rating", put(rate))
        .route(
            "/api/v1/agents/{agent_id}/audience",
            get(audience).put(set_audience),
        )
        .route("/api/v1/users/{user_id}/skills", get(person_skills))
        .route(
            "/api/v1/users/{user_id}/skills/{agent_id}",
            put(set_person_skill),
        )
        .route("/api/v1/agents/updates", post(start_update))
        .route("/api/v1/agents/updates/{job_id}", get(update_status))
}

#[derive(Debug, Serialize)]
struct AgentsResponse {
    installed: Vec<InstalledAgentResponse>,
    marketplace: Vec<MarketplaceAgentResponse>,
    marketplace_error: bool,
    providers: Vec<ProviderResponse>,
    default_model: ModelSelectionResponse,
    default_image_model: ModelSelectionResponse,
    /// The model for small helper jobs. Empty ids mean "use the main model".
    default_utility_model: ModelSelectionResponse,
    /// Whether pictures from skills are given to the main model: `auto`,
    /// `on` or `off` (see `llm::tool_pictures`).
    tool_pictures: &'static str,
    /// What that comes to with the main model chosen right now.
    tool_pictures_shown: bool,
    /// How a PDF reaches the main model: `auto`, `text` or `tools` (see
    /// `documents::reading`).
    documents: &'static str,
    /// Whether, with the main model chosen right now and `auto`, a short
    /// PDF goes to the model as the file it is.
    documents_as_file: bool,
}

#[derive(Debug, Serialize)]
struct InstalledAgentResponse {
    id: String,
    name: String,
    version: String,
    capability_count: usize,
    is_bundled: bool,
    setup_complete: bool,
    auto_update: bool,
    update_available: bool,
    marketplace_version: String,
    /// Who it is for: `everyone` or `chosen`.
    audience: String,
    /// How many people have it when it is for chosen people.
    people_count: usize,
}

#[derive(Debug, Serialize)]
struct MarketplaceAgentResponse {
    id: String,
    name: String,
    description: String,
    version: String,
    author: String,
    is_installed: bool,
    installed_version: String,
    update_available: bool,
    entry_json: String,
    average_rating: Option<f64>,
    rating_count: Option<u32>,
}

#[derive(Debug, Serialize)]
struct ProviderResponse {
    id: String,
    display_name: String,
}

#[derive(Debug, Serialize)]
struct ModelSelectionResponse {
    provider_id: String,
    model_id: String,
    temperature: Option<f32>,
}

#[derive(Debug, Serialize)]
struct AgentDetailResponse {
    id: String,
    name: String,
    version: String,
    is_bundled: bool,
    setup_complete: bool,
    auto_update: bool,
    overview: OverviewResponse,
    capabilities: Vec<CapabilityResponse>,
    builtin_permissions: Vec<ToolResponse>,
    storage: Vec<StorageResponse>,
    memory: Vec<MemoryResponse>,
    network_log: Vec<NetworkLogResponse>,
}

#[derive(Debug, Serialize)]
struct OverviewResponse {
    capability_count: usize,
    storage_count: usize,
    memory_count: usize,
    network_request_count: usize,
    permissions_allow_count: usize,
    permissions_ask_count: usize,
    permissions_block_count: usize,
    secrets_set_count: usize,
    secrets_missing_count: usize,
}

#[derive(Debug, Serialize)]
struct CapabilityResponse {
    id: String,
    image_status: String,
    effective_network_mode: String,
    network_access_policy: String,
    host_policies: Vec<HostPolicyResponse>,
    filesystem: String,
    max_memory_mb: u32,
    max_cpu_percent: u32,
    pids_limit: u32,
    tools: Vec<ToolResponse>,
    credentials: Vec<CredentialResponse>,
}

#[derive(Debug, Serialize)]
struct HostPolicyResponse {
    host: String,
    policy: String,
    source: String,
    removable: bool,
}

#[derive(Debug, Serialize)]
struct ToolResponse {
    capability_id: String,
    name: String,
    display_name: String,
    description: String,
    policy: String,
    global_default: String,
    has_override: bool,
    /// The tool asks by itself, whatever is set — Allow cannot be chosen:
    /// `per_recipient` (until the person said "just do it" for that one
    /// recipient) or `always`. `null` for every other tool.
    asks: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct CredentialResponse {
    capability_id: String,
    name: String,
    scope: String,
    description: String,
    required: bool,
    is_set: bool,
    set_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct StorageResponse {
    id: String,
    user_id: String,
    key: String,
    value: String,
    updated_at: String,
}

#[derive(Debug, Serialize)]
struct MemoryResponse {
    id: String,
    user_id: String,
    memory: String,
    tags: String,
    source: String,
    updated_at: String,
}

#[derive(Debug, Serialize)]
struct NetworkLogResponse {
    capability_id: String,
    method: String,
    host: String,
    port: i32,
    allowed: bool,
    created_at: String,
}

#[derive(Debug, Serialize)]
struct SetupResponse {
    agent_id: String,
    agent_name: String,
    update_flow: bool,
    steps: Vec<SetupStepResponse>,
    permissions: Vec<SetupPermissionResponse>,
    discovery_warning: bool,
    providers: Vec<ProviderResponse>,
}

#[derive(Debug, Serialize)]
struct SetupStepResponse {
    id: String,
    kind: String,
    label: String,
    description: String,
    default_value: String,
    validation: String,
}

#[derive(Debug, Serialize)]
struct SetupPermissionResponse {
    key: String,
    capability_id: String,
    tool_name: String,
    display_name: String,
    description: String,
    recommended: String,
    /// As on a tool: `per_recipient`, `always` or `null`.
    asks: Option<&'static str>,
}

#[derive(Debug, Deserialize)]
struct SetupQuery {
    flow: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetupSubmitRequest {
    #[serde(default)]
    values: HashMap<String, String>,
    flow: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetupTestRequest {
    #[serde(default)]
    values: HashMap<String, String>,
}

#[derive(Debug, Serialize)]
struct SetupTestResponse {
    ok: bool,
    status: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct InstallRequest {
    entry_json: String,
    /// Who the new skill is for. Left out, it is for everyone.
    #[serde(default)]
    audience: Option<String>,
    #[serde(default)]
    user_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AudienceRequest {
    audience: String,
    #[serde(default)]
    user_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PersonSkillRequest {
    has: bool,
}

/// One skill as it stands for one person.
#[derive(Debug, Serialize)]
struct PersonSkillResponse {
    id: String,
    name: String,
    has: bool,
    /// `everyone` or `chosen`.
    audience: String,
}

#[derive(Debug, Serialize)]
struct PersonSkillsResponse {
    skills: Vec<PersonSkillResponse>,
}

#[derive(Debug, Deserialize)]
struct DefaultsRequest {
    provider_id: Option<String>,
    model_id: Option<String>,
    temperature: Option<f32>,
    image_provider_id: Option<String>,
    image_model_id: Option<String>,
    /// Set both to choose the utility model; send both empty to go back to
    /// the main model for helper jobs.
    utility_provider_id: Option<String>,
    utility_model_id: Option<String>,
    /// `auto`, `on` or `off`: whether pictures from skills are given to the
    /// main model.
    tool_pictures: Option<String>,
    /// `auto`, `text` or `tools`: how a PDF reaches the main model.
    #[serde(default)]
    documents: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ToggleRequest {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct PermissionRequest {
    capability_id: String,
    tool_name: String,
    policy: Option<String>,
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct NetworkAccessRequest {
    capability_id: String,
    access: String,
}

#[derive(Debug, Deserialize)]
struct NetworkHostRequest {
    capability_id: String,
    host: String,
    policy: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CredentialRequest {
    capability_id: String,
    credential_name: String,
    scope: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct RatingRequest {
    rating: u8,
}

#[derive(Debug, Serialize)]
struct OperationResponse {
    ok: bool,
}

#[derive(Debug, Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: &'static str,
}

fn error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (
        status,
        Json(ErrorEnvelope {
            error: ErrorBody { code, message },
        }),
    )
        .into_response()
}

async fn list(admin: ApiAdmin, State(state): State<AppState>) -> Response {
    let access = crate::agents::access::Access::load(&state.db)
        .await
        .unwrap_or_default();
    let audience_of = |id: &str| {
        if access.is_restricted(id) {
            (
                crate::agents::access::CHOSEN.to_string(),
                access.people_count(id),
            )
        } else {
            (crate::agents::access::EVERYONE.to_string(), 0)
        }
    };
    let agents_map = state.skills.load();
    let mut installed = Vec::new();
    for definition in agents_map.values() {
        let row = sqlx::query!(
            "SELECT version, is_bundled, setup_complete, auto_update FROM skills WHERE id = ?",
            definition.id
        )
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
        installed.push(InstalledAgentResponse {
            id: definition.id.clone(),
            name: definition.localized_name(&admin.language),
            version: row
                .as_ref()
                .map(|row| row.version.clone())
                .unwrap_or_default(),
            capability_count: definition.capability_manifests.len(),
            is_bundled: row.as_ref().is_some_and(|row| row.is_bundled != 0),
            setup_complete: row.as_ref().is_none_or(|row| row.setup_complete != 0),
            auto_update: row.as_ref().is_some_and(|row| row.auto_update != 0),
            update_available: false,
            marketplace_version: String::new(),
            audience: audience_of(&definition.id).0,
            people_count: audience_of(&definition.id).1,
        });
    }
    drop(agents_map);

    let pending = sqlx::query!(
        r#"SELECT id AS "id!", display_name, version, is_bundled, auto_update
           FROM skills WHERE setup_complete = 0"#
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    for row in pending {
        if installed.iter().any(|agent| agent.id == row.id) {
            continue;
        }
        let (audience, people_count) = audience_of(&row.id);
        installed.push(InstalledAgentResponse {
            audience,
            people_count,
            id: row.id,
            name: row.display_name,
            version: row.version,
            capability_count: 0,
            is_bundled: row.is_bundled != 0,
            setup_complete: false,
            auto_update: row.auto_update != 0,
            update_available: false,
            marketplace_version: String::new(),
        });
    }
    installed.sort_by(|left, right| left.name.cmp(&right.name));

    let installed_versions = installed
        .iter()
        .map(|agent| (agent.id.clone(), agent.version.clone()))
        .collect::<HashMap<_, _>>();
    let (marketplace_agents, marketplace_error) =
        match marketplace::fetch_catalogue(&state.config.marketplace_url).await {
            Ok(catalogue) => {
                let agents = catalogue
                    .agents
                    .iter()
                    .map(|entry| {
                        let installed_version = installed_versions
                            .get(&entry.id)
                            .cloned()
                            .unwrap_or_default();
                        let is_installed = installed_versions.contains_key(&entry.id);
                        let update_available = is_installed
                            && marketplace::is_newer_version(&installed_version, &entry.version);
                        MarketplaceAgentResponse {
                            id: entry.id.clone(),
                            name: entry.localized_name(&admin.language),
                            description: entry.localized_description(&admin.language),
                            version: entry.version.clone(),
                            author: entry.author.clone(),
                            is_installed,
                            installed_version,
                            update_available,
                            entry_json: serde_json::to_string(entry).unwrap_or_default(),
                            average_rating: entry.average_rating,
                            rating_count: entry.rating_count,
                        }
                    })
                    .collect::<Vec<_>>();
                for item in &agents {
                    if let Some(agent) = installed.iter_mut().find(|agent| agent.id == item.id) {
                        agent.update_available = item.update_available;
                        agent.marketplace_version = item.version.clone();
                    }
                }
                (agents, false)
            }
            Err(fetch_error) => {
                tracing::warn!(error = %fetch_error, "Failed to load agent marketplace");
                (Vec::new(), true)
            }
        };

    let default = model::get_global_default(&state.db).await.ok().flatten();
    let default_image = model::get_global_image_default(&state.db)
        .await
        .ok()
        .flatten();
    let default_utility = model::get_utility_default(&state.db).await.ok().flatten();
    let tool_pictures = model::get_tool_pictures(&state.db).await;
    let documents = crate::documents::reading::get_reading(&state.db).await;
    Json(AgentsResponse {
        documents: documents.as_str(),
        documents_as_file: default.as_ref().is_some_and(|selection| {
            crate::documents::reading::takes_pdf(&selection.provider_id, &selection.model_id)
        }),
        tool_pictures: tool_pictures.as_str(),
        tool_pictures_shown: default.as_ref().is_some_and(|selection| {
            tool_pictures.shows_to(&selection.provider_id, &selection.model_id)
        }),
        installed,
        marketplace: marketplace_agents,
        marketplace_error,
        providers: load_providers(&state).await,
        default_model: default
            .map(|selection| ModelSelectionResponse {
                provider_id: selection.provider_id,
                model_id: selection.model_id,
                temperature: Some(selection.temperature),
            })
            .unwrap_or(ModelSelectionResponse {
                provider_id: String::new(),
                model_id: String::new(),
                temperature: Some(0.7),
            }),
        default_image_model: default_image
            .map(|selection| ModelSelectionResponse {
                provider_id: selection.provider_id,
                model_id: selection.model_id,
                temperature: None,
            })
            .unwrap_or(ModelSelectionResponse {
                provider_id: String::new(),
                model_id: String::new(),
                temperature: None,
            }),
        default_utility_model: default_utility
            .map(|selection| ModelSelectionResponse {
                provider_id: selection.provider_id,
                model_id: selection.model_id,
                temperature: None,
            })
            .unwrap_or(ModelSelectionResponse {
                provider_id: String::new(),
                model_id: String::new(),
                temperature: None,
            }),
    })
    .into_response()
}

async fn detail(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    let definition = {
        let agents = state.skills.load();
        agents.get(&agent_id).cloned()
    };
    let Some(definition) = definition else {
        return error(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            "That skill is no longer installed.",
        );
    };
    let metadata = sqlx::query!(
        "SELECT version, is_bundled, setup_complete, auto_update FROM skills WHERE id = ?",
        agent_id
    )
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();

    // Policies are keyed by capability and tool, so one lookup of each kind
    // covers this skill's tools and the built-in ones.
    let global_policies = crate::permissions::tool_policy::get_global_policies(&state.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|policy| {
            (
                (policy.capability_id, policy.tool_name),
                policy.policy.as_str().to_string(),
            )
        })
        .collect::<HashMap<_, _>>();
    let personal_policies =
        crate::permissions::tool_policy::get_user_policies(&state.db, &admin.user_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|policy| {
                (
                    (policy.capability_id, policy.tool_name),
                    policy.policy.as_str().to_string(),
                )
            })
            .collect::<HashMap<_, _>>();
    let access_overrides = crate::permissions::network_policy::get_user_access_overrides_for_agent(
        &state.db,
        &admin.user_id,
        &agent_id,
    )
    .await
    .unwrap_or_default();
    let mut host_overrides =
        HashMap::<String, Vec<(String, crate::permissions::network_policy::HostPolicy)>>::new();
    for row in crate::permissions::network_policy::get_user_host_overrides_for_agent(
        &state.db,
        &admin.user_id,
        &agent_id,
    )
    .await
    .unwrap_or_default()
    {
        host_overrides
            .entry(row.capability_id)
            .or_default()
            .push((row.host, row.policy));
    }

    let mut capabilities = Vec::new();
    for (capability_id, manifest) in &definition.capability_manifests {
        let image_status = match state
            .capabilities
            .is_image_available(&agent_id, &manifest.image)
            .await
        {
            Ok(true) => "available",
            Ok(false) => "missing",
            Err(_) => "unknown",
        };
        let override_access = access_overrides.get(capability_id).copied();
        let overrides = host_overrides
            .get(capability_id)
            .cloned()
            .unwrap_or_default();
        let effective = crate::permissions::network_policy::build_effective_policy(
            &manifest.network,
            override_access,
            &overrides,
        );
        let override_map = overrides.into_iter().collect::<HashMap<_, _>>();
        let mut host_policies = manifest
            .network
            .hosts
            .iter()
            .map(|host| {
                let host = host.to_ascii_lowercase();
                HostPolicyResponse {
                    policy: if matches!(
                        override_map.get(&host),
                        Some(crate::permissions::network_policy::HostPolicy::Deny)
                    ) {
                        "deny".to_string()
                    } else {
                        "allow".to_string()
                    },
                    host,
                    source: "default".to_string(),
                    removable: false,
                }
            })
            .collect::<Vec<_>>();
        for (host, policy) in &override_map {
            if manifest
                .network
                .hosts
                .iter()
                .any(|default| default.eq_ignore_ascii_case(host))
            {
                continue;
            }
            host_policies.push(HostPolicyResponse {
                host: host.clone(),
                policy: match policy {
                    crate::permissions::network_policy::HostPolicy::Allow => "allow",
                    crate::permissions::network_policy::HostPolicy::Deny => "deny",
                }
                .to_string(),
                source: "custom".to_string(),
                removable: true,
            });
        }
        host_policies.sort_by(|left, right| left.host.cmp(&right.host));

        let tool_definitions = if manifest.tool_source == ToolSource::Dynamic {
            load_discovered_tools(&state.db, &agent_id, capability_id)
                .await
                .unwrap_or_default()
        } else {
            manifest.tools.clone()
        };
        let tools = tool_definitions
            .iter()
            .map(|tool| {
                tool_response(
                    &definition,
                    capability_id,
                    &tool.name,
                    &tool.description,
                    &admin.language,
                    &global_policies,
                    &personal_policies,
                    tool.asks(),
                )
            })
            .collect();

        let mut credentials = Vec::new();
        for credential in &manifest.credentials {
            let (scope, row) = match credential.scope {
                CredentialScope::System => (
                    "system",
                    sqlx::query(
                        "SELECT created_at FROM system_credentials WHERE capability_id = ? AND credential_name = ?",
                    )
                    .bind(capability_id)
                    .bind(&credential.name)
                    .fetch_optional(&state.db)
                    .await
                    .ok()
                    .flatten(),
                ),
                CredentialScope::User => (
                    "user",
                    sqlx::query(
                        "SELECT created_at FROM user_credentials WHERE user_id = ? AND capability_id = ? AND credential_name = ?",
                    )
                    .bind(&admin.user_id)
                    .bind(capability_id)
                    .bind(&credential.name)
                    .fetch_optional(&state.db)
                    .await
                    .ok()
                    .flatten(),
                ),
            };
            let set_at = row.and_then(|row| row.try_get("created_at").ok());
            credentials.push(CredentialResponse {
                capability_id: capability_id.clone(),
                name: credential.name.clone(),
                scope: scope.to_string(),
                description: localization::localized_credential_description(
                    &definition,
                    capability_id,
                    &credential.name,
                    &credential.description,
                    &admin.language,
                ),
                required: credential.required,
                is_set: set_at.is_some(),
                set_at,
            });
        }

        capabilities.push(CapabilityResponse {
            id: capability_id.clone(),
            image_status: image_status.to_string(),
            effective_network_mode: match effective.mode {
                NetworkMode::None => "none",
                NetworkMode::Allowlist => "allowlist",
                NetworkMode::Any => "any",
            }
            .to_string(),
            network_access_policy: match override_access {
                Some(crate::permissions::network_policy::NetworkAccessPolicy::Deny) => "deny",
                _ => "allow",
            }
            .to_string(),
            host_policies,
            filesystem: match manifest.filesystem {
                FilesystemPolicy::None => "none",
                FilesystemPolicy::Temp => "temp",
                FilesystemPolicy::Workspace => "workspace",
            }
            .to_string(),
            max_memory_mb: manifest.resources.max_memory_mb,
            max_cpu_percent: (manifest.resources.max_cpu_fraction * 100.0).round() as u32,
            pids_limit: manifest.resources.pids_limit,
            tools,
            credentials,
        });
    }
    capabilities.sort_by(|left, right| left.id.cmp(&right.id));

    let builtin_permissions = builtin_tools(&agent_id, &admin.language)
        .into_iter()
        .map(|(name, display_name, description)| {
            let capability_id = crate::permissions::tool_policy::BUILTIN_CAPABILITY_ID;
            let key = (capability_id.to_string(), name.to_string());
            let global_default = global_policies
                .get(&key)
                .cloned()
                .unwrap_or_else(|| "not set".to_string());
            let personal = personal_policies.get(&key).cloned();
            ToolResponse {
                capability_id: capability_id.to_string(),
                name: name.to_string(),
                display_name: display_name.to_string(),
                description: description.to_string(),
                policy: personal.clone().unwrap_or_else(|| global_default.clone()),
                global_default,
                has_override: personal.is_some(),
                asks: None,
            }
        })
        .collect::<Vec<_>>();

    let storage = load_storage(&state, &agent_id).await;
    let memory = load_memory(&state, &agent_id).await;
    let network_log = load_network_log(
        &state,
        &definition
            .capability_manifests
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
    )
    .await;

    let mut allow = 0;
    let mut ask = 0;
    let mut block = 0;
    for tool in capabilities
        .iter()
        .flat_map(|capability| capability.tools.iter())
        .chain(builtin_permissions.iter())
    {
        match tool.policy.as_str() {
            "allow" => allow += 1,
            "ask" => ask += 1,
            _ => block += 1,
        }
    }
    let secrets_set = capabilities
        .iter()
        .flat_map(|capability| capability.credentials.iter())
        .filter(|credential| credential.is_set)
        .count();
    let secrets_total = capabilities
        .iter()
        .map(|capability| capability.credentials.len())
        .sum::<usize>();

    Json(AgentDetailResponse {
        id: agent_id,
        name: definition.localized_name(&admin.language),
        version: metadata
            .as_ref()
            .map(|row| row.version.clone())
            .unwrap_or_default(),
        is_bundled: metadata.as_ref().is_some_and(|row| row.is_bundled != 0),
        setup_complete: metadata.as_ref().is_none_or(|row| row.setup_complete != 0),
        auto_update: metadata.as_ref().is_some_and(|row| row.auto_update != 0),
        overview: OverviewResponse {
            capability_count: capabilities.len(),
            storage_count: storage.len(),
            memory_count: memory.len(),
            network_request_count: network_log.len(),
            permissions_allow_count: allow,
            permissions_ask_count: ask,
            permissions_block_count: block,
            secrets_set_count: secrets_set,
            secrets_missing_count: secrets_total.saturating_sub(secrets_set),
        },
        capabilities,
        builtin_permissions,
        storage,
        memory,
        network_log,
    })
    .into_response()
}

async fn setup(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    Query(query): Query<SetupQuery>,
    State(state): State<AppState>,
) -> Response {
    let path = std::path::Path::new(&state.config.installed_agents_dir).join(&agent_id);
    let definition = match crate::agents::capability_keys::load(&state.db, &agent_id, &path).await {
        Ok(definition) => definition,
        Err(load_error) => {
            tracing::warn!(error = %load_error, agent_id, "Failed to load agent setup");
            return error(
                StatusCode::NOT_FOUND,
                "agent_setup_not_found",
                "Setup details for that skill could not be loaded.",
            );
        }
    };
    let steps = definition
        .install_steps
        .iter()
        .map(|step| SetupStepResponse {
            id: step.id.clone(),
            kind: match step.step_type {
                StepType::Input => "input",
                StepType::Test => "test",
            }
            .to_string(),
            label: localization::localized_install_step_label(&definition, step, &admin.language),
            description: localization::localized_install_step_description(
                &definition,
                step,
                &admin.language,
            ),
            default_value: step.default.clone().unwrap_or_default(),
            validation: step.validation.clone().unwrap_or_default(),
        })
        .collect();
    let mut permissions = Vec::new();
    let mut discovery_warning = false;
    for (capability_id, manifest) in &definition.capability_manifests {
        let tools = if manifest.tool_source == ToolSource::Dynamic {
            if sync_dynamic_tools_for_capability(
                &state.db,
                &state.capabilities,
                &state.credentials,
                &agent_id,
                capability_id,
                manifest,
                &definition.capability_manifests,
            )
            .await
            .is_err()
            {
                discovery_warning = true;
            }
            load_discovered_tools(&state.db, &agent_id, capability_id)
                .await
                .unwrap_or_default()
        } else {
            manifest.tools.clone()
        };
        for tool in tools {
            let key = format!("{}_{}", capability_id, tool.name).replace('-', "_");
            permissions.push(SetupPermissionResponse {
                key,
                capability_id: capability_id.clone(),
                tool_name: tool.name.clone(),
                display_name: localization::localized_tool_display_name(
                    &definition,
                    capability_id,
                    &tool.name,
                    &tool.name.replace('_', " "),
                    &admin.language,
                ),
                description: localization::localized_tool_description(
                    &definition,
                    capability_id,
                    &tool.name,
                    &tool.description,
                    &admin.language,
                ),
                recommended: shown_policy(tool.effective_recommended_policy(), tool.asks()),
                asks: tool.asks().map(|asks| asks.as_str()),
            });
        }
    }
    Json(SetupResponse {
        agent_id,
        agent_name: definition.localized_name(&admin.language),
        update_flow: query.flow.as_deref() == Some("update"),
        steps,
        permissions,
        discovery_warning,
        providers: load_providers(&state).await,
    })
    .into_response()
}

async fn install(
    _admin: ApiAdmin,
    State(state): State<AppState>,
    Json(request): Json<InstallRequest>,
) -> Response {
    use crate::agents::access;
    // Who it is for is checked before anything is fetched, so a wrong choice
    // never leaves a skill behind that is open to everyone.
    let audience = request.audience.as_deref().unwrap_or(access::EVERYONE);
    if audience != access::EVERYONE && audience != access::CHOSEN {
        return access_error(access::AccessError::UnknownAudience);
    }
    if audience == access::CHOSEN {
        for user_id in &request.user_ids {
            match access::person_exists(&state.db, user_id).await {
                Ok(true) => {}
                Ok(false) => return access_error(access::AccessError::PersonNotFound),
                Err(error) => return access_error(access::AccessError::Other(error)),
            }
        }
    }
    let skill_id = match agent_service::install_agent(&state, &request.entry_json).await {
        Ok(outcome) => outcome.skill_id,
        Err(error) => return ApiError(error).into_response(),
    };
    if audience == access::CHOSEN {
        match access::set_audience(&state.db, &skill_id, audience, &request.user_ids).await {
            Ok(change) => follow_change(&state, &skill_id, &change).await,
            Err(error) => return access_error(error),
        }
    }
    (StatusCode::CREATED, Json(OperationResponse { ok: true })).into_response()
}

/// Make watches, questions and cards follow a change of who has a skill.
async fn follow_change(state: &AppState, skill_id: &str, change: &crate::agents::access::Change) {
    let Some(skill) = crate::agents::access::definition(state, skill_id).await else {
        return;
    };
    if let Err(error) = crate::agents::access::follow(state, &skill, change).await {
        tracing::error!(
            skill_id,
            "Could not follow a change of who has a skill: {error:#}"
        );
    }
}

fn access_error(access_error: crate::agents::access::AccessError) -> Response {
    use crate::agents::access::AccessError;
    match access_error {
        AccessError::SkillNotFound => error(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            "That skill does not exist.",
        ),
        AccessError::PersonNotFound => error(
            StatusCode::NOT_FOUND,
            "person_not_found",
            "That person does not exist.",
        ),
        AccessError::NotRestrictable => error(
            StatusCode::CONFLICT,
            "skill_for_everyone_always",
            "What every Selu can do by itself is always for everyone.",
        ),
        AccessError::UnknownAudience => error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is invalid.",
        ),
        AccessError::Other(failure) => {
            tracing::error!("Could not change who has a skill: {failure:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "The request could not be completed.",
            )
        }
    }
}

/// Who a skill is for, with every person on this Selu.
async fn audience(
    _admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    use crate::agents::access;
    match access::installed(&state.db, &agent_id).await {
        Ok(true) => {}
        Ok(false) => return access_error(access::AccessError::SkillNotFound),
        Err(failure) => return access_error(access::AccessError::Other(failure)),
    }
    match access::audience_of(&state.db, &agent_id).await {
        Ok(audience) => Json(audience).into_response(),
        Err(failure) => access_error(access::AccessError::Other(failure)),
    }
}

/// Say who a skill is for: everyone, or exactly the chosen people.
async fn set_audience(
    _admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<AudienceRequest>,
) -> Response {
    use crate::agents::access;
    match access::set_audience(&state.db, &agent_id, &request.audience, &request.user_ids).await {
        Ok(change) => follow_change(&state, &agent_id, &change).await,
        Err(failure) => return access_error(failure),
    }
    match access::audience_of(&state.db, &agent_id).await {
        Ok(audience) => Json(audience).into_response(),
        Err(failure) => access_error(access::AccessError::Other(failure)),
    }
}

async fn skills_of_person(
    state: &AppState,
    user_id: &str,
    language: &str,
) -> Result<PersonSkillsResponse, crate::agents::access::AccessError> {
    use crate::agents::access;
    if !access::person_exists(&state.db, user_id).await? {
        return Err(access::AccessError::PersonNotFound);
    }
    let who = access::Access::load(&state.db).await?;
    let rows = sqlx::query!(
        r#"SELECT id AS "id!", display_name FROM skills WHERE is_bundled = 0 ORDER BY id"#
    )
    .fetch_all(&state.db)
    .await?;
    let loaded = state.skills.load();
    let mut skills: Vec<PersonSkillResponse> = rows
        .into_iter()
        .map(|row| PersonSkillResponse {
            name: loaded
                .get(&row.id)
                .map(|skill| skill.localized_name(language))
                .unwrap_or(row.display_name),
            has: who.allows(&row.id, user_id),
            audience: if who.is_restricted(&row.id) {
                access::CHOSEN
            } else {
                access::EVERYONE
            }
            .to_string(),
            id: row.id,
        })
        .collect();
    skills.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(PersonSkillsResponse { skills })
}

/// The installed skills, and which of them one person has.
async fn person_skills(
    admin: ApiAdmin,
    Path(user_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    match skills_of_person(&state, &user_id, &admin.language).await {
        Ok(skills) => Json(skills).into_response(),
        Err(failure) => access_error(failure),
    }
}

/// Give one person a skill, or take it from them.
async fn set_person_skill(
    admin: ApiAdmin,
    Path((user_id, agent_id)): Path<(String, String)>,
    State(state): State<AppState>,
    Json(request): Json<PersonSkillRequest>,
) -> Response {
    use crate::agents::access;
    match access::set_for_person(&state.db, &agent_id, &user_id, request.has).await {
        Ok(change) => follow_change(&state, &agent_id, &change).await,
        Err(failure) => return access_error(failure),
    }
    match skills_of_person(&state, &user_id, &admin.language).await {
        Ok(skills) => Json(skills).into_response(),
        Err(failure) => access_error(failure),
    }
}

async fn complete_setup(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<SetupSubmitRequest>,
) -> Response {
    let _flow = request.flow;
    operation_response(
        agent_service::complete_setup(&state, &admin.user_id, &agent_id, &request.values).await,
    )
}

async fn test_setup_step(
    _admin: ApiAdmin,
    Path((agent_id, step_id)): Path<(String, String)>,
    State(state): State<AppState>,
    Json(request): Json<SetupTestRequest>,
) -> Response {
    let path = std::path::Path::new(&state.config.installed_agents_dir).join(&agent_id);
    let definition = match crate::agents::capability_keys::load(&state.db, &agent_id, &path).await {
        Ok(definition) => definition,
        Err(_) => {
            return error(
                StatusCode::NOT_FOUND,
                "agent_setup_not_found",
                "Setup details for that skill could not be loaded.",
            );
        }
    };
    let Some(step) = definition
        .install_steps
        .iter()
        .find(|step| step.id == step_id)
    else {
        return error(
            StatusCode::NOT_FOUND,
            "setup_step_not_found",
            "That setup check no longer exists.",
        );
    };
    let Some(test) = step.request.as_ref() else {
        return error(
            StatusCode::BAD_REQUEST,
            "setup_step_not_testable",
            "That setup item does not have a connection check.",
        );
    };
    let mut url = test.url.clone();
    for (key, value) in request.values {
        let key = key.strip_prefix("step_").unwrap_or(&key);
        url = url.replace(&format!("{{{{{key}}}}}"), &value);
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "setup_check_failed",
                "The connection check could not be started.",
            );
        }
    };
    let result = match test.method.to_ascii_uppercase().as_str() {
        "GET" => client.get(url).send().await,
        "POST" => client.post(url).send().await,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "setup_check_not_supported",
                "That type of connection check is not supported.",
            );
        }
    };
    match result {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = status == test.expect_status;
            let response = Json(SetupTestResponse {
                ok,
                status: Some(status),
            });
            if ok {
                response.into_response()
            } else {
                (StatusCode::BAD_GATEWAY, response).into_response()
            }
        }
        Err(check_error) => {
            tracing::warn!(error = %check_error, "Agent setup connection check failed");
            (
                StatusCode::BAD_GATEWAY,
                Json(SetupTestResponse {
                    ok: false,
                    status: None,
                }),
            )
                .into_response()
        }
    }
}

async fn set_defaults(
    _admin: ApiAdmin,
    State(state): State<AppState>,
    Json(request): Json<DefaultsRequest>,
) -> Response {
    match (request.provider_id, request.model_id) {
        (Some(provider_id), Some(model_id)) => {
            if let Err(error) = agent_service::set_default_model(
                &state.db,
                &provider_id,
                &model_id,
                request.temperature.unwrap_or(0.7),
            )
            .await
            {
                return ApiError(error).into_response();
            }
        }
        (None, None) => {}
        _ => {
            return ApiError(agent_service::ServiceError::Validation(
                "provider and model must be set together",
            ))
            .into_response();
        }
    }
    match (request.utility_provider_id, request.utility_model_id) {
        (Some(provider_id), Some(model_id)) => {
            if let Err(error) =
                agent_service::set_default_utility_model(&state.db, &provider_id, &model_id).await
            {
                return ApiError(error).into_response();
            }
        }
        (None, None) => {}
        _ => {
            return ApiError(agent_service::ServiceError::Validation(
                "utility provider and model must be set together",
            ))
            .into_response();
        }
    }
    if let Some(choice) = request.tool_pictures {
        if let Err(error) = agent_service::set_tool_pictures(&state.db, &choice).await {
            return ApiError(error).into_response();
        }
    }
    if let Some(choice) = request.documents {
        if let Err(error) = agent_service::set_documents(&state.db, &choice).await {
            return ApiError(error).into_response();
        }
    }
    match (request.image_provider_id, request.image_model_id) {
        (Some(provider_id), Some(model_id)) => operation_response(
            agent_service::set_default_image_model(&state.db, &provider_id, &model_id).await,
        ),
        (None, None) => StatusCode::NO_CONTENT.into_response(),
        _ => ApiError(agent_service::ServiceError::Validation(
            "image provider and model must be set together",
        ))
        .into_response(),
    }
}

async fn toggle_auto_update(
    _admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<ToggleRequest>,
) -> Response {
    operation_response(agent_service::set_auto_update(&state.db, &agent_id, request.enabled).await)
}

async fn set_permission(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<PermissionRequest>,
) -> Response {
    let Some(policy) = request.policy else {
        return ApiError(agent_service::ServiceError::Validation(
            "permission policy is required",
        ))
        .into_response();
    };
    operation_response(
        agent_service::set_permission(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.tool_name,
            &policy,
            request.scope.as_deref().unwrap_or("user"),
        )
        .await,
    )
}

async fn reset_permission(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<PermissionRequest>,
) -> Response {
    operation_response(
        agent_service::reset_permission(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.tool_name,
        )
        .await,
    )
}

async fn set_network_access(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<NetworkAccessRequest>,
) -> Response {
    operation_response(
        agent_service::set_network_access(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.access,
        )
        .await,
    )
}

async fn set_network_host(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<NetworkHostRequest>,
) -> Response {
    operation_response(
        agent_service::set_network_host(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.host,
            request.policy.as_deref().unwrap_or("allow"),
        )
        .await,
    )
}

async fn remove_network_host(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<NetworkHostRequest>,
) -> Response {
    operation_response(
        agent_service::remove_network_host(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.host,
        )
        .await,
    )
}

async fn set_credential(
    admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<CredentialRequest>,
) -> Response {
    operation_response(
        agent_service::set_credential(
            &state,
            &admin.user_id,
            &agent_id,
            &request.capability_id,
            &request.credential_name,
            &request.scope,
            &request.value,
        )
        .await,
    )
}

async fn remove_credential(
    admin: ApiAdmin,
    Path((agent_id, scope, capability_id, name)): Path<(String, String, String, String)>,
    State(state): State<AppState>,
) -> Response {
    operation_response(
        agent_service::remove_credential(
            &state,
            &admin.user_id,
            &agent_id,
            &capability_id,
            &name,
            &scope,
        )
        .await,
    )
}

async fn remove_storage(
    _admin: ApiAdmin,
    Path((agent_id, entry_id)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Response {
    operation_response(agent_service::remove_storage(&state.db, &agent_id, &entry_id).await)
}

async fn remove_memory(
    _admin: ApiAdmin,
    Path((agent_id, memory_id)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Response {
    operation_response(agent_service::remove_memory(&state.db, &agent_id, &memory_id).await)
}

async fn download_image(
    _admin: ApiAdmin,
    Path((agent_id, capability_id)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Response {
    match agent_service::download_capability_image(&state, &agent_id, &capability_id).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

async fn rate(
    _admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
    Json(request): Json<RatingRequest>,
) -> Response {
    operation_response(agent_service::submit_rating(&state, &agent_id, request.rating).await)
}

async fn uninstall(
    _admin: ApiAdmin,
    Path(agent_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    operation_response(agent_service::uninstall_agent(&state, &agent_id).await)
}

async fn check_updates(_admin: ApiAdmin, State(state): State<AppState>) -> Response {
    match agent_service::check_updates(&state).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

async fn start_update(
    admin: ApiAdmin,
    State(state): State<AppState>,
    Json(request): Json<InstallRequest>,
) -> Response {
    match agent_service::start_update(&state, &admin.user_id, &admin.language, &request.entry_json)
        .await
    {
        Ok(job_id) => Json(serde_json::json!({ "job_id": job_id })).into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

async fn update_status(
    admin: ApiAdmin,
    Path(job_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    match agent_service::update_status(&state, &admin.user_id, &job_id).await {
        Ok(job) => Json(job).into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

fn tool_response(
    definition: &crate::agents::loader::SkillDefinition,
    capability_id: &str,
    name: &str,
    description: &str,
    language: &str,
    global: &HashMap<(String, String), String>,
    personal: &HashMap<(String, String), String>,
    asks: Option<crate::capabilities::manifest::Asks>,
) -> ToolResponse {
    let key = (capability_id.to_string(), name.to_string());
    // An Allow somebody stored for a tool that asks by itself is not what
    // happens: shown is what does.
    let global_default = global
        .get(&key)
        .map(|policy| shown_policy(policy, asks))
        .unwrap_or_else(|| "not set".to_string());
    let personal_value = personal.get(&key).map(|policy| shown_policy(policy, asks));
    ToolResponse {
        capability_id: capability_id.to_string(),
        name: name.to_string(),
        display_name: localization::localized_tool_display_name(
            definition,
            capability_id,
            name,
            &name.replace('_', " "),
            language,
        ),
        description: localization::localized_tool_description(
            definition,
            capability_id,
            name,
            description,
            language,
        ),
        policy: personal_value
            .clone()
            .unwrap_or_else(|| global_default.clone()),
        global_default,
        has_override: personal_value.is_some(),
        asks: asks.map(|asks| asks.as_str()),
    }
}

/// A stored policy as a client is shown it: for a tool that asks by
/// itself, Allow reads as Ask — that is how its calls are treated.
fn shown_policy(policy: &str, asks: Option<crate::capabilities::manifest::Asks>) -> String {
    if asks.is_some() && policy == "allow" {
        "ask".to_string()
    } else {
        policy.to_string()
    }
}

/// The built-in tools whose policy can be changed, named and described in
/// the reader's language (English when it is not German). They belong to the
/// assistant itself, so only its own page lists them.
fn builtin_tools(
    agent_id: &str,
    language: &str,
) -> Vec<(&'static str, &'static str, &'static str)> {
    use crate::permissions::tool_policy::*;
    if agent_id != crate::agents::bundled::SELU_ID {
        return Vec::new();
    }
    let german = language
        .split(['-', '_'])
        .next()
        .is_some_and(|primary| primary.eq_ignore_ascii_case("de"));
    // (tool, English name, English description, German name, German description)
    let tools: [(&str, &str, &str, &str, &str); 9] = [
        (
            BUILTIN_STORE_GET,
            "Read saved values",
            "Read values saved earlier.",
            "Gespeicherte Werte lesen",
            "Liest Werte, die früher gespeichert wurden.",
        ),
        (
            BUILTIN_STORE_SET,
            "Save values",
            "Save values for a later conversation.",
            "Werte speichern",
            "Speichert Werte für ein späteres Gespräch.",
        ),
        (
            BUILTIN_STORE_DELETE,
            "Delete saved values",
            "Remove saved values.",
            "Gespeicherte Werte löschen",
            "Entfernt gespeicherte Werte.",
        ),
        (
            BUILTIN_STORE_LIST,
            "List saved values",
            "See the values that are saved.",
            "Gespeicherte Werte auflisten",
            "Zeigt, welche Werte gespeichert sind.",
        ),
        (
            BUILTIN_MEMORY_REMEMBER,
            "Remember",
            "Save a useful long-term memory.",
            "Merken",
            "Merkt sich etwas Nützliches auf Dauer.",
        ),
        (
            BUILTIN_MEMORY_FORGET,
            "Forget",
            "Remove a saved memory.",
            "Vergessen",
            "Entfernt etwas Gemerktes.",
        ),
        (
            BUILTIN_MEMORY_SEARCH,
            "Search memories",
            "Find relevant saved memories.",
            "Gemerktes durchsuchen",
            "Findet passendes Gemerktes.",
        ),
        (
            BUILTIN_MEMORY_LIST,
            "List memories",
            "See saved memories.",
            "Gemerktes auflisten",
            "Zeigt, was gemerkt ist.",
        ),
        (
            BUILTIN_UPDATE_PERSONA,
            "Change how your Selu is",
            "Change its name, tone and quiet hours when you ask for it in chat.",
            "Ändern, wie dein Selu ist",
            "Ändert Name, Ton und Ruhezeiten, wenn du im Chat darum bittest.",
        ),
    ];
    tools
        .into_iter()
        .map(|(tool, name_en, description_en, name_de, description_de)| {
            if german {
                (tool, name_de, description_de)
            } else {
                (tool, name_en, description_en)
            }
        })
        .collect()
}

fn provider_is_configured(provider_id: &str, has_key: bool, has_url: bool) -> bool {
    match provider_id {
        "bedrock" => has_key && has_url,
        "local" => has_url,
        _ => has_key,
    }
}

async fn load_providers(state: &AppState) -> Vec<ProviderResponse> {
    sqlx::query(
        "SELECT id, display_name, api_key_encrypted, base_url FROM llm_providers WHERE active = 1 ORDER BY id",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
    .into_iter()
    .filter_map(|row| {
        let id: String = row.try_get("id").ok()?;
        let has_key = row
            .try_get::<Option<String>, _>("api_key_encrypted")
            .ok()
            .flatten()
            .is_some_and(|value| !value.is_empty());
        let has_url = row
            .try_get::<Option<String>, _>("base_url")
            .ok()
            .flatten()
            .is_some_and(|value| !value.is_empty());
        provider_is_configured(&id, has_key, has_url).then(|| ProviderResponse {
            id,
            display_name: row.try_get("display_name").unwrap_or_default(),
        })
    })
    .collect()
}

async fn load_storage(state: &AppState, agent_id: &str) -> Vec<StorageResponse> {
    sqlx::query(
        "SELECT id, user_id, key, value, updated_at FROM agent_storage \
         WHERE agent_id = ? ORDER BY updated_at DESC, key LIMIT 500",
    )
    .bind(agent_id)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|row| StorageResponse {
        id: row.try_get("id").unwrap_or_default(),
        user_id: row.try_get("user_id").unwrap_or_default(),
        key: row.try_get("key").unwrap_or_default(),
        value: row.try_get("value").unwrap_or_default(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    })
    .collect()
}

async fn load_memory(state: &AppState, agent_id: &str) -> Vec<MemoryResponse> {
    sqlx::query(
        "SELECT id, user_id, memory_text, tags, source, updated_at FROM agent_memories \
         WHERE agent_id = ? ORDER BY updated_at DESC LIMIT 500",
    )
    .bind(agent_id)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|row| MemoryResponse {
        id: row.try_get("id").unwrap_or_default(),
        user_id: row.try_get("user_id").unwrap_or_default(),
        memory: row.try_get("memory_text").unwrap_or_default(),
        tags: row.try_get("tags").unwrap_or_default(),
        source: row.try_get("source").unwrap_or_default(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    })
    .collect()
}

async fn load_network_log(state: &AppState, capability_ids: &[String]) -> Vec<NetworkLogResponse> {
    let mut output = Vec::new();
    for capability_id in capability_ids {
        for row in sqlx::query(
            "SELECT capability_id, method, host, port, allowed, created_at FROM egress_log \
             WHERE capability_id = ? ORDER BY created_at DESC LIMIT 100",
        )
        .bind(capability_id)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default()
        {
            output.push(NetworkLogResponse {
                capability_id: row.try_get("capability_id").unwrap_or_default(),
                method: row.try_get("method").unwrap_or_default(),
                host: row.try_get("host").unwrap_or_default(),
                port: row.try_get("port").unwrap_or(0),
                allowed: row.try_get::<i64, _>("allowed").unwrap_or(0) != 0,
                created_at: row.try_get("created_at").unwrap_or_default(),
            });
        }
    }
    output.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    output.truncate(100);
    output
}

struct ApiError(agent_service::ServiceError);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        use agent_service::ServiceError;
        let (status, code, message) = match &self.0 {
            ServiceError::AgentNotFound => (
                StatusCode::NOT_FOUND,
                "agent_not_found",
                "That skill does not exist.",
            ),
            ServiceError::CapabilityNotFound => (
                StatusCode::NOT_FOUND,
                "capability_not_found",
                "That part of the skill does not exist.",
            ),
            ServiceError::SetupNotFound => (
                StatusCode::NOT_FOUND,
                "agent_setup_not_found",
                "Setup details for that skill could not be loaded.",
            ),
            ServiceError::UpdateJobNotFound => (
                StatusCode::NOT_FOUND,
                "update_job_not_found",
                "That update job does not exist.",
            ),
            ServiceError::UpdateJobForbidden => (
                StatusCode::FORBIDDEN,
                "update_job_forbidden",
                "That update job belongs to another user.",
            ),
            ServiceError::Validation(_) => (
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "The request is invalid.",
            ),
            ServiceError::Conflict(_) => (
                StatusCode::CONFLICT,
                "agent_conflict",
                "The skill cannot be changed in its current state.",
            ),
            ServiceError::AsksByItself => (
                StatusCode::CONFLICT,
                "tool_asks_by_itself",
                "This asks each time and can't be set to run without asking.",
            ),
            ServiceError::DockerUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "docker_unavailable",
                "Docker is unavailable.",
            ),
            ServiceError::Upstream => (
                StatusCode::BAD_GATEWAY,
                "marketplace_unavailable",
                "The skill catalogue could not be reached.",
            ),
            ServiceError::Database(_) | ServiceError::Operation(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "The request could not be completed.",
            ),
        };
        if status.is_server_error() {
            // With what went wrong underneath: the errors that end up here
            // name files, images, addresses and database failures — never
            // a value a person typed (a credential's value is only ever
            // handed to the store, whose errors do not repeat it).
            match &self.0 {
                ServiceError::Operation(cause) => {
                    tracing::error!(error = %self.0, cause = %format!("{cause:#}"), "Agents API request failed");
                }
                ServiceError::Database(cause) => {
                    tracing::error!(error = %self.0, cause = %cause, "Agents API request failed");
                }
                _ => tracing::error!(error = %self.0, "Agents API request failed"),
            }
        }
        error(status, code, message)
    }
}

fn operation_response(result: Result<(), agent_service::ServiceError>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => ApiError(error).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    async fn response_json(response: Response) -> serde_json::Value {
        let body = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn provider_configuration_rules_match_the_native_agents_list() {
        assert!(!provider_is_configured("openai", false, true));
        assert!(provider_is_configured("openai", true, false));
        assert!(!provider_is_configured("bedrock", false, true));
        assert!(!provider_is_configured("bedrock", true, false));
        assert!(provider_is_configured("bedrock", true, true));
        assert!(provider_is_configured("local", false, true));
    }

    #[tokio::test]
    async fn service_errors_have_stable_status_and_safe_envelopes() {
        let response = ApiError(agent_service::ServiceError::AgentNotFound).into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response_json(response).await["error"]["code"],
            "agent_not_found"
        );

        let response =
            ApiError(agent_service::ServiceError::Validation("private detail")).into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], "invalid_request");
        assert!(!body.to_string().contains("private detail"));
    }

    #[test]
    fn built_in_tools_are_listed_once_on_the_assistants_own_page() {
        assert!(!builtin_tools("default", "en").is_empty());
        assert!(builtin_tools("fixture-skill", "en").is_empty());

        // Every built-in tool has a German name and description of its own;
        // any other language reads English.
        let english = builtin_tools("default", "en");
        let german = builtin_tools("default", "de-DE");
        assert_eq!(english.len(), german.len());
        for (en, de) in english.iter().zip(&german) {
            assert_eq!(en.0, de.0);
            assert_ne!(en.1, de.1, "{} has no German name", en.0);
            assert_ne!(en.2, de.2, "{} has no German description", en.0);
        }
        assert_eq!(german[4].1, "Merken");
        assert_eq!(builtin_tools("default", "fr"), english);
    }

    #[tokio::test]
    async fn pictures_from_skills_are_a_choice_of_three_and_auto_to_begin_with() {
        use crate::llm::tool_pictures::Showing;
        let app = crate::proactive::test_support::test_app().await;
        let admin = || {
            ApiAdmin(crate::api::auth::ApiPrincipal(
                crate::services::auth::SessionUser {
                    user_id: app.user_id.clone(),
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    is_admin: true,
                    language: "en".into(),
                    timezone: "UTC".into(),
                },
            ))
        };
        let request = |choice: &str| DefaultsRequest {
            provider_id: None,
            model_id: None,
            temperature: None,
            image_provider_id: None,
            image_model_id: None,
            utility_provider_id: None,
            utility_model_id: None,
            tool_pictures: Some(choice.to_string()),
            documents: None,
        };
        assert_eq!(model::get_tool_pictures(&app.state.db).await, Showing::Auto);

        for (choice, stored) in [
            ("off", Showing::Off),
            ("on", Showing::On),
            ("auto", Showing::Auto),
        ] {
            let response =
                set_defaults(admin(), State(app.state.clone()), Json(request(choice))).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert_eq!(model::get_tool_pictures(&app.state.db).await, stored);
        }

        // Anything else is refused and changes nothing; the model stays chosen.
        let before = model::get_global_default(&app.state.db)
            .await
            .unwrap()
            .map(|m| m.model_id);
        model::set_tool_pictures(&app.state.db, Showing::Off)
            .await
            .unwrap();
        let response = set_defaults(
            admin(),
            State(app.state.clone()),
            Json(request("sometimes")),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(model::get_tool_pictures(&app.state.db).await, Showing::Off);
        let after = model::get_global_default(&app.state.db)
            .await
            .unwrap()
            .map(|m| m.model_id);
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn defaults_choose_how_documents_reach_the_model() {
        use crate::documents::reading::{Reading, get_reading};
        let app = crate::proactive::test_support::test_app().await;
        let admin = || {
            ApiAdmin(crate::api::auth::ApiPrincipal(
                crate::services::auth::SessionUser {
                    user_id: app.user_id.clone(),
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    is_admin: true,
                    language: "en".into(),
                    timezone: "UTC".into(),
                },
            ))
        };
        let request = |choice: &str| DefaultsRequest {
            provider_id: None,
            model_id: None,
            temperature: None,
            image_provider_id: None,
            image_model_id: None,
            utility_provider_id: None,
            utility_model_id: None,
            tool_pictures: None,
            documents: Some(choice.to_string()),
        };
        assert_eq!(get_reading(&app.state.db).await, Reading::Auto);
        for (choice, stored) in [
            ("tools", Reading::Tools),
            ("text", Reading::Text),
            ("auto", Reading::Auto),
        ] {
            let response =
                set_defaults(admin(), State(app.state.clone()), Json(request(choice))).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert_eq!(get_reading(&app.state.db).await, stored);
        }
        let response =
            set_defaults(admin(), State(app.state.clone()), Json(request("native"))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(get_reading(&app.state.db).await, Reading::Auto);
        // A client from before says nothing about documents and changes nothing.
        let old: DefaultsRequest = serde_json::from_str(r#"{"tool_pictures":"auto"}"#).unwrap();
        assert!(old.documents.is_none());
    }

    #[tokio::test]
    async fn defaults_set_and_clear_the_utility_model() {
        let app = crate::proactive::test_support::test_app().await;
        let admin = || {
            ApiAdmin(crate::api::auth::ApiPrincipal(
                crate::services::auth::SessionUser {
                    user_id: app.user_id.clone(),
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    is_admin: true,
                    language: "en".into(),
                    timezone: "UTC".into(),
                },
            ))
        };
        let request = |provider: Option<&str>, model: Option<&str>| DefaultsRequest {
            provider_id: None,
            model_id: None,
            temperature: None,
            image_provider_id: None,
            image_model_id: None,
            utility_provider_id: provider.map(str::to_string),
            utility_model_id: model.map(str::to_string),
            tool_pictures: None,
            documents: None,
        };

        assert!(
            model::get_utility_default(&app.state.db)
                .await
                .unwrap()
                .is_none(),
            "empty by default"
        );

        let response = set_defaults(
            admin(),
            State(app.state.clone()),
            Json(request(Some("local"), Some("small-local"))),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let utility = model::get_utility_default(&app.state.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (utility.provider_id.as_str(), utility.model_id.as_str()),
            ("local", "small-local")
        );
        // The main model is a different row and stays as it was.
        let main = model::get_global_default(&app.state.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(main.model_id, "scripted");

        let half = set_defaults(
            admin(),
            State(app.state.clone()),
            Json(request(Some("local"), None)),
        )
        .await;
        assert_eq!(half.status(), StatusCode::BAD_REQUEST);

        let cleared = set_defaults(
            admin(),
            State(app.state.clone()),
            Json(request(Some(""), Some(""))),
        )
        .await;
        assert_eq!(cleared.status(), StatusCode::NO_CONTENT);
        assert!(
            model::get_utility_default(&app.state.db)
                .await
                .unwrap()
                .is_none()
        );
    }

    // ── Who has which skill ──────────────────────────────────────────────────

    use crate::proactive::test_support::{Fixture, TestApp, chat, install_fixture, test_app};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn person(app: &TestApp, id: &str, language: &str) -> String {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, is_admin, language, timezone)
             VALUES (?, ?, ?, 'x', 0, ?, 'UTC')",
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(language)
        .execute(&app.state.db)
        .await
        .unwrap();
        crate::services::auth::create_session(&app.state.db, id)
            .await
            .unwrap()
    }

    /// The person the test app starts with looks after this Selu.
    async fn admin_session(app: &TestApp) -> String {
        sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        crate::services::auth::create_session(&app.state.db, &app.user_id)
            .await
            .unwrap()
    }

    async fn call(
        app: &TestApp,
        method: &str,
        uri: &str,
        session: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header(
                "cookie",
                format!("{}={session}", crate::services::auth::SESSION_COOKIE),
            );
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                axum::body::Body::from(body.to_string())
            }
            None => axum::body::Body::empty(),
        };
        let service = router()
            .merge(crate::api::skills::router())
            .merge(crate::api::sources::router())
            .with_state(app.state.clone());
        let response = service.oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn count(app: &TestApp, sql: &'static str, user_id: &str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(user_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap()
    }

    /// The skill is connected for this person: allowed as its package
    /// recommends, and what it needs from them is stored.
    async fn connect(app: &TestApp, fixture: &Fixture, user_id: &str) {
        crate::permissions::tool_policy::set_global_policies(&app.state.db, &fixture.recommended())
            .await
            .unwrap();
        app.state
            .credentials
            .set_user(
                user_id,
                &fixture.capability_id,
                &fixture.declared_credential(),
                "fixture-secret",
            )
            .await
            .unwrap();
    }

    const WATCHING: &str = "SELECT COUNT(*) FROM sources WHERE user_id = ? AND enabled = 1 AND provider_id LIKE 'skill:%'";
    const KEPT: &str = "SELECT COUNT(*) FROM user_credentials WHERE user_id = ?";

    fn has(people: &Value, id: &str) -> bool {
        people["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|person| person["id"] == id)
            .unwrap()["has"]
            .as_bool()
            .unwrap()
    }

    #[tokio::test]
    async fn a_tool_that_asks_by_itself_says_so_and_cannot_be_set_to_allow() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "keeps-a-link").await;
        crate::permissions::tool_policy::set_global_policies(&app.state.db, &fixture.recommended())
            .await
            .unwrap();
        let admin = admin_session(&app).await;
        let manifest = app
            .state
            .skills
            .load()
            .get(&fixture.skill_id)
            .unwrap()
            .capability_manifests[&fixture.capability_id]
            .clone();
        let named = |asks: Option<crate::capabilities::manifest::Asks>| {
            manifest
                .tools
                .iter()
                .find(|tool| tool.asks() == asks)
                .expect("the fixture has a tool of each kind")
                .name
                .clone()
        };
        use crate::capabilities::manifest::Asks;
        let (per_person, always, plain) = (
            named(Some(Asks::PerRecipient)),
            named(Some(Asks::Always)),
            named(None),
        );
        let page = format!("/api/v1/agents/{}", fixture.skill_id);
        let permissions = format!("{page}/permissions");
        let shown = |detail: &Value, name: &str| {
            detail["capabilities"][0]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap()
                .clone()
        };

        let (status, detail) = call(&app, "GET", &page, &admin, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(shown(&detail, &per_person)["asks"], "per_recipient");
        assert_eq!(shown(&detail, &always)["asks"], "always");
        assert!(shown(&detail, &plain)["asks"].is_null());

        // Allow is refused for them, for one person and for everyone, in
        // words; every other tool takes it as before.
        for tool in [&per_person, &always] {
            for scope in ["user", "global"] {
                let (status, body) = call(
                    &app,
                    "PUT",
                    &permissions,
                    &admin,
                    Some(json!({ "capability_id": fixture.capability_id, "tool_name": tool, "policy": "allow", "scope": scope })),
                )
                .await;
                assert_eq!(status, StatusCode::CONFLICT, "{tool} {scope}");
                assert_eq!(body["error"]["code"], "tool_asks_by_itself");
            }
        }
        let set = |tool: String, policy: &'static str| {
            let (app, permissions, admin, capability_id) =
                (&app, &permissions, &admin, fixture.capability_id.clone());
            async move {
                call(
                    app,
                    "PUT",
                    permissions,
                    admin,
                    Some(json!({ "capability_id": capability_id, "tool_name": tool, "policy": policy, "scope": "user" })),
                )
                .await
                .0
            }
        };
        assert!(set(plain.clone(), "allow").await.is_success());
        assert!(set(always.clone(), "block").await.is_success());
        assert!(set(per_person.clone(), "ask").await.is_success());

        // An Allow somebody stored before the tool said whom it reaches is
        // shown as what happens: it asks.
        crate::permissions::tool_policy::set_policies(
            &app.state.db,
            &app.user_id,
            &[(
                fixture.capability_id.clone(),
                per_person.clone(),
                crate::permissions::tool_policy::ToolPolicy::Allow,
            )],
        )
        .await
        .unwrap();
        let (_, detail) = call(&app, "GET", &page, &admin, None).await;
        assert_eq!(shown(&detail, &per_person)["policy"], "ask");
        assert_eq!(shown(&detail, &always)["policy"], "block");
        assert_eq!(shown(&detail, &plain)["policy"], "allow");
    }

    #[tokio::test]
    async fn only_an_admin_says_who_has_a_skill() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let member = person(&app, "annabell", "de").await;
        let audience = format!("/api/v1/agents/{}/audience", fixture.skill_id);
        let hers = format!("/api/v1/users/annabell/skills/{}", fixture.skill_id);

        for (method, uri, body) in [
            ("GET", audience.as_str(), None),
            (
                "PUT",
                audience.as_str(),
                Some(json!({"audience": "chosen", "user_ids": ["annabell"]})),
            ),
            ("GET", "/api/v1/users/annabell/skills", None),
            ("PUT", hers.as_str(), Some(json!({"has": true}))),
        ] {
            let (status, _) = call(&app, method, uri, &member, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        // Nothing changed: it is still everyone's.
        let access = crate::agents::access::Access::load(&app.state.db)
            .await
            .unwrap();
        assert!(!access.is_restricted(&fixture.skill_id));
    }

    #[tokio::test]
    async fn a_skill_is_for_everyone_until_an_admin_chooses_and_nothing_is_lost_on_the_way_back() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let admin = admin_session(&app).await;
        let member = person(&app, "annabell", "de").await;
        connect(&app, &fixture, "annabell").await;
        connect(&app, &fixture, &app.user_id).await;
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        assert_eq!(count(&app, WATCHING, "annabell").await, 1);
        // A question about one of its tools waits for her answer.
        sqlx::query(
            "INSERT INTO approvals (id, user_id, capability_id, tool_name, call_name, args_json,
                                    summary, risk, expires_at)
             VALUES ('q1', 'annabell', ?, 'add_booking', 'add_booking', '{}', 'Write it down',
                     'write', '2999-01-01T00:00:00.000Z')",
        )
        .bind(&fixture.capability_id)
        .execute(&app.state.db)
        .await
        .unwrap();

        // And it has put something in front of each of them.
        for (user_id, n) in [("annabell", 1), (app.user_id.as_str(), 2)] {
            sqlx::query(
                "INSERT INTO signals (id, user_id, source_id, provider_id, kind, dedup_key, title,
                                      payload_json, occurred_at)
                 SELECT 'g' || ?1, ?2, id, provider_id, 'booking', 'd' || ?1, 'A booking', '{}',
                        '2026-01-01T00:00:00.000Z'
                 FROM sources WHERE user_id = ?2 AND provider_id = ?3 LIMIT 1",
            )
            .bind(n)
            .bind(user_id)
            .bind(&fixture.provider_id)
            .execute(&app.state.db)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance,
                                    urgency, decision, signal_ids, status)
                 VALUES ('k' || ?1, ?2, 'heads_up', 'A booking', '', '', 't', 50, 'whenever',
                         'digest', json_array('g' || ?1), 'delivered')",
            )
            .bind(n)
            .bind(user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        }

        let audience = format!("/api/v1/agents/{}/audience", fixture.skill_id);
        let (status, body) = call(&app, "GET", &audience, &admin, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["audience"], "everyone");
        assert_eq!(body["can_restrict"], true);
        assert!(has(&body, "annabell") && has(&body, &app.user_id));
        let (_, listed) = call(&app, "GET", "/api/v1/skills", &member, None).await;
        assert_eq!(listed["skills"][0]["status"], "connected");

        // Only for the admin from now on.
        let (status, body) = call(
            &app,
            "PUT",
            &audience,
            &admin,
            Some(json!({"audience": "chosen", "user_ids": [app.user_id]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["audience"], "chosen");
        assert!(!has(&body, "annabell") && has(&body, &app.user_id));

        // Her watch stops; the admin's goes on.
        assert_eq!(count(&app, WATCHING, "annabell").await, 0);
        assert_eq!(count(&app, WATCHING, &app.user_id).await, 1);
        // Another round of the usual upkeep does not bring it back.
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        assert_eq!(count(&app, WATCHING, "annabell").await, 0);
        // What she entered is kept.
        assert_eq!(count(&app, KEPT, "annabell").await, 1);
        // The question no longer waits.
        let status_now: String = sqlx::query_scalar("SELECT status FROM approvals WHERE id = 'q1'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(status_now, "expired");
        // What it brought her has left "For you"; the admin's card stays.
        let cards: Vec<(String, String)> =
            sqlx::query_as("SELECT id, status FROM cards ORDER BY id")
                .fetch_all(&app.state.db)
                .await
                .unwrap();
        assert_eq!(
            cards,
            vec![
                ("k1".to_string(), "expired".to_string()),
                ("k2".to_string(), "delivered".to_string())
            ]
        );
        // She is told, in her language, and plainly.
        let (summary, why): (String, String) = sqlx::query_as(
            "SELECT summary, why FROM activity_log WHERE user_id = 'annabell' AND kind = 'skill_taken'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert!(
            summary.contains("gehört nicht mehr zu deinem Selu"),
            "{summary}"
        );
        assert!(why.contains("eine Sache nicht mehr"), "{why}");
        assert!(why.contains("Eine Frage"), "{why}");
        assert!(why.contains("Eine Sache, die davon kam"), "{why}");
        assert!(why.contains("bleibt gespeichert"), "{why}");
        assert!(!format!("{summary}{why}").contains("fixture-secret"));

        // It is not hers anywhere: not in her skills, not to connect, not to
        // check, not under What I watch.
        let (_, listed) = call(&app, "GET", "/api/v1/skills", &member, None).await;
        assert_eq!(listed["skills"], json!([]));
        let base = format!("/api/v1/skills/{}", fixture.skill_id);
        let key = fixture.declared_credential();
        for (method, uri, body) in [
            ("GET", base.clone(), None),
            (
                "PUT",
                format!("{base}/connection"),
                Some(
                    json!({"values": [{"capability_id": fixture.capability_id, "name": key, "value": "new"}]}),
                ),
            ),
            (
                "DELETE",
                format!("{base}/connection/{}/{key}", fixture.capability_id),
                None,
            ),
            ("POST", format!("{base}/check"), None),
        ] {
            let (status, body) = call(&app, method, &uri, &member, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            assert_eq!(body["error"]["code"], "skill.not_found");
        }
        assert_eq!(count(&app, KEPT, "annabell").await, 1);
        let (_, watching) = call(&app, "GET", "/api/v1/watching", &member, None).await;
        assert!(
            !watching.to_string().contains(&fixture.provider_id),
            "{watching}"
        );
        let (_, watching) = call(&app, "GET", "/api/v1/watching", &admin, None).await;
        assert!(watching.to_string().contains(&fixture.provider_id));

        // Her Selu has neither its tools nor its instructions, and knows
        // which skill she lost so it can say so.
        let who = crate::agents::access::Access::load(&app.state.db)
            .await
            .unwrap();
        let hers = who.skills_of(&app.state.skills.load(), "annabell");
        assert!(!hers.contains_key(&fixture.skill_id));
        assert!(hers.contains_key(crate::agents::bundled::SELU_ID));
        let taken = crate::agents::access::taken_from(&app.state, &who, "annabell", "de")
            .await
            .unwrap();
        assert_eq!(taken.len(), 1);
        assert!(
            crate::agents::access::taken_from(&app.state, &who, &app.user_id, "en")
                .await
                .unwrap()
                .is_empty()
        );

        // From her page the admin gives it back: everything is as it was.
        let (status, body) = call(
            &app,
            "PUT",
            &format!("/api/v1/users/annabell/skills/{}", fixture.skill_id),
            &admin,
            Some(json!({"has": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["skills"][0]["id"], fixture.skill_id.as_str());
        assert_eq!(body["skills"][0]["has"], true);
        assert_eq!(body["skills"][0]["audience"], "chosen");
        assert_eq!(count(&app, WATCHING, "annabell").await, 1);
        let (_, listed) = call(&app, "GET", "/api/v1/skills", &member, None).await;
        assert_eq!(listed["skills"][0]["status"], "connected");
        let summary: String = sqlx::query_scalar(
            "SELECT summary FROM activity_log WHERE user_id = 'annabell' AND kind = 'skill_given'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        assert!(
            summary.contains("gehört wieder zu deinem Selu"),
            "{summary}"
        );

        // For everyone again: nobody is left out, also who comes later.
        let (_, body) = call(
            &app,
            "PUT",
            &audience,
            &admin,
            Some(json!({"audience": "everyone"})),
        )
        .await;
        assert_eq!(body["audience"], "everyone");
        person(&app, "later", "en").await;
        let (_, body) = call(&app, "GET", &audience, &admin, None).await;
        assert!(has(&body, "later"));
    }

    #[tokio::test]
    async fn an_admin_is_not_exempt_and_the_selu_gets_nothing_from_a_skill_they_lack() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let admin = admin_session(&app).await;
        person(&app, "annabell", "en").await;
        connect(&app, &fixture, &app.user_id).await;
        let tool = fixture.text("/watchers/0/tool");

        // With the skill, its tools are on the table.
        app.model
            .push(crate::llm::provider::LlmResponse::Text("Hello".into()))
            .await;
        chat(&app, "Hello").await;
        let with = app.model.calls().await;
        assert!(
            with.last()
                .unwrap()
                .tool_names
                .iter()
                .any(|name| name.contains(&tool)),
            "{:?}",
            with.last().unwrap().tool_names
        );
        assert!(!with.last().unwrap().text().contains("no longer has"));

        // Taken from the admin on their own page: everyone else keeps it.
        let (status, body) = call(
            &app,
            "PUT",
            &format!("/api/v1/users/{}/skills/{}", app.user_id, fixture.skill_id),
            &admin,
            Some(json!({"has": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["skills"][0]["has"], false);
        let (_, audience) = call(
            &app,
            "GET",
            &format!("/api/v1/agents/{}/audience", fixture.skill_id),
            &admin,
            None,
        )
        .await;
        assert_eq!(audience["audience"], "chosen");
        assert!(has(&audience, "annabell") && !has(&audience, &app.user_id));
        // The admin still sees it in the list of installed skills, with who has it.
        let (_, skills) = call(&app, "GET", "/api/v1/skills", &admin, None).await;
        assert_eq!(skills["skills"], json!([]));

        app.model
            .push(crate::llm::provider::LlmResponse::Text("Hello".into()))
            .await;
        chat(&app, "Hello again").await;
        let without = app.model.calls().await;
        let last = without.last().unwrap();
        assert!(
            !last.tool_names.iter().any(|name| name.contains(&tool)),
            "{:?}",
            last.tool_names
        );
        // It is told which skill the person lost, so it can say so plainly.
        assert!(last.text().contains("no longer has"), "{}", last.text());

        // Somebody who joins later does not get a skill for chosen people.
        person(&app, "later", "en").await;
        let (_, audience) = call(
            &app,
            "GET",
            &format!("/api/v1/agents/{}/audience", fixture.skill_id),
            &admin,
            None,
        )
        .await;
        assert!(!has(&audience, "later"));
    }

    #[tokio::test]
    async fn what_every_selu_can_do_cannot_be_taken_and_wrong_requests_change_nothing() {
        let app = test_app().await;
        let fixture = install_fixture(&app, "ledger").await;
        let admin = admin_session(&app).await;
        crate::agents::bundled::ensure_db_row(&app.state.db)
            .await
            .unwrap();
        let own = crate::agents::bundled::SELU_ID;
        let audience = format!("/api/v1/agents/{}/audience", fixture.skill_id);

        let (status, body) = call(
            &app,
            "PUT",
            &format!("/api/v1/agents/{own}/audience"),
            &admin,
            Some(json!({"audience": "chosen", "user_ids": []})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "skill_for_everyone_always");
        let (status, _) = call(
            &app,
            "PUT",
            &format!("/api/v1/users/{}/skills/{own}", app.user_id),
            &admin,
            Some(json!({"has": false})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, body) = call(
            &app,
            "GET",
            &format!("/api/v1/agents/{own}/audience"),
            &admin,
            None,
        )
        .await;
        assert_eq!(body["can_restrict"], false);
        // It is not among the skills an admin gives or takes on a person's page.
        let (_, body) = call(
            &app,
            "GET",
            &format!("/api/v1/users/{}/skills", app.user_id),
            &admin,
            None,
        )
        .await;
        assert_eq!(body["skills"].as_array().unwrap().len(), 1);
        assert_eq!(body["skills"][0]["id"], fixture.skill_id.as_str());

        for (uri, body, expected) in [
            (
                audience.clone(),
                json!({"audience": "some"}),
                StatusCode::BAD_REQUEST,
            ),
            (
                audience.clone(),
                json!({"audience": "chosen", "user_ids": ["nobody"]}),
                StatusCode::NOT_FOUND,
            ),
            (
                "/api/v1/agents/not-here/audience".to_string(),
                json!({"audience": "everyone"}),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, _) = call(&app, "PUT", &uri, &admin, Some(body)).await;
            assert_eq!(status, expected, "{uri}");
        }
        let (status, _) = call(
            &app,
            "PUT",
            &format!("/api/v1/users/nobody/skills/{}", fixture.skill_id),
            &admin,
            Some(json!({"has": false})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&app, "GET", "/api/v1/users/nobody/skills", &admin, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let access = crate::agents::access::Access::load(&app.state.db)
            .await
            .unwrap();
        assert!(!access.is_restricted(&fixture.skill_id));
    }
}
