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
| `tailbox-auth` | password auth, OAuth2 (PKCE + loopback), token refresh, `SecretStore` implementations, server autodiscovery, account setup flow |
| `tailbox-sync` | `AccountActor`, `SyncEngine`, op queue, IMAP/SMTP adapters |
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
4. **Initial full index:** resumable, newest first, batches of 50 UIDs, text parts only (one BODYSTRUCTURE command per batch), progress per message, checkpoint after each batch, throttled and paused on metered networks. Gmail indexes only `[Gmail]/All Mail`, deduplicated by `X-GM-MSGID`. Trash and Spam are indexed only when toggled on.
5. **Operations:** optimistic and undoable. An action updates `AppState` at once and enqueues a persisted `PendingOp` with `not_before = now + 5 s`. Undo inside the window cancels locally, so nothing reaches the server. Failures retry with exponential backoff; a permanent failure reverts state and shows an error toast. Only one action's toasts are shown: a reduce step that pushes a toast removes those of earlier steps, and a replaced undo toast commits its op at once (toast gone = op committed), so only the latest action is undoable.
6. **Sending:** `mail-builder` plus `lettre`; `APPEND` to Sent except on Gmail and Outlook; offline messages wait in the Outbox; drafts autosave locally every 3 s.
7. **Push:** IDLE re-issued every 25 min; new mail triggers a header sync and a `gio::Notification`; jittered reconnect backoff.

## Authentication (tailbox-auth)

`tailbox-auth` depends only on `tailbox-core`. Every outside dependency is a port (`HttpClient`, `SecretStore`, `Clock`, `BrowserLauncher`, `ServerProbe`), so unit tests need no network, keyring or browser.

| Module | Contents |
|---|---|
| `secrets` | `KeyringSecretStore`: core `SecretStore` on `oo7` |
| `password` | `PasswordAuth`: LOGIN/PLAIN `AuthProvider` |
| `oauth` | `OAuthClient` presets, `sign_in` (PKCE + loopback), `refresh`, `OAuth2Auth`, XOAUTH2 string |
| `discovery` | `Discovery` chain, `builtin` table, `autoconfig` parser, `guess`es |
| `setup` | `AccountSetup`, `AccountDraft`, `VerifiedAccount`, `ServerProbe` |
| `http` | `HttpClient` port and `ReqwestHttp` |
| `testing` | `FakeHttp`, `FakeServerProbe` (feature `test-fakes`) |

**Secrets.** `KeyringSecretStore::open()` uses `oo7::Keyring::new()`: the Secret Service on the host, the secret portal inside Flatpak. One keyring item per secret, with these attributes:

| Attribute | Value |
|---|---|
| `xdg:schema` | `pl.foxfactory.Tailbox.Secret` |
| `application` | `tailbox` |
| `account` | the account id |
| `kind` | `password` or `refresh-token` |

Labels read "Tailbox password for `<id>`" and "Tailbox OAuth refresh token for `<id>`". Only the thin `oo7` glue (`secrets/keyring.rs`) needs D-Bus; the rest runs against a `KeyringBackend` trait. Secret values are wrapped in `Secret`/`Redacted` and never appear in `Debug` output or logs.

**`PasswordAuth`.** Reads the password from the store on first use and caches it in memory; `invalidate()` drops the cache so the next call reads the store again. A missing password is `PortError::Auth`.

**OAuth2 sign-in** (`oauth::sign_in`):

1. Bind a listener on `127.0.0.1` with a random port; the redirect URI is `http://127.0.0.1:<port>/`.
2. Build the authorization URL: PKCE S256 challenge, random `state`, optional `login_hint` (the address), provider-specific parameters (Google: `access_type=offline`, `prompt=consent`).
3. Open it through the core `BrowserLauncher` port (`gtk::UriLauncher` in the app).
4. Wait for the callback, at most 5 minutes (`SIGN_IN_TIMEOUT`), then close the listener. Exactly one callback request is processed: the first `GET /` carrying `code`, `state` or `error`. Idle pre-connects and other paths (`/favicon.ico`) are ignored or answered 404 and do not count. `state` must match; the browser shows a "Signed in" page.
5. Exchange the code with the PKCE verifier. No refresh token in the response is an error.

