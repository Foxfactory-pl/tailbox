//! Sidebar view-model: unified inbox, accounts with color and badges, folder tree.

use super::colors::{account_color_index, initials};
use super::format::group_digits;
use crate::Snapshot;
use crate::backend::FolderInfo;
use tailbox_core::state::Connectivity;
use tailbox_core::{Account, AccountId, MailboxRole, View};

/// A navigation row that selects a [`View`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavRow {
    /// Label.
    pub title: String,
    /// Symbolic icon name.
    pub icon: &'static str,
    /// Unread badge (0 hides it).
    pub unread: u32,
    /// This row's view is the current one.
    pub selected: bool,
    /// What to select on activation.
    pub view: View,
}

/// A folder inside an account section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRowVm {
    /// Row data (title is the last path component).
    pub nav: NavRow,
    /// Nesting level for indentation (0 = top).
    pub depth: usize,
}

/// One account section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountVm {
    /// Account id.
    pub id: AccountId,
    /// Display name.
    pub name: String,
    /// E-mail address (tooltip / subtitle).
    pub email: String,
    /// Avatar letters.
    pub initials: String,
    /// Color slot (`.account-color-N`).
    pub color: usize,
    /// Unread messages in the inbox.
    pub unread: u32,
    /// The account cannot be reached.
    pub offline: bool,
    /// Folder rows.
    pub folders: Vec<FolderRowVm>,
}

/// The whole sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarVm {
    /// Unified inbox row (always first).
    pub unified: NavRow,
    /// Account sections in configuration order.
    pub accounts: Vec<AccountVm>,
    /// "Indexing 12 400 / 48 000", shown at the bottom while an index runs.
    pub indexing: Option<String>,
}

const fn role_icon(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Inbox => "tailbox-inbox-symbolic",
        MailboxRole::Sent => "tailbox-sent-symbolic",
        MailboxRole::Drafts => "tailbox-drafts-symbolic",
        MailboxRole::Archive => "folder-download-symbolic",
        MailboxRole::Junk => "tailbox-junk-symbolic",
        MailboxRole::Trash => "user-trash-symbolic",
        MailboxRole::Other => "folder-symbolic",
    }
}

const fn role_rank(role: MailboxRole) -> u8 {
    match role {
        MailboxRole::Inbox => 0,
        MailboxRole::Drafts => 1,
        MailboxRole::Sent => 2,
        MailboxRole::Archive => 3,
        MailboxRole::Junk => 4,
        MailboxRole::Trash => 5,
        MailboxRole::Other => 6,
    }
}

fn role_title(role: MailboxRole, path: &str) -> String {
    match role {
        MailboxRole::Inbox => "Inbox".into(),
        MailboxRole::Sent => "Sent".into(),
        MailboxRole::Drafts => "Drafts".into(),
        MailboxRole::Archive => "Archive".into(),
        MailboxRole::Junk => "Junk".into(),
        MailboxRole::Trash => "Trash".into(),
        MailboxRole::Other => path.rsplit('/').next().unwrap_or(path).to_owned(),
    }
}

fn folder_rows(snap: &Snapshot, account: &Account) -> Vec<FolderRowVm> {
    let current = &snap.app.selection.view;
    let row = |role, path: &str, unread, depth| FolderRowVm {
        nav: NavRow {
            title: role_title(role, path),
            icon: role_icon(role),
            unread,
            selected: current == &View::mailbox(account.id.clone(), path),
            view: View::mailbox(account.id.clone(), path),
        },
        depth,
    };
    let Some(infos) = snap.folders.get(&account.id).filter(|f| !f.is_empty()) else {
        // The folder list has not arrived yet: show the inbox only.
        let inbox = account
            .special_folders
            .iter()
            .find(|(r, _)| *r == MailboxRole::Inbox)
            .map_or("INBOX", |(_, p)| p.as_str());
        return vec![row(MailboxRole::Inbox, inbox, 0, 0)];
    };
    let mut sorted: Vec<&FolderInfo> = infos.iter().collect();
    sorted.sort_by(|a, b| {
        role_rank(a.mailbox.role)
            .cmp(&role_rank(b.mailbox.role))
            .then_with(|| a.mailbox.path.cmp(&b.mailbox.path))
    });
    sorted
        .into_iter()
        .filter(|f| snap.app.settings.folder_tree || f.mailbox.role != MailboxRole::Other)
        .map(|f| {
            let depth = if f.mailbox.role == MailboxRole::Other && snap.app.settings.folder_tree {
                f.mailbox.path.matches('/').count()
            } else {
                0
            };
            row(f.mailbox.role, &f.mailbox.path, f.unread, depth)
        })
        .collect()
}

