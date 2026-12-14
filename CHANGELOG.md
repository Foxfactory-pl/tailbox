# Changelog

All notable changes to this project are documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Multi-select in the message list: `Ctrl`+click adds or removes a message, `Shift`+click selects the range from the last clicked one, `Ctrl+A` selects all loaded messages. `Up` / `Down` collapse a multi-selection and the right-click menu acts on the whole selection when the row is part of it.
- `tailbox --ephemeral`: real accounts with nothing kept: data in a temporary folder removed on exit, secrets in memory instead of the keyring, and a separate instance beside a running Tailbox.
- `cargo xtask install` (build the `.deb` and reinstall it with apt) and `cargo xtask uninstall`.
- Final application icon (envelope with a fox tail), shipped as hicolor PNG files from 16 to 512 px and set as the window's default icon; replaces the placeholder SVG.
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
- Live backend (`tailbox::live`): the app runs on `tailbox-sync` and `tailbox-auth` by default (`--demo` / `TAILBOX_DEMO=1` keep the demo backend). Accounts added in the setup dialog are tested against IMAP and SMTP, their secret goes to the keyring, the account to `config.toml`, and syncing starts at once; folder counters come from the local database. Feature flags are loaded from and saved to `config.toml`; new-mail notifications and backend errors reach the UI. Storage: `$XDG_DATA_HOME/tailbox/tailbox.db` (with the persistent outbox) and `$XDG_CACHE_HOME/tailbox/bodies`.
- `config.toml` gains a `[usernames]` table for login names that differ from the address.
- `LettreSmtp::check`: SMTP connection and login test without sending (used by the account setup).
- Message actions (M5): delete, archive, spam, not spam and mark read/unread from a row context menu, the reader header bar and the keyboard (`Delete`, `Ctrl+Z`; `e # ! u j k` with single-key shortcuts on), with "Moved to Trash · Undo" toasts mirrored from the core state, an error toast when the server refuses for good, confirmation before deleting inside Trash, and the next message opened after the open one leaves. Reply/forward buttons and `Ctrl+N/R/Shift+R/L` open the compose dialog.
- Motion (M5): rows slide/fade out with red/green/amber tints and collapse, spring back on undo or revert, new mail expands with a highlight, the unread dot and subject weight ease on mark read, the reader cross-fades, and two-finger touchpad swipes delete (left) or archive (right) past 40 %. Everything is instant when `gtk-enable-animations` is off. Pure models: `vm::list_motion`, `vm::actions`, `vm::toasts`, `vm::shortcuts`.

### Changed

- Faster initial indexing: the text parts of a batch are fetched with one `BODYSTRUCTURE` command plus one fetch per message structure instead of two round trips per message, and batches are 50 messages instead of 200. The sidebar's "Indexing N / M" now moves after every message (and only that label is redrawn); after a restart it can step back by up to 50.
- The sanitized WebKit HTML view is part of every build (the `webkit` cargo feature is gone); it still stays off until **Rich HTML view** is turned on. Building needs `libwebkitgtk-6.0-dev`, and the `.deb` depends on `libwebkitgtk-6.0-4`.

### Fixed

