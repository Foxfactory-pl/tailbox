//! Preferences dialog (`AdwPreferencesDialog`): pages Accounts, Appearance, Reading, Advanced.
//! The model is `vm::prefs`; every switch dispatches `Action::SetFeatures` (the reducer persists
//! it), appearance and cache changes go through [`PrefsStore`](crate::prefs_store::PrefsStore).

use super::Ctx;
use crate::vm::prefs::{
    CACHE_CHOICES_MB, SCHEMES, Section, Toggle, apply_toggle, cache_at, cache_index, cache_label,
    prefs_vm, scheme_at, scheme_index,
};
use gtk4::prelude::*;
use gtk4::{self as gtk};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tailbox_core::Action;
use tailbox_core::config::{ColorScheme, UiConfig};

/// Whether this binary can show the `WebKit` HTML view (always, since it is a hard dependency).
pub const WEBKIT_BUILT: bool = true;

/// Apply the saved appearance: the colour scheme (unless `--color-scheme` forced one) and
/// whether animations run.
pub fn apply_ui(ui: &UiConfig, scheme_forced: bool) {
    if !scheme_forced {
        adw::StyleManager::default().set_color_scheme(match ui.color_scheme {
            ColorScheme::System => adw::ColorScheme::Default,
            ColorScheme::Light => adw::ColorScheme::ForceLight,
            ColorScheme::Dark => adw::ColorScheme::ForceDark,
        });
    }
    if !ui.animations {
        if let Some(s) = gtk::Settings::default() {
            s.set_gtk_enable_animations(false);
        }
    }
}

type Rows = Rc<RefCell<Vec<(Toggle, adw::SwitchRow)>>>;

fn current_flags(ctx: &Ctx) -> tailbox_core::FeatureFlags {
    ctx.dispatcher.with_snapshot(|s| s.app.settings)
}

/// Bring every switch in line with the flags (value, availability, explanation).
fn sync_rows(ctx: &Ctx, rows: &Rows, syncing: &Cell<bool>) {
    let flags = current_flags(ctx);
    let vm = prefs_vm(
        &flags,
        &[],
        &UiConfig::default(),
        &tailbox_core::config::CacheConfig::default(),
        WEBKIT_BUILT,
    );
    syncing.set(true);
    for (toggle, row) in rows.borrow().iter() {
        let model = [&vm.appearance, &vm.reading, &vm.advanced]
            .into_iter()
            .flatten()
            .flat_map(|s| s.rows.iter())
            .find(|r| r.toggle == *toggle);
        if let Some(m) = model {
            row.set_active(m.active);
            row.set_sensitive(m.sensitive);
            row.set_subtitle(&m.subtitle);
        }
    }
    syncing.set(false);
}

fn group(
    ctx: &Ctx,
    section: &Section,
    rows: &Rows,
    syncing: &Rc<Cell<bool>>,
) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    if !section.title.is_empty() {
        g.set_title(section.title);
    }
    for r in &section.rows {
        let row = adw::SwitchRow::builder()
            .title(r.title)
            .subtitle(&r.subtitle)
            .active(r.active)
            .sensitive(r.sensitive)
            .build();
        let toggle = r.toggle;
        row.connect_active_notify({
            let ctx = ctx.clone();
            let rows = rows.clone();
            let syncing = syncing.clone();
            move |row| {
                if syncing.get() {
                    return;
                }
                let next =
                    apply_toggle(&current_flags(&ctx), toggle, row.is_active(), WEBKIT_BUILT);
                ctx.dispatcher.dispatch(Action::SetFeatures(next));
                sync_rows(&ctx, &rows, &syncing);
            }
        });
        rows.borrow_mut().push((toggle, row.clone()));
        g.add(&row);
    }
    g
}

fn page(title: &str, icon: &str) -> adw::PreferencesPage {
    adw::PreferencesPage::builder()
        .name(title.to_lowercase())
        .title(title)
        .icon_name(icon)
        .build()
}

