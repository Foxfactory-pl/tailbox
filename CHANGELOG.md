# Changelog

All notable changes to this project are documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Cargo workspace scaffold: `tailbox-core`, `tailbox-mime`, `tailbox-store`, `tailbox-auth`, `tailbox-sync`, the GTK4/libadwaita `tailbox` app crate (not a default member) and `xtask`.
- `cargo xtask` tasks: `ci`, `fmt`, `lint`, `test`, `coverage`, `deps`, `deny`, `doc`.
- Quality gates: clippy `-D warnings`, rustfmt, `cargo-deny`, `typos`, nextest slow-test timeout (50 ms), 90 % line-coverage gate.
- Documentation: design plan, architecture, testing guide, user guide and provider skeletons, contributing guide, security policy.
- Architecture decision records 0001 to 0014 (MADR format).
- GPL-3.0-or-later license.
- Sync engine (`tailbox-sync`, M2): `SyncRuntime`/`SyncHandle` for the app's effect runner, one `AccountActor` per account with reconnect backoff and IDLE, folder/header/flag sync with CONDSTORE and QRESYNC, resumable initial full-text index (text parts only, Gmail All Mail with `X-GM-MSGID` dedupe), op queue with the 5 s undo window, outbox with `APPEND` to Sent, IMAP adapter (`async-imap`, rustls, STARTTLS, XOAUTH2) and SMTP adapter (`lettre`).
- `cargo xtask it`: integration tests against Dovecot and GreenMail in Docker.

[Unreleased]: https://github.com/foxfactory/tailbox/commits/main
