-- M8: where the phone is (a label only, never coordinates), and what the
-- Selu shows on the Lock Screen besides "working on it".

ALTER TABLE devices ADD COLUMN place_json TEXT;   -- {"label": "home"|null, "since": "…"}
ALTER TABLE devices ADD COLUMN place_at TEXT;

-- Something the Selu shows on the user's Lock Screen for a while: when to
-- leave (`leave_by`) or something under way the user cares about (`watching`).
CREATE TABLE selu_activities (
  id         TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind       TEXT NOT NULL,            -- leave_by|watching
  title      TEXT NOT NULL,
  detail     TEXT,
  until_at   TEXT,                     -- leave_by: when to leave; watching: the expected end
  card_id    TEXT REFERENCES cards(id) ON DELETE SET NULL,
  ended_at   TEXT,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_selu_activities_open ON selu_activities(user_id, ended_at);

-- The moment a running activity on a phone was last told how things stand,
-- so that one whose token arrives late still gets what changed meanwhile.
ALTER TABLE live_activities ADD COLUMN told_at TEXT;
