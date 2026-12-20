-- A phone is asked to take a card's notification down once the card stops
-- waiting (`notifications/withdraw.rs`). `taken_down_at` is when that was
-- asked for one notification, so a phone is asked once per card and a
-- server that was started again knows what it already asked.
ALTER TABLE notification_outbox ADD COLUMN taken_down_at TEXT;

-- What stopped waiting before this existed is not asked about now: the app
-- tidies those itself the next time it runs.
UPDATE notification_outbox
SET taken_down_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
WHERE card_id IS NOT NULL
  AND NOT EXISTS (
    SELECT 1 FROM cards c
    WHERE c.id = notification_outbox.card_id
      AND c.status IN ('pending', 'delivered', 'seen', 'opened'));

CREATE INDEX idx_outbox_to_take_down
  ON notification_outbox(device_id, card_id)
  WHERE card_id IS NOT NULL AND taken_down_at IS NULL;
