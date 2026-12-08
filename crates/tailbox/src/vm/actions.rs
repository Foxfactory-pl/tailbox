//! Message actions (delete, archive, spam, not spam, mark read / unread): which ones a message
//! offers, and what invoking one turns into.
//!
//! The row context menu, the reader header bar and the keyboard all go through [`plan`]: it
//! drops targets that are no longer in the list, checks that the action applies, decides whether
//! a confirmation is needed (deleting inside Trash removes the message for good) and which
//! message to open next when the open one leaves the list. The glue only shows the dialog,
//! starts the leave animation and dispatches [`RunPlan::actions`].

use crate::Snapshot;
use crate::motion::LeaveKind;
use std::collections::HashSet;
use tailbox_core::{Action, Flags, MailboxRole, MessageId, MessageSummary, OpKind, Timestamp};

/// A user-facing message action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailAction {
    /// Move to Trash (or delete for good inside Trash).
    Delete,
    /// Move to Archive.
    Archive,
    /// Move to Junk.
    Spam,
    /// Move from Junk back to the inbox.
    NotSpam,
    /// Set `\Seen`.
    MarkRead,
    /// Clear `\Seen`.
    MarkUnread,
}

impl MailAction {
    /// Every action, in menu order.
    pub const ALL: [Self; 6] = [
        Self::Archive,
        Self::Delete,
        Self::Spam,
        Self::NotSpam,
        Self::MarkRead,
        Self::MarkUnread,
    ];

    /// The core operation.
    pub const fn op(self) -> OpKind {
        match self {
            Self::Delete => OpKind::Delete,
            Self::Archive => OpKind::Archive,
            Self::Spam => OpKind::Spam,
            Self::NotSpam => OpKind::NotSpam,
            Self::MarkRead => OpKind::MarkRead(true),
            Self::MarkUnread => OpKind::MarkRead(false),
        }
    }

    /// `GAction` name (used as `win.<name>` and `row.<name>`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Archive => "archive",
            Self::Spam => "spam",
            Self::NotSpam => "not-spam",
            Self::MarkRead => "mark-read",
            Self::MarkUnread => "mark-unread",
        }
    }

    /// Menu label (with mnemonic).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Delete => "_Delete",
            Self::Archive => "_Archive",
            Self::Spam => "Mark as _Spam",
            Self::NotSpam => "_Not Spam",
            Self::MarkRead => "Mark as _Read",
            Self::MarkUnread => "Mark as _Unread",
        }
    }

    /// Tooltip of the header bar button, with its always-on shortcut.
    pub const fn tooltip(self) -> &'static str {
        match self {
            Self::Delete => "Delete (Delete)",
            Self::Archive => "Archive",
            Self::Spam => "Mark as Spam",
            Self::NotSpam => "Not Spam",
            Self::MarkRead => "Mark as Read",
            Self::MarkUnread => "Mark as Unread",
        }
    }

    /// Symbolic icon.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Delete => "user-trash-symbolic",
            Self::Archive => "package-x-generic-symbolic",
            Self::Spam => "mail-mark-junk-symbolic",
            Self::NotSpam => "mail-mark-notjunk-symbolic",
            Self::MarkRead => "mail-read-symbolic",
            Self::MarkUnread => "mail-unread-symbolic",
        }
    }

    /// The action a committed touchpad swipe (or other leave animation) stands for.
    pub const fn from_leave(kind: LeaveKind) -> Self {
        match kind {
            LeaveKind::Delete => Self::Delete,
            LeaveKind::Archive => Self::Archive,
            LeaveKind::Spam => Self::Spam,
        }
    }

    /// Inverse of [`name`](Self::name).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name() == name)
    }
}

/// The messages the window-level actions (header bar, `Delete` key) apply to: the multi
/// selection if there is one, otherwise the open message.
pub fn selection_targets(snap: &Snapshot) -> Vec<MessageId> {
    let sel = &snap.app.selection;
    if sel.multi.is_empty() {
        sel.message.iter().cloned().collect()
    } else {
        sel.multi.clone()
    }
}

/// Role of the folder a message lives in, when the backend reported it.
pub fn role_of(snap: &Snapshot, id: &MessageId) -> Option<MailboxRole> {
    snap.folders
        .get(&id.account)
        .and_then(|f| f.iter().find(|i| i.mailbox.path == id.mailbox))
        .map(|i| i.mailbox.role)
}

