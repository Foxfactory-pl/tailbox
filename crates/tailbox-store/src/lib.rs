//! `tailbox-store`: SQLite persistence for Tailbox (DESIGN.md §2.4, ADR 0008).
//!
//! - [`Store`] owns one SQLite database (WAL mode, embedded migrations) and implements
//!   the core ports [`MailRepository`](tailbox_core::MailRepository) (header cache, sync
//!   checkpoints, operation queue) and [`SearchIndex`](tailbox_core::SearchIndex) (FTS5
//!   contentless-delete index with the `unicode61 remove_diacritics 2` tokenizer).
//! - `Store` also implements [`OutboxStore`](tailbox_core::OutboxStore): unsent mail survives
//!   a restart.
//! - [`BodyCacheDir`] implements [`BodyCache`](tailbox_core::BodyCache): raw messages in
//!   a sharded directory, LRU-capped, with its own small SQLite index file.
//!
//! Every database and cache file is created with `0600` permissions (DESIGN.md §6).
//! All errors surface as [`PortError::Storage`](tailbox_core::PortError::Storage) through
//! the ports; opening returns a [`StoreError`].
//!
//! ```
//! use tailbox_core::{AccountId, Mailbox, MailboxRole, MailRepository};
//! use tailbox_store::Store;
//!
//! let store = Store::open_in_memory()?;
//! let acc = AccountId::new("a");
//! store.upsert_mailboxes(&[Mailbox::new(acc.clone(), "INBOX", MailboxRole::Inbox)])?;
//! assert_eq!(store.mailboxes(&acc)?.len(), 1);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
#![deny(missing_docs)]

mod body_cache;
mod db;
mod error;
mod outbox;
mod repo;
mod search;

pub use body_cache::{BodyCacheDir, DEFAULT_BODY_CACHE_CAP};
pub use db::Store;
pub use error::StoreError;
pub use search::{RANK_CANDIDATES, fts_match_expression};
