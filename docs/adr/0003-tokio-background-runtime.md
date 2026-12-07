# 3. tokio on a background thread

* Status: accepted
* Date: 2026-12-07

## Context and Problem Statement

GTK owns the main thread and the GLib main loop. The IMAP and SMTP libraries are async. Which executor drives them, and how does it talk to the UI?

## Considered Options

* One tokio multi-thread runtime on a background thread, with `async-channel` to the GLib main loop
* GLib executor only

## Decision Outcome

Chosen option: "tokio on a background thread". `Effect`s go down and `Event`s come back up through `async-channel`, where they become `Action`s on the main thread. No GTK objects or `Rc` values cross threads.

### Positive Consequences

* `async-imap` and `lettre` work as designed.
* `tokio::time` with `start_paused = true` gives virtual time for backoff, IDLE and undo-window tests.
* The UI thread is never blocked by network IO.

### Negative Consequences

* Two event loops to reason about; the channel boundary must stay narrow.

## Pros and Cons of the Options

### GLib executor only

* Good, because there is only one loop.
* Bad, because async-imap and lettre expect tokio and would need compatibility shims.
