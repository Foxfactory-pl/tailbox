//! In-memory fakes for this crate's own ports, for this crate's tests and (behind the
//! Cargo feature `test-fakes`) for other crates' tests, such as the GTK app's account
//! setup view-models.
//!
//! Like the fakes in `tailbox_core::testing`, they are deterministic, need no network,
//! and clones share state. Failure injection uses [`tailbox_core::testing::Probe`].

mod http;
mod probe;

pub use http::{FakeHttp, RecordedRequest};
pub use probe::FakeServerProbe;
