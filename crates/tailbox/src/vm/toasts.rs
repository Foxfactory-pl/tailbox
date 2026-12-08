//! Toasts: titles and Undo buttons derived from the core `toasts` state, and the sync between
//! that state and the `AdwToast`s on screen.
//!
//! Only one action's toasts exist at a time: core replaces the toasts of earlier steps when a
//! new one is pushed (a replaced undo toast commits its op), so [`toast_sync`] dismisses the old
//! toast and shows the new one, and [`latest_undo`] is the only undoable action.
//!
//! Core owns the lifetime: an undo toast lives until its op leaves the undo window
//! ([`tailbox_core::UNDO_WINDOW_MS`], 5 s; `Action::Tick` removes it) and other toasts for
//! [`tailbox_core::state::TOAST_MS`]. The widgets show toasts with an infinite timeout and only
//! mirror the state: [`toast_sync`] says which to add and which to dismiss, and a toast the user
//! closes is reported back with `Action::DismissToast`.

use super::actions::role_of;
use crate::Snapshot;
use tailbox_core::state::{Toast, ToastId};
use tailbox_core::{MailboxRole, OpId, OpKind};

/// Label of the undo button.
pub const UNDO_LABEL: &str = "Undo";

/// One toast as the widgets show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastVm {
    /// Core id (for `Action::DismissToast`).
    pub id: ToastId,
    /// Title, e.g. "Moved to Trash" or "3 messages archived".
    pub title: String,
    /// The op an "Undo" button reverts (`Action::Undo`).
    pub undo: Option<OpId>,
}

impl ToastVm {
    /// Button label, if the toast has a button.
    pub const fn button_label(&self) -> Option<&'static str> {
        if self.undo.is_some() {
            Some(UNDO_LABEL)
        } else {
            None
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_lowercase().chain(chars).collect::<String>()
    })
}

fn title(snap: &Snapshot, t: &Toast) -> String {
    let Some(op) = t.op_id.and_then(|id| snap.app.pending_op(id)) else {
        return t.text.clone();
    };
    let permanent = op.op.kind == OpKind::Delete
        && !op.op.targets.is_empty()
        && op
            .op
            .targets
            .iter()
            .all(|id| role_of(snap, id) == Some(MailboxRole::Trash));
    let base = if permanent {
        "Deleted permanently"
    } else {
        t.text.as_str()
    };
    match op.op.targets.len() {
        0 | 1 => base.to_owned(),
        n => format!("{n} messages {}", lower_first(base)),
    }
}

/// The toasts to show, oldest first.
pub fn toast_vms(snap: &Snapshot) -> Vec<ToastVm> {
    snap.app
        .toasts
        .iter()
        .map(|t| ToastVm {
            id: t.id,
            title: title(snap, t),
            undo: t.op_id,
        })
        .collect()
}

/// The newest toast's op that can still be undone (`Ctrl+Z`).
pub fn latest_undo(snap: &Snapshot) -> Option<OpId> {
    snap.app.toasts.iter().rev().find_map(|t| t.op_id)
}

/// What the widgets must change so the screen matches the state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToastSync {
    /// Shown toasts that left the state (expired, undone, committed): dismiss them.
    pub dismiss: Vec<ToastId>,
    /// New toasts to show.
    pub show: Vec<ToastVm>,
}

