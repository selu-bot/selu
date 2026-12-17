-- The push token of one running Live Activity on one device. The phone
-- uploads it when the activity starts (`PATCH /api/v1/devices/{id}`); the
-- server uses it to end the activity and forgets it then.
CREATE TABLE live_activities (
  device_id  TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
  run_id     TEXT NOT NULL,
  push_token TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  PRIMARY KEY (device_id, run_id)
);
