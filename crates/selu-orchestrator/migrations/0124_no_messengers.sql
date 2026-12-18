-- The messenger channels (iMessage, Telegram, and what was left of WhatsApp)
-- are gone. People talk to their Selu in the web and in the app.
--
-- What goes: how the messengers were connected, their secrets, who was
-- allowed to write from them, and the references to messages on their side.
-- What stays: every conversation and every message. A conversation that was
-- held in a messenger keeps its pipe row, switched off, and reads as closed.

-- How each messenger was connected, with its bot token or server password.
-- (`whatsapp_configs` was already dropped by 0113 where that ran.)
DROP TABLE IF EXISTS telegram_configs;
DROP TABLE IF EXISTS bluebubbles_configs;
DROP TABLE IF EXISTS whatsapp_configs;

-- Who was allowed to write from a messenger.
DROP TABLE IF EXISTS user_sender_refs;

-- Everything that is not the web chat was a messenger (or an older kind of
-- connection). The row stays for the conversations that point at it; it is
-- switched off and its secrets are removed.
UPDATE pipes
   SET active = 0,
       inbound_token = '',
       inbound_token_encrypted = NULL,
       outbound_url = '',
       outbound_auth = NULL,
       outbound_auth_encrypted = NULL
 WHERE transport <> 'web';

-- "Also reach me on …" chose a messenger. Cards are in the web and the app,
-- and on a paired phone as a notification.
ALTER TABLE selu_persona DROP COLUMN reach_pipe_id;

-- Notifications that went, or were still to go, to a messenger.
DELETE FROM notification_outbox WHERE channel = 'messaging';

-- The messengers' own ids for messages, kept to match a reply to its
-- conversation.
DROP TABLE IF EXISTS thread_reply_guids;
DROP INDEX IF EXISTS idx_threads_reply_guid;
DROP INDEX IF EXISTS idx_threads_origin_ref;
ALTER TABLE threads DROP COLUMN origin_message_ref;
ALTER TABLE threads DROP COLUMN last_reply_guid;
