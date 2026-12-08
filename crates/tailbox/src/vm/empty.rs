//! Content of the empty states (`AdwStatusPage`).

/// Which empty state to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyKind {
    /// No account is configured.
    NoAccounts,
    /// The folder has no messages.
    EmptyFolder,
    /// A message list exists but nothing is open in the reader.
    NoMessageSelected,
    /// A search found nothing.
    NoResults,
    /// A search failed.
    SearchFailed,
}

/// Texts and icon of a status page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyPage {
    /// Symbolic icon name.
    pub icon: &'static str,
    /// Title.
    pub title: &'static str,
    /// Description under the title.
    pub description: &'static str,
    /// Label of the call-to-action button, if there is one.
    pub action: Option<&'static str>,
}

impl EmptyKind {
    /// The page for this state.
    ///
    /// ```
    /// use tailbox::vm::EmptyKind;
    /// assert!(EmptyKind::NoAccounts.page().action.is_some());
    /// ```
    pub const fn page(self) -> EmptyPage {
        match self {
            Self::NoAccounts => EmptyPage {
                icon: "pl.foxfactory.Tailbox",
                title: "Welcome to Tailbox",
                description: "Add your first e-mail account to get started.",
                action: Some("Add Account"),
            },
            Self::EmptyFolder => EmptyPage {
                icon: "folder-symbolic",
                title: "No Messages",
                description: "This folder is empty.",
                action: None,
            },
            Self::NoResults => EmptyPage {
                icon: "system-search-symbolic",
                title: "No Results",
                description: "Try other words, or check the search syntax in the user guide.",
                action: None,
            },
            Self::SearchFailed => EmptyPage {
                icon: "dialog-warning-symbolic",
                title: "Search Failed",
                description: "The search index could not be read.",
                action: None,
            },
            Self::NoMessageSelected => EmptyPage {
                icon: "mail-read-symbolic",
                title: "No Message Selected",
                description: "Choose a message from the list to read it here.",
                action: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_welcome_page_has_an_action() {
        assert_eq!(EmptyKind::NoAccounts.page().action, Some("Add Account"));
        assert!(EmptyKind::EmptyFolder.page().action.is_none());
        assert!(EmptyKind::NoMessageSelected.page().action.is_none());
        assert_eq!(EmptyKind::EmptyFolder.page().title, "No Messages");
    }
}
