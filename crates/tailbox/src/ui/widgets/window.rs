//! The main window: three panes bound to view-models.
//!
//! Submodules: `actions` (message actions, undo, shortcuts, context menu, compose hook),
//! `motion` (frame clock, visuals, touchpad swipe) and `row_frame` (the animated row wrapper).

mod actions;
mod motion;
mod row_frame;

use super::{Ctx, local_utc_offset, reader, sidebar};
use crate::Snapshot;
use crate::vm::actions::{available, selection_targets};
use crate::vm::list_motion::ListMotion;
use crate::vm::selection::{self, ClickMode};
use crate::vm::toasts::{toast_sync, toast_vms};
use crate::vm::{
    EmptyKind, ListVm, ReaderVm, RowVm, SidebarVm, TimeCtx, indexing_label, list_vm, neighbour,
    reader_vm, sidebar_vm,
};
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, gdk, gio, glib};
use libadwaita as adw;
use libadwaita::subclass::prelude::*;
use row_frame::RowFrame;
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use tailbox_core::state::ToastId;
use tailbox_core::{Action, MessageId, View};

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/pl/foxfactory/Tailbox/ui/window.ui")]
    pub struct Window {
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub main_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub outer_split: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub inner_split: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub sidebar_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub indexing_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub list_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub search_bar: TemplateChild<gtk::SearchBar>,
        #[template_child]
        pub search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub search_button: TemplateChild<gtk::ToggleButton>,
        pub search: OnceCell<std::rc::Rc<crate::ui::search::SearchController>>,
        #[template_child]
        pub list_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub list_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub message_list: TemplateChild<gtk::ListView>,
        #[template_child]
        pub empty_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub reader_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub reader_failed_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub reader_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub reader_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub reader_archive: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_delete: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_spam: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_not_spam: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_mark_read: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_mark_unread: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_reply: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_reply_all: TemplateChild<gtk::Button>,
        #[template_child]
        pub reader_forward: TemplateChild<gtk::Button>,

        pub ctx: OnceCell<Ctx>,
        pub store: OnceCell<gio::ListStore>,
        pub sidebar_views: RefCell<Vec<Option<View>>>,
        pub last_sidebar: RefCell<Option<SidebarVm>>,
        pub last_list: RefCell<Option<ListVm>>,
        pub last_reader: RefCell<Option<ReaderVm>>,
        /// The row to scroll into view once the list has settled (see `vm::reveal`).
        pub reveal: RefCell<crate::vm::reveal::Reveal>,
        pub toasts: RefCell<BTreeMap<ToastId, adw::Toast>>,
        /// Set while the window itself dismisses a toast, so the signal is not read as a click.
        pub dismissing: std::cell::Cell<bool>,
        /// Rows of the list model and their animations.
        pub motion: RefCell<ListMotion>,
        /// Row widgets created by the factory (to apply visuals each frame).
        pub frames: RefCell<Vec<glib::WeakRef<RowFrame>>>,
        /// Frame clock while rows animate (see `motion`).
        pub motion_anim: RefCell<Option<adw::TimedAnimation>>,
        pub motion_timeout: RefCell<Option<glib::SourceId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "TailboxWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Window {}
    impl WidgetImpl for Window {}
    impl WindowImpl for Window {}
    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    /// The Tailbox main window.
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl Window {
    pub fn new(app: &adw::Application, ctx: Ctx) -> Self {
        let win: Self = glib::Object::builder().property("application", app).build();
        let imp = win.imp();
        let _ = imp.ctx.set(ctx.clone());
        let _ = imp.search.set(crate::ui::search::SearchController::install(
            &imp.search_bar,
            &imp.search_entry,
            &imp.search_button,
            ctx.clone(),
        ));
        win.setup_list();
        win.setup_sidebar();
        win.setup_actions();
        win.setup_mail_actions();
        win.setup_shortcuts();
        win.setup_motion();
        let weak = win.downgrade();
        ctx.dispatcher.subscribe(move |snap| {
            if let Some(w) = weak.upgrade() {
                if snap.progress_only {
                    // Hundreds of these per second while indexing: touch only the counter.
                    w.render_indexing(indexing_label(snap));
                } else {
                    w.render(snap);
                }
            }
        });
        win
    }

    fn ctx(&self) -> &Ctx {
        self.imp()
            .ctx
            .get()
            .expect("window is created with a context")
    }

    fn dispatch(&self, action: Action) {
        self.ctx().dispatcher.dispatch(action);
    }

    // ---- setup ----------------------------------------------------------------------------

    fn setup_list(&self) {
        let imp = self.imp();
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let _ = imp.store.set(store.clone());
        let factory = gtk::SignalListItemFactory::new();
        let weak = self.downgrade();
        factory.connect_setup(move |_, item| {
            let (Some(item), Some(win)) = (item.downcast_ref::<gtk::ListItem>(), weak.upgrade())
            else {
                return;
            };
            let frame = RowFrame::new();
            win.install_swipe(&frame);
            win.install_row_menu(&frame);
            win.imp().frames.borrow_mut().push(frame.downgrade());
            item.set_child(Some(&frame));
        });
        let weak = self.downgrade();
        factory.connect_bind(move |_, item| {
            let (Some(item), Some(win)) = (item.downcast_ref::<gtk::ListItem>(), weak.upgrade())
            else {
                return;
            };
            if let (Some(frame), Some(obj)) = (
                item.child().and_downcast::<RowFrame>(),
                item.item().and_downcast::<glib::BoxedAnyObject>(),
            ) {
                let row = obj.borrow::<RowVm>();
                frame.row().bind(&row);
                frame.set_id(Some(row.id.clone()));
                if let Ok(m) = win.imp().motion.try_borrow() {
                    let now = win.ctx().clock.now();
                    frame.set_visual(m.visual(&row.id, now));
                    frame
                        .row()
                        .set_read_visual(m.read_visual(&row.id, row.unread, now));
                }
            }
        });
        factory.connect_unbind(|_, item| {
            if let Some(frame) = item
                .downcast_ref::<gtk::ListItem>()
                .and_then(|i| i.child().and_downcast::<RowFrame>())
            {
                frame.set_id(None);
                frame.set_visual(crate::motion::RowVisual::REST);
            }
        });
        imp.message_list.set_factory(Some(&factory));
        imp.message_list
            .set_model(Some(&gtk::NoSelection::new(Some(store.clone()))));

        // The modifier keys of the latest press: `activate` carries none. The gesture only
        // observes (it never claims the sequence), so activation, swipes and the menu work.
        let held = std::rc::Rc::new(std::cell::Cell::new(gdk::ModifierType::empty()));
        let observe = gtk::GestureClick::new();
        observe.set_propagation_phase(gtk::PropagationPhase::Capture);
        observe.set_button(gdk::BUTTON_PRIMARY);
        let state = held.clone();
        observe.connect_pressed(move |g, _, _, _| state.set(g.current_event_state()));
        imp.message_list.add_controller(observe);

        let weak = self.downgrade();
        imp.message_list.connect_activate(move |_, pos| {
            let Some(win) = weak.upgrade() else { return };
            let id = win
                .imp()
                .store
                .get()
                .and_then(|s| s.item(pos))
                .and_downcast::<glib::BoxedAnyObject>()
                .map(|o| o.borrow::<RowVm>().id.clone());
            let Some(id) = id else { return };
            let state = held.replace(gdk::ModifierType::empty());
            let mode = ClickMode::from_modifiers(
                state.contains(gdk::ModifierType::CONTROL_MASK),
                state.contains(gdk::ModifierType::SHIFT_MASK),
            );
            // A row that is animating out is no longer in the list: `click` returns nothing.
            let action = win
                .ctx()
                .dispatcher
                .with_snapshot(|s| selection::click(s, &id, mode));
            let Some(action) = action else { return };
            win.dispatch(action);
            if mode.opens_reader() {
                win.imp().inner_split.set_show_content(true);
            }
        });

        // Arrow keys open the neighbouring message (capture phase: before the list moves focus).
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(win) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if state.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SHIFT_MASK,
            ) {
                return glib::Propagation::Proceed;
            }
            let delta = match key {
                gdk::Key::Down => 1,
                gdk::Key::Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            win.select_neighbour(delta);
            glib::Propagation::Stop
        });
        imp.message_list.add_controller(keys);

        // Near the end of the list (or while the rows do not fill it), read the next page from
        // the local cache. The reducer ignores the request while one is in flight.
        if let Some(scroller) = imp
            .message_list
            .parent()
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let weak = self.downgrade();
            let check = move |adj: &gtk::Adjustment| {
                let Some(win) = weak.upgrade() else { return };
                if adj.value() + 2.0 * adj.page_size() < adj.upper() {
                    return;
                }
                let wants = win.ctx().dispatcher.with_snapshot(|s| {
                    s.app.search.text.is_empty()
                        && s.app
                            .current_list()
                            .is_some_and(|l| l.paged && !l.loading && !l.end_reached)
                });
                if wants {
                    win.dispatch(Action::LoadMore);
                }
            };
            let adj = scroller.vadjustment();
            adj.connect_value_changed(check.clone());
            adj.connect_upper_notify(check);
        }
    }

    fn setup_sidebar(&self) {
        let weak = self.downgrade();
        self.imp()
            .sidebar_list
            .connect_row_activated(move |_, row| {
                let Some(win) = weak.upgrade() else { return };
                let view = usize::try_from(row.index())
                    .ok()
                    .and_then(|i| win.imp().sidebar_views.borrow().get(i).cloned().flatten());
                if let Some(view) = view {
                    if let Some(search) = win.imp().search.get() {
                        search.close();
                    }
                    win.dispatch(Action::SelectView(view));
                    win.imp().outer_split.set_show_content(true);
                }
            });
    }

    fn setup_actions(&self) {
        let add = |name: &str, f: fn(&Self)| {
            let action = gio::SimpleAction::new(name, None);
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(w) = weak.upgrade() {
                    f(&w);
                }
            });
            self.add_action(&action);
        };
        add("refresh", |w| w.dispatch(Action::Refresh));
        add("undo", Self::undo_latest);
        add("select-next", |w| w.select_neighbour(1));
        add("select-previous", |w| w.select_neighbour(-1));
    }

    // ---- intents ----------------------------------------------------------------------------

    fn select_neighbour(&self, delta: i32) {
        let target: Option<MessageId> =
            self.ctx().dispatcher.with_snapshot(|s| neighbour(s, delta));
        let Some(id) = target else { return };
        self.dispatch(Action::SelectMessage(Some(id.clone())));
        self.scroll_to_id(&id);
    }

    /// Scroll the list so the row of `id` is visible.
    ///
    /// Only records the target; the scroll happens from an idle callback, and again after the
    /// next frame has been painted. `ListView::scroll_to` called while the rows changed in the
    /// same main-loop iteration (the splice that moves the highlight) works from the old
    /// layout and stops one row short; once the list has been laid out the same call lands.
    /// Requests before then coalesce to the latest (`vm::reveal`).
    fn scroll_to_id(&self, id: &MessageId) {
        let imp = self.imp();
        let schedule = !imp.reveal.borrow().is_pending();
        imp.reveal.borrow_mut().request(id.clone());
        if schedule {
            let weak = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(win) = weak.upgrade() {
                    win.reveal_now();
                }
            });
        }
    }

    fn reveal_now(&self) {
        let imp = self.imp();
        let pos = imp.reveal.borrow_mut().resolve(imp.motion.borrow().shown());
        let Some(pos) = pos else { return };
        imp.message_list
            .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
        // Repeat once the layout is done, unless a newer request will do its own scrolling.
        let Some(clock) = self.frame_clock() else {
            return;
        };
        let weak = self.downgrade();
        let handler = std::rc::Rc::new(std::cell::RefCell::new(None::<glib::SignalHandlerId>));
        let slot = handler.clone();
        let id = clock.connect_after_paint(move |clock| {
            if let Some(id) = slot.take() {
                clock.disconnect(id);
            }
            if let Some(win) = weak.upgrade() {
                let imp = win.imp();
                if !imp.reveal.borrow().is_pending() {
                    imp.message_list
                        .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
                }
            }
        });
        handler.replace(Some(id));
        clock.request_phase(gdk::FrameClockPhase::PAINT);
    }

    /// Bring the window forward and open what a notification points at.
    pub fn open_target(&self, target: &crate::vm::notify::OpenTarget) {
        use crate::vm::notify::OpenTarget;
        if let Some(search) = self.imp().search.get() {
            search.close();
        }
        self.present();
        self.dispatch(Action::SelectView(target.view()));
        if let OpenTarget::Message(id) = target {
            self.dispatch(Action::SelectMessage(Some(id.clone())));
            self.imp().inner_split.set_show_content(true);
        }
        self.imp().outer_split.set_show_content(true);
    }

    /// Open the search box with `text` in it (used by the screenshot run).
    pub fn search_for(&self, text: &str) {
        if let Some(search) = self.imp().search.get() {
            search.open();
        }
        self.imp().search_entry.set_text(text);
    }

    /// Close the search box.
    pub fn close_search(&self) {
        if let Some(search) = self.imp().search.get() {
            search.close();
        }
    }

    /// True while this is the active window and what it shows (for notification decisions).
    pub fn focus_state(&self) -> crate::vm::notify::WindowFocus {
        crate::vm::notify::WindowFocus {
            active: gtk::prelude::GtkWindowExt::is_active(self),
            view: self
                .ctx()
                .dispatcher
                .with_snapshot(|s| s.app.selection.view.clone()),
        }
    }

    /// Whether notifications may name the sender and subject.
    pub fn notification_content(&self) -> bool {
        self.ctx()
            .dispatcher
            .with_snapshot(|s| s.app.settings.notification_content)
    }

    /// Show a transient message that is not part of the state (backend errors).
    pub fn show_message(&self, text: &str) {
        let toast = adw::Toast::builder().title(text).timeout(5).build();
        self.imp().toast_overlay.add_toast(toast);
    }

    /// Re-render with the current snapshot (relative times move on).
    pub fn refresh_times(&self) {
        self.ctx().dispatcher.with_snapshot(|s| {
            self.imp().last_list.replace(None);
            self.render(s);
        });
    }

    // ---- rendering --------------------------------------------------------------------------

    fn render(&self, snap: &Snapshot) {
        let imp = self.imp();
        let time = TimeCtx {
            now: self.ctx().clock.now(),
            utc_offset_secs: local_utc_offset(),
        };
        let has_accounts = !snap.app.accounts.is_empty();
        imp.main_stack
            .set_visible_child_name(if has_accounts { "mail" } else { "welcome" });

        self.render_sidebar(&sidebar_vm(snap));
        self.render_list(snap, &list_vm(snap, time));
        let reader = reader_vm(snap, time.utc_offset_secs);
        self.update_mail_actions(
            &available(snap, &selection_targets(snap)),
            matches!(reader, ReaderVm::Message(_)),
        );
        self.render_reader(&reader);
        self.render_toasts(snap);
    }

    fn render_sidebar(&self, vm: &SidebarVm) {
        let imp = self.imp();
        if imp.last_sidebar.borrow().as_ref() != Some(vm) {
            let views = sidebar::rebuild(&imp.sidebar_list, vm);
            imp.sidebar_views.replace(views);
            imp.last_sidebar.replace(Some(vm.clone()));
        }
        self.render_indexing(vm.indexing.clone());
    }

    /// The "Indexing N / M" label alone. Keeps `last_sidebar` in step so the next full render
    /// does not rebuild the rows just because the counter moved.
    fn render_indexing(&self, label: Option<String>) {
        let imp = self.imp();
        imp.indexing_label.set_visible(label.is_some());
        imp.indexing_label
            .set_text(label.as_deref().unwrap_or_default());
        if let Some(last) = imp.last_sidebar.borrow_mut().as_mut() {
            last.indexing = label;
        }
    }

    fn render_list(&self, snap: &Snapshot, vm: &ListVm) {
        let imp = self.imp();
        let now = self.ctx().clock.now();
        let splice = if crate::vm::search::search_active(snap) {
            imp.motion.borrow_mut().show_static(&vm.rows)
        } else {
            imp.motion
                .borrow_mut()
                .update(&snap.app.selection.view, &vm.rows, now)
        };
        self.apply_splice(&splice);
        self.apply_visuals(now);
        self.ensure_motion();
        let mut last = imp.last_list.borrow_mut();
        if last.as_ref().map(|l| (&l.title, &l.subtitle)) != Some((&vm.title, &vm.subtitle)) {
            imp.list_title.set_title(&vm.title);
            imp.list_subtitle(&vm.subtitle);
        }
        imp.list_spinner.set_visible(vm.loading);
        imp.list_spinner.set_spinning(vm.loading);
        match vm.empty {
            Some(kind) if kind != EmptyKind::NoAccounts => {
                let page = kind.page();
                imp.empty_page.set_icon_name(Some(page.icon));
                imp.empty_page.set_title(page.title);
                imp.empty_page.set_description(Some(page.description));
                imp.list_stack.set_visible_child_name("empty");
            }
            _ => imp.list_stack.set_visible_child_name("list"),
        }
        *last = Some(vm.clone());
    }

    fn render_reader(&self, vm: &ReaderVm) {
        let imp = self.imp();
        if imp.last_reader.borrow().as_ref() == Some(vm) {
            return;
        }
        match vm {
            ReaderVm::Empty => imp.reader_stack.set_visible_child_name("empty"),
            ReaderVm::Multi(n) => {
                imp.reader_failed_page
                    .set_icon_name(Some("view-list-symbolic"));
                imp.reader_failed_page
                    .set_title(&format!("{n} Messages Selected"));
                imp.reader_failed_page.set_description(None);
                imp.reader_stack.set_visible_child_name("failed");
            }
            ReaderVm::Loading => imp.reader_stack.set_visible_child_name("loading"),
            ReaderVm::Failed(why) => {
                imp.reader_failed_page
                    .set_icon_name(Some("dialog-warning-symbolic"));
                imp.reader_failed_page.set_title("Could Not Load Message");
                imp.reader_failed_page.set_description(Some(why));
                imp.reader_stack.set_visible_child_name("failed");
            }
            ReaderVm::Message(m) => {
                reader::fill(&imp.reader_box, m);
                imp.reader_scroller.vadjustment().set_value(0.0);
                imp.reader_stack.set_visible_child_name("message");
            }
        }
        imp.last_reader.replace(Some(vm.clone()));
    }

    /// Mirror the core toasts (`vm::toasts`): core decides when they expire (Tick), the window
    /// shows them with no timeout of their own and reports closes as `DismissToast`. Core keeps
    /// one action's toasts, so a new toast replaces the old one: the old is dismissed first and
    /// the new one has high priority, so it shows at once instead of queueing in the overlay.
    fn render_toasts(&self, snap: &Snapshot) {
        let imp = self.imp();
        let shown_ids: Vec<ToastId> = imp.toasts.borrow().keys().copied().collect();
        let sync = toast_sync(&shown_ids, &toast_vms(snap));
        for id in sync.dismiss {
            let toast = imp.toasts.borrow_mut().remove(&id);
            if let Some(t) = toast {
                imp.dismissing.set(true);
                t.dismiss();
                imp.dismissing.set(false);
            }
        }
        for t in sync.show {
            let toast = adw::Toast::builder()
                .title(&t.title)
                .timeout(0)
                .priority(adw::ToastPriority::High)
                .build();
            if let (Some(op), Some(label)) = (t.undo, t.button_label()) {
                toast.set_button_label(Some(label));
                let weak = self.downgrade();
                toast.connect_button_clicked(move |_| {
                    if let Some(w) = weak.upgrade() {
                        w.dispatch(Action::Undo(op));
                    }
                });
            }
            let weak = self.downgrade();
            let id = t.id;
            toast.connect_dismissed(move |_| {
                if let Some(w) = weak.upgrade() {
                    if !w.imp().dismissing.get() {
                        w.imp().toasts.borrow_mut().remove(&id);
                        w.dispatch(Action::DismissToast(id));
                    }
                }
            });
            imp.toast_overlay.add_toast(toast.clone());
            imp.toasts.borrow_mut().insert(t.id, toast);
        }
    }
}

impl imp::Window {
    fn list_subtitle(&self, text: &str) {
        self.list_title.set_subtitle(text);
    }
}
