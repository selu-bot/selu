use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::Value;
use sqlx::SqlitePool;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::capabilities::manifest::{CapabilityManifest, ToolDefinition, ToolSource};
use crate::permissions::CredentialStore;
use crate::state::SkillMap;

use super::CapabilityEngine;

#[derive(Debug, Clone, Deserialize)]
struct DiscoveryTool {
    name: String,
    description: String,
    input_schema: Value,
    #[serde(default)]
    recommended_policy: Option<String>,
    /// `read`, `write`, `external` or `destructive`, as in a manifest.
    /// Anything else is the same as none.
    #[serde(default)]
    risk: Option<Value>,
}

/// The risk class a discovered tool names, if it is one core knows.
fn normalize_risk(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(|risk| risk.trim().to_ascii_lowercase())
        .filter(|risk| crate::capabilities::manifest::RISK_CLASSES.contains(&risk.as_str()))
}

pub async fn load_discovered_tools(
    db: &SqlitePool,
    agent_id: &str,
    capability_id: &str,
) -> Result<Vec<ToolDefinition>> {
    let rows = sqlx::query(
        "SELECT tool_name, description, input_schema_json, recommended_policy, risk \
         FROM discovered_tools \
         WHERE agent_id = ? AND capability_id = ? \
         ORDER BY tool_name ASC",
    )
    .bind(agent_id)
    .bind(capability_id)
    .fetch_all(db)
    .await?;

    let mut tools = Vec::with_capacity(rows.len());
    for row in rows {
        use sqlx::Row;

        let tool_name: String = row.get("tool_name");
        let description: String = row.get("description");
        let schema_json: String = row.get("input_schema_json");
        let recommended: Option<String> = row.get("recommended_policy");
        let risk: Option<String> = row.get("risk");

        let input_schema: Value = match serde_json::from_str(&schema_json) {
            Ok(v) => v,
            Err(e) => {
                warn!(
                    agent_id = %agent_id,
                    capability_id = %capability_id,
                    tool_name = %tool_name,
                    "Invalid cached input_schema_json: {e}"
                );
                continue;
            }
        };

        tools.push(ToolDefinition {
            name: tool_name,
            description,
            input_schema,
            requires_confirmation: false,
            recommended_policy: recommended,
            terminal_on_success: false,
            risk,
            draft: None,
            recipient: None,
        });
    }

    Ok(tools)
}

pub async fn sync_dynamic_tools_for_agent(
    db: &SqlitePool,
    engine: &CapabilityEngine,
    cred_store: &CredentialStore,
    agent_id: &str,
    manifests: &HashMap<String, CapabilityManifest>,
) {
    for (cap_id, manifest) in manifests {
        if manifest.tool_source != ToolSource::Dynamic {
            continue;
        }

        if let Err(e) = sync_dynamic_tools_for_capability(
            db, engine, cred_store, agent_id, cap_id, manifest, manifests,
        )
        .await
        {
            warn!(
                agent_id = %agent_id,
                capability_id = %cap_id,
                "Dynamic tool sync failed: {e}"
            );
        }
    }
}

