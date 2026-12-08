//! Fake mail repository.

use super::{Probe, lock, probe_api};
use crate::{
    AccountId, Flags, IndexCheckpoint, MailRepository, Mailbox, MailboxRole, MessageId,
    MessageSummary, OpId, PendingOp, PortResult,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

type FolderKey = (AccountId, String);

#[derive(Debug)]
struct State {
    mailboxes: BTreeMap<FolderKey, Mailbox>,
    messages: BTreeMap<MessageId, MessageSummary>,
    checkpoints: HashMap<FolderKey, IndexCheckpoint>,
    ops: Vec<PendingOp>,
    next_op: u64,
}

impl State {
    /// Messages of one folder, newest first.
    fn folder_messages(&self, account: &AccountId, mailbox: &str) -> Vec<&MessageSummary> {
        let mut v: Vec<_> = self
            .messages
            .values()
            .filter(|m| m.id.account == *account && m.id.mailbox == mailbox)
            .collect();
        v.sort_by(|a, b| newest_first(a, b));
        v
    }
}

fn newest_first(a: &MessageSummary, b: &MessageSummary) -> std::cmp::Ordering {
    b.date
        .cmp(&a.date)
        .then(b.id.uid.cmp(&a.id.uid))
        .then(a.id.cmp(&b.id))
}

fn page(v: Vec<&MessageSummary>, limit: u32, offset: u32) -> Vec<MessageSummary> {
    v.into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .cloned()
        .collect()
}

/// In-memory [`MailRepository`].
///
/// Message lists are newest first (date descending, then UID descending); `mailboxes`
/// is ordered by path; `unread_counts` lists only folders with at least one unseen
/// message, ordered by account then path; `uids` is ascending; `pending_ops` keeps
/// insertion order (a replaced op keeps its position). `next_op_id` starts at 1, never
/// repeats, and always exceeds the id of every saved op.
#[derive(Debug, Clone)]
pub struct FakeRepository {
    state: Arc<Mutex<State>>,
    probe: Probe,
    index: Option<super::FakeSearchIndex>,
}

impl Default for FakeRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeRepository {
    /// An empty repository.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                mailboxes: BTreeMap::new(),
                messages: BTreeMap::new(),
                checkpoints: HashMap::new(),
                ops: Vec::new(),
                next_op: 1,
            })),
            probe: Probe::new(),
            index: None,
        }
    }

    /// Link a search index, so `delete_messages` and `reset_mailbox` also remove the
    /// messages' index entries, as the port contract (and the real store) requires.
    #[must_use]
    pub fn with_index(mut self, index: super::FakeSearchIndex) -> Self {
        self.index = Some(index);
        self
    }

    fn unindex(&self, ids: &[MessageId]) {
        if let Some(index) = &self.index {
            for id in ids {
                let _ = crate::SearchIndex::remove(index, id);
            }
        }
    }

    /// Number of stored messages (bypasses failure injection).
    pub fn message_count(&self) -> usize {
        lock(&self.state).messages.len()
    }

    probe_api!();
}

impl MailRepository for FakeRepository {
    fn upsert_mailboxes(&self, mailboxes: &[Mailbox]) -> PortResult<()> {
        self.probe.enter("upsert_mailboxes")?;
        let mut s = lock(&self.state);
        for m in mailboxes {
            s.mailboxes
                .insert((m.account.clone(), m.path.clone()), m.clone());
        }
        Ok(())
    }

    fn mailboxes(&self, account: &AccountId) -> PortResult<Vec<Mailbox>> {
        self.probe.enter("mailboxes")?;
        let s = lock(&self.state);
        Ok(s.mailboxes
            .values()
            .filter(|m| m.account == *account)
            .cloned()
            .collect())
    }

    fn upsert_messages(&self, messages: &[MessageSummary]) -> PortResult<()> {
        self.probe.enter("upsert_messages")?;
        let mut s = lock(&self.state);
        for m in messages {
            s.messages.insert(m.id.clone(), m.clone());
        }
        Ok(())
    }

    fn messages(
        &self,
        account: &AccountId,
        mailbox: &str,
        limit: u32,
        offset: u32,
    ) -> PortResult<Vec<MessageSummary>> {
        self.probe.enter("messages")?;
        Ok(page(
            lock(&self.state).folder_messages(account, mailbox),
            limit,
            offset,
        ))
    }

