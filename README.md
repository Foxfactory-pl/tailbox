# Tailbox

A small, fast IMAP/SMTP email client for Ubuntu that looks good. Built with Rust, GTK4 and libadwaita.

Tailbox supports multiple accounts and ships with a deliberately minimal feature set. Optional features exist, but stay hidden until you switch them on in Settings.

> **Status: pre-alpha, UI shell (M4).** The three-pane window and account setup run on the real sync and auth engine (`cargo run -p tailbox`); an in-memory demo backend is available with `cargo run -p tailbox -- --demo`. See the milestone table in [docs/DESIGN.md](docs/DESIGN.md#7-milestones-and-implementation-steps).

## Why

- **Light.** Target: cold start to a populated list in 300 ms or less, 50 MB idle RSS in text mode, 15 MB stripped binary.
- **Plain text by default.** HTML mail is converted to text. Sanitized WebKitGTK rendering is an opt-in setting.
- **Private.** TLS only, secrets in the GNOME Keyring, remote content blocked by default, no JavaScript ever.
- **Searchable.** Full-text search over all your mail, built by a resumable first-connect index.
- **Testable.** Pure-reducer core, ports and fakes, 90 % line coverage gate, unit suite under 5 s.

## Features (v1 scope)

Always on:

- Multiple accounts, a unified inbox, and per-account folder trees
- Reader pane; compose, reply, reply-all, forward (plain text, attachments)
- Delete, archive, mark as spam, mark read/unread: animated and undoable through a toast
- Search over from, to, subject, body, attachment names and date ranges
- Offline actions queued and replayed on reconnect
- Account autodiscovery: built-in provider table, then Thunderbird autoconfig, then manual entry
- Password / app-password and OAuth2 (Google, Microsoft) sign-in
- Desktop notifications through IMAP IDLE

Optional, off by default: conversation threading, single-key shortcuts, star/flag, priority, read receipts, HTML compose, remote images, WebKit HTML view, signatures, per-account notification overrides.

## Screenshots

Taken from the demo backend (`tailbox --demo`), which shows three fake accounts.

| Light | Dark |
|---|---|
| ![Main window, light](docs/screenshots/main-light.png) | ![Main window, dark](docs/screenshots/main-dark.png) |
| ![Add account, light](docs/screenshots/setup-email-light.png) | ![Add account, dark](docs/screenshots/setup-email-dark.png) |
| ![Server settings, light](docs/screenshots/setup-servers-light.png) | ![Server settings, dark](docs/screenshots/setup-servers-dark.png) |

Regenerate them with `tailbox --demo --color-scheme light --screenshots docs/screenshots` (and `dark`) in a local terminal.

## Install

Not released yet. Planned for M7:

- `.deb` for Ubuntu 24.04 LTS and newer
- Flatpak (optional) for other distributions

## Build from source

On Ubuntu 24.04 or newer, in a local terminal:

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler   # system dependencies
cargo build -p tailbox                                              # from the repository root
cargo run -p tailbox
```

The `tailbox` GTK app crate is **not** a default workspace member. Plain `cargo build`, `cargo test` and `cargo clippy` therefore work on machines without the GTK4 / libadwaita development packages; add `-p tailbox` to include the app.

## Development

Run from the repository root in a local terminal:

```sh
cargo xtask ci         # fmt, clippy, tests, coverage gate, cargo-deny, docs
cargo xtask test       # fast unit tests via cargo-nextest
cargo xtask coverage   # line-coverage gate (90 %)
```

Required tools: a stable Rust toolchain (1.85+), `cargo-nextest`, `cargo-llvm-cov`, `cargo-deny`, `typos`.

## Documentation

- [Design plan](docs/DESIGN.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Testing](docs/TESTING.md)
- [User guide](docs/USER_GUIDE.md) and [provider notes](docs/PROVIDERS.md)
- [Architecture decision records](docs/adr/README.md)
- [Contributing](CONTRIBUTING.md), [Changelog](CHANGELOG.md), [Security policy](SECURITY.md)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
