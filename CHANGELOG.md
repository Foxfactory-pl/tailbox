# Changelog

All notable changes to this project are documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Cargo workspace scaffold: `tailbox-core`, `tailbox-mime`, `tailbox-store`, `tailbox-auth`, `tailbox-sync`, the GTK4/libadwaita `tailbox` app crate (not a default member) and `xtask`.
- `cargo xtask` tasks: `ci`, `fmt`, `lint`, `test`, `coverage`, `deps`, `deny`, `doc`.
- Quality gates: clippy `-D warnings`, rustfmt, `cargo-deny`, `typos`, nextest slow-test timeout (50 ms), 90 % line-coverage gate.
- Documentation: design plan, architecture, testing guide, user guide and provider skeletons, contributing guide, security policy.
- Architecture decision records 0001 to 0014 (MADR format).
- GPL-3.0-or-later license.
- UI shell (M4): three-pane `AdwNavigationSplitView` window (sidebar, virtualized message list, reader) that collapses to one pane below 720 px, Blueprint templates, light/dark theming with the system accent color, empty states, undo toasts, `F5` / `Ctrl+Z` / arrow-key navigation.
- Account setup dialog: e-mail, detected server settings (editable), password or "Sign in with Google/Microsoft", connection test.
- `Backend` and `AccountSetupService` traits (the seam to the sync and auth crates) and an in-memory demo backend (`tailbox --demo`, `TAILBOX_DEMO=1`).
- `tailbox --bench-startup`, `cargo xtask bench-startup` and `cargo xtask smoke`; results in `docs/perf/m4.md`.

[Unreleased]: https://github.com/foxfactory/tailbox/commits/main
