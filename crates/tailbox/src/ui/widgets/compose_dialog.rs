//! The compose dialog, driven by `ComposeModel`.

use crate::store::Dispatcher;
use crate::vm::compose::ComposeCommand;
use gtk4::prelude::*;
use gtk4::{self as gtk};
use std::rc::Rc;

/// Open a compose dialog on `window` for `cmd`.
pub fn present(
    _window: &impl IsA<gtk::Widget>,
    _dispatcher: &Rc<Dispatcher>,
    _cmd: ComposeCommand,
) {
}
