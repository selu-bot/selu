-- Proactive Selu, milestone M6: listeners.
--
-- A skill may declare a tool that stays open, through which it reports the
-- moment something happens. For such a source core records how the stream
-- is doing, so "What I watch" can say it and the polled watcher it stands
-- in for knows when to rest:
--   NULL      not listened to (nothing asks for it, or the user stopped it)
--   open      the stream is open
--   retrying  the stream broke or could not be opened; core tries again
--   waiting   wanted, but as many listeners as this instance holds are open

ALTER TABLE sources ADD COLUMN listen_state TEXT;
CREATE INDEX idx_sources_listening ON sources(mode, listen_state);
