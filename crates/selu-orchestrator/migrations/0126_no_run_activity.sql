-- "Working on it" is no longer put on a phone's Lock Screen while the Selu
-- answers: when the answer is there, the phone gets one notification.
--
-- The token a phone gave to start that activity with is of no use any more.
-- (The token for what the Selu shows of its own accord — when to leave,
-- something under way — is `selu_activity_start_token` and stays.)
ALTER TABLE devices DROP COLUMN la_start_token;

-- `live_activities` stays: it holds the tokens of what the Selu shows of its
-- own accord. A row that belongs to a run — reported by an app from before
-- this change — is left in place on purpose: the next pass of the outbox
-- ends that activity through its token and forgets it then
-- (`notifications::activity`), so no phone keeps one that never ends.
