//! The "Add Account" dialog, driven by [`SetupModel`].

use super::Ctx;
use crate::vm::setup::{Command, Msg, SetupModel, Step};
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{OnceCell, RefCell};
use std::time::Duration;

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/pl/foxfactory/Tailbox/ui/setup-dialog.ui")]
    pub struct SetupDialog {
        #[template_child]
        pub back_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub email_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub email_error: TemplateChild<gtk::Label>,
        #[template_child]
        pub email_continue: TemplateChild<gtk::Button>,
        #[template_child]
        pub servers_hint: TemplateChild<gtk::Label>,
        #[template_child]
        pub imap_host: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub imap_port: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub smtp_host: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub smtp_port: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub servers_error: TemplateChild<gtk::Label>,
        #[template_child]
        pub servers_next: TemplateChild<gtk::Button>,
        #[template_child]
        pub signin_account: TemplateChild<gtk::Label>,
        #[template_child]
        pub oauth_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub oauth_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub use_password_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub password_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub password_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub password_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub signin_error: TemplateChild<gtk::Label>,
        #[template_child]
        pub testing_status: TemplateChild<gtk::Label>,
        #[template_child]
        pub done_button: TemplateChild<gtk::Button>,

        pub ctx: OnceCell<Ctx>,
        pub model: RefCell<SetupModel>,
        /// True while `render` writes into widgets, so their change signals are ignored.
        pub rendering: std::cell::Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SetupDialog {
        const NAME: &'static str = "TailboxSetupDialog";
        type Type = super::SetupDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SetupDialog {}
    impl WidgetImpl for SetupDialog {}
    impl AdwDialogImpl for SetupDialog {}
}

glib::wrapper! {
    /// Account setup dialog.
    pub struct SetupDialog(ObjectSubclass<imp::SetupDialog>)
        @extends adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

/// Show `text` in `label`, hiding the label when empty.
fn show_error(label: &gtk::Label, text: Option<&str>) {
    label.set_visible(text.is_some());
    label.set_text(text.unwrap_or_default());
}

fn set_text(row: &impl IsA<gtk::Editable>, text: &str) {
    if row.text() != text {
        row.set_text(text);
    }
}

impl SetupDialog {
    pub fn new(ctx: Ctx) -> Self {
        let d: Self = glib::Object::new();
        let _ = d.imp().ctx.set(ctx);
        d.connect_signals();
        d.render();
        d
    }

    /// Prefill the e-mail address (used by screenshots and demos).
    pub fn prefill(&self, email: &str) {
        self.send(Msg::EmailChanged(email.to_owned()));
    }

    /// Press "Continue" on the first page (used by screenshots).
    pub fn continue_from_email(&self) {
        self.send(Msg::SubmitEmail);
    }

    fn send(&self, msg: Msg) {
        if self.imp().rendering.get() {
            return;
        }
        let cmd = self.imp().model.borrow_mut().update(msg);
        self.render();
        if let Some(cmd) = cmd {
            self.run(cmd);
        }
    }

    fn connect_signals(&self) {
        let imp = self.imp();
        macro_rules! on_changed {
            ($row:expr, $msg:expr) => {{
                let weak = self.downgrade();
                $row.connect_changed(move |r| {
                    if let Some(d) = weak.upgrade() {
                        d.send($msg(r.text().to_string()));
                    }
                });
            }};
        }
        macro_rules! on_click {
            ($btn:expr, $msg:expr) => {{
                let weak = self.downgrade();
                $btn.connect_clicked(move |_| {
                    if let Some(d) = weak.upgrade() {
                        d.send($msg);
                    }
                });
            }};
        }
        on_changed!(imp.email_row, Msg::EmailChanged);
        on_changed!(imp.imap_host, Msg::ImapHost);
        on_changed!(imp.imap_port, Msg::ImapPort);
        on_changed!(imp.smtp_host, Msg::SmtpHost);
        on_changed!(imp.smtp_port, Msg::SmtpPort);
        on_changed!(imp.password_row, Msg::PasswordChanged);
        on_click!(imp.email_continue, Msg::SubmitEmail);
        on_click!(imp.servers_next, Msg::ConfirmServers);
        on_click!(imp.oauth_button, Msg::SignInOAuth);
        on_click!(imp.use_password_button, Msg::UsePassword);
        on_click!(imp.password_button, Msg::SignInPassword);
        on_click!(imp.back_button, Msg::Back);
        let weak = self.downgrade();
        imp.email_row.connect_apply(move |_| {
            if let Some(d) = weak.upgrade() {
                d.send(Msg::SubmitEmail);
            }
        });
        let weak = self.downgrade();
        imp.email_row.connect_entry_activated(move |_| {
            if let Some(d) = weak.upgrade() {
                d.send(Msg::SubmitEmail);
            }
        });
        let weak = self.downgrade();
        imp.password_row.connect_entry_activated(move |_| {
            if let Some(d) = weak.upgrade() {
                d.send(Msg::SignInPassword);
            }
        });
        let weak = self.downgrade();
        imp.done_button.connect_clicked(move |_| {
            if let Some(d) = weak.upgrade() {
                d.close();
            }
        });
    }

    fn render(&self) {
        let imp = self.imp();
        imp.rendering.set(true);
        let m = imp.model.borrow().clone();
        let page = match m.step {
            Step::Email => "email",
            Step::Servers => "servers",
            Step::SignIn => "signin",
            Step::Testing => "testing",
            Step::Done => "done",
        };
        imp.stack.set_visible_child_name(page);
        imp.back_button.set_visible(m.can_go_back());

        set_text(&*imp.email_row, &m.email);
        imp.email_row.set_sensitive(!m.busy);
        imp.email_continue.set_sensitive(m.can_continue());
        imp.email_continue
            .set_label(if m.busy && m.step == Step::Email {
                "Looking up settings…"
            } else {
                "Continue"
            });
        show_error(
            &imp.email_error,
            (m.step == Step::Email)
                .then_some(m.error.as_deref())
                .flatten(),
        );

        imp.servers_hint.set_text(m.source_hint());
        set_text(&*imp.imap_host, &m.imap_host);
        set_text(&*imp.imap_port, &m.imap_port);
        set_text(&*imp.smtp_host, &m.smtp_host);
        set_text(&*imp.smtp_port, &m.smtp_port);
        imp.servers_next
            .set_sensitive(m.can_continue() || m.step != Step::Servers);
        show_error(
            &imp.servers_error,
            (m.step == Step::Servers)
                .then_some(m.error.as_deref())
                .flatten(),
        );

        imp.signin_account.set_text(&m.email);
        let oauth = m.oauth_label();
        imp.oauth_box.set_visible(oauth.is_some());
        imp.password_box.set_visible(oauth.is_none());
        if let Some(label) = oauth {
            imp.oauth_button.set_label(label);
        }
        set_text(&*imp.password_row, &m.password);
        imp.password_button
            .set_sensitive(m.can_continue() || m.step != Step::SignIn);
        show_error(
            &imp.signin_error,
            (m.step == Step::SignIn)
                .then_some(m.error.as_deref())
                .flatten(),
        );

        imp.testing_status.set_text(&m.status);
        imp.rendering.set(false);
    }

    /// Run background work on the runtime and feed the answer back into the model.
    fn run(&self, cmd: Command) {
        let ctx = self.imp().ctx.get().expect("dialog has a context").clone();
        let svc = ctx.setup.clone();
        let (tx, rx) = async_channel::bounded::<Msg>(1);
        let slow = matches!(cmd, Command::TestPassword { .. } | Command::OAuth { .. });
        ctx.rt.spawn(async move {
            let msg = match cmd {
                Command::Discover(email) => Msg::Discovered(svc.discover(&email).await),
                Command::TestPassword { account, password } => {
                    Msg::Tested(svc.test_password(&account, &password).await)
                }
                Command::OAuth { account, provider } => {
                    Msg::Tested(svc.sign_in_oauth(&account, provider).await)
                }
                Command::Finish { account, password } => {
                    Msg::Finished(svc.finish(account, password).await)
                }
            };
            let _ = tx.send(msg).await;
        });
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(msg) = rx.recv().await else { return };
            if slow {
                // Let the "testing" page be seen instead of flashing past.
                glib::timeout_future(Duration::from_millis(700)).await;
            }
            if let Some(d) = weak.upgrade() {
                d.send(msg);
            }
        });
    }
}