/// Validate staged dynamic capabilities without changing discovery or policy
/// records. Capabilities that still need a required system credential are
/// intentionally deferred to the setup flow; every runnable capability must
/// start and return a valid, duplicate-free discovery payload before activation.
pub async fn validate_dynamic_tools_for_agent(
    engine: &CapabilityEngine,
    cred_store: &CredentialStore,
    agent_id: &str,
    manifests: &HashMap<String, CapabilityManifest>,
) -> Result<()> {
    for (capability_id, manifest) in manifests {
        if manifest.tool_source != ToolSource::Dynamic {
            continue;
        }
        if !required_system_credentials_available(cred_store, manifest).await? {
            debug!(
                agent_id = %agent_id,
                capability_id = %capability_id,
                "Deferring staged dynamic capability validation until setup credentials are available"
            );
            continue;
        }

        let mut last_error = None;
        let mut discovered = None;
        for _attempt in 0..2 {
            match discover_tools_once(
                engine,
                cred_store,
                agent_id,
                manifest,
                manifests,
                capability_id,
                true,
            )
            .await
            {
                Ok(tools) => {
                    discovered = Some(tools);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }

        let discovered = discovered.ok_or_else(|| {
            last_error.unwrap_or_else(|| anyhow!("unknown discovery validation error"))
        })?;
        validate_discovered_tools(&discovered).with_context(|| {
            format!(
                "Staged dynamic capability '{}' returned an invalid discovery payload",
                capability_id
            )
        })?;
    }

    Ok(())
}

async fn required_system_credentials_available(
    cred_store: &CredentialStore,
    manifest: &CapabilityManifest,
) -> Result<bool> {
    for declaration in &manifest.credentials {
        if declaration.scope != crate::capabilities::manifest::CredentialScope::System
            || !declaration.required
        {
            continue;
        }
        if cred_store
            .get_system(&manifest.id, &declaration.name)
            .await
            .with_context(|| {
                format!(
                    "Failed to read system credential '{}' for capability '{}'",
                    declaration.name, manifest.id
                )
            })?
            .is_none()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn sync_dynamic_tools_for_all_agents(
    db: &SqlitePool,
    engine: &CapabilityEngine,
    cred_store: &CredentialStore,
    agents: &SkillMap,
) {
    for (agent_id, agent) in agents {
        sync_dynamic_tools_for_agent(
            db,
            engine,
            cred_store,
            agent_id,
            &agent.capability_manifests,
        )
        .await;
    }
}

pub async fn sync_dynamic_tools_for_capability(
    db: &SqlitePool,
    engine: &CapabilityEngine,
    cred_store: &CredentialStore,
    agent_id: &str,
    capability_id: &str,
    manifest: &CapabilityManifest,
    manifests: &HashMap<String, CapabilityManifest>,
) -> Result<()> {
    if manifest.tool_source != ToolSource::Dynamic {
        return Ok(());
    }

    let old_rows = sqlx::query(
        "SELECT tool_name FROM discovered_tools WHERE agent_id = ? AND capability_id = ?",
    )
    .bind(agent_id)
    .bind(capability_id)
    .fetch_all(db)
    .await?;

    let mut old_names = HashSet::new();
    for row in old_rows {
        use sqlx::Row;
        old_names.insert(row.get::<String, _>("tool_name"));
    }

    let mut last_error: Option<anyhow::Error> = None;
    let mut discovered: Option<Vec<DiscoveryTool>> = None;

    for _attempt in 0..2 {
        match discover_tools_once(
            engine,
            cred_store,
            agent_id,
            manifest,
            manifests,
            capability_id,
            false,
        )
        .await
        {
            Ok(tools) => {
                discovered = Some(tools);
                break;
            }
            Err(e) => {
                last_error = Some(e);
            }
        }
    }

    let discovered = match discovered {
        Some(v) => v,
        None => {
            let err_text = last_error
                .as_ref()
                .map(|e| format!("{e:#}"))
                .unwrap_or_else(|| "unknown discovery error".to_string());
            sqlx::query(
                "INSERT INTO tool_discovery_state (agent_id, capability_id, last_sync_at, last_sync_status, last_sync_error) \
                 VALUES (?, ?, datetime('now'), 'error', ?) \
                 ON CONFLICT(agent_id, capability_id) DO UPDATE SET \
                   last_sync_at = datetime('now'), \
                   last_sync_status = 'error', \
                   last_sync_error = excluded.last_sync_error",
            )
            .bind(agent_id)
            .bind(capability_id)
            .bind(err_text)
            .execute(db)
            .await?;

            return Err(last_error.unwrap_or_else(|| anyhow!("unknown discovery error")));
        }
    };

    validate_discovered_tools(&discovered)?;

    let new_names: HashSet<String> = discovered.iter().map(|t| t.name.clone()).collect();
    let added: Vec<String> = new_names.difference(&old_names).cloned().collect();
    let removed: Vec<String> = old_names.difference(&new_names).cloned().collect();

    let mut tx = db.begin().await?;

    for tool in &discovered {
        let schema_json = serde_json::to_string(&tool.input_schema)?;
        let recommended = normalize_policy(tool.recommended_policy.as_deref());

        sqlx::query(
            "INSERT INTO discovered_tools \
               (agent_id, capability_id, tool_name, description, input_schema_json, recommended_policy, risk, discovered_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now')) \
             ON CONFLICT(agent_id, capability_id, tool_name) DO UPDATE SET \
               description = excluded.description, \
               input_schema_json = excluded.input_schema_json, \
               recommended_policy = excluded.recommended_policy, \
               risk = excluded.risk, \
               updated_at = datetime('now')",
        )
        .bind(agent_id)
        .bind(capability_id)
        .bind(&tool.name)
        .bind(&tool.description)
        .bind(schema_json)
        .bind(recommended)
        .bind(normalize_risk(tool.risk.as_ref()))
        .execute(&mut *tx)
        .await?;
    }

    for tool_name in &added {
        let policy = discovered
            .iter()
            .find(|t| t.name == *tool_name)
            .and_then(|t| normalize_policy(t.recommended_policy.as_deref()))
            .unwrap_or_else(|| "block".to_string());

        let policy_id = Uuid::new_v4().to_string();
        sqlx::query!(
            "INSERT INTO global_tool_policies (id, capability_id, tool_name, policy) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(capability_id, tool_name) DO NOTHING",
            policy_id,
            capability_id,
            tool_name,
            policy
        )
        .execute(&mut *tx)
        .await?;
    }

    for tool_name in &removed {
        sqlx::query!(
            "DELETE FROM global_tool_policies WHERE capability_id = ? AND tool_name = ?",
            capability_id,
            tool_name
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query!(
            "DELETE FROM tool_policies WHERE capability_id = ? AND tool_name = ?",
            capability_id,
            tool_name
        )
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "DELETE FROM discovered_tools WHERE agent_id = ? AND capability_id = ? AND tool_name = ?",
        )
        .bind(agent_id)
        .bind(capability_id)
        .bind(tool_name)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "INSERT INTO tool_discovery_state (agent_id, capability_id, last_sync_at, last_sync_status, last_sync_error) \
         VALUES (?, ?, datetime('now'), 'ok', NULL) \
         ON CONFLICT(agent_id, capability_id) DO UPDATE SET \
           last_sync_at = datetime('now'), \
           last_sync_status = 'ok', \
           last_sync_error = NULL",
    )
    .bind(agent_id)
    .bind(capability_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    debug!(
        agent_id = %agent_id,
        capability_id = %capability_id,
        added = added.len(),
        removed = removed.len(),
        total = new_names.len(),
        "Dynamic tools reconciled"
    );

    Ok(())
}

async fn discover_tools_once(
    engine: &CapabilityEngine,
    cred_store: &CredentialStore,
    agent_id: &str,
    manifest: &CapabilityManifest,
    manifests: &HashMap<String, CapabilityManifest>,
    capability_id: &str,
    maintenance_lease_held: bool,
) -> Result<Vec<DiscoveryTool>> {
    let mut creds = serde_json::Map::new();
    for decl in &manifest.credentials {
        if decl.scope != crate::capabilities::manifest::CredentialScope::System {
            continue;
        }

        let value = cred_store
            .get_system(&manifest.id, &decl.name)
            .await
            .with_context(|| {
                format!(
                    "Failed to read system credential '{}' for capability '{}'",
                    decl.name, manifest.id
                )
            })?;

        if let Some(v) = value {
            creds.insert(decl.name.clone(), Value::String(v));
        } else if decl.required {
            return Err(anyhow!(
                "Missing required system credential '{}' for capability '{}'",
                decl.name,
                manifest.id
            ));
        }
    }

    // Discovery has no conversation: it runs in a throwaway scope of its own.
    let scope_id = format!("discovery-{}-{}", capability_id, Uuid::new_v4().simple());
    let invoke_result = if maintenance_lease_held {
        engine
            .invoke_direct_with_maintenance_lease(
                agent_id,
                manifests,
                capability_id,
                &manifest.discovery_tool_name,
                serde_json::json!({}),
                Value::Object(creds),
                &scope_id,
                "tool-discovery",
            )
            .await
    } else {
        engine
            .invoke_direct(
                agent_id,
                manifests,
                capability_id,
                &manifest.discovery_tool_name,
                serde_json::json!({}),
                Value::Object(creds),
                &scope_id,
                "tool-discovery",
            )
            .await
    };

    engine.close_scope(&scope_id).await;

    let payload = invoke_result?;
    parse_discovery_payload(&payload)
}

fn parse_discovery_payload(payload: &str) -> Result<Vec<DiscoveryTool>> {
    let value: Value = serde_json::from_str(payload)
        .with_context(|| "Discovery tool returned invalid JSON payload".to_string())?;

    let array = match value {
        Value::Array(a) => a,
        _ => {
            return Err(anyhow!("Discovery payload must be a JSON array of tools"));
        }
    };

    let mut tools = Vec::with_capacity(array.len());
    for item in array {
        let tool: DiscoveryTool = serde_json::from_value(item)
            .with_context(|| "Discovery payload item is invalid".to_string())?;
        if tool.name.trim().is_empty() {
            return Err(anyhow!("Discovery tool contains an empty tool name"));
        }
        tools.push(tool);
    }

    Ok(tools)
}

fn validate_discovered_tools(discovered: &[DiscoveryTool]) -> Result<()> {
    let mut seen = HashSet::new();
    for tool in discovered {
        if !seen.insert(tool.name.clone()) {
            return Err(anyhow!(
                "Discovery payload contains duplicate tool name '{}'",
                tool.name
            ));
        }
    }
    Ok(())
}

fn normalize_policy(value: Option<&str>) -> Option<String> {
    match value {
        Some("allow") => Some("allow".to_string()),
        Some("ask") => Some("ask".to_string()),
        Some("block") => Some("block".to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{normalize_policy, parse_discovery_payload, validate_discovered_tools};

    #[test]
    fn parse_discovery_payload_accepts_array() {
        let payload = r#"
        [
          {
            "name": "saveItem",
            "description": "Save an item",
            "input_schema": { "type": "object", "properties": {} },
            "recommended_policy": "ask"
          }
        ]
        "#;

        let tools = parse_discovery_payload(payload).expect("payload should parse");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "saveItem");
        assert_eq!(tools[0].recommended_policy.as_deref(), Some("ask"));
        assert_eq!(super::normalize_risk(tools[0].risk.as_ref()), None);
    }

    #[test]
    fn a_discovered_tool_may_say_its_risk_class_and_an_unknown_one_is_none() {
        let payload = r#"
        [
          { "name": "a", "description": "A", "input_schema": {}, "risk": " Write " },
          { "name": "b", "description": "B", "input_schema": {}, "risk": "harmless" },
          { "name": "c", "description": "C", "input_schema": {}, "risk": 3 }
        ]
        "#;
        let tools = parse_discovery_payload(payload).expect("payload should parse");
        let risks: Vec<Option<String>> = tools
            .iter()
            .map(|tool| super::normalize_risk(tool.risk.as_ref()))
            .collect();
        assert_eq!(risks, vec![Some("write".to_string()), None, None]);
    }

    #[test]
    fn parse_discovery_payload_rejects_non_array() {
        let payload = r#"{ "tools": [] }"#;
        let err = parse_discovery_payload(payload).expect_err("payload should fail");
        assert!(err.to_string().contains("JSON array"));
    }

    #[test]
    fn validate_discovered_tools_rejects_duplicate_names() {
        let payload = r#"
        [
          {
            "name": "saveItem",
            "description": "Save an item",
            "input_schema": { "type": "object", "properties": {} }
          },
          {
            "name": "saveItem",
            "description": "Save another item",
            "input_schema": { "type": "object", "properties": {} }
          }
        ]
        "#;

        let tools = parse_discovery_payload(payload).expect("payload should parse");
        let error = validate_discovered_tools(&tools).expect_err("duplicates should fail");
        assert!(error.to_string().contains("duplicate tool name 'saveItem'"));
    }

    #[test]
    fn normalize_policy_only_accepts_known_values() {
        assert_eq!(normalize_policy(Some("allow")).as_deref(), Some("allow"));
        assert_eq!(normalize_policy(Some("ask")).as_deref(), Some("ask"));
        assert_eq!(normalize_policy(Some("block")).as_deref(), Some("block"));
        assert_eq!(normalize_policy(Some("invalid")), None);
        assert_eq!(normalize_policy(None), None);
    }
}
