//! [`Store`]: the single owner of [`AppState`] on the GTK main thread.
//!
//! Intents and backend events both arrive as [`Action`]s. [`Store::dispatch`] runs the pure
//! `reduce()`, forwards the resulting [`Effect`]s to the effect channel and tells the
//! subscribers (the widgets) to re-read a [`Snapshot`]. The store is deliberately not
//! `Send`: it lives on the main thread, next to the widgets.

use crate::backend::{BackendEvent, FolderInfo};
use async_channel::Sender;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use tailbox_core::{AccountId, Action, AppState, Effect, Timestamp, reduce};

/// Everything the view-models read: the core state plus UI-only data the reducer does not own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The core application state.
    pub app: AppState,
    /// Folders with counters, per account (from the backend).
    pub folders: BTreeMap<AccountId, Vec<FolderInfo>>,
    /// Bumps on every change; lets observers skip identical snapshots cheaply.
    pub revision: u64,
    /// The last change only moved the indexing counter (one [`Action::IndexProgress`], which
    /// has no other effect on the state), so observers may refresh just that counter instead
    /// of everything. Initial indexing sends one such action per message.
    pub progress_only: bool,
}

type Observer = Box<dyn Fn(&Snapshot)>;

/// Holds the [`Snapshot`], runs the reducer and notifies observers.
pub struct Store {
    snapshot: Snapshot,
    effects: Sender<Effect>,
    observers: Vec<Observer>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("revision", &self.snapshot.revision)
            .field("observers", &self.observers.len())
            .finish_non_exhaustive()
    }
}

impl Store {
    /// A store with `app` as initial state; effects go to `effects`.
    pub fn new(app: AppState, effects: Sender<Effect>) -> Self {
        Self {
            snapshot: Snapshot {
                app,
                ..Snapshot::default()
            },
            effects,
            observers: Vec::new(),
        }
    }

    /// The current snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Register an observer. It is called after every change, and once right away.
    pub fn subscribe(&mut self, observer: impl Fn(&Snapshot) + 'static) {
        observer(&self.snapshot);
        self.observers.push(Box::new(observer));
    }

    /// Run `action` through the reducer, forward the effects, notify the observers.
    pub fn dispatch(&mut self, action: Action) {
        let progress = matches!(action, Action::IndexProgress { .. });
        let effects = reduce(&mut self.snapshot.app, action);
        self.snapshot.progress_only = progress && effects.is_empty();
        for effect in effects {
            // An unbounded channel only fails when the runner is gone (shutdown): drop.
            let _ = self.effects.try_send(effect);
        }
        self.changed();
    }

    /// Forward an effect that does not come from the reducer (saving a draft) to the runner.
    pub fn emit(&self, effect: Effect) {
        let _ = self.effects.try_send(effect);
    }

    /// Apply an event from the backend.
    pub fn apply(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::Action(action) => self.dispatch(action),
            BackendEvent::Folders { account, folders } => {
                self.snapshot.folders.insert(account, folders);
                self.snapshot.progress_only = false;
                self.changed();
            }
        }
    }

    /// True while something time-driven is on screen: toasts to expire or ops to release.
    pub fn needs_tick(&self) -> bool {
        !self.snapshot.app.toasts.is_empty() || !self.snapshot.app.pending_ops.is_empty()
    }

    /// Advance time (the UI calls this about once a second while [`Store::needs_tick`]).
    pub fn tick(&mut self, now: Timestamp) {
        self.dispatch(Action::Tick(now));
    }

    fn changed(&mut self) {
        self.snapshot.revision += 1;
        for o in &self.observers {
            o(&self.snapshot);
        }
    }
}

/// One queued input of the [`Dispatcher`].
#[derive(Debug)]
enum Input {
    Action(Action),
    Event(BackendEvent),
}

/// Shared handle to the [`Store`] for widgets: re-entrancy safe.
///
/// Observers run while the store is being updated, and GTK signals fired by their widget updates
/// may dispatch again (a toast closing, a selection changing). Such inputs are queued and run
/// after the current one instead of panicking on a double borrow.
#[derive(Debug)]
pub struct Dispatcher {
    store: RefCell<Store>,
    queue: RefCell<VecDeque<Input>>,
    draining: Cell<bool>,
}

impl Dispatcher {
    /// Wrap a store.
    pub fn new(store: Store) -> Self {
        Self {
            store: RefCell::new(store),
            queue: RefCell::default(),
            draining: Cell::new(false),
        }
    }

