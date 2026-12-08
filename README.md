<p align="center">
  <img src="docs/readme/icon.png" width="112" alt="Tailbox icon">
</p>

<h1 align="center">Tailbox</h1>

<p align="center">
  <b>A tiny, absurdly fast email client for Ubuntu.</b><br>
  IMAP and SMTP, several accounts, plain text first, and animations that feel good.
</p>

<p align="center">
  <a href="https://github.com/Foxfactory-pl/tailbox/actions/workflows/ci.yml"><img src="https://github.com/Foxfactory-pl/tailbox/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/coverage-98%25-brightgreen" alt="Coverage 98%">
  <img src="https://img.shields.io/badge/Rust-2024-orange?logo=rust" alt="Rust 2024">
  <img src="https://img.shields.io/badge/GTK4-libadwaita-4a86cf?logo=gnome&logoColor=white" alt="GTK4 + libadwaita">
  <img src="https://img.shields.io/badge/Ubuntu-24.04%20%7C%2026.04-E95420?logo=ubuntu&logoColor=white" alt="Ubuntu 24.04 and 26.04">
  <img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="GPL-3.0-or-later">
</p>

<p align="center">
  <img src="docs/readme/hero.png" alt="Tailbox main window, light and dark">
</p>

<table align="center">
  <tr>
    <td align="center"><b>~120 ms</b><br><sub>cold start to a full inbox</sub></td>
    <td align="center"><b>14 ms</b><br><sub>search p95 over 100 000 mails</sub></td>
    <td align="center"><b>945 tests</b><br><sub>in under a second</sub></td>
    <td align="center"><b>98 %</b><br><sub>line coverage</sub></td>
  </tr>
</table>

> Before the AI era, you might have called this over-engineered. But there's no such thing as over-prompted, so let's just say it's *thoroughly optimized*.

