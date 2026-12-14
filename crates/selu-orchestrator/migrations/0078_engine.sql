-- Proactive Selu, milestone M3: the engine.
--
-- What the funnel, wake-ups, open loops, feedback and the activity log need.
-- As in 0068, the shapes are created in full so the skills half of M3 adds
-- behaviour, not columns. Nothing here names a skill or a kind of thing only
-- one provider knows.

-- Things that are pending between the user and their Selu.
CREATE TABLE open_loops (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind        TEXT NOT NULL,            -- reminder|follow_up|waiting_on|watch|question|commitment
  title       TEXT NOT NULL,
  detail      TEXT,
  origin_json TEXT,                     -- {message_id} | {signal_id} | {card_id} | {thread_id}
  people_json TEXT NOT NULL DEFAULT '[]',   -- who it is about or who is awaited
  refs_json   TEXT NOT NULL DEFAULT '[]',
  keywords    TEXT,                     -- a few words for recall, written when the loop is created
  due_at      TEXT,
  status      TEXT NOT NULL DEFAULT 'open',   -- open|done|dropped
  created_by  TEXT NOT NULL,            -- user|selu
  created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  closed_at   TEXT
);
CREATE INDEX idx_open_loops_user ON open_loops(user_id, status, created_at);

-- Learned and stated preferences about what deserves attention.
CREATE TABLE attention_rules (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  effect      TEXT NOT NULL,            -- always_tell|never_tell|digest_only|boost|damp
  rule_text   TEXT NOT NULL,            -- the user's own words, shown to the cheap model
  topic_key   TEXT,                     -- exact-match fast path for the rule tier
  cel_filter  TEXT,                     -- optional, evaluated on the signal's envelope and payload
  origin      TEXT NOT NULL,            -- stated|feedback|learned
  confidence  REAL NOT NULL DEFAULT 1.0,
  active      INTEGER NOT NULL DEFAULT 1,
  created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_attention_rules_user ON attention_rules(user_id, active);

-- Priors for triage, updated on every card state change.
CREATE TABLE attention_stats (
  user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  topic_key  TEXT NOT NULL,
  delivered  INTEGER NOT NULL DEFAULT 0,
  opened     INTEGER NOT NULL DEFAULT 0,
  acted      INTEGER NOT NULL DEFAULT 0,
  dismissed  INTEGER NOT NULL DEFAULT 0,
  ignored    INTEGER NOT NULL DEFAULT 0,
  useful     INTEGER NOT NULL DEFAULT 0,
  not_useful INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (user_id, topic_key)
);

-- What the Selu looked at, decided and did, and why.
CREATE TABLE activity_log (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind        TEXT NOT NULL,            -- looked|stayed_quiet|told|held|did|asked|undone|failed|learned
  summary     TEXT NOT NULL,            -- one plain sentence, localised at write time
  why         TEXT,
  run_id      TEXT,
  card_id     TEXT,
  command_id  TEXT,
  approval_id TEXT,
  undo_json   TEXT,
  undone_at   TEXT,
  created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_activity_user ON activity_log(user_id, created_at DESC);

-- Who matters: people and organisations, for the relevance of any signal that names one.
CREATE TABLE people (
  id               TEXT PRIMARY KEY,
  user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind             TEXT NOT NULL DEFAULT 'person',   -- person|org
  name             TEXT NOT NULL,
  relation         TEXT,
  importance       INTEGER NOT NULL DEFAULT 1,       -- 0..3
  identifiers_json TEXT NOT NULL DEFAULT '[]',       -- [{type, value, provider_id?, confirmed}]
  nickname         TEXT,
  birthday         TEXT,                             -- MM-DD or YYYY-MM-DD
  notes            TEXT,
  source           TEXT NOT NULL DEFAULT 'auto'      -- auto|user|<provider id>
);
CREATE INDEX idx_people_user ON people(user_id, importance DESC);

-- One search index over everything a new signal can relate to. Filled by the
-- recall step of the skills half; created here with the rest of the engine.
CREATE VIRTUAL TABLE recall_index USING fts5(
  text,
  user_id UNINDEXED, item_type UNINDEXED,
  item_id UNINDEXED, until UNINDEXED,
  tokenize='unicode61 remove_diacritics 2'
);

-- Where a note came from, for notes about something the Selu noticed.
ALTER TABLE agent_memories ADD COLUMN origin_json TEXT;
ALTER TABLE agent_memories ADD COLUMN people_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE agent_memories ADD COLUMN expires_at TEXT;
ALTER TABLE agent_memories ADD COLUMN confirmed_at TEXT;

-- Signals waiting for the cheap tier are found by status and tier.
CREATE INDEX idx_signals_triage ON signals(status, tier, received_at);
