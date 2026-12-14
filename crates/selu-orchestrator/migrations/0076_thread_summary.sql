-- The rolling summary of the Selu chat (the one `main` thread per user).
--
-- When the chat grows past its history budget, the older messages are folded
-- into `summary` by the utility model. The messages themselves stay: the user
-- can still scroll back to them. `summary_through` is the id of the newest
-- message the summary covers; a turn's prompt carries the summary and only
-- the messages after that one. Both stay NULL for every other thread.
ALTER TABLE threads ADD COLUMN summary TEXT;
ALTER TABLE threads ADD COLUMN summary_through TEXT;
