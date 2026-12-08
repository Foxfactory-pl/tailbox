//! Fake body cache with optional byte cap and LRU eviction.

use super::{Probe, lock, probe_api};
use crate::{BodyCache, MessageId, PortResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
struct State {
    cap: Option<u64>,
    tick: u64,
    entries: HashMap<MessageId, (Vec<u8>, u64)>,
}

impl State {
    fn total(&self) -> u64 {
        self.entries.values().map(|(b, _)| b.len() as u64).sum()
    }

    fn evict(&mut self) {
        let Some(cap) = self.cap else { return };
        while self.total() > cap {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            self.entries.remove(&oldest);
        }
    }
}

/// In-memory [`BodyCache`]. With a cap, `put` evicts least recently used entries
/// (possibly the new one itself when it alone exceeds the cap). `get` and `put` count as use.
#[derive(Debug, Clone, Default)]
pub struct FakeBodyCache {
    state: Arc<Mutex<State>>,
    probe: Probe,
}

impl FakeBodyCache {
    /// An unbounded cache.
    pub fn new() -> Self {
        Self::default()
    }
    /// A cache holding at most `cap` bytes.
    pub fn with_cap(cap: u64) -> Self {
        let c = Self::new();
        c.set_cap(Some(cap));
        c
    }
    /// Change the cap (`None` = unbounded) and evict immediately if needed.
    pub fn set_cap(&self, cap: Option<u64>) {
        let mut s = lock(&self.state);
        s.cap = cap;
        s.evict();
    }
    /// True when `id` is cached; does not count as a use and bypasses failure injection.
    pub fn contains(&self, id: &MessageId) -> bool {
        lock(&self.state).entries.contains_key(id)
    }
    /// Number of cached messages.
    pub fn len(&self) -> usize {
        lock(&self.state).entries.len()
    }
    /// True when nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Cached ids, least recently used first.
    pub fn lru_order(&self) -> Vec<MessageId> {
        let s = lock(&self.state);
        let mut v: Vec<_> = s
            .entries
            .iter()
            .map(|(k, (_, t))| (*t, k.clone()))
            .collect();
        v.sort_by_key(|(t, _)| *t);
        v.into_iter().map(|(_, k)| k).collect()
    }
    probe_api!();
}

fn label(id: &MessageId) -> String {
    format!(
        "{}/{}/{}:{}",
        id.account, id.mailbox, id.uidvalidity, id.uid
    )
}

impl BodyCache for FakeBodyCache {
    fn get(&self, id: &MessageId) -> PortResult<Option<Vec<u8>>> {
        self.probe.enter(format!("get {}", label(id)))?;
        let mut s = lock(&self.state);
        s.tick += 1;
        let tick = s.tick;
        Ok(s.entries.get_mut(id).map(|e| {
            e.1 = tick;
            e.0.clone()
        }))
    }

    fn put(&self, id: &MessageId, raw: &[u8]) -> PortResult<()> {
        self.probe.enter(format!("put {}", label(id)))?;
        let mut s = lock(&self.state);
        s.tick += 1;
        let tick = s.tick;
        s.entries.insert(id.clone(), (raw.to_vec(), tick));
        s.evict();
        Ok(())
    }

    fn remove(&self, id: &MessageId) -> PortResult<()> {
        self.probe.enter(format!("remove {}", label(id)))?;
        lock(&self.state).entries.remove(id);
        Ok(())
    }

    fn size_bytes(&self) -> PortResult<u64> {
        self.probe.enter("size_bytes")?;
        Ok(lock(&self.state).total())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, PortError};

    fn id(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    #[test]
    fn put_get_remove_size() {
        let c = FakeBodyCache::new();
        assert!(c.is_empty());
        assert_eq!(c.get(&id(1)).unwrap(), None);
        c.put(&id(1), b"abc").unwrap();
        c.put(&id(1), b"abcd").unwrap();
        c.put(&id(2), b"xy").unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c.size_bytes().unwrap(), 6);
        assert_eq!(c.get(&id(1)).unwrap().unwrap(), b"abcd");
        c.remove(&id(1)).unwrap();
        c.remove(&id(1)).unwrap();
        assert!(!c.contains(&id(1)));
        assert_eq!(c.size_bytes().unwrap(), 2);
        assert_eq!(c.calls().len(), 9);
    }

    #[test]
    fn lru_eviction_respects_get() {
        let c = FakeBodyCache::with_cap(6);
        c.put(&id(1), b"aa").unwrap();
        c.put(&id(2), b"bb").unwrap();
        c.put(&id(3), b"cc").unwrap();
        assert_eq!(c.lru_order(), [id(1), id(2), id(3)]);
        c.get(&id(1)).unwrap();
        c.put(&id(4), b"dd").unwrap();
        assert!(!c.contains(&id(2)));
        assert_eq!(c.lru_order(), [id(3), id(1), id(4)]);
        assert_eq!(c.size_bytes().unwrap(), 6);
    }

    #[test]
    fn oversized_entry_is_not_kept_and_cap_can_shrink() {
        let c = FakeBodyCache::with_cap(3);
        c.put(&id(1), b"abcdef").unwrap();
        assert!(c.is_empty());
        c.set_cap(None);
        c.put(&id(1), b"abc").unwrap();
        c.put(&id(2), b"abc").unwrap();
        c.set_cap(Some(3));
        assert_eq!(c.lru_order(), [id(2)]);
    }

    #[test]
    fn failures() {
        let c = FakeBodyCache::new();
        c.fail_next(PortError::Storage("io".into()));
        assert!(c.put(&id(1), b"x").is_err());
        c.fail_always(PortError::Storage("io".into()));
        assert!(c.get(&id(1)).is_err());
        assert!(c.remove(&id(1)).is_err());
        assert!(c.size_bytes().is_err());
        c.clear_failures();
        c.set_offline(true);
        assert!(c.get(&id(1)).is_err());
        assert!(c.calls().is_empty());
        c.clear_calls();
    }
}
