# 14. Packaging: .deb primary, Flatpak optional

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Tailbox targets Ubuntu 24.04 LTS and newer first, and other distributions second. How do we ship?

## Considered Options

* `cargo-deb` as the primary package, plus an optional Flatpak manifest
* Snap

## Decision Outcome

Chosen option: "`cargo-deb` (primary) and a Flatpak manifest (optional)". The `.deb` is verified on clean Ubuntu 24.04 and 26.04 VMs; the Flatpak serves other distros and uses the secret portal through `oo7`. Both are delivered in M7 under `packaging/`, with AppStream metadata in `data/`.

### Positive Consequences

* Native install on the main target; Flatpak reaches everything else.

### Negative Consequences

* Two packaging paths to maintain.

## Pros and Cons of the Options

### Snap

* Bad, because confinement makes the Secret Service and external browser launch awkward.