    /// Send a user intent or runtime event through the reducer.
    pub fn dispatch(&self, action: Action) {
        self.enqueue(Input::Action(action));
    }

    /// Hand an effect straight to the runner, bypassing the reducer (window-local work such as
    /// saving a draft, which has no core action).
    pub fn emit(&self, effect: Effect) {
        self.store.borrow().emit(effect);
    }

    /// Apply a backend event.
    pub fn apply(&self, event: BackendEvent) {
        self.enqueue(Input::Event(event));
    }

    /// Advance time when something time-driven is visible.
    pub fn tick(&self, now: Timestamp) {
        if self.store.borrow().needs_tick() {
            self.dispatch(Action::Tick(now));
        }
    }

    /// Register an observer (called once immediately, then after every change).
    pub fn subscribe(&self, observer: impl Fn(&Snapshot) + 'static) {
        self.store.borrow_mut().subscribe(observer);
    }

    /// Read the current snapshot.
    pub fn with_snapshot<R>(&self, f: impl FnOnce(&Snapshot) -> R) -> R {
        f(self.store.borrow().snapshot())
    }

    fn enqueue(&self, input: Input) {
        self.queue.borrow_mut().push_back(input);
        if self.draining.replace(true) {
            return;
        }
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some(next) = next else { break };
            let mut store = self.store.borrow_mut();
            match next {
                Input::Action(a) => store.dispatch(a),
                Input::Event(e) => store.apply(e),
            }
        }
        self.draining.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{account, summary};
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::rc::Rc;
    use tailbox_core::state::Reader;
    use tailbox_core::{MessageId, OpKind, View};

    fn store() -> (Store, async_channel::Receiver<Effect>) {
        let (tx, rx) = async_channel::unbounded();
        (Store::new(AppState::default(), tx), rx)
    }

