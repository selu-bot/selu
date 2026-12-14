/// Tool permission policies with global defaults and per-user overrides.
///
/// A tool is identified by its capability and its name — there is one
/// assistant, so no further key. Every capability tool has a **global
/// default** policy set by the admin during skill setup. Individual users
/// can optionally override the default for themselves.
///
/// Policy resolution order:
///   1. Per-user override (`tool_policies` table)
///   2. Global default    (`global_tool_policies` table)
///   3. Built-in tools that work out of the box (see `get_effective_policy`)
///   4. Block             (secure fallback when nothing is configured)
///
/// The three policy levels:
///   - `Allow`  — invoke immediately, no prompt
///   - `Ask`    — require confirmation before dispatch
///   - `Block`  — deny the call entirely
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tracing::debug;
use uuid::Uuid;

// ── Policy enum ───────────────────────────────────────────────────────────────

/// The three possible tool-call policies a user can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicy {
    Allow,
    Ask,
    Block,
}

impl ToolPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Block => "block",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "allow" => Ok(Self::Allow),
            "ask" => Ok(Self::Ask),
            "block" => Ok(Self::Block),
            other => Err(anyhow!("Invalid tool policy: '{}'", other)),
        }
    }
}

impl std::fmt::Display for ToolPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ── Stored policy records ─────────────────────────────────────────────────────

/// A per-user override record (from `tool_policies`).
#[derive(Debug, Clone)]
pub struct ToolPolicyRecord {
    pub capability_id: String,
    pub tool_name: String,
    pub policy: ToolPolicy,
}

/// A global default record (from `global_tool_policies`).
#[derive(Debug, Clone)]
pub struct GlobalToolPolicyRecord {
    pub capability_id: String,
    pub tool_name: String,
    pub policy: ToolPolicy,
}

// ── Effective policy (the main runtime entry point) ───────────────────────────

/// Resolve the effective policy for a tool call.
///
/// Checks the per-user override first, then the global default, then the
/// defaults of built-in tools. Returns `None` if none of them applies — the
/// caller must treat this as **blocked** (secure default).
pub async fn get_effective_policy(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<Option<ToolPolicy>> {
    // 1. Check per-user override
    if let Some(policy) = get_user_override(db, user_id, capability_id, tool_name).await? {
        return Ok(Some(policy));
    }

    // 2. Fall back to global default
    let global = get_global_policy(db, capability_id, tool_name).await?;
    if global.is_some() {
        return Ok(global);
    }

    // 3. Runtime defaults for built-in tools that should work out of the box
    // when no explicit policy row exists yet.
    if capability_id == BUILTIN_CAPABILITY_ID {
        match tool_name {
            // Image tools: if the admin configured an image model (the only way these
            // tools appear in the spec), default to Allow rather than blocking silently.
            BUILTIN_IMAGE_GENERATE | BUILTIN_IMAGE_EDIT => {
                return Ok(Some(ToolPolicy::Allow));
            }
            // Feedback: default to Ask — user must confirm before public posting.
            BUILTIN_SUBMIT_FEEDBACK => return Ok(Some(ToolPolicy::Ask)),
            // Suppress reply: always allow — it only suppresses the outbound message.
            BUILTIN_SUPPRESS_REPLY => return Ok(Some(ToolPolicy::Allow)),
            _ => {}
        }
    }

    Ok(None)
}

// ── Per-user overrides (tool_policies table) ──────────────────────────────────

/// Look up a per-user override for a specific tool.
///
/// Returns `None` if the user has not overridden the global default.
pub async fn get_user_override(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<Option<ToolPolicy>> {
    let policy = sqlx::query_scalar!(
        "SELECT policy FROM tool_policies WHERE user_id = ? AND capability_id = ? AND tool_name = ?",
        user_id,
        capability_id,
        tool_name
    )
    .fetch_optional(db)
    .await?;

    policy.as_deref().map(ToolPolicy::from_str).transpose()
}

/// Retrieve every override a user has set.
pub async fn get_user_policies(db: &SqlitePool, user_id: &str) -> Result<Vec<ToolPolicyRecord>> {
    let rows = sqlx::query!(
        "SELECT capability_id, tool_name, policy FROM tool_policies WHERE user_id = ?",
        user_id
    )
    .fetch_all(db)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(ToolPolicyRecord {
                policy: ToolPolicy::from_str(&row.policy)?,
                capability_id: row.capability_id,
                tool_name: row.tool_name,
            })
        })
        .collect()
}

