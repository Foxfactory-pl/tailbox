//! The compose dialog: an `AdwDialog` bound to [`ComposeModel`].
//!
//! Layout: a header bar with the attach and Send buttons, a boxed list (From picker when there
//! are several accounts, To/Cc/Bcc with chips under each field, Subject), the plain-text body and
//! the attachment chips. `AdwDialog` floats on wide windows and turns into a bottom sheet that
//! fills the pane on narrow ones, so no extra breakpoint is needed.
//!
//! Everything that decides something lives in [`ComposeModel`] (validation, autosave, send state
//! machine) and `crate::drafts`; this file only moves values between widgets and the model.
//!
//! Lifetime: the private `Inner` state is kept alive by a registry while its dialog is open and while a sent
//! message is still being followed (outbox → toast, failure alert). All signal handlers hold
//! weak references, so nothing leaks once both are over.

use super::local_utc_offset;
use crate::clock::SystemClock;
use crate::drafts::{DraftStore, FsDraftFiles, MAX_AGE_MS, NoDraftFiles, apply_effect};
use crate::store::{Dispatcher, Snapshot};
use crate::vm::compose::{
    AddAttachment, CloseDecision, ComposeCommand, ComposeEffect, ComposeModel, DraftTarget,
    Recipient, SendState,
};
use crate::vm::compose_open::open_model;
use gtk4::prelude::*;
use gtk4::{self as gtk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use tailbox_core::Clock;
use tailbox_core::state::Connectivity;

thread_local! {
    static DRAFTS_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static LIVE: RefCell<Vec<Rc<Inner>>> = const { RefCell::new(Vec::new()) };
}

/// Where local draft copies go (the app sets this at start-up; demo mode uses a temp dir so a
/// demo never writes into the user's data directory).
pub fn set_drafts_dir(dir: PathBuf) {
    DRAFTS_DIR.with(|d| *d.borrow_mut() = Some(dir));
}

fn drafts_store() -> DraftStore {
    let dir = DRAFTS_DIR
        .with(|d| d.borrow().clone())
        .or_else(|| tailbox_core::paths::Paths::from_xdg().map(|p| p.data_dir.join("drafts")));
    // Never fall back to a shared directory such as /tmp: without a data directory the local
    // copy fails (and is logged) instead.
    match dir {
        Some(dir) => DraftStore::new(std::sync::Arc::new(FsDraftFiles::new(dir))),
        None => DraftStore::new(std::sync::Arc::new(NoDraftFiles)),
    }
}

/// Open a compose dialog on `window` for `cmd`: `New` (Ctrl+N), `Reply` (Ctrl+R), `ReplyAll`
/// (Ctrl+Shift+R) or `Forward` (Ctrl+L). Replies and forwards work on the message in the reader;
/// when there is none (or no account) a toast says so instead.
pub fn present(window: &impl IsA<gtk::Widget>, dispatcher: &Rc<Dispatcher>, cmd: ComposeCommand) {
    let window: gtk::Widget = window.as_ref().clone();
    let offset = local_utc_offset();
    match dispatcher.with_snapshot(|s| open_model(cmd, &s.app, offset)) {
        Err(blocked) => {
            show_toast(&window, blocked.message(), None);
        }
        Ok(model) => {
            let inner = Inner::build(&window, dispatcher, model);
            LIVE.with(|l| l.borrow_mut().push(inner.clone()));
            inner.dialog.present(Some(&window));
            inner.focus_start();
        }
    }
}

/// Chips under a field: one per entry, invalid ones flagged.
struct Field {
    row: adw::EntryRow,
    chips_row: gtk::ListBoxRow,
    chips: gtk::FlowBox,
}

impl Field {
    fn new(title: &str) -> Self {
        let row = adw::EntryRow::builder().title(title).build();
        row.set_input_purpose(gtk::InputPurpose::Email);
        let chips = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(30)
            .column_spacing(6)
            .row_spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(2)
            .margin_bottom(8)
            .homogeneous(false)
            .build();
        let chips_row = gtk::ListBoxRow::builder()
            .child(&chips)
            .activatable(false)
            .selectable(false)
            .visible(false)
            .build();
        Self {
            row,
            chips_row,
            chips,
        }
    }

    fn show_recipients(&self, list: &[Recipient]) {
        while let Some(c) = self.chips.first_child() {
            self.chips.remove(&c);
        }
        for r in list {
            let (text, tip, invalid) = match r {
                Recipient::Valid(a) => (
                    a.name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| a.email.clone()),
                    a.email.clone(),
                    false,
                ),
                Recipient::Invalid(t) => (t.clone(), "Not a valid address".to_owned(), true),
            };
            let label = gtk::Label::builder()
                .label(text)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(32)
                .tooltip_text(tip)
                .css_classes(["compose-chip"])
                .build();
            if invalid {
                label.add_css_class("invalid");
            }
            self.chips.insert(&label, -1);
        }
        self.chips_row.set_visible(!list.is_empty());
        if list.iter().any(|r| r.address().is_none()) {
            self.row.add_css_class("error");
        } else {
            self.row.remove_css_class("error");
        }
    }
}

