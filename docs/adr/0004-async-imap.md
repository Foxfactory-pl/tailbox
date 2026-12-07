# 4. async-imap for IMAP

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Tailbox needs an IMAP client supporting IDLE, MOVE, UIDPLUS, SPECIAL-USE and ideally CONDSTORE/QRESYNC, usable from tokio without blocking threads.

## Considered Options

* `async-imap`, extended by us where needed
* `imap` (synchronous)
* Writing our own IMAP client

## Decision Outcome

Chosen option: "`async-imap`" (maintained by chatmail / Delta Chat), with our own CONDSTORE/QRESYNC extensions through raw commands and a parser extension where the crate lacks them (risk R4). The port in `tailbox-core` hides the crate, so it stays replaceable. If `VANISHED` handling is missing, we fall back to a UID-set diff.

### Positive Consequences

* Async and actively maintained; proven in a large deployed client.
* Port boundary makes protocol tests possible against scripted byte transcripts.

### Negative Consequences

* We carry some extension code ourselves.

## Pros and Cons of the Options

### `imap` (sync)

* Good, because it is simple.
* Bad, because it blocks threads, one per connection.

### Writing our own

* Bad, because the scope is too large for v1.
