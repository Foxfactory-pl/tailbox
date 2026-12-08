//! Application object: wiring of runtime, backend, store, window, actions and CSS.

use super::Ctx;
use super::setup_dialog::SetupDialog;
use super::window::Window;
use crate::backend::Backend;
use crate::bench;
use crate::clock::SystemClock;
use crate::demo::DemoBackend;
use crate::live;
use crate::options::{Options, Scheme};
use crate::prefs_store::{MemoryPrefs, PrefsStore};
use crate::runner;
use crate::runtime::AppRuntime;
use crate::store::{Dispatcher, Store};
use gtk4::prelude::*;
use gtk4::{self as gtk, gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tailbox_core::paths::Paths;
use tailbox_core::{Action, AppState, BrowserLauncher, Clock, Effect, FeatureFlags, PortResult};

/// Reverse-DNS application ID (also the `GResource` prefix and `.desktop` name).
const APP_ID: &str = "pl.foxfactory.Tailbox";

/// Run the application; returns the process exit code.
pub fn run(options: &Options, started: Instant) -> glib::ExitCode {
    gio::resources_register_include!("tailbox.gresource").expect("GResource is built in");
    let rt = match AppRuntime::start() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("tailbox: cannot start the runtime: {e}");
            return glib::ExitCode::FAILURE;
        }
    };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut ui_effects = None;
    let mut flags = FeatureFlags::default();
    let mut prefs: Arc<dyn PrefsStore> = Arc::new(MemoryPrefs::default());
    let backend: Arc<dyn Backend> = if options.demo {
        Arc::new(DemoBackend::new(clock.clone(), 3))
    } else {
        let Some(paths) = Paths::from_xdg() else {
            eprintln!("tailbox: cannot determine the home directory");
            return glib::ExitCode::FAILURE;
        };
        let started = rt.handle().block_on(start_live(&paths, clock.clone()));
        match started {
            Ok(live) => {
                ui_effects = Some(live.ui_effects());
                flags = live.config().core.features;
                prefs = live.config_store();
                Arc::new(live)
            }
            Err(e) => {
                eprintln!("tailbox: {e}");
                return glib::ExitCode::FAILURE;
            }
        }
    };
    if options.demo {
        // A demo must not write into the user's data directory.
        super::compose_dialog::set_drafts_dir(std::env::temp_dir().join("tailbox-demo-drafts"));
    }
    let ports = runner::spawn(&rt.handle(), backend.clone());
    let dispatcher = Rc::new(Dispatcher::new(Store::new(
        AppState::new(flags),
        ports.effects,
    )));
    let ctx = Ctx {
        dispatcher: dispatcher.clone(),
        clock,
        rt: rt.handle(),
        setup: backend.setup(),
        prefs,
    };

    let app = adw::Application::builder().application_id(APP_ID).build();
    // Backend events become actions on the main thread.
    let events = ports.events;
    let pump_dispatcher = dispatcher.clone();
    let options = options.clone();
    let window: Rc<RefCell<Option<Window>>> = Rc::default();

    app.connect_startup({
        let options = options.clone();
        let saved_ui = ctx.prefs.load().0;
        move |_| {
            load_css();
            super::prefs::apply_ui(&saved_ui, options.scheme != Scheme::System);
            match options.scheme {
                Scheme::System => {}
                Scheme::Light => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
                }
                Scheme::Dark => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
                }
            }
        }
    });
    app.connect_activate({
        let ctx = ctx.clone();
        let window = window.clone();
        let options = options.clone();
        move |app| {
            if let Some(w) = window.borrow().as_ref() {
                w.present();
                return;
            }
            let win = Window::new(app, ctx.clone());
            install_actions(app, &win, &ctx);
            win.present();
            *window.borrow_mut() = Some(win.clone());
            glib::spawn_future_local({
                let events = events.clone();
                let d = pump_dispatcher.clone();
                async move {
                    while let Ok(ev) = events.recv().await {
                        d.apply(ev);
                    }
                }
            });
            // Notifications and error toasts the live backend hands to the UI.
            if let Some(ui) = ui_effects.clone() {
                glib::spawn_future_local(show_ui_effects(app.clone(), win.downgrade(), ui));
            }
            // One tick per second drives toast expiry and the undo window.
            glib::timeout_add_seconds_local(1, {
                let ctx = ctx.clone();
                move || {
                    ctx.dispatcher.tick(ctx.clock.now());
                    glib::ControlFlow::Continue
                }
            });
            // Relative times ("5 min") move on once a minute.
            glib::timeout_add_seconds_local(60, {
                let weak = win.downgrade();
                move || match weak.upgrade() {
                    Some(w) => {
                        w.refresh_times();
                        glib::ControlFlow::Continue
                    }
                    None => glib::ControlFlow::Break,
                }
            });
            if options.open_setup {
                open_setup(&win, &ctx);
            }
            if options.bench_startup {
                run_bench(app, &ctx, started);
            }
            if let Some(dir) = options.screenshots.clone() {
                glib::spawn_future_local(super::screenshots::take(
                    app.clone(),
                    win,
                    ctx.clone(),
                    dir,
                ));
            }
        }
    });
    // GTK would try to parse our own flags; hand it only the program name.
    app.run_with_args::<&str>(&[])
}

