# 9. oo7 for secrets

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Passwords and OAuth refresh tokens must be stored in the system keyring, never in config or logs, including when running under Flatpak.

## Considered Options

* `oo7`
* `secret-service` crate
* `keyring` crate

## Decision Outcome

Chosen option: "`oo7`" (pure Rust), which talks to the Secret Service (GNOME Keyring) and also to the Flatpak secret portal. It sits behind the `SecretStore` trait with an in-memory fake for tests.

### Positive Consequences

* Works natively and in Flatpak; no C dependency.

### Negative Consequences

* Younger than some alternatives.

## Pros and Cons of the Options

### `secret-service`

* Bad, because it has no portal support.

### `keyring`

* Bad, because it targets the lowest common denominator across platforms.