fn inbox_unread(snap: &Snapshot, id: &AccountId) -> u32 {
    snap.folders
        .get(id)
        .into_iter()
        .flatten()
        .filter(|f| f.mailbox.role == MailboxRole::Inbox)
        .map(|f| f.unread)
        .sum()
}

/// Build the sidebar for the current snapshot.
pub fn sidebar_vm(snap: &Snapshot) -> SidebarVm {
    let accounts: Vec<AccountVm> = snap
        .app
        .accounts
        .iter()
        .enumerate()
        .map(|(i, a)| AccountVm {
            id: a.id.clone(),
            name: a.display_name.clone(),
            email: a.email.clone(),
            initials: initials(&a.display_name),
            color: account_color_index(i),
            unread: inbox_unread(snap, &a.id),
            offline: snap.app.connectivity.get(&a.id) == Some(&Connectivity::Offline),
            folders: folder_rows(snap, a),
        })
        .collect();
    let unified = NavRow {
        title: "Unified Inbox".into(),
        icon: "tailbox-inbox-symbolic",
        unread: accounts.iter().map(|a| a.unread).sum(),
        selected: snap.app.selection.view == View::Unified,
        view: View::Unified,
    };
    SidebarVm {
        unified,
        accounts,
        indexing: indexing_label(snap),
    }
}

