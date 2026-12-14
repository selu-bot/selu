-- Noticed notes (M3-S10): what the Selu saw in one of the user's sources and
-- chose to keep. The provenance columns on `agent_memories` exist since 0078;
-- this adds what the lifetime, the search index and the trust rule need.
--
-- Forward only. No note is changed or removed.

-- How many days a noticed note is kept. The clock restarts with this many
-- days each time the note is used; told notes have no lifetime.
ALTER TABLE agent_memories ADD COLUMN keep_days INTEGER;

CREATE INDEX idx_agent_memories_expiry ON agent_memories(expires_at)
  WHERE expires_at IS NOT NULL;

-- A run whose input contained source content — a signal's payload, a result
-- from a skill's tool, or a noticed note. Such a run may not change anything
-- outside without the user's approval.
ALTER TABLE conversation_runs ADD COLUMN read_source_content INTEGER NOT NULL DEFAULT 0;

-- Notes are part of what a new signal can relate to. The index follows the
-- table through triggers, so no writer can forget it; `until` is the moment a
-- noticed note runs out.
-- From here on the triggers are the only writer of note rows; anything an
-- earlier sweep left is replaced.
DELETE FROM recall_index WHERE item_type = 'note';

INSERT INTO recall_index (text, user_id, item_type, item_id, until)
SELECT trim(memory_text || ' ' || tags), user_id, 'note', id, expires_at
FROM agent_memories;

CREATE TRIGGER agent_memories_recall_ai AFTER INSERT ON agent_memories BEGIN
  INSERT INTO recall_index (text, user_id, item_type, item_id, until)
  VALUES (trim(new.memory_text || ' ' || new.tags), new.user_id, 'note', new.id, new.expires_at);
END;

CREATE TRIGGER agent_memories_recall_ad AFTER DELETE ON agent_memories BEGIN
  DELETE FROM recall_index WHERE item_type = 'note' AND item_id = old.id;
END;

CREATE TRIGGER agent_memories_recall_au
AFTER UPDATE OF memory_text, tags, expires_at, user_id ON agent_memories BEGIN
  DELETE FROM recall_index WHERE item_type = 'note' AND item_id = old.id;
  INSERT INTO recall_index (text, user_id, item_type, item_id, until)
  VALUES (trim(new.memory_text || ' ' || new.tags), new.user_id, 'note', new.id, new.expires_at);
END;
