//! View-models: pure functions from a [`Snapshot`](crate::Snapshot) to display data.
//!
//! Nothing in here touches GTK. Widgets read these structs and forward user intents as core
//! `Action`s, so all presentation logic (which rows, which labels, which icon) is unit-tested
//! without a display.

pub mod actions;
pub mod colors;
pub mod compose;
pub mod compose_open;
pub mod diff;
pub mod empty;
pub mod format;
pub mod list;
pub mod list_motion;
pub mod notify;
pub mod prefs;
pub mod reader;
pub mod reveal;
pub mod search;
pub mod selection;
pub mod setup;
pub mod shortcuts;
pub mod sidebar;
pub mod toasts;

pub use colors::{ACCOUNT_COLORS, account_color_index, initials};
pub use empty::{EmptyKind, EmptyPage};
pub use format::TimeCtx;
pub use list::{ListVm, RowVm, list_vm, neighbour};
pub use reader::{BlockVm, ChipVm, MessageVm, ReaderVm, reader_vm};
pub use sidebar::{AccountVm, FolderRowVm, NavRow, SidebarVm, indexing_label, sidebar_vm};
