-- Whether the user's time zone was chosen by a person (in settings, at
-- account creation) or is still the column default. A device may fill in the
-- zone on its first sync only while nobody has chosen one.
ALTER TABLE users ADD COLUMN timezone_chosen INTEGER NOT NULL DEFAULT 0;

-- Anything other than the default was set by someone.
UPDATE users SET timezone_chosen = 1 WHERE TRIM(timezone) NOT IN ('', 'UTC');