/// Batch-upsert per-user override policies.
///
/// Each entry in `policies` is `(capability_id, tool_name, policy)`.
pub async fn set_policies(
    db: &SqlitePool,
    user_id: &str,
    policies: &[(String, String, ToolPolicy)],
) -> Result<()> {
    for (capability_id, tool_name, policy) in policies {
        let id = Uuid::new_v4().to_string();
        let policy_str = policy.as_str();
        sqlx::query!(
            "INSERT INTO tool_policies (id, user_id, capability_id, tool_name, policy)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(user_id, capability_id, tool_name)
             DO UPDATE SET policy = excluded.policy, updated_at = datetime('now')",
            id,
            user_id,
            capability_id,
            tool_name,
            policy_str
        )
        .execute(db)
        .await?;
    }

    debug!(
        user_id = %user_id,
        count = policies.len(),
        "Saved per-user tool policy overrides"
    );

    Ok(())
}

/// Delete a single per-user override, reverting to the global default.
pub async fn delete_user_policy(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
) -> Result<()> {
    sqlx::query!(
        "DELETE FROM tool_policies WHERE user_id = ? AND capability_id = ? AND tool_name = ?",
        user_id,
        capability_id,
        tool_name
    )
    .execute(db)
    .await?;

    debug!(
        user_id = %user_id,
        capability_id = %capability_id,
        tool_name = %tool_name,
        "Deleted per-user tool policy override (reverted to global default)"
    );

    Ok(())
}

// ── Global defaults (global_tool_policies table) ──────────────────────────────

/// Look up the global default policy for a specific tool.
///
/// Returns `None` if no global default has been configured.
pub async fn get_global_policy(
    db: &SqlitePool,
    capability_id: &str,
    tool_name: &str,
) -> Result<Option<ToolPolicy>> {
    let policy = sqlx::query_scalar!(
        "SELECT policy FROM global_tool_policies WHERE capability_id = ? AND tool_name = ?",
        capability_id,
        tool_name
    )
    .fetch_optional(db)
    .await?;

    policy.as_deref().map(ToolPolicy::from_str).transpose()
}

/// Retrieve every global default policy.
pub async fn get_global_policies(db: &SqlitePool) -> Result<Vec<GlobalToolPolicyRecord>> {
    let rows = sqlx::query!("SELECT capability_id, tool_name, policy FROM global_tool_policies")
        .fetch_all(db)
        .await?;

    rows.into_iter()
        .map(|row| {
            Ok(GlobalToolPolicyRecord {
                policy: ToolPolicy::from_str(&row.policy)?,
                capability_id: row.capability_id,
                tool_name: row.tool_name,
            })
        })
        .collect()
}

/// Batch-upsert global default policies (used by the install wizard).
///
/// Each entry in `policies` is `(capability_id, tool_name, policy)`.
pub async fn set_global_policies(
    db: &SqlitePool,
    policies: &[(String, String, ToolPolicy)],
) -> Result<()> {
    for (capability_id, tool_name, policy) in policies {
        let id = Uuid::new_v4().to_string();
        let policy_str = policy.as_str();
        sqlx::query!(
            "INSERT INTO global_tool_policies (id, capability_id, tool_name, policy)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(capability_id, tool_name)
             DO UPDATE SET policy = excluded.policy, updated_at = datetime('now')",
            id,
            capability_id,
            tool_name,
            policy_str
        )
        .execute(db)
        .await?;
    }

    debug!(count = policies.len(), "Saved global tool policies");

    Ok(())
}

// ── Built-in tool identifiers ─────────────────────────────────────────────────

/// Virtual capability ID used for built-in tools (store_*, memory_*, …).
pub const BUILTIN_CAPABILITY_ID: &str = "__builtin__";

/// Tool name for the store_get built-in (persistent keyed storage).
pub const BUILTIN_STORE_GET: &str = "store_get";

/// Tool name for the store_set built-in (persistent keyed storage).
pub const BUILTIN_STORE_SET: &str = "store_set";

/// Tool name for the store_delete built-in (persistent keyed storage).
pub const BUILTIN_STORE_DELETE: &str = "store_delete";

/// Tool name for the store_list built-in (persistent keyed storage).
pub const BUILTIN_STORE_LIST: &str = "store_list";

