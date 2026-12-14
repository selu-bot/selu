-- A rule that came from "Less like this" / "More like this" on a card
-- remembers the card, so changing one's mind replaces the rule.
ALTER TABLE attention_rules ADD COLUMN card_id TEXT;
