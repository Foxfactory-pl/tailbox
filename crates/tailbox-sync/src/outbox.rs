//! Persistence port for messages waiting to be sent (DESIGN.md §2.5 step 6).
//!
//! `tailbox-core` has no outbox table yet, so the port lives here. [`MemoryOutbox`] keeps the
//! queue for the lifetime of the process; the app can supply a persistent implementation.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::state::SendId;
use tailbox_core::{AccountId, Draft, PortResult};

/// A message in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxItem {
    /// Correlation id from `Effect::Send`.
    pub id: SendId,
    /// Sending account.
    pub account: AccountId,
    /// The message.
    pub draft: Draft,
    /// Failed delivery attempts so far.
    pub attempts: u32,
}

/// Storage of [`OutboxItem`]s.
pub trait OutboxStore: Send + Sync + std::fmt::Debug {
    /// Insert or replace an item (by id).
    fn save(&self, item: &OutboxItem) -> PortResult<()>;
    /// Items of an account, by id.
    fn load(&self, account: &AccountId) -> PortResult<Vec<OutboxItem>>;
    /// Remove an item (no error when absent).
    fn remove(&self, id: SendId) -> PortResult<()>;
}

/// In-memory [`OutboxStore`]; clones share the queue.
///
/// ```
/// use tailbox_core::{AccountId, Draft, state::SendId};
/// use tailbox_sync::outbox::{MemoryOutbox, OutboxItem, OutboxStore};
/// let o = MemoryOutbox::default();
/// let a = AccountId::new("a");
/// o.save(&OutboxItem { id: SendId(1), account: a.clone(), draft: Draft::default(), attempts: 0 }).unwrap();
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

    #[test]
    fn filters_by_account_and_replaces() {
        let o = MemoryOutbox::default();
        let (a, b) = (AccountId::new("a"), AccountId::new("b"));
        let item = |id, acc: &AccountId, attempts| OutboxItem {
            id: SendId(id),
            account: acc.clone(),
            draft: Draft::default(),
            attempts,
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
