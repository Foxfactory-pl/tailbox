//! Failure injection and call recording shared by the fakes.

use crate::{PortError, PortResult};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Lock a mutex, recovering the data if another test thread panicked while holding it.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct ProbeState {
    next: VecDeque<PortError>,
    always: Option<PortError>,
    offline: bool,
    calls: Vec<String>,
}

/// Failure injection plus a log of calls. Clones share state.
///
/// Evaluation order on each call: offline, then the queued `fail_next` errors, then the
/// `fail_always` error. Only calls that pass are recorded.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    state: Arc<Mutex<ProbeState>>,
}

impl Probe {
    /// A probe that lets every call pass.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue an error for one upcoming call.
    pub fn fail_next(&self, err: PortError) {
        lock(&self.state).next.push_back(err);
    }

    /// Fail every call with `err` until [`Probe::clear_failures`].
    pub fn fail_always(&self, err: PortError) {
        lock(&self.state).always = Some(err);
    }

    /// Switch the simulated connection off or on.
    pub fn set_offline(&self, offline: bool) {
        lock(&self.state).offline = offline;
    }

    /// Remove queued errors, the permanent error and the offline state.
    pub fn clear_failures(&self) {
        let mut s = lock(&self.state);
        s.next.clear();
        s.always = None;
        s.offline = false;
    }

    /// Recorded calls, oldest first.
    pub fn calls(&self) -> Vec<String> {
        lock(&self.state).calls.clone()
    }

    /// Forget recorded calls.
    pub fn clear_calls(&self) {
        lock(&self.state).calls.clear();
    }

    /// Record a call without consulting the failure injection.
    pub fn record(&self, call: impl Into<String>) {
        lock(&self.state).calls.push(call.into());
    }

    /// Entry point of a fake's port method: fail if an error is injected, otherwise record `call`.
    pub fn enter(&self, call: impl Into<String>) -> PortResult<()> {
        let mut s = lock(&self.state);
        if s.offline {
            return Err(PortError::Offline("fake is offline".into()));
        }
        if let Some(e) = s.next.pop_front() {
            return Err(e);
        }
        if let Some(e) = &s.always {
            return Err(e.clone());
        }
        s.calls.push(call.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_and_records() {
        let p = Probe::new();
        p.enter("a").unwrap();
        p.record("b");
        assert_eq!(p.calls(), ["a", "b"]);
        p.clear_calls();
        assert!(p.calls().is_empty());
    }

    #[test]
    fn next_errors_are_fifo_and_unrecorded() {
        let p = Probe::new();
        p.fail_next(PortError::Transient("1".into()));
        p.fail_next(PortError::Permanent("2".into()));
        assert_eq!(p.enter("x"), Err(PortError::Transient("1".into())));
        assert_eq!(p.enter("x"), Err(PortError::Permanent("2".into())));
        assert!(p.enter("x").is_ok());
        assert_eq!(p.calls(), ["x"]);
    }

    #[test]
    fn always_and_offline_and_clear() {
        let p = Probe::new();
        p.fail_always(PortError::Auth("no".into()));
        assert!(p.enter("x").is_err());
        assert!(p.enter("x").is_err());
        p.set_offline(true);
        assert!(matches!(p.enter("x"), Err(PortError::Offline(_))));
        p.clear_failures();
        assert!(p.enter("x").is_ok());
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let p = Probe::new();
        let p2 = p.clone();
        let _ = std::thread::spawn(move || {
            let _g = lock(&p2.state);
            panic!("poison");
        })
        .join();
        assert!(p.enter("x").is_ok());
    }
}
