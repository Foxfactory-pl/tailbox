//! `tailbox-core`: domain types, pure state reducer, ports and feature flags.
//!
//! This crate depends on no other internal crate (DESIGN.md §2.2) and performs no IO.
//! Map of the modules:
//!
//! - `types` (re-exported at the root): accounts, mailboxes, messages, flags, drafts.
//! - [`search`] / [`query`]: the [`SearchQuery`] model and the pure parser [`parse_query`].
//! - [`ports`]: traits implemented by adapters; fakes live in `testing` (feature `test-fakes`).
//! - [`ops`]: optimistic, undoable operations with their 5 s undo window.
//! - [`config`] / [`paths`]: TOML config model and XDG locations as plain values.
//! - [`state`]: `AppState`, `Action`, `Effect` and the pure `reduce` function.
//! - [`uidset`]: compaction of UID lists into IMAP sequence sets.
#![deny(missing_docs)]

pub mod config;
mod error;
mod features;
pub mod ops;
pub mod paths;
pub mod ports;
pub mod query;
pub mod search;
pub mod state;
#[cfg(any(test, feature = "test-fakes"))]
pub mod testing;
mod types;
pub mod uidset;

pub use error::{PortError, PortResult};
pub use features::FeatureFlags;
pub use ops::{OpId, OpKind, PendingOp, UNDO_WINDOW_MS};
pub use ports::{
    AuthProvider, BodyCache, BrowserLauncher, Capabilities, Clock, Credentials, Envelope, ImapPort,
    IndexCheckpoint, IndexDoc, MailRepository, MailboxChanges, MailboxStatus, OutboxItem,
    OutboxStore, RemoteHeader, RemoteMailbox, SearchIndex, Secret, SecretKey, SecretKind,
    SecretStore, SmtpPort,
};
pub use query::parse_query;
pub use search::{SearchQuery, Term};
pub use state::{Action, AppState, Effect, View, reduce};
pub use types::*;
