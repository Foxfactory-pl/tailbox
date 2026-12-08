# Architecture

> This document is a condensed form of section 2 of [DESIGN.md](DESIGN.md). **It must be kept up to date**: any change to crate boundaries, threading, storage layout or the sync/auth flow updates this file in the same pull request (and, for a changed decision, a new or superseded ADR).

## Style

Hexagonal core with unidirectional data flow.

```
 +------------------------- tailbox (GTK binary) -------------------------+
 |  Widgets (Blueprint .blp) <-- ViewModels <-- Store<AppState> snapshot  |
 |        | user intent                                  ^               |
 |        +-----------> Action --> reduce() (pure) ------+               |
 |                                    | Effects                          |
 +------------------------------------+----------------------------------+
                                      v  async-channel
 +----------------- runtime thread (tokio) -----------------------------+
 |  EffectRunner -> AccountActor (one per account) -> SyncEngine        |
 |                     |            |                    |              |
 |             ImapPort|    SmtpPort|      MailRepository / SearchIndex |
 |                     v            v                    v              |
 |            async-imap+rustls   lettre         rusqlite + FTS5        |
 |        AuthProvider (password | OAuth2) - SecretStore (oo7)          |
 +----------------------------------------------------------------------+
```

- **Pure core.** `reduce(state, action) -> (state, Vec<Effect>)` is a pure function; all domain logic is GUI-free and IO-free.
- **Ports and adapters.** IMAP, SMTP, storage, secrets, clock and browser launch are traits in `tailbox-core`. Real adapters live in outer crates; tests use in-memory fakes.
- **Threading.** GTK owns the main thread. One tokio multi-thread runtime runs on a background thread. They communicate only through `async-channel` (`Effect` down, `Event` up, which becomes an `Action`). No GTK objects cross threads.
- **Thin UI.** Widgets bind to view-model properties (`glib::Properties`) and forward intents. View-models map `AppState` to display data and are unit-tested without a display.

## Crate map and dependency rule

| Crate | Responsibility |
|---|---|
| `tailbox-core` | domain types, `AppState`, `Action`, `reduce()`, ports (traits), feature flags, config model, query parser, `testing` fakes (feature `test-fakes`) |
| `tailbox-mime` | parse (`mail-parser`), html to text (`html2text`), sanitize (`ammonia`), compose (`mail-builder`) |
| `tailbox-store` | SQLite schema and migrations, `MailRepository`, `SearchIndex` (FTS5), body LRU cache |
| `tailbox-auth` | password auth, OAuth2 (PKCE + loopback), token refresh, `SecretStore` implementations |
| `tailbox-sync` | `AccountActor`, `SyncEngine`, op queue, IMAP/SMTP adapters, autodiscovery |
| `tailbox` | GTK4/libadwaita app: widgets, view-models, motion, effect runner |
| `xtask` | `cargo xtask` automation (ci, test, coverage, deny, doc) |

**Dependency rule** (enforced in CI by `cargo-deny` bans and an xtask check):

- `core` depends on no other internal crate.
- `mime`, `store`, `auth` depend only on `core`.
- `sync` depends on `core` and `mime`; it reaches storage only through core traits.
- `tailbox` (the app) wires everything together.

## Domain model (tailbox-core)

- `Account { id, display_name, email, imap, smtp, auth, special_folders }`
- `Mailbox { account, path, role, uidvalidity, uidnext, highestmodseq }`, with role Inbox, Sent, Drafts, Archive, Junk, Trash or Other
- `MessageId { account, mailbox, uidvalidity, uid }`: the stable key; a UIDVALIDITY change invalidates it
- `MessageSummary { id, from, to, subject, date, flags, preview (<=140 chars), has_attachments, size, thread_key }`
- `Flags` bitset: Seen, Answered, Flagged, Deleted, Draft, Junk
- `FeatureFlags`: threading, single_key_shortcuts, star, priority, read_receipts, html_compose, remote_images, webkit_view, signatures, notifications, folder_tree. `Default` matches the table in DESIGN.md 1.1 (only notifications and folder_tree on).
- `AppState { accounts, selection, lists, reader, search, toasts, pending_ops, connectivity, settings }`
- `Action`: user intents and runtime events. `Effect`: `Sync`, `FetchBody`, `EnqueueOp`, `CancelOp`, `Send`, `Notify`, `PersistSettings`.

