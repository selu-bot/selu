-- A tool that says whom it reaches asks for each recipient until the
-- person said "just do it" for that one — whatever was set for the tool
-- as a whole. A question remembers that its tool is of that kind, also
-- when the call did not say whom it reaches; and whether the skill itself
-- confirmed the recipient's name once the call ran.
ALTER TABLE approvals ADD COLUMN per_recipient INTEGER NOT NULL DEFAULT 0;
UPDATE approvals SET per_recipient = 1 WHERE recipient_key IS NOT NULL;
ALTER TABLE approvals ADD COLUMN recipient_confirmed INTEGER NOT NULL DEFAULT 0;
-- recipient_trust.answer may now also be 'never': the skill said after a
-- call that "just do it" can never be given for this recipient.
