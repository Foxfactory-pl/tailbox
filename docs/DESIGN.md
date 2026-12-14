# Tailbox — Design Plan

> Status: **Draft for review**, written 2026-12-07. Nothing gets implemented until this document is approved.
> Once it's approved, each decision in §3 becomes a separate ADR in `docs/adr/`.

Tailbox is a small, fast IMAP/SMTP email client for Ubuntu that looks good. It supports multiple accounts and has a minimal feature set by default. Optional features exist but stay hidden until enabled.

---

## 1. Requirements summary

### 1.1 Decisions taken with the owner

| Topic | Decision |
|---|---|
| Stack | **Rust + GTK4 + libadwaita** |
| Auth | **Password/app-password and OAuth2 (Google, Microsoft) in v1** |
| Storage | **Header and flag cache, bodies fetched on demand (LRU cache), full-text index over *all* mail**, built by a full download the first time an account connects |
| HTML mail | **Plain text by default** (HTML converted to text). A setting enables **sanitized, lazy-loaded WebKitGTK** rendering |
| On by default | Desktop notifications (IMAP IDLE), full folder tree |
| Off by default (hidden) | Threading, single-key shortcuts, priority, star/flag, read receipts, HTML compose, remote images, CC/BCC fields (revealed per message) |
| Platform | Ubuntu 24.04 LTS and newer (`.deb`). Other distros through Flatpak (optional) |

### 1.2 Functional scope (v1)

Always on:
- Multiple accounts and a **unified inbox**. Each account also has its own folders.
- Message list with read/unread state, and a reader pane.
- Compose, reply, reply-all, forward. Plain text, attachments in and out.
- **Delete, archive, mark as spam, mark read/unread**, all animated and all undoable through a toast.
- Search over all indexed mail: from, to, subject, body, attachment filenames, date ranges.
- Offline actions: queued and replayed when the connection returns.
- Account setup with autodiscovery: built-in provider table, then Thunderbird autoconfig (ISPDB), then manual entry.

Optional (each one is a toggle in Settings, off unless stated): conversation threading, single-key shortcuts (`j/k e # !`), star/flag, priority header, read-receipt requests, HTML compose, auto-load remote images, WebKit HTML view, signatures, per-account notification overrides.

### 1.3 Non-goals (v1)
Calendar and contacts, POP3, JMAP, PGP/S/MIME (planned for v2 through a trait slot), filters and rules, multiple windows, Windows or macOS.

### 1.4 Quality budgets (measured, enforced in CI where possible)

| Metric | Budget | How it's measured |
|---|---|---|
| Cold start to a populated list (cache warm) | ≤ 300 ms | `tailbox --bench-startup` timestamp log |
| Idle RSS, text mode, 3 accounts | ≤ 50 MB | `/proc/self/status` in a bench script |
| Additional RSS when the WebKit view is first opened | ≤ 100 MB (documented, not gated) | same |
| Search latency, 100k messages, p95 | ≤ 20 ms | `criterion` bench in `tailbox-store` |
| List scrolling | 60 fps, virtualized (`GtkListView`) | manual and GTK inspector |
| Stripped release binary | ≤ 15 MB | CI size check |
| Unit test suite wall time (after compile) | ≤ 5 s, every test ≤ 50 ms | `cargo nextest` with slow-test timeout |
| Line coverage of library crates | ≥ 90 % (gate), target 95 % | `cargo llvm-cov` |

---

## 2. Architecture

### 2.1 Style: hexagonal core with unidirectional data flow

