//! Which row the message list must scroll into view, coalesced to the latest request.
//!
//! Keyboard navigation selects a message and wants its row visible. Doing that in the same
//! call that changed the list model scrolls against heights GTK is about to throw away (the
//! splice that moves the highlight rebinds the rows), so the window only records the target
//! here and resolves it once, after the model has settled. Several requests before that
//! (key repeat, a selection followed by an archive) collapse to the last one.

use super::list::RowVm;
use tailbox_core::MessageId;

/// The row waiting to be scrolled into view.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reveal {
    target: Option<MessageId>,
}

impl Reveal {
    /// Ask for `id` to be revealed; replaces an earlier request that was not resolved yet.
    pub fn request(&mut self, id: MessageId) {
        self.target = Some(id);
    }

    /// True while a request waits to be resolved.
    pub const fn is_pending(&self) -> bool {
        self.target.is_some()
    }

    /// Take the pending request and find its position among the rows the list model holds.
    ///
    /// `None` when nothing is pending, or when the row is not (or no longer) in the list, for
    /// example a message that left the view meanwhile; the request is dropped either way.
    pub fn resolve(&mut self, shown: &[RowVm]) -> Option<u32> {
        let id = self.target.take()?;
        let pos = shown.iter().position(|r| r.id == id)?;
        u32::try_from(pos).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::AccountId;

    fn id(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    fn rows(uids: &[u32]) -> Vec<RowVm> {
        uids.iter()
            .map(|&u| RowVm {
                id: id(u),
                sender: String::new(),
                subject: String::new(),
                preview: String::new(),
                time: String::new(),
                unread: false,
                starred: false,
                has_attachment: false,
                stripe: None,
                selected: false,
                subject_markup: None,
                preview_markup: None,
            })
            .collect()
    }

    #[test]
    fn resolves_the_position_and_clears_the_request() {
        let mut r = Reveal::default();
        assert!(!r.is_pending());
        r.request(id(3));
        assert!(r.is_pending());
        assert_eq!(r.resolve(&rows(&[5, 4, 3, 2])), Some(2));
        assert!(!r.is_pending());
        assert_eq!(r.resolve(&rows(&[5, 4, 3, 2])), None);
    }

    #[test]
    fn requests_coalesce_to_the_latest() {
        let mut r = Reveal::default();
        for uid in [5, 4, 3, 2] {
            r.request(id(uid));
        }
        assert_eq!(r.resolve(&rows(&[5, 4, 3, 2])), Some(3));
    }

    #[test]
    fn a_row_that_is_not_in_the_list_is_dropped() {
        let mut r = Reveal::default();
        r.request(id(9));
        assert_eq!(r.resolve(&rows(&[5, 4])), None);
        assert!(!r.is_pending());
        r.request(id(1));
        assert_eq!(r.resolve(&[]), None);
    }
}
