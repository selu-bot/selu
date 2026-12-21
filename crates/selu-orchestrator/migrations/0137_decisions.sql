-- What the person said about one thing their Selu decided on: that they
-- should have been told, or that they did not need it. Kept with the thing
-- itself, so it goes when the thing goes (activity/retention.rs).
ALTER TABLE signals ADD COLUMN said TEXT;        -- should_have_told | not_needed
ALTER TABLE signals ADD COLUMN said_at TEXT;
ALTER TABLE signals ADD COLUMN said_words TEXT;  -- a few words of their own, optional

CREATE INDEX idx_signals_user_received ON signals(user_id, received_at DESC);
