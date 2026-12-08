//! The search box of the message list: GTK glue around [`vm::search`](crate::vm::search).
//!
//! The pure parts (debounce, result rows, highlighting) are in the view-model; this controller
//! only turns widget signals into `Action::Search` / `Action::ClearSearch` and arms one timer.

// GTK glue, like `widgets`: excluded from the coverage gate.
#![allow(missing_docs, missing_debug_implementations, unreachable_pub)]

use crate::ui::widgets::Ctx;
use crate::vm::search::Debouncer;
use gtk4::prelude::*;
use gtk4::{self as gtk, glib};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use tailbox_core::Action;

/// Debounces the search entry and dispatches searches.
pub struct SearchController {
    bar: gtk::SearchBar,
    entry: gtk::SearchEntry,
    ctx: Ctx,
    debouncer: RefCell<Debouncer>,
    timer: RefCell<Option<glib::SourceId>>,
}

impl SearchController {
    /// Wire `bar`, `entry` and the header `toggle` together.
    pub fn install(
        bar: &gtk::SearchBar,
        entry: &gtk::SearchEntry,
        toggle: &gtk::ToggleButton,
        ctx: Ctx,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            bar: bar.clone(),
            entry: entry.clone(),
            ctx,
            debouncer: RefCell::new(Debouncer::default()),
            timer: RefCell::new(None),
        });
        bar.connect_entry(entry);
        toggle
            .bind_property("active", bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();
        let weak = Rc::downgrade(&this);
        entry.connect_changed(move |e| {
            if let Some(c) = weak.upgrade() {
                c.on_changed(&e.text());
            }
        });
        let weak = Rc::downgrade(&this);
        bar.connect_search_mode_enabled_notify(move |b| {
            if let (Some(c), false) = (weak.upgrade(), b.is_search_mode()) {
                c.reset();
            }
        });
        this
    }

    /// Show the box and put the cursor in it (Ctrl+F, `/`).
    pub fn open(&self) {
        self.bar.set_search_mode(true);
        self.entry.grab_focus();
    }

    /// Hide the box and leave search mode.
    pub fn close(&self) {
        self.bar.set_search_mode(false);
        self.reset();
    }

    fn reset(&self) {
        self.cancel_timer();
        self.debouncer.borrow_mut().reset();
        if !self.entry.text().is_empty() {
            self.entry.set_text("");
        }
        self.ctx.dispatcher.dispatch(Action::ClearSearch);
    }

    fn cancel_timer(&self) {
        if let Some(id) = self.timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn on_changed(self: &Rc<Self>, text: &str) {
        let now = self.ctx.clock.now();
        let out = self.debouncer.borrow_mut().input(text, now);
        match out {
            Some(t) => {
                self.cancel_timer();
                self.dispatch(t);
            }
            None => self.arm(),
        }
    }

    fn arm(self: &Rc<Self>) {
        self.cancel_timer();
        let now = self.ctx.clock.now();
        let Some(ms) = self.debouncer.borrow().due_in_ms(now) else {
            return;
        };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            let Some(c) = weak.upgrade() else { return };
            c.timer.borrow_mut().take();
            let now = c.ctx.clock.now();
            let due = c.debouncer.borrow_mut().poll(now);
            match due {
                Some(t) => c.dispatch(t),
                None => c.arm(),
            }
        });
        *self.timer.borrow_mut() = Some(id);
    }

    fn dispatch(&self, text: String) {
        self.ctx.dispatcher.dispatch(if text.is_empty() {
            Action::ClearSearch
        } else {
            Action::Search(text)
        });
    }
}