```
 ┌────────────────────────── tailbox (GTK binary) ──────────────────────────┐
 │  Widgets (Blueprint .blp)  ←── ViewModels ←── Store<AppState> snapshot   │
 │        │ user intent                                   ▲                 │
 │        └────────────► Action ──► reduce() (pure) ──────┘                 │
 │                                     │ Effects                            │
 └─────────────────────────────────────┼────────────────────────────────────┘
                                       ▼  async-channel
 ┌──────────────── runtime thread (tokio) ──────────────────────────────────┐
 │  EffectRunner ─► AccountActor (one per account) ─► SyncEngine            │
 │                       │            │                  │                  │
 │               ImapPort│    SmtpPort│        MailRepository / SearchIndex │
 │                       ▼            ▼                  ▼                  │
 │              async-imap+rustls   lettre          rusqlite + FTS5         │
 │               AuthProvider (password | OAuth2) ─ SecretStore (oo7)       │
 └──────────────────────────────────────────────────────────────────────────┘
```

- **Pure core.** All domain logic and application state transitions live in GUI-free, IO-free code. `reduce(state, action) -> (state, Vec<Effect>)` is a pure function. That's why tests can be extremely fast and coverage can be high.
- **Ports and adapters.** IMAP, SMTP, storage, secrets, clock and browser launch are traits (ports) defined in `tailbox-core`. Real adapters live in the outer crates. Tests use in-memory fakes.
- **Threading.** GTK owns the main thread. A single tokio multi-thread runtime runs on a background thread. They talk only through `async-channel` messages (`Effect` goes down, `Event` comes back up and becomes an `Action`). No `Rc`/GTK objects cross threads.
- **Thin UI.** Widgets bind to view-model properties (`glib::Properties`) and forward intents. They contain no business logic. View-models map `AppState` to display data and are unit-tested without a display.

### 2.2 Cargo workspace layout

```
tailbox/
├── Cargo.toml                  # workspace, shared lints, profiles
├── crates/
│   ├── tailbox-core/           # domain types, AppState, Action, reduce(), ports (traits), feature flags, config model
│   ├── tailbox-mime/           # parse (mail-parser), html→text, sanitize (ammonia), compose/build (mail-builder)
│   ├── tailbox-store/          # SQLite schema + migrations, MailRepository, SearchIndex (FTS5), body LRU cache
│   ├── tailbox-auth/           # PasswordAuth, OAuth2 (PKCE + loopback), token refresh, SecretStore impls, autodiscovery
│   ├── tailbox-sync/           # AccountActor, SyncEngine, op queue, IMAP/SMTP adapters
│   └── tailbox/                # GTK4/libadwaita app: widgets, view-models, motion, effect runner
├── data/                       # .desktop, AppStream metainfo, icons, GResource, CSS
├── docs/                       # this file, ARCHITECTURE.md, TESTING.md, USER_GUIDE.md, adr/
├── packaging/                  # cargo-deb config, flatpak manifest
└── xtask/                      # cargo xtask: coverage, bench, package, lint-all
```

**Dependency rule (checked in CI with `cargo-deny` bans and a small xtask check):**
`core` depends on no other internal crate. `mime`, `store`, `auth` depend only on `core`. `sync` depends on `core` and `mime`, and uses storage only through core traits. `tailbox` (the app) wires everything together.

### 2.3 Domain model (tailbox-core)

- `AccountId`, `Account { id, display_name, email, imap: ServerCfg, smtp: ServerCfg, auth: AuthKind, special_folders }`
- `Mailbox { account, path, role: Inbox|Sent|Drafts|Archive|Junk|Trash|Other, uidvalidity, uidnext, highestmodseq }`
- `MessageId { account, mailbox, uidvalidity, uid }`. This is the stable key, and a UIDVALIDITY change invalidates it.
- `MessageSummary { id, from, to, subject, date, flags, preview (≤140 chars), has_attachments, size, thread_key }`
- `Flags` bitset (`Seen, Answered, Flagged, Deleted, Draft, Junk`)
- `FeatureFlags { threading, single_key_shortcuts, star, priority, read_receipts, html_compose, remote_images, webkit_view, signatures, notifications, notification_content, folder_tree }` with `Default` = the table in §1.1.
- `AppState { accounts, selection, lists, reader, search, toasts, pending_ops, connectivity, settings }`
- `Action`: user intents (`Delete(ids)`, `Undo(op_id)`, `Search(q)` …) and runtime events (`HeadersSynced`, `OpFailed` …)
- `Effect`: `Sync(account)`, `FetchBody(id)`, `EnqueueOp(op)`, `CancelOp(id)`, `Send(draft)`, `Notify(..)`, `PersistSettings`

