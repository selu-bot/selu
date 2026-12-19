-- What a card, an entry of "What I did", a question or a look was made
-- from: the providers whose content it rests on. Written when the row is,
-- because the items themselves are gone after a while and nothing else
-- leads back to where a text came from.
--
-- It answers two questions: "does this quote something from outside?"
-- (any row here) — then its text is kept only as long as items are; and
-- "is this from that skill?" — then it goes when the person disconnects
-- the skill, loses it, or it is uninstalled.
CREATE TABLE content_origins (
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  what        TEXT NOT NULL,          -- card | activity | approval | run
  row_id      TEXT NOT NULL,
  provider_id TEXT NOT NULL,          -- as on signals; 'unknown' for rows older than this table
  PRIMARY KEY (what, row_id, provider_id)
);
CREATE INDEX idx_content_origins_provider ON content_origins(user_id, provider_id, what);

-- What is left of an entry once its text is gone: what was done, in the
-- words of the tool itself ("Send a message"), never what was said.
ALTER TABLE activity_log ADD COLUMN plain TEXT;
ALTER TABLE activity_log ADD COLUMN text_removed_at TEXT;
ALTER TABLE approvals ADD COLUMN text_removed_at TEXT;

-- ── What is there already ────────────────────────────────────────────────────
-- Cards: from the items they were made from, where those still exist.
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT c.user_id, 'card', c.id, g.provider_id
FROM cards c, json_each(c.signal_ids) used
JOIN signals g ON g.id = used.value;
-- A card made from items that are gone already quoted something; what, is
-- no longer known.
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT c.user_id, 'card', c.id, 'unknown'
FROM cards c
WHERE c.signal_ids NOT IN ('', '[]')
  AND NOT EXISTS (SELECT 1 FROM content_origins o WHERE o.what = 'card' AND o.row_id = c.id);

-- Questions: the tool's own skill or device, and what the card they wait
-- on was made from.
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT a.user_id, 'approval', a.id,
       CASE WHEN instr(a.capability_id, ':') > 0 THEN a.capability_id
            ELSE 'skill:' || a.capability_id END
FROM approvals a;
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT a.user_id, 'approval', a.id, o.provider_id
FROM approvals a
JOIN content_origins o ON o.what = 'card' AND o.row_id = a.card_id;

-- Entries: from their card, their question, or the cards of the same look.
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT e.user_id, 'activity', e.id, o.provider_id
FROM activity_log e
JOIN content_origins o ON o.what = 'card' AND o.row_id = e.card_id;
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT e.user_id, 'activity', e.id, o.provider_id
FROM activity_log e
JOIN content_origins o ON o.what = 'approval' AND o.row_id = e.approval_id;
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT e.user_id, 'activity', e.id, o.provider_id
FROM activity_log e
JOIN cards c ON c.run_id = e.run_id AND c.user_id = e.user_id
JOIN content_origins o ON o.what = 'card' AND o.row_id = c.id
WHERE e.run_id IS NOT NULL;
-- Every other entry that says what was told, looked at or done.
INSERT OR IGNORE INTO content_origins (user_id, what, row_id, provider_id)
SELECT e.user_id, 'activity', e.id, 'unknown'
FROM activity_log e
WHERE e.kind IN ('told', 'held', 'stayed_quiet', 'asked', 'did', 'failed', 'undone')
  AND NOT EXISTS (SELECT 1 FROM content_origins o WHERE o.what = 'activity' AND o.row_id = e.id);
