//! Unit tests of the reducer: table-driven scenarios plus a property test of the invariants.
#![allow(clippy::assert_is_empty)] // `assert!(x.is_empty())` reads better than comparing with `[]`

use super::model::row_order;
use super::*;
use crate::{Address, AuthKind, MailboxRole, ParsedMessage, Security, ServerCfg, Term};
use proptest::prelude::*;

// ---- helpers --------------------------------------------------------------------------------

fn acct(id: &str) -> Account {
    let server = ServerCfg {
        host: "mail.example".into(),
        port: 993,
        security: Security::Tls,
    };
    Account {
        id: AccountId::new(id),
        display_name: id.to_uppercase(),
        email: format!("{id}@example.org"),
        imap: server.clone(),
        smtp: server,
        auth: AuthKind::Password,
        special_folders: vec![],
    }
}

fn mid(account: &str, mailbox: &str, uid: u32) -> MessageId {
    MessageId::new(AccountId::new(account), mailbox, 1, uid)
}

fn inbox(account: &str, uid: u32) -> MessageId {
    mid(account, "INBOX", uid)
}

/// A row whose date is `uid` seconds, so a higher uid is newer.
fn row(id: &MessageId, flags: Flags) -> MessageSummary {
    MessageSummary {
        subject: format!("subject {}", id.uid),
        id: id.clone(),
        from: Some(Address::named("Ann", "ann@example.org")),
        to: vec![],
        date: Timestamp::from_secs(i64::from(id.uid)),
        flags,
        preview: String::new(),
        has_attachments: false,
        size: 1,
        thread_key: String::new(),
    }
}

fn sync_msg(account: &str, mailbox: &str, msgs: Vec<MessageSummary>) -> Action {
    Action::HeadersSynced {
        account: AccountId::new(account),
        mailbox: mailbox.into(),
        messages: msgs,
        removed: vec![],
        end_reached: false,
        new_mail: false,
    }
}

/// A page from the local cache for `view`.
fn page(view: View, msgs: Vec<MessageSummary>, end_reached: bool) -> Action {
    Action::PageLoaded {
        view,
        messages: msgs,
        end_reached,
    }
}

/// Accounts `a` and `b`, `a` inbox holding uids 1..=n, the view is `a`/INBOX. The local cache
/// starts empty (both first pages arrive empty and complete), then a sync delivers the rows.
fn loaded(n: u32) -> AppState {
    let mut s = AppState::default();
    reduce(&mut s, Action::AccountsLoaded(vec![acct("a"), acct("b")]));
    reduce(
        &mut s,
        Action::SelectView(View::mailbox(AccountId::new("a"), "INBOX")),
    );
    reduce(&mut s, page(View::Unified, vec![], true));
    reduce(
        &mut s,
        page(View::mailbox(AccountId::new("a"), "INBOX"), vec![], true),
    );
    let rows = (1..=n).map(|u| row(&inbox("a", u), Flags::EMPTY)).collect();
    reduce(&mut s, sync_msg("a", "INBOX", rows));
    s
}

fn items(s: &AppState) -> Vec<u32> {
    s.current_list()
        .map(|l| l.items.iter().map(|m| m.id.uid).collect())
        .unwrap_or_default()
}

fn op(kind: OpKind, ids: Vec<MessageId>, secs: i64) -> Action {
    Action::Op {
        kind,
        targets: ids,
        now: Timestamp::from_secs(secs),
    }
}

fn the_op(fx: &[Effect]) -> PendingOp {
    match fx.first() {
        Some(Effect::EnqueueOp(op)) => op.clone(),
        other => panic!("expected EnqueueOp, got {other:?}"),
    }
}

fn parsed(subject: &str) -> Box<ParsedMessage> {
    Box::new(ParsedMessage {
        subject: subject.into(),
        ..ParsedMessage::default()
    })
}

fn draft(to: &[&str]) -> Box<Draft> {
    Box::new(Draft {
        to: to.iter().map(|e| Address::new(*e)).collect(),
        subject: "Hi".into(),
        ..Draft::default()
    })
}

// ---- selection and lists --------------------------------------------------------------------

#[test]
fn accounts_loaded_syncs_every_account_and_shows_unified_loading() {
    let mut s = AppState::default();
    let fx = reduce(&mut s, Action::AccountsLoaded(vec![acct("a"), acct("b")]));
    assert_eq!(
        fx,
        vec![
            Effect::LoadMore {
                view: View::Unified,
                before: None
            },
            Effect::Sync(AccountId::new("a")),
            Effect::Sync(AccountId::new("b"))
        ]
    );
    assert!(s.lists[&View::Unified].loading);
    assert!(s.lists[&View::Unified].paged);
}

#[test]
fn accounts_loaded_drops_state_of_removed_accounts() {
    let mut s = loaded(2);
    reduce(
        &mut s,
        Action::ConnectivityChanged {
            account: AccountId::new("a"),
            state: Connectivity::Offline,
        },
    );
    reduce(
        &mut s,
        Action::IndexProgress {
            account: AccountId::new("a"),
            done: 1,
            total: 5,
        },
    );
    reduce(&mut s, Action::AccountsLoaded(vec![acct("b")]));
    assert_eq!(s.selection.view, View::Unified);
    assert!(
        !s.lists
            .contains_key(&View::mailbox(AccountId::new("a"), "INBOX"))
    );
    assert!(s.connectivity.is_empty() && s.indexing.is_empty());
}

#[test]
fn select_view_table() {
    let a = AccountId::new("a");
    // Effects: one Sync per affected account, plus the first page of a list not paged yet.
    let cases = [
        (View::Unified, 2, true),
        (View::mailbox(a.clone(), "Archive"), 2, true),
        (View::mailbox(AccountId::new("zzz"), "INBOX"), 0, false),
    ];
    for (view, effects, switches) in cases {
        let mut s = loaded(1);
        let fx = reduce(&mut s, Action::SelectView(view.clone()));
        assert_eq!(fx.len(), effects, "{view:?}");
        assert_eq!(s.selection.view == view, switches, "{view:?}");
    }
}

#[test]
fn select_view_clears_selection_reader_and_search() {
    let mut s = loaded(2);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    reduce(&mut s, Action::Search("x".into()));
    reduce(&mut s, Action::SelectView(View::Unified));
    assert_eq!(s.selection.message, None);
    assert_eq!(s.reader, Reader::None);
    assert_eq!(s.search, Search::default());
}

#[test]
fn refresh_syncs_current_view() {
    let mut s = loaded(1);
    assert_eq!(
        reduce(&mut s, Action::Refresh),
        vec![Effect::Sync(AccountId::new("a"))]
    );
}

#[test]
fn headers_are_sorted_newest_first_and_deduplicated() {
    let mut s = loaded(0);
    let rows = vec![
        row(&inbox("a", 3), Flags::EMPTY),
        row(&inbox("a", 9), Flags::EMPTY),
        row(&inbox("a", 3), Flags::SEEN), // duplicate: the later wins
        row(&inbox("a", 5), Flags::EMPTY),
    ];
    reduce(&mut s, sync_msg("a", "INBOX", rows));
    assert_eq!(items(&s), vec![9, 5, 3]);
    assert!(
        s.current_list().unwrap().items[2]
            .flags
            .contains(Flags::SEEN)
    );
    assert!(!s.current_list().unwrap().loading);
    assert_eq!(s.current_list().unwrap().position(&inbox("a", 5)), Some(1));
}

#[test]
fn equal_dates_are_ordered_by_id() {
    let mut s = loaded(0);
    let mut x = row(&inbox("a", 1), Flags::EMPTY);
    let mut y = row(&inbox("a", 2), Flags::EMPTY);
    x.date = Timestamp::from_secs(5);
    y.date = Timestamp::from_secs(5);
    reduce(&mut s, sync_msg("a", "INBOX", vec![x, y]));
    assert_eq!(items(&s), vec![2, 1]);
}

