//! Every duration, curve and magnitude of the motion spec (DESIGN.md §2.8), in one place.
//!
//! The pure models in [`super::model`], [`super::swipe`] and [`super::transitions`] read these
//! constants; the GTK glue reads the same ones when it configures widgets, so the numbers can never
//! drift apart. Mapping to libadwaita / GTK:
//!
//! | Constant(s) | Glue |
//! |---|---|
//! | [`DELETE_SLIDE_MS`], [`ARCHIVE_SLIDE_MS`], [`SPAM_FADE_MS`] + [`LEAVE_CURVE`] | `AdwTimedAnimation` duration, `adw::Easing::EaseOutCubic` (row slide / spam fade + shrink) |
//! | [`COLLAPSE_MS`] + [`COLLAPSE_CURVE`] | `AdwTimedAnimation` on the row height (neighbours move up) |
//! | [`UNDO_SPRING`] | `AdwSpringAnimation` with `adw::SpringParams::new(damping, mass, stiffness)` (re-expand + slide back) |
//! | [`SWIPE_SPRING`] | `AdwSpringAnimation` for the spring back of an uncommitted touchpad swipe |
//! | [`SWIPE_COMMIT_FRACTION`] | swipe commit threshold, fraction of the row width |
//! | [`MARK_READ_MS`] + [`MARK_READ_CURVE`] | `AdwTimedAnimation` on the unread dot (opacity, scale) and subject weight |
//! | [`NEW_MAIL_EXPAND_MS`], [`NEW_MAIL_HIGHLIGHT_MS`] | `AdwTimedAnimation` on the height, then on the accent highlight alpha |
//! | [`OPEN_CROSSFADE_MS`] | `GtkStack::set_transition_duration` with `GtkStackTransitionType::Crossfade` |
//!
//! Durations are scaled by [`MotionPrefs::ms`]: when animations are disabled they all become 0.

use super::easing::{Curve, Spring};

/// Delete: the row slides left with a red tint.
pub const DELETE_SLIDE_MS: u32 = 180;
/// Archive: the row slides right with a green tint.
pub const ARCHIVE_SLIDE_MS: u32 = 180;
/// Mark spam: the row fades to an amber tint and shrinks to [`SPAM_END_SCALE`].
pub const SPAM_FADE_MS: u32 = 200;
/// Curve of the leave phase (slide / spam fade) of delete, archive and spam.
pub const LEAVE_CURVE: Curve = Curve::EaseOutCubic;
/// After leaving, the row height collapses to 0 and the neighbours move up.
pub const COLLAPSE_MS: u32 = 160;
/// Curve of the collapse phase.
pub const COLLAPSE_CURVE: Curve = Curve::EaseOutCubic;

/// Scale a spam row shrinks to at the end of its leave phase.
pub const SPAM_END_SCALE: f64 = 0.96;
/// Opacity a spam row fades to at the end of its leave phase.
pub const SPAM_END_OPACITY: f64 = 0.5;
/// Alpha of the action tint (red / green / amber) when the leave phase is complete.
pub const TINT_MAX_ALPHA: f64 = 0.35;

/// Undo (and an `OpFailed` revert): the row re-expands and slides back in.
pub const UNDO_SPRING: Spring = Spring {
    damping: 0.85,
    mass: 1.0,
    stiffness: 400.0,
};

/// Spring back of a touchpad swipe released before the commit threshold.
pub const SWIPE_SPRING: Spring = Spring {
    damping: 1.0,
    mass: 1.0,
    stiffness: 400.0,
};
/// A touchpad swipe commits when released past this fraction of the row width.
pub const SWIPE_COMMIT_FRACTION: f64 = 0.40;

/// Mark read: the unread dot fades and scales out, the subject eases to regular weight.
pub const MARK_READ_MS: u32 = 150;
/// Curve of the mark-read transition.
pub const MARK_READ_CURVE: Curve = Curve::EaseOutCubic;
/// Scale of the unread dot at the end of the mark-read transition.
pub const DOT_END_SCALE: f64 = 0.4;
/// Pango weight of an unread subject (bold).
pub const UNREAD_WEIGHT: i32 = 700;
/// Pango weight of a read subject (regular).
pub const READ_WEIGHT: i32 = 400;