/// Tool name for the set_reminder built-in (one-shot schedule reminders).
pub const BUILTIN_SET_REMINDER: &str = "set_reminder";

/// Tool name for the set_schedule built-in (recurring schedules).
pub const BUILTIN_SET_SCHEDULE: &str = "set_schedule";

/// Tool name for the memory_remember built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_REMEMBER: &str = "memory_remember";

/// Tool name for the memory_forget built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_FORGET: &str = "memory_forget";

/// Tool name for the memory_search built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_SEARCH: &str = "memory_search";

/// Tool name for the memory_list built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_LIST: &str = "memory_list";

/// Tool name for the image_generate built-in (image generation).
pub const BUILTIN_IMAGE_GENERATE: &str = "image_generate";

/// Tool name for the image_edit built-in (image editing).
pub const BUILTIN_IMAGE_EDIT: &str = "image_edit";

/// Tool name for the submit_feedback built-in (public GitHub issue creation).
pub const BUILTIN_SUBMIT_FEEDBACK: &str = "submit_feedback";

pub const BUILTIN_SUPPRESS_REPLY: &str = "suppress_reply";

/// Built-in tool: the Selu changes its own name, tone and quiet hours when
/// the user asks for it in chat.
pub const BUILTIN_UPDATE_PERSONA: &str = "update_persona";

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        db
    }

    fn one(capability: &str, tool: &str, policy: ToolPolicy) -> Vec<(String, String, ToolPolicy)> {
        vec![(capability.to_string(), tool.to_string(), policy)]
    }

    #[tokio::test]
    async fn a_tool_nobody_configured_is_blocked() {
        let db = db().await;
        assert_eq!(
            get_effective_policy(&db, "user-1", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            None,
            "no row means blocked"
        );
        // An unknown built-in gets no free pass either.
        assert_eq!(
            get_effective_policy(&db, "user-1", BUILTIN_CAPABILITY_ID, "made_up")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn built_in_defaults_apply_only_while_no_row_exists() {
        let db = db().await;
        assert_eq!(
            get_effective_policy(
                &db,
                "user-1",
                BUILTIN_CAPABILITY_ID,
                BUILTIN_SUBMIT_FEEDBACK
            )
            .await
            .unwrap(),
            Some(ToolPolicy::Ask)
        );
        assert_eq!(
            get_effective_policy(&db, "user-1", BUILTIN_CAPABILITY_ID, BUILTIN_IMAGE_GENERATE)
                .await
                .unwrap(),
            Some(ToolPolicy::Allow)
        );

        set_global_policies(
            &db,
            &one(
                BUILTIN_CAPABILITY_ID,
                BUILTIN_IMAGE_GENERATE,
                ToolPolicy::Block,
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            get_effective_policy(&db, "user-1", BUILTIN_CAPABILITY_ID, BUILTIN_IMAGE_GENERATE)
                .await
                .unwrap(),
            Some(ToolPolicy::Block),
            "a global row beats the built-in default"
        );
    }

    #[tokio::test]
    async fn a_user_override_beats_the_global_default_for_that_user_only() {
        let db = db().await;
        set_global_policies(&db, &one("fixture-cap", "do_thing", ToolPolicy::Ask))
            .await
            .unwrap();
        set_policies(
            &db,
            "user-1",
            &one("fixture-cap", "do_thing", ToolPolicy::Allow),
        )
        .await
        .unwrap();

        assert_eq!(
            get_effective_policy(&db, "user-1", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            Some(ToolPolicy::Allow)
        );
        assert_eq!(
            get_effective_policy(&db, "user-2", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            Some(ToolPolicy::Ask)
        );

        // Saving again replaces the row instead of adding a second one.
        set_policies(
            &db,
            "user-1",
            &one("fixture-cap", "do_thing", ToolPolicy::Block),
        )
        .await
        .unwrap();
        assert_eq!(get_user_policies(&db, "user-1").await.unwrap().len(), 1);
        assert_eq!(
            get_effective_policy(&db, "user-1", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            Some(ToolPolicy::Block)
        );

        delete_user_policy(&db, "user-1", "fixture-cap", "do_thing")
            .await
            .unwrap();
        assert_eq!(
            get_effective_policy(&db, "user-1", "fixture-cap", "do_thing")
                .await
                .unwrap(),
            Some(ToolPolicy::Ask),
            "without the override the global default applies again"
        );
        assert_eq!(get_global_policies(&db).await.unwrap().len(), 1);
    }
}
