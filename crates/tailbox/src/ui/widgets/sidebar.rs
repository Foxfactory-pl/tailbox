//! Builds the sidebar rows from a [`SidebarVm`].

use crate::vm::{AccountVm, FolderRowVm, NavRow, SidebarVm};
use gtk4::prelude::*;
use gtk4::{self as gtk, pango};
use tailbox_core::View;

fn badge(unread: u32) -> gtk::Label {
    let l = gtk::Label::new(Some(&unread.to_string()));
    l.add_css_class("unread-badge");
    l.set_valign(gtk::Align::Center);
    l.set_visible(unread > 0);
    l
}

fn nav_row(nav: &NavRow, depth: usize) -> gtk::ListBoxRow {
    let b = gtk::Box::builder()
        .spacing(10)
        .margin_start(i32::try_from(depth * 16).unwrap_or(0))
        .build();
    b.append(&gtk::Image::from_icon_name(nav.icon));
    let title = gtk::Label::builder()
        .label(&nav.title)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    title.add_css_class("folder-title");
    b.append(&title);
    b.append(&badge(nav.unread));
    let row = gtk::ListBoxRow::builder().child(&b).build();
    row.add_css_class("folder-row");
    row
}

fn account_header(a: &AccountVm) -> gtk::ListBoxRow {
    let b = gtk::Box::builder().spacing(10).build();
    b.add_css_class(&format!("account-color-{}", a.color));
    let avatar = gtk::Label::builder()
        .label(&a.initials)
        .width_request(24)
        .height_request(24)
        .valign(gtk::Align::Center)
        .build();
    avatar.add_css_class("avatar");
    b.append(&avatar);
    let name = gtk::Label::builder()
        .label(&a.name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .tooltip_text(&a.email)
        .build();
    name.add_css_class("account-name");
    b.append(&name);
    if a.offline {
        let off = gtk::Image::from_icon_name("network-offline-symbolic");
        off.add_css_class("offline");
        off.set_tooltip_text(Some("Offline"));
        b.append(&off);
    }
    let row = gtk::ListBoxRow::builder()
        .child(&b)
        .selectable(false)
        .activatable(false)
        .build();
    row.add_css_class("account-header");
    row
}

/// Rebuild `list`. Returns the view each row index stands for (`None` for headers).
pub(super) fn rebuild(list: &gtk::ListBox, vm: &SidebarVm) -> Vec<Option<View>> {
    list.remove_all();
    let mut views = Vec::new();
    let mut selected: Option<gtk::ListBoxRow> = None;
    let mut add = |row: gtk::ListBoxRow, view: Option<View>, is_selected: bool| {
        list.append(&row);
        views.push(view);
        if is_selected {
            selected = Some(row);
        }
    };
    add(
        nav_row(&vm.unified, 0),
        Some(vm.unified.view.clone()),
        vm.unified.selected,
    );
    for a in &vm.accounts {
        add(account_header(a), None, false);
        for FolderRowVm { nav, depth } in &a.folders {
            add(nav_row(nav, *depth), Some(nav.view.clone()), nav.selected);
        }
    }
    if let Some(row) = selected {
        list.select_row(Some(&row));
    }
    views
}