### 2.4 Storage (tailbox-store)

Locations follow XDG:

| Path | Contents |
|---|---|
| `$XDG_CONFIG_HOME/tailbox/config.toml` | accounts (no secrets), feature flags, UI prefs |
| `$XDG_DATA_HOME/tailbox/tailbox.db` | SQLite, WAL mode: accounts, mailboxes, messages (headers+flags), pending_ops, sync checkpoints, FTS index |
| `$XDG_CACHE_HOME/tailbox/bodies/` | raw RFC 5322 bodies, content-addressed, LRU-capped (default 500 MB, configurable) |
| GNOME Keyring (Secret Service) | passwords and OAuth refresh tokens |

**Search index:** SQLite **FTS5 contentless-delete** table (`content=''`, `contentless_delete=1`, needs SQLite ≥ 3.43, so we use `rusqlite` with the `bundled` feature). Bodies are indexed but **not stored twice**: the index stays compact, and we fetch the body from the cache or IMAP when a message is opened. Columns: `from, to, subject, body, attachment_names`, using the `unicode61 remove_diacritics 2` tokenizer so that Polish and other diacritic-heavy text matches with or without accents. Query syntax: plain words, `from:`, `to:`, `subject:`, `has:attachment`, `before:/after:`. The query parser lives in `tailbox-core` and is pure. `SearchIndex` is a trait, so we can switch to `tantivy` later if ranking or speed falls short.

Migrations are embedded SQL files run at startup (`rusqlite_migration`). Each migration has a test that applies it to an empty in-memory database.

### 2.5 Sync engine (tailbox-sync)

**One `AccountActor` per account**, each with two IMAP connections: a *command* connection, and an *IDLE* connection on INBOX (the IDLE one exists only when notifications are on).

1. **Connect:** TLS through rustls (implicit TLS on 993/465, or STARTTLS when configured; plaintext is refused). Authenticate with `AuthProvider` (LOGIN/PLAIN, or XOAUTH2 with automatic token refresh). Detect capabilities: `CONDSTORE`, `QRESYNC`, `MOVE`, `UIDPLUS`, `SPECIAL-USE`, `IDLE`, `X-GM-EXT-1`.
2. **Folder sync:** `LIST "" "*" RETURN (SPECIAL-USE)` assigns roles. For providers without SPECIAL-USE, roles come from a name heuristic table (`Sent`, `Wysłane`, `Spam`, `Junk`, `Kosz` …).
3. **Header sync:** new UIDs come from `UID FETCH uidnext:* (FLAGS ENVELOPE BODYSTRUCTURE RFC822.SIZE)`. Flag changes come from `CHANGEDSINCE modseq` (CONDSTORE/QRESYNC), or a chunked `UID FETCH 1:* FLAGS` fallback. Expunges come from QRESYNC `VANISHED`, or a UID-set diff.
4. **Initial full index (first connect, resumable):** works newest to oldest in batches of 50 UIDs. It uses BODYSTRUCTURE (one command per batch) to fetch **only text parts** (`BODY.PEEK[n]`), never attachment bytes, which cuts bandwidth by about 10× on typical mailboxes. It then extracts text (html→text for HTML-only parts), writes the FTS rows, and throws the body away. The checkpoint `(mailbox, lowest_indexed_uid)` is saved after each batch, so a restart continues where it left off. The UI shows a progress bar like "Indexing 12 400 / 48 000", and the app stays fully usable meanwhile. Bandwidth is throttled and the index pauses on metered connections (GIO `NetworkMonitor`).
   - **Gmail:** only `[Gmail]/All Mail` is indexed, deduplicated by `X-GM-MSGID`, so messages that carry several labels aren't indexed several times.
   - Trash and Spam are indexed only if their toggle is on (off by default).
