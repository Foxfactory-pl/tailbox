//! Message actions, undo, keyboard shortcuts, the row context menu and the compose hook.
//! Decisions are made by `vm::actions` and `vm::shortcuts`; this only wires GTK to them.

use super::Window;
use super::row_frame::RowFrame;
use crate::vm::actions::{self, Confirmation, MailAction, Plan, RunPlan};
use crate::vm::compose::ComposeCommand;
use crate::vm::shortcuts::{Intent, Key, KeyContext, KeyPress, intent};
use crate::vm::toasts::latest_undo;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use tailbox_core::{Action, MessageId};

impl Window {
    /// `win.<action>` for every [`MailAction`] (on the selection) and the compose commands.
    pub(super) fn setup_mail_actions(&self) {
        for a in MailAction::ALL {
            let action = gio::SimpleAction::new(a.name(), None);
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.perform_on_selection(a);
                }
            });
            self.add_action(&action);
        }
        for (name, cmd) in [
            ("compose", ComposeCommand::New),
            ("reply", ComposeCommand::Reply),
            ("reply-all", ComposeCommand::ReplyAll),
            ("forward", ComposeCommand::Forward),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.open_compose(cmd);
                }
            });
            self.add_action(&action);
        }
    }

    /// Enable the `win.*` mail actions for the selection, show the matching reader buttons.
    pub(super) fn update_mail_actions(&self, available: &[MailAction], has_message: bool) {
        let imp = self.imp();
        for a in MailAction::ALL {
            let on = available.contains(&a);
            if let Some(action) = self
                .lookup_action(a.name())
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(on);
            }
            let button = match a {
                MailAction::Archive => &imp.reader_archive,
                MailAction::Delete => &imp.reader_delete,
                MailAction::Spam => &imp.reader_spam,
                MailAction::NotSpam => &imp.reader_not_spam,
                MailAction::MarkRead => &imp.reader_mark_read,
                MailAction::MarkUnread => &imp.reader_mark_unread,
            };
            button.set_visible(on);
        }
        for b in [
            &imp.reader_reply,
            &imp.reader_reply_all,
            &imp.reader_forward,
        ] {
            b.set_visible(has_message);
        }
    }

    /// Open the compose dialog (Ctrl+N, Ctrl+R, Ctrl+Shift+R, Ctrl+L, header buttons).
    pub fn open_compose(&self, cmd: ComposeCommand) {
        super::super::compose_dialog::present(self, &self.ctx().dispatcher, cmd);
    }

    fn perform_on_selection(&self, action: MailAction) {
        let targets = self
            .ctx()
            .dispatcher
            .with_snapshot(actions::selection_targets);
        self.perform(action, &targets);
    }

    /// Run `action` on `targets`: confirm if needed, animate, dispatch.
    pub(super) fn perform(&self, action: MailAction, targets: &[MessageId]) {
        let plan = self
            .ctx()
            .dispatcher
            .with_snapshot(|s| actions::plan(s, action, targets));
        match plan {
            Plan::Nothing => {}
            Plan::Run(run) => self.run_plan(&run, false),
            Plan::Confirm(c, _) => self.confirm(&c, action, targets.to_vec()),
        }
    }

    /// Start the leave animation (unless a committed swipe already did) and dispatch.
    pub(super) fn run_plan(&self, run: &RunPlan, from_swipe: bool) {
        let now = self.ctx().clock.now();
        if let (Some(kind), false) = (run.leave, from_swipe) {
            self.imp()
                .motion
                .borrow_mut()
                .leave(kind, &run.targets, now);
        }
        for a in run.actions(now) {
            self.dispatch(a);
        }
        if let Some(next) = &run.select_next {
            self.scroll_to_id(next);
        }
        self.ensure_motion();
    }

    pub(super) fn confirm(&self, c: &Confirmation, action: MailAction, targets: Vec<MessageId>) {
        let dialog = adw::AlertDialog::new(Some(&c.heading), Some(&c.body));
        dialog.add_responses(&[("cancel", "_Cancel"), ("confirm", c.confirm_label)]);
        dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(w) = weak.upgrade() else { return };
            if response != "confirm" {
                return;
            }
            // Plan again: the list may have changed while the dialog was open.
            let plan = w
                .ctx()
                .dispatcher
                .with_snapshot(|s| actions::plan(s, action, &targets));
            if let Plan::Run(run) | Plan::Confirm(_, run) = plan {
                w.run_plan(&run, false);
            }
        });
        dialog.present(Some(self));
    }

    pub(super) fn undo_latest(&self) {
        if let Some(op) = self.ctx().dispatcher.with_snapshot(latest_undo) {
            self.dispatch(Action::Undo(op));
        }
    }

    // ---- keyboard -----------------------------------------------------------------------------

    /// One capture-phase key controller on the window feeds `vm::shortcuts::intent`.
    pub(super) fn setup_shortcuts(&self) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(win) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let press = KeyPress {
                key: match key {
                    gdk::Key::Delete | gdk::Key::KP_Delete => Key::Delete,
                    k => k.to_unicode().map_or(Key::Other, Key::Char),
                },
                ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
                shift: state.contains(gdk::ModifierType::SHIFT_MASK),
                alt: state.contains(gdk::ModifierType::ALT_MASK),
                logo: state
                    .intersects(gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK),
            };
            let ctx = KeyContext {
                single_key: win
                    .ctx()
                    .dispatcher
                    .with_snapshot(|s| s.app.settings.single_key_shortcuts),
                text_focus: win.text_has_focus(),
                body_focus: win.body_has_focus(),
                dialog_open: win.visible_dialog().is_some(),
            };
            match intent(press, ctx) {
                Some(i) => {
                    win.run_intent(i);
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
        self.add_controller(keys);
    }

    /// The focus is in the reader's HTML view or in a selectable label (the plain-text body and
    /// the headers): there `Ctrl+A` selects the text, for copying.
    fn body_has_focus(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(self).is_some_and(|w| {
            w.ancestor(webkit6::WebView::static_type()).is_some()
                || w.ancestor(gtk::Label::static_type())
                    .and_downcast::<gtk::Label>()
                    .is_some_and(|l| l.is_selectable())
        })
    }

    fn text_has_focus(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(self).is_some_and(|w| {
            w.is::<gtk::Text>() || w.is::<gtk::TextView>() || w.is::<gtk::Editable>()
        })
    }

    fn run_intent(&self, i: Intent) {
        match i {
            Intent::Mail(a) => self.perform_on_selection(a),
            Intent::Undo => self.undo_latest(),
            Intent::Compose(cmd) => self.open_compose(cmd),
            Intent::SelectAll => {
                let all = self
                    .ctx()
                    .dispatcher
                    .with_snapshot(crate::vm::selection::select_all);
                if let Some(a) = all {
                    self.dispatch(a);
                }
            }
            Intent::Select(delta) => self.select_neighbour(delta),
            Intent::Search => {
                if let Some(search) = self.imp().search.get() {
                    search.open();
                }
            }
        }
    }

    // ---- row context menu ---------------------------------------------------------------------

    /// Right click on a row: a popover menu with the actions that apply to that row.
    pub(super) fn install_row_menu(&self, frame: &RowFrame) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        let weak = self.downgrade();
        let f = frame.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            let (Some(win), Some(frame)) = (weak.upgrade(), f.upgrade()) else {
                return;
            };
            gesture.set_state(gtk::EventSequenceState::Claimed);
            win.show_row_menu(&frame, x, y);
        });
        frame.add_controller(click);
    }

    fn show_row_menu(&self, frame: &RowFrame, x: f64, y: f64) {
        let Some(id) = frame.id() else { return };
        // Inside a multi selection the menu acts on all of it, else on this row only.
        let targets = self
            .ctx()
            .dispatcher
            .with_snapshot(|s| crate::vm::selection::menu_targets(s, &id));
        let available = self
            .ctx()
            .dispatcher
            .with_snapshot(|s| actions::available(s, &targets));
        if available.is_empty() {
            return;
        }
        let moves = gio::Menu::new();
        let flags = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        for a in available {
            let section = if matches!(a, MailAction::MarkRead | MailAction::MarkUnread) {
                &flags
            } else {
                &moves
            };
            section.append(Some(a.label()), Some(&format!("row.{}", a.name())));
            let action = gio::SimpleAction::new(a.name(), None);
            let weak = self.downgrade();
            let targets = targets.clone();
            action.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    w.perform(a, &targets);
                }
            });
            group.add_action(&action);
        }
        let menu = gio::Menu::new();
        menu.append_section(None, &moves);
        menu.append_section(None, &flags);
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.insert_action_group("row", Some(&group));
        popover.set_parent(frame);
        popover.set_has_arrow(false);
        popover.set_halign(gtk::Align::Start);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        popover.popup();
    }
}
