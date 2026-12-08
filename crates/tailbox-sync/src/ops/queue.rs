//! [`OpQueue`]: the pure scheduling state of the operation queue (no IO, no clock).
//!
//! Every instant is passed in by the caller, so the whole state machine is tested with plain
//! values. See the [module docs](super) for the life cycle of an operation.

use crate::backoff::Backoff;
use crate::settings::SyncSettings;
use std::collections::BTreeMap;
use std::time::Duration;
use tailbox_core::{MessageId, OpId, PendingOp, PortError, Timestamp};

/// How a failed server call is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// No connection ([`PortError::Offline`]): retried with backoff, without limit.
    Offline,
    /// A temporary failure ([`PortError::Transient`]) or rejected credentials
    /// ([`PortError::Auth`], which the actor resolves by reconnecting): retried with backoff
    /// until [`SyncSettings::max_transient_attempts`] is reached.
    Transient,
    /// Everything else ([`PortError::Permanent`], [`PortError::NotFound`],
    /// [`PortError::Storage`]): never retried.
    Permanent,
}

impl Failure {
    /// Classify a port error.
    ///
    /// ```
    /// use tailbox_core::PortError;
    /// use tailbox_sync::ops::Failure;
    /// assert_eq!(Failure::of(&PortError::Offline("x".into())), Failure::Offline);
    /// assert_eq!(Failure::of(&PortError::Auth("x".into())), Failure::Transient);
    /// assert_eq!(Failure::of(&PortError::NotFound("x".into())), Failure::Permanent);
    /// ```
    pub const fn of(err: &PortError) -> Self {
        match err {
            PortError::Offline(_) => Self::Offline,
            PortError::Transient(_) | PortError::Auth(_) => Self::Transient,
            PortError::Permanent(_) | PortError::NotFound(_) | PortError::Storage(_) => {
                Self::Permanent
            }
        }
    }
}

/// `t` moved forward by `d` (saturating).
pub(crate) fn after(t: Timestamp, d: Duration) -> Timestamp {
    let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    Timestamp::from_millis(t.as_millis().saturating_add(ms))
}

/// Retry bookkeeping of one queued item (an operation or an outgoing message): exponential
/// backoff plus the count of limited ([`Failure::Transient`]) failures.
#[derive(Debug, Clone)]
pub struct Retry {
    backoff: Backoff,
    transient: u32,
    max_transient: u32,
}

impl Retry {
    /// Fresh state; `seed` makes the backoff jitter reproducible.
    pub fn new(settings: &SyncSettings, seed: u64) -> Self {
        Self {
            backoff: Backoff::new(settings.retry_base, settings.retry_max, seed),
            transient: 0,
            max_transient: settings.max_transient_attempts,
        }
    }

    /// Record a failure at `now`. Returns the instant of the next attempt, or `None` when the
    /// item must give up (a permanent failure, or the transient limit is reached).
    ///
    /// ```
    /// use tailbox_core::Timestamp;
    /// use tailbox_sync::ops::{Failure, Retry};
    /// use tailbox_sync::settings::SyncSettings;
    /// let settings = SyncSettings { max_transient_attempts: 2, ..SyncSettings::default() };
    /// let mut r = Retry::new(&settings, 1);
    /// let now = Timestamp::from_secs(10);
    /// assert!(r.on_failure(Failure::Offline, now).unwrap() > now);
    /// assert!(r.on_failure(Failure::Transient, now).is_some());
    /// assert!(r.on_failure(Failure::Transient, now).is_none()); // second transient: give up
    /// assert!(Retry::new(&settings, 1).on_failure(Failure::Permanent, now).is_none());
    /// ```
    pub fn on_failure(&mut self, failure: Failure, now: Timestamp) -> Option<Timestamp> {
        match failure {
            Failure::Permanent => return None,
            Failure::Transient => {
                self.transient = self.transient.saturating_add(1);
                if self.transient >= self.max_transient {
                    return None;
                }
            }
            Failure::Offline => {}
        }
        Some(after(now, self.backoff.next_delay()))
    }
}

/// When an entry may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    /// Enqueued, undo window not confirmed over: runs only after `release`, or at
    /// `not_before + grace` (safety net).
    Held,
    /// Runs at this instant.
    At(Timestamp),
}

#[derive(Debug, Clone)]
struct Entry {
    op: PendingOp,
    due: Due,
    retry: Retry,
}

/// What the queue decided after a failed attempt ([`OpQueue::failed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Try again at `at`; `op` carries the incremented `attempts` (persist it).
    Retry {
        /// The updated operation.
        op: PendingOp,
        /// Instant of the next attempt.
        at: Timestamp,
    },
    /// Give up; the entry was removed from the queue.
    GiveUp(PendingOp),
}

