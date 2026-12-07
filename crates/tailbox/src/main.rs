//! Tailbox GTK4/libadwaita application entry point.
//!
//! GTK glue: excluded from the coverage gate (see `docs/TESTING.md`). Keep it thin;
//! logic belongs in `tailbox-core` or in pure view-model modules.

use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

// Wired up in later milestones; linked now so the crate graph matches DESIGN.md §2.2.
use tailbox_auth as _;
use tailbox_core as _;
use tailbox_mime as _;
use tailbox_store as _;
use tailbox_sync as _;

/// Reverse-DNS application ID (also the `GResource` prefix and `.desktop` name).
const APP_ID: &str = "pl.foxfactory.Tailbox";

fn main() -> glib::ExitCode {
    gio::resources_register_include!("tailbox.gresource").expect("failed to register resources");

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_window);
    app.run()
}

/// Builds and presents the (still empty) main window.
fn build_window(app: &adw::Application) {
    let page = adw::StatusPage::builder()
        .icon_name("mail-unread-symbolic")
        .title("Tailbox")
        .description("No accounts yet.")
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));

    adw::ApplicationWindow::builder()
        .application(app)
        .title("Tailbox")
        .default_width(960)
        .default_height(640)
        .content(&toolbar)
        .build()
        .present();
}
