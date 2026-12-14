-- Proactive Selu, milestone M2 (M2-S7): usage accounting and the utility model.
--
-- One row per model call. Budgets (M3) and the usage summary read from here.
-- No foreign keys on purpose: a usage row must outlive the user, thread or
-- run it belongs to, and writing it must never fail because one of them is
-- already gone.
CREATE TABLE llm_usage (
  id                  TEXT PRIMARY KEY,
  user_id             TEXT,                          -- NULL for calls made for nobody in particular
  run_id              TEXT,                          -- proactive run, when the call belongs to one
  thread_id           TEXT,                          -- conversation, when the call belongs to one
  role                TEXT NOT NULL DEFAULT 'main'
                      CHECK (role IN ('main', 'utility')),
  purpose             TEXT NOT NULL,                 -- chat|deliberate|title|extract|reflect|profile_dedupe|nl_parse (later: triage|digest)
  provider_id         TEXT NOT NULL,
  model_id            TEXT NOT NULL,
  input_tokens        INTEGER NOT NULL DEFAULT 0,    -- the whole prompt, cached parts included
  output_tokens       INTEGER NOT NULL DEFAULT 0,
  cached_input_tokens INTEGER NOT NULL DEFAULT 0,    -- part of input_tokens read from the provider's prompt cache
  cache_write_tokens  INTEGER NOT NULL DEFAULT 0,    -- part of input_tokens written to the provider's prompt cache
  created_at          TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_llm_usage_created ON llm_usage(created_at);
CREATE INDEX idx_llm_usage_user_created ON llm_usage(user_id, created_at);
CREATE INDEX idx_llm_usage_run ON llm_usage(run_id) WHERE run_id IS NOT NULL;

-- The utility model: a second row next to 'global'. Empty means "use the
-- main model" for titles, extraction, reflection and other helper calls.
INSERT OR IGNORE INTO default_model_config (id, provider_id, model_id) VALUES ('utility', '', '');
