//! Two-finger touchpad swipe on a row: the row follows the finger, revealing the action colour;
//! released past [`SWIPE_COMMIT_FRACTION`] of the width it commits (left = delete, right =
//! archive), otherwise it springs back with [`SWIPE_SPRING`]. Velocity is ignored on purpose.
//!
//! Glue: feed `GtkEventControllerScroll` horizontal deltas (in pixels, positive = the row moves
//! right) to [`SwipeModel::update`]; on scroll end call [`SwipeModel::release`]. A
//! [`SwipeRelease::Commit`] goes to [`MotionSet::start_from_swipe`](super::MotionSet::start_from_swipe)
//! together with the dispatch of the action.

use super::consts::{MotionPrefs, SWIPE_COMMIT_FRACTION, SWIPE_SPRING, TINT_MAX_ALPHA};
use super::model::{LeaveKind, RowVisual, Tint};
use tailbox_core::Timestamp;

/// Where the swipe is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeState {
    /// No swipe.
    Idle,
    /// Following the finger.
    Tracking {
        /// Accumulated offset in pixels (clamped to ± the width).
        offset_px: f64,
    },
    /// Released below the threshold: springing back to 0.
    SpringBack {
        /// When the spring started.
        start: Timestamp,
        /// Signed reveal fraction at release.
        from: f64,
    },
}

/// Result of lifting the fingers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeRelease {
    /// Past the threshold: dispatch `kind`; the leave animation continues from `reveal` (`0..=1`).
    Commit {
        /// Action to dispatch.
        kind: LeaveKind,
        /// Unsigned reveal fraction at release.
        reveal: f64,
    },
    /// Not far enough: the row springs back.
    SpringBack,
}

/// Swipe state of one row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwipeModel {
    state: SwipeState,
    width: f64,
    prefs: MotionPrefs,
}

impl SwipeModel {
    /// No swipe in progress.
    pub const fn new(prefs: MotionPrefs) -> Self {
        Self {
            state: SwipeState::Idle,
            width: 0.0,
            prefs,
        }
    }

    /// Current state.
    pub const fn state(&self) -> &SwipeState {
        &self.state
    }

    /// Change the motion preference.
    pub fn set_prefs(&mut self, prefs: MotionPrefs) {
        self.prefs = prefs;
    }

    /// Feed a horizontal delta in pixels for a row `width` pixels wide. Starts tracking if needed
    /// (also interrupting a spring back, from its current position).
    pub fn update(&mut self, dx: f64, width: f64, now: Timestamp) {
        let width = width.max(0.0);
        let base = match self.state {
            SwipeState::Tracking { offset_px } => offset_px,
            SwipeState::SpringBack { .. } => self.reveal(now) * width,
            SwipeState::Idle => 0.0,
        };
        self.width = width;
        self.state = SwipeState::Tracking {
            offset_px: (base + dx).clamp(-width, width),
        };
    }

    /// Signed reveal fraction (`-1..=1`, negative = left) at `now`.
    pub fn reveal(&self, now: Timestamp) -> f64 {
        match self.state {
            SwipeState::Idle => 0.0,
            SwipeState::Tracking { offset_px } => {
                if self.width > 0.0 {
                    offset_px / self.width
                } else {
                    0.0
                }
            }
            SwipeState::SpringBack { start, from } => {
                let settle = self.prefs.spring_ms(SWIPE_SPRING);
                from * SWIPE_SPRING.value_settled(elapsed(start, now), settle)
            }
        }
    }

    /// The action a release would commit right now, if the threshold is passed.
    pub fn armed(&self, now: Timestamp) -> Option<LeaveKind> {
        if !matches!(self.state, SwipeState::Tracking { .. }) {
            return None;
        }
        let r = self.reveal(now);
        if r <= -SWIPE_COMMIT_FRACTION {
            Some(LeaveKind::Delete)
        } else if r >= SWIPE_COMMIT_FRACTION {
            Some(LeaveKind::Archive)
        } else {
            None
        }
    }

    /// Lift the fingers. Committing returns the model to `Idle` (the row's [`MotionSet`]
    /// animation takes over); otherwise it springs back.
    ///
    /// [`MotionSet`]: super::MotionSet
    pub fn release(&mut self, now: Timestamp) -> SwipeRelease {
        if let Some(kind) = self.armed(now) {
            let reveal = self.reveal(now).abs();
            self.state = SwipeState::Idle;
            return SwipeRelease::Commit { kind, reveal };
        }
        self.cancel(now);
        SwipeRelease::SpringBack
    }

    /// Abandon the swipe (e.g. the pointer left): spring back from where the row is.
    pub fn cancel(&mut self, now: Timestamp) {
        if matches!(self.state, SwipeState::Tracking { .. }) {
            self.state = SwipeState::SpringBack {
                start: now,
                from: self.reveal(now),
            };
        }
    }

    /// When the spring back ends, if one runs.
    pub fn deadline(&self) -> Option<Timestamp> {
        match self.state {
            SwipeState::SpringBack { start, .. } => {
                Some(start.plus_millis(i64::from(self.prefs.spring_ms(SWIPE_SPRING))))
            }
            _ => None,
        }
    }

