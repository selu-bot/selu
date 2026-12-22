-- A conversation is read in its own order: the instant a message was
-- written or said, then the order it was stored in (`rowid`, which every
-- index carries as its last column). Until now each reading sorted the
-- whole conversation to find its newest 200 messages; with this index the
-- newest ones, and any page before or after a message
-- (`GET /api/v1/conversations/{id}/messages`), are read straight off it,
-- in either direction.
CREATE INDEX idx_messages_thread_order
  ON messages(thread_id, julianday(created_at));