#[test]
fn headers_synced_updates_unified_for_inbox_only() {
    let mut s = loaded(0);
    reduce(
        &mut s,
        page(View::mailbox(AccountId::new("a"), "Archive"), vec![], true),
    );
    reduce(
        &mut s,
        sync_msg("a", "INBOX", vec![row(&inbox("a", 1), Flags::EMPTY)]),
    );
    reduce(
        &mut s,
        sync_msg("b", "INBOX", vec![row(&inbox("b", 2), Flags::EMPTY)]),
    );
    reduce(
        &mut s,
        sync_msg(
            "a",
            "Archive",
            vec![row(&mid("a", "Archive", 7), Flags::EMPTY)],
        ),
    );
    let unified: Vec<_> = s.lists[&View::Unified]
        .items
        .iter()
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(unified, vec![inbox("b", 2), inbox("a", 1)]);
    assert_eq!(
        s.lists[&View::mailbox(AccountId::new("a"), "Archive")]
            .items
            .len(),
        1
    );
}

#[test]
fn inbox_path_honours_special_folder_override() {
    let mut a = acct("a");
    a.special_folders = vec![(MailboxRole::Inbox, "Posteingang".into())];
    let mut s = AppState::default();
    reduce(&mut s, Action::AccountsLoaded(vec![a]));
    reduce(
        &mut s,
        sync_msg(
            "a",
            "Posteingang",
            vec![row(&mid("a", "Posteingang", 1), Flags::EMPTY)],
        ),
    );
    assert_eq!(s.lists[&View::Unified].items.len(), 1);
}

#[test]
fn headers_synced_ignores_unknown_account_and_foreign_rows() {
    let mut s = loaded(0);
    assert!(
        reduce(
            &mut s,
            sync_msg("zzz", "INBOX", vec![row(&inbox("zzz", 1), Flags::EMPTY)])
        )
        .is_empty()
    );
    assert!(
        !s.lists
            .contains_key(&View::mailbox(AccountId::new("zzz"), "INBOX"))
    );
    reduce(
        &mut s,
        sync_msg(
            "a",
            "INBOX",
            vec![
                row(&inbox("b", 1), Flags::EMPTY),
                row(&mid("a", "X", 2), Flags::EMPTY),
            ],
        ),
    );
    assert!(items(&s).is_empty());
}

/// `SelectMessages` anchored at the first id.
fn sel_many(ids: Vec<MessageId>) -> Action {
    let anchor = ids.first().cloned();
    Action::SelectMessages { ids, anchor }
}

#[test]
fn headers_synced_removes_vanished_messages_and_closes_reader() {
    let mut s = loaded(3);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    reduce(&mut s, sel_many(vec![inbox("a", 1), inbox("a", 3)]));
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    s.selection.multi = vec![inbox("a", 1)];
    s.search.results = vec![inbox("a", 1), inbox("a", 3)];
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![],
            removed: vec![inbox("a", 2), inbox("a", 1)],
            end_reached: false,
            new_mail: false,
        },
    );
    assert_eq!(items(&s), vec![3]);
    assert_eq!(s.selection.message, None);
    assert_eq!(s.reader, Reader::None);
    assert!(s.selection.multi.is_empty());
    assert_eq!(s.search.results, vec![inbox("a", 3)]);
}

#[test]
fn only_a_page_from_the_cache_marks_a_list_complete() {
    let mut s = AppState::default();
    reduce(&mut s, Action::AccountsLoaded(vec![acct("a")]));
    let a_inbox = View::mailbox(AccountId::new("a"), "INBOX");
    reduce(&mut s, Action::SelectView(a_inbox.clone()));
    // "Everything is cached" from a sync says nothing about what the list has loaded.
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![],
            removed: vec![],
            end_reached: true,
            new_mail: false,
        },
    );
    assert!(!s.lists[&a_inbox].end_reached);
    assert!(
        s.lists[&a_inbox].loading,
        "the first page is still on its way"
    );
    reduce(&mut s, page(a_inbox.clone(), vec![], true));
    assert!(s.lists[&a_inbox].end_reached && !s.lists[&a_inbox].loading);
    // Each view pages on its own.
    assert!(!s.lists[&View::Unified].end_reached);
    reduce(&mut s, page(View::Unified, vec![], true));
    assert!(s.lists[&View::Unified].end_reached);
}

/// The reported bug: after a restart the list held only the one message that arrived since
/// the last run, because nothing read the cache and the sync marked the list complete.
#[test]
fn restart_shows_the_cached_mail_and_keeps_paging() {
    let mut s = AppState::default();
    let fx = reduce(&mut s, Action::AccountsLoaded(vec![acct("a")]));
    assert!(fx.contains(&Effect::LoadMore {
        view: View::Unified,
        before: None
    }));
    // Incremental sync after the restart: one new message, nothing left to back-fill.
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![row(&inbox("a", 100), Flags::EMPTY)],
            removed: vec![],
            end_reached: true,
            new_mail: true,
        },
    );
    // The first page from the cache: the 50 newest of many (the new one included).
    let cached: Vec<_> = (51..=100)
        .rev()
        .map(|u| row(&inbox("a", u), Flags::EMPTY))
        .collect();
    reduce(&mut s, page(View::Unified, cached, false));
    let list = &s.lists[&View::Unified];
    assert_eq!(list.items.len(), 50);
    assert!(!list.end_reached && !list.loading);
    // Scrolling on asks for rows older than the last one.
    let fx = reduce(&mut s, Action::LoadMore);
    assert_eq!(
        fx,
        vec![Effect::LoadMore {
            view: View::Unified,
            before: Some(Timestamp::from_secs(51))
        }]
    );
}

#[test]
fn sync_rows_stay_inside_the_loaded_window() {
    let mut s = AppState::default();
    reduce(&mut s, Action::AccountsLoaded(vec![acct("a")]));
    let a_inbox = View::mailbox(AccountId::new("a"), "INBOX");
    let archive = View::mailbox(AccountId::new("a"), "Archive");
    reduce(&mut s, Action::SelectView(a_inbox.clone()));
    let cached = (40..=50)
        .rev()
        .map(|u| row(&inbox("a", u), Flags::EMPTY))
        .collect();
    reduce(&mut s, page(a_inbox.clone(), cached, false));
    // New mail (newer), a flag change inside the window, and back-filled old rows.
    let rows = vec![
        row(&inbox("a", 60), Flags::EMPTY),
        row(&inbox("a", 45), Flags::SEEN),
        row(&inbox("a", 3), Flags::EMPTY),
    ];
    reduce(&mut s, sync_msg("a", "INBOX", rows));
    let uids: Vec<u32> = s.lists[&a_inbox].items.iter().map(|m| m.id.uid).collect();
    assert_eq!(uids.first(), Some(&60));
    assert_eq!(
        uids.last(),
        Some(&40),
        "uid 3 comes with a later page, not as a gap"
    );
    let seen = &s.lists[&a_inbox].items[s.lists[&a_inbox].position(&inbox("a", 45)).unwrap()];
    assert!(seen.flags.contains(Flags::SEEN));
    // A folder nobody opened collects nothing; its first page will contain the rows.
    reduce(
        &mut s,
        sync_msg(
            "a",
            "Archive",
            vec![row(&mid("a", "Archive", 1), Flags::EMPTY)],
        ),
    );
    assert!(s.lists.get(&archive).is_none_or(|l| l.items.is_empty()));
}

#[test]
fn a_page_hides_rows_of_pending_operations() {
    let mut s = loaded(2);
    reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 10));
    let a_inbox = View::mailbox(AccountId::new("a"), "INBOX");
    reduce(
        &mut s,
        page(
            a_inbox.clone(),
            vec![
                row(&inbox("a", 2), Flags::EMPTY),
                row(&inbox("a", 1), Flags::EMPTY),
            ],
            true,
        ),
    );
    assert_eq!(items(&s), vec![1]);
}

#[test]
fn load_more_table() {
    // (end_reached, loading) -> emits an effect
    for (end, loading, emits) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let mut s = loaded(3);
        let list = s
            .lists
            .get_mut(&View::mailbox(AccountId::new("a"), "INBOX"))
            .unwrap();
        list.end_reached = end;
        list.loading = loading;
        let fx = reduce(&mut s, Action::LoadMore);
        assert_eq!(fx.len(), usize::from(emits));
        if emits {
            assert_eq!(
                fx[0],
                Effect::LoadMore {
                    view: View::mailbox(AccountId::new("a"), "INBOX"),
                    before: Some(Timestamp::from_secs(1))
                }
            );
            assert!(s.current_list().unwrap().loading);
        }
    }
    let mut s = AppState::default(); // no list at all
    assert!(reduce(&mut s, Action::LoadMore).is_empty());
}

