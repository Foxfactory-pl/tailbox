//! `--screenshots DIR`: render the main window and the account setup dialog to PNG files.

use super::Ctx;
use super::app::open_setup;
use super::window::Window;
use crate::vm::compose::ComposeCommand;
use gtk4::prelude::*;
use gtk4::{self as gtk, glib, graphene};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn capture(win: &Window, path: &Path) -> Result<(), String> {
    let (w, h) = (win.width(), win.height());
    let paintable = gtk::WidgetPaintable::new(Some(win));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot.to_node().ok_or("nothing to render")?;
    let renderer = win
        .native()
        .and_then(|n| n.renderer())
        .ok_or("window has no renderer")?;
    let rect = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let texture = renderer.render_texture(&node, Some(&rect));
    texture.save_to_png(path).map_err(|e| e.to_string())
}

async fn settle(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

/// Take the screenshots and quit.
pub(super) async fn take(app: adw::Application, win: Window, ctx: Ctx, dir: PathBuf) {
    let scheme = if adw::StyleManager::default().is_dark() {
        "dark"
    } else {
        "light"
    };
    let _ = std::fs::create_dir_all(&dir);
    settle(900).await;
    // Open the first message so the reader is filled.
    gtk::prelude::WidgetExt::activate_action(&win, "win.select-next", None).ok();
    settle(500).await;
    report(capture(&win, &dir.join(format!("main-{scheme}.png"))));

    // Search as you type: the debounce (80 ms) fires, the demo index answers.
    win.search_for("from:maya hike");
    settle(600).await;
    report(capture(&win, &dir.join(format!("search-{scheme}.png"))));
    win.close_search();
    settle(400).await;

    // Delete the open message: mid-slide with its undo toast, then undo while it springs back.
    gtk::prelude::WidgetExt::activate_action(&win, "win.delete", None).ok();
    settle(90).await;
    report(capture(&win, &dir.join(format!("delete-{scheme}.png"))));
    settle(600).await;
    gtk::prelude::WidgetExt::activate_action(&win, "win.undo", None).ok();
    settle(60).await;
    report(capture(&win, &dir.join(format!("undo-{scheme}.png"))));
    settle(700).await;

    let dialog = open_setup(&win, &ctx);
    settle(500).await;
    dialog.prefill("alex@fox.example");
    settle(200).await;
    report(capture(
        &win,
        &dir.join(format!("setup-email-{scheme}.png")),
    ));
    dialog.continue_from_email();
    settle(900).await;
    report(capture(
        &win,
        &dir.join(format!("setup-servers-{scheme}.png")),
    ));
    adw::prelude::AdwDialogExt::force_close(&dialog);
    settle(400).await;

    // The preferences dialog on its Reading page (hidden features and their switches).
    let prefs = super::prefs::build(&ctx);
    prefs.set_visible_page_name("reading");
    prefs.present(Some(&win));
    settle(700).await;
    report(capture(&win, &dir.join(format!("prefs-{scheme}.png"))));
    adw::prelude::AdwDialogExt::force_close(&prefs);
    settle(400).await;

    // A reply to the open message, as Ctrl+R would open it.
    super::compose_dialog::present(&win, &ctx.dispatcher, ComposeCommand::Reply);
    settle(700).await;
    report(capture(&win, &dir.join(format!("compose-{scheme}.png"))));
    app.quit();
}

#[allow(clippy::print_stderr)]
fn report(r: Result<(), String>) {
    if let Err(e) = r {
        eprintln!("tailbox: screenshot failed: {e}");
    }
}