5. **Operations (optimistic, undoable):** a user action immediately updates `AppState` (the row animates out) and adds a `PendingOp { id, kind, targets, not_before: now+5s }` to the persisted queue. **Undo** within 5 s cancels the op locally, so nothing ever reaches the server. After that, the actor executes it:
   - delete → `UID MOVE` to Trash (fallback: `COPY` + `STORE +FLAGS \Deleted` + `UID EXPUNGE`). Deleting in Trash marks the message for expunge after a confirmation dialog.
   - spam → `UID MOVE` to Junk and set the `$Junk` keyword. Not spam → move to INBOX and set `$NotJunk`.
   - archive → `UID MOVE` to Archive. On Gmail, remove the `\Inbox` label instead.
   - Failures are retried with exponential backoff while offline. A permanent failure reverts the local state and shows an error toast.
6. **Sending:** the draft goes through `mail-builder` and is sent with `lettre` (SMTP, rustls). It is then `APPEND`ed to Sent, except on Gmail and Outlook, which save sent mail themselves. Messages written offline wait in an Outbox (pending_ops). Drafts autosave locally every 3 s and are `APPEND`ed to Drafts on close.
7. **Push:** IDLE is re-issued every 25 min (RFC 2177 says the server may drop it after 29). New mail triggers a header sync and a desktop notification through `gio::Notification`. A reconnect state machine with jittered backoff runs per actor.

### 2.6 Authentication (tailbox-auth)

- `trait AuthProvider { async fn credentials(&self) -> Result<Credentials>; async fn invalidate(&self); }`
- **Password:** read from the Secret Service through **`oo7`** (pure Rust, and it also talks to the Flatpak secret portal).
- **OAuth2:** uses the `oauth2` crate with Authorization Code + **PKCE**, a **loopback redirect** on `127.0.0.1:<random port>` (RFC 8252), and the system browser opened through the core `BrowserLauncher` port (implemented with `gtk::UriLauncher` in the app). Refresh tokens go in the keyring, and access tokens are refreshed 60 s before they expire.
  - Google: scope `https://mail.google.com/`. Microsoft: `IMAP.AccessAsUser.All SMTP.Send offline_access`.
  - The client IDs are compiled in and **can be overridden in config** (see risk R1).
- `trait SecretStore` has an `oo7` implementation and an in-memory fake for tests.
- Change in M3: server autodiscovery lives in `tailbox-auth` (module `discovery`) rather than `tailbox-sync`, so the two crates could be built in parallel; it needs only HTTP and core types.

### 2.7 MIME and rendering (tailbox-mime)

- Parsing: **`mail-parser`** (no dependencies, fast, handles broken real-world mail and charsets).
- Text view (default): prefer `text/plain`. Otherwise **`html2text`**, which keeps links as footnotes and turns tables into simple aligned text. Quoted replies (`>`) are collapsed behind a "Show quoted text" toggle, and signature blocks are dimmed.
- Optional WebKit view (`webkit6` crate, behind the Cargo feature `webkit` and the setting `webkit_view`): HTML is first cleaned by **`ammonia`**. WebKit settings: JavaScript off, plugins off, no remote loads unless the user allows them, and links open in the external browser. The WebKit widget is created on first use and dropped after 60 s with no HTML message shown, to give the memory back.
- Remote images are blocked by default, with a "Load images" banner and a per-sender allow-list.
- Compose: plain text with `format=flowed`. HTML compose is optional and hidden.

### 2.8 UI and motion design (tailbox)

**Layout:** `AdwApplicationWindow` → `AdwNavigationSplitView` (sidebar | content), where content is another split view (message list | reader). `AdwBreakpoint`s collapse the layout to a single pane below 720 px, so it also fits narrow tiling layouts.

