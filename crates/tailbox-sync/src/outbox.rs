//! Persistence port for messages waiting to be sent (DESIGN.md §2.5 step 6).
//!
//! The port ([`OutboxStore`], [`OutboxItem`]) lives in `tailbox-core` and is re-exported here;
//! `tailbox-store` implements it durably. [`MemoryOutbox`] keeps the queue for the lifetime of
//! the process (tests, previews).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::state::SendId;
use tailbox_core::{AccountId, PortResult};
pub use tailbox_core::{OutboxItem, OutboxStore};

/// In-memory [`OutboxStore`]; clones share the queue.
///
/// ```
/// use tailbox_core::{AccountId, Draft, state::SendId};
/// use tailbox_sync::outbox::{MemoryOutbox, OutboxItem, OutboxStore};
/// let o = MemoryOutbox::default();
/// let a = AccountId::new("a");
/// o.save(&OutboxItem { id: SendId(1), account: a.clone(), draft: Draft::default(), attempts: 0, sent_copy: None }).unwrap();
/// assert_eq!(o.load(&a).unwrap().len(), 1);
/// o.remove(SendId(1)).unwrap();
/// assert!(o.load(&a).unwrap().is_empty());
/// ```
#[derive(Debug, Clone, Default)]
pub struct MemoryOutbox {
    items: Arc<Mutex<BTreeMap<SendId, OutboxItem>>>,
}

impl OutboxStore for MemoryOutbox {
    fn save(&self, item: &OutboxItem) -> PortResult<()> {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(item.id, item.clone());
        Ok(())
    }

    fn load(&self, account: &AccountId) -> PortResult<Vec<OutboxItem>> {
        Ok(self
            .items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|i| &i.account == account)
            .cloned()
            .collect())
    }

    fn remove(&self, id: SendId) -> PortResult<()> {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::Draft;

    #[test]
    fn filters_by_account_and_replaces() {
        let o = MemoryOutbox::default();
        let (a, b) = (AccountId::new("a"), AccountId::new("b"));
        let item = |id, acc: &AccountId, attempts| OutboxItem {
            id: SendId(id),
            account: acc.clone(),
            draft: Draft::default(),
            attempts,
            sent_copy: None,
        };
        o.save(&item(1, &a, 0)).unwrap();
        o.save(&item(2, &b, 0)).unwrap();
        o.save(&item(1, &a, 3)).unwrap();
        let got = o.load(&a).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].attempts, 3);
        o.remove(SendId(9)).unwrap();
        assert_eq!(o.load(&b).unwrap().len(), 1);
    }
}
