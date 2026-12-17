-- Proactive Selu, decision of 17 Dec 2026: "No thanks" to a watch the Selu
-- suggested does not delete it. It is kept as declined, so the Selu never
-- suggests that address again by itself. A declined watch is not shown under
-- "What I watch" and nothing is looked at; when the user asks for the address
-- themselves it becomes an ordinary watch.

ALTER TABLE sources ADD COLUMN declined_at TEXT;