/// Rows of the current list for `targets` (unknown and duplicate ids dropped, list order).
fn rows<'a>(snap: &'a Snapshot, targets: &[MessageId]) -> Vec<&'a MessageSummary> {
    let wanted: HashSet<&MessageId> = targets.iter().collect();
    snap.app
        .current_list()
        .map(|l| l.items.iter().filter(|m| wanted.contains(&m.id)).collect())
        .unwrap_or_default()
}

/// The actions that apply to `targets`, in menu order. Archive is hidden in Archive, Spam in
/// Junk, Not Spam everywhere but Junk; Mark read / unread need at least one unread / read row.
pub fn available(snap: &Snapshot, targets: &[MessageId]) -> Vec<MailAction> {
    let rows = rows(snap, targets);
    if rows.is_empty() {
        return Vec::new();
    }
    let roles: Vec<Option<MailboxRole>> = rows.iter().map(|m| role_of(snap, &m.id)).collect();
    let any = |r: MailboxRole| roles.contains(&Some(r));
    let all_junk = roles.iter().all(|r| *r == Some(MailboxRole::Junk));
    let any_unread = rows.iter().any(|m| !m.flags.contains(Flags::SEEN));
    let any_read = rows.iter().any(|m| m.flags.contains(Flags::SEEN));
    MailAction::ALL
        .into_iter()
        .filter(|a| match a {
            MailAction::Delete => true,
            MailAction::Archive => !any(MailboxRole::Archive),
            MailAction::Spam => !any(MailboxRole::Junk),
            MailAction::NotSpam => all_junk,
            MailAction::MarkRead => any_unread,
            MailAction::MarkUnread => any_read,
        })
        .collect()
}

/// True when `action` on `targets` cannot be undone on the server and must be confirmed:
/// deleting a message that already is in Trash expunges it.
pub fn needs_confirmation(snap: &Snapshot, action: MailAction, targets: &[MessageId]) -> bool {
    action == MailAction::Delete
        && targets
            .iter()
            .any(|id| role_of(snap, id) == Some(MailboxRole::Trash))
}

/// What to dispatch for an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPlan {
    /// Core operation.
    pub kind: OpKind,
    /// Leave animation of the rows, if the op removes them from the list.
    pub leave: Option<LeaveKind>,
    /// Messages, in list order.
    pub targets: Vec<MessageId>,
    /// Message to open afterwards (the open one is leaving the list).
    pub select_next: Option<MessageId>,
}

impl RunPlan {
    /// The actions to dispatch, in order.
    pub fn actions(&self, now: Timestamp) -> Vec<Action> {
        let mut out = vec![Action::Op {
            kind: self.kind.clone(),
            targets: self.targets.clone(),
            now,
        }];
        if let Some(next) = &self.select_next {
            out.push(Action::SelectMessage(Some(next.clone())));
        }
        out
    }
}

/// Texts of the confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    /// Dialog heading.
    pub heading: String,
    /// Dialog body.
    pub body: String,
    /// Label of the destructive button.
    pub confirm_label: &'static str,
}

/// Outcome of [`plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing to do (no targets left, or the action does not apply).
    Nothing,
    /// Dispatch right away.
    Run(RunPlan),
    /// Ask first; run on confirmation.
    Confirm(Confirmation, RunPlan),
}

/// Turn a user intent into a [`Plan`].
pub fn plan(snap: &Snapshot, action: MailAction, targets: &[MessageId]) -> Plan {
    if !available(snap, targets).contains(&action) {
        return Plan::Nothing;
    }
    let targets: Vec<MessageId> = rows(snap, targets).iter().map(|m| m.id.clone()).collect();
    let kind = action.op();
    let leave = LeaveKind::from_op(&kind);
    let removes = matches!(action, MailAction::NotSpam) || leave.is_some();
    let run = RunPlan {
        select_next: if removes {
            next_after_removal(snap, &targets)
        } else {
            None
        },
        kind,
        leave,
        targets,
    };
    if needs_confirmation(snap, action, &run.targets) {
        let n = run.targets.len();
        let heading = if n == 1 {
            "Delete Message Permanently?".to_owned()
        } else {
            format!("Delete {n} Messages Permanently?")
        };
        let body = if n == 1 {
            "The message is already in Trash and will be removed for good.".to_owned()
        } else {
            "The messages are already in Trash and will be removed for good.".to_owned()
        };
        return Plan::Confirm(
            Confirmation {
                heading,
                body,
                confirm_label: "_Delete",
            },
            run,
        );
    }
    Plan::Run(run)
}

