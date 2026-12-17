-- M7: learning and trust.

-- A rule about what deserves attention now says where it stands:
--   active    it applies
--   off       the user switched it off
--   proposed  the Selu noticed a habit and asked; it applies only after a yes
--   declined  the user said no to that question; it is not asked again
--   replaced  a card's earlier "less / more like this" that no longer holds
-- `active` stays, as 1 exactly when `state` is 'active': the rule tier and
-- the cheap model read only that.
ALTER TABLE attention_rules ADD COLUMN state TEXT NOT NULL DEFAULT 'active';
UPDATE attention_rules
   SET state = CASE WHEN active = 1 THEN 'active'
                    WHEN origin = 'feedback' THEN 'replaced'
                    ELSE 'off' END;
ALTER TABLE attention_rules ADD COLUMN updated_at TEXT;
-- What the user reads under "How I decide", in their language, for a rule
-- the Selu worded itself. NULL: `rule_text` is the user's own words.
ALTER TABLE attention_rules ADD COLUMN shown_text TEXT;
CREATE INDEX idx_attention_rules_topic ON attention_rules(user_id, topic_key);

-- "You've said yes to this three times — shall I just do it from now on?"
-- Asked once per action; the answer is stored as the user's own policy for
-- that tool.
CREATE TABLE trust_offers (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  capability_id TEXT NOT NULL,
  tool_name     TEXT NOT NULL,
  card_id       TEXT,
  answer        TEXT,                      -- NULL while it waits | yes | no
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  answered_at   TEXT,
  UNIQUE(user_id, capability_id, tool_name)
);

-- When what was learned about a person or the user's day was last brought
-- up to date.
ALTER TABLE people ADD COLUMN importance_learned_at TEXT;
ALTER TABLE selu_persona ADD COLUMN routine_learned_at TEXT;
