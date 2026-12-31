-- The key each capability of each installed skill is stored under.
--
-- A skill package names its capabilities itself (`id` in manifest.yaml),
-- and two packages can pick the same name: the iCloud skill and the Mail &
-- Calendar skill both call theirs `pim`. Everything core keeps for a
-- capability — which tools may run, what people entered for it, its
-- private store, what it watches, its containers — is kept under one
-- string, so two skills with the same name read and wrote each other's.
--
-- From here on that string is the `key` in this table and no two skills
-- have the same one. The skill that had a name first keeps it as its key,
-- so nothing that is stored changes for it; a skill that comes later with
-- a name that is taken gets one of its own (`pim-2`).
--
-- The rows are written by core when it starts (for the skills that are
-- installed when this runs, in the order they were installed) and with
-- every install and update. No foreign key on purpose: a package is given
-- its keys while it is still being checked, before its `skills` row exists.
CREATE TABLE skill_capabilities (
    skill_id    TEXT NOT NULL,
    -- The capability's `id` as the package's manifest says it.
    declared_id TEXT NOT NULL,
    -- What everything of this capability is stored under.
    key         TEXT NOT NULL UNIQUE,
    created_at  TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (skill_id, declared_id)
);