## Storage locations (XDG)

| Path | Contents |
|---|---|
| `$XDG_CONFIG_HOME/tailbox/config.toml` | accounts (no secrets), feature flags, UI preferences |
| `$XDG_DATA_HOME/tailbox/tailbox.db` | SQLite (WAL): accounts, mailboxes, headers and flags, pending_ops, sync checkpoints, FTS index |
| `$XDG_CACHE_HOME/tailbox/bodies/` | raw RFC 5322 bodies, content-addressed, LRU-capped (default 500 MB) |
| GNOME Keyring (Secret Service) | passwords and OAuth refresh tokens |

Search uses an FTS5 contentless-delete table (SQLite 3.43 or newer, hence `rusqlite` with `bundled`) with the `unicode61 remove_diacritics 2` tokenizer. Bodies are indexed but not stored twice. The pure query parser lives in `tailbox-core`; `SearchIndex` is a trait so `tantivy` could be swapped in. Migrations are embedded SQL run at startup, each tested against an empty in-memory database.

## Sync overview (tailbox-sync)

One `AccountActor` per account, with a command connection and (when notifications are on) an IDLE connection on INBOX.

1. **Connect:** implicit TLS or STARTTLS through rustls, plaintext refused; authenticate through `AuthProvider`; detect CONDSTORE, QRESYNC, MOVE, UIDPLUS, SPECIAL-USE, IDLE, X-GM-EXT-1.
2. **Folders:** `LIST ... RETURN (SPECIAL-USE)`, with a localized name heuristic as fallback.
3. **Headers:** new UIDs via `UID FETCH`, flag changes via `CHANGEDSINCE` (or chunked fallback), expunges via `VANISHED` (or UID-set diff).
4. **Initial full index:** resumable, newest first, batches of 200 UIDs, text parts only (BODYSTRUCTURE), checkpoint after each batch, throttled and paused on metered networks. Gmail indexes only `[Gmail]/All Mail`, deduplicated by `X-GM-MSGID`. Trash and Spam are indexed only when toggled on.
5. **Operations:** optimistic and undoable. An action updates `AppState` at once and enqueues a persisted `PendingOp` with `not_before = now + 5 s`. Undo inside the window cancels locally, so nothing reaches the server. Failures retry with exponential backoff; a permanent failure reverts state and shows an error toast.
6. **Sending:** `mail-builder` plus `lettre`; `APPEND` to Sent except on Gmail and Outlook; offline messages wait in the Outbox; drafts autosave locally every 3 s.
7. **Push:** IDLE re-issued every 25 min; new mail triggers a header sync and a `gio::Notification`; jittered reconnect backoff.

## Authentication (tailbox-auth)

- `AuthProvider` returns credentials and can be invalidated. `SecretStore` has an `oo7` implementation and an in-memory fake.
- Password: read from the Secret Service through `oo7` (also works with the Flatpak secret portal).
- OAuth2: Authorization Code with PKCE, loopback redirect on `127.0.0.1:<random port>` (RFC 8252), system browser via `gtk::UriLauncher`. Refresh tokens in the keyring; access tokens refreshed 60 s before expiry. Client IDs are compiled in and overridable in config.

## MIME and rendering (tailbox-mime)

- Text view by default: prefer `text/plain`, else `html2text`. Quoted replies collapsed, signatures dimmed.
- Optional WebKit view (`webkit` Cargo feature plus `webkit_view` setting): `ammonia`-sanitized HTML, JavaScript off, no remote loads unless allowed, links open externally; the widget is dropped after 60 s unused.
- Remote images blocked by default with a per-sender allow-list. Compose is plain text with `format=flowed`.

## UI and motion (tailbox)

