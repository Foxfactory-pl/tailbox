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
| `auth` | fake token endpoint (in-process `hyper` on an ephemeral port in a few tests only), fake `SecretStore`, fake clock | |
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

- `crates/tailbox/`: GTK glue (widgets, window, effect-runner wiring). View-models and motion models should live in testable modules, but the crate as a whole is excluded from the gate.
- `xtask/src/main.rs`: the task runner entry point.

The pattern is `COVERAGE_EXCLUDE` in `xtask/src/main.rs`. Adding to this list needs a justification in the PR. If logic is hiding in an excluded file, move it into a library crate and test it.

## M1 specifics

- `tailbox-mime`: corpus of synthetic `.eml` files in `crates/tailbox-mime/tests/corpus/` (a test fails below 30 files, and when a file is not listed). Snapshots are in `tests/snapshots/`; review changes with `cargo insta review`. Proptests use small case counts (16 to 32) to stay under 50 ms.
- `tailbox-store`: unit tests use in-memory databases or temp dirs. The 100k-message search benchmark is `cargo xtask bench` (about a minute, not part of `ci`); results are recorded in `docs/perf/m1.md`.
- Keep property tests cheap: set `ProptestConfig::with_cases(16..64)` and avoid materialising large collections.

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
