//! GTK widgets: thin glue between view-models and GTK. Excluded from the coverage gate.
//!
//! Rules: no business logic here. A widget reads a view-model and forwards user intents to the
//! [`Dispatcher`](crate::store::Dispatcher) as core `Action`s.

#![allow(missing_debug_implementations, missing_docs, unreachable_pub)]

mod app;
mod message_row;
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
}

/// Offset of the local time zone from UTC in seconds.
pub fn local_utc_offset() -> i32 {
    gtk4::glib::DateTime::now_local().ok().map_or(0, |d| {
        i32::try_from(d.utc_offset().as_seconds()).unwrap_or(0)
    })
}