struct Inner {
    dispatcher: Rc<Dispatcher>,
    window: glib::WeakRef<gtk::Widget>,
    store: DraftStore,
    key: String,
    model: RefCell<ComposeModel>,
    effects: async_channel::Sender<ComposeEffect>,
    dialog: adw::Dialog,
    from_row: adw::ComboRow,
    to: Field,
    cc: Field,
    bcc: Field,
    cc_button: gtk::Button,
    bcc_button: gtk::Button,
    subject: adw::EntryRow,
    body: gtk::TextBuffer,
    body_view: gtk::TextView,
    attachments: gtk::FlowBox,
    warnings: gtk::Label,
    send_button: gtk::Button,
    /// The dialog is on screen (stops the autosave timer once closed).
    open: Cell<bool>,
    last_state: RefCell<SendState>,
    toast: RefCell<Option<adw::Toast>>,
}

impl Inner {
    fn build(window: &gtk::Widget, dispatcher: &Rc<Dispatcher>, model: ComposeModel) -> Rc<Self> {
        let now = SystemClock.now();
        let key = format!("compose-{}", now.as_millis());
        let store = drafts_store();
        {
            let store = store.clone();
            glib::spawn_future_local(async move {
                let _ = gio::spawn_blocking(move || store.prune(now, MAX_AGE_MS)).await;
            });
        }

        let dialog = adw::Dialog::builder()
            .title(model.title())
            .content_width(720)
            .content_height(680)
            .can_close(false)
            .build();
        let from_row = adw::ComboRow::builder().title("From").build();
        let to = Field::new("To");
        let cc = Field::new("Cc");
        let bcc = Field::new("Bcc");
        let subject = adw::EntryRow::builder().title("Subject").build();
        let body_view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(10)
            .bottom_margin(10)
            .left_margin(12)
            .right_margin(12)
            .build();
        body_view.set_widget_name("compose-body");
        let attachments = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .column_spacing(6)
            .row_spacing(6)
            .homogeneous(false)
            .visible(false)
            .build();
        let warnings = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .visible(false)
            .build();
        let send_button = gtk::Button::builder()
            .label("Send")
            .css_classes(["suggested-action"])
            .build();
        let cc_button = gtk::Button::builder()
            .label("Cc")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Add Cc recipients")
            .build();
        let bcc_button = gtk::Button::builder()
            .label("Bcc")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Add Bcc recipients")
            .build();
        let (tx, rx) = async_channel::unbounded();

        let inner = Rc::new(Self {
            dispatcher: dispatcher.clone(),
            window: window.downgrade(),
            store,
            key,
            effects: tx,
            dialog,
            from_row,
            to,
            cc,
            bcc,
            cc_button,
            bcc_button,
            subject,
            body: body_view.buffer(),
            body_view,
            attachments,
            warnings,
            send_button,
            open: Cell::new(true),
            last_state: RefCell::new(SendState::Editing),
            toast: RefCell::new(None),
            model: RefCell::new(model),
        });
        inner.layout();
        inner.fill();
        inner.connect();
        inner.refresh();
        inner.spawn_effect_worker(rx);
        inner
    }

    fn weak(self: &Rc<Self>) -> Weak<Self> {
        Rc::downgrade(self)
    }

    // ---- construction ---------------------------------------------------------------------