Providers: Google (scope `https://mail.google.com/`) and Microsoft (`common` endpoint; scopes `https://outlook.office.com/IMAP.AccessAsUser.All`, `https://outlook.office.com/SMTP.Send`, `offline_access`). Client ids are compiled in (`option_env!`) and overridden by `[oauth]` in `config.toml`; see [PROVIDERS.md](PROVIDERS.md). A built-in placeholder id makes sign-in fail with an error that points there.

**`OAuth2Auth`.** Access tokens live in memory only; the refresh token lives in the keyring.

- A cached token is used while `now < expires_at - 60 s` (`REFRESH_MARGIN_MS`; time from the core `Clock`).
- One async mutex guards the cache, so concurrent `credentials()` calls during a refresh wait and share one token request.
- A rotated refresh token in the response replaces the stored one.
- `invalidate()` drops the cached access token; the next call refreshes.
- `invalid_grant` (revoked or expired refresh token) becomes `PortError::Auth`, which the UI turns into "sign in again". 5xx and transport failures are `Transient`/`Offline`.

**`HttpClient` port.** One method, `execute(request) -> response`; non-2xx is a response, not an error. `ReqwestHttp` uses rustls with the platform certificate verifier, follows no redirects, and has 10 s connect and 30 s total timeouts. Used for the token endpoint and autoconfig lookups.

**Discovery** (`Discovery::discover(email)`), first hit wins:

1. built-in table (`discovery::builtin`; no network),
2. the domain's own autoconfig (`https://autoconfig.<domain>/mail/config-v1.1.xml?emailaddress=<addr>`, then `https://<domain>/.well-known/autoconfig/mail/config-v1.1.xml`),
3. Mozilla ISPDB (`https://autoconfig.thunderbird.net/v1.1/<domain>`),
4. hostname guesses (`imap.`, `mail.`, bare domain; SMTP 465 TLS then 587 STARTTLS), marked `DiscoverySource::Guess` and verified by connecting,
5. manual entry (`AccountDraft::manual`).

Only TLS and STARTTLS endpoints are accepted from autoconfig files; plaintext is dropped.

**`AccountSetup`** is the API the app drives:

```
 e-mail --discover()--> Vec<AccountDraft>   (best first; UI may edit fields)
                              |
          +-------------------+--------------------+
          | verify_password(candidates, pw)        | sign_in_oauth(draft, provider)
          |   tries candidates in order            |   browser sign-in, tokens in memory
          v                                        v
        ServerProbe::check_imap + check_smtp (with the credentials)
          | both ok                                | both ok
          v                                        v
   store password in keyring               store refresh token in keyring
          +-------------------+--------------------+
                              v
        VerifiedAccount { account, username, auth: Arc<dyn AuthProvider> }
```

- Secrets are written only after both probes succeeded; on any error nothing is stored.
- `verify_password` skips candidates that are unreachable (`Offline`/`Transient`) but stops at the first rejected password (`Auth`).
- `ServerProbe` is a trait so this crate does not depend on `tailbox-sync`; the app implements it with the sync crate's IMAP and SMTP adapters.
- At app start, `auth_provider(&Account, username)` rebuilds the `AuthProvider` of a saved account; `forget(id)` deletes both keyring items when an account is removed.
- Known limitation: core `Account` has no username field. A login name that differs from the e-mail address must be kept by the app and passed to `auth_provider` (default: the address) until core grows one. OAuth accounts always log in as the address.

## MIME and rendering (tailbox-mime)

- Text view by default: prefer `text/plain`, else `html2text`. Quoted replies collapsed, signatures dimmed.
- Optional WebKit view (always built; shown with the `webkit_view` setting): `ammonia`-sanitized HTML, JavaScript off, no remote loads unless allowed, links open externally; the widget is dropped after 60 s unused.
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

