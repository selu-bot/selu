-- Proactive Selu, milestone M3: skills on the contract.
--
-- Core decides what is watched and how often. `watch_needs` says why
-- something is watched at the pace it is; it is written when an open loop, a
-- rule or the Selu itself names a watch, and read without a model. Nothing
-- here names a skill or a kind of thing only one provider knows.

CREATE TABLE watch_needs (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source_id   TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  pace        TEXT NOT NULL,            -- fast|normal|slow
  reason      TEXT NOT NULL,            -- plain sentence in the user's language
  ref_json    TEXT,                     -- {open_loop_id} | {attention_rule_id} | {interest}
  until       TEXT,                     -- NULL = as long as the reference lives
  created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_watch_needs_source ON watch_needs(source_id);
CREATE INDEX idx_watch_needs_user ON watch_needs(user_id);

-- Polls that fail in a row, and until when a source that kept failing rests.
ALTER TABLE sources ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sources ADD COLUMN paused_until TEXT;
CREATE INDEX idx_sources_due ON sources(mode, next_poll_at);
