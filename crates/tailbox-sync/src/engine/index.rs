//! The resumable initial full-text index and the indexing of new arrivals.

use super::{IndexStep, SyncEngine, count};
use std::collections::HashMap;
use tailbox_core::{
    Action, IndexCheckpoint, IndexDoc, Mailbox, MailboxRole, MessageId, MessageSummary, PortError,
    PortResult,
};

/// A checkpoint at or below this UID means "folder finished" (UIDs start at 1).
const FINISHED: u32 = 1;

impl SyncEngine {
    /// One batch of the initial full index (see the module docs for the algorithm).
    ///
    /// Returns [`IndexStep::Paused`] without any IMAP command while the pause gate is closed
    /// and work remains, [`IndexStep::Indexed`] after a batch, and [`IndexStep::Done`] once
    /// every eligible folder is finished (the first time also emitting a final
    /// [`Action::IndexProgress`] with `done == total`).
    pub async fn index_step(&self) -> PortResult<IndexStep> {
        let mailboxes = self.repo(|r, a| r.mailboxes(a)).await?;
        let eligible = self.eligible(&mailboxes);
        let mut finished: Vec<String> = Vec::new();
        for mb in &eligible {
            if self.lock().index_skip.contains(&mb.path) {
                continue;
            }
            let path = mb.path.clone();
            let cp = self.repo(move |r, a| r.checkpoint(a, &path)).await?;
            // A folder never header-synced (UIDVALIDITY unknown) trusts its checkpoint; a
            // stale one is noticed once header sync has stored the real UIDVALIDITY.
            let done = cp.is_some_and(|c| {
                (mb.uidvalidity == 0 || c.uidvalidity == mb.uidvalidity)
                    && c.lowest_indexed_uid <= FINISHED
            });
            if !done {
                if self.ctx.pause.is_paused() {
                    return Ok(IndexStep::Paused);
                }
                if let Some(step) = self.index_batch(mb, cp, &eligible, &finished).await? {
                    return Ok(step);
                }
            }
            finished.push(mb.path.clone());
        }

        let (emit, total) = {
            let mut st = self.lock();
            let total = st.index_total.unwrap_or_else(|| {
                eligible
                    .iter()
                    .map(|m| u64::from(st.exists.get(&m.path).copied().unwrap_or(0)))
                    .sum()
            });
            let emit = !st.index_done_reported;
            st.index_done_reported = true;
            (emit, total)
        };
        if emit {
            self.ctx.events.emit(Action::IndexProgress {
                account: self.account_id(),
                done: total,
                total,
            });
        }
        Ok(IndexStep::Done)
    }

    /// Folders the initial index covers, Inbox first, then by path.
    ///
    /// Gmail: only All Mail (an Archive-role folder whose path ends with `/All Mail`, as in
    /// `[Gmail]/All Mail` or `[Google Mail]/All Mail`; else any Archive-role folder; else any
    /// folder whose path ends with `/All Mail`). Other servers: every folder except Trash and
    /// Junk unless `settings.index_trash` / `settings.index_spam`.
    pub(super) fn eligible(&self, mailboxes: &[Mailbox]) -> Vec<Mailbox> {
        if self.caps.gmail {
            let all_mail = |m: &&Mailbox| m.path.ends_with("/All Mail");
            let archive = || mailboxes.iter().filter(|m| m.role == MailboxRole::Archive);
            return archive()
                .find(all_mail)
                .or_else(|| archive().next())
                .or_else(|| mailboxes.iter().find(all_mail))
                .into_iter()
                .cloned()
                .collect();
        }
        let s = &self.ctx.settings;
        let mut v: Vec<Mailbox> = mailboxes
            .iter()
            .filter(|m| match m.role {
                MailboxRole::Trash => s.index_trash,
                MailboxRole::Junk => s.index_spam,
                _ => true,
            })
            .cloned()
            .collect();
        v.sort_by(|a, b| {
            (a.role != MailboxRole::Inbox, &a.path).cmp(&(b.role != MailboxRole::Inbox, &b.path))
        });
        v
    }