- **Sidebar:** Unified Inbox at the top, then one section per account (avatar color, name, unread badge). The folder tree is collapsible (on by default). An indexing progress line appears at the bottom.
- **List:** `GtkListView` + `gio::ListStore`, fully virtualized. Each row shows sender, subject, 1-line preview, relative time, unread dot, attachment icon, and an account color stripe in the unified view.
- **Reader:** `AdwClamp`-ed text with a header block (from, to, date, account) and attachments as chips.
- **Compose:** an `AdwDialog` (floating, or full-pane on narrow layouts).
- **Settings:** `AdwPreferencesDialog`, with pages Accounts, Appearance, Reading, Advanced. Every hidden feature is an `AdwSwitchRow` with a one-line explanation.
- **Theming:** follows the system light/dark mode and accent color (libadwaita 1.6+ accent API, with a fallback on 1.5).

**Motion spec.** All animations live in `tailbox::motion`. They use `AdwTimedAnimation` / `AdwSpringAnimation` and become instant automatically when `gtk-enable-animations` is false.

| Interaction | Animation | Duration / curve |
|---|---|---|
| Delete | row slides left with a red tint, then its height collapses to 0, neighbors move up | 180 ms slide (ease-out-cubic) + 160 ms collapse |
| Archive | row slides right with a green tint, then collapses | same |
| Mark spam | row fades to an amber tint, shrinks to 96 %, then collapses | 200 ms + 160 ms |
| Undo toast | `AdwToast` "Moved to Trash · Undo", 5 s | libadwaita default |
| Undo | row re-expands and slides back in | spring (damping 0.85) |
| Mark read | unread dot fades and scales out; bold subject eases to regular weight | 150 ms |
| New mail arrives | row expands from 0 height at the top with a brief accent highlight | 220 ms + 600 ms highlight fade |
| Open message | reader cross-fades (`GtkStack` crossfade) | 150 ms |
| Touchpad swipe on a row | two-finger horizontal swipe reveals action color/icon. Past 40 % width it commits (left = delete, right = archive) | follows the finger, spring on release |

Animation state machines (`Idle → Leaving → Collapsing → Removed`, plus `Undoing`) are **pure Rust in `tailbox::motion::model`** and tested with a fake clock. Only the last step that touches widget properties is untested GTK glue.

**Keyboard (always on):** `Ctrl+N` compose, `Ctrl+R` reply, `Ctrl+Shift+R` reply-all, `Ctrl+L` forward, `Delete`, `Ctrl+F` search, `Ctrl+Z` undo, `Ctrl+A` select all loaded rows (`Ctrl`/`Shift`+click add or extend the selection), `F5` sync. **Single-key shortcuts (off by default):** `j/k`, `e` archive, `#` delete, `!` spam, `/` search, `u` mark unread.

---

## 3. Technology decisions (future ADRs)