#[test]
fn sync_failed_clears_loading_and_toasts() {
    let mut s = AppState::default();
    reduce(&mut s, Action::AccountsLoaded(vec![acct("a"), acct("b")]));
    reduce(
        &mut s,
        Action::SelectView(View::mailbox(AccountId::new("b"), "INBOX")),
    );
    reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "boom".into(),
        },
    );
    assert!(!s.lists[&View::Unified].loading);
    assert!(s.lists[&View::mailbox(AccountId::new("b"), "INBOX")].loading);
    assert_eq!(s.toasts[0].text, "Sync failed: boom");
}

// ---- notifications --------------------------------------------------------------------------

#[test]
fn new_mail_notifications_table() {
    let unread = |u| row(&inbox("a", u), Flags::EMPTY);
    let read = |u| row(&inbox("a", u), Flags::SEEN);
    let cases: Vec<(Vec<MessageSummary>, bool, bool, usize)> = vec![
        (vec![unread(5)], true, true, 1),
        (vec![unread(5), unread(6)], true, true, 2),
        (vec![read(5)], true, true, 0),
        (vec![unread(1)], true, true, 0),  // already known
        (vec![unread(5)], false, true, 0), // back-fill, not new mail
        (vec![unread(5)], true, false, 0), // notifications disabled
    ];
    for (msgs, new_mail, enabled, expected) in cases {
        let mut s = loaded(1);
        s.settings.notifications = enabled;
        let fx = reduce(
            &mut s,
            Action::HeadersSynced {
                account: AccountId::new("a"),
                mailbox: "INBOX".into(),
                messages: msgs,
                removed: vec![],
                end_reached: false,
                new_mail,
            },
        );
        assert_eq!(
            fx,
            if expected == 0 {
                vec![]
            } else {
                vec![Effect::NewMail(
                    (5..5 + u32::try_from(expected).unwrap())
                        .map(unread)
                        .collect(),
                )]
            }
        );
    }
}

#[test]
fn notification_without_sender_is_still_reported() {
    let mut s = loaded(0);
    let mut m = row(&inbox("a", 4), Flags::EMPTY);
    m.from = None;
    let fx = reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![m],
            removed: vec![],
            end_reached: false,
            new_mail: true,
        },
    );
    assert_eq!(fx.len(), 1);
    assert!(matches!(&fx[0], Effect::NewMail(v) if v.len() == 1 && v[0].from.is_none()));
}

// ---- reader ---------------------------------------------------------------------------------

#[test]
fn select_message_starts_fetch_and_is_idempotent() {
    let mut s = loaded(2);
    let fx = reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    assert_eq!(fx, vec![Effect::FetchBody(inbox("a", 2))]);
    assert_eq!(s.reader, Reader::Loading(inbox("a", 2)));
    assert!(reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2)))).is_empty());
    reduce(&mut s, Action::BodyFetched(inbox("a", 2), parsed("p")));
    assert!(reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2)))).is_empty());
    assert!(matches!(s.reader, Reader::Loaded { .. }));
}

#[test]
fn body_events_for_stale_selection_are_ignored() {
    let mut s = loaded(2);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    reduce(&mut s, Action::BodyFetched(inbox("a", 1), parsed("old")));
    reduce(&mut s, Action::BodyFailed(inbox("a", 1), "old".into()));
    assert_eq!(s.reader, Reader::Loading(inbox("a", 2)));
    reduce(&mut s, Action::BodyFetched(inbox("a", 2), parsed("new")));
    match &s.reader {
        Reader::Loaded { id, parsed } => {
            assert_eq!(id, &inbox("a", 2));
            assert_eq!(parsed.subject, "new");
        }
        other => panic!("{other:?}"),
    }
    // late duplicate for the same id must not replace a loaded reader
    reduce(&mut s, Action::BodyFailed(inbox("a", 2), "late".into()));
    assert!(matches!(s.reader, Reader::Loaded { .. }));
}

#[test]
fn body_failure_and_retry() {
    let mut s = loaded(1);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    reduce(
        &mut s,
        Action::BodyFailed(inbox("a", 1), "no network".into()),
    );
    assert_eq!(
        s.reader,
        Reader::Failed {
            id: inbox("a", 1),
            error: "no network".into()
        }
    );
    let fx = reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    assert_eq!(fx, vec![Effect::FetchBody(inbox("a", 1))]);
}

#[test]
fn deselect_and_multi_select() {
    let mut s = loaded(3);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    reduce(&mut s, Action::SelectMessage(None));
    assert_eq!(
        (s.selection.message.clone(), s.reader.clone()),
        (None, Reader::None)
    );

    reduce(
        &mut s,
        sel_many(vec![inbox("a", 1), inbox("a", 2), inbox("a", 1)]),
    );
    assert_eq!(s.selection.multi, vec![inbox("a", 1), inbox("a", 2)]);
    assert_eq!(s.reader, Reader::None);

    let fx = reduce(&mut s, sel_many(vec![inbox("a", 3)]));
    assert_eq!(fx, vec![Effect::FetchBody(inbox("a", 3))]);
    assert!(s.selection.multi.is_empty());

    reduce(&mut s, sel_many(vec![]));
    assert_eq!(s.selection.message, None);
}

#[test]
fn anchor_follows_the_selection() {
    let mut s = loaded(4);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    assert_eq!(s.selection.anchor, Some(inbox("a", 2)));

    reduce(
        &mut s,
        Action::SelectMessages {
            ids: vec![inbox("a", 1), inbox("a", 2), inbox("a", 3)],
            anchor: Some(inbox("a", 3)),
        },
    );
    assert_eq!(s.selection.anchor, Some(inbox("a", 3)));

    // One id opens the message and keeps the given anchor.
    reduce(
        &mut s,
        Action::SelectMessages {
            ids: vec![inbox("a", 1)],
            anchor: Some(inbox("a", 1)),
        },
    );
    assert_eq!(s.selection.message, Some(inbox("a", 1)));
    assert_eq!(s.selection.anchor, Some(inbox("a", 1)));

    reduce(&mut s, Action::SelectMessage(None));
    assert_eq!(s.selection.anchor, None);

    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    reduce(
        &mut s,
        Action::SelectView(View::mailbox(AccountId::new("a"), "INBOX")),
    );
    assert_eq!(s.selection.anchor, None);
}

#[test]
fn anchor_is_cleared_when_its_row_is_removed() {
    let mut s = loaded(3);
    reduce(&mut s, sel_many(vec![inbox("a", 1), inbox("a", 2)]));
    assert_eq!(s.selection.anchor, Some(inbox("a", 1)));
    reduce(&mut s, op(OpKind::Archive, vec![inbox("a", 3)], 0));
    assert_eq!(s.selection.anchor, Some(inbox("a", 1)));
    reduce(&mut s, op(OpKind::Archive, vec![inbox("a", 1)], 0));
    assert_eq!(s.selection.anchor, None);
    assert_eq!(s.selection.multi, vec![inbox("a", 2)]);
}

#[test]
fn anchor_is_cleared_when_sync_removes_its_row() {
    let mut s = loaded(3);
    reduce(&mut s, sel_many(vec![inbox("a", 1), inbox("a", 3)]));
    s.selection.anchor = Some(inbox("a", 1));
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![],
            removed: vec![inbox("a", 1)],
            end_reached: false,
            new_mail: false,
        },
    );
    assert_eq!(s.selection.anchor, None);
}

#[test]
fn hidden_messages_cannot_be_selected() {
    let mut s = loaded(3);
    reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 0));
    assert!(reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2)))).is_empty());
    reduce(&mut s, sel_many(vec![inbox("a", 2), inbox("a", 3)]));
    assert_eq!(s.selection.message, Some(inbox("a", 3)));
}

// ---- optimistic ops -------------------------------------------------------------------------

