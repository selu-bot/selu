-- Voice conversations held through the Selu server.

-- A message that was spoken: recognised from the person's voice, or said
-- aloud by the Selu. What is learned from it is treated with more care,
-- because recognition can get names and numbers wrong.
ALTER TABLE messages ADD COLUMN spoken INTEGER NOT NULL DEFAULT 0;

-- Which voice service this Selu uses, if any. One row.
CREATE TABLE voice_settings (
    id                   TEXT PRIMARY KEY DEFAULT 'global',
    -- off | speech_to_speech | voice_front
    kind                 TEXT NOT NULL DEFAULT 'off',
    -- openai | bedrock (an entry of llm_providers, whose key is reused)
    provider_id          TEXT NOT NULL DEFAULT '',
    model_id             TEXT NOT NULL DEFAULT '',
    -- The voice everybody's Selu speaks with unless theirs chose another.
    voice                TEXT NOT NULL DEFAULT '',
    -- The model that thinks in a voice-front conversation; empty = main model.
    thinking_provider_id TEXT NOT NULL DEFAULT '',
    thinking_model_id    TEXT NOT NULL DEFAULT '',
    -- A conversation ends after this many seconds in which nobody spoke.
    silence_seconds      INTEGER NOT NULL DEFAULT 60,
    updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
);
INSERT INTO voice_settings (id) VALUES ('global');

-- One row per voice conversation: whose it was, how long it lasted and what
-- it used. This is what "voice minutes" under usage adds up.
CREATE TABLE voice_sessions (
    id            TEXT PRIMARY KEY,
    user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    thread_id     TEXT REFERENCES threads(id) ON DELETE SET NULL,
    kind          TEXT NOT NULL,
    provider_id   TEXT NOT NULL,
    model_id      TEXT NOT NULL,
    started_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    ended_at      TEXT,
    end_reason    TEXT,
    -- Seconds the connection to the voice service was open.
    seconds       INTEGER NOT NULL DEFAULT 0,
    -- How often the connection was replaced during the conversation.
    renewals      INTEGER NOT NULL DEFAULT 0,
    input_audio_tokens  INTEGER NOT NULL DEFAULT 0,
    output_audio_tokens INTEGER NOT NULL DEFAULT 0,
    input_text_tokens   INTEGER NOT NULL DEFAULT 0,
    output_text_tokens  INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_voice_sessions_started ON voice_sessions(started_at);
CREATE INDEX idx_voice_sessions_user ON voice_sessions(user_id, started_at);
