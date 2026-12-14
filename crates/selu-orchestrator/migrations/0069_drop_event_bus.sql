-- The event bus (emit_event, subscriptions, fanout) is removed; signals and
-- the proactivity engine replace it. Drop its tables and indexes.
DROP INDEX IF EXISTS idx_event_subs_user_event;
DROP INDEX IF EXISTS idx_agent_events_type;
DROP INDEX IF EXISTS idx_agent_events_processed;
DROP TABLE IF EXISTS event_subscriptions;
DROP TABLE IF EXISTS agent_events;