#[test]
fn op_kinds_table() {
    // kind, rows removed, resulting flags of uid 2
    let cases = [
        (OpKind::Delete, true, Flags::EMPTY),
        (OpKind::Archive, true, Flags::EMPTY),
        (OpKind::Spam, true, Flags::EMPTY),
        (OpKind::NotSpam, true, Flags::EMPTY),
        (OpKind::MarkRead(true), false, Flags::SEEN),
        (OpKind::MarkRead(false), false, Flags::EMPTY),
        (OpKind::Star(true), false, Flags::FLAGGED),
        (OpKind::Star(false), false, Flags::SEEN), // starts as SEEN | FLAGGED
    ];
    for (kind, removed, flags) in cases {
        let mut s = loaded(0);
        s.settings.star = true;
        let start = if kind == OpKind::Star(false) {
            Flags::SEEN | Flags::FLAGGED
        } else {
            Flags::EMPTY
        };
        let start = if kind == OpKind::MarkRead(false) {
            Flags::SEEN
        } else {
            start
        };
        reduce(
            &mut s,
            sync_msg(
                "a",
                "INBOX",
                vec![
                    row(&inbox("a", 1), Flags::EMPTY),
                    row(&inbox("a", 2), start),
                ],
            ),
        );
        let fx = reduce(&mut s, op(kind.clone(), vec![inbox("a", 2)], 10));
        let queued = the_op(&fx);
        assert_eq!(queued.kind, kind);
        assert_eq!(queued.targets, vec![inbox("a", 2)]);
        assert_eq!(
            queued.not_before,
            Timestamp::from_secs(10).plus_millis(UNDO_WINDOW_MS)
        );
        assert_eq!(queued.attempts, 0);
        assert_eq!(fx.len(), 1);
        if removed {
            assert_eq!(items(&s), vec![1], "{kind:?}");
            assert_eq!(s.lists[&View::Unified].items.len(), 1);
        } else {
            assert_eq!(items(&s), vec![2, 1], "{kind:?}");
            assert_eq!(s.current_list().unwrap().items[0].flags, flags, "{kind:?}");
        }
        assert_eq!(s.toasts.len(), 1);
        assert_eq!(s.toasts[0].text, kind.toast_text());
        assert_eq!(s.toasts[0].op_id, Some(queued.id));
        assert_eq!(s.toasts[0].expires_at, queued.not_before);
        assert_eq!(s.pending_op(queued.id).unwrap().phase, OpPhase::Undoable);
    }
}

#[test]
fn undo_restores_rows_in_order_with_flags() {
    let mut s = loaded(0);
    let rows: Vec<_> = (1..=5)
        .map(|u| {
            row(
                &inbox("a", u),
                if u == 3 { Flags::SEEN } else { Flags::EMPTY },
            )
        })
        .collect();
    reduce(&mut s, sync_msg("a", "INBOX", rows));
    let before = s.clone();
    let fx = reduce(
        &mut s,
        op(
            OpKind::Delete,
            vec![inbox("a", 4), inbox("a", 2), inbox("a", 3)],
            0,
        ),
    );
    let queued = the_op(&fx);
    assert_eq!(items(&s), vec![5, 1]);
    let fx = reduce(&mut s, Action::Undo(queued.id));
    assert_eq!(fx, vec![Effect::CancelOp(queued.id)]);
    assert_eq!(s.lists, before.lists);
    assert!(s.toasts.is_empty() && s.pending_ops.is_empty());
}

#[test]
fn undo_flag_op_restores_flags() {
    let mut s = loaded(2);
    let fx = reduce(
        &mut s,
        op(
            OpKind::MarkRead(true),
            vec![inbox("a", 1), inbox("a", 2)],
            0,
        ),
    );
    assert!(
        s.current_list()
            .unwrap()
            .items
            .iter()
            .all(|m| m.flags.contains(Flags::SEEN))
    );
    reduce(&mut s, Action::Undo(the_op(&fx).id));
    assert!(
        s.current_list()
            .unwrap()
            .items
            .iter()
            .all(|m| m.flags.is_empty())
    );
}

#[test]
fn undo_ignored_for_unknown_or_executing_ops() {
    let mut s = loaded(1);
    assert!(reduce(&mut s, Action::Undo(OpId(99))).is_empty());
    let queued = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    reduce(&mut s, Action::Tick(Timestamp::from_secs(6)));
    assert!(reduce(&mut s, Action::Undo(queued.id)).is_empty());
    assert!(items(&s).is_empty());
}

#[test]
fn tick_releases_op_after_window() {
    let mut s = loaded(2);
    let queued = the_op(&reduce(
        &mut s,
        op(OpKind::Archive, vec![inbox("a", 2)], 100),
    ));
    let before = queued.not_before.as_millis();
    assert!(reduce(&mut s, Action::Tick(Timestamp::from_millis(before - 1))).is_empty());
    assert_eq!(s.toasts.len(), 1);
    let fx = reduce(&mut s, Action::Tick(Timestamp::from_millis(before)));
    assert_eq!(fx, vec![Effect::ExecuteOp(queued.id)]);
    assert!(s.toasts.is_empty());
    assert_eq!(s.pending_op(queued.id).unwrap().phase, OpPhase::Executing);
    // idempotent
    assert!(reduce(&mut s, Action::Tick(Timestamp::from_millis(before + 5))).is_empty());
}

#[test]
fn dismissing_op_toast_commits_immediately() {
    let mut s = loaded(1);
    let queued = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    let toast = s.toasts[0].id;
    assert_eq!(
        reduce(&mut s, Action::DismissToast(toast)),
        vec![Effect::ExecuteOp(queued.id)]
    );
    assert!(s.toasts.is_empty());
    assert!(reduce(&mut s, Action::DismissToast(toast)).is_empty());
}

#[test]
fn error_toast_can_be_dismissed_and_expires() {
    let mut s = AppState::default();
    reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "x".into(),
        },
    );
    reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "y".into(),
        },
    );
    assert_eq!(s.toasts.len(), 1, "the second error replaced the first");
    assert_eq!(s.toasts[0].text, "Sync failed: y");
    let first = s.toasts[0].id;
    assert!(reduce(&mut s, Action::DismissToast(first)).is_empty());
    assert!(s.toasts.is_empty());
    reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "z".into(),
        },
    );
    assert_ne!(first, s.toasts[0].id);
    reduce(&mut s, Action::Tick(Timestamp::from_millis(TOAST_MS - 1)));
    assert_eq!(s.toasts.len(), 1);
    reduce(&mut s, Action::Tick(Timestamp::from_millis(TOAST_MS)));
    assert!(s.toasts.is_empty());
    assert_eq!(s.now, Timestamp::from_millis(TOAST_MS));
    reduce(&mut s, Action::Tick(Timestamp::from_secs(0))); // the clock never runs backwards
    assert_eq!(s.now, Timestamp::from_millis(TOAST_MS));
}

#[test]
fn op_success_and_retryable_failure() {
    let mut s = loaded(2);
    let queued = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    reduce(&mut s, Action::Tick(Timestamp::from_secs(5)));
    for n in 1..=3 {
        let fx = reduce(
            &mut s,
            Action::OpFailed {
                op: queued.id,
                retryable: true,
                error: "offline".into(),
            },
        );
        assert!(fx.is_empty());
        assert_eq!(s.pending_op(queued.id).unwrap().op.attempts, n);
        assert_eq!(items(&s), vec![2]);
        assert!(s.toasts.is_empty());
    }
    reduce(&mut s, Action::OpSucceeded(queued.id));
    assert!(s.pending_ops.is_empty());
    assert_eq!(items(&s), vec![2]);
}

#[test]
fn op_success_inside_window_drops_toast() {
    let mut s = loaded(1);
    let queued = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    reduce(&mut s, Action::OpSucceeded(queued.id));
    assert!(s.toasts.is_empty() && s.pending_ops.is_empty());
}

