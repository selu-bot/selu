-- Schedules are gone as a product concept: reminders and repeating looks are
-- wake-ups (`wakeups`), and what is pending is an open loop (`open_loops`).
-- Conversations that a schedule produced keep their messages and their kind.
DROP INDEX IF EXISTS idx_threads_pipe_schedule;
ALTER TABLE threads DROP COLUMN schedule_id;
DROP TABLE IF EXISTS schedule_pipes;
DROP TABLE IF EXISTS schedules;
-- The built-in tools that made schedules no longer exist.
DELETE FROM tool_policies WHERE capability_id = '__builtin__' AND tool_name IN ('set_schedule', 'set_reminder');
DELETE FROM global_tool_policies WHERE capability_id = '__builtin__' AND tool_name IN ('set_schedule', 'set_reminder');
