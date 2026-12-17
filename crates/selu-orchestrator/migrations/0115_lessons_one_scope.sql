-- M7-S4: there is one Selu per user, so what it learned about working with
-- that user has one scope. The agent column goes from the lesson tables.

DROP INDEX IF EXISTS idx_turn_signals_agent_user;
DROP INDEX IF EXISTS idx_agent_insights_active;
DROP INDEX IF EXISTS idx_agent_insights_agent_user;

-- The same lesson learned under two names is one lesson: the stronger row
-- stays.
DELETE FROM agent_insights
 WHERE rowid NOT IN (
   SELECT rowid FROM (
     SELECT rowid,
            ROW_NUMBER() OVER (
              PARTITION BY user_id, lesson_text
              ORDER BY (status = 'active') DESC, confidence DESC, updated_at DESC
            ) AS place
     FROM agent_insights
   ) WHERE place = 1
 );

ALTER TABLE turn_signals DROP COLUMN agent_id;
ALTER TABLE agent_insights DROP COLUMN agent_id;

CREATE INDEX idx_turn_signals_user ON turn_signals(user_id, created_at);
CREATE INDEX idx_agent_insights_active
    ON agent_insights(user_id, status) WHERE status = 'active';
CREATE INDEX idx_agent_insights_user ON agent_insights(user_id, updated_at DESC);