#[test]
fn permanent_failure_reverts_and_shows_error() {
    let mut s = loaded(3);
    let before = s.lists.clone();
    let queued = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 0)));
    reduce(&mut s, Action::Tick(Timestamp::from_secs(5)));
    let fx = reduce(
        &mut s,
        Action::OpFailed {
            op: queued.id,
            retryable: false,
            error: "no Trash".into(),
        },
    );
    assert_eq!(fx, vec![Effect::CancelOp(queued.id)]);
    assert_eq!(s.lists, before);
    assert!(s.pending_ops.is_empty());
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.toasts[0].text, "Moved to Trash failed: no Trash");
    assert_eq!(s.toasts[0].op_id, None);
    // unknown op: ignored
    assert!(
        reduce(
            &mut s,
            Action::OpFailed {
                op: OpId(77),
                retryable: false,
                error: String::new()
            }
        )
        .is_empty()
    );
}

#[test]
fn star_is_ignored_when_feature_is_off() {
    let mut s = loaded(1);
    assert!(reduce(&mut s, op(OpKind::Star(true), vec![inbox("a", 1)], 0)).is_empty());
    assert!(s.toasts.is_empty());
    reduce(
        &mut s,
        Action::SetFeatures(FeatureFlags {
            star: true,
            ..FeatureFlags::default()
        }),
    );
    assert_eq!(
        reduce(&mut s, op(OpKind::Star(true), vec![inbox("a", 1)], 0)).len(),
        1
    );
}

#[test]
fn ops_are_split_per_account_deduplicated_and_numbered() {
    let mut s = loaded(0);
    reduce(
        &mut s,
        sync_msg("b", "INBOX", vec![row(&inbox("b", 1), Flags::EMPTY)]),
    );
    reduce(
        &mut s,
        sync_msg("a", "INBOX", vec![row(&inbox("a", 1), Flags::EMPTY)]),
    );
    let fx = reduce(
        &mut s,
        op(
            OpKind::Delete,
            vec![inbox("b", 1), inbox("a", 1), inbox("b", 1), inbox("a", 9)],
            0,
        ),
    );
    assert_eq!(fx.len(), 2);
    let (first, second) = (the_op(&fx[..1]), the_op(&fx[1..]));
    assert_eq!((first.id, second.id), (OpId(0), OpId(1)));
    assert_eq!(first.targets, vec![inbox("a", 1), inbox("a", 9)]);
    assert_eq!(second.targets, vec![inbox("b", 1)]);
    assert_eq!(s.toasts.len(), 2);
    assert!(s.lists[&View::Unified].items.is_empty());
    assert!(reduce(&mut s, op(OpKind::Delete, vec![], 0)).is_empty());
}

#[test]
fn removed_selection_is_closed() {
    let mut s = loaded(3);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 2))));
    reduce(&mut s, op(OpKind::Archive, vec![inbox("a", 2)], 0));
    assert_eq!(
        (s.selection.message.clone(), s.reader.clone()),
        (None, Reader::None)
    );
    reduce(&mut s, sel_many(vec![inbox("a", 1), inbox("a", 3)]));
    reduce(&mut s, op(OpKind::Archive, vec![inbox("a", 3)], 0));
    assert_eq!(s.selection.multi, vec![inbox("a", 1)]);
}

#[test]
fn sync_does_not_resurrect_hidden_rows_or_lose_pending_flags() {
    let mut s = loaded(3);
    reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 3)], 0));
    reduce(&mut s, op(OpKind::MarkRead(true), vec![inbox("a", 1)], 0));
    reduce(
        &mut s,
        sync_msg(
            "a",
            "INBOX",
            (1..=3).map(|u| row(&inbox("a", u), Flags::EMPTY)).collect(),
        ),
    );
    assert_eq!(items(&s), vec![2, 1]);
    assert!(
        s.current_list().unwrap().items[1]
            .flags
            .contains(Flags::SEEN)
    );
    assert!(
        !s.current_list().unwrap().items[0]
            .flags
            .contains(Flags::SEEN)
    );
}

#[test]
fn flag_deltas_compose_in_order() {
    let mut s = loaded(1);
    s.settings.star = true;
    for (kind, secs) in [
        (OpKind::MarkRead(true), 0),
        (OpKind::MarkRead(false), 1),
        (OpKind::Star(true), 2),
    ] {
        reduce(&mut s, op(kind, vec![inbox("a", 1)], secs));
    }
    reduce(
        &mut s,
        sync_msg("a", "INBOX", vec![row(&inbox("a", 1), Flags::SEEN)]),
    );
    assert_eq!(s.current_list().unwrap().items[0].flags, Flags::FLAGGED);
}

#[test]
fn undo_of_overlapping_ops_keeps_the_other_op_effective() {
    // Delete #1 then Archive #2 on the same message: undoing #1 must not resurrect the row.
    let mut s = loaded(2);
    let first = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 0)));
    let second = the_op(&reduce(&mut s, op(OpKind::Archive, vec![inbox("a", 2)], 0)));
    reduce(&mut s, Action::Undo(first.id));
    assert_eq!(items(&s), vec![1]);
    reduce(&mut s, Action::Undo(second.id));
    assert_eq!(items(&s), vec![1]); // second had no snapshot: nothing left to restore it
}

#[test]
fn flag_undo_restores_only_its_own_bit() {
    let mut s = loaded(1);
    s.settings.star = true;
    let read = the_op(&reduce(
        &mut s,
        op(OpKind::MarkRead(true), vec![inbox("a", 1)], 0),
    ));
    let star = the_op(&reduce(
        &mut s,
        op(OpKind::Star(true), vec![inbox("a", 1)], 0),
    ));
    // The star replaced the read op's toast, which committed the read op: only the star is
    // undoable, and undoing it leaves the read bit alone.
    assert!(reduce(&mut s, Action::Undo(read.id)).is_empty());
    reduce(&mut s, Action::Undo(star.id));
    assert_eq!(s.current_list().unwrap().items[0].flags, Flags::SEEN);
}

// ---- one toast at a time --------------------------------------------------------------------

fn delete_uid(s: &mut AppState, uid: u32) -> Vec<Effect> {
    reduce(s, op(OpKind::Delete, vec![inbox("a", uid)], 0))
}

#[test]
fn new_action_replaces_the_toast_and_commits_the_old_op() {
    let mut s = loaded(5);
    let first = the_op(&delete_uid(&mut s, 5));
    let old_toast = s.toasts[0].id;
    let fx = delete_uid(&mut s, 4);
    let second = match fx.as_slice() {
        [Effect::EnqueueOp(op), Effect::ExecuteOp(released)] => {
            assert_eq!(*released, first.id);
            op.clone()
        }
        other => panic!("expected enqueue then release, got {other:?}"),
    };
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.toasts[0].op_id, Some(second.id));
    assert_ne!(s.toasts[0].id, old_toast);
    let tracked = |id| s.pending_ops.iter().find(|t| t.op.id == id).unwrap();
    assert_eq!(tracked(first.id).phase, OpPhase::Executing);
    assert_eq!(tracked(second.id).phase, OpPhase::Undoable);
    // The first op can no longer be undone; undoing the second restores only its row.
    assert!(reduce(&mut s, Action::Undo(first.id)).is_empty());
    assert_eq!(items(&s), vec![3, 2, 1]);
    reduce(&mut s, Action::Undo(second.id));
    assert_eq!(items(&s), vec![4, 3, 2, 1]);
    assert!(s.toasts.is_empty());
}

#[test]
fn rapid_actions_leave_one_toast() {
    let mut s = loaded(30);
    let mut released = 0;
    for uid in (1..=30).rev() {
        released += delete_uid(&mut s, uid)
            .iter()
            .filter(|e| matches!(e, Effect::ExecuteOp(_)))
            .count();
        assert_eq!(s.toasts.len(), 1);
    }
    assert_eq!(released, 29);
    let undoable = s
        .pending_ops
        .iter()
        .filter(|t| t.phase == OpPhase::Undoable)
        .count();
    assert_eq!(undoable, 1);
    // The one toast ends on the normal schedule.
    reduce(
        &mut s,
        Action::Tick(Timestamp::from_secs(0).plus_millis(UNDO_WINDOW_MS)),
    );
    assert!(s.toasts.is_empty());
}

