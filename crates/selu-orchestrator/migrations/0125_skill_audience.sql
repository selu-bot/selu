-- Who has which skill.
--
-- An installed skill is either for everyone on this Selu or only for the
-- people chosen for it. Every skill that is installed when this runs stays
-- for everyone, so nothing changes for anyone until an administrator
-- restricts something.
--
-- `skill_people` only matters while a skill's audience is `chosen`. The
-- rows of a skill that is for everyone again are removed, so that turning
-- it back to `chosen` starts from the people named then.
--
-- The Selu's own abilities (the bundled `default` row) are not a skill and
-- cannot be restricted; the code refuses it, and nothing here names it.
ALTER TABLE skills ADD COLUMN audience TEXT NOT NULL DEFAULT 'everyone'
    CHECK (audience IN ('everyone', 'chosen'));

CREATE TABLE skill_people (
    skill_id   TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (skill_id, user_id)
);
CREATE INDEX idx_skill_people_user ON skill_people(user_id);
