//! In-memory fakes for every port in [`crate::ports`].
//!
//! Compiled for this crate's own tests and, for other crates, behind the Cargo feature
//! `test-fakes`. All fakes are deterministic, free of IO, threads and wall-clock time,
//! `Send + Sync`, constructed with `new()` (or `Default`) and cheap to `Clone`: clones
//! share the same state, so a test keeps one handle for assertions and hands another to
//! the code under test.
//!
//! Every fake except [`FakeClock`] has a [`Probe`]: failure injection (`fail_next`,
//! `fail_always`, `set_offline`, `clear_failures`) and call recording (`calls`,
//! `clear_calls`). A call that fails because of injection is *not* recorded, so
//! `calls().is_empty()` means "nothing reached the fake's backend".
//!
//! ```
//! use tailbox_core::testing::{FakeClock, FakeImap, FakeRepository};
//! use tailbox_core::{AccountId, Flags, MailRepository, PortError, Timestamp, Clock};
//!
//! let clock = FakeClock::new();
//! clock.advance(1_500);
//! assert_eq!(clock.now(), Timestamp::from_millis(1_500));
//!
//! let imap = FakeImap::new();
//! imap.add_mailbox("INBOX", Some(tailbox_core::MailboxRole::Inbox));
//! let uid = imap.add_message("INBOX", b"Subject: hi\r\n\r\nbody", Flags::SEEN);
//! assert_eq!(imap.uids("INBOX"), vec![uid]);
//! assert!(imap.commands().is_empty()); // setup helpers send no IMAP commands
//!
//! let repo = FakeRepository::new();
//! repo.fail_next(PortError::Storage("disk full".into()));
//! assert!(repo.mailboxes(&AccountId::new("a")).is_err());
//! assert!(repo.mailboxes(&AccountId::new("a")).unwrap().is_empty());
//! ```

#![allow(clippy::assert_is_empty)] // `is_empty()` reads better in the fakes' own tests

mod basic;
mod cache;
mod imap;
mod probe;
mod repo;
mod search_index;
mod smtp;

pub use basic::{FakeAuthProvider, FakeBrowserLauncher, FakeClock, FakeSecretStore};
pub use cache::FakeBodyCache;
pub use imap::FakeImap;
pub use probe::Probe;
pub use repo::FakeRepository;
pub use search_index::FakeSearchIndex;
pub use smtp::FakeSmtp;

pub(crate) use probe::lock;

/// Generates the failure-injection and call-recording methods that delegate to the
/// `probe` field of a fake.
macro_rules! probe_api {
    () => {
        /// Make one upcoming call fail with `err` (errors queue up, first in first out).
        pub fn fail_next(&self, err: $crate::PortError) {
            self.probe.fail_next(err);
        }
        /// Make every call fail with `err` until [`Self::clear_failures`].
        pub fn fail_always(&self, err: $crate::PortError) {
            self.probe.fail_always(err);
        }
        /// Simulate a lost connection (`true`) or restore it; offline calls fail with `PortError::Offline`.
        pub fn set_offline(&self, offline: bool) {
            self.probe.set_offline(offline);
        }
        /// Drop queued errors, the permanent error and the offline state.
        pub fn clear_failures(&self) {
            self.probe.clear_failures();
        }
        /// Calls that reached the fake so far, oldest first.
        pub fn calls(&self) -> Vec<String> {
            self.probe.calls()
        }
        /// Forget the recorded calls.
        pub fn clear_calls(&self) {
            self.probe.clear_calls();
        }
    };
}
pub(crate) use probe_api;