/// When the open message is among `targets`, the next row below it that stays (or the nearest
/// one above, at the end of the list).
pub fn next_after_removal(snap: &Snapshot, targets: &[MessageId]) -> Option<MessageId> {
    let open = snap.app.selection.message.as_ref()?;
    if !targets.contains(open) {
        return None;
    }
    let items = &snap.app.current_list()?.items;
    let pos = items.iter().position(|m| &m.id == open)?;
    let stays = |m: &&MessageSummary| !targets.contains(&m.id);
    items[pos + 1..]
        .iter()
        .find(stays)
        .or_else(|| items[..pos].iter().rev().find(stays))
        .map(|m| m.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::FolderInfo;
    use crate::testutil::{account, summary};
    use tailbox_core::{AccountId, Mailbox, View, reduce};

    fn id(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    fn folder(path: &str, role: MailboxRole) -> FolderInfo {
        FolderInfo {
            mailbox: Mailbox::new(AccountId::new("a"), path, role),
            unread: 0,
            total: 0,
        }
    }

    /// Account "a" with three rows in INBOX (uid 3 newest), with folder roles reported.
    fn snap_with(inbox_role: MailboxRole) -> Snapshot {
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
                    .map(|u| summary("a", u, i64::from(u) * 60, "s"))
                    .collect(),
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        );
        s.folders
            .insert(AccountId::new("a"), vec![folder("INBOX", inbox_role)]);
        s
    }

    fn snap() -> Snapshot {
        snap_with(MailboxRole::Inbox)
    }

    #[test]
    fn names_round_trip_and_ops() {
        for a in MailAction::ALL {
            assert_eq!(MailAction::from_name(a.name()), Some(a));
            assert!(!a.label().is_empty() && !a.tooltip().is_empty());
            assert!(a.icon().ends_with("-symbolic"));
        }
        assert_eq!(MailAction::from_name("nope"), None);
        for k in [LeaveKind::Delete, LeaveKind::Archive, LeaveKind::Spam] {
            assert_eq!(LeaveKind::from_op(&MailAction::from_leave(k).op()), Some(k));
        }
        assert_eq!(MailAction::MarkUnread.op(), OpKind::MarkRead(false));
        assert_eq!(MailAction::NotSpam.op(), OpKind::NotSpam);
    }

    #[test]
    fn selection_targets_prefers_multi() {
        let mut s = snap();
        assert!(selection_targets(&s).is_empty());
        s.app.selection.message = Some(id(1));
        assert_eq!(selection_targets(&s), vec![id(1)]);
        s.app.selection.multi = vec![id(2), id(3)];
        assert_eq!(selection_targets(&s), vec![id(2), id(3)]);
    }

    #[test]
    fn availability_follows_folder_and_flags() {
        let s = snap();
        assert_eq!(
            available(&s, &[id(1)]),
            vec![
                MailAction::Archive,
                MailAction::Delete,
                MailAction::Spam,
                MailAction::MarkRead
            ]
        );
        assert!(available(&s, &[id(99)]).is_empty());
        let junk = snap_with(MailboxRole::Junk);
        let a = available(&junk, &[id(1)]);
        assert!(a.contains(&MailAction::NotSpam) && !a.contains(&MailAction::Spam));
        let archive = snap_with(MailboxRole::Archive);
        assert!(!available(&archive, &[id(1)]).contains(&MailAction::Archive));
    }

    #[test]
    fn read_rows_offer_mark_unread() {
        let mut s = snap();
        reduce(
            &mut s.app,
            Action::Op {
                kind: OpKind::MarkRead(true),
                targets: vec![id(1)],
                now: Timestamp::from_secs(1),
            },
        );
        let a = available(&s, &[id(1)]);
        assert!(a.contains(&MailAction::MarkUnread) && !a.contains(&MailAction::MarkRead));
        let both = available(&s, &[id(1), id(2)]);
        assert!(both.contains(&MailAction::MarkUnread) && both.contains(&MailAction::MarkRead));
    }

    #[test]
    fn plan_runs_in_list_order_and_drops_unknown_targets() {
        let s = snap();
        let Plan::Run(run) = plan(&s, MailAction::Archive, &[id(1), id(99), id(3), id(1)]) else {
            panic!("expected Run");
        };
        assert_eq!(run.targets, vec![id(3), id(1)]);
        assert_eq!(run.leave, Some(LeaveKind::Archive));
        assert_eq!(run.select_next, None);
        let now = Timestamp::from_secs(9);
        assert_eq!(
            run.actions(now),
            vec![Action::Op {
                kind: OpKind::Archive,
                targets: vec![id(3), id(1)],
                now
            }]
        );
        assert_eq!(plan(&s, MailAction::NotSpam, &[id(1)]), Plan::Nothing);
        assert_eq!(plan(&s, MailAction::Delete, &[]), Plan::Nothing);
    }

    #[test]
    fn flag_ops_have_no_leave_and_keep_selection() {
        let mut s = snap();
        s.app.selection.message = Some(id(2));
        let Plan::Run(run) = plan(&s, MailAction::MarkRead, &[id(2)]) else {
            panic!("expected Run");
        };
        assert_eq!((run.leave, run.select_next), (None, None));
    }

    #[test]
    fn deleting_the_open_message_opens_the_next_one() {
        let mut s = snap();
        // List order: 3, 2, 1.
        s.app.selection.message = Some(id(2));
        let Plan::Run(run) = plan(&s, MailAction::Delete, &[id(2)]) else {
            panic!("expected Run");
        };
        assert_eq!(run.select_next, Some(id(1)));
        assert_eq!(
            run.actions(Timestamp::from_secs(1)).last(),
            Some(&Action::SelectMessage(Some(id(1))))
        );
        // At the end of the list: the one above.
        s.app.selection.message = Some(id(1));
        assert_eq!(next_after_removal(&s, &[id(1)]), Some(id(2)));
        // Everything goes: nothing to open.
        assert_eq!(next_after_removal(&s, &[id(1), id(2), id(3)]), None);
        // The open message is not affected.
        assert_eq!(next_after_removal(&s, &[id(3)]), None);
        s.app.selection.message = None;
        assert_eq!(next_after_removal(&s, &[id(3)]), None);
    }

    #[test]
    fn not_spam_also_moves_the_selection() {
        let mut s = snap_with(MailboxRole::Junk);
        s.app.selection.message = Some(id(3));
        let Plan::Run(run) = plan(&s, MailAction::NotSpam, &[id(3)]) else {
            panic!("expected Run");
        };
        assert_eq!((run.leave, run.select_next), (None, Some(id(2))));
    }

    #[test]
    fn deleting_inside_trash_needs_confirmation() {
        let s = snap_with(MailboxRole::Trash);
        assert!(needs_confirmation(&s, MailAction::Delete, &[id(1)]));
        assert!(!needs_confirmation(&s, MailAction::Archive, &[id(1)]));
        assert!(!needs_confirmation(&snap(), MailAction::Delete, &[id(1)]));
        let Plan::Confirm(c, run) = plan(&s, MailAction::Delete, &[id(1)]) else {
            panic!("expected Confirm");
        };
        assert_eq!(c.heading, "Delete Message Permanently?");
        assert!(c.body.starts_with("The message"));
        assert_eq!(c.confirm_label, "_Delete");
        assert_eq!(run.targets, vec![id(1)]);
        let Plan::Confirm(c, _) = plan(&s, MailAction::Delete, &[id(1), id(2)]) else {
            panic!("expected Confirm");
        };
        assert_eq!(c.heading, "Delete 2 Messages Permanently?");
        assert!(c.body.starts_with("The messages"));
    }

    #[test]
    fn unknown_folder_means_no_role() {
        let mut s = snap();
        s.folders.clear();
        assert_eq!(role_of(&s, &id(1)), None);
        // Without roles, everything but Not spam is offered.
        assert_eq!(available(&s, &[id(1)]).len(), 4);
        s.app.selection.view = View::mailbox(AccountId::new("a"), "Nope");
        assert!(available(&s, &[id(1)]).is_empty());
    }
}
