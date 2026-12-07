# 5. lettre for SMTP

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Tailbox must send mail over SMTP with TLS, password and XOAUTH2 authentication, from the tokio runtime.

## Considered Options

* `lettre` with the `tokio1` and rustls features

## Decision Outcome

Chosen option: "`lettre` (tokio1 + rustls)". It is the standard Rust SMTP client, supports the needed auth mechanisms and shares our TLS stack (ADR 0006). Messages are built by `mail-builder` (ADR 0007) and sent through an `SmtpPort`, so tests use `FakeSmtp`.

### Positive Consequences

* Mature, async, no OpenSSL.
* Behind a port, so it is swappable.

### Negative Consequences

* No rejected alternatives of note; if lettre's XOAUTH2 support proves insufficient we would add a thin adapter.
