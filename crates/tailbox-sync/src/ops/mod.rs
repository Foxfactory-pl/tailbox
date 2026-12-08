//! The pending-operation queue with its undo window, and the executor (DESIGN.md §2.5 step 5).
//!
//! # State machine of one operation
//!
//! ```text
//!   Effect::EnqueueOp ──► Held ──Effect::ExecuteOp──► Due(max(now, not_before)) ──run_due──► Done
//!                          │   (or not_before + op_release_grace: safety net)      │
//!                          │                                                       ├─ retryable ─► Due(now + backoff)
//!   Effect::CancelOp ◄─────┘ (undo: dropped, nothing ever reaches the server)      └─ permanent ─► dropped
//!   RestoreOps (startup) ─────────────────────────────► Due(not_before)
//! ```
//!
//! * [`OpExecutor::enqueue`] persists the op (`MailRepository::save_op`) and **holds** it. A
//!   held op sends no command, however often [`OpExecutor::run_due`] is called, until
//!   [`OpExecutor::release`] (the reducer's `Effect::ExecuteOp` after the 5 s undo window), or
//!   until the safety net `not_before + SyncSettings::op_release_grace` passes (in case the UI
//!   stopped sending `Tick`s).
//! * [`OpExecutor::cancel`] (`Effect::CancelOp`) drops it from memory and from the repository.
//! * [`OpExecutor::restore`] adds ops persisted by a previous run; they are past their undo
//!   window, so they are due at `not_before`.
//! * [`OpExecutor::run_due`] executes every due op with [`execute_op`]. On success the local
//!   rows are updated (moved messages are deleted from the cache and reappear in their
//!   destination at the next sync; flag ops update the flags), the op is removed from the
//!   repository and `Action::OpSucceeded` is emitted.
//! * Failures are classified by [`Failure::of`]. Retryable ones (`Offline`, `Transient`,
//!   `Auth`) emit `Action::OpFailed { retryable: true }`, persist the incremented `attempts`
//!   and reschedule with exponential backoff (`retry_base` .. `retry_max`). Offline retries are
//!   unlimited; `Transient`/`Auth` give up after `max_transient_attempts`. Giving up, or a
//!   permanent failure, emits `Action::OpFailed { retryable: false }` and removes the op from
//!   the repository; the reducer then reverts the rows and answers with `Effect::CancelOp`,
//!   which is a no-op here.
//! * When some source folders of an op succeeded and another failed retryably, only the
//!   remaining targets are retried.
//!
//! [`OpQueue`] is the pure scheduling half (no IO, instants passed in); [`OpExecutor`] adds the
//! [`AccountContext`] (repository, clock, events). Nothing here spawns tasks or sleeps: the
//! account actor calls [`OpExecutor::run_due`] while connected and sleeps until
//! [`OpExecutor::next_wakeup`].

mod exec;
mod queue;
#[cfg(test)]
mod tests;

pub use exec::execute_op;
pub use queue::{Decision, Failure, OpQueue, Retry};

pub(crate) use exec::role_path;

use crate::context::{AccountContext, blocking};
use exec::{LocalEffect, execute_detailed, local_effect};
use tailbox_core::{
    Action, Capabilities, ImapPort, MessageId, OpId, PendingOp, PortResult, Timestamp,
};

/// Counts of one [`OpExecutor::run_due`] or [`Outbox::run_due`](crate::send::Outbox::run_due)
/// pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunSummary {
    /// Items that completed.
    pub succeeded: usize,
    /// Items that failed and will be tried again.
    pub retrying: usize,
    /// Items that failed for good.
    pub failed: usize,
}

/// Executes one account's pending operations: an [`OpQueue`] plus persistence and events.
#[derive(Debug)]
pub struct OpExecutor {
    ctx: AccountContext,
    queue: OpQueue,
}

impl OpExecutor {
    /// An executor with an empty queue.
    pub fn new(ctx: AccountContext) -> Self {
        let queue = OpQueue::new(&ctx.settings);
        Self { ctx, queue }
    }

    fn now(&self) -> Timestamp {
        self.ctx.clock.now()
    }

    async fn save(&self, op: PendingOp) -> PortResult<()> {
        let repo = self.ctx.repo.clone();
        blocking(move || repo.save_op(&op)).await
    }

    async fn remove_persisted(&self, id: OpId) -> PortResult<()> {
        let repo = self.ctx.repo.clone();
        blocking(move || repo.remove_op(id)).await
    }

    /// `Effect::EnqueueOp`: persist (`repo.save_op`) and hold it. Nothing reaches the server
    /// until it is released (or the safety net passes).
    ///
    /// The op is held even when persisting fails (the error is returned for logging), so the
    /// user's action is still carried out in this session.
    pub async fn enqueue(&mut self, op: PendingOp) -> PortResult<()> {
        self.queue.hold(op.clone());
        self.save(op).await
    }

