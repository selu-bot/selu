-- The Selu chat stays a conversation: what the Selu brings up by itself
-- does not bury what was said, and a turn's steps do not fill the screen.
--
-- Every card is also a message in the person's Selu chat. How those show
-- there is theirs to say, under Your Selu: `full` (each card whole, where it
-- arrived), `line` (cards that arrived by themselves fold into one small
-- line at their place) or `today` (they are only on Today). A card that
-- belongs to the conversation — it asks something, or something was said
-- about it — shows in every choice; the apps decide that from what they
-- hold, the server only keeps the choice so the web and the phone agree.
ALTER TABLE selu_persona ADD COLUMN chat_cards TEXT NOT NULL DEFAULT 'line';

-- A step that did not work: the result of a tool call that failed. The apps
-- fold a finished turn's steps into one line and keep such a step outside
-- of it. Never set for a call the person said no to, nor for a call the
-- model worded wrongly and made again.
ALTER TABLE messages ADD COLUMN failed INTEGER NOT NULL DEFAULT 0;