/// Open config, storage, keyring and HTTP client, then start the live backend (on the
/// runtime).
async fn start_live(paths: &Paths, clock: Arc<dyn Clock>) -> Result<live::LiveBackend, String> {
    let (config, storage) = live::open_files(paths)?;
    let secrets = tailbox_auth::KeyringSecretStore::open()
        .await
        .map_err(|e| format!("cannot open the keyring: {e}"))?;
    let http = tailbox_auth::ReqwestHttp::new().map_err(|e| format!("cannot set up HTTPS: {e}"))?;
    let ports = live::Ports {
        secrets: Arc::new(secrets),
        http: Arc::new(http),
        browser: Arc::new(GioBrowser),
        clock,
    };
    Ok(live::start_with(
        config,
        &storage,
        ports,
        live::TlsWiring::default(),
    ))
}

/// Opens the `OAuth2` sign-in page in the default browser (from any thread).
#[derive(Debug)]
struct GioBrowser;

impl BrowserLauncher for GioBrowser {
    fn open(&self, url: &str) -> PortResult<()> {
        let url = url.to_owned();
        glib::MainContext::default().invoke(move || {
            if let Err(e) =
                gio::AppInfo::launch_default_for_uri(&url, None::<&gio::AppLaunchContext>)
            {
                eprintln!("tailbox: cannot open the browser: {e}");
            }
        });
        Ok(())
    }
}

