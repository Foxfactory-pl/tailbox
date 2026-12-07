# 6. rustls with the platform verifier

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

All IMAP, SMTP and OAuth traffic must use TLS validated against the system certificate store. Which TLS stack?

## Considered Options

* `rustls` with `rustls-platform-verifier`
* OpenSSL

## Decision Outcome

Chosen option: "`rustls` + `rustls-platform-verifier`" (system CA store). Implicit TLS on 993/465 or STARTTLS when configured; plaintext is refused.

### Positive Consequences

* Memory-safe TLS, no extra system library, smaller CVE surface.
* Honors certificates the user installed in the system store.

### Negative Consequences

* Some very old servers with legacy TLS are not supported (acceptable).

## Pros and Cons of the Options

### OpenSSL

* Good, because it is ubiquitous.
* Bad, because it is an extra system dependency and a larger CVE surface.
