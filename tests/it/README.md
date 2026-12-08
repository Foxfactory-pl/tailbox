# Integration tests

Real servers in Docker, outside the fast unit suite (DESIGN.md §4):

- **Dovecot 2.3** (IMAP: implicit TLS on `127.0.0.1:19993`, STARTTLS on `127.0.0.1:19143`):
  any user name, password `itpass`. CONDSTORE, QRESYNC, MOVE, UIDPLUS, SPECIAL-USE and IDLE.
- **GreenMail** (SMTPS on `127.0.0.1:13465`, IMAPS on `127.0.0.1:13993`): user
  `it@example.com`, password `itpass`. Used for sending.

Run from the repository root in a local terminal (Docker and `openssl` required):

```sh
cargo xtask it
```

The task generates a throw-away CA and server certificate in `target/it/certs`, starts the
containers with `docker compose -f tests/it/docker-compose.yml up -d --wait`, runs the
`#[ignore]`d tests in `crates/tailbox-sync/tests/it.rs` and, when the GTK development packages
are installed, `crates/tailbox/tests/it.rs` (the app's live backend: account setup, sync, body
fetch, send and restart) with `cargo nextest run --run-ignored only`,
and always stops the containers again. The tests read `TAILBOX_IT_CA` (path of the CA
certificate) and skip themselves when it is not set.
