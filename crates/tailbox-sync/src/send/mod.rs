//! Sending: the outbox, SMTP delivery with retry, and the `APPEND` to Sent (DESIGN.md §2.5
//! step 6).
//!
//! # State machine of one outgoing message
//!
//! ```text
//!   Effect::Send ──submit──► Due(now) ──run_due──► build ── MimeError ──► SendFailed (never retried)
//!   restore (startup) ─────► Due(now)                 │
//!                                                     ▼
//!                                                smtp.send ── Ok ──► SendFinished, APPEND to Sent
//!                                                     │
//!                                                     ├─ Offline / Transient / Auth ─► Due(now + backoff)
//!                                                     └─ permanent (or limit hit) ───► SendFailed
//! ```
//!
//! * [`Outbox::submit`] persists an [`OutboxItem`] through the [`OutboxStore`] and makes it
//!   due at once. Submitting an id again (the reducer's `RetrySend`) replaces the item and
//!   starts over.
//! * [`Outbox::run_due`] builds the message with [`tailbox_mime::build_message`] the first
//!   time an item is tried (Message-ID domain from the sender's address, else the account's;
//!   the unique token is `account.send-id.timestamp`, no RNG) and keeps the bytes, so every
//!   retry sends the same message with the same `Message-ID` and `Date`.
//! * Success emits `Action::SendFinished`. When [`needs_sent_copy`], the item is kept in its
//!   `APPEND` stage ([`OutboxItem::sent_copy`] holds the raw message, persisted) and the message
//!   is `APPEND`ed to the Sent folder with `\Seen`. A retryable `APPEND` failure is rescheduled
//!   with the usual backoff and never sends the mail again, also not after a restart; a permanent
//!   one (or no session, or no Sent folder) is logged and drops the item. Otherwise the item is
//!   removed.
//! * Retryable SMTP errors keep the item with exponential backoff and emit nothing: offline
//!   retries are unlimited, `Transient`/`Auth` give up after `max_transient_attempts`. Giving
//!   up, a permanent error or a build error removes the item and emits `Action::SendFailed`.
//!
//! Like the op executor, the outbox never sleeps or spawns: the actor calls
//! [`Outbox::run_due`] and sleeps until [`Outbox::next_wakeup`].

#[cfg(test)]
mod tests;

use crate::context::{AccountContext, blocking};
use crate::ops::{Failure, Retry, RunSummary, role_path};
use crate::outbox::{OutboxItem, OutboxStore};
use std::collections::BTreeMap;
use std::sync::Arc;
use tailbox_core::state::SendId;
use tailbox_core::{
    Account, Action, Capabilities, Draft, Envelope, Flags, ImapPort, MailboxRole, PortError,
    PortResult, SmtpPort, Timestamp,
};

/// Hosts (and their subdomains) of providers that file sent mail themselves.
const SELF_FILING_HOSTS: &[&str] = &["outlook.com", "office365.com", "hotmail.com", "live.com"];

fn host_matches(host: &str, suffix: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == suffix || host.ends_with(&format!(".{suffix}"))
}

/// False for Gmail (`caps.gmail`) and Outlook/Microsoft 365 (IMAP or SMTP host is, or ends
/// with `.`, `outlook.com`, `office365.com`, `hotmail.com` or `live.com`), which file sent
/// mail themselves; true otherwise.
///
/// ```
/// use tailbox_core::{Account, AccountId, AuthKind, Capabilities, Security, ServerCfg};
/// use tailbox_sync::send::needs_sent_copy;
/// let server = |host: &str| ServerCfg { host: host.into(), port: 993, security: Security::Tls };
/// let mut account = Account {
///     id: AccountId::new("a"),
///     display_name: "A".into(),
///     email: "a@example.org".into(),
///     imap: server("imap.example.org"),
///     smtp: server("smtp.example.org"),
///     auth: AuthKind::Password,
///     special_folders: vec![],
/// };
/// assert!(needs_sent_copy(&account, &Capabilities::default()));
/// assert!(!needs_sent_copy(&account, &Capabilities { gmail: true, ..Capabilities::default() }));
/// account.smtp.host = "smtp.office365.com".into();
/// assert!(!needs_sent_copy(&account, &Capabilities::default()));
/// ```
pub fn needs_sent_copy(account: &Account, caps: &Capabilities) -> bool {
    if caps.gmail {
        return false;
    }
    let microsoft = [&account.imap.host, &account.smtp.host]
        .iter()
        .any(|h| SELF_FILING_HOSTS.iter().any(|s| host_matches(h, s)));
    !microsoft
}

/// Domain part of an address (`None` without `@` or with an empty domain).
fn domain_of(email: &str) -> Option<&str> {
    email
        .rsplit_once('@')
        .map(|(_, d)| d.trim())
        .filter(|d| !d.is_empty())
}

/// A built message ready for SMTP.
#[derive(Debug, Clone)]
struct Built {
    envelope: Envelope,
    raw: Vec<u8>,
}

