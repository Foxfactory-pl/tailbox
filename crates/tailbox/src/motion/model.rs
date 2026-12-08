//! Per-row animation state machines for delete / archive / spam, undo and new mail.
//!
//! ```text
//!                 start(kind)                 leave ms            COLLAPSE_MS
//!   ┌──────┐  ─────────────────►  ┌─────────┐ ──────► ┌────────────┐ ──────► ┌─────────┐
//!   │ Idle │                      │ Leaving │         │ Collapsing │         │ Removed │ (tombstone,
//!   └──────┘  ◄──────┐            └─────────┘         └────────────┘         └─────────┘  TOMBSTONE_MS)
//!     ▲  │           │ spring          │ undo/revert       │ undo/revert          │ undo/revert
//!     │  │ insert    │ settled         ▼                   ▼                      ▼
//!     │  ▼           │            ┌──────────────────────────────────────────────────┐
//!   ┌──────────┐     └────────────│ Undoing  (spring back from the current visual)   │
//!   │ Entering │                  └──────────────────────────────────────────────────┘
//!   └──────────┘  expand + highlight done ──► Idle        start(kind) on Undoing/Entering ──► Leaving
//! ```
//!
//! - `Leaving`: delete slides left (red), archive slides right (green), spam fades to amber and
//!   shrinks to 96 %. `Collapsing`: the height goes to 0. Reaching `Removed` emits
//!   [`MotionEvent::Removed`]: only then does the glue drop the row from its list model.
//! - `Undoing` (undo toast or `OpFailed` revert) springs back from wherever the row is, including
//!   from `Removed` (the row is re-inserted at height 0). It emits [`MotionEvent::Settled`].
//! - `Entering` (new mail) expands from 0 and fades an accent highlight; also emits `Settled`.
//! - A second `start` on a row that is already leaving is ignored; `start` while `Entering` or
//!   `Undoing` leaves from the current visual.
//!
//! Time is explicit: every call takes `now` (a [`Timestamp`] from the [`tailbox_core::Clock`] port),
//! so tests drive the models with a fake clock. Phase boundaries are exact (`start + duration`), so
//! a coarse tick replays the timeline faithfully; with [`MotionPrefs::REDUCED`] all durations are 0
//! and one tick runs every machine to its final state.

use super::consts::{
    ARCHIVE_SLIDE_MS, COLLAPSE_CURVE, COLLAPSE_MS, DELETE_SLIDE_MS, HIGHLIGHT_MAX_ALPHA,
    LEAVE_CURVE, MotionPrefs, NEW_MAIL_CURVE, NEW_MAIL_EXPAND_MS, NEW_MAIL_HIGHLIGHT_MS,
    SPAM_END_OPACITY, SPAM_END_SCALE, SPAM_FADE_MS, TINT_MAX_ALPHA, TOMBSTONE_MS, UNDO_SPRING,
};
use super::easing::{lerp, progress};
use std::collections::BTreeMap;
use tailbox_core::{MessageId, OpKind, Timestamp};

/// The action that makes a row leave the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LeaveKind {
    /// Slide left, red tint.
    Delete,
    /// Slide right, green tint.
    Archive,
    /// Fade to amber, shrink to 96 %.
    Spam,
}

impl LeaveKind {
    /// The animated kind of a core operation, if it makes rows leave the list.
    pub const fn from_op(op: &OpKind) -> Option<Self> {
        match op {
            OpKind::Delete => Some(Self::Delete),
            OpKind::Archive => Some(Self::Archive),
            OpKind::Spam => Some(Self::Spam),
            _ => None,
        }
    }

    /// Spec duration of the leave phase (before scaling by [`MotionPrefs`]).
    pub const fn leave_ms(self) -> u32 {
        match self {
            Self::Delete => DELETE_SLIDE_MS,
            Self::Archive => ARCHIVE_SLIDE_MS,
            Self::Spam => SPAM_FADE_MS,
        }
    }

    /// Tint of the row while leaving.
    pub const fn tint(self) -> TintKind {
        match self {
            Self::Delete => TintKind::Delete,
            Self::Archive => TintKind::Archive,
            Self::Spam => TintKind::Spam,
        }
    }
}

/// Which colour overlays the row; the glue maps it to a CSS class (`error`, `success`, `warning`,
/// `accent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TintKind {
    /// No overlay.
    None,
    /// Red.
    Delete,
    /// Green.
    Archive,
    /// Amber.
    Spam,
    /// Accent colour (new mail).
    Highlight,
}

