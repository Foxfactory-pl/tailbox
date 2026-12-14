# Testing

Goal: the unit suite finishes in **5 s or less** after compilation, with **no network, no real sleeps and no filesystem** outside temp dirs, and at least **90 % line coverage** across the library crates.

## Running

Run these from the repository root in a local terminal:

```sh
cargo xtask test       # cargo nextest run
cargo xtask coverage   # cargo llvm-cov nextest, fails under 90 % lines
cargo xtask ci         # fmt, clippy, tests, coverage, cargo-deny, docs
```

Required tools: `cargo-nextest`, `cargo-llvm-cov` (plus the `llvm-tools-preview` rustup component), `cargo-deny`, `typos`.

The GTK app crate `crates/tailbox` is **not** a default workspace member, so `cargo test` and `cargo xtask test` need no GTK4/libadwaita packages. `cargo xtask` includes the app crate only when `pkg-config` finds `gtk4` and `libadwaita-1`; on CI missing packages are an error.

## The three rules

| Rule | Value | Enforced by |
|---|---|---|
| Whole unit suite | 5 s or less after compile | review, CI wall-time |
| Single test | 50 ms or less (warned at 50 ms, killed at 500 ms) | nextest `slow-timeout` |
| Line coverage, library crates | 90 % or more (target 95 %) | `cargo llvm-cov --fail-under-lines 90` |

Nextest is configured in `.config/nextest.toml` (`slow-timeout = { period = "50ms", terminate-after = 10 }`, `fail-fast = false`).

## Test layers

| Layer | Technique | Speed tricks |
|---|---|---|
| `core` reducer, query parser, feature flags | table-driven unit tests; `proptest` for the query parser and UID-set compaction | pure functions |
| `mime` | golden corpus (`tests/corpus/*.eml`) with `insta` snapshots for html to text; `proptest` build/parse round trip | no IO beyond `include_bytes!` |
| `store` | in-memory `rusqlite` DB per test; migration tests; FTS ranking and diacritics tests | fresh in-memory DB takes about 1 ms |
| `sync` | `FakeImap` / `FakeSmtp` implementing the ports; adapter tests against scripted byte transcripts over `tokio::io::duplex` | `#[tokio::test(start_paused = true)]`: backoffs, IDLE timeouts and the 5 s undo window run in virtual time |
| `auth` | `FakeHttp` scripted token and autoconfig responses, fake `SecretStore`, fake clock, `FakeServerProbe`; a few tests open real 127.0.0.1 sockets (loopback listener, minimal in-process token endpoint) | `start_paused` tokio time for the 5-minute sign-in timeout |
| `tailbox` app | view-model and motion-model unit tests (no display); small GTK smoke test under `xvfb-run`, outside the fast suite and the coverage gate | |
| Integration (`cargo xtask it`) | real Dovecot 2.3 + GreenMail in Docker (`tests/it/`) | CI on PRs, not in `cargo test` |
| Performance (`cargo xtask bench`, arrives with M1) | `criterion` benches: FTS on a synthetic 100k DB, html to text, header parse | CI tracks regressions |

## Writing fakes

Every port (trait in `tailbox-core`) has an in-memory fake in `tailbox-core::testing`, compiled only with the Cargo feature `test-fakes`. Crates that need them enable it in `[dev-dependencies]`:

```toml
[dev-dependencies]
tailbox-core = { workspace = true, features = ["test-fakes"] }
```

Guidelines:

- A fake is deterministic and in-memory; no threads, sockets, files or wall-clock time.
- Time comes from the `Clock` port: use the fake clock and advance it explicitly, or use paused tokio time.
- Fakes support failure injection (for example a queued error returned by the next call) so error paths are covered.
- A new port is not complete until its fake exists and has its own tests.

## Excluded from coverage

Excluded explicitly, kept small, and reviewed:

- `crates/tailbox/src/ui/widgets/`: thin GTK glue (window, message row, sidebar and reader builders, setup dialog, application object, screenshot helper). Everything with logic lives outside it: view-models (`vm/`), `Store`/`Dispatcher`, the effect runner, the demo backend and option parsing are fully unit-tested and covered by the gate (target: 95 % or more).
- `crates/tailbox/src/main.rs`: argument parsing hand-off to the glue.
- `xtask/src/main.rs`: the task runner entry point.