/// "Indexing N / M" over all accounts still indexing; `None` when none is. Cheap enough to
/// recompute on every progress event without rebuilding the rest of the sidebar.
pub fn indexing_label(snap: &Snapshot) -> Option<String> {
    let (done, total) = snap
        .app
        .indexing
        .values()
        .filter(|p| p.done < p.total)
        .fold((0, 0), |(d, t), p| (d + p.done, t + p.total));
    (total > 0).then(|| format!("Indexing {} / {}", group_digits(done), group_digits(total)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::account;
    use tailbox_core::state::IndexProgress;
    use tailbox_core::{FeatureFlags, Mailbox};

    fn info(acc: &str, path: &str, role: MailboxRole, unread: u32) -> FolderInfo {
        FolderInfo {
            mailbox: Mailbox::new(AccountId::new(acc), path, role),
            unread,
            total: unread + 5,
        }
    }

    fn snap() -> Snapshot {
        let mut s = Snapshot::default();
        s.app.accounts = vec![account("a", "Work Mail"), account("b", "Home")];
        s.folders.insert(
            AccountId::new("a"),
            vec![
                info("a", "Projects/Atlas", MailboxRole::Other, 1),
                info("a", "Trash", MailboxRole::Trash, 0),
                info("a", "Projects", MailboxRole::Other, 0),
                info("a", "INBOX", MailboxRole::Inbox, 4),
                info("a", "Sent", MailboxRole::Sent, 0),
            ],
        );
        s.folders.insert(
            AccountId::new("b"),
            vec![info("b", "INBOX", MailboxRole::Inbox, 3)],
        );
        s
    }

    #[test]
    fn unified_sums_inbox_unread() {
        let vm = sidebar_vm(&snap());
        assert_eq!(vm.unified.unread, 7);
        assert!(vm.unified.selected);
        assert_eq!(vm.unified.title, "Unified Inbox");
        assert_eq!(vm.accounts[0].unread, 4);
        assert_eq!(vm.accounts[0].initials, "WM");
        assert_eq!(vm.accounts[1].color, 1);
    }

    #[test]
    fn folder_tree_orders_roles_first_and_indents() {
        let vm = sidebar_vm(&snap());
        let titles: Vec<_> = vm.accounts[0]
            .folders
            .iter()
            .map(|f| (f.nav.title.as_str(), f.depth))
            .collect();
        assert_eq!(
            titles,
            vec![
                ("Inbox", 0),
                ("Sent", 0),
                ("Trash", 0),
                ("Projects", 0),
                ("Atlas", 1)
            ]
        );
        assert_eq!(vm.accounts[0].folders[0].nav.icon, "tailbox-inbox-symbolic");
    }

    #[test]
    fn without_folder_tree_only_role_folders_remain() {
        let mut s = snap();
        s.app.settings = FeatureFlags {
            folder_tree: false,
            ..FeatureFlags::default()
        };
        let vm = sidebar_vm(&s);
        let titles: Vec<_> = vm.accounts[0]
            .folders
            .iter()
            .map(|f| f.nav.title.as_str())
            .collect();
        assert_eq!(titles, vec!["Inbox", "Sent", "Trash"]);
        assert!(vm.accounts[0].folders.iter().all(|f| f.depth == 0));
    }

    #[test]
    fn selection_marks_exactly_one_row() {
        let mut s = snap();
        s.app.selection.view = View::mailbox(AccountId::new("a"), "Sent");
        let vm = sidebar_vm(&s);
        assert!(!vm.unified.selected);
        let selected: Vec<_> = vm
            .accounts
            .iter()
            .flat_map(|a| &a.folders)
            .filter(|f| f.nav.selected)
            .map(|f| f.nav.title.clone())
            .collect();
        assert_eq!(selected, vec!["Sent"]);
    }

    #[test]
    fn missing_folder_info_falls_back_to_the_inbox() {
        let mut s = Snapshot::default();
        let mut acc = account("a", "Solo");
        acc.special_folders = vec![(MailboxRole::Inbox, "Posteingang".into())];
        s.app.accounts = vec![acc, account("b", "Other")];
        let vm = sidebar_vm(&s);
        assert_eq!(vm.accounts[0].folders.len(), 1);
        assert_eq!(
            vm.accounts[0].folders[0].nav.view,
            View::mailbox(AccountId::new("a"), "Posteingang")
        );
        assert_eq!(
            vm.accounts[1].folders[0].nav.view,
            View::mailbox(AccountId::new("b"), "INBOX")
        );
        s.folders.insert(AccountId::new("a"), vec![]);
        assert_eq!(sidebar_vm(&s).accounts[0].folders.len(), 1);
    }

    #[test]
    fn offline_and_indexing_are_reported() {
        let mut s = snap();
        s.app
            .connectivity
            .insert(AccountId::new("b"), Connectivity::Offline);
        s.app.indexing.insert(
            AccountId::new("a"),
            IndexProgress {
                done: 12_400,
                total: 48_000,
            },
        );
        s.app.indexing.insert(
            AccountId::new("b"),
            IndexProgress {
                done: 10,
                total: 10,
            },
        );
        let vm = sidebar_vm(&s);
        assert!(!vm.accounts[0].offline && vm.accounts[1].offline);
        assert_eq!(
            vm.indexing.as_deref(),
            Some("Indexing 12\u{a0}400 / 48\u{a0}000")
        );
        assert_eq!(indexing_label(&s), vm.indexing);
        s.app.indexing.clear();
        assert!(sidebar_vm(&s).indexing.is_none());
        assert!(indexing_label(&s).is_none());
    }

    #[test]
    fn every_role_has_icon_title_and_rank() {
        use MailboxRole::*;
        let roles = [Inbox, Sent, Drafts, Archive, Junk, Trash, Other];
        let mut ranks: Vec<_> = roles.iter().map(|r| role_rank(*r)).collect();
        ranks.sort_unstable();
        ranks.dedup();
        assert_eq!(ranks.len(), 7);
        for r in roles {
            assert!(role_icon(r).ends_with("-symbolic"));
            assert!(!role_title(r, "x/y").is_empty());
        }
        assert_eq!(role_title(Other, "a/b/c"), "c");
        assert_eq!(role_title(Junk, "Spam"), "Junk");
        assert_eq!(role_title(Archive, "A"), "Archive");
        assert_eq!(role_title(Drafts, "A"), "Drafts");
    }

    #[test]
    fn no_accounts_gives_an_empty_sidebar() {
        let vm = sidebar_vm(&Snapshot::default());
        assert!(vm.accounts.is_empty());
        assert_eq!(vm.unified.unread, 0);
    }
}
