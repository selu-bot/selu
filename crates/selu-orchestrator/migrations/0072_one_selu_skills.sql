-- One Selu with skills (M2-S3).
--
-- There is one assistant now. What used to be an "agent" with its own model,
-- autonomy level and per-user access is a skill: a pack of tools and
-- instructions for the one assistant. Conversations, the profile and the
-- notes are not touched.

-- ── Tables nothing reads any more ────────────────────────────────────────────
-- `user_personality` was replaced by the profile long ago and references
-- `agents`, so it goes first.
DROP TABLE IF EXISTS user_personality;
DROP TABLE IF EXISTS user_agent_access;
DROP TABLE IF EXISTS user_agent_runtime_settings;

-- ── agents → skills ──────────────────────────────────────────────────────────
-- The rename also rewrites the foreign key in
-- `agent_package_activation_journal`. None of the dropped columns is part of
-- a key, an index or a constraint, so they can be dropped in place.
ALTER TABLE agents RENAME TO skills;
ALTER TABLE skills DROP COLUMN provider_id;
ALTER TABLE skills DROP COLUMN model_id;
ALTER TABLE skills DROP COLUMN temperature;
ALTER TABLE skills DROP COLUMN max_tool_loop_iterations;
ALTER TABLE skills DROP COLUMN autonomy_level;
ALTER TABLE skills DROP COLUMN max_delegation_hops;
ALTER TABLE skills DROP COLUMN image_provider_id;
ALTER TABLE skills DROP COLUMN image_model_id;

-- ── Tool policies lose the agent key ─────────────────────────────────────────
-- A tool is identified by its capability and its name. Where several agents
-- held a row for the same tool, one row remains:
--   * built-in tools keep the row of the assistant itself (`default`) when it
--     has one;
--   * otherwise the most restrictive row wins (block, then ask, then allow).
-- The rows of two built-in tools that no longer exist are not carried over.
CREATE TABLE global_tool_policies_new (
    id            TEXT PRIMARY KEY,
    capability_id TEXT NOT NULL,
    tool_name     TEXT NOT NULL,
    policy        TEXT NOT NULL CHECK(policy IN ('allow', 'ask', 'block')),
    created_at    DATETIME DEFAULT (datetime('now')),
    updated_at    DATETIME DEFAULT (datetime('now')),
    UNIQUE(capability_id, tool_name)
);

INSERT INTO global_tool_policies_new (id, capability_id, tool_name, policy, created_at, updated_at)
SELECT id, capability_id, tool_name, policy, created_at, updated_at
FROM (
    SELECT id, capability_id, tool_name, policy, created_at, updated_at,
           ROW_NUMBER() OVER (
               PARTITION BY capability_id, tool_name
               ORDER BY
                   CASE WHEN capability_id = '__builtin__' AND agent_id = 'default' THEN 0 ELSE 1 END,
                   CASE policy WHEN 'block' THEN 0 WHEN 'ask' THEN 1 ELSE 2 END,
                   id
           ) AS position
    FROM global_tool_policies
    WHERE NOT (capability_id = '__builtin__'
               AND tool_name IN ('delegate_to_agent', 'emit_event'))
)
WHERE position = 1;

DROP TABLE global_tool_policies;
ALTER TABLE global_tool_policies_new RENAME TO global_tool_policies;

CREATE TABLE tool_policies_new (
    id            TEXT PRIMARY KEY,
    user_id       TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    tool_name     TEXT NOT NULL,
    policy        TEXT NOT NULL CHECK(policy IN ('allow', 'ask', 'block')),
    created_at    DATETIME DEFAULT (datetime('now')),
    updated_at    DATETIME DEFAULT (datetime('now')),
    UNIQUE(user_id, capability_id, tool_name)
);

INSERT INTO tool_policies_new (id, user_id, capability_id, tool_name, policy, created_at, updated_at)
SELECT id, user_id, capability_id, tool_name, policy, created_at, updated_at
FROM (
    SELECT id, user_id, capability_id, tool_name, policy, created_at, updated_at,
           ROW_NUMBER() OVER (
               PARTITION BY user_id, capability_id, tool_name
               ORDER BY
                   CASE WHEN capability_id = '__builtin__' AND agent_id = 'default' THEN 0 ELSE 1 END,
                   CASE policy WHEN 'block' THEN 0 WHEN 'ask' THEN 1 ELSE 2 END,
                   id
           ) AS position
    FROM tool_policies
    WHERE NOT (capability_id = '__builtin__'
               AND tool_name IN ('delegate_to_agent', 'emit_event'))
)
WHERE position = 1;

DROP TABLE tool_policies;
ALTER TABLE tool_policies_new RENAME TO tool_policies;