## M4 implementation notes (UI shell, crate `tailbox`)

**Layout of the crate.** `src/lib.rs` holds everything that runs without a display; GTK lives only under `src/ui/widgets/` (excluded from coverage, see [TESTING.md](TESTING.md)).

| Module | Role |
|---|---|
| `store` | `Store` owns `Snapshot { app: AppState, folders, revision }`, runs the pure `reduce()`, forwards `Effect`s to the effect channel and notifies observers. `Dispatcher` wraps it for widgets and queues re-entrant dispatches (a GTK signal fired by a widget update may dispatch again). |
| `backend` | The `Backend` trait, `BackendEvent`, `AccountSetupService` and their plain data types. This is the only seam to the engine. |
| `runner` | `runner::spawn` runs two tiny tasks on the tokio runtime: effects from the store go to `Backend::send`, events from `Backend::events` go to the main thread. |
| `runtime` | The background tokio runtime (ADR 0003). |
| `demo` | `DemoBackend` (3 fake accounts, in-memory, `--demo` / `TAILBOX_DEMO=1`). |
| `ephemeral` | `EphemeralRoot` (private temp data root, removed on drop) and `MemorySecretStore` for `--ephemeral`. |
| `live` | `LiveBackend` and `LiveSetup`: the real backend over `tailbox-sync` and `tailbox-auth` (the default). |
| `config` | `config.toml`: `AppConfig` (core `Config` plus `[usernames]`), the `ConfigFile` port and `ConfigStore`. |
| `vm` | Pure view-models: `sidebar_vm`, `list_vm`, `reader_vm`, `setup::SetupModel`, plus formatting, colors and the list `diff`. |
| `ui::widgets` | Window, rows, sidebar, reader and dialog glue; Blueprint templates are in `data/ui/*.blp`. |

**Data flow in the app.**

```
 widget signal ──► Dispatcher::dispatch(Action) ──► Store ──► reduce() ──► Effects
                                                       │                     │ async-channel
                                  observers (render)◄──┘                     ▼
                                                                    EffectRunner (tokio)
                                                                             │ Backend::send(Effect)
 glib main context ◄── async-channel ◄── Backend::events() ◄─────────────────┘
        │ Dispatcher::apply(BackendEvent)
        └──► Store (Action → reduce, Folders → snapshot)
```

Each snapshot change calls the window's `render`: it builds the view-models (`sidebar_vm`, `list_vm`, `reader_vm`), compares them with the previous ones and only touches widgets that changed. `IndexProgress` arrives once per indexed message (hundreds per second); the store marks a snapshot whose only change is that counter (`Snapshot::progress_only`) and the window then refreshes just the sidebar's "Indexing N / M" label (`indexing_label`) instead of running `render`. Every other action still renders at once. The message list model is *spliced* (`vm::diff`), never rebuilt, so scrolling survives updates. List rows are `glib::BoxedAnyObject`s carrying an immutable `RowVm`; the selection lives in the store (`NoSelection` plus `.selected` CSS class), so there is exactly one source of truth. A one-second timer sends `Action::Tick` (only while a toast or an undoable op exists), a one-minute timer refreshes relative times.

**Message lists are paged from the local cache.** When a list is first shown (start-up, or opening a folder), the reducer marks it `paged` and emits `Effect::LoadMore { before: None }`; the runtime reads the newest page from the repository and answers with `Action::PageLoaded` for that view. Scrolling within two screens of the end (or rows that do not fill the list) dispatches `Action::LoadMore` for the next page. Only `PageLoaded` sets `end_reached`; the `end_reached` of `HeadersSynced` means "the server's mail is all cached" and does not describe the list. Sync events add rows only to lists that are paged, and only rows inside the loaded window (or newer); older rows are already stored and come with a later page, so paging never skips cached rows.

### The live backend (`live.rs`)

