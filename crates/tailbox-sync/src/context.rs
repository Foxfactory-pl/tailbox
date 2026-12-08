//! What every sync component of one account shares: account, storage ports, clock, settings,
//! the event channel and the metered-network pause switch.

use crate::settings::SyncSettings;
use std::fmt;
use std::sync::Arc;
use tailbox_core::{
    Account, Action, BodyCache, Clock, MailRepository, PortError, PortResult, SearchIndex,
};
use tokio::sync::watch;

/// Sends runtime events (core [`Action`]s) up to the UI thread.
///
/// A closed channel (the UI is gone) is not an error: events are dropped silently.
#[derive(Debug, Clone)]
pub struct EventSink(async_channel::Sender<Action>);

impl EventSink {
    /// Wrap the sending half of the event channel.
    pub fn new(tx: async_channel::Sender<Action>) -> Self {
        Self(tx)
    }

    /// An unbounded channel: the sink and the receiver the UI reads from.
    pub fn channel() -> (Self, async_channel::Receiver<Action>) {
        let (tx, rx) = async_channel::unbounded();
        (Self(tx), rx)
    }

    /// Send one event.
    pub fn emit(&self, action: Action) {
        let _ = self.0.try_send(action);
    }
}

/// Switch that pauses bandwidth-heavy background work (the initial index) on metered
/// networks. The app sets it from GIO's `NetworkMonitor::is_network_metered`.
///
/// ```
/// use tailbox_sync::context::PauseSwitch;
/// let s = PauseSwitch::new();
/// let gate = s.gate();
/// assert!(!gate.is_paused());
/// s.set_paused(true);
/// assert!(gate.is_paused());
/// ```
#[derive(Debug, Clone)]
pub struct PauseSwitch(Arc<watch::Sender<bool>>);

impl Default for PauseSwitch {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseSwitch {
    /// A switch that starts un-paused.
    pub fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    /// Pause (`true`) or resume (`false`).
    pub fn set_paused(&self, paused: bool) {
        self.0.send_replace(paused);
    }

    /// A gate that observes this switch.
    pub fn gate(&self) -> PauseGate {
        PauseGate(self.0.subscribe())
    }
}

/// Read side of a [`PauseSwitch`].
#[derive(Debug, Clone)]
pub struct PauseGate(watch::Receiver<bool>);

impl PauseGate {
    /// True while paused.
    pub fn is_paused(&self) -> bool {
        *self.0.borrow()
    }

    /// Wait until not paused (returns at once when running; also when the switch is gone).
    pub async fn wait_until_resumed(&mut self) {
        let _ = self.0.wait_for(|p| !*p).await;
    }
}

/// Shared dependencies of one account's sync components. Cheap to clone.
#[derive(Clone)]
pub struct AccountContext {
    /// The account.
    pub account: Account,
    /// Header cache, sync state and op queue.
    pub repo: Arc<dyn MailRepository>,
    /// Full-text index.
    pub index: Arc<dyn SearchIndex>,
    /// Raw message cache.
    pub cache: Arc<dyn BodyCache>,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Event channel to the UI.
    pub events: EventSink,
    /// Tunables.
    pub settings: SyncSettings,
    /// Metered-network pause.
    pub pause: PauseGate,
}

impl fmt::Debug for AccountContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountContext")
            .field("account", &self.account.id)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// Run a blocking storage call on tokio's blocking pool (storage ports are synchronous).
///
/// A panicking or cancelled task becomes [`PortError::Storage`].
pub async fn blocking<T, F>(f: F) -> PortResult<T>
where
    F: FnOnce() -> PortResult<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(PortError::Storage(format!("storage task failed: {e}"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::AccountId;
    use tailbox_core::state::Connectivity;

    #[tokio::test]
    async fn sink_delivers_and_ignores_closed_channel() {
        let (sink, rx) = EventSink::channel();
        let ev = Action::ConnectivityChanged {
            account: AccountId::new("a"),
            state: Connectivity::Offline,
        };
        sink.emit(ev.clone());
        assert_eq!(rx.recv().await.unwrap(), ev);
        drop(rx);
        sink.emit(ev); // no panic
    }

    #[tokio::test]
    async fn gate_waits_for_resume() {
        let s = PauseSwitch::default();
        let mut g = s.gate();
        g.wait_until_resumed().await; // not paused: immediate
        s.set_paused(true);
        let s2 = s.clone();
        let t = tokio::spawn(async move {
            g.wait_until_resumed().await;
            g.is_paused()
        });
        tokio::task::yield_now().await;
        s2.set_paused(false);
        assert!(!t.await.unwrap());
    }

    #[tokio::test]
    async fn blocking_maps_panics() {
        assert_eq!(blocking(|| Ok(3)).await, Ok(3));
        let r: PortResult<()> = blocking(|| panic!("boom")).await;
        assert!(matches!(r, Err(PortError::Storage(_))));
    }
}
