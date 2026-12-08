//! Which message and accounts a compose shortcut works on.
//!
//! `Ctrl+N` needs only the accounts and the selected one; `Ctrl+R`, `Ctrl+Shift+R` and `Ctrl+L`
//! also need the message shown in the reader. Pure: the widget passes the core state and the
//! local UTC offset, and gets a ready [`ComposeModel`].

use super::compose::{ComposeCommand, ComposeModel, Original};
use super::format::full_date;
use tailbox_core::state::Reader;
use tailbox_core::{AccountId, AppState, MessageId, MessageSummary, View};

/// The account the user is looking at: the one of the open folder, else the one of the
/// selected message.
pub fn selected_account(app: &AppState) -> Option<AccountId> {
    match &app.selection.view {
        View::Mailbox { account, .. } => Some(account.clone()),
        View::Unified => app.selection.message.as_ref().map(|m| m.account.clone()),
    }
}

/// The list row of `id`, searched in every cached list.
pub fn find_summary<'a>(app: &'a AppState, id: &MessageId) -> Option<&'a MessageSummary> {
    app.lists
        .values()
        .find_map(|l| l.items.iter().find(|m| &m.id == id))
}

/// Why a command cannot open a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenBlocked {
    /// No account is configured.
    NoAccount,
    /// Reply or forward without a message loaded in the reader.
    NoMessage,
}

impl OpenBlocked {
    /// Toast text.
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoAccount => "Add an account before writing a message",
            Self::NoMessage => "Open a message first",
        }
    }
}

/// Build the compose model for `cmd` from the current state.
///
/// # Errors
/// [`OpenBlocked::NoAccount`] without accounts, [`OpenBlocked::NoMessage`] when a reply or
/// forward has no loaded message (still loading, failed, or nothing open).
pub fn open_model(
    cmd: ComposeCommand,
    app: &AppState,
    utc_offset_secs: i32,
) -> Result<ComposeModel, OpenBlocked> {
    if app.accounts.is_empty() {
        return Err(OpenBlocked::NoAccount);
    }
    let selected = selected_account(app);
    if !cmd.needs_original() {
        return Ok(ComposeModel::new_message(&app.accounts, selected.as_ref()));
    }
    let Reader::Loaded { id, parsed } = &app.reader else {
        return Err(OpenBlocked::NoMessage);
    };
    let summary = find_summary(app, id).ok_or(OpenBlocked::NoMessage)?;
    let date_text = full_date(summary.date, utc_offset_secs);
    Ok(ComposeModel::open(
        cmd.mode(),
        &app.accounts,
        selected.as_ref(),
        Some(Original {
            summary,
            parsed,
            date_text: &date_text,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{account, summary};
    use crate::vm::compose::ComposeMode;
    use std::sync::Arc;
    use tailbox_core::state::MessageList;
    use tailbox_core::{Address, ParsedMessage};

    fn state() -> AppState {
        let mut app = AppState::default();
        app.accounts = vec![account("a", "Work"), account("b", "Home")];
        let s = summary("b", 7, 0, "Plan");
        app.lists.insert(
            View::Unified,
            MessageList {
                items: vec![s.clone()],
                ..MessageList::default()
            },
        );
        app.selection.message = Some(s.id.clone());
        app.reader = Reader::Loaded {
            id: s.id,
            parsed: Arc::new(ParsedMessage {
                from: Some(Address::new("ann@example.com")),
                subject: "Plan".into(),
                text: "Shall we?".into(),
                ..ParsedMessage::default()
            }),
        };
        app
    }

    #[test]
    fn new_message_uses_the_selected_account() {
        let app = state();
        let m = open_model(ComposeCommand::New, &app, 0).unwrap();
        assert_eq!(m.mode(), ComposeMode::New);
        assert_eq!(m.accounts()[m.from_index()].id, AccountId::new("b"));
    }

    #[test]
    fn folder_view_wins_over_the_message_for_the_account() {
        let mut app = state();
        app.selection.view = View::mailbox(AccountId::new("a"), "INBOX");
        assert_eq!(selected_account(&app), Some(AccountId::new("a")));
        let m = open_model(ComposeCommand::New, &app, 0).unwrap();
        assert_eq!(m.from_index(), 0);
        app.selection.message = None;
        app.selection.view = View::Unified;
        assert_eq!(selected_account(&app), None);
    }

    #[test]
    fn reply_prefills_from_the_reader_message() {
        let app = state();
        let m = open_model(ComposeCommand::Reply, &app, 0).unwrap();
        assert_eq!(m.mode(), ComposeMode::Reply);
        assert_eq!(m.to_text(), "ann@example.com");
        assert_eq!(m.subject(), "Re: Plan");
        assert!(m.body().contains("Thu, 1 Jan 1970, 00:00"));
        assert_eq!(m.accounts()[m.from_index()].id, AccountId::new("b"));
        let f = open_model(ComposeCommand::Forward, &app, 3600).unwrap();
        assert_eq!(f.mode(), ComposeMode::Forward);
        assert!(f.body().contains("01:00"));
    }

    #[test]
    fn blocked_without_accounts_or_message() {
        let mut app = state();
        app.reader = Reader::Loading(MessageId::new(AccountId::new("b"), "INBOX", 1, 7));
        assert_eq!(
            open_model(ComposeCommand::ReplyAll, &app, 0).unwrap_err(),
            OpenBlocked::NoMessage
        );
        // The message is loaded but its row is gone from every list.
        app.lists.clear();
        app.reader = state().reader;
        assert_eq!(
            open_model(ComposeCommand::Reply, &app, 0).unwrap_err(),
            OpenBlocked::NoMessage
        );
        app.accounts.clear();
        let e = open_model(ComposeCommand::New, &app, 0).unwrap_err();
        assert_eq!(e, OpenBlocked::NoAccount);
        assert!(e.message().contains("account"));
        assert!(OpenBlocked::NoMessage.message().contains("message"));
    }
}
