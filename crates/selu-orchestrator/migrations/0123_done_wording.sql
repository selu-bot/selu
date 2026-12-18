-- What a device command reads as once it is done ("Switched on the hall
-- light"), beside what it reads as while it is asked for (`summary`). The two
-- are different sentences; the record of what was done is written from this.
-- NULL: a command queued before the two were told apart, or one that takes
-- something back (the record then says what was taken back).
ALTER TABLE device_commands ADD COLUMN done_summary TEXT;
