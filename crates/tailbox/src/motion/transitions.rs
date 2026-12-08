//! Small one-shot transitions: mark read / unread and the reader crossfade.

use super::consts::{
    DOT_END_SCALE, MARK_READ_CURVE, MARK_READ_MS, MotionPrefs, OPEN_CROSSFADE_MS, READ_WEIGHT,
    UNREAD_WEIGHT,
};
use super::easing::{lerp, progress};
use tailbox_core::Timestamp;

fn elapsed(start: Timestamp, now: Timestamp) -> u32 {
    let ms = now.as_millis().saturating_sub(start.as_millis()).max(0);
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// Unread dot and subject weight of a row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadVisual {
    /// Opacity of the unread dot.
    pub dot_opacity: f64,
    /// Scale of the unread dot.
    pub dot_scale: f64,
    /// Pango weight of the subject.
    pub weight: i32,
}

impl ReadVisual {
    /// An unread row: visible dot, bold subject.
    pub const UNREAD: Self = Self {
        dot_opacity: 1.0,
        dot_scale: 1.0,
        weight: UNREAD_WEIGHT,
    };
    /// A read row: no dot, regular subject.
    pub const READ: Self = Self {
        dot_opacity: 0.0,
        dot_scale: DOT_END_SCALE,
        weight: READ_WEIGHT,
    };

    fn at(read_amount: f64) -> Self {
        Self {
            dot_opacity: 1.0 - read_amount,
            dot_scale: lerp(1.0, DOT_END_SCALE, read_amount),
            weight: weight(lerp(
                f64::from(UNREAD_WEIGHT),
                f64::from(READ_WEIGHT),
                read_amount,
            )),
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn weight(w: f64) -> i32 {
    // Always between READ_WEIGHT and UNREAD_WEIGHT, so the cast cannot truncate.
    w.round() as i32
}

/// Mark read (dot fades and scales out, weight eases to regular) or its reverse, over
/// [`MARK_READ_MS`]. Glue: an `AdwTimedAnimation` of the same duration, or poll [`visual`](Self::visual).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadTransition {
    start: Timestamp,
    to_read: bool,
    duration: u32,
}

impl ReadTransition {
    /// Start a transition to read (`true`) or unread (`false`).
    pub const fn new(now: Timestamp, to_read: bool, prefs: MotionPrefs) -> Self {
        Self {
            start: now,
            to_read,
            duration: prefs.ms(MARK_READ_MS),
        }
    }

    /// Visual at `now`.
    pub fn visual(&self, now: Timestamp) -> ReadVisual {
        let p = MARK_READ_CURVE.apply(progress(elapsed(self.start, now), self.duration));
        ReadVisual::at(if self.to_read { p } else { 1.0 - p })
    }

    /// When it ends.
    pub fn end(&self) -> Timestamp {
        self.start.plus_millis(i64::from(self.duration))
    }

    /// True once finished.
    pub fn is_done(&self, now: Timestamp) -> bool {
        now >= self.end()
    }
}

/// Reader crossfade when a message opens. The glue uses `GtkStack` with
/// [`Crossfade::stack_duration_ms`]; the model exists so the timing is tested and shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossfade {
    start: Timestamp,
    duration: u32,
}

impl Crossfade {
    /// `GtkStack` transition duration for these preferences.
    pub const fn stack_duration_ms(prefs: MotionPrefs) -> u32 {
        prefs.ms(OPEN_CROSSFADE_MS)
    }

    /// Start a crossfade.
    pub const fn new(now: Timestamp, prefs: MotionPrefs) -> Self {
        Self {
            start: now,
            duration: Self::stack_duration_ms(prefs),
        }
    }

    /// `(old page opacity, new page opacity)` at `now` (linear, like `GtkStack`).
    pub fn opacities(&self, now: Timestamp) -> (f64, f64) {
        let p = progress(elapsed(self.start, now), self.duration);
        (1.0 - p, p)
    }

    /// True once finished.
    pub fn is_done(&self, now: Timestamp) -> bool {
        now >= self.start.plus_millis(i64::from(self.duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: i64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    #[test]
    fn mark_read_fades_dot_and_eases_weight() {
        let tr = ReadTransition::new(t(1000), true, MotionPrefs::ENABLED);
        assert_eq!(tr.visual(t(1000)), ReadVisual::UNREAD);
        assert_eq!(tr.visual(t(900)), ReadVisual::UNREAD);
        let mid = tr.visual(t(1075));
        assert!(mid.dot_opacity > 0.0 && mid.dot_opacity < 0.5);
        assert!(mid.dot_scale < 1.0 && mid.dot_scale > DOT_END_SCALE);
        assert!(mid.weight < UNREAD_WEIGHT && mid.weight > READ_WEIGHT);
        assert!(!tr.is_done(t(1149)));
        assert!(tr.is_done(t(1150)));
        assert_eq!(tr.end(), t(1150));
        assert_eq!(tr.visual(t(1150)), ReadVisual::READ);
    }

    #[test]
    fn mark_unread_reverses() {
        let tr = ReadTransition::new(t(0), false, MotionPrefs::ENABLED);
        assert_eq!(tr.visual(t(0)), ReadVisual::READ);
        assert_eq!(tr.visual(t(150)), ReadVisual::UNREAD);
    }

    #[test]
    fn reduced_motion_is_instant() {
        let tr = ReadTransition::new(t(0), true, MotionPrefs::REDUCED);
        assert_eq!(tr.visual(t(0)), ReadVisual::READ);
        assert!(tr.is_done(t(0)));
        let cf = Crossfade::new(t(0), MotionPrefs::REDUCED);
        assert_eq!(cf.opacities(t(0)), (0.0, 1.0));
        assert!(cf.is_done(t(0)));
        assert_eq!(Crossfade::stack_duration_ms(MotionPrefs::REDUCED), 0);
    }

    #[test]
    fn crossfade_is_linear_over_150ms() {
        let cf = Crossfade::new(t(0), MotionPrefs::ENABLED);
        assert_eq!(Crossfade::stack_duration_ms(MotionPrefs::ENABLED), 150);
        assert_eq!(cf.opacities(t(0)), (1.0, 0.0));
        let (o, n) = cf.opacities(t(75));
        assert!((o - 0.5).abs() < 1e-9 && (n - 0.5).abs() < 1e-9);
        assert!(!cf.is_done(t(149)));
        assert!(cf.is_done(t(150)));
        assert_eq!(cf.opacities(t(400)), (0.0, 1.0));
    }
}
