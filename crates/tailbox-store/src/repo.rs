//! [`MailRepository`] on SQLite: header cache, folder state, checkpoints, op queue.

use crate::db::Store;
use crate::error::db_err;
use crate::search;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, params};
use tailbox_core::{
    AccountId, Address, Flags, IndexCheckpoint, MailRepository, Mailbox, MailboxRole, MessageId,
    MessageSummary, OpId, PendingOp, PortResult, Timestamp,
};

/// Columns of a [`MessageSummary`] row, in the order [`summary_from_row`] reads them.
const SUMMARY_COLS: &str = "m.account, m.mailbox, m.uidvalidity, m.uid, m.from_name, \
     m.from_email, m.to_json, m.subject, m.date_ms, m.flags, m.preview, m.has_attachments, \
     m.size, m.thread_key";

/// Newest first (matches the `messages_by_*` indexes, so no sort step).
const NEWEST_FIRST: &str = "ORDER BY m.date_ms DESC, m.uid DESC";

fn json_err(col: usize, e: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, Type::Text, Box::new(e))
}

fn addresses_to_json(to: &[Address]) -> rusqlite::Result<String> {
    serde_json::to_string(to).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn op_to_json(op: &PendingOp) -> rusqlite::Result<String> {
    serde_json::to_string(op).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn summary_from_row(r: &Row<'_>) -> rusqlite::Result<MessageSummary> {
    let from_name: Option<String> = r.get(4)?;
    let from_email: Option<String> = r.get(5)?;
    let to_json: String = r.get(6)?;
    let to: Vec<Address> = serde_json::from_str(&to_json).map_err(|e| json_err(6, e))?;
    Ok(MessageSummary {
        id: MessageId::new(
            AccountId(r.get(0)?),
            r.get::<_, String>(1)?,
            r.get(2)?,
            r.get(3)?,
        ),
        from: from_email.map(|email| Address {
            name: from_name,
            email,
        }),
        to,
        subject: r.get(7)?,
        date: Timestamp(r.get(8)?),
        flags: Flags(r.get(9)?),
        preview: r.get(10)?,
        has_attachments: r.get(11)?,
        size: r.get(12)?,
        thread_key: r.get(13)?,
    })
}

fn mailbox_from_row(r: &Row<'_>) -> rusqlite::Result<Mailbox> {
    Ok(Mailbox {
        account: AccountId(r.get(0)?),
        path: r.get(1)?,
        role: MailboxRole::parse(&r.get::<_, String>(2)?),
        uidvalidity: r.get(3)?,
        uidnext: r.get(4)?,
        highestmodseq: r.get(5)?,
    })
}

fn op_from_row(r: &Row<'_>) -> rusqlite::Result<PendingOp> {
    let payload: String = r.get(0)?;
    serde_json::from_str(&payload).map_err(|e| json_err(0, e))
}

impl MailRepository for Store {
    fn upsert_mailboxes(&self, mailboxes: &[Mailbox]) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut st = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO mailboxes
                     (account, path, role, uidvalidity, uidnext, highestmodseq)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(db_err)?;
            for mb in mailboxes {
                st.execute(params![
                    mb.account.as_str(),
                    mb.path,
                    mb.role.as_str(),
                    mb.uidvalidity,
                    mb.uidnext,
                    mb.highestmodseq
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }

    fn mailboxes(&self, account: &AccountId) -> PortResult<Vec<Mailbox>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT account, path, role, uidvalidity, uidnext, highestmodseq
                 FROM mailboxes WHERE account = ?1 ORDER BY path",
            )
            .map_err(db_err)?;
        st.query_map([account.as_str()], mailbox_from_row)
            .and_then(Iterator::collect)
            .map_err(db_err)
    }

    fn upsert_messages(&self, messages: &[MessageSummary]) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut st = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO messages
                     (account, mailbox, uidvalidity, uid, from_name, from_email, to_json,
                      subject, date_ms, flags, preview, has_attachments, size, thread_key)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                )
                .map_err(db_err)?;
            for m in messages {
                let to_json = addresses_to_json(&m.to).map_err(db_err)?;
                st.execute(params![
                    m.id.account.as_str(),
                    m.id.mailbox,
                    m.id.uidvalidity,
                    m.id.uid,
                    m.from.as_ref().and_then(|a| a.name.as_deref()),
                    m.from.as_ref().map(|a| a.email.as_str()),
                    to_json,
                    m.subject,
                    m.date.as_millis(),
                    m.flags.0,
                    m.preview,
                    m.has_attachments,
                    m.size,
                    m.thread_key
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }

    fn messages(
        &self,
        account: &AccountId,
        mailbox: &str,
        limit: u32,
        offset: u32,
    ) -> PortResult<Vec<MessageSummary>> {
        let conn = self.conn();
        let sql = format!(
            "SELECT {SUMMARY_COLS} FROM messages m
             WHERE m.account = ?1 AND m.mailbox = ?2 {NEWEST_FIRST} LIMIT ?3 OFFSET ?4"
        );
        let mut st = conn.prepare_cached(&sql).map_err(db_err)?;
        st.query_map(
            params![account.as_str(), mailbox, limit, offset],
            summary_from_row,
        )
        .and_then(Iterator::collect)
        .map_err(db_err)
    }

    fn unified_inbox(&self, limit: u32, offset: u32) -> PortResult<Vec<MessageSummary>> {
        let conn = self.conn();
        // CROSS JOIN pins the loop order: walk `messages_by_date` newest first and stop
        // after one page, instead of sorting every inbox message for each page.
        let sql = format!(
            "SELECT {SUMMARY_COLS} FROM messages m
             CROSS JOIN mailboxes b ON b.account = m.account AND b.path = m.mailbox
             WHERE b.role = 'inbox' {NEWEST_FIRST} LIMIT ?1 OFFSET ?2"
        );
        let mut st = conn.prepare_cached(&sql).map_err(db_err)?;
        st.query_map(params![limit, offset], summary_from_row)
            .and_then(Iterator::collect)
            .map_err(db_err)
    }

    fn get_messages(&self, ids: &[MessageId]) -> PortResult<Vec<MessageSummary>> {
        let conn = self.conn();
        let sql = format!(
            "SELECT {SUMMARY_COLS} FROM messages m WHERE m.account = ?1 AND m.mailbox = ?2
             AND m.uidvalidity = ?3 AND m.uid = ?4"
        );
        let mut st = conn.prepare_cached(&sql).map_err(db_err)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let row = st
                .query_row(
                    params![id.account.as_str(), id.mailbox, id.uidvalidity, id.uid],
                    summary_from_row,
                )
                .optional()
                .map_err(db_err)?;
            out.extend(row);
        }
        Ok(out)
    }

    fn uids(&self, account: &AccountId, mailbox: &str) -> PortResult<Vec<u32>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT uid FROM messages WHERE account = ?1 AND mailbox = ?2 ORDER BY uid",
            )
            .map_err(db_err)?;
        st.query_map(params![account.as_str(), mailbox], |r| r.get(0))
            .and_then(Iterator::collect)
            .map_err(db_err)
    }

    fn update_flags(&self, ids: &[MessageId], add: Flags, remove: Flags) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        {
            // Same rule as `Flags::apply`: remove wins on overlap.
            let mut st = tx
                .prepare_cached(
                    "UPDATE messages SET flags = (flags | ?1) & ~?2
                     WHERE account = ?3 AND mailbox = ?4 AND uidvalidity = ?5 AND uid = ?6",
                )
                .map_err(db_err)?;
            for id in ids {
                st.execute(params![
                    add.0,
                    remove.0,
                    id.account.as_str(),
                    id.mailbox,
                    id.uidvalidity,
                    id.uid
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }

    fn delete_messages(&self, ids: &[MessageId]) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut st = tx
                .prepare_cached(
                    "DELETE FROM messages
                     WHERE account = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
                )
                .map_err(db_err)?;
            for id in ids {
                st.execute(params![
                    id.account.as_str(),
                    id.mailbox,
                    id.uidvalidity,
                    id.uid
                ])
                .map_err(db_err)?;
                search::remove_doc(&tx, id).map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }

    fn reset_mailbox(&self, account: &AccountId, mailbox: &str) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        let key = params![account.as_str(), mailbox];
        tx.execute(
            "DELETE FROM messages WHERE account = ?1 AND mailbox = ?2",
            key,
        )
        .map_err(db_err)?;
        search::remove_folder(&tx, account.as_str(), mailbox).map_err(db_err)?;
        tx.execute(
            "DELETE FROM index_checkpoints WHERE account = ?1 AND mailbox = ?2",
            key,
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)
    }

    fn unread_counts(&self) -> PortResult<Vec<(AccountId, String, u32)>> {
        // Every known folder (zero included), plus folders that only have messages.
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT k.account, k.mailbox,
                        (SELECT COUNT(*) FROM messages m
                         WHERE m.account = k.account AND m.mailbox = k.mailbox
                           AND (m.flags & 1) = 0)
                 FROM (SELECT account, path AS mailbox FROM mailboxes
                       UNION SELECT account, mailbox FROM messages) k
                 ORDER BY k.account, k.mailbox",
            )
            .map_err(db_err)?;
        st.query_map([], |r| Ok((AccountId(r.get(0)?), r.get(1)?, r.get(2)?)))
            .and_then(Iterator::collect)
            .map_err(db_err)
    }

    fn checkpoint(
        &self,
        account: &AccountId,
        mailbox: &str,
    ) -> PortResult<Option<IndexCheckpoint>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached(
                "SELECT lowest_indexed_uid, uidvalidity FROM index_checkpoints
                 WHERE account = ?1 AND mailbox = ?2",
            )
            .map_err(db_err)?;
        st.query_row(params![account.as_str(), mailbox], |r| {
            Ok(IndexCheckpoint {
                lowest_indexed_uid: r.get(0)?,
                uidvalidity: r.get(1)?,
            })
        })
        .optional()
        .map_err(db_err)
    }

    fn set_checkpoint(
        &self,
        account: &AccountId,
        mailbox: &str,
        cp: IndexCheckpoint,
    ) -> PortResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO index_checkpoints
             (account, mailbox, lowest_indexed_uid, uidvalidity) VALUES (?1, ?2, ?3, ?4)",
            params![
                account.as_str(),
                mailbox,
                cp.lowest_indexed_uid,
                cp.uidvalidity
            ],
        )
        .map(drop)
        .map_err(db_err)
    }

    fn save_op(&self, op: &PendingOp) -> PortResult<()> {
        let payload = op_to_json(op).map_err(db_err)?;
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO pending_ops (id, payload) VALUES (?1, ?2)",
            params![op.id.0, payload],
        )
        .map(drop)
        .map_err(db_err)
    }

    fn pending_ops(&self) -> PortResult<Vec<PendingOp>> {
        let conn = self.conn();
        let mut st = conn
            .prepare_cached("SELECT payload FROM pending_ops ORDER BY id")
            .map_err(db_err)?;
        st.query_map([], op_from_row)
            .and_then(Iterator::collect)
            .map_err(db_err)
    }

    fn remove_op(&self, id: OpId) -> PortResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM pending_ops WHERE id = ?1", [id.0])
            .map(drop)
            .map_err(db_err)
    }

    fn next_op_id(&self) -> PortResult<OpId> {
        // The counter only grows, so ids stay unique after ops are removed and across
        // reopening; it also skips past any id saved without asking for one first.
        let conn = self.conn();
        conn.query_row(
            "UPDATE counters
             SET value = max(value, (SELECT coalesce(max(id), 0) FROM pending_ops)) + 1
             WHERE name = 'last_op_id' RETURNING value",
            [],
            |r| r.get(0).map(OpId),
        )
        .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::{IndexDoc, OpKind, SearchIndex, SearchQuery, Term};

    fn acc(s: &str) -> AccountId {
        AccountId::new(s)
    }

    fn id(a: &str, mb: &str, uid: u32) -> MessageId {
        MessageId::new(acc(a), mb, 7, uid)
    }

    fn summary(a: &str, mb: &str, uid: u32, date: i64) -> MessageSummary {
        MessageSummary {
            id: id(a, mb, uid),
            from: Some(Address::named("Zofia Łącka", "zofia@example.pl")),
            to: vec![
                Address::new("jan@example.pl"),
                Address::named("Ola", "ola@example.pl"),
            ],
            subject: format!("Temat {uid}"),
            date: Timestamp(date),
            flags: Flags::EMPTY,
            preview: "Cześć".into(),
            has_attachments: uid.is_multiple_of(2),
            size: 1000 + uid,
            thread_key: format!("t{uid}"),
        }
    }

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn op(n: u64) -> PendingOp {
        PendingOp {
            id: OpId(n),
            kind: OpKind::MarkRead(true),
            targets: vec![id("a", "INBOX", 1)],
            not_before: Timestamp(5_000),
            attempts: 0,
        }
    }

    #[test]
    fn mailboxes_round_trip_ordered_by_path_and_replaced() {
        let s = store();
        let mut inbox = Mailbox::new(acc("a"), "INBOX", MailboxRole::Inbox);
        inbox.highestmodseq = Some(i64::MAX as u64);
        let sent = Mailbox::new(acc("a"), "Sent", MailboxRole::Sent);
        let other = Mailbox::new(acc("b"), "INBOX", MailboxRole::Inbox);
        s.upsert_mailboxes(&[sent.clone(), inbox.clone(), other])
            .unwrap();
        assert_eq!(
            s.mailboxes(&acc("a")).unwrap(),
            vec![inbox.clone(), sent.clone()]
        );
        inbox.uidvalidity = 9;
        inbox.uidnext = 100;
        s.upsert_mailboxes(&[inbox.clone()]).unwrap();
        assert_eq!(s.mailboxes(&acc("a")).unwrap(), vec![inbox, sent]);
        assert_eq!(s.mailboxes(&acc("zzz")).unwrap().len(), 0);
    }

    #[test]
    fn modseq_beyond_i64_is_a_storage_error() {
        let s = store();
        let mut mb = Mailbox::new(acc("a"), "INBOX", MailboxRole::Inbox);
        mb.highestmodseq = Some(u64::MAX);
        assert!(matches!(
            s.upsert_mailboxes(&[mb]),
            Err(tailbox_core::PortError::Storage(_))
        ));
    }

    #[test]
    fn messages_round_trip_newest_first_with_paging() {
        let s = store();
        let mut no_from = summary("a", "INBOX", 4, 300);
        no_from.from = None;
        no_from.to = vec![];
        let msgs = vec![
            summary("a", "INBOX", 1, 100),
            summary("a", "INBOX", 2, 300), // same date as uid 4: higher uid first
            summary("a", "INBOX", 3, 200),
            no_from.clone(),
            summary("a", "Sent", 5, 999),
        ];
        s.upsert_messages(&msgs).unwrap();
        let page = s.messages(&acc("a"), "INBOX", 10, 0).unwrap();
        let uids: Vec<u32> = page.iter().map(|m| m.id.uid).collect();
        assert_eq!(uids, vec![4, 2, 3, 1]);
        assert_eq!(page[0], no_from);
        assert_eq!(page[1], msgs[1]);
        let page2 = s.messages(&acc("a"), "INBOX", 2, 2).unwrap();
        assert_eq!(
            page2.iter().map(|m| m.id.uid).collect::<Vec<_>>(),
            vec![3, 1]
        );
        // Replace keeps a single row.
        let mut changed = msgs[0].clone();
        changed.subject = "nowy".into();
        s.upsert_messages(&[changed.clone()]).unwrap();
        assert_eq!(
            s.get_messages(&[changed.id.clone()]).unwrap(),
            vec![changed]
        );
        assert_eq!(s.uids(&acc("a"), "INBOX").unwrap(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn unified_inbox_spans_inbox_role_folders_of_all_accounts() {
        let s = store();
        s.upsert_mailboxes(&[
            Mailbox::new(acc("a"), "INBOX", MailboxRole::Inbox),
            Mailbox::new(acc("b"), "Odebrane", MailboxRole::Inbox),
            Mailbox::new(acc("a"), "Sent", MailboxRole::Sent),
        ])
        .unwrap();
        s.upsert_messages(&[
            summary("a", "INBOX", 1, 100),
            summary("b", "Odebrane", 1, 300),
            summary("a", "Sent", 2, 500),
            summary("c", "INBOX", 3, 900), // folder unknown: not an inbox
        ])
        .unwrap();
        let all = s.unified_inbox(10, 0).unwrap();
        let keys: Vec<(&str, u32)> = all
            .iter()
            .map(|m| (m.id.account.as_str(), m.id.uid))
            .collect();
        assert_eq!(keys, vec![("b", 1), ("a", 1)]);
        assert_eq!(s.unified_inbox(1, 1).unwrap()[0].id.account, acc("a"));
    }

    #[test]
    fn get_messages_keeps_order_and_skips_missing() {
        let s = store();
        s.upsert_messages(&[summary("a", "INBOX", 1, 1), summary("a", "INBOX", 2, 2)])
            .unwrap();
        let got = s
            .get_messages(&[
                id("a", "INBOX", 2),
                id("a", "INBOX", 99),
                id("a", "INBOX", 1),
            ])
            .unwrap();
        assert_eq!(got.iter().map(|m| m.id.uid).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(s.get_messages(&[]).unwrap().len(), 0);
    }

    #[test]
    fn update_flags_adds_and_removes_with_remove_winning() {
        let s = store();
        let mut m = summary("a", "INBOX", 1, 1);
        m.flags = Flags::SEEN | Flags::DRAFT;
        s.upsert_messages(&[m.clone(), summary("a", "INBOX", 2, 2)])
            .unwrap();
        s.update_flags(
            &[m.id.clone()],
            Flags::FLAGGED | Flags::ANSWERED,
            Flags::SEEN | Flags::ANSWERED,
        )
        .unwrap();
        let got = s
            .get_messages(&[m.id.clone(), id("a", "INBOX", 2)])
            .unwrap();
        assert_eq!(got[0].flags, Flags::DRAFT | Flags::FLAGGED);
        assert_eq!(got[1].flags, Flags::EMPTY, "untouched");
    }

    #[test]
    fn unread_counts_include_empty_and_message_only_folders() {
        let s = store();
        s.upsert_mailboxes(&[
            Mailbox::new(acc("a"), "INBOX", MailboxRole::Inbox),
            Mailbox::new(acc("a"), "Empty", MailboxRole::Other),
        ])
        .unwrap();
        let mut read = summary("a", "INBOX", 3, 1);
        read.flags = Flags::SEEN;
        s.upsert_messages(&[
            summary("a", "INBOX", 1, 1),
            summary("a", "INBOX", 2, 1),
            read,
            summary("b", "X", 1, 1),
        ])
        .unwrap();
        assert_eq!(
            s.unread_counts().unwrap(),
            vec![
                (acc("a"), "Empty".to_string(), 0),
                (acc("a"), "INBOX".to_string(), 2),
                (acc("b"), "X".to_string(), 1),
            ]
        );
    }

    fn doc(m: &MessageId, body: &str) -> IndexDoc {
        IndexDoc {
            id: m.clone(),
            from: "zofia@example.pl".into(),
            to: String::new(),
            subject: String::new(),
            body: body.into(),
            attachment_names: String::new(),
            date: Timestamp(1),
            has_attachments: false,
        }
    }

    fn hits(s: &Store, word: &str) -> Vec<MessageId> {
        let q = SearchQuery {
            terms: vec![Term::Word(word.into())],
            ..SearchQuery::default()
        };
        s.search(&q, 10).unwrap()
    }

    #[test]
    fn delete_messages_also_removes_index_entries() {
        let s = store();
        let (m1, m2) = (id("a", "INBOX", 1), id("a", "INBOX", 2));
        s.upsert_messages(&[summary("a", "INBOX", 1, 1), summary("a", "INBOX", 2, 2)])
            .unwrap();
        s.index(&doc(&m1, "kot")).unwrap();
        s.index(&doc(&m2, "kot")).unwrap();
        s.delete_messages(&[m1.clone(), id("a", "INBOX", 77)])
            .unwrap();
        assert_eq!(s.uids(&acc("a"), "INBOX").unwrap(), vec![2]);
        assert_eq!(hits(&s, "kot"), vec![m2]);
    }

    #[test]
    fn reset_mailbox_drops_messages_index_and_checkpoint_of_that_folder_only() {
        let s = store();
        let (m1, m2) = (id("a", "INBOX", 1), id("a", "Sent", 1));
        s.upsert_messages(&[summary("a", "INBOX", 1, 1), summary("a", "Sent", 1, 1)])
            .unwrap();
        s.index(&doc(&m1, "pies")).unwrap();
        s.index(&doc(&m2, "pies")).unwrap();
        let cp = IndexCheckpoint {
            lowest_indexed_uid: 1,
            uidvalidity: 7,
        };
        s.set_checkpoint(&acc("a"), "INBOX", cp).unwrap();
        s.set_checkpoint(&acc("a"), "Sent", cp).unwrap();
        s.reset_mailbox(&acc("a"), "INBOX").unwrap();
        assert_eq!(s.uids(&acc("a"), "INBOX").unwrap().len(), 0);
        assert_eq!(s.uids(&acc("a"), "Sent").unwrap(), vec![1]);
        assert_eq!(hits(&s, "pies"), vec![m2]);
        assert_eq!(s.checkpoint(&acc("a"), "INBOX").unwrap(), None);
        assert_eq!(s.checkpoint(&acc("a"), "Sent").unwrap(), Some(cp));
    }

    #[test]
    fn checkpoint_is_replaced() {
        let s = store();
        assert_eq!(s.checkpoint(&acc("a"), "INBOX").unwrap(), None);
        let first = IndexCheckpoint {
            lowest_indexed_uid: u32::MAX,
            uidvalidity: 1,
        };
        let second = IndexCheckpoint {
            lowest_indexed_uid: 200,
            uidvalidity: 1,
        };
        s.set_checkpoint(&acc("a"), "INBOX", first).unwrap();
        s.set_checkpoint(&acc("a"), "INBOX", second).unwrap();
        assert_eq!(s.checkpoint(&acc("a"), "INBOX").unwrap(), Some(second));
    }

    #[test]
    fn ops_are_persisted_replaced_listed_oldest_first_and_removed() {
        let s = store();
        let mut later = op(5);
        later.kind = OpKind::Delete;
        s.save_op(&later).unwrap();
        s.save_op(&op(2)).unwrap();
        let mut retried = op(2);
        retried.attempts = 3;
        s.save_op(&retried).unwrap();
        assert_eq!(s.pending_ops().unwrap(), vec![retried, later.clone()]);
        s.remove_op(OpId(2)).unwrap();
        s.remove_op(OpId(42)).unwrap(); // absent: fine
        assert_eq!(s.pending_ops().unwrap(), vec![later]);
    }

    #[test]
    fn next_op_id_is_monotonic_and_skips_saved_ids() {
        let s = store();
        let a = s.next_op_id().unwrap();
        let b = s.next_op_id().unwrap();
        assert_eq!((a, b), (OpId(1), OpId(2)));
        s.save_op(&op(10)).unwrap();
        assert_eq!(s.next_op_id().unwrap(), OpId(11));
        s.remove_op(OpId(10)).unwrap();
        assert_eq!(
            s.next_op_id().unwrap(),
            OpId(12),
            "never reused after removal"
        );
    }

    #[test]
    fn op_id_beyond_i64_is_a_storage_error() {
        let s = store();
        assert!(s.save_op(&op(u64::MAX)).is_err());
    }

    #[test]
    fn corrupt_json_columns_are_storage_errors() {
        let s = store();
        s.upsert_messages(&[summary("a", "INBOX", 1, 1)]).unwrap();
        s.exec("UPDATE messages SET to_json = 'not json';");
        s.exec("INSERT INTO pending_ops (id, payload) VALUES (1, '{');");
        assert!(s.messages(&acc("a"), "INBOX", 10, 0).is_err());
        assert!(s.pending_ops().is_err());
    }

    #[test]
    fn every_call_maps_sqlite_failures_to_storage_errors() {
        let s = store();
        s.exec(
            "DROP TABLE mailboxes; DROP TABLE messages; DROP TABLE index_checkpoints;
             DROP TABLE pending_ops; DROP TABLE counters; DROP TABLE fts_docs;",
        );
        let a = acc("a");
        let m = id("a", "INBOX", 1);
        let cp = IndexCheckpoint {
            lowest_indexed_uid: 1,
            uidvalidity: 1,
        };
        let results: Vec<PortResult<()>> = vec![
            s.upsert_mailboxes(&[Mailbox::new(a.clone(), "INBOX", MailboxRole::Inbox)]),
            s.mailboxes(&a).map(drop),
            s.upsert_messages(&[summary("a", "INBOX", 1, 1)]),
            s.messages(&a, "INBOX", 1, 0).map(drop),
            s.unified_inbox(1, 0).map(drop),
            s.get_messages(std::slice::from_ref(&m)).map(drop),
            s.uids(&a, "INBOX").map(drop),
            s.update_flags(std::slice::from_ref(&m), Flags::SEEN, Flags::EMPTY),
            s.delete_messages(std::slice::from_ref(&m)),
            s.reset_mailbox(&a, "INBOX"),
            s.unread_counts().map(drop),
            s.checkpoint(&a, "INBOX").map(drop),
            s.set_checkpoint(&a, "INBOX", cp),
            s.save_op(&op(1)),
            s.pending_ops().map(drop),
            s.remove_op(OpId(1)),
            s.next_op_id().map(drop),
        ];
        for (i, r) in results.into_iter().enumerate() {
            assert!(
                matches!(r, Err(tailbox_core::PortError::Storage(_))),
                "call {i}: {r:?}"
            );
        }
    }

    #[test]
    fn failures_inside_transactions_are_storage_errors() {
        // Tables exist (prepare succeeds) but every write is rejected by a trigger.
        let s = store();
        s.exec(
            "CREATE TRIGGER no_mb BEFORE INSERT ON mailboxes BEGIN SELECT RAISE(ABORT, 'no'); END;
             CREATE TRIGGER no_msg BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'no'); END;
             CREATE TRIGGER no_upd BEFORE UPDATE ON messages BEGIN SELECT RAISE(ABORT, 'no'); END;
             CREATE TRIGGER no_del BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'no'); END;
             CREATE TRIGGER no_cp BEFORE DELETE ON index_checkpoints
                 BEGIN SELECT RAISE(ABORT, 'no'); END;",
        );
        let m = id("a", "INBOX", 1);
        s.exec(
            "DROP TRIGGER no_msg; INSERT INTO messages VALUES
             ('a','INBOX',7,1,NULL,NULL,'[]','',0,0,'',0,0,'');
             INSERT INTO index_checkpoints VALUES ('a','INBOX',1,7);",
        );
        assert!(
            s.upsert_mailboxes(&[Mailbox::new(acc("a"), "X", MailboxRole::Other)])
                .is_err()
        );
        s.exec(
            "CREATE TRIGGER no_msg BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'no'); END;",
        );
        assert!(s.upsert_messages(&[summary("a", "INBOX", 2, 1)]).is_err());
        assert!(
            s.update_flags(std::slice::from_ref(&m), Flags::SEEN, Flags::EMPTY)
                .is_err()
        );
        assert!(s.delete_messages(std::slice::from_ref(&m)).is_err());
        assert!(s.reset_mailbox(&acc("a"), "INBOX").is_err());
        s.exec("DROP TRIGGER no_del;");
        assert!(
            s.reset_mailbox(&acc("a"), "INBOX").is_err(),
            "checkpoint delete rejected"
        );
    }
}