#[test]
fn toasts_of_one_multi_account_action_coexist_and_are_replaced_together() {
    let mut s = loaded(2);
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("b"),
            mailbox: "INBOX".into(),
            messages: vec![row(&inbox("b", 1), Flags::EMPTY)],
            removed: vec![],
            end_reached: false,
            new_mail: false,
        },
    );
    let fx = reduce(
        &mut s,
        op(OpKind::Delete, vec![inbox("a", 1), inbox("b", 1)], 0),
    );
    assert_eq!(fx.len(), 2);
    assert_eq!(s.toasts.len(), 2);
    let both: Vec<ToastId> = s.toasts.iter().map(|t| t.id).collect();
    let fx = delete_uid(&mut s, 2);
    assert_eq!(s.toasts.len(), 1);
    assert!(s.toasts.iter().all(|t| !both.contains(&t.id)));
    let released = fx
        .iter()
        .filter(|e| matches!(e, Effect::ExecuteOp(_)))
        .count();
    assert_eq!(released, 2, "both replaced ops were committed");
}

#[test]
fn error_toast_is_replaced_by_an_action_toast() {
    let mut s = loaded(2);
    reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "boom".into(),
        },
    );
    delete_uid(&mut s, 1);
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.toasts[0].text, "Moved to Trash");
}

#[test]
fn non_undo_toast_replaces_an_undo_toast_and_commits_its_op() {
    let mut s = loaded(2);
    let queued = the_op(&delete_uid(&mut s, 2));
    let fx = reduce(
        &mut s,
        Action::SyncFailed {
            account: AccountId::new("a"),
            error: "boom".into(),
        },
    );
    assert_eq!(fx, vec![Effect::ExecuteOp(queued.id)]);
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.toasts[0].op_id, None);
    assert_eq!(s.pending_ops[0].phase, OpPhase::Executing);
    // A failure toast of an op replaces whatever is shown, too.
    let next = the_op(&delete_uid(&mut s, 1));
    reduce(
        &mut s,
        Action::OpFailed {
            op: next.id,
            retryable: false,
            error: "no Trash".into(),
        },
    );
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.toasts[0].text, "Moved to Trash failed: no Trash");
}

#[test]
fn steps_without_new_toasts_keep_the_toast() {
    let mut s = loaded(2);
    delete_uid(&mut s, 2);
    reduce(&mut s, Action::Refresh);
    reduce(&mut s, Action::SelectMessage(Some(inbox("a", 1))));
    assert_eq!(s.toasts.len(), 1);
    assert_eq!(s.pending_ops[0].phase, OpPhase::Undoable);
}

#[test]
fn restore_ops_hides_rows_and_advances_counter() {
    let mut s = loaded(3);
    let persisted = PendingOp {
        id: OpId(7),
        kind: OpKind::Delete,
        targets: vec![inbox("a", 3)],
        not_before: Timestamp::from_secs(1),
        attempts: 2,
    };
    let fx = reduce(
        &mut s,
        Action::RestoreOps {
            ops: vec![persisted.clone(), persisted.clone()],
            next_op_id: 5,
        },
    );
    assert!(fx.is_empty());
    assert_eq!(s.pending_ops.len(), 1);
    assert_eq!(s.pending_ops[0].phase, OpPhase::Executing);
    assert_eq!(items(&s), vec![2, 1]);
    let next = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    assert_eq!(next.id, OpId(8));
    // permanent failure of a restored op has no snapshot, the next sync restores the row
    reduce(
        &mut s,
        Action::OpFailed {
            op: OpId(7),
            retryable: false,
            error: "x".into(),
        },
    );
    reduce(
        &mut s,
        Action::RestoreOps {
            ops: vec![],
            next_op_id: 100,
        },
    );
    assert_eq!(
        the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 0))).id,
        OpId(100)
    );
}

// ---- search ---------------------------------------------------------------------------------

#[test]
fn search_flow_and_stale_results() {
    let mut s = loaded(2);
    let fx = reduce(&mut s, Action::Search("  hello  ".into()));
    assert_eq!(
        fx,
        vec![Effect::RunSearch {
            query: parse_query("hello"),
            text: "hello".into()
        }]
    );
    assert_eq!(s.search.state, SearchState::Searching);
    // same text again: no second search
    assert!(reduce(&mut s, Action::Search("hello".into())).is_empty());
    // newer query supersedes
    reduce(&mut s, Action::Search("world".into()));
    reduce(
        &mut s,
        Action::SearchResults {
            text: "hello".into(),
            ids: vec![inbox("a", 1)],
        },
    );
    assert_eq!(s.search.state, SearchState::Searching);
    assert!(s.search.results.is_empty());
    reduce(
        &mut s,
        Action::SearchResults {
            text: "world".into(),
            ids: vec![inbox("a", 2), inbox("a", 1), inbox("a", 2)],
        },
    );
    assert_eq!(s.search.state, SearchState::Done);
    assert_eq!(s.search.results, vec![inbox("a", 2), inbox("a", 1)]);
    // results after completion are ignored
    reduce(
        &mut s,
        Action::SearchResults {
            text: "world".into(),
            ids: vec![],
        },
    );
    assert_eq!(s.search.results.len(), 2);
    assert!(reduce(&mut s, Action::Search("world".into())).is_empty());
}

#[test]
fn search_summaries_follow_results_and_ignore_stale_text() {
    let mut s = loaded(1);
    reduce(&mut s, Action::Search("hello".into()));
    let m = |uid| row(&inbox("a", uid), Flags::EMPTY);
    // summaries of another query are dropped
    reduce(
        &mut s,
        Action::SearchSummaries {
            text: "old".into(),
            messages: vec![m(1)],
        },
    );
    assert!(s.search.summaries.is_empty());
    reduce(
        &mut s,
        Action::SearchSummaries {
            text: "hello".into(),
            messages: vec![m(1), m(2)],
        },
    );
    assert_eq!(s.search.summaries.len(), 2);
    // results that do not list a summary prune it
    reduce(
        &mut s,
        Action::SearchResults {
            text: "hello".into(),
            ids: vec![inbox("a", 2)],
        },
    );
    assert_eq!(s.search.summaries, vec![m(2)]);
    // a message that disappears is removed from both
    reduce(
        &mut s,
        Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![],
            removed: vec![inbox("a", 2)],
            end_reached: false,
            new_mail: false,
        },
    );
    assert!(s.search.summaries.is_empty());
}

#[test]
fn empty_search_and_clear_reset() {
    for action in [Action::Search("   ".into()), Action::ClearSearch] {
        let mut s = loaded(1);
        reduce(&mut s, Action::Search("x".into()));
        assert!(reduce(&mut s, action).is_empty());
        assert_eq!(s.search, Search::default());
        // late results of the cleared query are dropped
        reduce(
            &mut s,
            Action::SearchResults {
                text: "x".into(),
                ids: vec![inbox("a", 1)],
            },
        );
        assert_eq!(s.search, Search::default());
    }
}

#[test]
fn parsed_query_is_stored() {
    let mut s = loaded(1);
    reduce(&mut s, Action::Search("hello".into()));
    assert_eq!(s.search.query, parse_query("hello"));
    let _ = Term::Word(String::new()); // the model type is re-exported through the query
}

#[test]
fn search_failure_and_recovery() {
    let mut s = loaded(1);
    reduce(&mut s, Action::Search("x".into()));
    reduce(
        &mut s,
        Action::SearchFailed {
            text: "other".into(),
            error: "ignored".into(),
        },
    );
    assert_eq!(s.search.state, SearchState::Searching);
    reduce(
        &mut s,
        Action::SearchFailed {
            text: "x".into(),
            error: "index busy".into(),
        },
    );
    assert_eq!(s.search.state, SearchState::Failed("index busy".into()));
    let fx = reduce(&mut s, Action::Search("x".into()));
    assert_eq!(fx.len(), 1); // a failed query may be retried
}

#[test]
fn search_hides_messages_with_pending_ops() {
    let mut s = loaded(3);
    reduce(&mut s, Action::Search("q".into()));
    reduce(
        &mut s,
        Action::SearchResults {
            text: "q".into(),
            ids: vec![inbox("a", 3), inbox("a", 2), inbox("a", 1)],
        },
    );
    // deleting removes the hit at once ...
    let queued = the_op(&reduce(
        &mut s,
        op(OpKind::Delete, vec![inbox("a", 2), inbox("a", 1)], 0),
    ));
    assert_eq!(s.search.results, vec![inbox("a", 3)]);
    // ... and a re-run of the search cannot bring it back
    reduce(&mut s, Action::Search("q2".into()));
    reduce(
        &mut s,
        Action::SearchResults {
            text: "q2".into(),
            ids: vec![inbox("a", 2), inbox("a", 3)],
        },
    );
    assert_eq!(s.search.results, vec![inbox("a", 3)]);
    // undo after the query changed does not inject stale ids
    reduce(&mut s, Action::Undo(queued.id));
    assert_eq!(s.search.results, vec![inbox("a", 3)]);
}