| # | Decision | Chosen | Main alternatives rejected and why |
|---|---|---|---|
| 001 | Language and toolkit | Rust, GTK4 ≥ 4.14, libadwaita ≥ 1.5 (Ubuntu 24.04 baseline) | Python+GTK (RAM, packaging), Tauri (WebKit always resident), TUI (no real transitions) |
| 002 | UI pattern | Hand-rolled pure reducer + view-models, Blueprint templates | Relm4: nice, but it couples state to its component model; a plain reducer is simpler to test and has no framework lock-in |
| 003 | Async | tokio on a background thread, `async-channel` to the GLib main loop | glib executor only: async-imap and lettre expect tokio |
| 004 | IMAP | `async-imap` (maintained by chatmail/Delta Chat), with our own CONDSTORE/QRESYNC extensions where missing | `imap` (sync, blocks threads), writing our own (too large a scope) |
| 005 | SMTP | `lettre` (tokio1 + rustls) | — |
| 006 | TLS | `rustls` + `rustls-platform-verifier` (system CA store) | OpenSSL (extra system dependency, CVE surface) |
| 007 | MIME | `mail-parser` + `mail-builder` (Stalwart) | `mailparse` (slower, less tolerant of broken mail) |
| 008 | Storage and search | `rusqlite` (bundled) + FTS5 contentless | `tantivy` (better ranking, but a second storage engine, bigger binary, no transactions with the header cache); kept as a swap-in behind `SearchIndex` |
| 009 | Secrets | `oo7` | `secret-service` crate (no portal support), `keyring` crate (lowest common denominator) |
| 010 | OAuth | `oauth2` crate, PKCE + loopback | device-code flow (worse UX) |
| 011 | HTML | `html2text` default; `ammonia` + `webkit6` optional (Cargo feature + runtime toggle) | always WebKit (RAM) |
| 012 | Config | TOML through `serde`, XDG through the `directories` crate | GSettings (needs a compiled schema; harder to test and back up) |
| 013 | Errors and logging | `thiserror` in libraries, `anyhow` only in the binary; `tracing` with secret-redacting fields | — |
| 014 | Packaging | `cargo-deb` (primary, Ubuntu); Flatpak manifest (optional, for other distros) | Snap (confinement makes the Secret Service / browser launch awkward) |

All dependencies are audited with `cargo-deny` (licenses, advisories, duplicate versions) in CI.

---

## 4. Testing strategy

**Goal:** the unit test suite finishes in **≤ 5 s** after compilation, has **no network, no real sleeps, no filesystem** outside temp dirs, and gives **≥ 90 % line coverage** (gated) across library crates.

| Layer | Technique | Speed tricks |
|---|---|---|
| `core` reducer, query parser, feature flags | table-driven unit tests; `proptest` for the query parser and UID-set compaction | pure functions, microseconds per test |
| `mime` | golden corpus (`tests/corpus/*.eml`: broken charsets, nested multipart, HTML-only, Polish text) + `insta` snapshots for html→text; `proptest` build→parse round trip | no IO beyond `include_bytes!` |
| `store` | `rusqlite` **in-memory** DB per test; migration tests; FTS ranking and diacritics tests | a fresh in-memory DB takes about 1 ms |
| `sync` | **`FakeImap` / `FakeSmtp`** implementing the ports (in-memory mailboxes, UIDVALIDITY changes, injected failures); protocol adapter tests against **scripted byte transcripts** over `tokio::io::duplex` | `#[tokio::test(start_paused = true)]`, so backoffs, IDLE timeouts and the 5 s undo window run in virtual time |
| `auth` | fake token endpoint (in-process `hyper` on an ephemeral port in a few tests only), fake `SecretStore`, fake clock for expiry | — |
| `tailbox` app | view-model and motion-model unit tests (no display); a small GTK smoke-test job under `xvfb-run` / headless GDK, **outside** the fast suite and the coverage gate | — |
| Integration (separate, `cargo xtask it`) | real Dovecot + Postfix (GreenMail) in Docker: full sync, index, move, send | runs in CI on PRs, not in `cargo test` |
| Performance | `criterion` benches: FTS search on a synthetic 100k-message DB, html→text, header parse | CI tracks regressions |

Tooling: `cargo nextest` (parallel, slow-test timeout 50 ms warn / 500 ms fail), `cargo llvm-cov nextest --fail-under-lines 90` (the GTK glue module is excluded explicitly and listed in `TESTING.md`), `clippy -D warnings` (pedantic subset), `rustfmt`, `cargo-deny`, `typos`. Dev workflow: `bacon` / `cargo watch` re-run tests on every save.

**Testability rules** (written into `CONTRIBUTING.md`): no `SystemTime::now()` outside the `Clock` port, no `tokio::time::sleep` outside `core::time`, no direct `std::fs` in logic, and every port has a fake in `tailbox-core::testing` (behind the feature `test-fakes`).

