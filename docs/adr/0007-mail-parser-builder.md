# 7. mail-parser and mail-builder for MIME

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Real-world mail is often broken (bad charsets, odd multipart nesting). We need fast, tolerant parsing and correct message building (including `format=flowed`).

## Considered Options

* `mail-parser` and `mail-builder` (Stalwart)
* `mailparse`

## Decision Outcome

Chosen option: "`mail-parser` + `mail-builder`". Parsing is dependency-free, fast and handles broken mail and charsets. Both live in `tailbox-mime`, tested with a golden `.eml` corpus, `insta` snapshots and a `proptest` build-parse round trip.

### Positive Consequences

* Tolerant of broken mail; parser and builder come from one maintainer and fit together.

### Negative Consequences

* Smaller community than some alternatives.

## Pros and Cons of the Options

### `mailparse`

* Bad, because it is slower and less tolerant of broken mail.