    fn unified_inbox(&self, limit: u32, offset: u32) -> PortResult<Vec<MessageSummary>> {
        self.probe.enter("unified_inbox")?;
        let s = lock(&self.state);
        let mut v: Vec<_> = s
            .messages
            .values()
            .filter(|m| {
                s.mailboxes
                    .get(&(m.id.account.clone(), m.id.mailbox.clone()))
                    .is_some_and(|mb| mb.role == MailboxRole::Inbox)
            })
            .collect();
        v.sort_by(|a, b| newest_first(a, b));
        Ok(page(v, limit, offset))
    }

    fn get_messages(&self, ids: &[MessageId]) -> PortResult<Vec<MessageSummary>> {
        self.probe.enter("get_messages")?;
        let s = lock(&self.state);
        Ok(ids
            .iter()
            .filter_map(|id| s.messages.get(id).cloned())
            .collect())
    }

    fn uids(&self, account: &AccountId, mailbox: &str) -> PortResult<Vec<u32>> {
        self.probe.enter("uids")?;
        let s = lock(&self.state);
        let mut v: Vec<u32> = s
            .folder_messages(account, mailbox)
            .iter()
            .map(|m| m.id.uid)
            .collect();
        v.sort_unstable();
        v.dedup();
        Ok(v)
    }

    fn update_flags(&self, ids: &[MessageId], add: Flags, remove: Flags) -> PortResult<()> {
        self.probe.enter("update_flags")?;
        let mut s = lock(&self.state);
        for id in ids {
            if let Some(m) = s.messages.get_mut(id) {
                m.flags = m.flags.apply(add, remove);
            }
        }
        Ok(())
    }

    fn delete_messages(&self, ids: &[MessageId]) -> PortResult<()> {
        self.probe.enter("delete_messages")?;
        let mut s = lock(&self.state);
        for id in ids {
            s.messages.remove(id);
        }
        drop(s);
        self.unindex(ids);
        Ok(())
    }

    fn reset_mailbox(&self, account: &AccountId, mailbox: &str) -> PortResult<()> {
        self.probe.enter("reset_mailbox")?;
        let mut s = lock(&self.state);
        let gone: Vec<MessageId> = s
            .messages
            .keys()
            .filter(|id| id.account == *account && id.mailbox == mailbox)
            .cloned()
            .collect();
        s.messages
            .retain(|id, _| !(id.account == *account && id.mailbox == mailbox));
        s.checkpoints.remove(&(account.clone(), mailbox.to_owned()));
        drop(s);
        self.unindex(&gone);
        Ok(())
    }

    fn unread_counts(&self) -> PortResult<Vec<(AccountId, String, u32)>> {
        self.probe.enter("unread_counts")?;
        let s = lock(&self.state);
        let mut counts: BTreeMap<FolderKey, u32> = BTreeMap::new();
        for m in s
            .messages
            .values()
            .filter(|m| !m.flags.contains(Flags::SEEN))
        {
            *counts
                .entry((m.id.account.clone(), m.id.mailbox.clone()))
                .or_default() += 1;
        }
        Ok(counts.into_iter().map(|((a, p), n)| (a, p, n)).collect())
    }

    fn checkpoint(
        &self,
        account: &AccountId,
        mailbox: &str,
    ) -> PortResult<Option<IndexCheckpoint>> {
        self.probe.enter("checkpoint")?;
        Ok(lock(&self.state)
            .checkpoints
            .get(&(account.clone(), mailbox.to_owned()))
            .copied())
    }

    fn set_checkpoint(
        &self,
        account: &AccountId,
        mailbox: &str,
        cp: IndexCheckpoint,
    ) -> PortResult<()> {
        self.probe.enter("set_checkpoint")?;
        lock(&self.state)
            .checkpoints
            .insert((account.clone(), mailbox.to_owned()), cp);
        Ok(())
    }

    fn save_op(&self, op: &PendingOp) -> PortResult<()> {
        self.probe.enter("save_op")?;
        let mut s = lock(&self.state);
        match s.ops.iter_mut().find(|o| o.id == op.id) {
            Some(existing) => *existing = op.clone(),
            None => s.ops.push(op.clone()),
        }
        s.next_op = s.next_op.max(op.id.0.saturating_add(1));
        Ok(())
    }

