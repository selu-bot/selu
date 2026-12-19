-- A person's private store for one capability of a skill: a Docker volume
-- only their container of that capability mounts. The row is what core
-- knows of it. `salt` goes into the key the container is handed, so a
-- store that was wiped and is made again never has the key of the old one.
-- `wiping`: it is to be removed; nothing may use it until it is gone.
-- No foreign key on purpose: the row outlives the person until the volume
-- has been removed.
CREATE TABLE skill_stores (
  user_id       TEXT NOT NULL,
  capability_id TEXT NOT NULL,
  salt          TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'wiping')),
  created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  PRIMARY KEY (user_id, capability_id)
);