    /// `Effect::ExecuteOp`: the undo window is over; the op becomes due (at once if
    /// `not_before` has passed). Unknown ids and ops already scheduled are ignored.
    pub fn release(&mut self, id: OpId) {
        let now = self.now();
        self.queue.release(id, now);
    }

    /// `Effect::CancelOp`: drop it (`repo.remove_op`). An undone op never sends a command.
    /// Unknown ids (e.g. an op that already failed for good) are fine: removing from the
    /// repository is idempotent and nothing is emitted.
    pub async fn cancel(&mut self, id: OpId) -> PortResult<()> {
        self.queue.remove(id);
        self.remove_persisted(id).await
    }

    /// Ops persisted by a previous run (already past their undo window): due at
    /// `not_before`. Ops of other accounts and ids already queued are skipped.
    pub fn restore(&mut self, ops: Vec<PendingOp>) {
        let account = &self.ctx.account.id;
        for op in ops {
            if op.targets.iter().all(|t| &t.account == account) {
                self.queue.restore(op);
            }
        }
    }

    /// Earliest instant at which [`OpExecutor::run_due`] has something to do: a release, the
    /// safety net at `not_before + op_release_grace` of an op never released, or a retry.
    /// `None` = idle.
    pub fn next_wakeup(&self) -> Option<Timestamp> {
        self.queue.next_wakeup()
    }

    /// Number of queued ops (held, due or waiting for a retry).
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// Execute every due op against the session; emit `Action::OpSucceeded` /
    /// `Action::OpFailed`; persist attempts.
    pub async fn run_due(&mut self, imap: &dyn ImapPort, caps: &Capabilities) -> RunSummary {
        let mut summary = RunSummary::default();
        let now = self.now();
        for id in self.queue.due(now) {
            let Some(op) = self.queue.get(id).cloned() else {
                continue;
            };
            let outcome = execute_detailed(&self.ctx, imap, caps, &op).await;
            self.apply_locally(&op, outcome.applied.clone()).await;
            match outcome.result {
                Ok(()) => {
                    self.queue.remove(id);
                    self.forget(id).await;
                    self.ctx.events.emit(Action::OpSucceeded(id));
                    summary.succeeded += 1;
                }
                Err(err) => {
                    if !outcome.applied.is_empty() {
                        let rest: Vec<MessageId> = op
                            .targets
                            .iter()
                            .filter(|t| !outcome.applied.contains(t))
                            .cloned()
                            .collect();
                        self.queue.set_targets(id, rest);
                    }
                    let failure = Failure::of(&err);
                    let error = err.to_string();
                    match self.queue.failed(id, failure, self.now()) {
                        Some(Decision::Retry { op, at }) => {
                            tracing::info!(op = id.0, %error, retry_at = at.as_millis(), "op failed, will retry");
                            if let Err(e) = self.save(op).await {
                                tracing::warn!(op = id.0, error = %e, "could not persist op attempts");
                            }
                            self.ctx.events.emit(Action::OpFailed {
                                op: id,
                                retryable: true,
                                error,
                            });
                            summary.retrying += 1;
                        }
                        Some(Decision::GiveUp(_)) | None => {
                            tracing::warn!(op = id.0, %error, "op failed for good");
                            self.forget(id).await;
                            self.ctx.events.emit(Action::OpFailed {
                                op: id,
                                retryable: false,
                                error,
                            });
                            summary.failed += 1;
                        }
                    }
                }
            }
        }
        summary
    }

    /// Remove a finished op from the repository; a storage error is only logged (the op is
    /// done on the server, and the reducer already got the outcome).
    async fn forget(&self, id: OpId) {
        if let Err(e) = self.remove_persisted(id).await {
            tracing::warn!(op = id.0, error = %e, "could not remove op from the repository");
        }
    }

    /// Mirror what the server did in the local cache. Errors are logged: the next sync
    /// repairs the cache.
    async fn apply_locally(&self, op: &PendingOp, applied: Vec<MessageId>) {
        if applied.is_empty() {
            return;
        }
        let repo = self.ctx.repo.clone();
        let effect = local_effect(&op.kind);
        let result = blocking(move || match effect {
            LocalEffect::Removed => repo.delete_messages(&applied),
            LocalEffect::Flags { add, remove } => repo.update_flags(&applied, add, remove),
        })
        .await;
        if let Err(e) = result {
            tracing::warn!(op = op.id.0, error = %e, "could not update the local cache");
        }
    }
}
