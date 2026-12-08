//! A list item child that wraps a [`MessageRow`] and applies a [`RowVisual`]: horizontal
//! translation and scale through the child's allocation transform, opacity and the action tint
//! in `snapshot`, and the height collapse by reporting a fraction of the natural height (the
//! child keeps its full size and is clipped). All numbers come from the pure motion models.

use super::super::message_row::MessageRow;
use crate::motion::{RowVisual, TintKind};
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};
use tailbox_core::MessageId;

/// Insets of the tint so it matches the rounded `.message-row` (margin 2px 8px, radius 10px).
const INSET_X: f32 = 8.0;
const INSET_Y: f32 = 2.0;
const RADIUS: f32 = 10.0;
/// Distance of the swipe icon from the row edge.
const ICON_MARGIN: i32 = 28;

mod imp {
    use super::*;

    pub struct RowFrame {
        pub row: MessageRow,
        pub icon: gtk::Image,
        pub visual: Cell<RowVisual>,
        pub id: RefCell<Option<MessageId>>,
    }

    impl Default for RowFrame {
        fn default() -> Self {
            Self {
                row: MessageRow::new(),
                icon: gtk::Image::new(),
                visual: Cell::new(RowVisual::REST),
                id: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowFrame {
        const NAME: &'static str = "TailboxRowFrame";
        type Type = super::RowFrame;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("rowframe");
        }
    }

    impl ObjectImpl for RowFrame {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk::Overflow::Hidden);
            self.icon.set_pixel_size(20);
            self.icon.set_child_visible(false);
            self.icon.set_parent(&*obj);
            self.row.set_parent(&*obj);
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for RowFrame {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (min, nat, _, _) = self.row.measure(orientation, for_size);
            if orientation == gtk::Orientation::Vertical {
                let f = self.visual.get().height_frac;
                (frac(min, f), frac(nat, f), -1, -1)
            } else {
                (min, nat, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let v = self.visual.get();
            let (_, nat, _, _) = self.row.measure(gtk::Orientation::Vertical, width);
            let full = nat.max(height);
            let (w, fh) = (width as f32, full as f32);
            let dx = (v.translate_x_frac * f64::from(width)) as f32;
            let dy = (height - full) as f32 / 2.0;
            let mut t = gsk::Transform::new().translate(&graphene::Point::new(dx, dy));
            if (v.scale - 1.0).abs() > 1e-6 {
                let s = v.scale as f32;
                t = t
                    .translate(&graphene::Point::new(w / 2.0, fh / 2.0))
                    .scale(s, s)
                    .translate(&graphene::Point::new(-w / 2.0, -fh / 2.0));
            }
            self.row.allocate(width, full, -1, Some(t));

            let (_, iw, _, _) = self.icon.measure(gtk::Orientation::Horizontal, -1);
            let (_, ih, _, _) = self.icon.measure(gtk::Orientation::Vertical, -1);
            let swiping = v.translate_x_frac.abs() > 0.01
                && matches!(v.tint.kind, TintKind::Delete | TintKind::Archive);
            self.icon.set_child_visible(swiping);
            if v.tint.kind == TintKind::Delete {
                self.icon.set_icon_name(Some("user-trash-symbolic"));
            } else {
                self.icon.set_icon_name(Some("package-x-generic-symbolic"));
            }
            let x = if v.translate_x_frac < 0.0 {
                width - iw - ICON_MARGIN
            } else {
                ICON_MARGIN
            };
            let at = graphene::Point::new(x as f32, ((height - ih) / 2) as f32);
            self.icon
                .allocate(iw, ih, -1, Some(gsk::Transform::new().translate(&at)));
            // The context menu popover is a child too and must be positioned here.
            let mut child = self.obj().first_child();
            while let Some(c) = child {
                if let Some(p) = c.downcast_ref::<gtk::Popover>() {
                    p.present();
                }
                child = c.next_sibling();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let v = self.visual.get();
            if let Some(color) = tint_color(v.tint.kind, v.tint.alpha) {
                let rect = graphene::Rect::new(
                    INSET_X,
                    INSET_Y,
                    (w - 2.0 * INSET_X).max(0.0),
                    (h - 2.0 * INSET_Y).max(0.0),
                );
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(rect, RADIUS));
                snapshot.append_color(&color, &rect);
                snapshot.pop();
            }
            obj.snapshot_child(&self.icon, snapshot);
            let fade = v.opacity < 1.0;
            if fade {
                snapshot.push_opacity(v.opacity.clamp(0.0, 1.0));
            }
            obj.snapshot_child(&self.row, snapshot);
            if fade {
                snapshot.pop();
            }
        }
    }
}

fn frac(px: i32, f: f64) -> i32 {
    (f64::from(px) * f.clamp(0.0, 1.0)).round() as i32
}

/// Red, green, amber (libadwaita palette) and the default accent blue.
fn tint_color(kind: TintKind, alpha: f64) -> Option<gdk::RGBA> {
    let (r, g, b) = match kind {
        TintKind::None => return None,
        TintKind::Delete => (0.878, 0.106, 0.141),
        TintKind::Archive => (0.180, 0.761, 0.494),
        TintKind::Spam => (0.898, 0.647, 0.039),
        TintKind::Highlight => (0.208, 0.518, 0.894),
    };
    (alpha > 0.0).then(|| gdk::RGBA::new(r, g, b, alpha as f32))
}

glib::wrapper! {
    /// List item child: a [`MessageRow`] with motion applied.
    pub struct RowFrame(ObjectSubclass<imp::RowFrame>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl RowFrame {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn row(&self) -> &MessageRow {
        &self.imp().row
    }

    pub fn id(&self) -> Option<MessageId> {
        self.imp().id.borrow().clone()
    }

    pub fn set_id(&self, id: Option<MessageId>) {
        self.imp().id.replace(id);
    }

    /// Apply `v`; only what changed is re-measured / re-allocated / redrawn.
    pub fn set_visual(&self, v: RowVisual) {
        let old = self.imp().visual.replace(v);
        if old == v {
            return;
        }
        if (old.height_frac - v.height_frac).abs() > f64::EPSILON {
            self.queue_resize();
        } else {
            self.queue_allocate();
        }
        self.queue_draw();
    }
}
