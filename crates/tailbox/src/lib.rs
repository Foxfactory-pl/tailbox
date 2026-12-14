//! Tailbox application library: the pieces of the GTK app that can be tested without a display.
//!
//! - [`store`]: [`Store`] owns the core `AppState`, runs `reduce()` and notifies observers.
//! - [`backend`]: the [`Backend`] trait (effects down, events up) and [`AccountSetupService`].
//! - [`runner`]: forwards effects to the backend on the tokio thread and events back.
//! - [`runtime`]: the background tokio runtime.
//! - [`live`]: the real backend over `tailbox-sync` and `tailbox-auth` (the default).
//! - [`config`]: `config.toml` (accounts, login names, feature flags, UI preferences).
//! - [`demo`]: an in-memory backend with fake accounts (`--demo`, `TAILBOX_DEMO=1`).
//! - [`ephemeral`]: temp-dir storage and an in-memory keyring for `--ephemeral`.
//! - [`motion`]: pure animation models (DESIGN.md §2.8), tested with a fake clock.
//! - [`vm`]: pure view-models mapping a [`Snapshot`] to display data.
//! - [`ui`]: GTK widgets; thin glue only, excluded from the coverage gate.
#![deny(missing_docs)]
#![cfg_attr(test, allow(clippy::assert_is_empty))]

pub mod backend;
pub mod bench;
pub mod clock;
pub mod config;
pub mod demo;
pub mod drafts;
pub mod ephemeral;
pub mod fsutil;
pub mod live;
pub mod motion;
pub mod options;
pub mod prefs_store;
pub mod runner;
pub mod runtime;
pub mod store;
pub mod ui;
pub mod vm;

#[cfg(test)]
mod testutil;

pub use backend::{AccountSetupService, Backend, BackendEvent, FolderInfo};
pub use store::{Snapshot, Store};
