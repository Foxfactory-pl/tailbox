# Tailbox

A small, fast IMAP/SMTP email client for Ubuntu that looks good. Built with Rust, GTK4 and libadwaita.

Tailbox supports multiple accounts and ships with a deliberately minimal feature set. Optional features exist, but stay hidden until you switch them on in Preferences.

> **Status: 0.1.0, feature-complete, not yet released.** All v1 milestones (M0–M7 in [docs/DESIGN.md](docs/DESIGN.md#7-milestones-and-implementation-steps)) are implemented and pass the automated checks. The manual acceptance run against real providers ([docs/QA_CHECKLIST.md](docs/QA_CHECKLIST.md)) is still to do, and the Flatpak has not been built yet. Expect rough edges.

## Why

- **Light.** Cold start to a populated list in about 120–160 ms (budget 300 ms). Idle memory is about 80 MB in text mode; trimming it towards the original 50 MB target is planned. Numbers: [docs/perf/](docs/perf/).
- **Fast search.** Full-text search over all your mail, built by a resumable first-connect index: p95 of 14 ms on 100 000 messages.
- **Plain text by default.** HTML mail is converted to text. A sanitized WebKitGTK view is an opt-in build feature and setting.
- **Private.** TLS only, secrets in the GNOME Keyring (Secret Service), remote content blocked by default, no JavaScript.
- **Tested.** Pure-reducer core, ports and in-memory fakes: about 950 unit tests run in under a second with ~98 % line coverage (gate: 90 %), plus integration tests against Dovecot and GreenMail in Docker.

## Features

Always on:

- Multiple accounts, a unified inbox, per-account folder trees
- Reader pane; compose, reply, reply-all, forward (plain text, attachments, CC/BCC on demand, draft autosave)
- Delete, archive, mark as spam, mark read/unread: animated, with a 5-second undo toast
- Search as you type, with `from:`, `to:`, `subject:`, `has:attachment`, `before:`/`after:` and `"exact phrases"` ([syntax](docs/USER_GUIDE.md#search))
- Offline: actions and outgoing mail are queued and sent on reconnect, and survive a restart
- Account autodiscovery: built-in provider table, then Thunderbird autoconfig, then manual entry
- Password / app-password and OAuth2 (Google, Microsoft) sign-in
- New-mail desktop notifications through IMAP IDLE (grouped; click to open)

Optional, off by default (Preferences, `Ctrl+,`):

| Feature | State |
|---|---|
| Single-key shortcuts (`j k e # ! u /`) | available |
| Star / flag | available |
| Message priority | available |
| Rich HTML view (sanitized WebKit) | available in builds with the `webkit` feature |
| Load remote images | available with the rich HTML view |
| Conversation threading, read receipts, HTML compose, signatures | planned (shown as *Not available yet*) |

Desktop notifications and the folder tree are on by default and can be switched off.

## Screenshots

Taken from the demo backend (`tailbox --demo`), which shows three fake accounts.

| Light | Dark |
|---|---|
| ![Main window, light](docs/screenshots/main-light.png) | ![Main window, dark](docs/screenshots/main-dark.png) |
| ![Search, light](docs/screenshots/search-light.png) | ![Search, dark](docs/screenshots/search-dark.png) |
| ![Compose, light](docs/screenshots/compose-light.png) | ![Compose, dark](docs/screenshots/compose-dark.png) |
| ![Undo toast, light](docs/screenshots/undo-light.png) | ![Undo toast, dark](docs/screenshots/undo-dark.png) |
| ![Preferences, light](docs/screenshots/prefs-light.png) | ![Preferences, dark](docs/screenshots/prefs-dark.png) |
| ![Add account, light](docs/screenshots/setup-email-light.png) | ![Add account, dark](docs/screenshots/setup-email-dark.png) |

Regenerate them with `tailbox --demo --color-scheme light --screenshots docs/screenshots` (and `dark`) in a local terminal.

## Install

No public release yet. Until then, build the package yourself (see [docs/PACKAGING.md](docs/PACKAGING.md)) or grab the `tailbox-deb` artifact from a CI run on GitHub Actions.

**Ubuntu 24.04 LTS and newer (.deb).** In a local terminal, in the folder with the file:

```bash
sudo apt install ./tailbox_0.1.0-1_amd64.deb
```

Start **Tailbox** from the application menu or run `tailbox`. Try it without an account with `tailbox --demo`. Remove it with `sudo apt remove tailbox`; settings in `~/.config/tailbox` and mail data in `~/.local/share/tailbox` stay.

The package is built on Ubuntu 24.04 so the same file installs on 24.04 and 26.04 (both install-tested in clean containers). To build it, from the repository root in a local terminal (needs Docker):

```bash
packaging/docker/build-deb.sh
```

The result is `target/debian-ubuntu24.04/tailbox_0.1.0-1_amd64.deb`.

**Flatpak (other distributions).** A manifest is in [packaging/flatpak/](packaging/flatpak/); it has not been built or submitted to Flathub yet. Steps and open items: [docs/PACKAGING.md](docs/PACKAGING.md#flatpak).

## Build from source

On Ubuntu 24.04 or newer, from the repository root in a local terminal:

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler
cargo run -p tailbox              # real accounts
cargo run -p tailbox -- --demo    # fake accounts, no network
```

For the optional rich HTML view, also `sudo apt install libwebkitgtk-6.0-dev` and add `--features webkit`.

The `tailbox` GTK app crate is **not** a default workspace member. Plain `cargo build`, `cargo test` and `cargo clippy` therefore work on machines without the GTK4 / libadwaita development packages; add `-p tailbox` to include the app.

## Development

Run from the repository root in a local terminal:

```bash
cargo xtask ci              # fmt, clippy, typos, dependency rule, tests + 90 % coverage gate, cargo-deny, docs
cargo xtask test            # fast unit tests via cargo-nextest
cargo xtask coverage        # line-coverage gate (90 %)
cargo xtask it              # integration tests against Dovecot and GreenMail (needs Docker)
cargo xtask smoke           # GTK smoke tests (needs a display or xvfb-run)
cargo xtask bench           # search benchmark (100 000 messages)
cargo xtask bench-startup   # startup time and memory
cargo xtask package-check   # validate desktop file and AppStream metadata
cargo xtask package         # build the .deb with cargo-deb
```

Required tools: a stable Rust toolchain (1.85+), `cargo-nextest`, `cargo-llvm-cov`, `cargo-deny`, `typos`; Docker for `it` and the package build; `cargo-deb`, `appstream` and `desktop-file-utils` for packaging.

## Documentation

- [Design plan](docs/DESIGN.md) and [architecture decision records](docs/adr/README.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Testing](docs/TESTING.md) and [manual QA checklist](docs/QA_CHECKLIST.md)
- [User guide](docs/USER_GUIDE.md) and [provider notes](docs/PROVIDERS.md)
- [Packaging](docs/PACKAGING.md)
- [Performance measurements](docs/perf/)
- [Contributing](CONTRIBUTING.md), [Changelog](CHANGELOG.md), [Security policy](SECURITY.md)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