- `AdwApplicationWindow` with nested `AdwNavigationSplitView`s (sidebar | list | reader); an `AdwBreakpoint` collapses to one pane below 720 px.
- Virtualized `GtkListView` with `gio::ListStore`; compose in an `AdwDialog`; settings in an `AdwPreferencesDialog`.
- All animations live in `tailbox::motion`, use `AdwTimedAnimation` / `AdwSpringAnimation`, and become instant when `gtk-enable-animations` is false.
- Animation state machines (`Idle -> Leaving -> Collapsing -> Removed`, plus `Undoing`) are pure Rust in `tailbox::motion::model`, tested with a fake clock. Only the final widget-property step is untested GTK glue.

## M1 implementation notes (core, mime, store)

**Core API for later milestones.** `reduce(&mut AppState, Action) -> Vec<Effect>` is pure; time only enters through `Action::Op { now, .. }` and `Action::Tick(now)`, so the UI must send `Tick` regularly (the undo window is 5 s, `UNDO_WINDOW_MS`). Ids for ops, toasts and sends are allocated inside the reducer. `Effect::EnqueueOp` means "persist with `MailRepository::save_op`", `Effect::ExecuteOp` means "the undo window elapsed, run it", `Effect::CancelOp` means "drop it". At startup the runtime feeds persisted ops back with `Action::RestoreOps`. Ports are in `tailbox_core::ports`; async ports use `async_trait` (object-safe, `Send` futures), storage ports are synchronous and meant for `spawn_blocking`. `Timestamp` is milliseconds since the epoch and the only time type.

**Store.** `Store` implements both `MailRepository` and `SearchIndex` on one SQLite connection (WAL, file mode 0600). FTS5 rowids encode the message date (`date_seconds * 256 + slot`) so "newest first" and `before:`/`after:` are rowid ranges. Letters that `unicode61` cannot fold (`ł`, `đ`, `ø` ...) are folded in Rust on both sides. Prefix matching starts at 3 characters, and broad queries rank only the newest 5000 matches (see `docs/perf/m1.md`). `Store::index_many` indexes a batch in one transaction and is what the sync engine should use. `BodyCacheDir` keeps its own `index.sqlite` inside the cache directory.

**MIME.** `build_message` is deterministic: the caller passes the date and a unique token, so no clock or RNG is used. Text parts are always quoted-printable, `format=flowed`. `Bcc` is never written to headers; use `envelope_recipients` for the SMTP envelope. `thread_key` is opaque (root Message-ID, or `subject:<normalised>`).

## M2 implementation notes (sync)

`tailbox-sync` turns reducer effects into IMAP/SMTP traffic and reports back with runtime-event
actions. Module rustdoc has the full algorithms; this is the map.

```
 GTK thread                        tokio runtime thread
 ──────────                        ─────────────────────────────────────────────────────────
 reduce() ─ Effect ─► SyncHandle ─► dispatcher ─┬─► AccountActor (one per account) ──┐
    ▲                  (sync, non-              │     command session: SyncEngine,   │
    │                   blocking)               │     OpExecutor, Outbox             │
    │                                           │     IDLE task (2nd session, INBOX) │
    │                                           ├─► SearchIndex (RunSearch)          │
    │                                           └─► MailRepository (LoadMore)        │
    └──── Action ◄── async_channel ◄── EventSink ◄────────────────────────────────────┘
```

**App-facing API** (`tailbox_sync::runtime`). `SyncRuntime::start(RuntimeDeps)` (inside the tokio
runtime) returns the runtime and the `async_channel::Receiver<Action>` the GTK main loop reads.
`SyncHandle` is `Clone + Send + Sync` and every method is synchronous and non-blocking:
`add_account(AccountWiring { account, imap: Arc<dyn ImapConnector>, smtp: Arc<dyn SmtpPort> })`,
`remove_account`, `apply(effect) -> Result<(), Effect>` (returns `Notify`, `PersistSettings`,
`ShowError` as `Err` for the UI to handle) and `set_metered(bool)`. `Action::RestoreOps` is always
the first event. Production wiring: `TlsImapConnector::new(account.imap, auth)` and
`LettreSmtp::new(account.smtp, auth)`, where `auth` is the account's `AuthProvider` from
`tailbox-auth`; storage ports come from `tailbox-store`; `MemoryOutbox` (or a persistent
`OutboxStore`) for unsent mail.