/// Pure scheduling state of the operation queue. All instants come from the caller.
///
/// ```
/// use tailbox_core::{OpId, OpKind, PendingOp, Timestamp};
/// use tailbox_sync::ops::OpQueue;
/// use tailbox_sync::settings::SyncSettings;
/// let mut q = OpQueue::new(&SyncSettings::default());
/// let op = PendingOp {
///     id: OpId(1),
///     kind: OpKind::Delete,
///     targets: vec![],
///     not_before: Timestamp::from_secs(5),
///     attempts: 0,
/// };
/// q.hold(op);
/// // Held: only the safety net (not_before + 10 s) is scheduled.
/// assert_eq!(q.next_wakeup(), Some(Timestamp::from_secs(15)));
/// assert!(q.due(Timestamp::from_secs(6)).is_empty());
/// q.release(OpId(1), Timestamp::from_secs(6));
/// assert_eq!(q.due(Timestamp::from_secs(6)), vec![OpId(1)]);
/// ```
#[derive(Debug, Clone)]
pub struct OpQueue {
    entries: BTreeMap<OpId, Entry>,
    settings: SyncSettings,
}

impl OpQueue {
    /// An empty queue using the retry and grace settings of `settings`.
    pub fn new(settings: &SyncSettings) -> Self {
        Self {
            entries: BTreeMap::new(),
            settings: settings.clone(),
        }
    }

    fn insert(&mut self, op: PendingOp, due: Due) {
        let retry = Retry::new(&self.settings, op.id.0.wrapping_add(1));
        self.entries.insert(op.id, Entry { op, due, retry });
    }

    /// Hold a freshly enqueued operation until [`OpQueue::release`] (or the safety net).
    /// An entry with the same id is replaced.
    pub fn hold(&mut self, op: PendingOp) {
        self.insert(op, Due::Held);
    }

    /// The undo window is over: a held entry becomes due at `max(now, not_before)`.
    /// Returns `false` (and changes nothing) for unknown ids and entries that are already
    /// scheduled (restored or waiting for a retry).
    pub fn release(&mut self, id: OpId, now: Timestamp) -> bool {
        match self.entries.get_mut(&id) {
            Some(e) if e.due == Due::Held => {
                e.due = Due::At(now.max(e.op.not_before));
                true
            }
            _ => false,
        }
    }

    /// Add an operation persisted by a previous run: due at `not_before`. Returns `false` when
    /// the id is already queued (the queued entry wins).
    pub fn restore(&mut self, op: PendingOp) -> bool {
        if self.entries.contains_key(&op.id) {
            return false;
        }
        let at = op.not_before;
        self.insert(op, Due::At(at));
        true
    }

    /// Remove an entry (undone, executed or given up).
    pub fn remove(&mut self, id: OpId) -> Option<PendingOp> {
        self.entries.remove(&id).map(|e| e.op)
    }

    /// The queued operation with this id.
    pub fn get(&self, id: OpId) -> Option<&PendingOp> {
        self.entries.get(&id).map(|e| &e.op)
    }

