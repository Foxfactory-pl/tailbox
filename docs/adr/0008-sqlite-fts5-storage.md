# 8. SQLite with FTS5 for storage and search

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

Tailbox caches headers and flags, queues operations and must search all mail (body included) with p95 of 20 ms or less at 100k messages. Bodies are fetched on demand, so the index should not store them twice.

## Considered Options

* `rusqlite` (bundled) with an FTS5 contentless-delete table
* `tantivy`

## Decision Outcome

Chosen option: "`rusqlite` (bundled) + FTS5 contentless". The table uses `content=''`, `contentless_delete=1` and the `unicode61 remove_diacritics 2` tokenizer, so Polish text matches with or without accents. Contentless-delete needs SQLite 3.43 or newer, hence the `bundled` feature (risk R7). The database runs in WAL mode with embedded migrations (`rusqlite_migration`), each tested on an in-memory database. `SearchIndex` is a trait, so `tantivy` can be swapped in later if ranking or speed falls short.

### Positive Consequences

* One storage engine, with transactions across headers, queue and index.
* In-memory databases make tests fast (about 1 ms each).
* Compact index; small binary.

### Negative Consequences

* FTS5 ranking is more basic than tantivy's.
* Bundled SQLite adds build time.

## Pros and Cons of the Options

### `tantivy`

* Good, because ranking is better.
* Bad, because it is a second storage engine with a bigger binary and no transactions shared with the header cache. Kept as a swap-in behind `SearchIndex`.