#[test]
fn undo_restores_search_hits_at_their_position() {
    let mut s = loaded(4);
    reduce(&mut s, Action::Search("q".into()));
    let ids = vec![inbox("a", 4), inbox("a", 3), inbox("a", 2), inbox("a", 1)];
    reduce(
        &mut s,
        Action::SearchResults {
            text: "q".into(),
            ids: ids.clone(),
        },
    );
    let queued = the_op(&reduce(
        &mut s,
        op(OpKind::Delete, vec![inbox("a", 3), inbox("a", 1)], 0),
    ));
    reduce(&mut s, Action::Undo(queued.id));
    assert_eq!(s.search.results, ids);
}

// ---- connectivity, indexing, sending, settings ----------------------------------------------

#[test]
fn connectivity_transitions() {
    let mut s = loaded(0);
    let a = AccountId::new("a");
    let set = |s: &mut AppState, acc: &AccountId, c| {
        reduce(
            s,
            Action::ConnectivityChanged {
                account: acc.clone(),
                state: c,
            },
        )
    };
    assert!(s.is_online());
    assert!(set(&mut s, &a, Connectivity::Offline).is_empty());
    assert!(s.is_online()); // b is still online
    set(&mut s, &AccountId::new("b"), Connectivity::Offline);
    assert!(!s.is_online());
    assert_eq!(
        set(&mut s, &a, Connectivity::Online),
        vec![Effect::Sync(a.clone())]
    );
    assert!(s.is_online());
    assert!(set(&mut s, &a, Connectivity::Online).is_empty());
    assert!(set(&mut s, &AccountId::new("zzz"), Connectivity::Offline).is_empty());
    assert!(!s.connectivity.contains_key(&AccountId::new("zzz")));
    assert!(AppState::default().is_online());
}

#[test]
fn index_progress_lifecycle() {
    let mut s = loaded(0);
    let a = AccountId::new("a");
    let ev = |done, total| Action::IndexProgress {
        account: AccountId::new("a"),
        done,
        total,
    };
    reduce(&mut s, ev(12, 48));
    assert_eq!(
        s.indexing[&a],
        IndexProgress {
            done: 12,
            total: 48
        }
    );
    reduce(&mut s, ev(48, 48));
    assert!(s.indexing.is_empty());
    reduce(&mut s, ev(1, 2));
    reduce(&mut s, ev(0, 0));
    assert!(s.indexing.is_empty());
    reduce(
        &mut s,
        Action::IndexProgress {
            account: AccountId::new("zzz"),
            done: 1,
            total: 2,
        },
    );
    assert!(s.indexing.is_empty());
}

#[test]
fn send_flow() {
    let mut s = loaded(0);
    // no recipient: rejected locally
    assert!(reduce(&mut s, Action::Send(draft(&[]))).is_empty());
    assert_eq!(s.toasts[0].text, "Add at least one recipient");
    assert!(s.outbox.is_empty());

    let fx = reduce(&mut s, Action::Send(draft(&["x@example.org"])));
    let id = match &fx[..] {
        [Effect::Send { id, draft }] => {
            assert_eq!(draft.subject, "Hi");
            *id
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(s.outbox[0].status, SendStatus::Sending);
    // retry/discard of a message that is still sending do nothing
    assert!(reduce(&mut s, Action::RetrySend(id)).is_empty());
    reduce(&mut s, Action::DiscardSend(id));
    assert_eq!(s.outbox.len(), 1);

    let fx = reduce(
        &mut s,
        Action::SendFailed {
            id,
            error: "refused".into(),
        },
    );
    assert_eq!(
        fx,
        vec![Effect::ShowError("Could not send \"Hi\": refused".into())]
    );
    assert_eq!(s.outbox[0].status, SendStatus::Failed("refused".into()));
    let fx = reduce(&mut s, Action::RetrySend(id));
    assert!(matches!(&fx[..], [Effect::Send { id: i, .. }] if *i == id));
    reduce(&mut s, Action::SendFinished(id));
    assert!(s.outbox.is_empty());
    assert_eq!(s.toasts.last().unwrap().text, "Message sent");

    // unknown id and discard of a failed message
    assert!(
        reduce(
            &mut s,
            Action::SendFailed {
                id: SendId(99),
                error: String::new()
            }
        )
        .is_empty()
    );
    let fx = reduce(&mut s, Action::Send(draft(&["y@example.org"])));
    let Effect::Send { id: second, .. } = &fx[0] else {
        panic!()
    };
    assert_ne!(*second, id);
    reduce(
        &mut s,
        Action::SendFailed {
            id: *second,
            error: "e".into(),
        },
    );
    reduce(&mut s, Action::DiscardSend(*second));
    assert!(s.outbox.is_empty());
}

#[test]
fn recipients_in_cc_or_bcc_are_enough() {
    for field in 0..2 {
        let mut s = AppState::default();
        let mut d = Draft::default();
        if field == 0 {
            d.cc = vec![Address::new("c@example.org")];
        } else {
            d.bcc = vec![Address::new("b@example.org")];
        }
        assert_eq!(reduce(&mut s, Action::Send(Box::new(d))).len(), 1);
    }
}

#[test]
fn set_features_persists_only_on_change() {
    let mut s = AppState::new(FeatureFlags::default());
    assert!(reduce(&mut s, Action::SetFeatures(FeatureFlags::default())).is_empty());
    let flags = FeatureFlags {
        threading: true,
        ..FeatureFlags::default()
    };
    assert_eq!(
        reduce(&mut s, Action::SetFeatures(flags)),
        vec![Effect::PersistSettings(flags)]
    );
    assert_eq!(s.settings, flags);
}

#[test]
fn reduce_is_deterministic() {
    let script = || {
        let mut s = loaded(4);
        let mut all = Vec::new();
        all.extend(reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 2)], 0)));
        all.extend(reduce(&mut s, Action::Tick(Timestamp::from_secs(9))));
        (s, all)
    };
    assert_eq!(script(), script());
}

// ---- property test --------------------------------------------------------------------------

fn any_id() -> impl Strategy<Value = MessageId> {
    (
        prop::sample::select(vec!["a", "b"]),
        prop::sample::select(vec!["INBOX", "Archive"]),
        1u32..6,
    )
        .prop_map(|(a, m, u)| mid(a, m, u))
}

fn any_kind() -> impl Strategy<Value = OpKind> {
    prop_oneof![
        Just(OpKind::Delete),
        Just(OpKind::Archive),
        Just(OpKind::Spam),
        Just(OpKind::NotSpam),
        any::<bool>().prop_map(OpKind::MarkRead),
        any::<bool>().prop_map(OpKind::Star),
    ]
}

fn any_view() -> impl Strategy<Value = View> {
    prop_oneof![
        Just(View::Unified),
        (
            prop::sample::select(vec!["a", "b", "c"]),
            prop::sample::select(vec!["INBOX", "Archive"])
        )
            .prop_map(|(a, p)| View::mailbox(AccountId::new(a), p)),
    ]
}

