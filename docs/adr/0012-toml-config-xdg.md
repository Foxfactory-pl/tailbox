# 12. TOML configuration in XDG directories

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Accounts (without secrets), feature flags and UI preferences must persist in a form that is easy to test, back up and edit by hand.

## Considered Options

* TOML through `serde`, locations from the `directories` crate (XDG)
* GSettings

## Decision Outcome

Chosen option: "TOML + XDG". Config lives at `$XDG_CONFIG_HOME/tailbox/config.toml`, data at `$XDG_DATA_HOME/tailbox/`, cache at `$XDG_CACHE_HOME/tailbox/`. The config model is defined in `tailbox-core`; file access goes through a port.

### Positive Consequences

* Human-readable, diffable, trivial to test, portable to Flatpak.

### Negative Consequences

* No desktop-wide settings tooling (dconf-editor) integration.

## Pros and Cons of the Options

### GSettings

* Bad, because it needs a compiled schema and is harder to test and back up.
