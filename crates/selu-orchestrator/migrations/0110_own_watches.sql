-- Proactive Selu, milestone M6: the Selu's own watches.
--
-- Core has two watches of its own — a feed and a page — and a user or their
-- Selu can add as many of each as they like. What tells them apart is what
-- they look at: `target` holds that address. For everything a provider
-- declared once per user it stays empty, so the old rule (one source per
-- declared entry and user) still holds.

ALTER TABLE sources ADD COLUMN target TEXT NOT NULL DEFAULT '';

DROP INDEX idx_sources_declared;
CREATE UNIQUE INDEX idx_sources_declared
  ON sources(user_id, provider_id, decl_id, target)
  WHERE mode <> 'inbound';