/// A colour overlay and its alpha (`0..=1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tint {
    /// Colour.
    pub kind: TintKind,
    /// Alpha of the overlay.
    pub alpha: f64,
}

impl Tint {
    /// No overlay.
    pub const NONE: Self = Self {
        kind: TintKind::None,
        alpha: 0.0,
    };
}

/// What the glue applies to a row widget each frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowVisual {
    /// Horizontal offset as a fraction of the row width; negative is left.
    pub translate_x_frac: f64,
    /// Colour overlay.
    pub tint: Tint,
    /// Widget opacity.
    pub opacity: f64,
    /// Uniform scale around the centre.
    pub scale: f64,
    /// Fraction of the natural height the row occupies (`0..=1`).
    pub height_frac: f64,
}

impl RowVisual {
    /// A row at rest.
    pub const REST: Self = Self {
        translate_x_frac: 0.0,
        tint: Tint::NONE,
        opacity: 1.0,
        scale: 1.0,
        height_frac: 1.0,
    };

    /// A row that has left the list completely.
    pub fn gone(kind: LeaveKind) -> Self {
        Amounts::leave(kind, 1.0, 0.0).visual()
    }
}

/// Phase of one row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// At rest; nothing to animate.
    Idle,
    /// New mail: expanding, then fading the highlight.
    Entering {
        /// Phase start.
        start: Timestamp,
    },
    /// Sliding / fading out.
    Leaving {
        /// Why.
        kind: LeaveKind,
        /// Phase start.
        start: Timestamp,
        /// Leave progress at the start (a committed swipe starts part-way).
        slide_from: f64,
        /// Height fraction held during the phase.
        height: f64,
    },
    /// Height collapsing to 0.
    Collapsing {
        /// Why.
        kind: LeaveKind,
        /// Phase start.
        start: Timestamp,
        /// Height fraction at the start.
        height_from: f64,
    },
    /// Springing back to rest after undo or a failed operation.
    Undoing {
        /// What is being undone (gives the direction and tint).
        kind: LeaveKind,
        /// Phase start.
        start: Timestamp,
        /// Leave progress at the start.
        slide_from: f64,
        /// Height fraction at the start.
        height_from: f64,
    },
    /// Fully gone; kept as a tombstone so an undo can bring it back from the right side.
    Removed {
        /// Why.
        kind: LeaveKind,
        /// When it was removed.
        at: Timestamp,
    },
}

/// What a finished state machine tells the glue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MotionEvent {
    /// The collapse finished: remove the row from the list model now.
    Removed(MessageId),
    /// The row is back at rest (undo or new mail finished): stop applying visuals.
    Settled(MessageId),
}

/// Terminal transition of a single [`RowMotion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowEvent {
    /// Reached [`Phase::Removed`].
    Removed,
    /// Back to [`Phase::Idle`].
    Settled,
}

/// What the glue must do when the snapshot no longer contains a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Remove the row from the list model right away (no animation was running).
    Instant,
    /// Keep the row: it is animating out and [`MotionEvent::Removed`] follows.
    Deferred,
}

/// Animation amounts from which a [`RowVisual`] is derived.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Amounts {
    kind: Option<LeaveKind>,
    /// Leave progress: 0 at rest, 1 fully slid / faded (may dip below 0 during the spring).
    slide: f64,
    height: f64,
    highlight: f64,
}

impl Amounts {
    const REST: Self = Self {
        kind: None,
        slide: 0.0,
        height: 1.0,
        highlight: 0.0,
    };

    const fn leave(kind: LeaveKind, slide: f64, height: f64) -> Self {
        Self {
            kind: Some(kind),
            slide,
            height,
            highlight: 0.0,
        }
    }

