//! Header, flag and expunge sync of one folder, and back-fill of older headers.

use super::{Backfill, MailboxReport, NEW_RANGE_MAX, SyncEngine, count};
use crate::roles::guess_role;
use std::collections::{BTreeSet, HashMap, HashSet};
use tailbox_core::{
    Action, Flags, Mailbox, MailboxStatus, MessageId, MessageSummary, PortResult, RemoteHeader,
};

/// What one folder sync found, before it is stored.
#[derive(Debug, Default)]
struct Delta {
    /// Rows of messages fetched for the first time.
    new: Vec<MessageSummary>,
    /// Cached rows whose flags changed (already updated).
    changed: Vec<MessageSummary>,
    /// Cached UIDs that are gone from the server.
    removed: Vec<u32>,
    /// Uncached server UIDs left for back-fill (ascending); `None` = not recomputed, keep the
    /// previous knowledge.
    pending: Option<Vec<u32>>,
}

impl SyncEngine {
    /// Header, flag and expunge sync of the folder `path` (see the module docs for the
    /// algorithm). Emits at most one [`Action::HeadersSynced`]; `new_mail` marks genuinely new
    /// messages of an incremental sync as fresh arrivals (notifications).
    pub async fn sync_mailbox(&self, path: &str, new_mail: bool) -> PortResult<MailboxReport> {
        let status = self.imap.select(path).await?;
        let mut mailboxes = self.repo(|r, a| r.mailboxes(a)).await?;
        let mut mailbox = if let Some(m) = mailboxes.iter().find(|m| m.path == path) {
            m.clone()
        } else {
            let m = Mailbox::new(
                self.account_id(),
                path,
                guess_role(path).unwrap_or_default(),
            );
            mailboxes.push(m.clone());
            m
        };
        let owned = path.to_owned();
        let mut known = self.repo(move |r, a| r.uids(a, &owned)).await?;
        let mut report = MailboxReport {
            path: path.to_owned(),
            ..MailboxReport::default()
        };
        let mut removed: Vec<MessageId> = Vec::new();

        if mailbox.uidvalidity != 0 && mailbox.uidvalidity != status.uidvalidity {
            tracing::info!(mailbox = path, "UIDVALIDITY changed, resyncing folder");
            removed = known
                .iter()
                .map(|&u| self.message_id(path, mailbox.uidvalidity, u))
                .collect();
            let owned = path.to_owned();
            self.repo(move |r, a| r.reset_mailbox(a, &owned)).await?;
            known.clear();
            report.uidvalidity_reset = true;
            mailbox.uidvalidity = 0;
            mailbox.uidnext = 0;
            mailbox.highestmodseq = None;
            let mut st = self.lock();
            st.backfill.retain(|b| b.path != path);
            st.index_total = None;
            st.index_done_reported = false;
        }

        let first = mailbox.uidvalidity == 0;
        let delta = if first {
            self.first_sync(path, &status, &known).await?
        } else {
            self.incremental_sync(path, &status, &mailbox, &known)
                .await?
        };

        let uv = status.uidvalidity;
        let gone: Vec<MessageId> = delta
            .removed
            .iter()
            .map(|&u| self.message_id(path, uv, u))
            .collect();
        let rows: Vec<MessageSummary> = delta.new.iter().chain(&delta.changed).cloned().collect();
        if !rows.is_empty() {
            let rows = rows.clone();
            self.repo(move |r, _| r.upsert_messages(&rows)).await?;
        }
        if !gone.is_empty() {
            let ids = gone.clone();
            self.repo(move |r, _| r.delete_messages(&ids)).await?;
        }
        self.index_arrivals(path, uv, &mailboxes, &delta.new)
            .await?;

        mailbox.uidvalidity = uv;
        mailbox.uidnext = status.uidnext;
        mailbox.highestmodseq = status.highestmodseq;
        self.repo(move |r, _| r.upsert_mailboxes(&[mailbox]))
            .await?;

        let needs_backfill = self.update_backfill(path, &status, delta.pending, &delta.removed);
        removed.extend(gone);
        report.new = delta.new.len();
        report.changed = delta.changed.len();
        report.removed = removed.len();
        report.needs_backfill = needs_backfill;

        if first || !rows.is_empty() || !removed.is_empty() {
            self.ctx.events.emit(Action::HeadersSynced {
                account: self.account_id(),
                mailbox: path.to_owned(),
                messages: rows,
                removed,
                end_reached: !needs_backfill,
                new_mail: new_mail && !first && !delta.new.is_empty(),
            });
        }
        Ok(report)
    }

