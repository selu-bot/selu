-- What is pending between a person and their Selu is put before a look the
-- Selu takes by itself (a look around, a briefing) once. That look decides
-- whether it is worth a reminder; afterwards the point comes up only when
-- the person returns to it, asks what is open, something new arrives about
-- it or it falls due. NULL: no such look has been shown it yet.
ALTER TABLE open_loops ADD COLUMN considered_at TEXT;