    fn visual(self) -> RowVisual {
        let height_frac = self.height.clamp(0.0, 1.0);
        let Some(kind) = self.kind else {
            let tint = if self.highlight > 0.0 {
                Tint {
                    kind: TintKind::Highlight,
                    alpha: HIGHLIGHT_MAX_ALPHA * self.highlight.min(1.0),
                }
            } else {
                Tint::NONE
            };
            return RowVisual {
                tint,
                height_frac,
                ..RowVisual::REST
            };
        };
        let s = self.slide;
        let tint = if s > 0.0 {
            Tint {
                kind: kind.tint(),
                alpha: TINT_MAX_ALPHA * s.min(1.0),
            }
        } else {
            Tint::NONE
        };
        match kind {
            LeaveKind::Delete | LeaveKind::Archive => RowVisual {
                translate_x_frac: if kind == LeaveKind::Delete { -s } else { s },
                tint,
                height_frac,
                ..RowVisual::REST
            },
            LeaveKind::Spam => RowVisual {
                translate_x_frac: 0.0,
                tint,
                opacity: lerp(1.0, SPAM_END_OPACITY, s).clamp(0.0, 1.0),
                scale: lerp(1.0, SPAM_END_SCALE, s),
                height_frac,
            },
        }
    }
}

/// Milliseconds from `start` to `now`, saturating (a clock going backwards reads as 0).
fn elapsed(start: Timestamp, now: Timestamp) -> u32 {
    let ms = now.as_millis().saturating_sub(start.as_millis()).max(0);
    u32::try_from(ms).unwrap_or(u32::MAX)
}

fn after(t: Timestamp, ms: u32) -> Timestamp {
    t.plus_millis(i64::from(ms))
}

/// The state machine of one row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowMotion {
    phase: Phase,
}

impl Default for RowMotion {
    fn default() -> Self {
        Self::idle()
    }
}

impl RowMotion {
    /// A row at rest.
    pub const fn idle() -> Self {
        Self { phase: Phase::Idle }
    }

    /// Current phase.
    pub const fn phase(&self) -> &Phase {
        &self.phase
    }

    /// True while leaving or collapsing: the row must stay in the list model even though the
    /// snapshot no longer has it.
    pub const fn holds_row(&self) -> bool {
        matches!(self.phase, Phase::Leaving { .. } | Phase::Collapsing { .. })
    }

