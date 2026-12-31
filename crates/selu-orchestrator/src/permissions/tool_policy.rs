/// Tool permission policies: what the user chose, what the admin chose for
/// everyone, and — where nobody chose — what the tool's risk class and the
/// user's "how independent" setting say.
///
/// A tool is identified by its capability and its name — there is one
/// assistant, so no further key.
///
/// How a call is judged ([`judge`]):
///   1. The user's own choice for the tool (`tool_policies`).
///   2. What the admin chose for everyone (`global_tool_policies` with
///      `chosen`), and any global Block.
///   3. The tool's risk class, by the user's independence level and by
///      whether somebody is there ([`preset`]).
///   4. For a tool with no risk class: the policy stored when its skill was
///      set up — so a skill that declares no classes behaves as installed.
///   5. Block (secure fallback when nothing is known).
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

// ── Risk classes ──────────────────────────────────────────────────────────────

/// How much is at stake when a tool runs. A skill declares the class of
/// each tool in its manifest, a device connector in its descriptor; core
/// classifies its own tools and sets floors a declaration cannot go below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    /// The Selu's own notebook: what it remembers, stores and is called.
    /// Nothing outside the Selu changes.
    Own,
    Read,
    /// Reads, but moves another person's details off the phone.
    PersonalDetail,
    /// Changes something of the user's own that can be taken back.
    Write,
    /// Visible to others.
    External,
    /// Cannot be taken back, costs money, or lets someone in.
    Destructive,
}

impl Risk {
    /// The class a declaration names: `read`, `write`, `external` or
    /// `destructive`.
    pub fn from_declared(risk: &str) -> Option<Self> {
        match risk {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "external" => Some(Self::External),
            "destructive" => Some(Self::Destructive),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Read => "read",
            Self::PersonalDetail => "personal_detail",
            Self::Write => "write",
            Self::External => "external",
            Self::Destructive => "destructive",
        }
    }

    /// The call changes nothing and reaches nobody.
    pub fn only_reads(self) -> bool {
        matches!(self, Self::Own | Self::Read | Self::PersonalDetail)
    }

    /// The class of a call: what was declared, never below core's floor.
    pub fn with_floor(declared: Option<&str>, floor: Option<Risk>) -> Option<Risk> {
        let declared = declared.and_then(Self::from_declared);
        match (declared, floor) {
            (Some(declared), Some(floor)) => Some(declared.max(floor)),
            (declared, floor) => declared.or(floor),
        }
    }
}

/// The class of a built-in tool.
pub fn builtin_risk(tool_name: &str) -> Option<Risk> {
    match tool_name {
        BUILTIN_STORE_GET
        | BUILTIN_STORE_SET
        | BUILTIN_STORE_DELETE
        | BUILTIN_STORE_LIST
        | BUILTIN_MEMORY_REMEMBER
        | BUILTIN_MEMORY_FORGET
        | BUILTIN_MEMORY_SEARCH
        | BUILTIN_MEMORY_LIST
        | BUILTIN_UPDATE_PERSONA
        | BUILTIN_IMAGE_GENERATE
        | BUILTIN_IMAGE_EDIT
        | BUILTIN_DOCUMENT_READ
        | BUILTIN_DOCUMENT_SEARCH
        | BUILTIN_DOCUMENT_VIEW
        | BUILTIN_DOCUMENT_OUTLINE
        | BUILTIN_SUPPRESS_REPLY => Some(Risk::Own),
        // Posted where everybody can read it.
        BUILTIN_SUBMIT_FEEDBACK => Some(Risk::External),
        _ => None,
    }
}

/// How often the user must have said yes to a kind of action before the
/// Selu asks whether to just do it from now on.
pub const EARNED_AFTER_APPROVALS: i64 = 3;