/// Compare the ids on screen with the state.
pub fn toast_sync(shown: &[ToastId], vms: &[ToastVm]) -> ToastSync {
    ToastSync {
        dismiss: shown
            .iter()
            .filter(|id| !vms.iter().any(|v| &v.id == *id))
            .copied()
            .collect(),
        show: vms
            .iter()
            .filter(|v| !shown.contains(&v.id))
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::FolderInfo;
    use crate::testutil::{account, summary};
    use tailbox_core::{AccountId, Action, Mailbox, MessageId, Timestamp, UNDO_WINDOW_MS, reduce};

    fn id(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    fn snap(role: MailboxRole) -> Snapshot {
        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work")]),
        );
        reduce(
            &mut s.app,
            Action::HeadersSynced {
                account: AccountId::new("a"),
                mailbox: "INBOX".into(),
                messages: (1..=3)
                    .map(|u| summary("a", u, i64::from(u), "s"))
                    .collect(),
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        );
        s.folders.insert(
            AccountId::new("a"),
            vec![FolderInfo {
                mailbox: Mailbox::new(AccountId::new("a"), "INBOX", role),
                unread: 0,
                total: 0,
            }],
        );
        s
    }

    fn op(s: &mut Snapshot, kind: OpKind, targets: Vec<MessageId>) {
        reduce(
            &mut s.app,
            Action::Op {
                kind,
                targets,
                now: Timestamp::from_secs(10),
            },
        );
    }

    #[test]
    fn undo_toast_has_title_and_button() {
        let mut s = snap(MailboxRole::Inbox);
        op(&mut s, OpKind::Delete, vec![id(1)]);
        let vms = toast_vms(&s);
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].title, "Moved to Trash");
        assert_eq!(vms[0].button_label(), Some("Undo"));
        assert_eq!(latest_undo(&s), vms[0].undo);
    }

    #[test]
    fn several_targets_are_counted() {
        let mut s = snap(MailboxRole::Inbox);
        op(&mut s, OpKind::Archive, vec![id(1), id(2)]);
        assert_eq!(toast_vms(&s)[0].title, "2 messages archived");
    }

    #[test]
    fn deleting_in_trash_says_permanently() {
        let mut s = snap(MailboxRole::Trash);
        op(&mut s, OpKind::Delete, vec![id(1)]);
        assert_eq!(toast_vms(&s)[0].title, "Deleted permanently");
        op(&mut s, OpKind::Delete, vec![id(2), id(3)]);
        let vms = toast_vms(&s);
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].title, "2 messages deleted permanently");
    }

    #[test]
    fn error_toast_after_permanent_failure_has_no_button() {
        let mut s = snap(MailboxRole::Inbox);
        op(&mut s, OpKind::Spam, vec![id(1)]);
        let op_id = s.app.pending_ops[0].op.id;
        reduce(
            &mut s.app,
            Action::Tick(Timestamp::from_secs(10).plus_millis(UNDO_WINDOW_MS)),
        );
        assert!(toast_vms(&s).is_empty(), "undo toast ends with the window");
        reduce(
            &mut s.app,
            Action::OpFailed {
                op: op_id,
                retryable: false,
                error: "no Junk folder".into(),
            },
        );
        let vms = toast_vms(&s);
        assert_eq!(vms[0].title, "Marked as spam failed: no Junk folder");
        assert_eq!(vms[0].button_label(), None);
        assert_eq!(latest_undo(&s), None);
    }

    #[test]
    fn a_new_action_replaces_the_toast_and_only_it_is_undoable() {
        let mut s = snap(MailboxRole::Inbox);
        op(&mut s, OpKind::Archive, vec![id(1), id(2)]);
        let first = toast_vms(&s);
        op(&mut s, OpKind::Delete, vec![id(3)]);
        let vms = toast_vms(&s);
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].title, "Moved to Trash");
        // Ctrl+Z undoes the newest, the only undoable one.
        assert_eq!(latest_undo(&s), vms[0].undo);
        assert_ne!(first[0].undo, vms[0].undo);
        // The screen swaps the old toast for the new one.
        let sync = toast_sync(&[first[0].id], &vms);
        assert_eq!(sync.dismiss, vec![first[0].id]);
        assert_eq!(sync.show, vms);
    }

    #[test]
    fn an_error_toast_replacing_an_undo_toast_leaves_nothing_to_undo() {
        let mut s = snap(MailboxRole::Inbox);
        op(&mut s, OpKind::Delete, vec![id(1)]);
        reduce(
            &mut s.app,
            Action::SyncFailed {
                account: AccountId::new("a"),
                error: "boom".into(),
            },
        );
        let vms = toast_vms(&s);
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].title, "Sync failed: boom");
        assert_eq!(latest_undo(&s), None);
    }

    #[test]
    fn sync_adds_and_dismisses() {
        let vm = |n| ToastVm {
            id: ToastId(n),
            title: String::new(),
            undo: None,
        };
        let sync = toast_sync(&[ToastId(1), ToastId(2)], &[vm(2), vm(3)]);
        assert_eq!(sync.dismiss, vec![ToastId(1)]);
        assert_eq!(sync.show, vec![vm(3)]);
        assert_eq!(toast_sync(&[], &[]), ToastSync::default());
    }

    #[test]
    fn lower_first_handles_empty_and_unicode() {
        assert_eq!(lower_first(""), "");
        assert_eq!(lower_first("Łódź"), "łódź");
    }
}