    /// True while something moves (any phase except `Idle` and `Removed`).
    pub const fn is_animating(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Removed { .. })
    }

    /// Start leaving. `slide_from` (`0..=1`) is where a committed swipe left the row. Returns
    /// `false` (and changes nothing) if the row is already leaving, collapsing or removed.
    pub fn start(
        &mut self,
        kind: LeaveKind,
        now: Timestamp,
        slide_from: f64,
        prefs: MotionPrefs,
    ) -> bool {
        let (slide_from, height) = match self.phase {
            Phase::Idle => (slide_from, 1.0),
            Phase::Entering { .. } => (slide_from, self.amounts(now, prefs).height),
            Phase::Undoing { kind: was, .. } => {
                let a = self.amounts(now, prefs);
                let slide = if was == kind { a.slide } else { 0.0 };
                (slide.max(slide_from), a.height)
            }
            Phase::Leaving { .. } | Phase::Collapsing { .. } | Phase::Removed { .. } => {
                return false;
            }
        };
        self.phase = Phase::Leaving {
            kind,
            start: now,
            slide_from: slide_from.clamp(0.0, 1.0),
            height: height.clamp(0.0, 1.0),
        };
        true
    }

    /// Undo / revert: spring back from the current visual. A row in `Idle` is treated as
    /// re-inserted from nowhere (re-expand only). Returns `false` while `Entering` or already
    /// `Undoing`.
    pub fn undo(&mut self, now: Timestamp, prefs: MotionPrefs) -> bool {
        let (kind, slide_from, height_from) = match self.phase {
            Phase::Idle => (LeaveKind::Delete, 0.0, 0.0),
            Phase::Leaving { kind, .. } | Phase::Collapsing { kind, .. } => {
                let a = self.amounts(now, prefs);
                (kind, a.slide, a.height)
            }
            Phase::Removed { kind, .. } => (kind, 1.0, 0.0),
            Phase::Entering { .. } | Phase::Undoing { .. } => return false,
        };
        self.phase = Phase::Undoing {
            kind,
            start: now,
            slide_from,
            height_from,
        };
        true
    }

    /// New mail: expand from 0 with a highlight. Only from `Idle` or `Removed`.
    pub fn insert(&mut self, now: Timestamp) -> bool {
        if matches!(self.phase, Phase::Idle | Phase::Removed { .. }) {
            self.phase = Phase::Entering { start: now };
            true
        } else {
            false
        }
    }

    /// When the current phase ends, if it is animating.
    pub fn deadline(&self, prefs: MotionPrefs) -> Option<Timestamp> {
        match self.phase {
            Phase::Idle | Phase::Removed { .. } => None,
            Phase::Entering { start } => Some(after(start, entering_ms(prefs))),
            Phase::Leaving { kind, start, .. } => Some(after(start, prefs.ms(kind.leave_ms()))),
            Phase::Collapsing { start, .. } => Some(after(start, prefs.ms(COLLAPSE_MS))),
            Phase::Undoing { start, .. } => Some(after(start, prefs.spring_ms(UNDO_SPRING))),
        }
    }

    /// Advance through every phase that has ended by `now`; report reaching `Removed` or `Idle`.
    pub fn step(&mut self, now: Timestamp, prefs: MotionPrefs) -> Option<RowEvent> {
        loop {
            let end = self.deadline(prefs)?;
            if now < end {
                return None;
            }
            match self.phase {
                Phase::Leaving { kind, height, .. } => {
                    self.phase = Phase::Collapsing {
                        kind,
                        start: end,
                        height_from: height,
                    };
                }
                Phase::Collapsing { kind, .. } => {
                    self.phase = Phase::Removed { kind, at: end };
                    return Some(RowEvent::Removed);
                }
                // Entering or Undoing (deadline() is None for the rest).
                _ => {
                    self.phase = Phase::Idle;
                    return Some(RowEvent::Settled);
                }
            }
        }
    }

    /// The visual at `now` within the current phase (progress clamped to the phase end).
    pub fn visual(&self, now: Timestamp, prefs: MotionPrefs) -> RowVisual {
        self.amounts(now, prefs).visual()
    }

    fn amounts(&self, now: Timestamp, prefs: MotionPrefs) -> Amounts {
        match self.phase {
            Phase::Idle => Amounts::REST,
            Phase::Entering { start } => {
                let t = elapsed(start, now);
                let expand = prefs.ms(NEW_MAIL_EXPAND_MS);
                let fade = prefs.ms(NEW_MAIL_HIGHLIGHT_MS);
                let fade_t = t.saturating_sub(expand);
                let fade_p = if t < expand {
                    0.0
                } else {
                    progress(fade_t, fade)
                };
                Amounts {
                    kind: None,
                    slide: 0.0,
                    height: NEW_MAIL_CURVE.at(t, expand),
                    highlight: 1.0 - NEW_MAIL_CURVE.apply(fade_p),
                }
            }
            Phase::Leaving {
                kind,
                start,
                slide_from,
                height,
            } => {
                let p = LEAVE_CURVE.at(elapsed(start, now), prefs.ms(kind.leave_ms()));
                Amounts::leave(kind, lerp(slide_from, 1.0, p), height)
            }
            Phase::Collapsing {
                kind,
                start,
                height_from,
            } => {
                let p = COLLAPSE_CURVE.at(elapsed(start, now), prefs.ms(COLLAPSE_MS));
                Amounts::leave(kind, 1.0, height_from * (1.0 - p))
            }
            Phase::Undoing {
                kind,
                start,
                slide_from,
                height_from,
            } => {
                let settle = prefs.spring_ms(UNDO_SPRING);
                let s = UNDO_SPRING.value_settled(elapsed(start, now), settle);
                Amounts::leave(kind, slide_from * s, 1.0 - (1.0 - height_from) * s)
            }
            Phase::Removed { kind, .. } => Amounts::leave(kind, 1.0, 0.0),
        }
    }
}

const fn entering_ms(prefs: MotionPrefs) -> u32 {
    prefs.ms(NEW_MAIL_EXPAND_MS) + prefs.ms(NEW_MAIL_HIGHLIGHT_MS)
}

/// All animating rows of a message list, keyed by [`MessageId`].
///
/// Glue protocol: call the input methods when the user acts or the snapshot changes, then
/// [`tick`](Self::tick) from a frame-clock tick callback while [`is_animating`](Self::is_animating)
/// (or a timeout at [`next_deadline`](Self::next_deadline)), apply [`visual`](Self::visual) to
/// each bound row, and act on the returned [`MotionEvent`]s.
#[derive(Debug, Clone, Default)]
pub struct MotionSet {
    rows: BTreeMap<MessageId, RowMotion>,
    prefs: MotionPrefs,
}

impl MotionSet {
    /// Empty set.
    pub fn new(prefs: MotionPrefs) -> Self {
        Self {
            rows: BTreeMap::new(),
            prefs,
        }
    }

    /// Current preference.
    pub const fn prefs(&self) -> MotionPrefs {
        self.prefs
    }