/// What a risk class means at an independence level (`careful`, `balanced`
/// or `trusted`; anything else is read as `careful`).
///
/// `unattended` is a run nobody is watching: it is one step stricter for
/// `write`, and asks before it moves a person's details under `careful`.
/// What lifts that for one action is the user's own answer to "shall I just
/// do it from now on?", stored as their policy for that tool.
pub fn preset(risk: Risk, independence: &str, unattended: bool) -> ToolPolicy {
    use ToolPolicy::{Allow, Ask};
    let level = match independence {
        "trusted" => 2,
        "balanced" => 1,
        _ => 0,
    };
    match risk {
        Risk::Own | Risk::Read => Allow,
        Risk::PersonalDetail if level == 0 && unattended => Ask,
        Risk::PersonalDetail => Allow,
        Risk::Write if level == 0 => Ask,
        Risk::Write if level == 1 && unattended => Ask,
        Risk::Write => Allow,
        Risk::External if level == 2 => Allow,
        Risk::External => Ask,
        Risk::Destructive => Ask,
    }
}

/// Who decided how a call is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecidedBy {
    /// The user, for this tool.
    User,
    /// The admin, for everyone.
    Admin,
    /// The tool's risk class at the user's independence level.
    RiskClass,
    /// The policy stored when the skill was set up.
    Stored,
    /// Nobody: the call is blocked.
    Nobody,
}

/// How a call is treated, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judgement {
    /// `None`: nothing is known about the tool — blocked.
    pub policy: Option<ToolPolicy>,
    pub risk: Option<Risk>,
    pub by: DecidedBy,
}

/// Judge one call. `risk` is the call's class as declared, with core's
/// floors applied; `unattended` is a run nobody is watching.
pub async fn judge(
    db: &SqlitePool,
    user_id: &str,
    capability_id: &str,
    tool_name: &str,
    risk: Option<Risk>,
    unattended: bool,
) -> Result<Judgement> {
    let judged = |policy, by| Judgement { policy, risk, by };
    if let Some(policy) = get_user_override(db, user_id, capability_id, tool_name).await? {
        return Ok(judged(Some(policy), DecidedBy::User));
    }
    let global = sqlx::query!(
        r#"SELECT policy, chosen as "chosen: bool" FROM global_tool_policies
           WHERE capability_id = ? AND tool_name = ?"#,
        capability_id,
        tool_name
    )
    .fetch_optional(db)
    .await?;
    let stored = match &global {
        Some(row) => Some((ToolPolicy::from_str(&row.policy)?, row.chosen)),
        None => None,
    };
    if let Some((policy, chosen)) = stored {
        // What the admin chose stands, and so does any Block: a class can
        // loosen a default, never lift a ban.
        if chosen || policy == ToolPolicy::Block {
            return Ok(judged(Some(policy), DecidedBy::Admin));
        }
    }
    if let Some(risk) = risk {
        let independence = crate::persona::load_or_default(db, user_id)
            .await
            .independence;
        return Ok(judged(
            Some(preset(risk, &independence, unattended)),
            DecidedBy::RiskClass,
        ));
    }
    Ok(match stored {
        Some((policy, _)) => judged(Some(policy), DecidedBy::Stored),
        None => judged(None, DecidedBy::Nobody),
    })
}

// ── Stored policy ─────────────────────────────────────────────────────────────

