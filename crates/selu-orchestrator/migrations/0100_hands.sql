-- M5 — hands: things the Selu does on a device, asking first, and taking back.

-- ── Device commands ──────────────────────────────────────────────────────────
-- Something a paired device is asked to do. The row is the queue: a command
-- waits here until a device reports what became of it, whatever woke the device.
CREATE TABLE device_commands (
  id            TEXT PRIMARY KEY,                -- also the idempotency key on the device
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  device_id     TEXT REFERENCES devices(id) ON DELETE CASCADE,  -- NULL = any device that offers it
  action        TEXT NOT NULL,                   -- '<connector id>.<verb>', as the connector's descriptor declared it
  args_json     TEXT NOT NULL,
  summary       TEXT NOT NULL,                   -- one plain sentence in the user's language: what it does
  state         TEXT NOT NULL DEFAULT 'pending', -- pending|sent|done|failed|expired|cancelled|needs_user
  needs_unlock  INTEGER NOT NULL DEFAULT 0,
  offer_tap     INTEGER NOT NULL DEFAULT 0,      -- 1 = worth a notification the user can tap when the device stays silent
  run_id        TEXT,
  tool_call_id  TEXT,
  approval_id   TEXT,
  card_id       TEXT,
  undo_of       TEXT,                            -- the activity entry this command takes back
  result_json   TEXT,
  error_code    TEXT,
  undo_json     TEXT,
  attempts      INTEGER NOT NULL DEFAULT 0,
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  sent_at       TEXT,
  hinted_at     TEXT,                            -- when a device was last nudged to come and fetch it
  offered_at    TEXT,                            -- when it was put in front of the user to tap
  completed_at  TEXT,
  expires_at    TEXT NOT NULL
);
CREATE INDEX idx_device_commands_pending ON device_commands(user_id, state, created_at);
CREATE INDEX idx_device_commands_expiry ON device_commands(state, expires_at);

-- ── Approvals ────────────────────────────────────────────────────────────────
-- A tool call that waits for the user's yes or no. The call is stored exactly
-- as it will run, so the answer can arrive hours later and after a restart.
DROP TABLE pending_tool_approvals;

CREATE TABLE approvals (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  run_id        TEXT,
  thread_id     TEXT,
  pipe_id       TEXT,                            -- the channel it was asked on, when it was asked in a conversation
  tool_call_id  TEXT,
  mode          TEXT NOT NULL DEFAULT 'chat',    -- chat|proactive: the kind of run that asked
  capability_id TEXT NOT NULL,
  tool_name     TEXT NOT NULL,
  call_name     TEXT NOT NULL,                   -- the tool as the model called it; what is run on "yes"
  args_json     TEXT NOT NULL,
  tool_label    TEXT NOT NULL DEFAULT '',        -- the tool's name in the user's language
  summary       TEXT NOT NULL,                   -- plain-language "Send the offer to Anna (anna@…)"
  risk          TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'pending', -- pending|approved|denied|expired
  decided_via   TEXT,                            -- app|notification|web|channel
  card_id       TEXT,                            -- several calls can wait on one card
  result_json   TEXT,                            -- what running it answered
  error_code    TEXT,
  executed_at   TEXT,
  expires_at    TEXT NOT NULL,
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  decided_at    TEXT
);
CREATE INDEX idx_approvals_user_status ON approvals(user_id, status, created_at);
CREATE INDEX idx_approvals_thread ON approvals(thread_id, status);
CREATE INDEX idx_approvals_card ON approvals(card_id);
CREATE INDEX idx_approvals_expiry ON approvals(status, expires_at);

-- ── Risk classes ─────────────────────────────────────────────────────────────
-- A tool that is found at run time says how risky it is in the same answer.
ALTER TABLE discovered_tools ADD COLUMN risk TEXT;

-- A default that was only suggested when a skill was set up gives way to the
-- tool's risk class once the skill declares one. A policy somebody chose for
-- one tool does not. Rows that exist were suggested at set-up.
ALTER TABLE global_tool_policies ADD COLUMN chosen INTEGER NOT NULL DEFAULT 0;

-- ── Where new things go ──────────────────────────────────────────────────────
-- When more than one provider can create something of a shared concept, the
-- user says once where new ones go.
CREATE TABLE concept_destinations (
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  concept     TEXT NOT NULL,
  provider_id TEXT NOT NULL,
  chosen_at   TEXT NOT NULL DEFAULT (datetime('now')),
  PRIMARY KEY (user_id, concept)
);