---

## 5. Documentation plan

| Artifact | Contents |
|---|---|
| `README.md` | what and why, screenshots, install (.deb / Flatpak), build from source in 3 commands |
| `docs/ARCHITECTURE.md` | §2 of this document, kept up to date; crate map; data-flow diagrams |
| `docs/adr/NNNN-*.md` | one file per decision in §3 (MADR template) |
| `docs/TESTING.md` | how to run, the speed and coverage rules, how to write fakes, the excluded-from-coverage list |
| `docs/USER_GUIDE.md` | account setup (incl. Gmail/Outlook OAuth and app passwords), search syntax, optional features |
| `docs/PROVIDERS.md` | provider quirks (Gmail labels, Outlook, iCloud, cyberFolks) |
| `CONTRIBUTING.md`, `CHANGELOG.md` (Keep a Changelog), `SECURITY.md` | |
| rustdoc | `#![deny(missing_docs)]` on all library crates; doc-tests for public APIs; `cargo doc` built in CI |

---

## 6. Security and privacy

- TLS only, with certificates validated against the system store. Plaintext IMAP/SMTP is not offered.
- Secrets live only in the keyring and are never written to config, logs or crash output (`tracing` fields use a `Redacted<T>` wrapper).
- HTML: JavaScript is never enabled. Remote content is blocked by default, which also blocks tracking pixels. `ammonia` sanitizes even before WebKit sees the HTML.
- Attachments are saved and opened through `gtk::FileLauncher` / portals. Nothing is auto-executed.
- The SQLite DB and the body cache are created with `0600` permissions. Disk encryption is left to the OS (documented).
- The OAuth loopback listener binds only to 127.0.0.1, takes one request, checks `state`, and has a 5-minute timeout.

---

## 7. Milestones and implementation steps

Each milestone ends with green CI (fmt, clippy, tests ≤ 5 s, coverage ≥ 90 %, deny) and updated docs.

| M | Deliverable | Key files | Acceptance criteria (testable) |
|---|---|---|---|
| **M0** Scaffold | workspace, CI (GitHub Actions), lint/coverage gates, docs skeleton, ADR 001–014 | `Cargo.toml`, `.github/workflows/ci.yml`, `xtask/`, `docs/adr/*` | `cargo xtask ci` passes locally and in CI; the empty app opens an `AdwApplicationWindow` |
| **M1** Core + MIME + Store | domain types, reducer, query parser, MIME parse/convert, SQLite schema, FTS search | `crates/tailbox-{core,mime,store}` | ≥ 95 % coverage on those crates; search bench p95 ≤ 20 ms at 100k rows; corpus of ≥ 30 real-world `.eml` files parses without panics |
| **M2** Sync engine | AccountActor, header sync, CONDSTORE/QRESYNC, op queue with undo window, initial resumable index | `crates/tailbox-sync` | FakeImap tests cover: first sync, incremental sync, UIDVALIDITY reset, VANISHED, interrupted index resumes from checkpoint, undo within 5 s sends zero commands; integration test against Dovecot passes |
| **M3** Auth | password + keyring, OAuth2 Google/Microsoft, autodiscovery | `crates/tailbox-auth`, `auth/src/discovery/` | token refresh and expiry tested with a fake clock; manual sign-in verified with a Gmail and an Outlook test account; cyberFolks account works with a password |
| **M4** UI shell | sidebar, virtualized list, text reader, account setup flow | `crates/tailbox/src/ui/*`, `data/ui/*.blp` | start ≤ 300 ms with a warm cache; idle RSS ≤ 50 MB with 3 accounts |
| **M5** Actions + motion + compose | delete/archive/spam/read with the animations in §2.8, undo toasts, compose/reply/forward/send, outbox | `ui/motion/*`, `ui/compose/*` | motion-model tests for every transition; reduced-motion makes them instant; sending works offline-then-online |
| **M6** Search + notifications | search UI and syntax, indexing progress, IDLE + notifications | `ui/search/*`, `sync/src/idle.rs` | new mail notification appears within 5 s on Dovecot; search returns results as you type (debounced 80 ms) |
| **M7** Settings + packaging | preferences dialog with all hidden features, optional WebKit view, `.deb`, Flatpak, AppStream | `ui/prefs/*`, `packaging/*` | `.deb` installs and runs on a clean Ubuntu 24.04 and 26.04 VM; Flatpak builds; every optional feature is off by default (snapshot test of `FeatureFlags::default()`) |