    fn layout(&self) {
        let attach = gtk::Button::builder()
            .icon_name("mail-attachment-symbolic")
            .tooltip_text("Attach files")
            .build();
        attach.set_action_name(Some("compose.attach"));
        let header = adw::HeaderBar::new();
        header.pack_start(&attach);
        header.pack_end(&self.send_button);

        let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        suffix.append(&self.cc_button);
        suffix.append(&self.bcc_button);
        self.to.row.add_suffix(&suffix);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&self.from_row);
        for f in [&self.to, &self.cc, &self.bcc] {
            list.append(&f.row);
            list.append(&f.chips_row);
        }
        list.append(&self.subject);

        let body_scroll = gtk::ScrolledWindow::builder()
            .child(&self.body_view)
            .min_content_height(240)
            .vexpand(true)
            .css_classes(["card", "compose-body"])
            .build();

        let page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        page.append(&list);
        page.append(&body_scroll);
        page.append(&self.attachments);
        page.append(&self.warnings);

        let scroller = gtk::ScrolledWindow::builder()
            .child(&page)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&scroller));
        self.dialog.set_child(Some(&view));
    }

    /// Put the model's values into the widgets (before any handler is connected).
    fn fill(&self) {
        let m = self.model.borrow();
        let labels: Vec<String> = m
            .accounts()
            .iter()
            .map(|a| {
                if a.display_name.is_empty() {
                    a.email.clone()
                } else {
                    format!("{} <{}>", a.display_name, a.email)
                }
            })
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.from_row.set_model(Some(&gtk::StringList::new(&refs)));
        self.from_row
            .set_selected(u32::try_from(m.from_index()).unwrap_or(0));
        self.from_row.set_visible(m.shows_from_picker());
        self.to.row.set_text(m.to_text());
        self.cc.row.set_text(m.cc_text());
        self.bcc.row.set_text(m.bcc_text());
        self.subject.set_text(m.subject());
        self.body.set_text(m.body());
        let offset = m.body()[..m.cursor_hint().min(m.body().len())]
            .chars()
            .count();
        let iter = self.body.iter_at_offset(i32::try_from(offset).unwrap_or(0));
        self.body.place_cursor(&iter);
    }

    fn connect(self: &Rc<Self>) {
        let w = self.weak();
        let on = |f: fn(&Rc<Self>, String)| {
            let w = w.clone();
            move |row: &adw::EntryRow| {
                if let Some(this) = w.upgrade() {
                    f(&this, row.text().into());
                    this.refresh();
                }
            }
        };
        self.to
            .row
            .connect_changed(on(|t, s| t.model.borrow_mut().set_to(s)));
        self.cc
            .row
            .connect_changed(on(|t, s| t.model.borrow_mut().set_cc(s)));
        self.bcc
            .row
            .connect_changed(on(|t, s| t.model.borrow_mut().set_bcc(s)));
        self.subject
            .connect_changed(on(|t, s| t.model.borrow_mut().set_subject(s)));

        let ww = w.clone();
        self.body.connect_changed(move |b| {
            if let Some(this) = ww.upgrade() {
                let text = b.text(&b.start_iter(), &b.end_iter(), false);
                this.model.borrow_mut().set_body(text);
                this.refresh();
            }
        });
        let ww = w.clone();
        self.from_row.connect_selected_notify(move |r| {
            if let Some(this) = ww.upgrade() {
                this.model.borrow_mut().set_from(r.selected() as usize);
                this.refresh();
            }
        });
        let ww = w.clone();
        self.cc_button.connect_clicked(move |_| {
            if let Some(this) = ww.upgrade() {
                this.model.borrow_mut().reveal_cc();
                this.refresh();
                this.cc.row.grab_focus();
            }
        });
        let ww = w.clone();
        self.bcc_button.connect_clicked(move |_| {
            if let Some(this) = ww.upgrade() {
                this.model.borrow_mut().reveal_bcc();
                this.refresh();
                this.bcc.row.grab_focus();
            }
        });
        let ww = w.clone();
        self.send_button.connect_clicked(move |_| {
            if let Some(this) = ww.upgrade() {
                this.send();
            }
        });

        // Actions of the dialog: attach.
        let group = gio::SimpleActionGroup::new();
        let attach = gio::SimpleAction::new("attach", None);
        let ww = w.clone();
        attach.connect_activate(move |_, _| {
            if let Some(this) = ww.upgrade() {
                this.pick_files();
            }
        });
        group.add_action(&attach);
        self.dialog.insert_action_group("compose", Some(&group));

        // Ctrl+Enter sends, even from inside the body text view.
        let ctrl = gtk::ShortcutController::new();
        ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let ww = w.clone();
        let action = gtk::CallbackAction::new(move |_, _| {
            if let Some(this) = ww.upgrade() {
                this.send();
            }
            glib::Propagation::Stop
        });
        if let Some(trigger) =
            gtk::ShortcutTrigger::parse_string("<Control>Return|<Control>KP_Enter")
        {
            ctrl.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action)));
        }
        self.dialog.add_controller(ctrl);

        let ww = w.clone();
        self.dialog.connect_close_attempt(move |_| {
            if let Some(this) = ww.upgrade() {
                this.request_close();
            }
        });
        let ww = w.clone();
        self.dialog.connect_closed(move |_| {
            if let Some(this) = ww.upgrade() {
                this.open.set(false);
                this.release_if_done();
            }
        });

        // Autosave: one tick per second feeds the model's 3 s rule.
        let ww = w.clone();
        glib::timeout_add_seconds_local(1, move || {
            let Some(this) = ww.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !this.open.get() {
                return glib::ControlFlow::Break;
            }
            let effect = this.model.borrow_mut().tick(SystemClock.now());
            this.run_effects(effect.into_iter().collect());
            glib::ControlFlow::Continue
        });

        // Follow the outbox once the message is sent. The observer gets the snapshot as an
        // argument (the store is borrowed while observers run, so it must not be queried).
        let ww = w;
        self.dispatcher.subscribe(move |snap: &Snapshot| {
            if let Some(this) = ww.upgrade() {
                this.follow_outbox(snap);
            }
        });
    }

    /// Run [`ComposeEffect`]s in order on a worker thread (building and writing `.eml` files
    /// with attachments must not block the UI); backend effects go to the runner.
    fn spawn_effect_worker(&self, rx: async_channel::Receiver<ComposeEffect>) {
        let store = self.store.clone();
        let key = self.key.clone();
        let dispatcher = self.dispatcher.clone();
        let window = self.window.clone();
        glib::spawn_future_local(async move {
            // The dialog is gone by the time a save on close finishes, so the result is shown
            // on the main window.
            let tell = |text: &str| {
                if let Some(win) = window.upgrade() {
                    show_toast(&win, text, None);
                }
            };
            while let Ok(effect) = rx.recv().await {
                let (store, key) = (store.clone(), key.clone());
                let now = SystemClock.now();
                // Only a save on close is announced; autosaves stay quiet unless they fail.
                let announce = matches!(
                    &effect,
                    ComposeEffect::SaveDraft {
                        target: DraftTarget::DraftsFolder,
                        ..
                    }
                );
                let done =
                    gio::spawn_blocking(move || apply_effect(&store, &key, effect, now)).await;
                match done {
                    Ok(Ok(backend)) => {
                        if let Some(backend) = backend {
                            dispatcher.emit(backend);
                        }
                        if announce {
                            tell("Draft saved");
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "draft not saved");
                        tell(&format!("Could not save the draft: {e}"));
                    }
                    Err(_) => {
                        tracing::warn!("draft worker panicked");
                        tell("Could not save the draft");
                    }
                }
            }
        });
    }

    fn run_effects(&self, effects: Vec<ComposeEffect>) {
        for e in effects {
            let _ = self.effects.try_send(e);
        }
    }

    // ---- rendering ------------------------------------------------------------------------

    fn refresh(&self) {
        let m = self.model.borrow();
        self.to.show_recipients(&m.to_recipients());
        self.cc.show_recipients(&m.cc_recipients());
        self.bcc.show_recipients(&m.bcc_recipients());
        self.cc.row.set_visible(m.cc_visible());
        self.bcc.row.set_visible(m.bcc_visible());
        self.cc_button.set_visible(!m.cc_visible());
        self.bcc_button.set_visible(!m.bcc_visible());
        self.dialog.set_title(&m.title());
        let blockers = m.blockers();
        self.send_button.set_sensitive(blockers.is_empty());
        let tip = if blockers.is_empty() {
            "Send (Ctrl+Enter)".to_owned()
        } else {
            blockers
                .iter()
                .map(|b| b.message())
                .collect::<Vec<_>>()
                .join("\n")
        };
        self.send_button.set_tooltip_text(Some(&tip));
        let warnings: Vec<String> = m.warnings().iter().map(|w| w.message()).collect();
        self.warnings.set_visible(!warnings.is_empty());
        self.warnings.set_text(&warnings.join(" · "));
    }

    fn render_attachments(self: &Rc<Self>) {
        while let Some(c) = self.attachments.first_child() {
            self.attachments.remove(&c);
        }
        let m = self.model.borrow();
        for (i, a) in m.attachments().iter().enumerate() {
            let chip = gtk::Box::builder()
                .spacing(6)
                .css_classes(["compose-attachment"])
                .build();
            chip.append(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
            chip.append(
                &gtk::Label::builder()
                    .label(format!("{} ({})", a.name, a.size_text()))
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .max_width_chars(36)
                    .build(),
            );
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .css_classes(["flat", "circular"])
                .tooltip_text(format!("Remove {}", a.name))
                .build();
            let w = self.weak();
            remove.connect_clicked(move |_| {
                if let Some(this) = w.upgrade() {
                    this.model.borrow_mut().remove_attachment(i);
                    this.render_attachments();
                    this.refresh();
                }
            });
            chip.append(&remove);
            self.attachments.insert(&chip, -1);
        }
        self.attachments.set_visible(!m.attachments().is_empty());
    }

    fn focus_start(&self) {
        let target: gtk::Widget = if self.model.borrow().to_text().is_empty() {
            self.to.row.clone().upcast()
        } else {
            self.body_view.clone().upcast()
        };
        glib::idle_add_local_once(move || {
            target.grab_focus();
        });
    }

    // ---- attachments ----------------------------------------------------------------------

    fn pick_files(self: &Rc<Self>) {
        let parent = self.dialog.root().and_downcast::<gtk::Window>();
        let chooser = gtk::FileDialog::builder().title("Attach files").build();
        let w = self.weak();
        chooser.open_multiple(parent.as_ref(), gio::Cancellable::NONE, move |res| {
            let Ok(files) = res else { return };
            for i in 0..files.n_items() {
                if let Some(file) = files.item(i).and_downcast::<gio::File>() {
                    let w = w.clone();
                    glib::spawn_future_local(async move {
                        let loaded = file.load_contents_future().await;
                        let Some(this) = w.upgrade() else { return };
                        match loaded {
                            Ok((data, _)) => {
                                let path = file
                                    .path()
                                    .unwrap_or_else(|| file.basename().unwrap_or_default());
                                this.attached(&path, data.to_vec());
                            }
                            Err(e) => this.toast(&format!("Cannot read the file: {e}"), None),
                        }
                    });
                }
            }
        });
    }

    fn attached(self: &Rc<Self>, path: &std::path::Path, data: Vec<u8>) {
        let result = self.model.borrow_mut().add_attachment(path, data);
        match result {
            AddAttachment::Added => {
                self.render_attachments();
                self.refresh();
            }
            AddAttachment::Duplicate => self.toast("That file is already attached", None),
            AddAttachment::BadName => self.toast("That file cannot be attached", None),
        }
    }

    // ---- sending and closing --------------------------------------------------------------

    fn online(&self, snap: &Snapshot) -> bool {
        let m = self.model.borrow();
        m.accounts().get(m.from_index()).is_none_or(|a| {
            snap.app.connectivity.get(&a.id).copied() != Some(Connectivity::Offline)
        })
    }

    fn send(self: &Rc<Self>) {
        let online = self.dispatcher.with_snapshot(|s| self.online(s));
        let result = self.model.borrow_mut().send(online);
        if let Ok(action) = result {
            self.dispatcher.dispatch(action);
            self.state_changed();
            self.dialog.force_close();
        }
    }

    fn request_close(self: &Rc<Self>) {
        let decision = self.model.borrow().close_decision();
        if decision == CloseDecision::Ask {
            self.ask_failed();
            return;
        }
        let effects = self.model.borrow_mut().close_effects(decision);
        self.run_effects(effects);
        self.dialog.force_close();
    }

    /// The outbox changed: follow our message.
    fn follow_outbox(self: &Rc<Self>, snap: &Snapshot) {
        if !matches!(
            self.model.borrow().state(),
            SendState::Sending | SendState::Queued
        ) {
            return;
        }
        let online = self.online(snap);
        let effects = self
            .model
            .borrow_mut()
            .observe_outbox(&snap.app.outbox, online);
        self.run_effects(effects);
        self.state_changed();
    }

    /// Show a toast when the send state moved on; ask what to do about a failure.
    fn state_changed(self: &Rc<Self>) {
        let state = self.model.borrow().state().clone();
        if *self.last_state.borrow() == state {
            return;
        }
        self.last_state.replace(state.clone());
        // "Sent" is announced by core's own toast ("Message sent"); do not repeat it.
        let text = self
            .model
            .borrow()
            .toast()
            .filter(|_| state != SendState::Sent);
        if let Some(text) = text {
            self.toast(&text, matches!(state, SendState::Sending).then_some(2));
        }
        match state {
            SendState::Failed(_) => self.ask_failed(),
            SendState::Sent => self.release_if_done(),
            _ => {}
        }
    }

    fn ask_failed(self: &Rc<Self>) {
        let SendState::Failed(error) = self.model.borrow().state().clone() else {
            return;
        };
        let alert = adw::AlertDialog::new(Some("Message not sent"), Some(&error));
        alert.add_responses(&[
            ("retry", "Retry"),
            ("save", "Save as Draft"),
            ("discard", "Discard"),
        ]);
        alert.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("retry"));
        alert.set_close_response("save");
        let w = self.weak();
        alert.connect_response(None, move |_, response| {
            if let Some(this) = w.upgrade() {
                this.failed_answer(response);
            }
        });
        if let Some(win) = self.window.upgrade() {
            alert.present(Some(&win));
        }
    }

    fn failed_answer(self: &Rc<Self>, response: &str) {
        match response {
            "retry" => {
                let online = self.dispatcher.with_snapshot(|s| self.online(s));
                let action = self.model.borrow_mut().retry(online);
                if let Some(a) = action {
                    self.dispatcher.dispatch(a);
                }
                self.state_changed();
            }
            other => {
                if other == "save" {
                    let fx = self
                        .model
                        .borrow_mut()
                        .close_effects(CloseDecision::SaveToDrafts);
                    self.run_effects(fx);
                }
                let discard = self.model.borrow_mut().discard_failed();
                if let Some(a) = discard {
                    self.dispatcher.dispatch(a);
                }
                let fx = self
                    .model
                    .borrow_mut()
                    .close_effects(CloseDecision::Discard);
                self.run_effects(fx);
                self.state_changed();
                self.release_if_done();
            }
        }
    }

    /// Drop the registry's reference once the dialog is closed and nothing is pending.
    fn release_if_done(self: &Rc<Self>) {
        let pending = matches!(
            self.model.borrow().state(),
            SendState::Sending | SendState::Queued | SendState::Failed(_)
        );
        if self.open.get() || pending {
            return;
        }
        let me = Rc::as_ptr(self);
        // Dropped on the next iteration: the caller may still be inside one of our handlers.
        glib::idle_add_local_once(move || {
            LIVE.with(|l| l.borrow_mut().retain(|i| Rc::as_ptr(i) != me));
        });
    }

    // ---- toasts ---------------------------------------------------------------------------

    fn toast(&self, text: &str, timeout: Option<u32>) {
        let Some(win) = self.window.upgrade() else {
            return;
        };
        if let Some(prev) = self.toast.take() {
            prev.dismiss();
        }
        if let Some(t) = show_toast(&win, text, timeout) {
            *self.toast.borrow_mut() = Some(t);
        }
    }
}

fn find_overlay(w: &gtk::Widget) -> Option<adw::ToastOverlay> {
    if let Some(o) = w.downcast_ref::<adw::ToastOverlay>() {
        return Some(o.clone());
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(o) = find_overlay(&c) {
            return Some(o);
        }
        child = c.next_sibling();
    }
    None
}

/// Add a toast to the toast overlay of the window that contains `widget`.
fn show_toast(widget: &gtk::Widget, text: &str, timeout: Option<u32>) -> Option<adw::Toast> {
    let root: gtk::Widget = widget
        .root()
        .map_or_else(|| widget.clone(), glib::object::Cast::upcast);
    let overlay = find_overlay(&root)?;
    let toast = adw::Toast::new(text);
    if let Some(t) = timeout {
        toast.set_timeout(t);
    }
    overlay.add_toast(toast.clone());
    Some(toast)
}