#[derive(Debug)]
struct Slot {
    item: OutboxItem,
    due: Timestamp,
    retry: Retry,
    built: Option<Built>,
}

/// One account's outgoing messages: persistence through an [`OutboxStore`], SMTP delivery
/// with retry, and the copy to Sent. See the [module docs](self).
#[derive(Debug)]
pub struct Outbox {
    ctx: AccountContext,
    store: Arc<dyn OutboxStore>,
    slots: BTreeMap<SendId, Slot>,
}

impl Outbox {
    /// An empty outbox persisting to `store`.
    pub fn new(ctx: AccountContext, store: Arc<dyn OutboxStore>) -> Self {
        Self {
            ctx,
            store,
            slots: BTreeMap::new(),
        }
    }

    fn slot(&self, item: OutboxItem) -> Slot {
        Slot {
            retry: Retry::new(&self.ctx.settings, item.id.0.wrapping_add(1)),
            due: self.ctx.clock.now(),
            item,
            built: None,
        }
    }

    async fn persist(&self, item: OutboxItem) -> PortResult<()> {
        let store = self.store.clone();
        blocking(move || store.save(&item)).await
    }

    async fn unpersist(&self, id: SendId) {
        let store = self.store.clone();
        if let Err(e) = blocking(move || store.remove(id)).await {
            tracing::warn!(send = id.0, error = %e, "could not remove message from the outbox store");
        }
    }

    /// `Effect::Send`: persist the draft in the outbox; due at once. An item with the same id
    /// is replaced. The message is queued even when persisting fails (the error is returned
    /// for logging).
    pub async fn submit(&mut self, id: SendId, draft: Draft) -> PortResult<()> {
        let item = OutboxItem {
            id,
            account: self.ctx.account.id.clone(),
            draft,
            attempts: 0,
            sent_copy: None,
        };
        let slot = self.slot(item.clone());
        self.slots.insert(id, slot);
        self.persist(item).await
    }

    /// Load items persisted by a previous run for this account (due at once). Ids already
    /// queued are kept as they are. Returns the number of items added.
    pub async fn restore(&mut self) -> PortResult<usize> {
        let store = self.store.clone();
        let account = self.ctx.account.id.clone();
        let items = blocking(move || store.load(&account)).await?;
        let mut added = 0;
        for item in items {
            if !self.slots.contains_key(&item.id) {
                let slot = self.slot(item);
                self.slots.insert(slot.item.id, slot);
                added += 1;
            }
        }
        Ok(added)
    }

    /// Earliest instant at which [`Outbox::run_due`] has something to do; `None` = empty.
    pub fn next_wakeup(&self) -> Option<Timestamp> {
        self.slots.values().map(|s| s.due).min()
    }

    /// Number of queued messages.
    pub fn pending(&self) -> usize {
        self.slots.len()
    }

    fn build(&self, item: &OutboxItem, now: Timestamp) -> Result<Built, tailbox_mime::MimeError> {
        let draft = &item.draft;
        let domain = domain_of(&draft.from.email)
            .or_else(|| domain_of(&self.ctx.account.email))
            .unwrap_or("localhost");
        let unique = format!("{}.{}.{}", self.ctx.account.id, item.id.0, now.as_millis());
        let raw = tailbox_mime::build_message(draft, domain, now, &unique)?;
        Ok(Built {
            envelope: Envelope {
                from: draft.from.email.clone(),
                recipients: tailbox_mime::envelope_recipients(draft),
            },
            raw,
        })
    }