/// New mail: the row expands from 0 height at the top.
pub const NEW_MAIL_EXPAND_MS: u32 = 220;
/// ... then its accent highlight fades out.
pub const NEW_MAIL_HIGHLIGHT_MS: u32 = 600;
/// Curve of the new-mail expand and highlight fade.
pub const NEW_MAIL_CURVE: Curve = Curve::EaseOutCubic;
/// Alpha of the accent highlight of a new row before it fades.
pub const HIGHLIGHT_MAX_ALPHA: f64 = 0.25;

/// Open message: the reader cross-fades.
pub const OPEN_CROSSFADE_MS: u32 = 150;

/// How long a fully removed row is remembered, so an undo can slide it back in from where it went.
/// After that an undo just re-expands the row. Twice the undo window covers late toasts.
pub const TOMBSTONE_MS: i64 = 2 * tailbox_core::UNDO_WINDOW_MS;

/// User motion preference, derived by the glue from the `gtk-enable-animations` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionPrefs {
    /// Animations on. When off every transition completes instantly.
    pub enabled: bool,
}

impl MotionPrefs {
    /// Animations on.
    pub const ENABLED: Self = Self { enabled: true };
    /// Reduced motion: every duration is 0.
    pub const REDUCED: Self = Self { enabled: false };

    /// The preference for the GTK setting `gtk-enable-animations` (the only place the glue reads
    /// it; it re-reads it on `notify::gtk-enable-animations`).
    ///
    /// ```
    /// use tailbox::motion::MotionPrefs;
    /// assert_eq!(MotionPrefs::from_enable_animations(false), MotionPrefs::REDUCED);
    /// ```
    pub const fn from_enable_animations(enabled: bool) -> Self {
        Self { enabled }
    }

    /// `ms` when animations are enabled, otherwise 0.
    ///
    /// ```
    /// use tailbox::motion::MotionPrefs;
    /// assert_eq!(MotionPrefs::ENABLED.ms(180), 180);
    /// assert_eq!(MotionPrefs::REDUCED.ms(180), 0);
    /// ```
    pub const fn ms(self, ms: u32) -> u32 {
        if self.enabled { ms } else { 0 }
    }

    /// Settle time of `spring` in ms, or 0 when animations are disabled.
    pub fn spring_ms(self, spring: Spring) -> u32 {
        if self.enabled { spring.settle_ms() } else { 0 }
    }
}

impl Default for MotionPrefs {
    fn default() -> Self {
        Self::ENABLED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_scaling() {
        assert_eq!(MotionPrefs::default(), MotionPrefs::ENABLED);
        assert_eq!(MotionPrefs::REDUCED.spring_ms(UNDO_SPRING), 0);
        assert!(MotionPrefs::ENABLED.spring_ms(UNDO_SPRING) > 0);
        assert_eq!(TOMBSTONE_MS, 10_000);
    }

    #[test]
    fn disabled_animations_make_every_duration_zero() {
        let off = MotionPrefs::from_enable_animations(false);
        assert_eq!(
            MotionPrefs::from_enable_animations(true),
            MotionPrefs::ENABLED
        );
        for ms in [
            DELETE_SLIDE_MS,
            ARCHIVE_SLIDE_MS,
            SPAM_FADE_MS,
            COLLAPSE_MS,
            MARK_READ_MS,
            NEW_MAIL_EXPAND_MS,
            NEW_MAIL_HIGHLIGHT_MS,
            OPEN_CROSSFADE_MS,
        ] {
            assert_eq!(off.ms(ms), 0);
        }
        assert_eq!(off.spring_ms(SWIPE_SPRING), 0);
    }

    #[test]
    fn spec_table_values() {
        assert_eq!(
            (DELETE_SLIDE_MS, ARCHIVE_SLIDE_MS, COLLAPSE_MS),
            (180, 180, 160)
        );
        assert_eq!(
            (SPAM_FADE_MS, MARK_READ_MS, OPEN_CROSSFADE_MS),
            (200, 150, 150)
        );
        assert_eq!((NEW_MAIL_EXPAND_MS, NEW_MAIL_HIGHLIGHT_MS), (220, 600));
        assert!((UNDO_SPRING.damping - 0.85).abs() < 1e-12);
        assert!((SWIPE_COMMIT_FRACTION - 0.4).abs() < 1e-12);
        assert!((SPAM_END_SCALE - 0.96).abs() < 1e-12);
    }
}