    fn pending_ops(&self) -> PortResult<Vec<PendingOp>> {
        self.probe.enter("pending_ops")?;
        Ok(lock(&self.state).ops.clone())
    }

    fn remove_op(&self, id: OpId) -> PortResult<()> {
        self.probe.enter("remove_op")?;
        lock(&self.state).ops.retain(|o| o.id != id);
        Ok(())
    }

    fn next_op_id(&self) -> PortResult<OpId> {
        self.probe.enter("next_op_id")?;
        let mut s = lock(&self.state);
        let id = OpId(s.next_op);
        s.next_op += 1;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpKind, PortError, Timestamp};

    fn acct(s: &str) -> AccountId {
        AccountId::new(s)
    }

    fn msg(account: &str, mailbox: &str, uid: u32, date: i64, flags: Flags) -> MessageSummary {
        MessageSummary {
            id: MessageId::new(acct(account), mailbox, 1, uid),
            from: None,
            to: vec![],
            subject: format!("s{uid}"),
            date: Timestamp::from_secs(date),
            flags,
            preview: String::new(),
            has_attachments: false,
            size: 1,
            thread_key: String::new(),
        }
    }

    #[test]
    fn linked_index_follows_deletes_and_resets() {
        use crate::{IndexDoc, SearchIndex};
        let index = super::super::FakeSearchIndex::new();
        let repo = FakeRepository::new().with_index(index.clone());
        let a = msg("a", "INBOX", 1, 10, Flags::EMPTY);
        let b = msg("a", "INBOX", 2, 11, Flags::EMPTY);
        let c = msg("a", "Sent", 3, 12, Flags::EMPTY);
        repo.upsert_messages(&[a.clone(), b.clone(), c.clone()])
            .unwrap();
        for m in [&a, &b, &c] {
            index
                .index(&IndexDoc {
                    id: m.id.clone(),
                    from: String::new(),
                    to: String::new(),
                    subject: m.subject.clone(),
                    body: String::new(),
                    attachment_names: String::new(),
                    date: m.date,
                    has_attachments: false,
                })
                .unwrap();
        }
        repo.delete_messages(std::slice::from_ref(&a.id)).unwrap();
        assert!(!index.contains(&a.id) && index.contains(&b.id));
        repo.reset_mailbox(&acct("a"), "INBOX").unwrap();
        assert!(!index.contains(&b.id) && index.contains(&c.id));
        // without a linked index nothing else is touched
        FakeRepository::new()
            .delete_messages(std::slice::from_ref(&c.id))
            .unwrap();
        assert!(index.contains(&c.id));
    }

    fn uids_of(v: &[MessageSummary]) -> Vec<u32> {
        v.iter().map(|m| m.id.uid).collect()
    }

    fn op(id: u64) -> PendingOp {
        PendingOp {
            id: OpId(id),
            kind: OpKind::Delete,
            targets: vec![],
            not_before: Timestamp(0),
            attempts: 0,
        }
    }

    #[test]
    fn mailboxes_upsert_and_order() {
        let r = FakeRepository::default();
        let mut b = Mailbox::new(acct("a"), "Sent", MailboxRole::Sent);
        r.upsert_mailboxes(&[
            b.clone(),
            Mailbox::new(acct("a"), "INBOX", MailboxRole::Inbox),
        ])
        .unwrap();
        r.upsert_mailboxes(&[Mailbox::new(acct("b"), "INBOX", MailboxRole::Inbox)])
            .unwrap();
        b.uidnext = 9;
        r.upsert_mailboxes(std::slice::from_ref(&b)).unwrap();
        let v = r.mailboxes(&acct("a")).unwrap();
        assert_eq!(
            v.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(),
            ["INBOX", "Sent"]
        );
        assert_eq!(v[1].uidnext, 9);
        assert!(r.mailboxes(&acct("zz")).unwrap().is_empty());
    }

