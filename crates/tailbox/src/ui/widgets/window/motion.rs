//! Motion glue: reads `gtk-enable-animations`, runs the frame clock while `ListMotion`
//! animates, applies the visuals to the bound rows and feeds touchpad swipes to the model.
//!
//! The frame clock is an `AdwTimedAnimation` (linear, 0 → 1) whose duration is the time to the
//! model's next deadline; every frame calls `motion_frame`, which asks the pure model for the
//! state at `Clock::now()`. Curves and springs (ease-out-cubic, `UNDO_SPRING`, `SWIPE_SPRING`)
//! are evaluated in `crate::motion`, so libadwaita only supplies the frames, and like every
//! `AdwAnimation` it skips to the end when animations are disabled.

use super::Window;
use super::row_frame::RowFrame;
use crate::motion::{Crossfade, MotionPrefs};
use crate::vm::actions::{self, MailAction, Plan};
use crate::vm::diff::Splice;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{self as gtk, gdk, glib};
use libadwaita as adw;
use libadwaita::prelude::AnimationExt;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use tailbox_core::{MessageId, Timestamp};

/// Frames are requested at least this far apart when only a timeout drives the motion.
const MIN_FRAME_MS: i64 = 16;

impl Window {
    /// Follow `gtk-enable-animations` (read only through [`MotionPrefs::from_enable_animations`]).
    pub(super) fn setup_motion(&self) {
        let Some(settings) = gtk::Settings::default() else {
            return;
        };
        self.apply_prefs(MotionPrefs::from_enable_animations(
            settings.is_gtk_enable_animations(),
        ));
        let weak = self.downgrade();
        settings.connect_gtk_enable_animations_notify(move |s| {
            if let Some(w) = weak.upgrade() {
                w.apply_prefs(MotionPrefs::from_enable_animations(
                    s.is_gtk_enable_animations(),
                ));
            }
        });
    }

    fn apply_prefs(&self, prefs: MotionPrefs) {
        let imp = self.imp();
        imp.motion.borrow_mut().set_prefs(prefs);
        imp.reader_stack
            .set_transition_duration(Crossfade::stack_duration_ms(prefs));
        self.motion_frame();
    }

    /// Advance the model, update the list model and the bound rows, keep the clock running.
    pub(super) fn motion_frame(&self) {
        let now = self.ctx().clock.now();
        let splice = self.imp().motion.borrow_mut().tick(now);
        self.apply_splice(&splice);
        self.apply_visuals(now);
        self.ensure_motion();
    }

    /// Splice the `gio::ListStore` to match `ListMotion::shown`.
    pub(super) fn apply_splice(&self, splice: &Splice) {
        if splice.is_noop() {
            return;
        }
        let imp = self.imp();
        let items: Vec<glib::BoxedAnyObject> = imp.motion.borrow().shown()[splice.insert.clone()]
            .iter()
            .cloned()
            .map(glib::BoxedAnyObject::new)
            .collect();
        if let Some(store) = imp.store.get() {
            store.splice(
                u32::try_from(splice.remove.start).unwrap_or(0),
                u32::try_from(splice.remove.len()).unwrap_or(0),
                &items,
            );
        }
    }

    /// Apply the current visuals to every bound row.
    pub(super) fn apply_visuals(&self, now: Timestamp) {
        let imp = self.imp();
        let frames: Vec<RowFrame> = {
            let mut list = imp.frames.borrow_mut();
            list.retain(|w| w.upgrade().is_some());
            list.iter().filter_map(glib::WeakRef::upgrade).collect()
        };
        let Ok(motion) = imp.motion.try_borrow() else {
            return;
        };
        for frame in frames {
            if let Some(id) = frame.id() {
                frame.set_visual(motion.visual(&id, now));
                let unread = frame.row().is_unread();
                frame
                    .row()
                    .set_read_visual(motion.read_visual(&id, unread, now));
            }
        }
    }

