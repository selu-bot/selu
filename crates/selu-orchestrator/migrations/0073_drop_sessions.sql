-- Sessions are gone: a conversation (thread) is the runtime scope.
--
-- Every conversation, message, run, event, memory and artifact reference is
-- kept. `threads` and `messages` lose their `session_id` column in place
-- (ALTER TABLE … DROP COLUMN) instead of being rebuilt: a migration runs in a
-- transaction with foreign keys on, and dropping `threads` there would run
-- the ON DELETE CASCADE of `conversation_runs` and `conversation_events`
-- and delete every run and event. Dropping a column touches no row of any
-- other table, and keeps every index and the `trg_messages_ms_precision`
-- trigger as they are.

-- ── Workspaces: keyed by conversation ────────────────────────────────────────
-- A workspace belonged to a session. Where that session served exactly one
-- conversation the row moves to that conversation; otherwise there is no
-- single owner and the row is marked destroyed (its `thread_id` then holds
-- the old session id, for the record). Docker volumes are named after the
-- key, so a volume of the old naming is not picked up again either way.
CREATE TABLE workspaces_new (
    id              TEXT PRIMARY KEY,
    thread_id       TEXT NOT NULL,
    capability_id   TEXT NOT NULL,
    status          TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended', 'destroyed')),
    ttl_hours       INTEGER NOT NULL DEFAULT 24,
    created_at      TEXT NOT NULL DEFAULT (datetime('now')),
    suspended_at    TEXT,
    last_active_at  TEXT
);

INSERT INTO workspaces_new
    (id, thread_id, capability_id, status, ttl_hours, created_at, suspended_at, last_active_at)
SELECT w.id,
       COALESCE(owner.thread_id, w.session_id),
       w.capability_id,
       CASE WHEN owner.thread_id IS NULL THEN 'destroyed' ELSE w.status END,
       w.ttl_hours,
       w.created_at,
       w.suspended_at,
       w.last_active_at
FROM workspaces w
LEFT JOIN (
    SELECT session_id, MIN(id) AS thread_id
    FROM threads
    GROUP BY session_id
    HAVING COUNT(*) = 1
) owner ON owner.session_id = w.session_id;

DROP TABLE workspaces;
ALTER TABLE workspaces_new RENAME TO workspaces;

CREATE INDEX idx_workspaces_thread_status ON workspaces(thread_id, status);
CREATE INDEX idx_workspaces_status_last_active ON workspaces(status, last_active_at);

-- ── Approvals: the conversation is already there ─────────────────────────────
ALTER TABLE pending_tool_approvals DROP COLUMN session_id;

-- ── Per-agent session bindings ───────────────────────────────────────────────
DROP TABLE thread_agent_sessions;

-- ── Conversations ────────────────────────────────────────────────────────────
-- `idx_threads_pipe_kind_activity` and `idx_threads_user_status` already
-- cover the lookups by pipe and by status.
DROP INDEX idx_threads_pipe_session;
DROP INDEX idx_threads_session_status;
ALTER TABLE threads DROP COLUMN session_id;

-- ── Messages ─────────────────────────────────────────────────────────────────
DROP INDEX idx_messages_session_id;
ALTER TABLE messages DROP COLUMN session_id;

-- ── Sessions ─────────────────────────────────────────────────────────────────
DROP TABLE sessions;
