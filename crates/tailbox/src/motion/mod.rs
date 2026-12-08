//! Motion (DESIGN.md §2.8): pure animation models, tested with a fake clock.
//!
//! - [`consts`]: every duration / curve / magnitude of the spec table, and [`MotionPrefs`].
//! - [`easing`]: easing curves and a damped spring as pure functions.
//! - [`model`]: per-row state machines ([`RowMotion`]) and the per-list [`MotionSet`].
//! - [`swipe`]: the touchpad swipe ([`SwipeModel`]).
//! - [`transitions`]: mark read ([`ReadTransition`]) and the reader [`Crossfade`].
//!
//! Nothing here touches GTK; the glue in `ui` applies the resulting visuals to widgets.

pub mod consts;
pub mod easing;
pub mod model;
pub mod swipe;
pub mod transitions;

pub use consts::MotionPrefs;
pub use model::{
    LeaveKind, MotionEvent, MotionSet, Phase, Removal, RowEvent, RowMotion, RowVisual, Tint,
    TintKind,
};
pub use swipe::{SwipeModel, SwipeRelease, SwipeState};
pub use transitions::{Crossfade, ReadTransition, ReadVisual};