/// The policy somebody stored for a tool: the user's override first, then
/// the global default, then the defaults of built-in tools. Returns `None`
/// if none of them applies.
///
/// This is what was *set*, not how a call is treated — for that, see
/// [`judge`]. Core uses it for what it calls on its own: a tool somebody
/// set to Block is not called.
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
            // Reading a PDF of the person's own conversation changes
            // nothing and leaves the machine with nothing.
            BUILTIN_DOCUMENT_READ
            | BUILTIN_DOCUMENT_SEARCH
            | BUILTIN_DOCUMENT_VIEW
            | BUILTIN_DOCUMENT_OUTLINE => {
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

/// Batch-upsert global default policies as a skill's package recommends
/// them. A default gives way to the tool's risk class; see [`judge`].
///
/// Each entry in `policies` is `(capability_id, tool_name, policy)`.
pub async fn set_global_policies(
    db: &SqlitePool,
    policies: &[(String, String, ToolPolicy)],
) -> Result<()> {
    store_global_policies(db, policies, false).await
}

/// Batch-upsert global policies the admin chose: they stand for everyone
/// who has not chosen for themselves, whatever the tool's risk class.
pub async fn choose_global_policies(
    db: &SqlitePool,
    policies: &[(String, String, ToolPolicy)],
) -> Result<()> {
    store_global_policies(db, policies, true).await
}

async fn store_global_policies(
    db: &SqlitePool,
    policies: &[(String, String, ToolPolicy)],
    chosen: bool,
) -> Result<()> {
    for (capability_id, tool_name, policy) in policies {
        let id = Uuid::new_v4().to_string();
        let policy_str = policy.as_str();
        sqlx::query!(
            "INSERT INTO global_tool_policies (id, capability_id, tool_name, policy, chosen)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(capability_id, tool_name)
             DO UPDATE SET policy = excluded.policy, chosen = excluded.chosen,
                           updated_at = datetime('now')",
            id,
            capability_id,
            tool_name,
            policy_str,
            chosen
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

/// Tool name for the memory_remember built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_REMEMBER: &str = "memory_remember";

/// Tool name for the memory_forget built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_FORGET: &str = "memory_forget";

/// Tool name for the memory_search built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_SEARCH: &str = "memory_search";

/// Tool name for the memory_list built-in (BM25 long-term memory).
pub const BUILTIN_MEMORY_LIST: &str = "memory_list";

/// Tool names for reading a PDF of the person's own conversations
/// (see `documents::tools`).
pub const BUILTIN_DOCUMENT_READ: &str = "document_read";
pub const BUILTIN_DOCUMENT_SEARCH: &str = "document_search";
pub const BUILTIN_DOCUMENT_VIEW: &str = "document_view";
pub const BUILTIN_DOCUMENT_OUTLINE: &str = "document_outline";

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

    // ── Risk classes ────────────────────────────────────────────────────────

    use crate::proactive::test_support::{set_independence, test_app};

    #[test]
    fn each_class_means_what_its_row_of_the_table_says() {
        use ToolPolicy::{Allow, Ask};
        // (class, [careful, balanced, trusted]) with somebody there.
        let attended = [
            (Risk::Own, [Allow, Allow, Allow]),
            (Risk::Read, [Allow, Allow, Allow]),
            (Risk::PersonalDetail, [Allow, Allow, Allow]),
            (Risk::Write, [Ask, Allow, Allow]),
            (Risk::External, [Ask, Ask, Allow]),
            (Risk::Destructive, [Ask, Ask, Ask]),
        ];
        // … and in a run nobody watches, before any trust was earned.
        let unattended = [
            (Risk::Own, [Allow, Allow, Allow]),
            (Risk::Read, [Allow, Allow, Allow]),
            (Risk::PersonalDetail, [Ask, Allow, Allow]),
            (Risk::Write, [Ask, Ask, Allow]),
            (Risk::External, [Ask, Ask, Allow]),
            (Risk::Destructive, [Ask, Ask, Ask]),
        ];
        let levels = ["careful", "balanced", "trusted"];
        for (rows, alone) in [(attended, false), (unattended, true)] {
            for (risk, expected) in rows {
                for (level, expected) in levels.iter().zip(expected) {
                    assert_eq!(
                        preset(risk, level, alone),
                        expected,
                        "{risk:?} at {level}, unattended: {alone}"
                    );
                }
            }
        }
        // A level nobody knows is the careful one.
        assert_eq!(preset(Risk::Write, "reckless", false), Ask);
    }

    #[test]
    fn a_declared_class_never_goes_below_cores_floor() {
        let floor = Some(Risk::Destructive);
        assert_eq!(Risk::with_floor(Some("write"), floor), floor);
        assert_eq!(Risk::with_floor(None, floor), floor);
        assert_eq!(
            Risk::with_floor(Some("read"), Some(Risk::PersonalDetail)),
            Some(Risk::PersonalDetail)
        );
        assert_eq!(
            Risk::with_floor(Some("external"), Some(Risk::PersonalDetail)),
            Some(Risk::External)
        );
        assert_eq!(Risk::with_floor(Some("write"), None), Some(Risk::Write));
        // A class nobody knows is none.
        assert_eq!(Risk::with_floor(Some("harmless"), None), None);
        assert_eq!(Risk::with_floor(None, None), None);
    }

    #[test]
    fn cores_own_tools_are_classified() {
        for own in [
            BUILTIN_STORE_GET,
            BUILTIN_STORE_SET,
            BUILTIN_STORE_DELETE,
            BUILTIN_STORE_LIST,
            BUILTIN_MEMORY_REMEMBER,
            BUILTIN_MEMORY_FORGET,
            BUILTIN_MEMORY_SEARCH,
            BUILTIN_MEMORY_LIST,
            BUILTIN_UPDATE_PERSONA,
            BUILTIN_IMAGE_GENERATE,
            BUILTIN_IMAGE_EDIT,
            BUILTIN_DOCUMENT_READ,
            BUILTIN_DOCUMENT_SEARCH,
            BUILTIN_DOCUMENT_VIEW,
            BUILTIN_DOCUMENT_OUTLINE,
            BUILTIN_SUPPRESS_REPLY,
        ] {
            assert_eq!(builtin_risk(own), Some(Risk::Own), "{own}");
        }
        assert_eq!(builtin_risk(BUILTIN_SUBMIT_FEEDBACK), Some(Risk::External));
        assert_eq!(builtin_risk("made_up"), None);
    }

    #[tokio::test]
    async fn a_call_is_judged_by_who_chose_then_by_its_class_then_by_what_was_stored() {
        let app = test_app().await;
        let db = &app.state.db;
        let user = app.user_id.as_str();
        let judged = |tool: &'static str, risk: Option<Risk>| async move {
            let judgement = judge(db, user, "fixture-cap", tool, risk, false)
                .await
                .unwrap();
            (judgement.policy, judgement.by)
        };

        // Nothing known: blocked.
        assert_eq!(judged("a", None).await, (None, DecidedBy::Nobody));

        // A class, and nobody chose: the user's level decides.
        for (level, write, external) in [
            ("careful", ToolPolicy::Ask, ToolPolicy::Ask),
            ("balanced", ToolPolicy::Allow, ToolPolicy::Ask),
            ("trusted", ToolPolicy::Allow, ToolPolicy::Allow),
        ] {
            set_independence(&app, level).await;
            assert_eq!(
                judged("a", Some(Risk::Write)).await,
                (Some(write), DecidedBy::RiskClass)
            );
            assert_eq!(judged("a", Some(Risk::External)).await.0, Some(external));
            assert_eq!(
                judged("a", Some(Risk::Destructive)).await.0,
                Some(ToolPolicy::Ask)
            );
            assert_eq!(
                judged("a", Some(Risk::Read)).await.0,
                Some(ToolPolicy::Allow)
            );
        }
        set_independence(&app, "careful").await;

        // A skill that declares no classes behaves as it was installed …
        set_global_policies(db, &one("fixture-cap", "old", ToolPolicy::Allow))
            .await
            .unwrap();
        assert_eq!(
            judged("old", None).await,
            (Some(ToolPolicy::Allow), DecidedBy::Stored)
        );
        // … and once it declares one, the class decides, not the default.
        assert_eq!(
            judged("old", Some(Risk::Write)).await,
            (Some(ToolPolicy::Ask), DecidedBy::RiskClass)
        );

        // A Block is never loosened by a class.
        set_global_policies(db, &one("fixture-cap", "banned", ToolPolicy::Block))
            .await
            .unwrap();
        assert_eq!(
            judged("banned", Some(Risk::Read)).await,
            (Some(ToolPolicy::Block), DecidedBy::Admin)
        );
        // What the admin chose for everyone stands, whatever the class.
        choose_global_policies(
            db,
            &one("fixture-cap", "trusted_by_admin", ToolPolicy::Allow),
        )
        .await
        .unwrap();
        assert_eq!(
            judged("trusted_by_admin", Some(Risk::Destructive)).await,
            (Some(ToolPolicy::Allow), DecidedBy::Admin)
        );
        // The user's own choice beats all of it.
        set_policies(
            db,
            user,
            &one("fixture-cap", "trusted_by_admin", ToolPolicy::Block),
        )
        .await
        .unwrap();
        assert_eq!(
            judged("trusted_by_admin", Some(Risk::Destructive)).await,
            (Some(ToolPolicy::Block), DecidedBy::User)
        );
        set_policies(db, user, &one("fixture-cap", "a", ToolPolicy::Allow))
            .await
            .unwrap();
        assert_eq!(
            judged("a", Some(Risk::Destructive)).await,
            (Some(ToolPolicy::Allow), DecidedBy::User)
        );
    }

    #[tokio::test]
    async fn a_run_nobody_watches_is_stricter_until_the_user_said_yes_three_times() {
        let app = test_app().await;
        let db = &app.state.db;
        set_independence(&app, "balanced").await;
        let user = app.user_id.as_str();
        let judged = |unattended: bool| async move {
            judge(
                db,
                user,
                "fixture-cap",
                "add",
                Some(Risk::Write),
                unattended,
            )
            .await
            .unwrap()
            .policy
        };
        assert_eq!(judged(false).await, Some(ToolPolicy::Allow));
        assert_eq!(judged(true).await, Some(ToolPolicy::Ask));

        let args = serde_json::json!({});
        for round in 1..=EARNED_AFTER_APPROVALS {
            let approval = crate::permissions::approvals::create(
                db,
                &crate::permissions::approvals::NewApproval {
                    user_id: &app.user_id,
                    run_id: None,
                    thread_id: None,
                    pipe_id: None,
                    mode: crate::permissions::approvals::Mode::Proactive,
                    capability_id: "fixture-cap",
                    tool_name: "add",
                    call_name: "fixture-cap__add",
                    args: &args,
                    tool_label: "Add",
                    summary: "Add it",
                    risk: "write",
                },
                chrono::Utc::now(),
            )
            .await
            .unwrap();
            crate::permissions::approvals::settle(
                db,
                &app.user_id,
                &approval.id,
                true,
                "app",
                chrono::Utc::now(),
            )
            .await
            .unwrap();
            // Saying yes often does not loosen anything by itself: after
            // the third yes the user is asked once, and their answer is
            // what counts (see `proactive::learning`).
            assert_eq!(
                judged(true).await,
                Some(ToolPolicy::Ask),
                "after {round} approvals"
            );
        }
        set_policies(db, user, &one("fixture-cap", "add", ToolPolicy::Allow))
            .await
            .unwrap();
        assert_eq!(judged(true).await, Some(ToolPolicy::Allow));
        delete_user_policy(db, user, "fixture-cap", "add")
            .await
            .unwrap();

        // A person's details: a careful Selu asks before it fetches them on
        // its own, and not when the user is there.
        set_independence(&app, "careful").await;
        let details = |unattended: bool| async move {
            judge(
                db,
                user,
                "device:book",
                "look_up",
                Some(Risk::PersonalDetail),
                unattended,
            )
            .await
            .unwrap()
            .policy
        };
        assert_eq!(details(false).await, Some(ToolPolicy::Allow));
        assert_eq!(details(true).await, Some(ToolPolicy::Ask));
    }
}
