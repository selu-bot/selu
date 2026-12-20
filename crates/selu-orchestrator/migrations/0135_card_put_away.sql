-- A card the Selu put away by itself, because what it needed from the
-- person has been dealt with.
--
-- The state is the one a person's "done" uses (`dismissed`), so every list,
-- the chat and the number on the app's icon follow as they always did.
-- These columns only say who did it and why, and keep the re-check going.
--
-- `put_away_by`: `selu` when the Selu put the card away; NULL when the
-- person did, and again once they brought it back.
-- `put_away_because`: `carried_out` (what the card asked for was done in a
-- reply to it), `not_needed` (the person said it needs nothing) or
-- `dealt_with_elsewhere` (where it came from says the person has dealt
-- with it themselves).
-- `put_away_from`: the state the card was in before, which Undo restores.
-- `put_away_kept`: the reasons the person took back with Undo, as a JSON
-- list. The Selu does not put the card away for one of those again.
ALTER TABLE cards ADD COLUMN put_away_by TEXT;
ALTER TABLE cards ADD COLUMN put_away_because TEXT;
ALTER TABLE cards ADD COLUMN put_away_from TEXT;
ALTER TABLE cards ADD COLUMN put_away_kept TEXT NOT NULL DEFAULT '[]';

-- When core next asks where the card came from whether the matter is dealt
-- with. NULL: never — nothing it came from can say, or it has been asked
-- for the last time. `dealt_checks` counts the asks, so they thin out.
ALTER TABLE cards ADD COLUMN dealt_check_at TEXT;
ALTER TABLE cards ADD COLUMN dealt_checks INTEGER NOT NULL DEFAULT 0;
CREATE INDEX cards_dealt_check ON cards (dealt_check_at) WHERE dealt_check_at IS NOT NULL;
