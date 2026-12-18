-- Why a check of something watched did not work, for whoever looks after
-- this Selu. `last_error` stays the coarse code the person's row is worded
-- from; these say which case it was and since when. Only codes core knows by
-- itself are kept here — never what a tool or the outside world said.
ALTER TABLE sources ADD COLUMN last_error_cause TEXT;
ALTER TABLE sources ADD COLUMN first_failed_at TEXT;
ALTER TABLE sources ADD COLUMN last_failed_at TEXT;
-- Failed checks since the last one that worked.
ALTER TABLE sources ADD COLUMN failed_polls INTEGER NOT NULL DEFAULT 0;
