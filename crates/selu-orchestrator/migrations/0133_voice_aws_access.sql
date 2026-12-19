-- Amazon's voice (Nova Sonic) cannot be reached with the Bedrock key the
-- written Bedrock calls use: AWS does not accept that kind of key on the
-- two-way stream it speaks through. It takes an AWS access key, with every
-- piece of the stream signed. That key is kept here, the secret encrypted
-- like every other stored secret, and is used for nothing but voice.
ALTER TABLE voice_settings ADD COLUMN aws_access_key_id TEXT NOT NULL DEFAULT '';
ALTER TABLE voice_settings ADD COLUMN aws_secret_encrypted TEXT NOT NULL DEFAULT '';
-- Nova Sonic exists in few regions, which need not be the one the written
-- Bedrock calls go to.
ALTER TABLE voice_settings ADD COLUMN aws_region TEXT NOT NULL DEFAULT '';