    /// Advance to `now`; returns `true` when a spring back just settled.
    pub fn tick(&mut self, now: Timestamp) -> bool {
        match self.deadline() {
            Some(end) if now >= end => {
                self.state = SwipeState::Idle;
                true
            }
            _ => false,
        }
    }

    /// True while the row is displaced (tracking or springing back).
    pub fn is_active(&self) -> bool {
        !matches!(self.state, SwipeState::Idle)
    }

    /// Visual of the row: follows the finger, action tint grows towards the threshold.
    pub fn visual(&self, now: Timestamp) -> RowVisual {
        let r = self.reveal(now);
        let kind = if r < 0.0 {
            LeaveKind::Delete
        } else {
            LeaveKind::Archive
        };
        let tint = if r == 0.0 {
            Tint::NONE
        } else {
            Tint {
                kind: kind.tint(),
                alpha: TINT_MAX_ALPHA * (r.abs() / SWIPE_COMMIT_FRACTION).min(1.0),
            }
        };
        RowVisual {
            translate_x_frac: r,
            tint,
            ..RowVisual::REST
        }
    }
}

fn elapsed(start: Timestamp, now: Timestamp) -> u32 {
    let ms = now.as_millis().saturating_sub(start.as_millis()).max(0);
    u32::try_from(ms).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::model::TintKind;

    const W: f64 = 400.0;

    fn t(ms: i64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn follows_finger_and_commits_left_as_delete() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        assert!(!s.is_active());
        assert_eq!(s.visual(t(0)), RowVisual::REST);
        s.update(-100.0, W, t(0));
        assert!(close(s.reveal(t(0)), -0.25));
        assert_eq!(s.armed(t(0)), None);
        let v = s.visual(t(0));
        assert!(close(v.translate_x_frac, -0.25));
        assert_eq!(v.tint.kind, TintKind::Delete);
        s.update(-80.0, W, t(10));
        assert_eq!(s.armed(t(10)), Some(LeaveKind::Delete));
        assert!(close(s.visual(t(10)).tint.alpha, TINT_MAX_ALPHA));
        let r = s.release(t(20));
        assert_eq!(
            r,
            SwipeRelease::Commit {
                kind: LeaveKind::Delete,
                reveal: 0.45
            }
        );
        assert_eq!(*s.state(), SwipeState::Idle);
    }

    #[test]
    fn commits_right_as_archive_and_clamps_to_width() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.update(1000.0, W, t(0));
        assert!(close(s.reveal(t(0)), 1.0));
        assert_eq!(s.visual(t(0)).tint.kind, TintKind::Archive);
        assert_eq!(
            s.release(t(0)),
            SwipeRelease::Commit {
                kind: LeaveKind::Archive,
                reveal: 1.0
            }
        );
    }

    #[test]
    fn exact_threshold_commits() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.update(160.0, W, t(0));
        assert_eq!(s.armed(t(0)), Some(LeaveKind::Archive));
    }

    #[test]
    fn below_threshold_springs_back_and_settles() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.update(120.0, W, t(0));
        assert_eq!(s.release(t(0)), SwipeRelease::SpringBack);
        assert!(s.is_active());
        assert_eq!(s.armed(t(0)), None);
        assert!(close(s.reveal(t(0)), 0.3));
        let end = s.deadline().expect("spring running");
        let mid = s.reveal(t(30));
        assert!(mid > 0.0 && mid < 0.3);
        // Critically damped: never crosses to the other side.
        assert!((0..=end.as_millis()).all(|ms| s.reveal(t(ms)) >= 0.0));
        assert!(!s.tick(t(end.as_millis() - 1)));
        assert!(s.tick(end));
        assert!(!s.is_active());
        assert!(!s.tick(end));
        assert_eq!(s.deadline(), None);
    }

    #[test]
    fn regrab_during_spring_back_continues_from_current_position() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.update(-120.0, W, t(0));
        s.release(t(0));
        let at = s.reveal(t(20));
        s.update(0.0, W, t(20));
        assert!(close(s.reveal(t(20)), at));
    }

    #[test]
    fn cancel_only_affects_tracking_and_zero_width_is_safe() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.cancel(t(0));
        assert_eq!(*s.state(), SwipeState::Idle);
        s.update(50.0, 0.0, t(0));
        assert!(close(s.reveal(t(0)), 0.0));
        assert_eq!(s.visual(t(0)).tint, Tint::NONE);
        s.update(10.0, -5.0, t(0));
        assert!(close(s.reveal(t(0)), 0.0));
    }

    #[test]
    fn reduced_motion_springs_back_instantly() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.set_prefs(MotionPrefs::REDUCED);
        s.update(100.0, W, t(5));
        assert!(
            close(s.reveal(t(5)), 0.25),
            "finger tracking is not an animation"
        );
        assert_eq!(s.release(t(5)), SwipeRelease::SpringBack);
        assert!(close(s.reveal(t(5)), 0.0));
        assert_eq!(s.deadline(), Some(t(5)));
        assert!(s.tick(t(5)));
    }

    #[test]
    fn clock_going_backwards_reads_as_zero_elapsed() {
        let mut s = SwipeModel::new(MotionPrefs::ENABLED);
        s.update(100.0, W, t(100));
        s.release(t(100));
        assert!(close(s.reveal(t(50)), 0.25));
    }
}
