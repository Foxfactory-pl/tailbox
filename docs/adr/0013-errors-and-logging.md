# 13. Errors and logging

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

We need consistent error handling across library crates and the binary, and logging that can never leak credentials or tokens.

## Considered Options

* `thiserror` in libraries, `anyhow` only in the binary, `tracing` with redacting fields

## Decision Outcome

Chosen option: "`thiserror` in libraries, `anyhow` only in the binary; `tracing` with secret-redacting fields". Library errors are typed enums so the reducer and tests can match on them; secrets are wrapped in `Redacted<T>`, whose `Debug`/`Display` print a placeholder.

### Positive Consequences

* Typed, testable errors; structured logs; secrets cannot leak by accident through formatting.

### Negative Consequences

* Some boilerplate for error enums.