Not excluded, but not unit-tested: `crates/tailbox-auth/src/secrets/keyring.rs`, the roughly 30-line `oo7` D-Bus glue, needs a session bus with a Secret Service. It is **not** in `COVERAGE_EXCLUDE`: the crate stays above 95 % with it counted. It is covered by the manual checks in [QA_CHECKLIST.md](QA_CHECKLIST.md).

The pattern is `COVERAGE_EXCLUDE` in `xtask/src/main.rs`. Adding to this list needs a justification in the PR. If logic is hiding in an excluded file, move it into a library crate and test it.

## M4 specifics (app crate)

- The app crate is a library plus a thin binary. `cargo xtask test` runs its unit tests (view-models, store, dispatcher, effect runner, demo backend, options) with no display; they need the GTK development packages only to link.
- **GTK smoke tests** live in `crates/tailbox/tests/smoke.rs`. They are `#[ignore]`d, so the fast suite and the coverage gate never run them. Run them from the repository root in a local terminal with `cargo xtask smoke`: it uses your display, or `xvfb-run` when none is set. They start the demo app, wait for the first populated list and render screenshots.
- The live backend (`live.rs`) is unit-tested over `tailbox_sync::testing::TestEnv` with a fake `Wiring`, `FakeServerProbe` and `FakeSecretStore` (features `test-fakes` of `tailbox-sync` and `tailbox-auth`), with paused tokio time; `config.toml` handling goes through the `ConfigFile` port (`MemoryConfigFile`, or a temp dir for `FsConfigFile`). Its Docker integration test is `crates/tailbox/tests/it.rs`, run by `cargo xtask it` when GTK is available.
- `cargo xtask bench-startup` builds the release binary and runs `tailbox --demo --bench-startup` five times (time to the first populated list and RSS). Results are recorded in `docs/perf/m4.md`.
- Tests of GTK-free code that needs async use `tokio::runtime::Builder::new_current_thread()` or `#[tokio::test(flavor = "current_thread")]`; the demo backend is synchronous, so most tests need no runtime.

## M5 specifics (actions and motion)

- `vm::actions`, `vm::shortcuts`, `vm::toasts` and `vm::list_motion` are unit-tested against snapshots built with the real reducer; motion runs on explicit `Timestamp`s, so a test advances time by passing a later instant (no clock, no sleeps). Reduced motion is tested by building `ListMotion` with `MotionPrefs::REDUCED` (one tick finishes everything) and by switching prefs mid-animation.
- The GTK side (`ui/widgets/window/`) is checked with `cargo xtask smoke`: the screenshot run deletes the open message, captures it mid-slide with its undo toast (`delete-light.png`), undoes and captures the spring back (`undo-light.png`).

## M1 specifics

- `tailbox-mime`: corpus of synthetic `.eml` files in `crates/tailbox-mime/tests/corpus/` (a test fails below 30 files, and when a file is not listed). Snapshots are in `tests/snapshots/`; review changes with `cargo insta review`. Proptests use small case counts (16 to 32) to stay under 50 ms.
- `tailbox-store`: unit tests use in-memory databases or temp dirs. The 100k-message search benchmark is `cargo xtask bench` (about a minute, not part of `ci`); results are recorded in `docs/perf/m1.md`.
- Keep property tests cheap: set `ProptestConfig::with_cases(16..64)` and avoid materialising large collections.

## M3 specifics

- `tailbox-auth` tests use `FakeHttp` and `FakeServerProbe` (Cargo feature `test-fakes`, re-exported as `tailbox_auth::testing`) together with the core fakes (`FakeClock`, `FakeSecretStore`, `FakeBrowserLauncher`).
- A handful of tests open real sockets on `127.0.0.1` only: the loopback listener tests and a minimal in-process token endpoint driven through `ReqwestHttp`. Each stays well under 50 ms; nothing leaves the machine.
- The 5-minute sign-in timeout is tested with `#[tokio::test(start_paused = true)]`, so it takes no real time.
- Autoconfig parsing is tested against XML fixtures in `crates/tailbox-auth/tests/fixtures/autoconfig/`; `insta` snapshots of the parsed results are in `crates/tailbox-auth/src/discovery/snapshots/` (review with `cargo insta review`).
- The keyring store logic runs against an in-memory `KeyringBackend`; the real `oo7` glue and the browser flows against real providers are checked by hand with [QA_CHECKLIST.md](QA_CHECKLIST.md).

