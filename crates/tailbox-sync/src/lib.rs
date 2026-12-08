//! `tailbox-sync`: per-account actors, the sync engine, the operation queue and the IMAP/SMTP
//! adapters (DESIGN.md §2.5). See `docs/ARCHITECTURE.md`, section "Sync engine".
//!
//! Map of the modules:
//!
//! - [`runtime`]: [`SyncRuntime`] / [`SyncHandle`], the entry point for the app's effect runner:
//!   it accepts core [`Effect`](tailbox_core::Effect)s and emits core
//!   [`Action`](tailbox_core::Action)s.
//! - [`actor`]: one [`AccountActor`](actor::AccountActor) per account (connections, reconnect,
//!   IDLE).
//! - [`engine`]: [`SyncEngine`](engine::SyncEngine): folder, header and flag sync, the initial
//!   full index, body fetches.
//! - [`ops`]: the pending-operation queue with its undo window and the executor.
//! - [`send`]: sending, `APPEND` to Sent, outbox replay.
//! - [`imap`] / [`smtp`]: protocol adapters (`async-imap`, `lettre`, rustls).
//! - [`connect`], [`outbox`]: ports owned by this crate; [`roles`]: folder role heuristics.
//! - [`context`], [`settings`], [`backoff`], [`time`]: shared plumbing.
//! - `testing` (feature `test-fakes`): fakes for this crate's ports and a test environment.
#![deny(missing_docs)]

pub mod actor;
pub mod backoff;
pub mod connect;
pub mod context;
pub mod engine;
pub mod imap;
pub mod ops;
pub mod outbox;
pub mod roles;
pub mod runtime;
pub mod send;
pub mod settings;
pub mod smtp;
#[cfg(any(test, feature = "test-fakes"))]
pub mod testing;
pub mod time;

pub use runtime::{SyncHandle, SyncRuntime};
