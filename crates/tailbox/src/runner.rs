//! [`EffectRunner`]: moves effects from the store to the [`Backend`] and events back.
//!
//! The runner lives on the tokio runtime thread. The store (main thread) pushes [`Effect`]s into
//! an `async-channel`; the runner forwards each to [`Backend::send`]. Backend events are copied
//! into a second channel that the main thread drains (see `ui::pump`). No GTK object crosses
//! the thread boundary; only plain core values do.

use crate::backend::{Backend, BackendEvent};
use async_channel::{Receiver, Sender};
use std::sync::Arc;
use tailbox_core::Effect;
use tokio::runtime::Handle;

/// The two channel ends the main thread keeps.
#[derive(Debug)]
pub struct RunnerPorts {
    /// Give this to the [`Store`](crate::Store).
    pub effects: Sender<Effect>,
    /// Drain this on the main thread and feed it to `Store::apply`.
    pub events: Receiver<BackendEvent>,
}

/// Spawn the forwarding tasks on `rt` and return the main-thread ends.
pub fn spawn(rt: &Handle, backend: Arc<dyn Backend>) -> RunnerPorts {
    let (effects_tx, effects_rx) = async_channel::unbounded::<Effect>();
    let (events_tx, events_rx) = async_channel::unbounded::<BackendEvent>();

    let source = backend.events();
    rt.spawn(async move {
        while let Ok(event) = source.recv().await {
            if events_tx.send(event).await.is_err() {
                break;
            }
        }
    });
    rt.spawn(async move {
        while let Ok(effect) = effects_rx.recv().await {
            backend.send(effect);
        }
    });
    RunnerPorts {
        effects: effects_tx,
        events: events_rx,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::ScriptedBackend;
    use tailbox_core::{AccountId, Action};

    #[tokio::test(flavor = "current_thread")]
    async fn effects_reach_the_backend_and_events_come_back() {
        let backend = Arc::new(ScriptedBackend::default());
        let ports = spawn(&Handle::current(), backend.clone());

        ports
            .effects
            .send(Effect::Sync(AccountId::new("a")))
            .await
            .unwrap();
        // The scripted backend answers every effect with `Refresh` (any recognisable action).
        let ev = ports.events.recv().await.unwrap();
        assert_eq!(ev, BackendEvent::Action(Action::Refresh));
        assert_eq!(backend.received(), vec![Effect::Sync(AccountId::new("a"))]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn spontaneous_backend_events_are_forwarded() {
        let backend = Arc::new(ScriptedBackend::default());
        let ports = spawn(&Handle::current(), backend.clone());
        backend.push(Action::Tick(tailbox_core::Timestamp::from_secs(1)).into());
        let ev = ports.events.recv().await.unwrap();
        assert!(matches!(ev, BackendEvent::Action(Action::Tick(_))));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runner_stops_when_the_ui_side_drops() {
        let backend = Arc::new(ScriptedBackend::default());
        let ports = spawn(&Handle::current(), backend.clone());
        let RunnerPorts { effects, events } = ports;
        drop(events);
        backend.push(Action::Refresh.into());
        drop(effects);
        // Let the tasks observe the closed channels; reaching here without hanging is the test.
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
    }
}
