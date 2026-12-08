-- Index of the body cache directory: which file holds which message, its size and
-- when it was last used (a logical clock, not wall time).
CREATE TABLE entries (
    account     TEXT    NOT NULL,
    mailbox     TEXT    NOT NULL,
    uidvalidity INTEGER NOT NULL,
    uid         INTEGER NOT NULL,
    file        TEXT    NOT NULL UNIQUE,
    size        INTEGER NOT NULL,
    last_use    INTEGER NOT NULL,
    PRIMARY KEY (account, mailbox, uidvalidity, uid)
) WITHOUT ROWID;

CREATE INDEX entries_by_last_use ON entries (last_use);

CREATE TABLE counters (
    name  TEXT    PRIMARY KEY,
    value INTEGER NOT NULL
) WITHOUT ROWID;

INSERT INTO counters (name, value) VALUES ('use_clock', 0);
