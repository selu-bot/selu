-- The Selu itself: one row per user. Each user of the same server has their
-- own Selu — its name, look, voice and temperament, and how and when it may
-- get in touch. A user without a row has the defaults below.
CREATE TABLE selu_persona (
  user_id              TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  name                 TEXT NOT NULL DEFAULT 'Selu',     -- what the user calls it
  user_nickname        TEXT,                             -- what it calls the user
  look_json            TEXT NOT NULL DEFAULT '{}',       -- ids from the parts catalogue; stored as sent
  voice_json           TEXT NOT NULL DEFAULT '{}',       -- a preference; resolved on the device
  warmth               INTEGER NOT NULL DEFAULT 2,       -- 0..3  matter-of-fact … affectionate
  humour               INTEGER NOT NULL DEFAULT 1,       -- 0..3
  brevity              INTEGER NOT NULL DEFAULT 2,       -- 0..3  chatty … terse
  formality            TEXT NOT NULL DEFAULT 'du',       -- du|sie (casual|polite in English)
  custom_instructions  TEXT,                             -- free text "about how I should be"
  proactivity          TEXT NOT NULL DEFAULT 'balanced', -- quiet|balanced|eager
  independence         TEXT NOT NULL DEFAULT 'careful',  -- careful|balanced|trusted
  reach_pipe_id        TEXT,                             -- "also reach me on …": a messaging channel for cards
  quiet_start_local    TEXT NOT NULL DEFAULT '22:00',
  quiet_end_local      TEXT NOT NULL DEFAULT '07:00',
  day_start_local      TEXT,                             -- NULL = the end of quiet hours
  briefing_mode        TEXT NOT NULL DEFAULT 'when_useful', -- always|when_useful|never
  private_mode         INTEGER NOT NULL DEFAULT 0,       -- 1 = only local models may read what it watches
  created_at           TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
);
