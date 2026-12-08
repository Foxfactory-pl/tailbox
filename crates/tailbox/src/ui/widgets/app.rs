//! Application object: wiring of runtime, backend, store, window, actions and CSS.

use super::Ctx;
use super::setup_dialog::SetupDialog;
use super::window::Window;
use crate::backend::Backend;
use crate::bench;
use crate::clock::SystemClock;
use crate::demo::{DemoBackend, UnwiredBackend};
use crate::options::{Options, Scheme};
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
use tailbox_core::{Action, AppState, Clock, FeatureFlags};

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
    let backend: Arc<dyn Backend> = if options.demo {
        Arc::new(DemoBackend::new(clock.clone(), 3))
    } else {
        Arc::new(UnwiredBackend::default())
    };
    let ports = runner::spawn(&rt.handle(), backend.clone());
    let dispatcher = Rc::new(Dispatcher::new(Store::new(
        AppState::new(FeatureFlags::default()),
        ports.effects,
    )));
    let ctx = Ctx {
        dispatcher: dispatcher.clone(),
        clock,
        rt: rt.handle(),
        setup: backend.setup(),
    };

    let app = adw::Application::builder().application_id(APP_ID).build();
    // Backend events become actions on the main thread.
    let events = ports.events;
    let pump_dispatcher = dispatcher.clone();
    let options = options.clone();
    let window: Rc<RefCell<Option<Window>>> = Rc::default();

    app.connect_startup({
        let options = options.clone();
        move |_| {
            load_css();
            match options.scheme {
                Scheme::System => {}
                Scheme::Light => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight)
                }
                Scheme::Dark => {
                    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark)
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

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/pl/foxfactory/Tailbox/style.css");
    if let Some(display) = gdk::Display::default() {
        gtk::IconTheme::for_display(&display).add_resource_path("/pl/foxfactory/Tailbox/icons");
    }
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

    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate({
        let app = app.clone();
        move |_, _| app.quit()
    });
    app.add_action(&quit);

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
    app.set_accels_for_action("win.undo", &["<Control>z"]);
    app.set_accels_for_action("win.select-next", &["<Alt>Down"]);
    app.set_accels_for_action("win.select-previous", &["<Alt>Up"]);
    app.set_accels_for_action("app.add-account", &["<Control><Shift>n"]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    let _ = ctx.dispatcher.dispatch(Action::Refresh);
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
