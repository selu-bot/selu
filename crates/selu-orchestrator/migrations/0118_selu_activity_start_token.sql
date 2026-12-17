-- A phone gives one "start an activity" token per kind of activity: the one
-- for "working on it" cannot start what the Selu shows of its own accord.
ALTER TABLE devices ADD COLUMN selu_activity_start_token TEXT;

-- When an activity's moment came, so the phone is told once ("time to go").
ALTER TABLE selu_activities ADD COLUMN reached_at TEXT;