    /// Send every due item; `imap` is `None` when the IMAP session is down (then the Sent copy
    /// is skipped and logged). `caps` of `None` counts as no capabilities. Emits
    /// `Action::SendFinished` / `Action::SendFailed`.
    pub async fn run_due(
        &mut self,
        smtp: &dyn SmtpPort,
        imap: Option<&dyn ImapPort>,
        caps: Option<&Capabilities>,
    ) -> RunSummary {
        let mut summary = RunSummary::default();
        let now = self.ctx.clock.now();
        let due: Vec<SendId> = self
            .slots
            .values()
            .filter(|s| s.due <= now)
            .map(|s| s.item.id)
            .collect();
        for id in due {
            let Some(slot) = self.slots.get(&id) else {
                continue;
            };
            if slot.item.sent_copy.is_some() {
                if self.run_append(id, imap).await {
                    summary.retrying += 1;
                }
                continue;
            }
            let built = match slot.built.clone() {
                Some(b) => b,
                None => match self.build(&slot.item, now) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(send = id.0, error = %e, "message could not be built");
                        self.give_up(id, &e.to_string()).await;
                        summary.failed += 1;
                        continue;
                    }
                },
            };
            match smtp.send(&built.envelope, &built.raw).await {
                Ok(()) => {
                    self.ctx.events.emit(Action::SendFinished(id));
                    summary.succeeded += 1;
                    let wants_copy =
                        needs_sent_copy(&self.ctx.account, &caps.copied().unwrap_or_default());
                    if wants_copy {
                        // Keep the item, now in its APPEND stage, so a failed APPEND is
                        // retried (and survives a restart) without sending the mail again.
                        self.begin_append(id, built.raw).await;
                        if self.run_append(id, imap).await {
                            summary.retrying += 1;
                        }
                    } else {
                        self.slots.remove(&id);
                        self.unpersist(id).await;
                    }
                }
                Err(err) => {
                    if self.retry_later(id, built, &err).await {
                        summary.retrying += 1;
                    } else {
                        tracing::warn!(send = id.0, error = %err, "sending failed for good");
                        self.give_up(id, &err.to_string()).await;
                        summary.failed += 1;
                    }
                }
            }
        }
        summary
    }

    /// Reschedule after a retryable error; `false` when the item must give up instead.
    async fn retry_later(&mut self, id: SendId, built: Built, err: &PortError) -> bool {
        let now = self.ctx.clock.now();
        let Some(slot) = self.slots.get_mut(&id) else {
            return false;
        };
        let Some(at) = slot.retry.on_failure(Failure::of(err), now) else {
            return false;
        };
        slot.due = at;
        slot.built = Some(built);
        slot.item.attempts = slot.item.attempts.saturating_add(1);
        let item = slot.item.clone();
        tracing::info!(send = id.0, error = %err, retry_at = at.as_millis(), "sending failed, will retry");
        if let Err(e) = self.persist(item).await {
            tracing::warn!(send = id.0, error = %e, "could not persist send attempts");
        }
        true
    }

    async fn give_up(&mut self, id: SendId, error: &str) {
        self.slots.remove(&id);
        self.unpersist(id).await;
        self.ctx.events.emit(Action::SendFailed {
            id,
            error: error.to_owned(),
        });
    }

    /// Switch a delivered item to its `APPEND` stage: remember the raw message, reset the
    /// retry state and persist, so that a restart does not send the mail a second time.
    async fn begin_append(&mut self, id: SendId, raw: Vec<u8>) {
        let retry = Retry::new(&self.ctx.settings, id.0.wrapping_add(1));
        let now = self.ctx.clock.now();
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.item.sent_copy = Some(raw);
        slot.item.attempts = 0;
        slot.retry = retry;
        slot.due = now;
        slot.built = None;
        let item = slot.item.clone();
        if let Err(e) = self.persist(item).await {
            tracing::warn!(send = id.0, error = %e, "could not persist the pending copy to Sent");
        }
    }

    /// Finish the `APPEND` stage of a delivered item: `APPEND` to the Sent folder, with
    /// `\Seen`. Returns `true` when it failed retryably and was rescheduled. Anything else
    /// that goes wrong (no session, no Sent folder, a permanent error, too many attempts) is
    /// logged and drops the item: the message is already sent.
    async fn run_append(&mut self, id: SendId, imap: Option<&dyn ImapPort>) -> bool {
        let Some(raw) = self.slots.get(&id).and_then(|s| s.item.sent_copy.clone()) else {
            return false;
        };
        let Err(Some(err)) = self.append_once(id, &raw, imap).await else {
            self.slots.remove(&id);
            self.unpersist(id).await;
            return false;
        };
        let now = self.ctx.clock.now();
        let at = self
            .slots
            .get_mut(&id)
            .and_then(|slot| slot.retry.on_failure(Failure::of(&err), now));
        let Some(at) = at else {
            tracing::warn!(send = id.0, error = %err, "APPEND to Sent failed for good");
            self.slots.remove(&id);
            self.unpersist(id).await;
            return false;
        };
        let Some(slot) = self.slots.get_mut(&id) else {
            return false;
        };
        slot.due = at;
        slot.item.attempts = slot.item.attempts.saturating_add(1);
        let item = slot.item.clone();
        tracing::info!(send = id.0, error = %err, retry_at = at.as_millis(), "APPEND to Sent failed, will retry");
        if let Err(e) = self.persist(item).await {
            tracing::warn!(send = id.0, error = %e, "could not persist APPEND attempts");
        }
        true
    }

    /// One `APPEND` attempt. `Ok(())`: done; `Err(None)`: impossible (logged, give up);
    /// `Err(Some(e))`: the server refused.
    async fn append_once(
        &self,
        id: SendId,
        raw: &[u8],
        imap: Option<&dyn ImapPort>,
    ) -> Result<(), Option<PortError>> {
        let Some(imap) = imap else {
            tracing::warn!(
                send = id.0,
                "IMAP session down: sent message not copied to Sent"
            );
            return Err(None);
        };
        let repo = self.ctx.repo.clone();
        let account = self.ctx.account.id.clone();
        let mailboxes = match blocking(move || repo.mailboxes(&account)).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(send = id.0, error = %e, "could not look up the Sent folder");
                return Err(None);
            }
        };
        let Some(sent) = role_path(&self.ctx.account, &mailboxes, MailboxRole::Sent) else {
            tracing::warn!(send = id.0, "no Sent folder: sent message not copied");
            return Err(None);
        };
        imap.append(&sent, Flags::SEEN, raw)
            .await
            .map(drop)
            .map_err(Some)
    }
}
