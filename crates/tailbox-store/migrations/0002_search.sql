-- Full-text index (ADR 0008): contentless-delete FTS5, bodies are indexed but never stored.
-- prefix = '3' makes 3-character prefix queries (search as you type) a single lookup.
CREATE VIRTUAL TABLE fts USING fts5(
    from_, to_, subject, body, attachment_names,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '3'
);

-- Maps FTS rowids to message ids and carries the attachment filter, because a
-- contentless table cannot return column values. The rowid is a date key,
-- `date_seconds * 256 + slot`, so rowid order is date order (see src/search.rs).
CREATE TABLE fts_docs (
    id              INTEGER PRIMARY KEY,
    account         TEXT    NOT NULL,
    mailbox         TEXT    NOT NULL,
    uidvalidity     INTEGER NOT NULL,
    uid             INTEGER NOT NULL,
    has_attachments INTEGER NOT NULL,
    UNIQUE (account, mailbox, uidvalidity, uid)
);