**Account actor** (`actor`). One tokio task per account, one `select!` loop:
`Disconnected → Connecting → Online → (retryable error) Backoff → Connecting`, with jittered
exponential backoff (1 s to 5 min, seeded by the account id) and `ConnectivityChanged` on each
transition. On connect it runs `sync_all`, then due ops and the outbox. Priority inside the loop:
commands, then due ops/outbox, then one back-fill batch, then one index batch, so body fetches and
ops never wait behind the index. Sessions are wrapped in a watcher that notices the first
`Offline`/`Transient`/`Auth` error (the op executor swallows errors), which drops the session.
A second task holds an IDLE session on INBOX (re-issued every 25 min, its own backoff); a change
triggers `sync_mailbox(INBOX, new_mail = true)`. Without IDLE the actor polls every 5 min. Sync
requests are coalesced per actor.

**Sync engine** (`engine`). Given an authenticated `ImapPort` and capabilities:
folder sync (SPECIAL-USE, then the localized name table in `roles`), header sync (new UIDs from
the `UIDNEXT` range; flags via `CHANGEDSINCE` with CONDSTORE, chunked `UID FETCH (FLAGS)`
without; expunges via QRESYNC `VANISHED` or a `UID SEARCH ALL` diff; UIDVALIDITY change resets
the folder), back-fill of older headers in batches, and the resumable initial index: newest
first, 200 UIDs per batch, `fetch_text_parts` only, checkpoint after every batch, throttled,
paused by `set_metered(true)`, Gmail indexes only All Mail with `X-GM-MSGID` dedupe, Trash and
Junk only when enabled. New mail arriving after the index started is indexed during header sync.

**Operations** (`ops`). `EnqueueOp` persists the op and holds it; nothing reaches the server
until `ExecuteOp` (or a safety net at `not_before + 10 s`); `CancelOp` removes it, so **an undo
inside the 5 s window sends zero commands**. Restored ops run after `not_before`. Semantics:
delete moves to Trash (expunge when already in Trash), archive moves to Archive (Gmail: remove
the `\Inbox` label), spam/not-spam set `$Junk`/`$NotJunk` and move, read/star store flags.
Offline errors retry forever with backoff; transient ones up to 8 times; anything else emits
`OpFailed { retryable: false }` and the reducer reverts.

**Sending** (`send`). The outbox builds each message once with `tailbox-mime` (stable Message-ID
across retries), sends with `lettre`, then `APPEND`s to Sent except for Gmail and Outlook. Mail
written offline waits and is sent after reconnect.

**Adapters.** `imap::TlsImapConnector` / `ImapSession` on `async-imap` + `tokio-rustls` +
`rustls-platform-verifier` (implicit TLS or STARTTLS, never plaintext; LOGIN or XOAUTH2;
`VANISHED`, `APPENDUID`, `X-GM-MSGID` parsed from raw responses; modified UTF-7 folder names).
`smtp::LettreSmtp` on `lettre` (TLS or required STARTTLS; PLAIN/LOGIN or XOAUTH2). Both map
errors to `PortError` kinds so callers can tell retry from revert.

**Additions to `tailbox-core` in M2** (all additive): `ImapPort::{fetch_flags,
fetch_changes_since, gmail_message_ids, gmail_remove_labels}` with default implementations,
`MailboxChanges`, `Flags::NOT_JUNK`, FakeImap support for them, and
`FakeRepository::with_index`.

**Known limits.** The outbox has no persistent store in `tailbox-store` yet (`OutboxStore` is a
port; `MemoryOutbox` loses unsent mail on exit). A failed `APPEND` to Sent is not retried. With
IDLE on, folders other than INBOX sync only on reconnect or an explicit `Sync`. The first sync
after connecting runs before body fetches are served.