    #[test]
    fn dispatch_reduces_and_forwards_effects() {
        let (mut s, rx) = store();
        s.dispatch(Action::AccountsLoaded(vec![account("a", "Work")]));
        assert_eq!(s.snapshot().app.accounts.len(), 1);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Effect::LoadMore { before: None, .. }
        ));
        assert_eq!(rx.try_recv().unwrap(), Effect::Sync(AccountId::new("a")));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn subscribers_get_initial_and_every_change() {
        let (mut s, _rx) = store();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen2 = seen.clone();
        s.subscribe(move |snap| seen2.borrow_mut().push(snap.revision));
        s.dispatch(Action::Refresh);
        s.dispatch(Action::Refresh);
        assert_eq!(*seen.borrow(), vec![0, 1, 2]);
    }

    #[test]
    fn index_progress_alone_is_flagged_so_observers_can_skip_the_full_render() {
        let (mut s, _rx) = store();
        let acc = AccountId::new("a");
        s.dispatch(Action::AccountsLoaded(vec![account("a", "Work")]));
        assert!(!s.snapshot().progress_only);
        let progress = |done| Action::IndexProgress {
            account: acc.clone(),
            done,
            total: 10,
        };
        let before = s.snapshot().app.clone();
        s.dispatch(progress(1));
        assert!(s.snapshot().progress_only);
        assert_eq!(s.snapshot().app.indexing.get(&acc).map(|p| p.done), Some(1));
        // Nothing but the counter changed.
        let mut expected = before;
        expected.indexing = s.snapshot().app.indexing.clone();
        assert_eq!(s.snapshot().app, expected);
        // Every other kind of change renders everything again.
        s.dispatch(Action::Refresh);
        assert!(!s.snapshot().progress_only);
        s.dispatch(progress(2));
        s.apply(BackendEvent::Folders {
            account: acc,
            folders: vec![],
        });
        assert!(!s.snapshot().progress_only);
    }

    #[test]
    fn folder_events_update_the_snapshot_without_the_reducer() {
        let (mut s, rx) = store();
        let acc = AccountId::new("a");
        s.apply(BackendEvent::Folders {
            account: acc.clone(),
            folders: vec![],
        });
        assert!(s.snapshot().folders.contains_key(&acc));
        assert_eq!(s.snapshot().revision, 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn action_events_are_dispatched() {
        let (mut s, _rx) = store();
        s.apply(Action::AccountsLoaded(vec![account("a", "Work")]).into());
        assert_eq!(s.snapshot().app.accounts.len(), 1);
    }

    #[test]
    fn needs_tick_follows_toasts_and_ops_and_tick_expires_them() {
        let (mut s, rx) = store();
        s.dispatch(Action::AccountsLoaded(vec![account("a", "Work")]));
        let m = summary("a", 1, 100, "Hello");
        s.dispatch(Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![m.clone()],
            removed: vec![],
            end_reached: true,
            new_mail: false,
        });
        assert!(!s.needs_tick());
        let now = Timestamp::from_secs(1000);
        s.dispatch(Action::Op {
            kind: OpKind::Delete,
            targets: vec![m.id.clone()],
            now,
        });
        assert!(s.needs_tick());
        s.tick(now.plus_millis(6000));
        assert!(s.snapshot().app.toasts.is_empty());
        let effects: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(effects.iter().any(|e| matches!(e, Effect::ExecuteOp(_))));
    }

    #[test]
    fn selecting_a_message_requests_its_body() {
        let (mut s, rx) = store();
        let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 1);
        s.dispatch(Action::SelectMessage(Some(id.clone())));
        assert_eq!(s.snapshot().app.reader, Reader::Loading(id.clone()));
        assert_eq!(rx.try_recv().unwrap(), Effect::FetchBody(id));
        assert_eq!(s.snapshot().app.selection.view, View::Unified);
    }

    #[test]
    fn emit_forwards_effects_without_changing_the_state() {
        let (tx, rx) = async_channel::unbounded();
        let d = Dispatcher::new(Store::new(AppState::default(), tx));
        d.emit(Effect::ShowError("x".into()));
        assert_eq!(rx.try_recv().unwrap(), Effect::ShowError("x".into()));
        assert_eq!(d.with_snapshot(|s| s.revision), 0);
        drop(rx);
        d.emit(Effect::ShowError("y".into()));
    }

    #[test]
    fn closed_effect_channel_is_tolerated() {
        let (tx, rx) = async_channel::unbounded();
        drop(rx);
        let mut s = Store::new(AppState::default(), tx);
        s.dispatch(Action::AccountsLoaded(vec![account("a", "Work")]));
        assert_eq!(s.snapshot().app.accounts.len(), 1);
        assert!(format!("{s:?}").contains("Store"));
    }

    #[test]
    fn dispatcher_queues_reentrant_dispatches() {
        let (tx, _rx) = async_channel::unbounded();
        let d = Rc::new(Dispatcher::new(Store::new(AppState::default(), tx)));
        let d2 = d.clone();
        let fired = Rc::new(Cell::new(false));
        let fired2 = fired.clone();
        d.subscribe(move |snap| {
            // The first real change (accounts loaded) triggers a second dispatch from inside.
            if !snap.app.accounts.is_empty() && !fired2.replace(true) {
                d2.dispatch(Action::Refresh);
            }
        });
        d.dispatch(Action::AccountsLoaded(vec![account("a", "Work")]));
        assert!(fired.get());
        // initial call + accounts + refresh
        assert_eq!(d.with_snapshot(|s| s.revision), 2);
    }

    #[test]
    fn dispatcher_applies_events_and_ticks_only_when_needed() {
        let (tx, rx) = async_channel::unbounded();
        let d = Dispatcher::new(Store::new(AppState::default(), tx));
        d.apply(Action::AccountsLoaded(vec![account("a", "Work")]).into());
        let rev = d.with_snapshot(|s| s.revision);
        d.tick(Timestamp::from_secs(5));
        assert_eq!(d.with_snapshot(|s| s.revision), rev, "no toasts: no tick");
        let m = summary("a", 1, 100, "Hi");
        d.dispatch(Action::HeadersSynced {
            account: AccountId::new("a"),
            mailbox: "INBOX".into(),
            messages: vec![m.clone()],
            removed: vec![],
            end_reached: true,
            new_mail: false,
        });
        d.dispatch(Action::Op {
            kind: OpKind::Archive,
            targets: vec![m.id],
            now: Timestamp::from_secs(10),
        });
        d.tick(Timestamp::from_secs(20));
        assert!(d.with_snapshot(|s| s.app.toasts.is_empty()));
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok()).any(|e| matches!(e, Effect::ExecuteOp(_)))
        );
        assert!(format!("{d:?}").contains("Dispatcher"));
    }
}
