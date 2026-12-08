//! Builds the reader pane content from a [`MessageVm`].

use crate::vm::{BlockVm, MessageVm};
use gtk4::prelude::*;
use gtk4::{self as gtk, pango};

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .selectable(true)
        .build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn header(m: &MessageVm) -> gtk::Box {
    let row = gtk::Box::builder().spacing(12).build();
    let avatar = gtk::Label::builder()
        .label(&m.initials)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Start)
        .width_request(40)
        .height_request(40)
        .build();
    avatar.add_css_class("reader-avatar");
    avatar.add_css_class(&format!("account-color-{}", m.account_color));
    row.append(&avatar);

    let col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .build();
    let from = if m.from_email.is_empty() {
        m.from_name.clone()
    } else {
        format!("{}  <{}>", m.from_name, m.from_email)
    };
    let from_label = label(&from, &["from-name"]);
    col.append(&from_label);
    for (text, extra) in [(&m.to, "to"), (&m.cc, "cc"), (&m.date, "date")] {
        if !text.is_empty() {
            col.append(&label(text, &["reader-meta", "dim-label", extra]));
        }
    }
    if !m.account_name.is_empty() {
        col.append(&label(
            &format!("Account: {}", m.account_name),
            &["reader-meta", "dim-label"],
        ));
    }
    row.append(&col);
    row
}

fn quote_block(summary: &str, text: &str) -> gtk::Box {
    let outer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    let toggle = gtk::ToggleButton::builder()
        .label(summary)
        .halign(gtk::Align::Start)
        .build();
    toggle.add_css_class("flat");
    toggle.add_css_class("quote-toggle");
    let revealer = gtk::Revealer::builder()
        .child(&label(text, &["body-text", "quote"]))
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .build();
    toggle
        .bind_property("active", &revealer, "reveal-child")
        .sync_create()
        .build();
    outer.append(&toggle);
    outer.append(&revealer);
    outer
}

fn chips(m: &MessageVm) -> gtk::FlowBox {
    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(3)
        .row_spacing(8)
        .column_spacing(8)
        .homogeneous(false)
        .build();
    for a in &m.attachments {
        let b = gtk::Box::builder().spacing(8).build();
        b.add_css_class("attachment-chip");
        b.append(&gtk::Image::from_icon_name(a.icon));
        b.append(
            &gtk::Label::builder()
                .label(&a.filename)
                .ellipsize(pango::EllipsizeMode::Middle)
                .max_width_chars(28)
                .build(),
        );
        let size = gtk::Label::new(Some(&a.size));
        size.add_css_class("dim-label");
        size.add_css_class("caption");
        b.append(&size);
        flow.append(&b);
    }
    flow
}

/// Replace the content of `container` with the message.
pub(super) fn fill(container: &gtk::Box, m: &MessageVm) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let subject = label(&m.subject, &["reader-subject"]);
    container.append(&subject);
    if let Some(p) = m.priority {
        container.append(&label(p, &["caption", "dim-label", "reader-priority"]));
    }
    container.append(&header(m));
    container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    if let Some(w) = html_body(m) {
        container.append(&w);
    } else {
        text_blocks(container, m);
    }
    if !m.attachments.is_empty() {
        container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        container.append(&chips(m));
    }
}

/// The sanitized HTML view, when this build has one and the message has HTML to show.
#[cfg(feature = "webkit")]
fn html_body(m: &MessageVm) -> Option<gtk::Widget> {
    m.html
        .as_deref()
        .map(|h| super::html_view::new(h, m.remote_images))
}

#[cfg(not(feature = "webkit"))]
fn html_body(_: &MessageVm) -> Option<gtk::Widget> {
    None
}

fn text_blocks(container: &gtk::Box, m: &MessageVm) {
    for b in &m.blocks {
        match b {
            BlockVm::Text(t) => container.append(&label(t, &["body-text"])),
            BlockVm::Quote { summary, text, .. } => container.append(&quote_block(summary, text)),
            BlockVm::Signature(s) => container.append(&label(s, &["body-text", "signature"])),
        }
    }
}