Nothing in `src/` outside `main`/`ui::widgets::app` knows which backend runs. `ui::widgets::app::run` starts the live backend on the tokio runtime unless `--demo`/`TAILBOX_DEMO` asks for `DemoBackend`; the initial `AppState` gets the `FeatureFlags` from `config.toml`. With `--ephemeral` the live backend gets `Paths` under an `EphemeralRoot` and a `MemorySecretStore` instead of the XDG directories and the keyring, and the `GApplication` is `NON_UNIQUE` (as with `--demo`).

```
 Store ─ Effect ─► LiveBackend::send ─► SyncHandle::apply ──► account actors (tokio)
                        │ Err(effect)                               │
                        ├─ PersistSettings ─► config.toml           │ Action
                        └─ Notify / ShowError ─► ui_effects()       ▼
 Store ◄─ BackendEvent ◄─ pump task: Action ─► BackendEvent::Action (+ Folders from the repo)
```

- **Start-up**: `live::open_files` loads `config.toml` through `ConfigStore` (a parse error stops the app rather than overwriting the file), opens `tailbox.db` (repository, search index and outbox: `Store` implements all three) and the body cache (capped by `[cache] body_cache_max_mb`), then the GTK glue opens the keyring (`KeyringSecretStore`) and `ReqwestHttp` and calls `live::start_with`, which builds `AccountSetup` with `SyncProbe`. `LiveBackend::start` emits `Action::AccountsLoaded` with the configured accounts, starts the `SyncRuntime` (whose first event, `RestoreOps`, follows) and adds one actor per account: `AccountSetup::auth_provider(account, username)` rebuilds the `AuthProvider` from the keyring, `TlsWiring` builds `TlsImapConnector` and `LettreSmtp`. `SyncSettings::idle` follows the notifications flag, the index scope follows `[index]`.
- **Effects** go to `SyncHandle::apply` without blocking. What it hands back is the app's job: `PersistSettings` is written to `config.toml` on the blocking pool (a failure becomes an error toast), `Notify` and `ShowError` go to `LiveBackend::ui_effects()`, which the GTK glue turns into a `gio::Notification` and an `AdwToast`.
- **Events**: every runtime `Action` becomes `BackendEvent::Action`. The runtime does not report folders, so after `RestoreOps`, after each `HeadersSynced` of an account, and after `OpSucceeded`/`OpFailed`/`SendFinished`, the pump reads `folder_infos` from the repository (folders, unread from `unread_counts`, total = locally known UIDs) and emits `BackendEvent::Folders`.
- **Account setup** (`LiveSetup`, the `AccountSetupService`): `discover` runs the auth crate's discovery and keeps the drafts (they carry the login name); the form gets the best draft, with `OAuth2` only when a client id is configured. `test_password` and `sign_in_oauth` verify through `AccountSetup` (which stores the secret only after both probes pass) and keep the `VerifiedAccount`; `finish` writes the account to `config.toml`, starts its actor with the verified `AuthProvider` and emits `AccountsLoaded`. If saving fails, the secret is deleted again. An id that is already configured is refused before anything is stored.
- **`SyncProbe`** is the `ServerProbe` for `tailbox-auth`: an IMAP login with `TlsImapConnector` (the session is dropped) and `LettreSmtp::check` (connect and authenticate, no mail).
- **Login names**: core `Account` has no username, so a login that differs from the address is kept in `config.toml` under `[usernames]` (`<account id> = "<login>"`) and passed to `auth_provider`.
- **Testing**: unit tests run `LiveBackend` over the sync crate's `TestEnv` fakes with a fake `Wiring`, `FakeServerProbe`, `FakeSecretStore` and an in-memory `ConfigFile`; `crates/tailbox/tests/it.rs` (`cargo xtask it`) drives it against Dovecot and GreenMail.

### M5: actions, undo and motion in the window