fn any_action() -> impl Strategy<Value = Action> {
    let ids = || prop::collection::vec(any_id(), 0..4);
    let secs = 0i64..40;
    let text = prop::sample::select(vec!["", "x", "y", " x "]);
    prop_oneof![
        3 => any_view().prop_map(Action::SelectView),
        3 => prop::option::of(any_id()).prop_map(Action::SelectMessage),
        1 => (ids(), prop::option::of(any_id())).prop_map(|(ids, anchor)| Action::SelectMessages { ids, anchor }),
        1 => Just(Action::LoadMore),
        8 => (any_kind(), ids(), secs.clone()).prop_map(|(kind, targets, s)| op(kind, targets, s)),
        4 => (0u64..8).prop_map(|n| Action::Undo(OpId(n))),
        2 => (0u64..8).prop_map(|n| Action::DismissToast(ToastId(n))),
        3 => text.clone().prop_map(|t| Action::Search(t.into())),
        1 => Just(Action::ClearSearch),
        1 => any::<bool>().prop_map(|star| Action::SetFeatures(FeatureFlags { star, ..FeatureFlags::default() })),
        6 => secs.clone().prop_map(|s| Action::Tick(Timestamp::from_secs(s))),
        1 => Just(Action::AccountsLoaded(vec![acct("a"), acct("b")])),
        1 => Just(Action::AccountsLoaded(vec![acct("a")])),
        1 => (ids(), 20u64..24).prop_map(|(t, n)| Action::RestoreOps {
            ops: t.into_iter().enumerate().map(|(i, id)| PendingOp {
                id: OpId(20 + i as u64), kind: OpKind::Delete, targets: vec![id], not_before: Timestamp::from_secs(0), attempts: 0,
            }).collect(),
            next_op_id: n,
        }),
        6 => (prop::sample::select(vec!["a", "b", "c"]), prop::sample::select(vec!["INBOX", "Archive"]),
              prop::collection::vec((any_id(), 0u8..64), 0..5), ids(), any::<bool>(), any::<bool>())
            .prop_map(|(a, m, rows, removed, end_reached, new_mail)| Action::HeadersSynced {
                account: AccountId::new(a),
                mailbox: m.into(),
                messages: rows.into_iter().map(|(id, f)| row(&id, Flags(f))).collect(),
                removed,
                end_reached,
                new_mail,
            }),
        1 => (prop::sample::select(vec!["a", "b"])).prop_map(|a| Action::SyncFailed { account: AccountId::new(a), error: "e".into() }),
        2 => any_id().prop_map(|id| Action::BodyFetched(id, parsed("p"))),
        1 => any_id().prop_map(|id| Action::BodyFailed(id, "e".into())),
        3 => (text.clone(), ids()).prop_map(|(t, ids)| Action::SearchResults { text: t.trim().into(), ids }),
        1 => text.prop_map(|t| Action::SearchFailed { text: t.trim().into(), error: "e".into() }),
        3 => (0u64..8).prop_map(|n| Action::OpSucceeded(OpId(n))),
        3 => (0u64..8, any::<bool>()).prop_map(|(n, retryable)| Action::OpFailed { op: OpId(n), retryable, error: "e".into() }),
        1 => (prop::sample::select(vec!["a", "b"]), any::<bool>()).prop_map(|(a, on)| Action::ConnectivityChanged {
            account: AccountId::new(a),
            state: if on { Connectivity::Online } else { Connectivity::Offline },
        }),
        1 => (0u64..10, 0u64..10).prop_map(|(done, total)| Action::IndexProgress { account: AccountId::new("a"), done, total }),
        1 => Just(Action::Refresh),
        1 => Just(Action::Send(draft(&["x@example.org"]))),
        1 => (0u64..3).prop_map(|n| Action::SendFailed { id: SendId(n), error: "e".into() }),
        1 => (0u64..3).prop_map(|n| Action::RetrySend(SendId(n))),
        1 => (0u64..3).prop_map(|n| Action::DiscardSend(SendId(n))),
        1 => (0u64..3).prop_map(|n| Action::SendFinished(SendId(n))),
    ]
}

fn check_invariants(s: &AppState) -> Result<(), TestCaseError> {
    for (view, list) in &s.lists {
        prop_assert!(
            list.items
                .windows(2)
                .all(|w| row_order(&w[0], &w[1]).is_lt()),
            "unsorted or duplicate in {view:?}"
        );
    }
    let mut op_ids = HashSet::new();
    let mut hidden = HashSet::new();
    for t in &s.pending_ops {
        prop_assert!(op_ids.insert(t.op.id), "duplicate op id");
        prop_assert!(t.op.id.0 < s.next_op_id, "counter behind op id");
        let toasts = s.toasts.iter().filter(|x| x.op_id == Some(t.op.id)).count();
        prop_assert_eq!(
            toasts,
            usize::from(t.phase == OpPhase::Undoable),
            "toast/phase mismatch {:?}",
            t.op.id
        );
        if optimistic::removes_rows(&t.op.kind) {
            hidden.extend(t.op.targets.iter().cloned());
        }
    }
    // Toasts of one step only: at most one per account (the generator uses two) of an op.
    prop_assert!(s.toasts.len() <= 2, "toasts stacked");
    let mut toast_ids = HashSet::new();
    for t in &s.toasts {
        prop_assert!(toast_ids.insert(t.id), "duplicate toast id");
        if let Some(op) = t.op_id {
            prop_assert!(op_ids.contains(&op), "toast of unknown op");
        }
    }
    for list in s.lists.values() {
        prop_assert!(
            list.items.iter().all(|m| !hidden.contains(&m.id)),
            "hidden row visible"
        );
    }
    prop_assert!(
        s.search.results.iter().all(|id| !hidden.contains(id)),
        "hidden search hit"
    );
    let unique: HashSet<_> = s.search.results.iter().collect();
    prop_assert_eq!(unique.len(), s.search.results.len());
    let reader_id = match &s.reader {
        Reader::None => None,
        Reader::Loading(id) | Reader::Loaded { id, .. } | Reader::Failed { id, .. } => Some(id),
    };
    prop_assert_eq!(
        reader_id,
        s.selection.message.as_ref(),
        "reader out of sync with selection"
    );
    prop_assert!(
        s.selection
            .message
            .as_ref()
            .is_none_or(|m| !hidden.contains(m))
    );
    prop_assert!(s.selection.multi.is_empty() || s.selection.message.is_none());
    prop_assert!(s.search.state != SearchState::Idle || s.search == Search::default());
    let sends: HashSet<_> = s.outbox.iter().map(|e| e.id).collect();
    prop_assert_eq!(sends.len(), s.outbox.len());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn random_sequences_keep_invariants(actions in prop::collection::vec(any_action(), 1..40)) {
        let mut s = AppState::default();
        reduce(&mut s, Action::AccountsLoaded(vec![acct("a"), acct("b")]));
        for a in actions {
            let _ = reduce(&mut s, a);
            check_invariants(&s)?;
        }
    }
}

#[test]
fn op_on_search_only_hit_and_undo_after_view_is_gone() {
    let mut s = loaded(1);
    reduce(&mut s, Action::Search("q".into()));
    reduce(
        &mut s,
        Action::SearchResults {
            text: "q".into(),
            ids: vec![inbox("a", 50), inbox("a", 1)],
        },
    );
    let first = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 50)], 0)));
    assert_eq!(s.search.results, vec![inbox("a", 1)]);
    reduce(&mut s, Action::Undo(first.id));
    assert_eq!(s.search.results, vec![inbox("a", 50), inbox("a", 1)]);

    // The list the row came from disappears (account removed) before the undo.
    let second = the_op(&reduce(&mut s, op(OpKind::Delete, vec![inbox("a", 1)], 0)));
    reduce(&mut s, Action::AccountsLoaded(vec![acct("b")]));
    reduce(&mut s, Action::Undo(second.id));
    assert!(s.lists.keys().all(|v| matches!(v, View::Unified)));
    // A flag op whose rows are gone is harmless too.
    reduce(&mut s, Action::AccountsLoaded(vec![acct("a"), acct("b")]));
    let flag = the_op(&reduce(
        &mut s,
        op(OpKind::MarkRead(true), vec![inbox("a", 1)], 0),
    ));
    reduce(&mut s, Action::Undo(flag.id));
}

#[test]
fn undo_flag_op_with_other_pending_flag_op_reapplies_it() {
    let mut s = loaded(1);
    let first = the_op(&reduce(
        &mut s,
        op(OpKind::MarkRead(true), vec![inbox("a", 1)], 0),
    ));
    reduce(&mut s, op(OpKind::MarkRead(true), vec![inbox("a", 1)], 0));
    reduce(&mut s, Action::Undo(first.id));
    assert!(
        s.current_list().unwrap().items[0]
            .flags
            .contains(Flags::SEEN)
    );
}
