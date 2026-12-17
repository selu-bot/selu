-- The names of the places a person set up on a phone: names only, never
-- where they are. Kept per device and replaced as a whole whenever the
-- phone sends its list, so a place removed there is gone here.
-- NULL: this phone has never said which places it has.
ALTER TABLE devices ADD COLUMN place_names_json TEXT;  -- ["Home", "Work"]
ALTER TABLE devices ADD COLUMN place_names_at TEXT;
