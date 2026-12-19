-- Whether a person has connected a capability that drives its own connect
-- step (`connect.tool` in its manifest), and — when the other side ended
-- it — why. A capability without a connect step never has a row here.
CREATE TABLE skill_connections (
    user_id       TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    -- 'connected', or 'needs_connecting' once the skill said the link is gone.
    state         TEXT NOT NULL DEFAULT 'connected'
                  CHECK (state IN ('connected', 'needs_connecting')),
    -- What the skill calls the account that is connected ("+49 170 …").
    account       TEXT,
    -- logged_out | removed | banned | temporarily_banned | expired | other
    reason        TEXT,
    -- The skill's own sentence about it, in the person's language.
    reason_text   TEXT,
    -- Set when it comes back by itself: nothing is tried before this moment
    -- and everything goes on after it.
    until         TEXT,
    connected_at  TEXT NOT NULL DEFAULT (datetime('now')),
    changed_at    TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (user_id, capability_id)
);
