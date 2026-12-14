# Packaging

Tailbox ships as a `.deb` (primary, Ubuntu 24.04 and newer) and a Flatpak manifest (optional, other distributions). Decisions: DESIGN.md §3, ADR 014.

## Files

| Path | Purpose |
|---|---|
| `crates/tailbox/Cargo.toml` `[package.metadata.deb]` | cargo-deb: assets, `Depends`, `Recommends` |
| `data/pl.foxfactory.Tailbox.desktop` | desktop entry (validated with `desktop-file-validate`) |
| `data/pl.foxfactory.Tailbox.metainfo.xml` | AppStream (validated with `appstreamcli validate --no-net`); screenshots point at `docs/screenshots/` on the `main` branch of the GitHub repository |
| `data/icons/hicolor/<N>x<N>/apps/pl.foxfactory.Tailbox.png` | application icon, 16 to 512 px, rendered from `data/icons/tailbox-icon-source.png` by `data/icons/render-app-icon.sh` |
| `packaging/flatpak/` | Flatpak manifest and `generate-sources.sh` |
| `packaging/docker/build-deb.sh`, `test-install.sh` | build on Ubuntu 24.04, install-test on a clean image |
| `xtask/src/package.rs` | pure consistency checks (metainfo release = workspace version, manifest mentions the installed files) |

## `.deb`

Dependencies (local terminal): `sudo apt install appstream desktop-file-utils` and `cargo install cargo-deb --locked`.

```bash
cargo xtask package-check   # validate metainfo, desktop file and consistency (CI runs this)
cargo xtask package         # package-check + release build + target/debian/tailbox_<version>_amd64.deb
cargo xtask install         # package, then sudo apt install --reinstall -y the newest target/debian/tailbox_*.deb
cargo xtask uninstall       # sudo apt remove tailbox (user data in ~/.config and ~/.local/share stays)
```

`install` is for your own machine: it builds against the local glibc, so the package may not run on an older Ubuntu (see below). It uses `--reinstall` because the version usually stays the same between local builds, so a plain `apt install` would do nothing. Quit a running Tailbox and start it again afterwards.

`Depends` is `$auto` (from `dpkg-shlibdeps`) plus explicit minimums `libgtk-4-1 (>= 4.14)` and `libadwaita-1-0 (>= 1.5)`, and a Secret Service provider (`gnome-keyring | kwalletmanager | keepassxc`). `Recommends`: `xdg-desktop-portal`, `ca-certificates` (the TLS verifier uses the system store).

**Build on the oldest target.** A binary built on 26.04 links against glibc 2.43; one built on 24.04 (glibc 2.39) runs on both. Build the release package in a container, from the repository root in a local terminal (needs Docker and a host Rust toolchain, which is mounted read-only):

```bash
packaging/docker/build-deb.sh            # -> target/debian-ubuntu24.04/tailbox_0.1.0-1_amd64.deb
```

CI builds with `cargo xtask package` on `ubuntu-24.04` for the same reason.

### Install test results (2026-12-08)

`packaging/docker/test-install.sh IMAGE DEB` installs the `.deb` with `apt` in a clean container, then runs `tailbox --version`, `ldd` (no missing library), `tailbox --help`, checks that desktop file, metainfo and icon are installed, and starts the demo app on a virtual X server (`xvfb-run`, `GSK_RENDERER=cairo`, `--demo --bench-startup`). The same `.deb` (built in `ubuntu:24.04`) was used for both.

| Image | apt install | `--version` | libs resolve | headless launch (first populated list, RSS) |
|---|---|---|---|---|
| Ubuntu 24.04.5 LTS (glibc 2.39) | ok | `tailbox 0.1.0` | ok | 217 ms, 130.7 MB then 146.8 MB |
| Ubuntu 26.04.1 LTS (glibc 2.43) | ok | `tailbox 0.1.0` | ok | 141 ms, 144.2 MB then 160.3 MB |

Numbers are from containers under Xvfb with software rendering while the host was busy; they are a smoke result, not a benchmark (RSS includes Xvfb-side buffers and is higher than the 70 to 80 MB of `docs/perf`). Warnings seen and harmless: no accessibility bus in the container, no DRI3 on Xvfb. Not tested: a real VM with a desktop session, GNOME Keyring unlocking, sign-in to a real server.

## HTML view build

Every build includes the WebKit HTML view (it stays off until the user enables it in Preferences). Building needs `libwebkitgtk-6.0-dev`; the `.deb` depends on `libwebkitgtk-6.0-4`, and the Flatpak gets WebKitGTK from the GNOME runtime.

## Flatpak

Manifest: `packaging/flatpak/pl.foxfactory.Tailbox.yml` (GNOME runtime, Rust SDK extension, `blueprint-compiler` built as a module, offline crates). Sandbox permissions: network, Wayland/X11, DRI, notifications and the Secret Service.

```bash
sudo apt install flatpak-builder python3-aiohttp python3-tomlkit python3-yaml   # local terminal
flatpak install --user flathub org.gnome.Platform//49 org.gnome.Sdk//49 org.freedesktop.Sdk.Extension.rust-stable//49
packaging/flatpak/generate-sources.sh                                            # only after Cargo.lock changed; commit the result
flatpak-builder --user --install --force-clean build-dir packaging/flatpak/pl.foxfactory.Tailbox.yml
flatpak run pl.foxfactory.Tailbox --demo
```

### Status: not built here

`flatpak-builder` is not installed on the development machine, so **the Flatpak was not built and has never run**. What was checked: the manifest is valid YAML and `cargo xtask package-check` confirms it installs the desktop file, metainfo and icon. What remains unverified:

- `cargo-sources.json` is committed; `cargo xtask package-check` (run in CI) fails when it no longer covers every crate in `Cargo.lock`, and `generate-sources.sh` regenerates it with a commit-pinned, checksum-verified generator.
- The runtime version (`49`) and the `blueprint-compiler` tag (`v0.16.0`) were chosen without checking Flathub; bump to the current GNOME runtime.
- `cargo --offline fetch/build` against the generated sources, the `--device=dri` and Secret Service permissions, and OAuth through the sandbox.
- Flathub submission requirements (screenshots on a stable URL, release notes).
