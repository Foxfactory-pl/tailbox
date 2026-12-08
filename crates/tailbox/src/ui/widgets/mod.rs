//! GTK widgets: thin glue between view-models and GTK. Excluded from the coverage gate.
//!
//! Rules: no business logic here. A widget reads a view-model and forwards user intents to the
//! [`Dispatcher`] as core `Action`s.

// GTK glue: signal handlers and template boilerplate trip several pedantic lints that would only
// add noise here, and this module is where the app is allowed to print (benchmark report).
#![allow(
    missing_debug_implementations,
    missing_docs,
    unreachable_pub,
    clippy::wildcard_imports,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

mod app;
pub mod compose_dialog;
#[cfg(feature = "webkit")]
mod html_view;
mod message_row;
pub mod prefs;
mod reader;
mod screenshots;
mod setup_dialog;
mod sidebar;
mod window;

pub use app::run;

use crate::backend::AccountSetupService;
use crate::store::Dispatcher;
use std::rc::Rc;
use std::sync::Arc;
use tailbox_core::Clock;
use tokio::runtime::Handle;

/// Everything widgets share. Cheap to clone.
#[derive(Clone)]
pub struct Ctx {
    pub dispatcher: Rc<Dispatcher>,
    pub clock: Arc<dyn Clock>,
    pub rt: Handle,
    pub setup: Arc<dyn AccountSetupService>,
    pub prefs: Arc<dyn crate::prefs_store::PrefsStore>,
}

/// Offset of the local time zone from UTC in seconds.
pub fn local_utc_offset() -> i32 {
    gtk4::glib::DateTime::now_local().ok().map_or(0, |d| {
        i32::try_from(d.utc_offset().as_seconds()).unwrap_or(0)
    })
}
