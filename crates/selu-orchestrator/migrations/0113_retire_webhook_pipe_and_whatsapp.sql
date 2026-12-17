-- M6-S5: the generic webhook pipe and the WhatsApp bridge are gone. Things
-- outside Selu come in through the inbound door (POST
-- /api/v1/signals/inbound/{source_id}); Telegram and iMessage stay.

-- Telegram and iMessage connections were stored as 'webhook' pipes. They get
-- their own transport, which is what "reach me on" and the notification
-- outbox look for.
UPDATE pipes SET transport = 'telegram'
 WHERE transport = 'webhook'
   AND id IN (SELECT pipe_id FROM telegram_configs);
UPDATE pipes SET transport = 'imessage'
 WHERE transport = 'webhook'
   AND id IN (SELECT pipe_id FROM bluebubbles_configs);

-- What is left under 'webhook' is a generic webhook pipe or a WhatsApp one.
-- The row stays for the conversations that point at it; it is switched off and
-- its secrets and allowed senders are removed.
DELETE FROM user_sender_refs
 WHERE pipe_id IN (SELECT id FROM pipes WHERE transport = 'webhook');
UPDATE pipes
   SET active = 0,
       inbound_token = '',
       inbound_token_encrypted = NULL,
       outbound_url = '',
       outbound_auth = NULL,
       outbound_auth_encrypted = NULL
 WHERE transport = 'webhook';

UPDATE selu_persona SET reach_pipe_id = NULL
 WHERE reach_pipe_id IN (SELECT id FROM pipes WHERE transport = 'webhook');

DELETE FROM managed_docker_system_refs WHERE owner = 'whatsapp';

DROP TABLE whatsapp_configs;