> **Status: 0.1.0, feature-complete, not released yet.** Every v1 milestone ([DESIGN.md §7](docs/DESIGN.md#7-milestones-and-implementation-steps)) is built and passes the automated checks. The manual run against real providers ([QA checklist](docs/QA_CHECKLIST.md)) is still to do. Expect rough edges.

## Why Tailbox

- ⚡ **Blazingly fast.** Native Rust and GTK4 with no web runtime. It opens in roughly a tenth of a second and stays out of your way.
- 🔍 **Instant search.** Every message is indexed locally (SQLite FTS5) on first connect. Results appear as you type, and diacritics are ignored, so `zolw` finds `żółw`.
- 📨 **Plain text first.** HTML mail becomes readable text. If you really want it, a sanitized WebKit view is one switch away: no JavaScript, remote content blocked.
- 🔒 **Private by default.** TLS only. Passwords and tokens live in the GNOME Keyring, and there is no telemetry.
- 🧘 **Minimal on purpose.** Priority, stars, single-key shortcuts and friends exist, but stay hidden until you switch them on.
- 🧪 **Tested like it matters.** A pure-reducer core with in-memory fakes and a 90 % coverage gate, plus integration tests against real Dovecot and GreenMail servers in Docker.

## A quick tour

### Undo anything

Delete, archive, spam and read/unread are animated: rows slide, tint and close the gap. Each one comes with a 5-second undo toast, and nothing reaches the server until it's gone.

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/undo-dark.png">
  <img src="docs/readme/undo-light.png" width="760" alt="Undo toast after deleting a message">
</picture>
</p>

### Search as you type

Use `from:`, `to:`, `subject:`, `has:attachment`, `before:`/`after:` and `"exact phrases"` across all accounts. Results update 80 ms after your last key, with matches highlighted. Full syntax: [user guide](docs/USER_GUIDE.md#search).

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/search-dark.png">
  <img src="docs/readme/search-light.png" width="760" alt="Search results with highlighted matches">
</picture>
</p>

### Write, even offline

Compose, reply, reply-all and forward, with attachments, CC/BCC on demand and draft autosave. Offline? Mail is queued and goes out when you're back, even after a restart.

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/compose-dark.png">
  <img src="docs/readme/compose-light.png" width="760" alt="Compose window replying to a message">
</picture>
</p>

### Everything optional stays out of the way

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/prefs-dark.png">
  <img src="docs/readme/prefs-light.png" width="760" alt="Preferences dialog">
</picture>
</p>

| Optional feature (off by default) | State in 0.1 |
|---|---|
| Single-key shortcuts (`j k e # ! u /`), star / flag, message priority | available |
| Rich HTML view (sanitized WebKit), load remote images | off by default |
| Conversation threading, read receipts, HTML compose, signatures | planned |

Desktop notifications and the folder tree are on by default.

### Set up in seconds

Type your address and Tailbox finds the servers: its built-in provider table first, then the domain's autoconfig, then Thunderbird's ISPDB. Sign in with a password or app password, or with OAuth2 for Google and Microsoft.

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/setup-email-dark.png">
  <img src="docs/readme/setup-email-light.png" width="760" alt="Add account dialog">
</picture>
</p>

## Features

- Multiple accounts, a unified inbox and per-account folder trees
- IMAP with CONDSTORE/QRESYNC for fast incremental sync; IDLE pushes new mail within seconds
- Desktop notifications: grouped, quiet while you're looking at that folder, and a click opens the message
- Offline actions and outgoing mail are queued and survive a restart
- Touchpad swipe on a row to delete or archive
- Light and dark, following your system; animations turn off when the system's do

## Install

There's no public release yet. Grab the `tailbox-deb` artifact from a [CI run](https://github.com/Foxfactory-pl/tailbox/actions/workflows/ci.yml), or build the package yourself (below). Then, in a local terminal in the folder with the file:

```bash
sudo apt install ./tailbox_0.1.0-1_amd64.deb
```

Start **Tailbox** from the app grid, or try it with fake accounts first:

```bash
tailbox --demo
```

To update, install the newer file the same way. To reinstall a file with the same version, use `sudo apt reinstall ./tailbox_0.1.0-1_amd64.deb` (plain `apt install` reports it as already installed). To uninstall: `sudo apt remove tailbox`. Your settings and mail cache in `~/.config/tailbox` and `~/.local/share/tailbox` are kept.

The `.deb` is built on Ubuntu 24.04 and install-tested on clean 24.04 and 26.04. A Flatpak manifest for other distributions is in [packaging/flatpak/](packaging/flatpak/), but it hasn't been built yet; see [PACKAGING.md](docs/PACKAGING.md).

<details>
<summary><b>Build from source</b></summary>

On Ubuntu 24.04 or newer, from the repository root in a local terminal:

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler
cargo run -p tailbox                   # real accounts
cargo run -p tailbox -- --demo         # fake accounts, no network
cargo run -p tailbox -- --ephemeral    # real accounts, nothing saved
```

`--ephemeral` keeps config, mail cache and drafts in a private temporary folder that is removed when Tailbox quits, keeps passwords in memory instead of the keyring, and runs beside an already open Tailbox instead of handing over to it. It is meant for trying an account or a build without touching your real setup.

To build the `.deb` on this machine and install it over the installed version (asks for your `sudo` password):

```bash
cargo xtask install
```

The rich HTML view is always built, so also `sudo apt install libwebkitgtk-6.0-dev`.

To build the `.deb` (needs Docker), run this; the result lands in `target/debian-ubuntu24.04/`:

```bash
packaging/docker/build-deb.sh
```

The `tailbox` GTK app crate is **not** a default workspace member. Plain `cargo build`, `cargo test` and `cargo clippy` therefore work without the GTK development packages; add `-p tailbox` to include the app.

</details>

<details>
<summary><b>Development</b></summary>

Run from the repository root in a local terminal:

```bash
cargo xtask ci              # fmt, clippy, typos, dependency rule, tests + 90 % coverage gate, cargo-deny, docs
cargo xtask test            # unit tests via cargo-nextest (under a second)
cargo xtask coverage        # line-coverage gate (90 %)
cargo xtask it              # integration tests against Dovecot and GreenMail (needs Docker)
cargo xtask smoke           # GTK smoke tests (needs a display or xvfb-run)
cargo xtask bench           # search benchmark (100 000 messages)
cargo xtask bench-startup   # startup time and memory
cargo xtask package-check   # validate the desktop file and AppStream metadata
cargo xtask package         # build the .deb with cargo-deb
cargo xtask install         # build the .deb and (re)install it with apt (sudo)
cargo xtask uninstall       # sudo apt remove tailbox
```

Required tools: a stable Rust toolchain (1.85+), `cargo-nextest`, `cargo-llvm-cov`, `cargo-deny` and `typos`. You also need Docker for `it` and the package build, and `cargo-deb`, `appstream` and `desktop-file-utils` for packaging.

To refresh the screenshots, run this for `light` and `dark`, then rebuild the README images. Clearing GTK's portal and settings gives stock Adwaita, whatever your desktop theme:

```bash
GDK_DEBUG=no-portals GSETTINGS_BACKEND=memory XDG_CONFIG_HOME=$(mktemp -d) tailbox --demo --color-scheme light --screenshots docs/screenshots
```

```bash
python3 docs/readme/render.py
```

Performance numbers live in [docs/perf/](docs/perf/). Memory is about 80 MB idle today; trimming it is on the list.

</details>

## Documentation

[Design plan](docs/DESIGN.md) · [ADRs](docs/adr/README.md) · [Architecture](docs/ARCHITECTURE.md) · [Testing](docs/TESTING.md) · [QA checklist](docs/QA_CHECKLIST.md) · [User guide](docs/USER_GUIDE.md) · [Providers](docs/PROVIDERS.md) · [Packaging](docs/PACKAGING.md) · [Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [Security](SECURITY.md)

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