    /// Replace the targets of an entry (after a partial success only the rest is retried).
    pub fn set_targets(&mut self, id: OpId, targets: Vec<MessageId>) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.op.targets = targets;
        }
    }

    fn effective_due(&self, e: &Entry) -> Timestamp {
        match e.due {
            Due::Held => after(e.op.not_before, self.settings.op_release_grace),
            Due::At(t) => t,
        }
    }

    /// When the entry runs (for a held entry: the safety-net instant).
    pub fn due_at(&self, id: OpId) -> Option<Timestamp> {
        self.entries.get(&id).map(|e| self.effective_due(e))
    }

    /// Earliest instant at which some entry is due; `None` when the queue is empty.
    pub fn next_wakeup(&self) -> Option<Timestamp> {
        self.entries.values().map(|e| self.effective_due(e)).min()
    }

    /// Ids of the entries due at `now`, earliest first (ties by id).
    pub fn due(&self, now: Timestamp) -> Vec<OpId> {
        let mut due: Vec<(Timestamp, OpId)> = self
            .entries
            .values()
            .map(|e| (self.effective_due(e), e.op.id))
            .filter(|(t, _)| *t <= now)
            .collect();
        due.sort_unstable();
        due.into_iter().map(|(_, id)| id).collect()
    }

    /// Record a failed attempt of `id` at `now`. `None` for unknown ids.
    ///
    /// A retry increments `attempts` and reschedules the entry with backoff; giving up removes
    /// it (see [`Retry::on_failure`] for the policy).
    pub fn failed(&mut self, id: OpId, failure: Failure, now: Timestamp) -> Option<Decision> {
        let e = self.entries.get_mut(&id)?;
        e.op.attempts = e.op.attempts.saturating_add(1);
        if let Some(at) = e.retry.on_failure(failure, now) {
            e.due = Due::At(at);
            return Some(Decision::Retry {
                op: e.op.clone(),
                at,
            });
        }
        self.entries.remove(&id).map(|e| Decision::GiveUp(e.op))
    }

    /// Number of queued entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::{AccountId, OpKind};

    fn op(id: u64, not_before_s: i64) -> PendingOp {
        PendingOp {
            id: OpId(id),
            kind: OpKind::Delete,
            targets: vec![MessageId::new(AccountId::new("a"), "INBOX", 1, 1)],
            not_before: Timestamp::from_secs(not_before_s),
            attempts: 0,
        }
    }

    fn ts(s: i64) -> Timestamp {
        Timestamp::from_secs(s)
    }

    #[test]
    fn held_entry_waits_for_release_or_safety_net() {
        let mut q = OpQueue::new(&SyncSettings::default());
        assert!(q.is_empty() && q.next_wakeup().is_none());
        q.hold(op(1, 5));
        assert_eq!(q.len(), 1);
        assert_eq!(q.due_at(OpId(1)), Some(ts(15)));
        assert_eq!(q.due(ts(14)), Vec::<OpId>::new());
        assert_eq!(q.due(ts(15)), vec![OpId(1)]);
    }

    #[test]
    fn release_before_and_after_not_before() {
        let mut q = OpQueue::new(&SyncSettings::default());
        q.hold(op(1, 5));
        q.hold(op(2, 5));
        assert!(q.release(OpId(1), ts(3)));
        assert_eq!(q.due_at(OpId(1)), Some(ts(5)));
        assert!(q.release(OpId(2), ts(7)));
        assert_eq!(q.due_at(OpId(2)), Some(ts(7)));
        // A second release changes nothing; unknown ids are ignored.
        assert!(!q.release(OpId(2), ts(9)));
        assert_eq!(q.due_at(OpId(2)), Some(ts(7)));
        assert!(!q.release(OpId(9), ts(9)));
        assert_eq!(q.due(ts(7)), vec![OpId(1), OpId(2)]);
        assert_eq!(q.next_wakeup(), Some(ts(5)));
    }

    #[test]
    fn restore_is_due_at_not_before_and_does_not_replace() {
        let mut q = OpQueue::new(&SyncSettings::default());
        q.hold(op(1, 5));
        assert!(!q.restore(op(1, 0)));
        assert_eq!(q.due_at(OpId(1)), Some(ts(15)));
        assert!(q.restore(op(2, 1)));
        assert_eq!(q.due(ts(1)), vec![OpId(2)]);
        assert!(!q.release(OpId(2), ts(0)), "restored ops are not held");
    }

    #[test]
    fn due_orders_by_time_then_id() {
        let mut q = OpQueue::new(&SyncSettings::default());
        q.restore(op(3, 1));
        q.restore(op(1, 2));
        q.restore(op(2, 1));
        assert_eq!(q.due(ts(5)), vec![OpId(2), OpId(3), OpId(1)]);
    }

    #[test]
    fn failures_retry_with_growing_backoff_and_give_up() {
        let settings = SyncSettings {
            max_transient_attempts: 3,
            ..SyncSettings::default()
        };
        let mut q = OpQueue::new(&settings);
        q.restore(op(1, 0));
        let mut last = Duration::ZERO;
        for n in 1..=4u32 {
            let Some(Decision::Retry { op, at }) = q.failed(OpId(1), Failure::Offline, ts(100))
            else {
                panic!("offline must retry");
            };
            assert_eq!(op.attempts, n);
            let delay =
                Duration::from_millis((at.as_millis() - ts(100).as_millis()).unsigned_abs());
            assert!(delay >= last, "backoff shrank: {delay:?} < {last:?}");
            last = delay;
            assert_eq!(q.due_at(OpId(1)), Some(at));
        }
        assert!(matches!(
            q.failed(OpId(1), Failure::Transient, ts(100)),
            Some(Decision::Retry { .. })
        ));
        assert!(matches!(
            q.failed(OpId(1), Failure::Transient, ts(100)),
            Some(Decision::Retry { .. })
        ));
        let Some(Decision::GiveUp(op)) = q.failed(OpId(1), Failure::Transient, ts(100)) else {
            panic!("third transient failure must give up");
        };
        assert_eq!(op.attempts, 7);
        assert!(q.is_empty());
        assert_eq!(q.failed(OpId(1), Failure::Offline, ts(1)), None);
    }

    #[test]
    fn permanent_failure_removes_and_targets_can_shrink() {
        let mut q = OpQueue::new(&SyncSettings::default());
        q.restore(op(1, 0));
        q.set_targets(OpId(1), Vec::new());
        q.set_targets(OpId(9), Vec::new());
        assert_eq!(q.get(OpId(1)).unwrap().targets, Vec::<MessageId>::new());
        assert!(matches!(
            q.failed(OpId(1), Failure::Permanent, ts(1)),
            Some(Decision::GiveUp(_))
        ));
        assert!(q.get(OpId(1)).is_none() && q.remove(OpId(1)).is_none());
    }

    #[test]
    fn after_saturates() {
        assert_eq!(
            after(Timestamp::from_millis(i64::MAX - 1), Duration::from_secs(1)),
            Timestamp::from_millis(i64::MAX)
        );
    }
}
