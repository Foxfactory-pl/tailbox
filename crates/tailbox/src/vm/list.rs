//! Message list view-model.

use super::colors::account_color_index;
use super::empty::EmptyKind;
use super::format::{TimeCtx, relative_time};
use crate::Snapshot;
use tailbox_core::{Flags, MailboxRole, MessageId, MessageSummary, View};

/// One row of the virtualized list.
#[allow(clippy::struct_excessive_bools)] // independent display flags
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowVm {
    /// Message key (what the row selects).
    pub id: MessageId,
    /// Sender name (or `To: ...` in Sent and Drafts).
    pub sender: String,
    /// Subject.
    pub subject: String,
    /// One-line preview.
    pub preview: String,
    /// Relative time.
    pub time: String,
    /// Not yet read: shows the dot and bold text.
    pub unread: bool,
    /// Starred (only when the star feature is on).
    pub starred: bool,
    /// Show the paperclip.
    pub has_attachment: bool,
    /// Account color slot, set only in the unified view (the stripe).
    pub stripe: Option<usize>,
    /// This is the message open in the reader.
    pub selected: bool,
    /// Subject as Pango markup with the search matches highlighted (search results only).
    pub subject_markup: Option<String>,
    /// Preview as Pango markup with the search matches highlighted (search results only).
    pub preview_markup: Option<String>,
}

/// The message list pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListVm {
    /// Header title ("Unified Inbox", "Sent").
    pub title: String,
    /// Header subtitle ("12 unread"), empty when none.
    pub subtitle: String,
    /// Rows, newest first.
    pub rows: Vec<RowVm>,
    /// Which status page replaces the list, if any.
    pub empty: Option<EmptyKind>,
    /// A sync is running (shows a spinner).
    pub loading: bool,
}

fn view_title(snap: &Snapshot) -> String {
    match &snap.app.selection.view {
        View::Unified => "Unified Inbox".into(),
        View::Mailbox { account, path } => {
            let role = snap
                .folders
                .get(account)
                .and_then(|f| f.iter().find(|i| &i.mailbox.path == path))
                .map(|i| i.mailbox.role);
            let name = path.rsplit('/').next().unwrap_or(path);
            match role {
                Some(MailboxRole::Inbox) => "Inbox".into(),
                Some(MailboxRole::Sent) => "Sent".into(),
                Some(MailboxRole::Drafts) => "Drafts".into(),
                Some(MailboxRole::Archive) => "Archive".into(),
                Some(MailboxRole::Junk) => "Junk".into(),
                Some(MailboxRole::Trash) => "Trash".into(),
                _ if name.eq_ignore_ascii_case("inbox") => "Inbox".into(),
                _ => name.to_owned(),
            }
        }
    }
}

/// True when the rows of the current view show recipients instead of senders.
fn shows_recipient(snap: &Snapshot) -> bool {
    let View::Mailbox { account, path } = &snap.app.selection.view else {
        return false;
    };
    snap.folders
        .get(account)
        .and_then(|f| f.iter().find(|i| &i.mailbox.path == path))
        .is_some_and(|i| matches!(i.mailbox.role, MailboxRole::Sent | MailboxRole::Drafts))
}

pub(super) fn row(snap: &Snapshot, m: &MessageSummary, ctx: TimeCtx, recipient: bool) -> RowVm {
    let sender = if recipient {
        m.to.first().map_or_else(
            || "(no recipient)".to_owned(),
            |a| format!("To: {}", a.display()),
        )
    } else {
        m.from
            .as_ref()
            .map_or_else(|| "(unknown sender)".to_owned(), |a| a.display().to_owned())
    };
    let stripe = (snap.app.selection.view == View::Unified)
        .then(|| {
            snap.app
                .accounts
                .iter()
                .position(|a| a.id == m.id.account)
                .map(account_color_index)
        })
        .flatten();
    RowVm {
        id: m.id.clone(),
        sender,
        subject: if m.subject.trim().is_empty() {
            "(no subject)".into()
        } else {
            m.subject.clone()
        },
        preview: m.preview.clone(),
        time: relative_time(m.date, ctx),
        unread: !m.flags.contains(Flags::SEEN),
        starred: snap.app.settings.star && m.flags.contains(Flags::FLAGGED),
        has_attachment: m.has_attachments,
        stripe,
        selected: snap.app.selection.message.as_ref() == Some(&m.id)
            || snap.app.selection.multi.contains(&m.id),
        subject_markup: None,
        preview_markup: None,
    }
}