    /// One back-fill batch: the newest `settings.header_batch` uncached UIDs of the first
    /// folder that still has back-fill work (as learned by [`SyncEngine::sync_mailbox`]).
    /// Emits [`Action::HeadersSynced`] (never `new_mail`; `end_reached` when the folder is
    /// complete). Returns `Ok(true)` while any folder has work left.
    pub async fn backfill_step(&self) -> PortResult<bool> {
        let job = {
            let st = self.lock();
            st.backfill.first().map(|b| {
                let start = b
                    .pending
                    .len()
                    .saturating_sub(self.ctx.settings.header_batch.max(1));
                (b.path.clone(), b.uidvalidity, b.pending[start..].to_vec())
            })
        };
        let Some((path, uv, batch)) = job else {
            return Ok(false);
        };
        let mailboxes = self.repo(|r, a| r.mailboxes(a)).await?;
        let headers = self.imap.fetch_headers(&path, &batch).await?;
        let rows = self.build_rows(&path, uv, headers);
        if !rows.is_empty() {
            let stored = rows.clone();
            self.repo(move |r, _| r.upsert_messages(&stored)).await?;
        }
        self.index_arrivals(&path, uv, &mailboxes, &rows).await?;

        let (end_reached, more) = {
            let mut st = self.lock();
            let done: HashSet<u32> = batch.iter().copied().collect();
            let mut end = true;
            if let Some(b) = st.backfill.iter_mut().find(|b| b.path == path) {
                b.pending.retain(|u| !done.contains(u));
                end = b.pending.is_empty();
            }
            st.backfill.retain(|b| !b.pending.is_empty());
            (end, !st.backfill.is_empty())
        };
        self.ctx.events.emit(Action::HeadersSynced {
            account: self.account_id(),
            mailbox: path,
            messages: rows,
            removed: Vec::new(),
            end_reached,
            new_mail: false,
        });
        Ok(more)
    }

    /// First sync: newest `initial_headers` uncached server UIDs; the rest is back-fill.
    async fn first_sync(
        &self,
        path: &str,
        status: &MailboxStatus,
        known: &[u32],
    ) -> PortResult<Delta> {
        let server = self.imap.list_uids(path).await?;
        let server_set: HashSet<u32> = server.iter().copied().collect();
        let known_set: HashSet<u32> = known.iter().copied().collect();
        let removed = known
            .iter()
            .copied()
            .filter(|u| !server_set.contains(u))
            .collect();
        let mut pending: Vec<u32> = server
            .into_iter()
            .filter(|u| !known_set.contains(u))
            .collect();
        let take = pending.split_off(
            pending
                .len()
                .saturating_sub(self.ctx.settings.initial_headers),
        );
        let new = if take.is_empty() {
            Vec::new()
        } else {
            let headers = self.imap.fetch_headers(path, &take).await?;
            self.build_rows(path, status.uidvalidity, headers)
        };
        Ok(Delta {
            new,
            changed: Vec::new(),
            removed,
            pending: Some(pending),
        })
    }

