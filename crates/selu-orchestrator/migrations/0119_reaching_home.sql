-- What a phone found when it tried the addresses it knows for this Selu:
-- `[{ "address": "...", "ok": true, "ms": 40 }]`, and when it tried.
ALTER TABLE devices ADD COLUMN reach_json TEXT;
ALTER TABLE devices ADD COLUMN reach_at TEXT;
