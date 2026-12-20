-- A message that is about a card: an answer the person typed to it, or the
-- words of a button the Selu carries out.
--
-- This is not `card_id`. `card_id` marks the card's own place in the chat —
-- clients draw the card there, and the row goes when the card does. A
-- message about a card is the person's, and stays.
--
-- `about_card_id` is kept as it was stored, also after the card is gone
-- (no foreign key on purpose). `about_card_title` is the card's title at
-- the moment the message was stored, so the message still says what it
-- was about then.
ALTER TABLE messages ADD COLUMN about_card_id TEXT;
ALTER TABLE messages ADD COLUMN about_card_title TEXT;