- **Decisions are pure.** `vm::actions::plan` turns a `MailAction` on some messages into `Nothing`, `Run(RunPlan)` or `Confirm(Confirmation, RunPlan)` (deleting inside Trash). It drops targets no longer in the list, checks `vm::actions::available` (also used for the context menu and the reader buttons) and picks the message to open after the open one leaves. `vm::shortcuts::intent` maps key presses to intents (single keys only with `FeatureFlags::single_key_shortcuts`, nothing while a text field or dialog has focus). `vm::toasts` derives toast titles and Undo buttons from core `toasts` and diffs them against the `AdwToast`s on screen (the old one is dismissed and the new one shown with high priority, so it never queues behind it); core `Tick` expires them.
- **The list model lags the snapshot on purpose.** `vm::list_motion::ListMotion` owns the rows of the `gio::ListStore`: a row the snapshot dropped stays while `MotionSet` holds it (leaving, collapsing) and is removed on `MotionEvent::Removed`. It recognises undo/revert (a held or tombstoned row comes back), new mail (rows above the previous first row) and read flips, and returns `vm::diff::Splice`s for the store. The window calls `ListMotion::leave` before it dispatches the op.
- **Glue** (`ui/widgets/window/`): `row_frame.rs` wraps each `MessageRow` and applies a `RowVisual` (translation/scale via the child's allocation transform, opacity and tint in `snapshot`, height collapse by measuring a fraction of the natural height); `motion.rs` reads `gtk-enable-animations` through `MotionPrefs::from_enable_animations`, runs an `AdwTimedAnimation` as frame clock up to the next model deadline (a timeout when the list is unmapped or motion is off), and feeds two-finger scrolls to the swipe model; `actions.rs` holds the `win.*` actions, the key controller, the row popover menu, the `AdwAlertDialog` and `Window::open_compose`.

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
first, 50 UIDs per batch, `fetch_text_parts` only (one `BODYSTRUCTURE` command for the batch, then one part fetch per group of messages with the same structure, so about `1 + groups` round trips per batch instead of 2 per message), an `IndexProgress` per message, checkpoint and index write once per batch (after a restart the counter can step back by up to one batch), throttled,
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

**Persistent outbox.** `OutboxStore` and `OutboxItem` live in `tailbox-core::ports` (re-exported
from `tailbox_sync::outbox`, which keeps `MemoryOutbox` for tests); `tailbox-store`'s `Store`
implements it on an `outbox` table (migration 0003), so unsent mail survives a restart and is
re-sent once the runtime restores it. After a successful SMTP send the item stays in the table
with `sent_copy` set to the raw message: a transient or offline `APPEND` failure is then retried
with the usual backoff (own retry state, virtual time in tests), also after a restart, and never
sends the mail again. A permanent failure, no Sent folder or no session drops the item.

**Body fetch debounce.** Selecting a message is immediate (the reducer sets `Reader::Loading` and
emits `FetchBody`), but the runtime holds a `FetchBody` for `BODY_FETCH_DEBOUNCE` (120 ms) and
replaces it when a newer one arrives, so holding an arrow key fetches and parses only the message
the selection rests on. The wait uses `tailbox_sync::time::Deadline` (virtual time in tests). While
the reader is `Loading` the window re-renders nothing in the reader (the view-model compares equal).

**Known limits.** With
IDLE on, folders other than INBOX sync only on reconnect or an explicit `Sync`. The first sync
after connecting runs before body fetches are served.

## M7: preferences, HTML view, packaging

- **`vm::prefs`** is the whole model of the preferences dialog: which pages, sections and `ToggleRow`s exist, which switch maps to which `FeatureFlags` field, which rows are unavailable (and why), and `apply_toggle`. `ui/widgets/prefs.rs` only renders it and dispatches `Action::SetFeatures`; the reducer already persists flags through `Effect::PersistSettings`. After every flip the dialog re-reads the flags and re-syncs all rows, so dependent rows (remote images follow the HTML view) stay right. The dialog lives under `ui/widgets/` (not `ui/prefs/`) so that it is covered by the same GTK-glue coverage exclusion as the other widgets.
- **Non-flag preferences** (color scheme, animations, cache size) go through the `PrefsStore` port (`prefs_store.rs`): `ConfigStore` in the live app, `MemoryPrefs` in demo mode. They live in `Ctx`, are applied at startup (`prefs::apply_ui`) and when changed.
- **Hidden means hidden.** Features read their flag in the view-models (`vm::list` for stars, `vm::reader` for priority and HTML, `vm::shortcuts` for single keys) so a widget can only render what the VM gives it. Threading, read receipts, HTML compose and signatures have no implementation yet: their rows are shown disabled ("Not available yet") and `apply_toggle` ignores them.
- **HTML view.** `vm::reader` produces `MessageVm::html` (sanitized with `tailbox_mime::sanitize_html`, remote images removed unless allowed) only when `webkit_view` is on. `ui/widgets/html_view.rs` creates the `WebKitWebView` when such a message is shown; the next message replaces the reader content, which drops the view and its web process (stricter than the 60 s of DESIGN §2.7).
- **Packaging** is data plus tooling: `[package.metadata.deb]` in `crates/tailbox/Cargo.toml`, files in `data/`, the Flatpak manifest in `packaging/flatpak`, container scripts in `packaging/docker`. `xtask/src/package.rs` holds the pure consistency checks.

## M6: search UI and notifications

**Search pipeline.** The search box (`ui/search/mod.rs`, `SearchController`) feeds every change to
`vm::search::Debouncer`, a pure state machine on injected timestamps (80 ms quiet time; clearing is
immediate; retyping the text already searched cancels the pending change). When it fires, the
controller dispatches `Action::Search(text)`. The reducer parses the text with `parse_query`
(`tailbox-core::query`, unchanged since M1) and emits `Effect::RunSearch`; the runtime runs the FTS5
query on the blocking pool and answers `SearchResults` (ids, best first) followed by
`SearchSummaries` (`MailRepository::get_messages` for the top 200 hits). `AppState.search` keeps
`results` and `summaries`; stale answers (text no longer current) are dropped. No store change was
needed: the M1 query API already covers every filter.

**Results in the list.** `vm::list::list_vm` returns `vm::search::search_list` whenever the search
state is not `Idle`: rows in rank order with `subject_markup` / `preview_markup` (Pango markup,
matches in a translucent marker; text is escaped), account stripes when there are several accounts,
the `No Results` / `Search Failed` pages. `vm::search::visible_items` is the single answer to "which
messages does the list show", used by arrow-key navigation (the row is then scrolled into view by `vm::reveal::Reveal`, which coalesces requests; the window scrolls from an idle callback and again after the next paint, because `ListView::scroll_to` right after a splice works from the old layout and stops one row short), action targets and "next after removal",
so those work on search results too. The window feeds search rows to `ListMotion::show_static` (no
leave/insert animation while typing); picking a folder closes search.

**IDLE.** Unchanged from M2: `actor/idle.rs` holds the second connection (IDLE on the Inbox, re-issued
every 25 min, jittered reconnect backoff of its own) and asks the actor for
`SyncMailbox { new_mail: true }`; without the IDLE capability the actor polls. M6 adds an
integration test with a 5 s bound.

**Notifications.** The reducer, which already honours the `notifications` switch and skips known
and read messages, emits `Effect::NewMail(Vec<MessageSummary>)` (the UI effect that replaced
`Notify(String)` for mail). Whether the user is already looking at the mail is window state, so the
decision is made on the UI side by the pure `vm::notify::plan(mail, WindowFocus)`: messages the
focused window already shows (Unified Inbox, or that account's folder) are dropped; one message
gets sender and subject, several are grouped; the click target is encoded for the
`app.open-message` action (`OpenTarget::encode/decode`). `ui/widgets/app.rs` turns the plan into a
`gio::Notification`; the id is per account so a newer group replaces the older one.
