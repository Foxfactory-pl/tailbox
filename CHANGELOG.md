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
- `tailbox-auth`: `KeyringSecretStore` (GNOME Keyring or the Flatpak secret portal via `oo7`), `PasswordAuth` for password and app-password accounts, and `OAuth2Auth` for Gmail and Microsoft 365 (PKCE with a one-shot loopback redirect on 127.0.0.1, token refresh 60 s before expiry, rotated refresh tokens stored, XOAUTH2).
- Server autodiscovery in `tailbox-auth`: built-in provider table (Gmail, Outlook, Fastmail, iCloud, Yahoo, Onet, WP, Interia, o2, cyberFolks helper), domain autoconfig, Thunderbird ISPDB and hostname guesses.
- `AccountSetup`: discover, verify a password or sign in with OAuth, test IMAP and SMTP, and store the secret only after the test succeeds; `forget` removes an account's secrets.
- `[oauth] google_client_secret` config override and build-time `TAILBOX_GOOGLE_CLIENT_ID`, `TAILBOX_GOOGLE_CLIENT_SECRET`, `TAILBOX_MICROSOFT_CLIENT_ID`.
- Documentation: OAuth client registration, built-in provider table, account setup and troubleshooting, and the manual QA checklist (`docs/QA_CHECKLIST.md`).
- UI shell (M4): three-pane `AdwNavigationSplitView` window (sidebar, virtualized message list, reader) that collapses to one pane below 720 px, Blueprint templates, light/dark theming with the system accent color, empty states, undo toasts, `F5` / `Ctrl+Z` / arrow-key navigation.
- Account setup dialog: e-mail, detected server settings (editable), password or "Sign in with Google/Microsoft", connection test.
- `Backend` and `AccountSetupService` traits (the seam to the sync and auth crates) and an in-memory demo backend (`tailbox --demo`, `TAILBOX_DEMO=1`).
- `tailbox --bench-startup`, `cargo xtask bench-startup` and `cargo xtask smoke`; results in `docs/perf/m4.md`.
- Sync engine (`tailbox-sync`, M2): `SyncRuntime`/`SyncHandle` for the app's effect runner, one `AccountActor` per account with reconnect backoff and IDLE, folder/header/flag sync with CONDSTORE and QRESYNC, resumable initial full-text index (text parts only, Gmail All Mail with `X-GM-MSGID` dedupe), op queue with the 5 s undo window, outbox with `APPEND` to Sent, IMAP adapter (`async-imap`, rustls, STARTTLS, XOAUTH2) and SMTP adapter (`lettre`).
- Persistent outbox: `Store` implements `OutboxStore` (new `outbox` table, migration 0003; the port moved to `tailbox-core`), so unsent mail survives a restart. A failed `APPEND` to Sent after a successful send is retried with backoff without sending the mail again.
- `cargo xtask it`: integration tests against Dovecot and GreenMail in Docker.

[Unreleased]: https://github.com/foxfactory/tailbox/commits/main
