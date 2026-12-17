-- A rule the person stated can say what it matches, so that the rule tier
-- decides and no model has to: the kinds of signal, and what about them
-- (a named place, a person, one watched thing). It also says whether each
-- time gets its own notification and whether quiet hours are passed over.
-- NULL: words only, read by the cheap model as before.
ALTER TABLE attention_rules ADD COLUMN match_json TEXT;

-- The stated rule that passed a signal on, and the one a card was made
-- under. Such a card notifies whatever a model thinks of it.
ALTER TABLE signals ADD COLUMN rule_id TEXT;
ALTER TABLE cards ADD COLUMN rule_id TEXT;
CREATE INDEX idx_signals_rule ON signals(user_id, rule_id, occurred_at);
