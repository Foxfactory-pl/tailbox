//! The main window: three panes bound to view-models.

use super::message_row::MessageRow;
use super::{Ctx, local_utc_offset, reader, sidebar};
use crate::Snapshot;
use crate::vm::diff::diff;
use crate::vm::{
    EmptyKind, ListVm, ReaderVm, RowVm, SidebarVm, TimeCtx, list_vm, neighbour, reader_vm,
    sidebar_vm,
};
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, gdk, gio, glib};
use libadwaita as adw;
use libadwaita::subclass::prelude::*;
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

        pub ctx: OnceCell<Ctx>,
        pub store: OnceCell<gio::ListStore>,
        pub sidebar_views: RefCell<Vec<Option<View>>>,
        pub last_sidebar: RefCell<Option<SidebarVm>>,
        pub last_list: RefCell<Option<ListVm>>,
        pub last_reader: RefCell<Option<ReaderVm>>,
        pub toasts: RefCell<BTreeMap<ToastId, adw::Toast>>,
        /// Set while the window itself dismisses a toast, so the signal is not read as a click.
        pub dismissing: std::cell::Cell<bool>,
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
        win.setup_list();
        win.setup_sidebar();
        win.setup_actions();
        let weak = win.downgrade();
        ctx.dispatcher.subscribe(move |snap| {
            if let Some(w) = weak.upgrade() {
                w.render(snap);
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
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&MessageRow::new()));
            }
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let (Some(row), Some(obj)) = (
                item.child().and_downcast::<MessageRow>(),
                item.item().and_downcast::<glib::BoxedAnyObject>(),
            ) {
                row.bind(&obj.borrow::<RowVm>());
            }
        });
        imp.message_list.set_factory(Some(&factory));
        imp.message_list
            .set_model(Some(&gtk::NoSelection::new(Some(store.clone()))));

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
            win.dispatch(Action::SelectMessage(id));
            win.imp().inner_split.set_show_content(true);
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

    fn undo_latest(&self) {
        let op = self
            .ctx()
            .dispatcher
            .with_snapshot(|s| s.app.toasts.iter().rev().find_map(|t| t.op_id));
        if let Some(op) = op {
            self.dispatch(Action::Undo(op));
        }
    }

    fn select_neighbour(&self, delta: i32) {
        let target: Option<MessageId> =
            self.ctx().dispatcher.with_snapshot(|s| neighbour(s, delta));
        let Some(id) = target else { return };
        let pos = self.ctx().dispatcher.with_snapshot(|s| {
            s.app
                .current_list()
                .and_then(|l| l.position(&id))
                .and_then(|p| u32::try_from(p).ok())
        });
        self.dispatch(Action::SelectMessage(Some(id)));
        if let Some(pos) = pos {
            self.imp()
                .message_list
                .scroll_to(pos, gtk::ListScrollFlags::NONE, None);
        }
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
        self.render_list(&list_vm(snap, time));
        self.render_reader(&reader_vm(snap, time.utc_offset_secs));
        self.render_toasts(snap);
    }

    fn render_sidebar(&self, vm: &SidebarVm) {
        let imp = self.imp();
        if imp.last_sidebar.borrow().as_ref() != Some(vm) {
            let views = sidebar::rebuild(&imp.sidebar_list, vm);
            imp.sidebar_views.replace(views);
            imp.last_sidebar.replace(Some(vm.clone()));
        }
        imp.indexing_label.set_visible(vm.indexing.is_some());
        imp.indexing_label
            .set_text(vm.indexing.as_deref().unwrap_or_default());
    }

    fn render_list(&self, vm: &ListVm) {
        let imp = self.imp();
        let mut last = imp.last_list.borrow_mut();
        let old_rows: &[RowVm] = last.as_ref().map_or(&[], |l| l.rows.as_slice());
        let splice = diff(old_rows, &vm.rows);
        if !splice.is_noop() {
            if let Some(store) = imp.store.get() {
                let items: Vec<glib::BoxedAnyObject> = vm.rows[splice.insert.clone()]
                    .iter()
                    .cloned()
                    .map(glib::BoxedAnyObject::new)
                    .collect();
                store.splice(
                    u32::try_from(splice.remove.start).unwrap_or(0),
                    u32::try_from(splice.remove.len()).unwrap_or(0),
                    &items,
                );
            }
        }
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

    fn render_toasts(&self, snap: &Snapshot) {
        let imp = self.imp();
        let mut shown = imp.toasts.borrow_mut();
        // Remove toasts that left the state.
        let gone: Vec<ToastId> = shown
            .keys()
            .filter(|id| !snap.app.toasts.iter().any(|t| &t.id == *id))
            .copied()
            .collect();
        for id in gone {
            if let Some(t) = shown.remove(&id) {
                imp.dismissing.set(true);
                t.dismiss();
                imp.dismissing.set(false);
            }
        }
        // Add new ones.
        for t in &snap.app.toasts {
            if shown.contains_key(&t.id) {
                continue;
            }
            let toast = adw::Toast::builder().title(&t.text).timeout(0).build();
            if let Some(op) = t.op_id {
                toast.set_button_label(Some("Undo"));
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
            shown.insert(t.id, toast);
        }
    }
}

impl imp::Window {
    fn list_subtitle(&self, text: &str) {
        self.list_title.set_subtitle(text);
    }
}