    /// Change the preference (e.g. `gtk-enable-animations` toggled). Turning motion off finishes
    /// every running animation on the next tick.
    pub fn set_prefs(&mut self, prefs: MotionPrefs) {
        self.prefs = prefs;
    }

    /// Start a leave animation for `id`. Ignored (returns `false`) if it is already leaving.
    pub fn start(&mut self, kind: LeaveKind, id: &MessageId, now: Timestamp) -> bool {
        self.start_from_swipe(kind, id, now, 0.0)
    }

    /// Start a leave animation that continues from a committed swipe at `reveal` (`0..=1`).
    pub fn start_from_swipe(
        &mut self,
        kind: LeaveKind,
        id: &MessageId,
        now: Timestamp,
        reveal: f64,
    ) -> bool {
        let prefs = self.prefs;
        self.rows
            .entry(id.clone())
            .or_default()
            .start(kind, now, reveal.abs(), prefs)
    }

    /// Undo: bring `id` back (from leaving, collapsing or removed; an unknown id re-expands).
    pub fn undo(&mut self, id: &MessageId, now: Timestamp) -> bool {
        let prefs = self.prefs;
        self.rows.entry(id.clone()).or_default().undo(now, prefs)
    }

    /// `OpFailed`: the operation was rolled back; same animation as [`undo`](Self::undo).
    pub fn revert(&mut self, id: &MessageId, now: Timestamp) -> bool {
        self.undo(id, now)
    }

    /// New mail arrived at `id`: expand it with a highlight.
    pub fn insert(&mut self, id: &MessageId, now: Timestamp) -> bool {
        self.rows.entry(id.clone()).or_default().insert(now)
    }

    /// The snapshot dropped `id`. Keep the row while it animates out, otherwise remove it now
    /// (and forget any entering / undoing animation).
    pub fn sync_removed(&mut self, id: &MessageId) -> Removal {
        match self.rows.get(id).map(RowMotion::phase) {
            Some(Phase::Leaving { .. } | Phase::Collapsing { .. }) => Removal::Deferred,
            Some(Phase::Removed { .. }) | None => Removal::Instant,
            Some(_) => {
                self.rows.remove(id);
                Removal::Instant
            }
        }
    }

    /// True while `id` must stay in the list model although the snapshot no longer has it.
    pub fn holds_row(&self, id: &MessageId) -> bool {
        self.rows.get(id).is_some_and(RowMotion::holds_row)
    }

    /// Advance every row to `now`. Events are ordered by id. Settled rows are dropped; removed
    /// rows stay as tombstones for [`TOMBSTONE_MS`].
    pub fn tick(&mut self, now: Timestamp) -> Vec<MotionEvent> {
        let prefs = self.prefs;
        let mut events = Vec::new();
        self.rows.retain(|id, row| {
            match row.step(now, prefs) {
                Some(RowEvent::Removed) => events.push(MotionEvent::Removed(id.clone())),
                Some(RowEvent::Settled) => {
                    events.push(MotionEvent::Settled(id.clone()));
                    return false;
                }
                None => {}
            }
            match row.phase {
                Phase::Removed { at, .. } => now < at.plus_millis(TOMBSTONE_MS),
                Phase::Idle => false,
                _ => true,
            }
        });
        events
    }

    /// Visual of `id` at `now` ([`RowVisual::REST`] for rows that are not animating).
    pub fn visual(&self, id: &MessageId, now: Timestamp) -> RowVisual {
        self.rows
            .get(id)
            .map_or(RowVisual::REST, |r| r.visual(now, self.prefs))
    }

    /// Phase of `id`, if tracked.
    pub fn phase(&self, id: &MessageId) -> Option<&Phase> {
        self.rows.get(id).map(RowMotion::phase)
    }

    /// The earliest end of a running phase; `None` when nothing animates.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        self.rows
            .values()
            .filter_map(|r| r.deadline(self.prefs))
            .min()
    }

    /// True while any row animates.
    pub fn is_animating(&self) -> bool {
        self.rows.values().any(RowMotion::is_animating)
    }

    /// Drop all state of `id`.
    pub fn forget(&mut self, id: &MessageId) {
        self.rows.remove(id);
    }

    /// Drop everything (e.g. the folder changed).
    pub fn clear(&mut self) {
        self.rows.clear();
    }

    /// Number of tracked rows (animating rows and tombstones).
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// True when nothing is tracked.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[cfg(test)]
mod tests;