---

## 8. Risks and mitigations

| # | Risk | Impact | Mitigation |
|---|---|---|---|
| R1 | **Google limits unverified OAuth apps that request `https://mail.google.com/`** (restricted scope): 100-user cap and an "unverified app" warning; public release needs Google verification and a security assessment | Gmail OAuth unusable for wide distribution | v1 ships with a "testing mode" client ID, allows a **user-supplied client ID** in config, and keeps the **app-password** path documented. Verification is a separate pre-release task |
| R2 | Microsoft app registration and tenant restrictions (some work tenants block third-party IMAP) | Some Outlook/M365 accounts fail | multi-tenant registration; clear error message linking to `PROVIDERS.md` |
| R3 | First-time full index of very large mailboxes (100k+ messages, GBs) | slow onboarding, bandwidth | text-parts-only fetch, newest first, resumable checkpoints, throttling, metered-network pause; the app is usable during indexing |
| R4 | `async-imap` lacks some extensions (QRESYNC `VANISHED` parsing) | slower flag sync | implement through raw command + parser extension in our adapter; fall back to a UID diff |
| R5 | GTK code is hard to unit-test, so coverage could drop | coverage gate fails, or logic leaks into widgets | thin-UI rule, view-models and motion models in pure Rust, GTK glue explicitly excluded and kept small (reviewed) |
| R6 | libadwaita API differences between 1.5 (Ubuntu 24.04) and newer | build or runtime breakage | compile against the `v1_5` feature; newer APIs behind runtime version checks; CI matrix on 24.04 and 26.04 containers |
| R7 | FTS5 contentless-delete needs SQLite ≥ 3.43 | older system SQLite lacks it | `rusqlite` `bundled` feature (static SQLite) |
| R8 | Provider quirks (Gmail labels-as-folders, iCloud, non-English folder names) | wrong folder roles, duplicates | SPECIAL-USE first, a localized name table, Gmail-specific path using X-GM-MSGID; the quirks are documented |
| R9 | Optimistic UI diverges from the server after failures | user confusion | persisted op queue, revert and an error toast on permanent failure, full resync on UIDVALIDITY change |

---

## 9. Verification (how we'll know v1 is done)

1. `cargo xtask ci` is green: fmt, clippy, nextest ≤ 5 s, coverage ≥ 90 %, cargo-deny, docs build.
2. `cargo xtask it` is green against Dovecot/Postfix in Docker.
3. Benchmarks meet §1.4 (results recorded in `docs/perf/`).
4. Manual acceptance checklist (`docs/QA_CHECKLIST.md`) on Ubuntu 24.04 and 26.04: add cyberFolks (password), Gmail (OAuth), Outlook (OAuth); full index completes; search finds a 3-year-old email in under 50 ms perceived; delete/archive/spam animate and undo correctly; offline compose sends on reconnect; notifications arrive; every optional feature is off on first run.

---

## 10. Open questions (non-blocking; defaults in brackets)

1. App ID / reverse-DNS name? [`pl.foxfactory.Tailbox`]
2. License? [GPL-3.0-or-later, the usual choice for GNOME apps; MIT/Apache-2.0 also possible]
3. Should Trash and Spam be included in the full-text index? [no, toggle]
4. Body cache size default? [500 MB]
5. CI host? [GitHub Actions]
