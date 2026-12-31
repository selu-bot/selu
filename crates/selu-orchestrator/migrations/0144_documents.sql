-- Documents in a conversation: a PDF the person sent or a skill made, as
-- Selu read it. Read once, kept with the file, so a later question (also
-- after a restart) opens nothing again.
--
-- `status`: ready | locked (opens only with a password) | unreadable |
-- too_many_pages. Only a ready one has pages.
CREATE TABLE artifact_documents (
    artifact_id  TEXT PRIMARY KEY,
    user_id      TEXT NOT NULL,
    status       TEXT NOT NULL,
    pages        INTEGER NOT NULL DEFAULT 0,
    -- Pages that carry text (the rest are pictures: a scan, a chart).
    text_pages   INTEGER NOT NULL DEFAULT 0,
    text_chars   INTEGER NOT NULL DEFAULT 0,
    -- The bookmarks: [{"level": 1, "title": "…", "page": 3}, …]
    outline_json TEXT NOT NULL DEFAULT '[]',
    created_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_artifact_documents_user ON artifact_documents(user_id);

-- The text of every page (1 is the first), for reading a range.
CREATE TABLE artifact_document_pages (
    artifact_id TEXT NOT NULL,
    page        INTEGER NOT NULL,
    text        TEXT NOT NULL,
    PRIMARY KEY (artifact_id, page)
);

-- The same text for searching by words (BM25), page by page.
CREATE VIRTUAL TABLE artifact_document_search USING fts5(
    text,
    artifact_id UNINDEXED,
    page UNINDEXED,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Files a person put into a conversation and has not sent yet. A row goes
-- when the file is taken back, and with the hourly look for files that
-- were never sent: after a day such a file is let go of. A file a message
-- carries stays with its conversation.
CREATE TABLE IF NOT EXISTS unsent_files (
    artifact_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- How a PDF reaches the main model:
--   auto   the file itself when the model's service reads PDFs and the file
--          is short; otherwise its text when that is short; otherwise an
--          overview, and the model reads, searches and looks at pages as it
--          needs them (the default)
--   text   never the file itself: the text Selu read, or the overview
--   tools  always the overview and reading as needed
ALTER TABLE default_model_config ADD COLUMN documents TEXT NOT NULL DEFAULT 'auto';
