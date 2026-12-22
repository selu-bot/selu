-- A task that needs many steps is possible, and a turn that uses up what it
-- may take ends with an answer instead of a failure.
--
-- How long a person's Selu keeps at one thing is theirs to say, under Your
-- Selu: `short`, `normal` or `long` (how many rounds of tool calls one turn
-- may take, and how long), whether it is given a little more when it is
-- visibly getting somewhere, and whether it stops early when it goes in
-- circles. The numbers behind the words are in `persona::Persona::allowance`.
ALTER TABLE selu_persona ADD COLUMN task_length TEXT NOT NULL DEFAULT 'normal';
ALTER TABLE selu_persona ADD COLUMN task_extend INTEGER NOT NULL DEFAULT 1;
ALTER TABLE selu_persona ADD COLUMN task_stop_when_stuck INTEGER NOT NULL DEFAULT 1;

-- The reply of a turn that ended before its task was done: it says how far
-- the Selu got. While it is the newest reply of its conversation, the next
-- turn reads everything since the request that started the work, so that
-- "go on" carries on from there, and the apps can offer "go on".
ALTER TABLE messages ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