    #[test]
    fn messages_ordering_and_paging() {
        let r = FakeRepository::new();
        r.upsert_messages(&[
            msg("a", "INBOX", 1, 100, Flags::EMPTY),
            msg("a", "INBOX", 2, 300, Flags::EMPTY),
            msg("a", "INBOX", 3, 300, Flags::EMPTY),
            msg("a", "INBOX", 4, 200, Flags::EMPTY),
            msg("a", "Other", 9, 999, Flags::EMPTY),
            msg("b", "INBOX", 8, 999, Flags::EMPTY),
        ])
        .unwrap();
        assert_eq!(
            uids_of(&r.messages(&acct("a"), "INBOX", 10, 0).unwrap()),
            [3, 2, 4, 1]
        );
        assert_eq!(
            uids_of(&r.messages(&acct("a"), "INBOX", 2, 1).unwrap()),
            [2, 4]
        );
        assert!(r.messages(&acct("a"), "INBOX", 2, 10).unwrap().is_empty());
        assert!(r.messages(&acct("a"), "INBOX", 0, 0).unwrap().is_empty());
        assert_eq!(r.message_count(), 6);
        // replace
        let mut m = msg("a", "INBOX", 1, 100, Flags::SEEN);
        m.subject = "new".into();
        r.upsert_messages(&[m]).unwrap();
        assert_eq!(r.message_count(), 6);
        assert_eq!(
            r.get_messages(&[MessageId::new(acct("a"), "INBOX", 1, 1)])
                .unwrap()[0]
                .subject,
            "new"
        );
    }