    /// Index one batch of `mb`. `Ok(None)` when the folder turned out to be finished (or gone)
    /// without indexing anything, so the caller moves on to the next folder.
    async fn index_batch(
        &self,
        mb: &Mailbox,
        cp: Option<IndexCheckpoint>,
        eligible: &[Mailbox],
        finished: &[String],
    ) -> PortResult<Option<IndexStep>> {
        let path = mb.path.as_str();
        let status = match self.imap.select(path).await {
            Ok(s) => s,
            Err(PortError::NotFound(_)) => {
                self.lock().index_skip.insert(path.to_owned());
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let mut cp = cp;
        if mb.uidvalidity != 0 && mb.uidvalidity != status.uidvalidity {
            // Let header sync drop the stale rows, index entries and checkpoint first.
            self.sync_mailbox(path, false).await?;
            cp = None;
        }
        let uv = status.uidvalidity;
        let mut cp = match cp {
            Some(c) if c.uidvalidity == uv => c,
            _ => {
                let c = IndexCheckpoint {
                    lowest_indexed_uid: status.uidnext,
                    uidvalidity: uv,
                };
                self.save_checkpoint(path, c).await?;
                c
            }
        };
        if cp.lowest_indexed_uid <= FINISHED {
            return Ok(None);
        }

        let server = self.imap.list_uids(path).await?;
        let below: Vec<u32> = server
            .iter()
            .copied()
            .filter(|u| *u < cp.lowest_indexed_uid)
            .collect();
        let start = below
            .len()
            .saturating_sub(self.ctx.settings.index_batch.max(1));
        let batch: Vec<u32> = below[start..].iter().rev().copied().collect();
        let Some(&lowest) = batch.last() else {
            cp.lowest_indexed_uid = FINISHED;
            self.save_checkpoint(path, cp).await?;
            return Ok(None);
        };

        // Gmail: skip messages already indexed under the same X-GM-MSGID.
        let mut todo = batch;
        let mut msgids: HashMap<u32, u64> = HashMap::new();
        if self.caps.gmail {
            msgids = self
                .imap
                .gmail_message_ids(path, &todo)
                .await?
                .into_iter()
                .collect();
            let st = self.lock();
            todo.retain(|u| msgids.get(u).is_none_or(|m| !st.gmail_seen.contains(m)));
        }
        let rows = self.rows_for(path, uv, &todo).await?;
        self.index_rows(path, &rows).await?;
        if self.caps.gmail {
            let mut st = self.lock();
            st.gmail_seen
                .extend(rows.iter().filter_map(|r| msgids.get(&r.id.uid).copied()));
        }

        // `start == 0`: the batch took every remaining UID, so the folder is finished.
        cp.lowest_indexed_uid = if start == 0 { FINISHED } else { lowest };
        self.save_checkpoint(path, cp).await?;
        crate::time::sleep(self.ctx.settings.index_throttle).await;

        self.lock().exists.insert(
            path.to_owned(),
            u32::try_from(server.len()).unwrap_or(u32::MAX),
        );
        let total = self.index_total(eligible).await?;
        let here = count(
            server
                .iter()
                .filter(|u| **u >= cp.lowest_indexed_uid)
                .count(),
        );
        let before: u64 = {
            let st = self.lock();
            finished
                .iter()
                .map(|p| u64::from(st.exists.get(p).copied().unwrap_or(0)))
                .sum()
        };
        let done = (before + here).min(total);
        self.ctx.events.emit(Action::IndexProgress {
            account: self.account_id(),
            done,
            total,
        });
        Ok(Some(IndexStep::Indexed { done, total }))
    }

    /// Total messages of the eligible folders, computed once (selecting folders whose count is
    /// not known yet) and cached until a UIDVALIDITY reset.
    async fn index_total(&self, eligible: &[Mailbox]) -> PortResult<u64> {
        if let Some(t) = self.lock().index_total {
            return Ok(t);
        }
        for mb in eligible {
            let known = {
                let st = self.lock();
                st.exists.contains_key(&mb.path) || st.index_skip.contains(&mb.path)
            };
            if known {
                continue;
            }
            match self.imap.select(&mb.path).await {
                Ok(s) => {
                    self.lock().exists.insert(mb.path.clone(), s.exists);
                }
                Err(PortError::NotFound(_)) => {
                    self.lock().index_skip.insert(mb.path.clone());
                }
                Err(e) => return Err(e),
            }
        }
        let mut st = self.lock();
        let total = eligible
            .iter()
            .map(|m| u64::from(st.exists.get(&m.path).copied().unwrap_or(0)))
            .sum();
        st.index_total = Some(total);
        Ok(total)
    }

    /// Index newly cached rows of an eligible folder that already has a checkpoint of the same
    /// UIDVALIDITY (only `uid >= lowest_indexed_uid`; the rest is the initial index's job).
    pub(super) async fn index_arrivals(
        &self,
        path: &str,
        uidvalidity: u32,
        mailboxes: &[Mailbox],
        rows: &[MessageSummary],
    ) -> PortResult<()> {
        if rows.is_empty() || !self.eligible(mailboxes).iter().any(|m| m.path == path) {
            return Ok(());
        }
        let owned = path.to_owned();
        let Some(cp) = self.repo(move |r, a| r.checkpoint(a, &owned)).await? else {
            return Ok(());
        };
        if cp.uidvalidity != uidvalidity {
            return Ok(());
        }
        let rows: Vec<MessageSummary> = rows
            .iter()
            .filter(|r| r.id.uid >= cp.lowest_indexed_uid)
            .cloned()
            .collect();
        self.index_rows(path, &rows).await
    }

    /// Rows for `uids` (in that order): cached rows from the repository, the rest from one
    /// `fetch_headers`. UIDs the server no longer has are left out.
    async fn rows_for(
        &self,
        path: &str,
        uidvalidity: u32,
        uids: &[u32],
    ) -> PortResult<Vec<MessageSummary>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<MessageId> = uids
            .iter()
            .map(|&u| self.message_id(path, uidvalidity, u))
            .collect();
        let mut rows: HashMap<u32, MessageSummary> = self
            .repo(move |r, _| r.get_messages(&ids))
            .await?
            .into_iter()
            .map(|r| (r.id.uid, r))
            .collect();
        let missing: Vec<u32> = uids
            .iter()
            .copied()
            .filter(|u| !rows.contains_key(u))
            .collect();
        if !missing.is_empty() {
            let headers = self.imap.fetch_headers(path, &missing).await?;
            rows.extend(
                self.build_rows(path, uidvalidity, headers)
                    .into_iter()
                    .map(|r| (r.id.uid, r)),
            );
        }
        Ok(uids.iter().filter_map(|u| rows.remove(u)).collect())
    }

    /// Fetch the text parts of `rows` and add them to the search index. A message expunged
    /// meanwhile (`NotFound`) is skipped; any other error aborts before anything is indexed.
    async fn index_rows(&self, path: &str, rows: &[MessageSummary]) -> PortResult<()> {
        let mut docs = Vec::with_capacity(rows.len());
        for row in rows {
            let text = match self.imap.fetch_text_parts(path, row.id.uid).await {
                Ok(t) => t,
                Err(PortError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            docs.push(make_doc(row, &tailbox_mime::index_text(&text)));
        }
        if docs.is_empty() {
            return Ok(());
        }
        self.search_index(move |i| docs.iter().try_for_each(|d| i.index(d)))
            .await
    }

    async fn save_checkpoint(&self, path: &str, cp: IndexCheckpoint) -> PortResult<()> {
        let owned = path.to_owned();
        self.repo(move |r, a| r.set_checkpoint(a, &owned, cp)).await
    }
}

/// The search-index document of a message: header fields from its row, text from its parts.
fn make_doc(row: &MessageSummary, text: &tailbox_mime::IndexText) -> IndexDoc {
    IndexDoc {
        id: row.id.clone(),
        from: row
            .from
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        to: row
            .to
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        subject: row.subject.clone(),
        body: text.body.clone(),
        attachment_names: text.attachment_names.clone(),
        date: row.date,
        has_attachments: row.has_attachments || !text.attachment_names.is_empty(),
    }
}