/// `Effect::Notify` and `Effect::NewMail` become desktop notifications, `Effect::ShowError` a toast.
async fn show_ui_effects(
    app: adw::Application,
    win: glib::WeakRef<Window>,
    effects: async_channel::Receiver<Effect>,
) {
    while let Ok(effect) = effects.recv().await {
        match effect {
            Effect::Notify(text) => {
                let n = gio::Notification::new("Tailbox");
                n.set_body(Some(&text));
                app.send_notification(Some("new-mail"), &n);
            }
            Effect::NewMail(mail) => {
                let Some(w) = win.upgrade() else { continue };
                if let Some(plan) = crate::vm::notify::plan(&mail, &w.focus_state()) {
                    let n = gio::Notification::new(&plan.title);
                    n.set_body(Some(&plan.body));
                    n.set_default_action_and_target_value(
                        "app.open-message",
                        Some(&plan.target.encode().to_variant()),
                    );
                    app.send_notification(Some(&plan.id), &n);
                }
            }
            Effect::ShowError(text) => {
                if let Some(w) = win.upgrade() {
                    w.show_message(&text);
                }
            }
            _ => {}
        }
    }
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/pl/foxfactory/Tailbox/style.css");
    if let Some(display) = gdk::Display::default() {
        gtk::IconTheme::for_display(&display).add_resource_path("/pl/foxfactory/Tailbox/icons");
    }
    // X11 window managers and some docks read the window's own icon rather than the desktop file.
    gtk::Window::set_default_icon_name(APP_ID);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub(super) fn open_setup(win: &Window, ctx: &Ctx) -> SetupDialog {
    let dialog = SetupDialog::new(ctx.clone());
    dialog.present(Some(win));
    dialog
}

fn install_actions(app: &adw::Application, win: &Window, ctx: &Ctx) {
    let add_account = gio::SimpleAction::new("add-account", None);
    add_account.connect_activate({
        let weak = win.downgrade();
        let ctx = ctx.clone();
        move |_, _| {
            if let Some(w) = weak.upgrade() {
                open_setup(&w, &ctx);
            }
        }
    });
    app.add_action(&add_account);

    let preferences = gio::SimpleAction::new("preferences", None);
    preferences.connect_activate({
        let weak = win.downgrade();
        let ctx = ctx.clone();
        move |_, _| {
            if let Some(w) = weak.upgrade() {
                super::prefs::build(&ctx).present(Some(&w));
            }
        }
    });
    app.add_action(&preferences);
    app.set_accels_for_action("app.preferences", &["<Control>comma"]);

    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate({
        let app = app.clone();
        move |_, _| app.quit()
    });
    app.add_action(&quit);

    // Clicking a new-mail notification opens its message (see `vm::notify`).
    let open_message = gio::SimpleAction::new("open-message", Some(glib::VariantTy::STRING));
    open_message.connect_activate({
        let weak = win.downgrade();
        move |_, param| {
            let target = param
                .and_then(glib::Variant::str)
                .and_then(crate::vm::notify::OpenTarget::decode);
            if let (Some(w), Some(target)) = (weak.upgrade(), target) {
                w.open_target(&target);
            }
        }
    });
    app.add_action(&open_message);

    let about = gio::SimpleAction::new("about", None);
    about.connect_activate({
        let weak = win.downgrade();
        move |_, _| {
            let dialog = adw::AboutDialog::builder()
                .application_name("Tailbox")
                .application_icon(APP_ID)
                .developer_name("Tailbox contributors")
                .version(env!("CARGO_PKG_VERSION"))
                .website("https://github.com/foxfactory/tailbox")
                .license_type(gtk::License::Gpl30)
                .comments("A small, fast e-mail client.")
                .build();
            if let Some(w) = weak.upgrade() {
                dialog.present(Some(&w));
            }
        }
    });
    app.add_action(&about);

    app.set_accels_for_action("win.refresh", &["F5"]);
    // Ctrl+Z, Delete and the compose shortcuts go through `vm::shortcuts` (window key
    // controller), so they do not fire while a text field or dialog has the keyboard.
    app.set_accels_for_action("win.select-next", &["<Alt>Down"]);
    app.set_accels_for_action("win.select-previous", &["<Alt>Up"]);
    app.set_accels_for_action("app.add-account", &["<Control><Shift>n"]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    ctx.dispatcher.dispatch(Action::Refresh);
}

/// `--bench-startup`: report the time to the first populated list, then quit.
fn run_bench(app: &adw::Application, ctx: &Ctx, started: Instant) {
    let app = app.clone();
    let reported = Rc::new(std::cell::Cell::new(false));
    ctx.dispatcher.subscribe(move |snap| {
        let populated = snap.app.current_list().is_some_and(|l| !l.items.is_empty());
        if populated && !reported.replace(true) {
            let ms = started.elapsed().as_millis();
            let rss = std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| bench::parse_vm_rss_kb(&s));
            println!("{}", bench::report(ms, rss));
            let app = app.clone();
            // Let GTK paint the list once so RSS reflects a real window, then settle and report again.
            glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                let rss = std::fs::read_to_string("/proc/self/status")
                    .ok()
                    .and_then(|s| bench::parse_vm_rss_kb(&s));
                println!("{}", bench::report(ms, rss));
                app.quit();
            });
        }
    });
}