    /// Start the frame clock if something animates and it is not running yet.
    pub(super) fn ensure_motion(&self) {
        let imp = self.imp();
        if imp.motion_anim.borrow().is_some() || imp.motion_timeout.borrow().is_some() {
            return;
        }
        let (animating, deadline, prefs) = {
            let m = imp.motion.borrow();
            (m.is_animating(), m.next_deadline(), m.prefs())
        };
        if !animating {
            return;
        }
        let now = self.ctx().clock.now();
        let ms = deadline.map_or(MIN_FRAME_MS, |d| {
            (d.as_millis() - now.as_millis()).clamp(MIN_FRAME_MS, 5_000)
        });
        let ms = u32::try_from(ms).unwrap_or(16);
        let list = &*imp.message_list;
        if prefs.enabled && list.is_mapped() {
            let weak = self.downgrade();
            let target = adw::CallbackAnimationTarget::new(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.motion_frame();
                }
            });
            let anim = adw::TimedAnimation::new(list, 0.0, 1.0, ms, target);
            anim.set_easing(adw::Easing::Linear);
            let weak = self.downgrade();
            anim.connect_done(move |_| {
                let weak = weak.clone();
                // From idle: `done` may fire inside `play()` (animations skipped).
                glib::idle_add_local_once(move || {
                    if let Some(w) = weak.upgrade() {
                        w.imp().motion_anim.take();
                        w.motion_frame();
                    }
                });
            });
            imp.motion_anim.replace(Some(anim.clone()));
            anim.play();
        } else {
            // Unmapped list or reduced motion: one timeout at the deadline.
            let delay = if prefs.enabled { u64::from(ms) } else { 0 };
            let weak = self.downgrade();
            let id = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
                if let Some(w) = weak.upgrade() {
                    w.imp().motion_timeout.take();
                    w.motion_frame();
                }
            });
            imp.motion_timeout.replace(Some(id));
        }
    }

    // ---- touchpad swipe -----------------------------------------------------------------------

    /// Two-finger horizontal scroll on a row drives `ListMotion`'s swipe; vertical scrolling and
    /// mouse wheels pass through to the list.
    pub(super) fn install_swipe(&self, frame: &RowFrame) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let tracking = Rc::new(Cell::new(false));
        let weak = self.downgrade();
        let f = frame.downgrade();
        let t = tracking.clone();
        scroll.connect_scroll(move |c, dx, dy| {
            let (Some(win), Some(frame)) = (weak.upgrade(), f.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if c.unit() == gdk::ScrollUnit::Wheel || (!t.get() && dx.abs() <= dy.abs()) {
                return glib::Propagation::Proceed;
            }
            let Some(id) = frame.id() else {
                return glib::Propagation::Proceed;
            };
            t.set(true);
            let now = win.ctx().clock.now();
            let width = f64::from(frame.width());
            // Positive dx scrolls right, i.e. the content follows the fingers to the left.
            win.imp()
                .motion
                .borrow_mut()
                .swipe_update(&id, -dx, width, now);
            win.apply_visuals(now);
            glib::Propagation::Stop
        });
        let weak = self.downgrade();
        let f = frame.downgrade();
        scroll.connect_scroll_end(move |_| {
            if !tracking.replace(false) {
                return;
            }
            if let (Some(win), Some(frame)) = (weak.upgrade(), f.upgrade()) {
                if let Some(id) = frame.id() {
                    win.swipe_end(&id);
                }
            }
        });
        frame.add_controller(scroll);
    }

    fn swipe_end(&self, id: &MessageId) {
        let now = self.ctx().clock.now();
        let armed = self.imp().motion.borrow().swipe_armed(id, now);
        let plan = armed.map(|kind| {
            let action = MailAction::from_leave(kind);
            let plan = self
                .ctx()
                .dispatcher
                .with_snapshot(|s| actions::plan(s, action, std::slice::from_ref(id)));
            (action, plan)
        });
        match plan {
            Some((_, Plan::Run(run))) => {
                self.imp().motion.borrow_mut().swipe_release(id, now, true);
                self.run_plan(&run, true);
            }
            Some((action, Plan::Confirm(c, _))) => {
                self.imp().motion.borrow_mut().swipe_release(id, now, false);
                self.confirm(&c, action, vec![id.clone()]);
            }
            _ => {
                self.imp().motion.borrow_mut().swipe_release(id, now, false);
            }
        }
        self.apply_visuals(now);
        self.ensure_motion();
    }
}
