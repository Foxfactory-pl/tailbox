-- Header cache, folder sync state, index checkpoints and the operation queue.

CREATE TABLE mailboxes (
    account       TEXT    NOT NULL,
    path          TEXT    NOT NULL,
    role          TEXT    NOT NULL,
    uidvalidity   INTEGER NOT NULL,
    uidnext       INTEGER NOT NULL,
    highestmodseq INTEGER,
    PRIMARY KEY (account, path)
) WITHOUT ROWID;

CREATE INDEX mailboxes_by_role ON mailboxes (role);

CREATE TABLE messages (
    account         TEXT    NOT NULL,
    mailbox         TEXT    NOT NULL,
    uidvalidity     INTEGER NOT NULL,
    uid             INTEGER NOT NULL,
    from_name       TEXT,
    from_email      TEXT,
    to_json         TEXT    NOT NULL,
    subject         TEXT    NOT NULL,
    date_ms         INTEGER NOT NULL,
    flags           INTEGER NOT NULL,
    preview         TEXT    NOT NULL,
    has_attachments INTEGER NOT NULL,
    size            INTEGER NOT NULL,
    thread_key      TEXT    NOT NULL,
    PRIMARY KEY (account, mailbox, uidvalidity, uid)
);

-- Folder list paging: newest first.
CREATE INDEX messages_by_folder_date ON messages (account, mailbox, date_ms DESC, uid DESC);
-- Unified inbox paging across folders: newest first.
CREATE INDEX messages_by_date ON messages (date_ms DESC, uid DESC);

CREATE TABLE index_checkpoints (
    account            TEXT    NOT NULL,
    mailbox            TEXT    NOT NULL,
    lowest_indexed_uid INTEGER NOT NULL,
    uidvalidity        INTEGER NOT NULL,
    PRIMARY KEY (account, mailbox)
) WITHOUT ROWID;

-- Payload is a serde_json-encoded `PendingOp`.
CREATE TABLE pending_ops (
    id      INTEGER PRIMARY KEY,
    payload TEXT    NOT NULL
);

-- Monotonic counters that must survive row deletion and reopening.
CREATE TABLE counters (
    name  TEXT    PRIMARY KEY,
    value INTEGER NOT NULL
) WITHOUT ROWID;

INSERT INTO counters (name, value) VALUES ('last_op_id', 0);
