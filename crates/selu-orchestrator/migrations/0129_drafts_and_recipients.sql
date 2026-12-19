-- A question about a call whose text the person may change before they
-- allow it, and about a call that reaches someone.
--
-- `draft_field` names the argument of the stored call that holds the text;
-- the text itself stays where it always was, in `args_json`, so that what
-- is stored is exactly what runs. `draft_answers` is what the text answers
-- (the message that came in), shown above it.
ALTER TABLE approvals ADD COLUMN draft_field TEXT;
ALTER TABLE approvals ADD COLUMN draft_answers TEXT;
ALTER TABLE approvals ADD COLUMN draft_max_chars INTEGER;
ALTER TABLE approvals ADD COLUMN draft_edited INTEGER NOT NULL DEFAULT 0;

-- Who the call reaches, as the skill's tool declares it: a stable key and
-- the name a person knows them by. `recipient_never`: "just do it" can
-- never be offered for this one (a group, a list).
ALTER TABLE approvals ADD COLUMN recipient_key TEXT;
ALTER TABLE approvals ADD COLUMN recipient_name TEXT;
ALTER TABLE approvals ADD COLUMN recipient_never INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_approvals_recipient
    ON approvals(user_id, capability_id, tool_name, recipient_key)
    WHERE recipient_key IS NOT NULL;

-- "You've said yes to this for her three times — shall I just do it for
-- her from now on?" Asked once per action and recipient; a yes is that
-- person's own allowance for exactly that recipient.
CREATE TABLE recipient_trust (
  id             TEXT PRIMARY KEY,
  user_id        TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  capability_id  TEXT NOT NULL,
  tool_name      TEXT NOT NULL,
  recipient_key  TEXT NOT NULL,
  recipient_name TEXT,
  card_id        TEXT,
  answer         TEXT,                     -- NULL while it waits | yes | no | withdrawn
  created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  answered_at    TEXT,
  UNIQUE(user_id, capability_id, tool_name, recipient_key)
);