    #[test]
    fn unified_inbox_only_inbox_roles() {
        let r = FakeRepository::new();
        r.upsert_mailboxes(&[
            Mailbox::new(acct("a"), "INBOX", MailboxRole::Inbox),
            Mailbox::new(acct("b"), "Posteingang", MailboxRole::Inbox),
            Mailbox::new(acct("a"), "Archive", MailboxRole::Archive),
        ])
        .unwrap();
        r.upsert_messages(&[
            msg("a", "INBOX", 1, 100, Flags::EMPTY),
            msg("b", "Posteingang", 1, 200, Flags::EMPTY),
            msg("a", "Archive", 5, 900, Flags::EMPTY),
            msg("c", "INBOX", 6, 950, Flags::EMPTY), // unknown mailbox
        ])
        .unwrap();
        let v = r.unified_inbox(10, 0).unwrap();
        assert_eq!(
            v.iter().map(|m| m.id.account.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(r.unified_inbox(1, 1).unwrap().len(), 1);
    }

    #[test]
    fn get_messages_keeps_order_and_skips_missing() {
        let r = FakeRepository::new();
        r.upsert_messages(&[
            msg("a", "I", 1, 1, Flags::EMPTY),
            msg("a", "I", 2, 2, Flags::EMPTY),
        ])
        .unwrap();
        let ids = [
            MessageId::new(acct("a"), "I", 1, 2),
            MessageId::new(acct("a"), "I", 1, 77),
            MessageId::new(acct("a"), "I", 1, 1),
        ];
        assert_eq!(uids_of(&r.get_messages(&ids).unwrap()), [2, 1]);
    }

    #[test]
    fn uids_ascending() {
        let r = FakeRepository::new();
        r.upsert_messages(&[
            msg("a", "I", 5, 1, Flags::EMPTY),
            msg("a", "I", 2, 9, Flags::EMPTY),
        ])
        .unwrap();
        // same uid under another UIDVALIDITY collapses
        let mut dup = msg("a", "I", 2, 9, Flags::EMPTY);
        dup.id.uidvalidity = 2;
        r.upsert_messages(&[dup]).unwrap();
        assert_eq!(r.uids(&acct("a"), "I").unwrap(), [2, 5]);
        assert!(r.uids(&acct("a"), "none").unwrap().is_empty());
    }

    #[test]
    fn flags_delete_reset_and_unread() {
        let r = FakeRepository::new();
        r.upsert_messages(&[
            msg("a", "I", 1, 1, Flags::EMPTY),
            msg("a", "I", 2, 2, Flags::SEEN),
            msg("a", "J", 3, 3, Flags::EMPTY),
            msg("b", "I", 4, 4, Flags::EMPTY),
        ])
        .unwrap();
        assert_eq!(
            r.unread_counts().unwrap(),
            [
                (acct("a"), "I".to_string(), 1),
                (acct("a"), "J".to_string(), 1),
                (acct("b"), "I".to_string(), 1)
            ]
        );
        let id1 = MessageId::new(acct("a"), "I", 1, 1);
        let ghost = MessageId::new(acct("a"), "I", 1, 99);
        r.update_flags(
            &[id1.clone(), ghost.clone()],
            Flags::SEEN | Flags::FLAGGED,
            Flags::EMPTY,
        )
        .unwrap();
        assert_eq!(
            r.get_messages(std::slice::from_ref(&id1)).unwrap()[0].flags,
            Flags::SEEN | Flags::FLAGGED
        );
        assert_eq!(r.unread_counts().unwrap().len(), 2);
        r.update_flags(std::slice::from_ref(&id1), Flags::EMPTY, Flags::SEEN)
            .unwrap();
        assert_eq!(r.unread_counts().unwrap().len(), 3);
        r.delete_messages(&[id1.clone(), ghost]).unwrap();
        assert_eq!(r.message_count(), 3);
        r.set_checkpoint(
            &acct("a"),
            "J",
            IndexCheckpoint {
                lowest_indexed_uid: 3,
                uidvalidity: 1,
            },
        )
        .unwrap();
        r.set_checkpoint(
            &acct("a"),
            "I",
            IndexCheckpoint {
                lowest_indexed_uid: 2,
                uidvalidity: 1,
            },
        )
        .unwrap();
        r.reset_mailbox(&acct("a"), "J").unwrap();
        assert_eq!(r.message_count(), 2);
        assert_eq!(r.checkpoint(&acct("a"), "J").unwrap(), None);
        assert_eq!(
            r.checkpoint(&acct("a"), "I")
                .unwrap()
                .unwrap()
                .lowest_indexed_uid,
            2
        );
    }

    #[test]
    fn ops_roundtrip_and_ids() {
        let r = FakeRepository::new();
        assert_eq!(r.next_op_id().unwrap(), OpId(1));
        assert_eq!(r.next_op_id().unwrap(), OpId(2));
        r.save_op(&op(10)).unwrap();
        r.save_op(&op(3)).unwrap();
        let mut updated = op(10);
        updated.attempts = 2;
        r.save_op(&updated).unwrap();
        let ops = r.pending_ops().unwrap();
        assert_eq!(ops.iter().map(|o| o.id.0).collect::<Vec<_>>(), [10, 3]);
        assert_eq!(ops[0].attempts, 2);
        assert_eq!(r.next_op_id().unwrap(), OpId(11));
        r.remove_op(OpId(10)).unwrap();
        r.remove_op(OpId(10)).unwrap();
        assert_eq!(r.pending_ops().unwrap().len(), 1);
        assert_eq!(r.next_op_id().unwrap(), OpId(12));
    }

    #[test]
    fn failures_and_calls() {
        let r = FakeRepository::new();
        r.fail_next(PortError::Storage("locked".into()));
        assert!(r.pending_ops().is_err());
        r.fail_always(PortError::Storage("locked".into()));
        let a = acct("a");
        let id = MessageId::new(a.clone(), "I", 1, 1);
        let cp = IndexCheckpoint {
            lowest_indexed_uid: 1,
            uidvalidity: 1,
        };
        assert!(r.upsert_mailboxes(&[]).is_err());
        assert!(r.mailboxes(&a).is_err());
        assert!(r.upsert_messages(&[]).is_err());
        assert!(r.messages(&a, "I", 1, 0).is_err());
        assert!(r.unified_inbox(1, 0).is_err());
        assert!(r.get_messages(&[]).is_err());
        assert!(r.uids(&a, "I").is_err());
        assert!(r.update_flags(&[], Flags::EMPTY, Flags::EMPTY).is_err());
        assert!(r.delete_messages(&[id]).is_err());
        assert!(r.reset_mailbox(&a, "I").is_err());
        assert!(r.unread_counts().is_err());
        assert!(r.checkpoint(&a, "I").is_err());
        assert!(r.set_checkpoint(&a, "I", cp).is_err());
        assert!(r.save_op(&op(1)).is_err());
        assert!(r.remove_op(OpId(1)).is_err());
        assert!(r.next_op_id().is_err());
        assert!(r.calls().is_empty());
        r.clear_failures();
        r.set_offline(true);
        assert!(matches!(r.pending_ops(), Err(PortError::Offline(_))));
        r.set_offline(false);
        r.pending_ops().unwrap();
        assert_eq!(r.calls(), ["pending_ops"]);
        r.clear_calls();
        assert!(r.calls().is_empty());
    }
}
