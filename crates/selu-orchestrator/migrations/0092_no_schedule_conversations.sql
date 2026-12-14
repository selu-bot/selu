-- Schedules are gone (0080); what one of them left behind is an ordinary
-- conversation from here on (M3-fix). Such a conversation was listed even
-- when nobody had written in it, so it gets the start it never had.
--
-- Forward only. No conversation and no message is removed.
UPDATE threads
SET thread_kind = 'conversation',
    started_at = COALESCE(started_at, created_at)
WHERE thread_kind = 'schedule';