    /// Incremental sync: new UIDs, flag changes, expunges.
    async fn incremental_sync(
        &self,
        path: &str,
        status: &MailboxStatus,
        stored: &Mailbox,
        known: &[u32],
    ) -> PortResult<Delta> {
        let uv = status.uidvalidity;
        let known_set: HashSet<u32> = known.iter().copied().collect();
        // The stored UIDNEXT is written only after a sync completed, so an interrupted sync
        // fetches (and indexes) the same range again.
        let lo = stored.uidnext.max(1);
        let hi = status.uidnext;
        let mut server: Option<Vec<u32>> = None;

        // New mail.
        let new_uids: Vec<u32> = if hi <= lo {
            Vec::new()
        } else if hi - lo <= NEW_RANGE_MAX {
            (lo..hi).collect()
        } else {
            let all = self.imap.list_uids(path).await?;
            let v = all
                .iter()
                .copied()
                .filter(|u| (lo..hi).contains(u))
                .collect();
            server = Some(all);
            v
        };
        let new = if new_uids.is_empty() {
            Vec::new()
        } else {
            let headers = self.imap.fetch_headers(path, &new_uids).await?;
            self.build_rows(path, uv, headers)
        };

        // Flags (and QRESYNC expunges).
        let condstore =
            self.caps.condstore && stored.highestmodseq.is_some() && status.highestmodseq.is_some();
        let mut vanished: Option<Vec<u32>> = None;
        let updates: Vec<(u32, Flags)> = match (stored.highestmodseq, status.highestmodseq) {
            (Some(old), Some(cur)) if condstore => {
                if old == cur {
                    Vec::new()
                } else {
                    let changes = self.imap.fetch_changes_since(path, old).await?;
                    vanished = changes.vanished;
                    changes.flags
                }
            }
            _ => {
                let mut v = Vec::new();
                for chunk in known.chunks(self.ctx.settings.flag_chunk.max(1)) {
                    v.extend(self.imap.fetch_flags(path, chunk).await?);
                }
                v
            }
        };

        let mut removed: BTreeSet<u32> = vanished
            .unwrap_or_default()
            .into_iter()
            .filter(|u| known_set.contains(u))
            .collect();
        // Back-fill work already known counts as present, so a folder that is still being
        // back-filled does not trigger a UID SEARCH on every sync.
        let pending_known = self
            .lock()
            .backfill
            .iter()
            .find(|b| b.path == path && b.uidvalidity == uv)
            .map_or(0, |b| b.pending.len());
        let expected = count(known.len() - removed.len() + new.len() + pending_known);
        let mut pending = None;
        if !condstore || u64::from(status.exists) != expected {
            let all = match server {
                Some(s) => s,
                None => self.imap.list_uids(path).await?,
            };
            let server_set: HashSet<u32> = all.iter().copied().collect();
            removed.extend(known.iter().copied().filter(|u| !server_set.contains(u)));
            pending = Some(
                all.into_iter()
                    .filter(|u| *u < lo && !known_set.contains(u))
                    .collect(),
            );
        }

        let updates: Vec<(u32, Flags)> = updates
            .into_iter()
            .filter(|(u, _)| {
                known_set.contains(u) && !removed.contains(u) && !new.iter().any(|r| r.id.uid == *u)
            })
            .collect();
        let changed = self.diff_flags(path, uv, updates).await?;
        Ok(Delta {
            new,
            changed,
            removed: removed.into_iter().collect(),
            pending,
        })
    }

    /// Compare fetched flags with the cached rows; return the rows that changed, updated.
    async fn diff_flags(
        &self,
        path: &str,
        uidvalidity: u32,
        updates: Vec<(u32, Flags)>,
    ) -> PortResult<Vec<MessageSummary>> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        let flags: HashMap<u32, Flags> = updates.into_iter().collect();
        let ids: Vec<MessageId> = flags
            .keys()
            .map(|&u| self.message_id(path, uidvalidity, u))
            .collect();
        let mut rows = self.repo(move |r, _| r.get_messages(&ids)).await?;
        rows.retain_mut(|row| match flags.get(&row.id.uid) {
            Some(&f) if f != row.flags => {
                row.flags = f;
                true
            }
            _ => false,
        });
        rows.sort_by_key(|r| std::cmp::Reverse(r.id.uid));
        Ok(rows)
    }

    /// Record back-fill knowledge and the message count; true when back-fill work remains.
    fn update_backfill(
        &self,
        path: &str,
        status: &MailboxStatus,
        pending: Option<Vec<u32>>,
        removed: &[u32],
    ) -> bool {
        let mut st = self.lock();
        st.exists.insert(path.to_owned(), status.exists);
        let pos = st.backfill.iter().position(|b| b.path == path);
        let list = match (pending, pos) {
            (Some(p), _) => p,
            (None, Some(i)) => {
                let mut p = std::mem::take(&mut st.backfill[i].pending);
                p.retain(|u| !removed.contains(u));
                p
            }
            (None, None) => Vec::new(),
        };
        let needs = !list.is_empty();
        let entry = Backfill {
            path: path.to_owned(),
            uidvalidity: status.uidvalidity,
            pending: list,
        };
        match pos {
            // Keep the folder's place in the queue (the Inbox is synced, and back-filled, first).
            Some(i) if needs => st.backfill[i] = entry,
            Some(i) => {
                st.backfill.remove(i);
            }
            None if needs => st.backfill.push(entry),
            None => {}
        }
        needs
    }

    /// Message-list rows from fetched headers, newest UID first.
    pub(super) fn build_rows(
        &self,
        path: &str,
        uidvalidity: u32,
        headers: Vec<RemoteHeader>,
    ) -> Vec<MessageSummary> {
        let mut rows: Vec<MessageSummary> = headers
            .into_iter()
            .map(|h| {
                let mut s = tailbox_mime::summarize(
                    self.message_id(path, uidvalidity, h.uid),
                    &h.header,
                    h.flags,
                    h.size,
                    h.internal_date,
                );
                s.has_attachments = h.has_attachments || s.has_attachments;
                s
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.id.uid));
        rows
    }
}
