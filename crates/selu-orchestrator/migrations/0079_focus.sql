-- Whether a device says its user does not want to be disturbed right now.
-- Reported in the plain `focus` block of a sync; read by the delivery policy.
-- A device that never reports it changes nothing: the server decides alone.
ALTER TABLE devices ADD COLUMN focus_json TEXT;
ALTER TABLE devices ADD COLUMN focus_at TEXT;