## M2 specifics (tailbox-sync)

- `tailbox_sync::testing` (feature `test-fakes`) has `FakeConnector` (an `ImapConnector` over
  `FakeImap`, with connect/IDLE failure injection, logs and `notify_idle()`) and `TestEnv`,
  which wires every fake into an `AccountContext`. Assert on `env.imap.commands()`, the probes'
  `calls()` and `env.drain_events()`.
- Time: only `tailbox_sync::time` touches `tokio::time`. Tests run with
  `#[tokio::test(start_paused = true)]` and `TokioClock`, a `Clock` that follows paused tokio
  time, so the 5 s undo window, retry backoff, reconnect backoff and the 25 min IDLE re-issue
  run in virtual time.
- IMAP adapter tests replay scripted server transcripts over `tokio::io::duplex`
  (`crates/tailbox-sync/src/imap/script.rs`). The SMTP adapter tests talk to a scripted SMTP
  server on `127.0.0.1:0` (loopback only, plaintext only under `cfg(test)`).
- The real TCP/TLS connect code cannot run in unit tests; it is covered by the integration
  tests.
- **Integration tests** (`crates/tailbox-sync/tests/it.rs`) are `#[ignore]`d, so the fast suite
  and the coverage run skip them. `cargo xtask it` (needs Docker and `openssl`) creates a
  throw-away CA in `target/it/certs`, starts `tests/it/docker-compose.yml`, runs them with the
  nextest profile `it` (generous timeouts) and stops the containers. See
  [tests/it/README.md](../tests/it/README.md).

## M7 specifics (preferences and packaging)

- `vm::prefs` tests: every `Toggle` has exactly one row, rows mirror the flags, `apply_toggle` changes exactly one flag, unavailable rows are disabled and ignored, scheme/cache index mapping. `vm::reader` tests cover the priority label and the HTML gating (off by default, sanitized, remote images blocked). `tailbox-core` has the `FeatureFlags::default()` snapshot test (acceptance criterion: every optional feature off).
- `prefs_store` tests run `ConfigStore` over `MemoryConfigFile`, including a failing write.
- `ui/widgets/prefs.rs` and `html_view.rs` are GTK glue and excluded like the other widgets; they are exercised by `--screenshots` (`prefs-light.png`, `prefs-dark.png`).
- The WebKit HTML view is always compiled, so building and testing locally needs `sudo apt install libwebkitgtk-6.0-dev`.
- Packaging checks: `cargo xtask package-check` (metainfo vs workspace version, `appstreamcli validate --no-net`, `desktop-file-validate`; needs `sudo apt install appstream desktop-file-utils`). The install tests on clean Ubuntu images are manual Docker runs, see [PACKAGING.md](PACKAGING.md).

## Keyboard navigation

- `tailbox-sync` runtime tests (paused time) cover the `FetchBody` debounce: a burst fetches only the last id, a lone request goes out after the delay, requests further apart than the window both go out, unrelated effects do not extend the window.
- `vm::reveal` tests cover coalescing to the latest target and dropping targets that left the list; `vm::reader` checks that consecutive `Loading` readers compare equal (no re-render).
- The scroll glue in `window.rs` is excluded from coverage; verify it by running `tailbox --demo` and holding `Down` / `Up` past the bottom and top of the list.

## M6 additions

- `vm::search` tests drive the `Debouncer` with plain timestamps (no timers) and build snapshots
  with the real reducer: ranking order, highlighting (escaping, case, Polish letters, overlaps),
  empty/failed pages, arrow-key navigation over results.
- `vm::notify` tests cover the whole decision table: single, grouped, abbreviated senders, focused
  vs. unfocused window, other folder/account, text sanitising, and the `OpenTarget` round trip with
  malformed input.
- The demo backend's search (`DemoBackend`) is tested against the same parser output as the real
  index (filters, dates, case), because `--demo` and the screenshots rely on it.
- Integration: `runtime::idle_delivers_a_new_mail_event_within_five_seconds` (`cargo xtask it`)
  appends a message to the Dovecot INBOX and requires a `HeadersSynced { new_mail: true }` within
  5 s; the poll interval is minutes, so only IDLE can satisfy it.
- `ui/search/` is GTK glue and, like `ui/widgets/`, is excluded from the coverage gate; its logic
  lives in `vm::search`. `cargo xtask smoke` / `--screenshots` captures `search-{light,dark}.png`.