/// Build the list pane for the current snapshot.
pub fn list_vm(snap: &Snapshot, ctx: TimeCtx) -> ListVm {
    if super::search::search_active(snap) {
        return super::search::search_list(snap, ctx);
    }
    let recipient = shows_recipient(snap);
    let list = snap.app.current_list();
    let rows: Vec<RowVm> = list
        .map(|l| {
            l.items
                .iter()
                .map(|m| row(snap, m, ctx, recipient))
                .collect()
        })
        .unwrap_or_default();
    let loading = list.is_some_and(|l| l.loading);
    let empty = if snap.app.accounts.is_empty() {
        Some(EmptyKind::NoAccounts)
    } else if rows.is_empty() && !loading {
        Some(EmptyKind::EmptyFolder)
    } else {
        None
    };
    let unread = rows.iter().filter(|r| r.unread).count();
    ListVm {
        title: view_title(snap),
        subtitle: if unread > 0 {
            format!("{unread} unread")
        } else {
            String::new()
        },
        rows,
        empty,
        loading,
    }
}

/// The message to open when the user presses an arrow key: `delta` rows from the current one
/// (from the anchor while several messages are selected, which collapses the selection).
/// With nothing selected, `+1` picks the first row and `-1` the last. Clamps at the ends.
pub fn neighbour(snap: &Snapshot, delta: i32) -> Option<MessageId> {
    let items = super::search::visible_items(snap);
    if items.is_empty() {
        return None;
    }
    let last = items.len() - 1;
    let current = snap
        .app
        .selection
        .message
        .as_ref()
        .or(snap.app.selection.anchor.as_ref())
        .and_then(|id| items.iter().position(|m| &m.id == id));
    let target = match current {
        None if delta >= 0 => 0,
        None => last,
        Some(i) => {
            let step = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
            if delta >= 0 {
                i.saturating_add(step).min(last)
            } else {
                i.saturating_sub(step)
            }
        }
    };
    Some(items[target].id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::FolderInfo;
    use crate::testutil::{account, summary};
    use tailbox_core::{AccountId, Action, Address, FeatureFlags, Mailbox, Timestamp, reduce};

    const NOW: i64 = 1_800_000_000;

    fn ctx() -> TimeCtx {
        TimeCtx::utc(Timestamp::from_secs(NOW))
    }

    fn loaded() -> Snapshot {
        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work"), account("b", "Home")]),
        );
        let mk = |acc: &str, uid, ago: i64, subj: &str| summary(acc, uid, NOW - ago, subj);
        for (acc, msgs) in [
            ("a", vec![mk("a", 1, 600, "Hello"), mk("a", 2, 7200, "")]),
            ("b", vec![mk("b", 1, 300, "Newest")]),
        ] {
            reduce(
                &mut s.app,
                Action::HeadersSynced {
                    account: AccountId::new(acc),
                    mailbox: "INBOX".into(),
                    messages: msgs,
                    removed: vec![],
                    end_reached: true,
                    new_mail: false,
                },
            );
        }
        s
    }

    #[test]
    fn unified_rows_are_newest_first_with_stripes() {
        let vm = list_vm(&loaded(), ctx());
        assert_eq!(vm.title, "Unified Inbox");
        assert_eq!(vm.rows.len(), 3);
        assert_eq!(vm.rows[0].subject, "Newest");
        assert_eq!(vm.rows[0].stripe, Some(1));
        assert_eq!(vm.rows[1].stripe, Some(0));
        assert_eq!(vm.rows[0].time, "5 min");
        assert_eq!(vm.rows[2].subject, "(no subject)");
        assert_eq!(vm.subtitle, "3 unread");
        assert!(vm.empty.is_none());
    }

    #[test]
    fn single_mailbox_has_no_stripe() {
        let mut s = loaded();
        s.app.selection.view = View::mailbox(AccountId::new("a"), "INBOX");
        s.app.lists.insert(
            s.app.selection.view.clone(),
            s.app.lists[&View::Unified].clone(),
        );
        let vm = list_vm(&s, ctx());
        assert!(vm.rows.iter().all(|r| r.stripe.is_none()));
        assert_eq!(vm.title, "Inbox");
    }

    #[test]
    fn read_star_attachment_selection_flags() {
        let mut s = loaded();
        s.app.settings = FeatureFlags {
            star: true,
            ..FeatureFlags::default()
        };
        let list = s.app.lists.get_mut(&View::Unified).unwrap();
        list.items[0].flags = Flags::SEEN | Flags::FLAGGED;
        list.items[0].has_attachments = true;
        let id = list.items[0].id.clone();
        s.app.selection.message = Some(id);
        let vm = list_vm(&s, ctx());
        let r = &vm.rows[0];
        assert!(!r.unread && r.starred && r.has_attachment && r.selected);
        assert_eq!(vm.subtitle, "2 unread");
        // star hidden when the feature is off
        s.app.settings.star = false;
        assert!(!list_vm(&s, ctx()).rows[0].starred);
    }

    #[test]
    fn multi_selection_marks_rows() {
        let mut s = loaded();
        let ids: Vec<_> = s.app.lists[&View::Unified]
            .items
            .iter()
            .map(|m| m.id.clone())
            .collect();
        s.app.selection.multi = vec![ids[0].clone(), ids[2].clone()];
        let sel: Vec<_> = list_vm(&s, ctx()).rows.iter().map(|r| r.selected).collect();
        assert_eq!(sel, vec![true, false, true]);
    }

    #[test]
    fn neighbour_steps_from_the_anchor_while_several_are_selected() {
        let mut s = loaded();
        let ids: Vec<_> = s.app.lists[&View::Unified]
            .items
            .iter()
            .map(|m| m.id.clone())
            .collect();
        reduce(
            &mut s.app,
            Action::SelectMessages {
                ids: ids.clone(),
                anchor: Some(ids[1].clone()),
            },
        );
        assert_eq!(neighbour(&s, 1), Some(ids[2].clone()));
        assert_eq!(neighbour(&s, -1), Some(ids[0].clone()));
        // An anchor that is gone falls back to the first or last row.
        s.app.selection.anchor = None;
        assert_eq!(neighbour(&s, 1), Some(ids[0].clone()));
        assert_eq!(neighbour(&s, -1), Some(ids[2].clone()));
    }

    #[test]
    fn sent_folder_shows_recipients() {
        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work")]),
        );
        let mut m = summary("a", 1, NOW - 100, "Hi");
        m.id.mailbox = "Sent".into();
        m.to = vec![Address::named("Bob", "bob@example.com")];
        let mut none = summary("a", 2, NOW - 200, "No to");
        none.id.mailbox = "Sent".into();
        none.to.clear();
        none.from = None;
        reduce(
            &mut s.app,
            Action::SelectView(View::mailbox(AccountId::new("a"), "Sent")),
        );
        reduce(
            &mut s.app,
            Action::HeadersSynced {
                account: AccountId::new("a"),
                mailbox: "Sent".into(),
                messages: vec![m, none],
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        );
        s.folders.insert(
            AccountId::new("a"),
            vec![FolderInfo {
                mailbox: Mailbox::new(AccountId::new("a"), "Sent", MailboxRole::Sent),
                unread: 0,
                total: 2,
            }],
        );
        let vm = list_vm(&s, ctx());
        assert_eq!(vm.title, "Sent");
        assert_eq!(vm.rows[0].sender, "To: Bob");
        assert_eq!(vm.rows[1].sender, "(no recipient)");
    }

    #[test]
    fn unknown_sender_is_labelled() {
        let mut s = loaded();
        s.app.lists.get_mut(&View::Unified).unwrap().items[0].from = None;
        assert_eq!(list_vm(&s, ctx()).rows[0].sender, "(unknown sender)");
    }

    #[test]
    fn empty_states() {
        let vm = list_vm(&Snapshot::default(), ctx());
        assert_eq!(vm.empty, Some(EmptyKind::NoAccounts));

        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work")]),
        );
        let vm = list_vm(&s, ctx());
        assert!(
            vm.loading && vm.empty.is_none(),
            "first sync shows a spinner, not 'empty'"
        );
        s.app.lists.get_mut(&View::Unified).unwrap().loading = false;
        assert_eq!(list_vm(&s, ctx()).empty, Some(EmptyKind::EmptyFolder));
        assert_eq!(list_vm(&s, ctx()).subtitle, "");
    }

    #[test]
    fn titles_for_folders() {
        let mut s = Snapshot::default();
        let acc = AccountId::new("a");
        let mk = |p: &str, r| FolderInfo {
            mailbox: Mailbox::new(acc.clone(), p, r),
            unread: 0,
            total: 0,
        };
        s.folders.insert(
            acc.clone(),
            vec![
                mk("INBOX", MailboxRole::Inbox),
                mk("Drafts", MailboxRole::Drafts),
                mk("Arch", MailboxRole::Archive),
                mk("Spam", MailboxRole::Junk),
                mk("Bin", MailboxRole::Trash),
                mk("Projects/Atlas", MailboxRole::Other),
            ],
        );
        for (path, want) in [
            ("INBOX", "Inbox"),
            ("Drafts", "Drafts"),
            ("Arch", "Archive"),
            ("Spam", "Junk"),
            ("Bin", "Trash"),
            ("Projects/Atlas", "Atlas"),
            ("inbox", "Inbox"),
            ("Unlisted", "Unlisted"),
        ] {
            s.app.selection.view = View::mailbox(acc.clone(), path);
            assert_eq!(view_title(&s), want, "{path}");
        }
    }

    #[test]
    fn neighbour_moves_and_clamps() {
        let mut s = loaded();
        let ids: Vec<_> = s.app.lists[&View::Unified]
            .items
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(neighbour(&s, 1), Some(ids[0].clone()));
        assert_eq!(neighbour(&s, -1), Some(ids[2].clone()));
        s.app.selection.message = Some(ids[0].clone());
        assert_eq!(neighbour(&s, 1), Some(ids[1].clone()));
        assert_eq!(neighbour(&s, -1), Some(ids[0].clone()));
        assert_eq!(neighbour(&s, 10), Some(ids[2].clone()));
        s.app.selection.message = Some(ids[2].clone());
        assert_eq!(neighbour(&s, 1), Some(ids[2].clone()));
        assert_eq!(neighbour(&s, -1), Some(ids[1].clone()));
        // a selected id that is not in the list behaves like "nothing selected"
        s.app.selection.message = Some(MessageId::new(AccountId::new("z"), "INBOX", 1, 1));
        assert_eq!(neighbour(&s, 1), Some(ids[0].clone()));
    }

    #[test]
    fn neighbour_of_nothing_is_none() {
        assert_eq!(neighbour(&Snapshot::default(), 1), None);
        let mut s = Snapshot::default();
        s.app
            .lists
            .insert(View::Unified, tailbox_core::state::MessageList::default());
        assert_eq!(neighbour(&s, 1), None);
    }
}
