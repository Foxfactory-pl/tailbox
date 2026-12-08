//! `Effect::LoadMore`: the next page of a view, read from the repository (see the
//! [runtime docs](super)).

use crate::context::{EventSink, blocking};
use std::collections::BTreeMap;
use std::sync::Arc;
use tailbox_core::state::View;
use tailbox_core::{
    Account, AccountId, Action, MailRepository, MailboxRole, MessageSummary, PortResult, Timestamp,
};

/// Rows strictly older than `before` delivered per `LoadMore`.
pub const PAGE: u32 = 50;

/// Rows read from the repository per call while skipping to `before`.
const SCAN: u32 = PAGE * 4;

/// The rows to deliver after `before` and whether the repository is exhausted.
///
/// `fetch(limit, offset)` reads one page, newest first. Without `before` this is the first
/// page. Otherwise rows newer than `before` are skipped and rows at or before it are
/// collected until [`PAGE`] of them are strictly older.
pub(super) fn older_page(
    fetch: impl Fn(u32, u32) -> PortResult<Vec<MessageSummary>>,
    before: Option<Timestamp>,
) -> PortResult<(Vec<MessageSummary>, bool)> {
    let Some(before) = before else {
        let page = fetch(PAGE, 0)?;
        let exhausted = page.len() < PAGE as usize;
        return Ok((page, exhausted));
    };
    let mut out = Vec::new();
    let mut older = 0;
    let mut offset = 0;
    loop {
        let chunk = fetch(SCAN, offset)?;
        let full = chunk.len() == SCAN as usize;
        for m in chunk.into_iter().filter(|m| m.date <= before) {
            if m.date < before {
                older += 1;
            }
            out.push(m);
            if older == PAGE {
                return Ok((out, false));
            }
        }
        if !full {
            return Ok((out, true));
        }
        offset += SCAN;
    }
}

/// Inbox path of an account as the reducer sees it (override, else `INBOX`).
fn inbox_path(account: &Account) -> String {
    account
        .special_folders
        .iter()
        .find(|(role, _)| *role == MailboxRole::Inbox)
        .map_or_else(|| "INBOX".to_owned(), |(_, path)| path.clone())
}

fn synced(account: AccountId, mailbox: String, messages: Vec<MessageSummary>, end: bool) -> Action {
    Action::HeadersSynced {
        account,
        mailbox,
        messages,
        removed: Vec::new(),
        end_reached: end,
        new_mail: false,
    }
}

/// Read the page and emit the events.
pub(super) async fn run(
    repo: Arc<dyn MailRepository>,
    events: EventSink,
    view: View,
    before: Option<Timestamp>,
    accounts: Vec<Account>,
) {
    match view {
        View::Mailbox { account, path } => {
            let (a, p) = (account.clone(), path.clone());
            let page =
                blocking(move || older_page(|l, o| repo.messages(&a, &p, l, o), before)).await;
            events.emit(match page {
                Ok((rows, end)) => synced(account, path, rows, end),
                Err(e) => Action::SyncFailed {
                    account,
                    error: e.to_string(),
                },
            });
        }
        View::Unified => {
            match blocking(move || older_page(|l, o| repo.unified_inbox(l, o), before)).await {
                Ok((rows, end)) => {
                    let mut groups: BTreeMap<(AccountId, String), Vec<MessageSummary>> =
                        BTreeMap::new();
                    for m in rows {
                        groups
                            .entry((m.id.account.clone(), m.id.mailbox.clone()))
                            .or_default()
                            .push(m);
                    }
                    if end {
                        for a in &accounts {
                            groups.entry((a.id.clone(), inbox_path(a))).or_default();
                        }
                    }
                    for ((account, mailbox), messages) in groups {
                        events.emit(synced(account, mailbox, messages, end));
                    }
                }
                Err(e) => {
                    // One failure is enough for the reducer to stop the unified spinner.
                    if let Some(a) = accounts.first() {
                        events.emit(Action::SyncFailed {
                            account: a.id.clone(),
                            error: e.to_string(),
                        });
                    }
                }
            }
        }
    }
}
