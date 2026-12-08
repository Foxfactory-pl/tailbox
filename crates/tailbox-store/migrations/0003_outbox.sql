-- Messages waiting to be sent, or sent and waiting for the copy to Sent (OutboxStore).
-- `draft` is a serde_json-encoded `Draft`; `sent_copy` is the raw message once delivered.
CREATE TABLE outbox (
    id        INTEGER PRIMARY KEY,
    account   TEXT    NOT NULL,
    draft     TEXT    NOT NULL,
    attempts  INTEGER NOT NULL,
    sent_copy BLOB
);

CREATE INDEX outbox_by_account ON outbox (account, id);