/// Build the dialog. Present it with `dialog.present(Some(&window))`.
pub fn build(ctx: &Ctx) -> adw::PreferencesDialog {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Preferences");
    dialog.set_content_height(620);
    let flags = current_flags(ctx);
    let (ui, cache) = ctx.prefs.load();
    let accounts = ctx.dispatcher.with_snapshot(|s| s.app.accounts.clone());
    let vm = prefs_vm(&flags, &accounts, &ui, &cache, WEBKIT_BUILT);
    let rows: Rows = Rc::default();
    let syncing = Rc::new(Cell::new(false));

    // Accounts
    let p = page("Accounts", "avatar-default-symbolic");
    let g = adw::PreferencesGroup::new();
    if vm.accounts.is_empty() {
        g.set_description(Some("No accounts yet."));
    }
    for a in &vm.accounts {
        g.add(
            &adw::ActionRow::builder()
                .title(gtk::glib::markup_escape_text(&a.name))
                .subtitle(gtk::glib::markup_escape_text(&a.email))
                .build(),
        );
    }
    p.add(&g);
    let add_group = adw::PreferencesGroup::new();
    let add = adw::ActionRow::builder()
        .title("Add Account…")
        .activatable(true)
        .build();
    add.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    add.connect_activated({
        let dialog = dialog.clone();
        move |row| {
            let _ = row.activate_action("app.add-account", None);
            dialog.close();
        }
    });
    add_group.add(&add);
    p.add(&add_group);
    dialog.add(&p);

    // Appearance
    let p = page("Appearance", "preferences-desktop-appearance-symbolic");
    let look = adw::PreferencesGroup::builder().title("Look").build();
    let scheme_model = gtk::StringList::new(&SCHEMES.map(|(_, l)| l));
    let scheme = adw::ComboRow::builder()
        .title("Color scheme")
        .model(&scheme_model)
        .selected(scheme_index(ui.color_scheme))
        .build();
    let anim = adw::SwitchRow::builder()
        .title("Animations")
        .subtitle("Motion for deleting, archiving and undoing.")
        .active(ui.animations)
        .build();
    look.add(&scheme);
    look.add(&anim);
    p.add(&look);
    for s in &vm.appearance {
        p.add(&group(ctx, s, &rows, &syncing));
    }
    dialog.add(&p);

    // Reading
    let p = page("Reading", "mail-read-symbolic");
    for s in &vm.reading {
        p.add(&group(ctx, s, &rows, &syncing));
    }
    dialog.add(&p);

    // Advanced
    let p = page("Advanced", "applications-system-symbolic");
    for s in &vm.advanced {
        p.add(&group(ctx, s, &rows, &syncing));
    }
    let storage = adw::PreferencesGroup::builder().title("Storage").build();
    let sizes: Vec<String> = CACHE_CHOICES_MB.iter().map(|m| cache_label(*m)).collect();
    let size_refs: Vec<&str> = sizes.iter().map(String::as_str).collect();
    let cache_row = adw::ComboRow::builder()
        .title("Message cache size")
        .subtitle("Downloaded message bodies. Applies after restarting Tailbox.")
        .model(&gtk::StringList::new(&size_refs))
        .selected(cache_index(cache.body_cache_max_mb))
        .build();
    storage.add(&cache_row);
    p.add(&storage);
    dialog.add(&p);

    // Appearance and cache persist together.
    let save = {
        let ctx = ctx.clone();
        let dialog = dialog.clone();
        let scheme = scheme.clone();
        let anim = anim.clone();
        let cache_row = cache_row.clone();
        move || {
            let ui = UiConfig {
                color_scheme: scheme_at(scheme.selected()),
                animations: anim.is_active(),
            };
            let cache = tailbox_core::config::CacheConfig {
                body_cache_max_mb: cache_at(cache_row.selected()),
            };
            if let Err(e) = ctx.prefs.save(&ui, &cache) {
                dialog.add_toast(adw::Toast::new(&e));
            }
            ui
        }
    };
    scheme.connect_selected_notify({
        let save = save.clone();
        move |_| apply_ui(&save(), false)
    });
    anim.connect_active_notify({
        let save = save.clone();
        move |a| {
            let ui = save();
            if let Some(s) = gtk::Settings::default() {
                s.set_gtk_enable_animations(ui.animations);
            }
            let _ = a;
        }
    });
    cache_row.connect_selected_notify(move |_| {
        save();
    });

    sync_rows(ctx, &rows, &syncing);
    dialog
}