- Holding `Up` / `Down` (or `j` / `k`) in the message list no longer pegs the CPU: the selection moves at once, but a message body is fetched only after the selection has rested for 120 ms, so just the message you stop on is loaded.
- The selected row stays on screen when moving through the list with the keyboard: scrolling now waits until the list has been laid out instead of stopping one row short (also after archiving or deleting a message).
- A stray accent outline around the selected row of the sidebar (same cause as in the message list).
- A stray orange outline around a message row that was not the selected one (GTK's keyboard focus ring staying behind while Tailbox moved the selection) is gone.
- After a restart (or a reinstall), message lists showed only the mail that arrived since the last run, although the sidebar counted everything: lists now load their first page from the local cache when shown and the next pages as you scroll, and a sync can no longer mark a list complete.
- Icons no longer turn into the broken-image placeholder when the desktop icon theme lacks them or is not installed: the welcome page shows the Tailbox logo, and the Adwaita symbolic icons the UI uses (beyond those GTK ships) are bundled in the GResource. The "Account Added" page uses `object-select-symbolic`; `emblem-ok-symbolic` is not part of Adwaita.
- `--demo` runs as a separate instance instead of raising an already running Tailbox.
- Sidebar: the unread counter is a compact rounded label instead of a tall pill stretched to the row height, and the Inbox icon is an outline tray with the same visual weight as the other folder icons.

- The message list no longer duplicates its rows when relative times refresh every minute.
- `cargo xtask it` also runs the app's live-backend integration test (setup, sync, body fetch, send, restart) when GTK is available.
- Toasts no longer queue up: a new action (or error) replaces the toast on screen at once instead of waiting behind it, so quickly removing many messages shows one toast for the latest action. Only the latest action can be undone; a replaced action is sent to the server right away.
- Compose (M5): `AdwDialog` with From picker (several accounts), To/Cc/Bcc chips with inline validation, plain-text body, attachments through the file chooser portal, `Ctrl+Enter` to send, toasts for sending and queued mail, and a retry / save / discard alert when delivery fails. Shortcuts `Ctrl+N`, `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+L`.
- Drafts: a local `.eml` copy is autosaved every 3 s (`drafts` module, XDG data dir, pruned after 30 days) and closing an unsent message appends it to the account's Drafts folder. Additive core and sync changes: `Effect::SaveDraft`, `tailbox_mime::build_draft_message` (a message without recipients) and an `APPEND` with `\Seen \Draft` in the account actor.
- Search (M6): search box in the message list header (`Ctrl+F`, `/`, `Esc`), results as you type with an 80 ms debounce (`vm::search::Debouncer`, injected clock), results across all accounts with highlighted matches, `No Results` and `Search Failed` pages, `SearchSummaries` action carrying the display data of the hits, demo-mode search. Syntax: words, `"phrases"`, `from:`, `to:`, `subject:`, `has:attachment`, `before:`, `after:`.
- Notifications (M6): `Effect::NewMail` replaces the reducer's text notification; `vm::notify::plan` decides what to show (grouping, no notification while the focused window shows that Inbox, click opens the message through `app.open-message`). Integration test: a message delivered to Dovecot reaches the app as a new-mail event within 5 s via IDLE. Performance: `docs/perf/m6.md`.

[Unreleased]: https://github.com/foxfactory/tailbox/commits/main

## M7 — Settings and packaging

### Added

- Preferences dialog (`AdwPreferencesDialog`, `Ctrl+,`) with Accounts, Appearance, Reading and Advanced pages; every optional feature is a switch that applies live and is saved to `config.toml`; color scheme, animations and message cache size are stored in `[ui]` and `[cache]`. Pure view-model in `vm::prefs`, storage behind `PrefsStore`.
- Optional sanitized HTML view behind the `webkit` cargo feature and the `webkit_view` setting: lazy (created only while an HTML message is open), `ammonia`-cleaned, JavaScript off, ephemeral session, remote images blocked unless `remote_images` is on, links open in the default browser.
- Reader shows "High priority" / "Low priority" when the priority feature is on.
- `tailbox --version` and `--help`.
- Snapshot test of `FeatureFlags::default()` (every optional feature off, only notifications and the folder tree on).
- Packaging: `.deb` through cargo-deb (`cargo xtask package`), AppStream metainfo with screenshots, application icon, Flatpak manifest (offline crate sources generated by `packaging/flatpak/generate-sources.sh`), Docker scripts to build the `.deb` on Ubuntu 24.04 and install-test it on 24.04 and 26.04, `cargo xtask package-check` (appstreamcli and desktop-file-validate). See `docs/PACKAGING.md`.
