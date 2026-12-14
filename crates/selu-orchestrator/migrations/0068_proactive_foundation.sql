-- Proactive Selu, milestone M1: the foundation every later milestone builds on.
--
-- The shapes are created in full now so later milestones add behaviour, not
-- columns. Nothing here names a skill, a device connector or a kind of thing
-- only one provider knows: behaviour is read from `providers.declaration_json`.

-- ── Devices ──────────────────────────────────────────────────────────────────
CREATE TABLE devices (
  id              TEXT PRIMARY KEY,
  user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  platform        TEXT NOT NULL,
  model           TEXT,
  os_version      TEXT,
  app_version     TEXT,
  token_hash      TEXT NOT NULL UNIQUE,          -- SHA-256 of the bearer token; the token itself is never stored
  payload_key_enc TEXT NOT NULL,                 -- 256-bit notification key, encrypted with SELU__ENCRYPTION_KEY
  push_token      TEXT,
  push_env        TEXT,                          -- sandbox|production
  la_start_token  TEXT,
  widget_push_token TEXT,
  capabilities_json TEXT NOT NULL DEFAULT '{}',  -- keyed by connector id
  connectors_hash TEXT,                          -- hash of the connector descriptors last accepted from this device
  context_seq     INTEGER NOT NULL DEFAULT 0,
  last_seen_at    TEXT,
  last_context_at TEXT,
  last_wake_reason TEXT,
  revoked_at      TEXT,
  created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_devices_user ON devices(user_id, revoked_at);

-- ── Providers and sources ────────────────────────────────────────────────────
CREATE TABLE providers (
  id               TEXT PRIMARY KEY,       -- 'skill:<capability id>' | 'device:<connector id>' | 'core:<name>'
  origin           TEXT NOT NULL,          -- skill|device|core
  contract         INTEGER NOT NULL,
  declaration_json TEXT NOT NULL,
  declaration_hash TEXT NOT NULL,
  status           TEXT NOT NULL DEFAULT 'ok',   -- ok|partial|ignored
  problems_json    TEXT NOT NULL DEFAULT '[]',   -- stable codes, never raw errors
  updated_at       TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE sources (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  provider_id   TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  decl_id       TEXT NOT NULL,
  mode          TEXT NOT NULL,          -- watch|listen|sync|inbound
  name          TEXT NOT NULL,
  config_json   TEXT NOT NULL DEFAULT '{}',   -- no secrets; secrets live in user_credentials
  cursor_json   TEXT,
  enabled       INTEGER NOT NULL DEFAULT 1,   -- set by core, not by a user switch: is this being watched right now
  pace          TEXT NOT NULL DEFAULT 'normal',  -- fast|normal|slow|rest — what core currently wants
  pace_reason   TEXT,                   -- one plain sentence, shown under "What I watch"
  stopped_by_user INTEGER NOT NULL DEFAULT 0, -- the user's veto; core never restarts what the user stopped
  sensitivity   TEXT NOT NULL DEFAULT 'normal',  -- normal|private
  created_by    TEXT NOT NULL DEFAULT 'user',    -- user|selu
  poll_every_s  INTEGER,
  next_poll_at  TEXT,
  last_ok_at    TEXT,
  last_error    TEXT,                   -- stable code, never a raw error
  created_at    TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_sources_user ON sources(user_id, mode);
-- One source per declared entry and user. Inbound doors are the exception:
-- a user may open several.
CREATE UNIQUE INDEX idx_sources_declared
  ON sources(user_id, provider_id, decl_id)
  WHERE mode <> 'inbound';

-- ── Context store ────────────────────────────────────────────────────────────
CREATE TABLE context_items (
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source_id    TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  concept      TEXT NOT NULL,           -- closed list owned by core
  external_id  TEXT NOT NULL,
  match_key    TEXT,
  title        TEXT NOT NULL,
  people_json  TEXT NOT NULL DEFAULT '[]',
  device_id    TEXT REFERENCES devices(id) ON DELETE SET NULL,
  data_json    TEXT NOT NULL,
  starts_at    TEXT,
  ends_at      TEXT,
  content_hash TEXT NOT NULL,
  observed_at  TEXT NOT NULL,
  deleted      INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (user_id, source_id, concept, external_id)
);
CREATE INDEX idx_context_match ON context_items(user_id, concept, match_key);
CREATE INDEX idx_context_time ON context_items(user_id, concept, starts_at);

-- ── Signals ──────────────────────────────────────────────────────────────────
CREATE TABLE signals (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source_id     TEXT REFERENCES sources(id) ON DELETE SET NULL,
  provider_id   TEXT NOT NULL,
  kind          TEXT NOT NULL,
  dedup_key     TEXT NOT NULL,
  title         TEXT NOT NULL,
  people_json   TEXT NOT NULL DEFAULT '[]',
  refs_json     TEXT NOT NULL DEFAULT '[]',
  topic_text    TEXT,
  hint_importance TEXT,
  hint_urgency  TEXT,
  sensitivity   TEXT NOT NULL DEFAULT 'normal',
  recall_json   TEXT,
  payload_json  TEXT NOT NULL,          -- the item as the provider gave it; untrusted text
  occurred_at   TEXT NOT NULL,
  received_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  status        TEXT NOT NULL DEFAULT 'new',  -- new|dropped|held|escalated|handled
  tier          INTEGER,
  score         INTEGER,
  reason        TEXT,
  run_id        TEXT,
  expires_at    TEXT,
  UNIQUE (user_id, dedup_key)
);
CREATE INDEX idx_signals_pending ON signals(user_id, status, received_at);

-- ── Wake-ups ─────────────────────────────────────────────────────────────────
CREATE TABLE wakeups (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  due_at      TEXT NOT NULL,
  reason      TEXT NOT NULL,
  kind        TEXT NOT NULL,            -- loop|event_lead|day_start|digest|recheck|recurring
  ref_json    TEXT,
  recurrence  TEXT,
  status      TEXT NOT NULL DEFAULT 'pending',  -- pending|fired|cancelled
  created_by  TEXT NOT NULL,            -- planner|selu|user_request
  created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_wakeups_due ON wakeups(status, due_at);
CREATE INDEX idx_wakeups_user_kind ON wakeups(user_id, kind, status);

-- ── Cards ────────────────────────────────────────────────────────────────────
CREATE TABLE cards (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind          TEXT NOT NULL,          -- heads_up|briefing|suggestion|approval|done|question
  title         TEXT NOT NULL,
  body_md       TEXT NOT NULL,
  why           TEXT NOT NULL,
  topic_key     TEXT NOT NULL,
  refs_json     TEXT NOT NULL DEFAULT '[]',
  people_json   TEXT NOT NULL DEFAULT '[]',
  importance    INTEGER NOT NULL,       -- 0..100
  urgency       TEXT NOT NULL,          -- now|today|whenever
  decision      TEXT NOT NULL,          -- notify|digest|silent|ask
  decision_note TEXT,
  actions_json  TEXT NOT NULL DEFAULT '[]',
  signal_ids    TEXT NOT NULL DEFAULT '[]',
  run_id        TEXT,
  digest_card_id TEXT REFERENCES cards(id),
  thread_message_id TEXT,
  status        TEXT NOT NULL DEFAULT 'pending', -- pending|delivered|seen|opened|acted|dismissed|snoozed|expired
  feedback      TEXT,
  deliver_after TEXT,
  expires_at    TEXT,
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  delivered_at  TEXT,
  seen_at       TEXT,
  acted_at      TEXT,
  feedback_at   TEXT
);
CREATE INDEX idx_cards_user_status ON cards(user_id, status, created_at DESC);
CREATE INDEX idx_cards_user_topic ON cards(user_id, topic_key, created_at DESC);

-- ── Notification outbox ──────────────────────────────────────────────────────
CREATE TABLE notification_outbox (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  device_id   TEXT REFERENCES devices(id) ON DELETE CASCADE,   -- NULL when routed to a messaging channel
  channel     TEXT NOT NULL,          -- apns_alert|apns_background|apns_live_activity|apns_widget|messaging
  pipe_id     TEXT,
  card_id     TEXT,
  command_id  TEXT,
  category    TEXT,
  interruption TEXT,
  collapse_id TEXT,
  thread_key  TEXT,
  payload_enc TEXT NOT NULL,          -- encrypted at rest; decrypted only at send time
  status      TEXT NOT NULL DEFAULT 'queued',   -- queued|sent|failed|dropped
  attempts    INTEGER NOT NULL DEFAULT 0,
  last_error  TEXT,                   -- stable code, never a raw error
  created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  sent_at     TEXT
);
CREATE INDEX idx_outbox_status ON notification_outbox(status, created_at);

-- ── Existing tables ──────────────────────────────────────────────────────────
-- `threads.thread_kind` has no CHECK, so the new values `main` (the Selu chat,
-- one per user) and `notebook` (hidden; proactive runs write here) only need
-- their uniqueness rules.
CREATE UNIQUE INDEX idx_threads_one_main
  ON threads(user_id) WHERE thread_kind = 'main';
CREATE UNIQUE INDEX idx_threads_one_notebook
  ON threads(user_id) WHERE thread_kind = 'notebook';

ALTER TABLE messages ADD COLUMN card_id TEXT;
CREATE INDEX idx_messages_card ON messages(card_id) WHERE card_id IS NOT NULL;

ALTER TABLE conversation_runs ADD COLUMN "trigger" TEXT NOT NULL DEFAULT 'user_message';  -- user_message|signal|wakeup|digest|approval|device_result
ALTER TABLE conversation_runs ADD COLUMN trigger_ref TEXT;
ALTER TABLE conversation_runs ADD COLUMN mode TEXT;   -- chat|proactive
