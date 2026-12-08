//! `Effect::LoadMore`: the next page of a view, read from the repository (see the
//! [runtime docs](super)).

use crate::context::{EventSink, blocking};
use std::sync::Arc;
use tailbox_core::state::View;
use tailbox_core::{Account, Action, MailRepository, MessageSummary, PortResult, Timestamp};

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

/// Read the page and emit the events.
pub(super) async fn run(
    repo: Arc<dyn MailRepository>,
    events: EventSink,
    view: View,
    before: Option<Timestamp>,
    accounts: Vec<Account>,
) {
    let page = match &view {
        View::Mailbox { account, path } => {
            let (a, p) = (account.clone(), path.clone());
            blocking(move || older_page(|l, o| repo.messages(&a, &p, l, o), before)).await
        }
        View::Unified => {
            blocking(move || older_page(|l, o| repo.unified_inbox(l, o), before)).await
        }
    };
    match page {
        Ok((messages, end_reached)) => events.emit(Action::PageLoaded {
            view,
            messages,
            end_reached,
        }),
        Err(e) => {
            // Stops the list's spinner (the reducer clears `loading` of the account's lists).
            let account = match view {
                View::Mailbox { account, .. } => Some(account),
                View::Unified => accounts.first().map(|a| a.id.clone()),
            };
            if let Some(account) = account {
                events.emit(Action::SyncFailed {
                    account,
                    error: e.to_string(),
                });
            }
        }
    }
}
