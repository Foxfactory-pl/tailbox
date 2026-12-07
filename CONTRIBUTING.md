# Contributing to Tailbox

Thanks for helping. Read [docs/DESIGN.md](docs/DESIGN.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first.

## Setup

In a local terminal on Ubuntu 24.04 or newer:

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler   # only needed for the GTK app crate
rustup toolchain install stable                                     # Rust 1.85 or newer
cargo install cargo-nextest cargo-llvm-cov cargo-deny typos-cli
```

The GTK crate `tailbox` is not a default workspace member, so `cargo test` works without GTK packages. Use `cargo build -p tailbox` / `cargo run -p tailbox` for the app.

## Workflow

1. Branch from `main`.
2. Make a small, focused change with tests.
3. Run `cargo xtask ci` from the repository root (fmt, clippy `-D warnings`, nextest, coverage gate, cargo-deny, docs, typos). It must pass.
4. Update docs (ARCHITECTURE, TESTING, USER_GUIDE, CHANGELOG) when behaviour changes.
5. Open a pull request.

## Commit style

Imperative, present-tense subject of 72 characters or less, optional body explaining why. Conventional prefixes are welcome (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `chore:`). One logical change per commit.

## Testability rules

These keep the unit suite under 5 s (every test under 50 ms) and coverage at 90 % or more:

- No `SystemTime::now()` or `Instant::now()` outside the `Clock` port.
- No `tokio::time::sleep` outside `tailbox_core::time`.
- No direct `std::fs` in logic; go through a port. Tests use temp dirs at most.
- No network and no real sleeps in unit tests; use fakes and paused tokio time.
- Every port has a fake in `tailbox-core::testing`, behind the Cargo feature `test-fakes`.

See [docs/TESTING.md](docs/TESTING.md).

## Thin-UI rule

Widgets in `crates/tailbox` contain no business logic. They bind to view-model properties and forward intents as `Action`s. Logic belongs in `tailbox-core` (reducer, view-model mapping, motion models) where it can be tested without a display. GTK glue is excluded from coverage and must stay small.

## Dependency rule

- `tailbox-core` depends on no other internal crate.
- `tailbox-mime`, `tailbox-store`, `tailbox-auth` depend only on `tailbox-core`.
- `tailbox-sync` depends on `tailbox-core` and `tailbox-mime`, and uses storage only through core traits.
- `tailbox` wires everything together.

CI checks this with `cargo-deny` and an xtask check. New third-party dependencies must pass `cargo deny check` (licenses, advisories, duplicates).

## Documentation

`#![deny(missing_docs)]` is on in every library crate. Public items need rustdoc, with doc-tests for public APIs. `cargo doc` runs in CI.

## Architecture decisions (ADRs)

Significant, hard-to-reverse decisions are recorded in [docs/adr/](docs/adr/README.md) using the MADR template. To change one, add a new ADR numbered next in sequence that supersedes the old one, and set the old one's status to `superseded by NNNN`. Do not rewrite accepted ADRs, except to fix typos.

## License

By contributing you agree that your work is licensed under GPL-3.0-or-later.
