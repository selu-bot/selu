-- The first look after a phone was connected (M3-fix): once a newly paired
-- device has sent what it shares in full for the first time, the Selu takes
-- one look through the normal path. This is the moment that look was planned.
--
-- Forward only. Devices that have shared something before this migration are
-- marked as done, so only phones connected from now on get a first look.
ALTER TABLE devices ADD COLUMN first_look_at TEXT;

UPDATE devices SET first_look_at = datetime('now') WHERE last_context_at IS NOT NULL;
