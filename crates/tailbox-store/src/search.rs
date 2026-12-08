//! [`SearchIndex`] on an FTS5 contentless-delete table (ADR 0008).
//!
//! Layout: the virtual table `fts(from_, to_, subject, body, attachment_names)` holds
//! only the inverted index. The side table `fts_docs` maps each FTS rowid to its
//! [`MessageId`] and carries `has_attachments` for filtering, because a contentless
//! table cannot return column values.
//!
//! **Rowids are date keys:** `rowid = date_seconds * 256 + slot`, where `slot` separates
//! messages of the same second (a full bucket moves on to the next second).
//! Rowid order is therefore date order, which FTS5 can walk natively: "newest first"
//! needs no sort, and `after:` / `before:` become rowid ranges FTS5 seeks to directly.
//!
//! Query translation (see [`fts_match_expression`]):
//!
//! - every term is passed to FTS5 as a double-quoted string, so user input can never be
//!   read as FTS5 syntax (`AND`, `OR`, `NOT`, `NEAR`, `-`, `*`, `^`, `:`, parentheses);
//! - a [`Term::Word`] gets a trailing `*` (prefix match, good for search-as-you-type
//!   and for Polish inflection: `faktur` finds `faktura`, `faktury`, `fakturze`) when
//!   its last token has at least 3 characters; shorter words match whole tokens only
//!   (1–2 character prefixes are too expensive). A [`Term::Phrase`] matches as a phrase;
//! - `from:` / `to:` / `subject:` terms are restricted to their column;
//! - terms without a single letter or digit are dropped (they could never match);
//! - letters without a Unicode decomposition (`ł`, `đ`, `ø`, …) are folded in Rust, on
//!   indexed text and query terms alike, because the tokenizer cannot strip them;
//! - `has:attachment` is a filter on `fts_docs`; `after:` / `before:` are rowid ranges.
//!
//! **Ranking:** BM25, then newest. Computing BM25 costs about 0.6 µs per matching
//! message, so a query matching most of a 100k mailbox would take 50 ms or more. Only
//! the newest [`RANK_CANDIDATES`] matches are therefore ranked: a selective query (the
//! usual case) is ranked over all its matches, a broad one over its newest 5 000 (its
//! hits come from those). Together with the `prefix = '3'` index this keeps p95 under
//! 20 ms at 100k messages (see `docs/perf/m1.md`).
//!
//! A query with nothing left to match and no filter returns no hits; a filter-only
//! query (`has:attachment`, dates) lists matching messages newest first.

use crate::db::Store;
use crate::error::db_err;
use rusqlite::{OptionalExtension, Transaction, params};
use std::borrow::Cow;
use tailbox_core::{
    AccountId, IndexDoc, MessageId, PortResult, SearchIndex, SearchQuery, Term, Timestamp,
};

/// Rowid slots per second of message date. Rowids are stored delta-encoded in FTS5
/// doclists; seconds × 256 keeps a typical gap between messages within 3 bytes.
const SLOTS: i64 = 256;

/// Dates are clamped to ±2^54 s so `seconds * SLOTS` fits an `i64`.
const MAX_DATE_SECS: i64 = 1 << 54;

/// At most this many of the newest matches are ranked by BM25 (see module docs).
pub const RANK_CANDIDATES: u32 = 5_000;

/// First rowid of the bucket of a date (whole seconds, rounded down).
const fn date_key(date: Timestamp) -> i64 {
    let secs = date.as_secs();
    let clamped = if secs < -MAX_DATE_SECS {
        -MAX_DATE_SECS
    } else if secs > MAX_DATE_SECS {
        MAX_DATE_SECS
    } else {
        secs
    };
    clamped * SLOTS
}

/// Fold letters that `unicode61 remove_diacritics 2` leaves alone because Unicode
/// gives them no decomposition (Polish `ł`, also `đ`, `ø`, `ħ`, `ŧ`, dotless `ı`).
const fn fold_letter(c: char) -> Option<char> {
    match c {
        'ł' => Some('l'),
        'Ł' => Some('L'),
        'đ' => Some('d'),
        'Đ' => Some('D'),
        'ø' => Some('o'),
        'Ø' => Some('O'),
        'ħ' => Some('h'),
        'Ħ' => Some('H'),
        'ŧ' => Some('t'),
        'Ŧ' => Some('T'),
        'ı' => Some('i'),
        _ => None,
    }
}

/// Apply [`fold_letter`] to indexed text and query terms alike (no allocation when
/// there is nothing to fold).
fn fold(text: &str) -> Cow<'_, str> {
    if text.chars().any(|c| fold_letter(c).is_some()) {
        Cow::Owned(text.chars().map(|c| fold_letter(c).unwrap_or(c)).collect())
    } else {
        Cow::Borrowed(text)
    }
}

/// Quote `text` as an FTS5 string, or `None` when it has no letter or digit.
fn quote(text: &str) -> Option<String> {
    if !text.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(format!("\"{}\"", fold(text).replace('"', "\"\"")))
}

/// Shortest final token that gets prefix matching. Shorter prefixes match so many
/// terms that FTS5 needs 100 ms or more to merge their doclists; with the
/// `prefix = '3'` index a 3-character prefix is a single lookup.
const MIN_PREFIX_CHARS: usize = 3;

/// True when the last token of `word` (as the tokenizer splits it) is long enough
/// for prefix matching.
fn prefix_ok(word: &str) -> bool {
    word.split(|c: char| !c.is_alphanumeric())
        .rfind(|t| !t.is_empty())
        .is_some_and(|t| t.chars().count() >= MIN_PREFIX_CHARS)
}

/// FTS5 expression for one term: a prefix query for words whose last token has at
/// least [`MIN_PREFIX_CHARS`] characters, an exact token or phrase otherwise.
fn term_expr(term: &Term) -> Option<String> {
    match term {
        Term::Word(w) if prefix_ok(w) => quote(w).map(|q| q + "*"),
        Term::Word(w) | Term::Phrase(w) => quote(w),
    }
}

/// Translate the text part of `query` into an FTS5 `MATCH` expression.
///
/// Returns `None` when no term can match anything (no terms, or only punctuation).
/// Filters (`has:attachment`, dates) are not part of the expression.
///
/// ```
/// use tailbox_core::{SearchQuery, Term};
/// use tailbox_store::fts_match_expression;
///
/// let q = SearchQuery {
///     terms: vec![Term::Word("NEAR(".into()), Term::Phrase("say \"hi\"".into())],
///     from: vec![Term::Word("ola".into())],
///     ..SearchQuery::default()
/// };
/// assert_eq!(
///     fts_match_expression(&q).as_deref(),
///     Some(r#""NEAR("* AND "say ""hi""" AND from_ : "ola"*"#)
/// );
/// let punct = SearchQuery { terms: vec![Term::Word("?!".into())], ..SearchQuery::default() };
/// assert_eq!(fts_match_expression(&punct), None);
/// ```
pub fn fts_match_expression(query: &SearchQuery) -> Option<String> {
    let columns: [(Option<&str>, &[Term]); 4] = [
        (None, &query.terms),
        (Some("from_"), &query.from),
        (Some("to_"), &query.to),
        (Some("subject"), &query.subject),
    ];
    let parts: Vec<String> = columns
        .iter()
        .flat_map(|(col, terms)| {
            terms.iter().filter_map(term_expr).map(move |e| match col {
                Some(c) => format!("{c} : {e}"),
                None => e,
            })
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// Look up the FTS rowid of a message.
fn doc_rowid(tx: &Transaction<'_>, id: &MessageId) -> rusqlite::Result<Option<i64>> {
    tx.prepare_cached(
        "SELECT id FROM fts_docs
         WHERE account = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
    )?
    .query_row(
        params![id.account.as_str(), id.mailbox, id.uidvalidity, id.uid],
        |r| r.get(0),
    )
    .optional()
}

/// Remove one message from the index (no-op when absent).
pub(crate) fn remove_doc(tx: &Transaction<'_>, id: &MessageId) -> rusqlite::Result<()> {
    if let Some(rowid) = doc_rowid(tx, id)? {
        tx.prepare_cached("DELETE FROM fts WHERE rowid = ?1")?
            .execute([rowid])?;
        tx.prepare_cached("DELETE FROM fts_docs WHERE id = ?1")?
            .execute([rowid])?;
    }
    Ok(())
}

/// Remove every indexed message of one folder.
pub(crate) fn remove_folder(
    tx: &Transaction<'_>,
    account: &str,
    mailbox: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM fts WHERE rowid IN
         (SELECT id FROM fts_docs WHERE account = ?1 AND mailbox = ?2)",
        params![account, mailbox],
    )?;
    tx.execute(
        "DELETE FROM fts_docs WHERE account = ?1 AND mailbox = ?2",
        params![account, mailbox],
    )?;
    Ok(())
}

/// A free rowid for a message dated `date`: the next slot of its one-second bucket,
/// or of a later bucket when that one is full.
fn allocate_rowid(tx: &Transaction<'_>, date: Timestamp) -> rusqlite::Result<i64> {
    let mut st =
        tx.prepare_cached("SELECT max(id) FROM fts_docs WHERE id >= ?1 AND id < ?1 + ?2")?;
    let mut base = date_key(date);
    loop {
        match st.query_row(params![base, SLOTS], |r| r.get::<_, Option<i64>>(0))? {
            None => return Ok(base),
            Some(top) if top < base + SLOTS - 1 => return Ok(top + 1),
            Some(_) => base += SLOTS,
        }
    }
}

/// Add or replace one document inside a transaction.
fn index_doc(tx: &Transaction<'_>, doc: &IndexDoc) -> rusqlite::Result<()> {
    let id = &doc.id;
    // The rowid encodes the date, so a replaced document always gets a fresh one.
    remove_doc(tx, id)?;
    let rowid = allocate_rowid(tx, doc.date)?;
    tx.prepare_cached(
        "INSERT INTO fts_docs (id, account, mailbox, uidvalidity, uid, has_attachments)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        rowid,
        id.account.as_str(),
        id.mailbox,
        id.uidvalidity,
        id.uid,
        doc.has_attachments
    ])?;
    tx.prepare_cached(
        "INSERT INTO fts (rowid, from_, to_, subject, body, attachment_names)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        rowid,
        fold(&doc.from),
        fold(&doc.to),
        fold(&doc.subject),
        fold(&doc.body),
        fold(&doc.attachment_names)
    ])?;
    Ok(())
}

/// Rowid of the `?5`-th newest match (0-based) within the range, if there are that
/// many. FTS5 walks the doclist backwards and stops early, so this is cheap.
/// `[0]`: with the `has:attachment` filter (joins `fts_docs`); `[1]`: without.
const CUTOFF_SQL: [&str; 2] = [
    "SELECT fts.rowid
     FROM fts JOIN fts_docs d ON d.id = fts.rowid
     WHERE fts MATCH ?1 AND fts.rowid >= ?3 AND fts.rowid < ?4 AND d.has_attachments = ?2
     ORDER BY fts.rowid DESC
     LIMIT 1 OFFSET ?5",
    "SELECT rowid FROM fts
     WHERE fts MATCH ?1 AND rowid >= ?3 AND rowid < ?4 AND ?2 = 0
     ORDER BY rowid DESC
     LIMIT 1 OFFSET ?5",
];

/// Matches within the range, best BM25 first, then newest. `bm25()` is used rather
/// than the `rank` column, which is markedly slower here. Without the attachment
/// filter only the top `?5` rows are joined to `fts_docs`.
const RANK_SQL: [&str; 2] = [
    "SELECT d.account, d.mailbox, d.uidvalidity, d.uid
     FROM fts JOIN fts_docs d ON d.id = fts.rowid
     WHERE fts MATCH ?1 AND fts.rowid >= ?3 AND fts.rowid < ?4 AND d.has_attachments = ?2
     ORDER BY bm25(fts), fts.rowid DESC
     LIMIT ?5",
    "SELECT d.account, d.mailbox, d.uidvalidity, d.uid
     FROM (SELECT rowid AS r, bm25(fts) AS score FROM fts
           WHERE fts MATCH ?1 AND rowid >= ?3 AND rowid < ?4 AND ?2 = 0
           ORDER BY score, rowid DESC
           LIMIT ?5) top
     JOIN fts_docs d ON d.id = top.r
     ORDER BY top.score, top.r DESC",
];

/// Filter-only query (no text): newest first.
const FILTER_SQL: &str = "SELECT d.account, d.mailbox, d.uidvalidity, d.uid
     FROM fts_docs d
     WHERE d.id >= ?1 AND d.id < ?2 AND (?3 = 0 OR d.has_attachments = 1)
     ORDER BY d.id DESC
     LIMIT ?4";

fn id_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageId> {
    Ok(MessageId::new(
        AccountId(r.get(0)?),
        r.get::<_, String>(1)?,
        r.get(2)?,
        r.get(3)?,
    ))
}

impl Store {
    /// [`SearchIndex::search`] ranking at most the newest `candidates` matches.
    fn search_ranking(
        &self,
        query: &SearchQuery,
        limit: u32,
        candidates: u32,
    ) -> PortResult<Vec<MessageId>> {
        let expr = fts_match_expression(query);
        let filtered = query.has_attachment || query.after.is_some() || query.before.is_some();
        let lo = query.after.map_or(i64::MIN, date_key);
        let hi = query.before.map_or(i64::MAX, date_key);
        let att = query.has_attachment;
        let variant = usize::from(!att);
        let conn = self.conn();
        let rows = match expr {
            None if !filtered => return Ok(Vec::new()),
            None => conn.prepare_cached(FILTER_SQL).and_then(|mut st| {
                st.query_map(params![lo, hi, att, limit], id_from_row)?
                    .collect()
            }),
            Some(expr) => {
                let cutoff: Option<i64> = conn
                    .prepare_cached(CUTOFF_SQL[variant])
                    .and_then(|mut st| {
                        st.query_row(
                            params![expr, att, lo, hi, candidates.saturating_sub(1)],
                            |r| r.get(0),
                        )
                        .optional()
                    })
                    .map_err(db_err)?;
                let floor = cutoff.unwrap_or(lo);
                conn.prepare_cached(RANK_SQL[variant]).and_then(|mut st| {
                    st.query_map(params![expr, att, floor, hi, limit], id_from_row)?
                        .collect()
                })
            }
        };
        rows.map_err(db_err)
    }

    /// Add or replace many documents in one transaction (much faster than calling
    /// [`SearchIndex::index`] per document; the sync engine indexes in batches).
    ///
    /// ```
    /// use tailbox_core::{AccountId, IndexDoc, MessageId, SearchIndex, SearchQuery, Term, Timestamp};
    /// let store = tailbox_store::Store::open_in_memory()?;
    /// let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 1);
    /// let doc = IndexDoc {
    ///     id: id.clone(),
    ///     from: "Zofia <zofia@example.pl>".into(),
    ///     to: String::new(),
    ///     subject: "Zażółć gęślą jaźń".into(),
    ///     body: String::new(),
    ///     attachment_names: String::new(),
    ///     date: Timestamp(0),
    ///     has_attachments: false,
    /// };
    /// store.index_many(&[doc])?;
    /// let q = SearchQuery { terms: vec![Term::Word("gesla".into())], ..SearchQuery::default() };
    /// assert_eq!(store.search(&q, 10)?, vec![id]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn index_many(&self, docs: &[IndexDoc]) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        for doc in docs {
            index_doc(&tx, doc).map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }
}

impl SearchIndex for Store {
    fn index(&self, doc: &IndexDoc) -> PortResult<()> {
        self.index_many(std::slice::from_ref(doc))
    }

    fn remove(&self, id: &MessageId) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        remove_doc(&tx, id).map_err(db_err)?;
        tx.commit().map_err(db_err)
    }

    fn search(&self, query: &SearchQuery, limit: u32) -> PortResult<Vec<MessageId>> {
        self.search_ranking(query, limit, RANK_CANDIDATES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;
    use tailbox_core::{PortError, Timestamp};

    const DAY: i64 = 86_400_000;

    fn mid(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    fn doc(uid: u32) -> IndexDoc {
        IndexDoc {
            id: mid(uid),
            from: String::new(),
            to: String::new(),
            subject: String::new(),
            body: String::new(),
            attachment_names: String::new(),
            date: Timestamp(i64::from(uid) * DAY),
            has_attachments: false,
        }
    }

    fn words(ws: &[&str]) -> SearchQuery {
        SearchQuery {
            terms: ws.iter().map(|w| Term::Word((*w).to_string())).collect(),
            ..SearchQuery::default()
        }
    }

    fn uids(s: &Store, q: &SearchQuery) -> Vec<u32> {
        s.search(q, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect()
    }

    fn store_with(docs: &[IndexDoc]) -> Store {
        let s = Store::open_in_memory().unwrap();
        s.index_many(docs).unwrap();
        s
    }

    #[test]
    fn expression_quotes_and_scopes_terms() {
        let q = SearchQuery {
            terms: vec![Term::Word("a\"b".into()), Term::Phrase("x y".into())],
            from: vec![Term::Phrase("Ola K".into())],
            to: vec![Term::Word("jan".into())],
            subject: vec![Term::Word("--".into()), Term::Word("faktura".into())],
            ..SearchQuery::default()
        };
        assert_eq!(
            fts_match_expression(&q).unwrap(),
            r#""a""b" AND "x y" AND from_ : "Ola K" AND to_ : "jan"* AND subject : "faktura"*"#
        );
        assert_eq!(fts_match_expression(&SearchQuery::default()), None);
        let short = SearchQuery {
            terms: vec![
                Term::Word("ab".into()),
                Term::Word("x-abc".into()),
                Term::Word("abc-".into()),
            ],
            ..SearchQuery::default()
        };
        assert_eq!(
            fts_match_expression(&short).unwrap(),
            r#""ab" AND "x-abc"* AND "abc-"*"#
        );
    }

    #[test]
    fn words_match_by_prefix_in_any_column() {
        let mut d1 = doc(1);
        d1.body = "Spotkanie w czwartek".into();
        let mut d2 = doc(2);
        d2.attachment_names = "spotkanie.pdf".into();
        let mut d3 = doc(3);
        d3.subject = "inne".into();
        let s = store_with(&[d1, d2, d3]);
        let mut got = uids(&s, &words(&["spotk"]));
        got.sort_unstable();
        assert_eq!(got, vec![1, 2]);
        assert_eq!(uids(&s, &words(&["spotkaniex"])).len(), 0);
    }

    #[test]
    fn all_terms_must_match() {
        let mut d1 = doc(1);
        d1.body = "kot i pies".into();
        let mut d2 = doc(2);
        d2.body = "kot".into();
        let s = store_with(&[d1, d2]);
        assert_eq!(uids(&s, &words(&["kot", "pies"])), vec![1]);
    }

    #[test]
    fn phrases_need_adjacent_words() {
        let mut d1 = doc(1);
        d1.body = "nowa faktura za maj".into();
        let mut d2 = doc(2);
        d2.body = "faktura nowa".into();
        let s = store_with(&[d1, d2]);
        let q = SearchQuery {
            terms: vec![Term::Phrase("nowa faktura".into())],
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &q), vec![1]);
    }

    #[test]
    fn column_filters_restrict_to_their_column() {
        let mut d1 = doc(1);
        d1.from = "Ola Nowak <ola@example.pl>".into();
        d1.to = "jan@example.pl".into();
        d1.subject = "Raport".into();
        let mut d2 = doc(2);
        d2.body = "ola jan raport".into();
        let s = store_with(&[d1, d2]);
        let from = SearchQuery {
            from: vec![Term::Word("ola".into())],
            ..SearchQuery::default()
        };
        let to = SearchQuery {
            to: vec![Term::Word("jan".into())],
            ..SearchQuery::default()
        };
        let subj = SearchQuery {
            subject: vec![Term::Word("rap".into())],
            ..SearchQuery::default()
        };
        let mail = SearchQuery {
            from: vec![Term::Phrase("ola@example.pl".into())],
            ..SearchQuery::default()
        };
        for q in [from, to, subj, mail] {
            assert_eq!(uids(&s, &q), vec![1], "{q:?}");
        }
    }

    #[test]
    fn polish_diacritics_match_with_and_without_accents() {
        let mut d1 = doc(1);
        d1.body = "Zażółć gęślą jaźń".into();
        let mut d2 = doc(2);
        d2.subject = "Wyjazd do ŁÓDŹ i Kraków".into();
        let mut d3 = doc(3);
        d3.from = "Paweł Śliwiński".into();
        let s = store_with(&[d1, d2, d3]);
        for (w, want) in [
            ("zazolc", 1),
            ("gesla", 1),
            ("jazn", 1),
            ("zażółć", 1),
            ("ZAŻÓŁĆ", 1),
            ("lodz", 2),
            ("łódź", 2),
            ("krakow", 2),
            ("pawel", 3),
            ("sliwinski", 3),
        ] {
            assert_eq!(uids(&s, &words(&[w])), vec![want], "{w}");
        }
    }

    #[test]
    fn letters_without_decomposition_are_folded() {
        assert_eq!(fold("ĐđØøĦħŦŧıŁł"), "DdOoHhTtiLl");
        assert!(matches!(fold("zażółć"), Cow::Owned(_)));
        assert!(matches!(fold("zazolc"), Cow::Borrowed(_)));
        let mut d = doc(1);
        d.body = "Đorđe Ørsted".into();
        let s = store_with(&[d]);
        assert_eq!(uids(&s, &words(&["dorde", "orsted"])), vec![1]);
        assert_eq!(uids(&s, &words(&["Đorđe"])), vec![1]);
    }

    #[test]
    fn hostile_input_is_matched_literally_and_never_errors() {
        let mut d1 = doc(1);
        d1.body = "NEAR and OR not a problem (really) col:value".into();
        let s = store_with(&[d1]);
        for w in [
            "NEAR",
            "OR",
            "AND",
            "NOT",
            "(really)",
            "col:value",
            "\"a",
            "-not",
            "^near",
            "a*",
        ] {
            assert_eq!(uids(&s, &words(&[w])), vec![1], "{w}");
        }
        for w in [
            "NEAR(a b)",
            "x OR y",
            "\"",
            "''",
            "*",
            ":",
            "()",
            "-",
            "{}",
            "\u{0}",
            "😀",
        ] {
            s.search(&words(&[w]), 10).unwrap();
        }
    }

    #[test]
    fn punctuation_only_and_empty_queries_return_nothing() {
        let mut d1 = doc(1);
        d1.body = "cokolwiek".into();
        let s = store_with(&[d1]);
        assert_eq!(uids(&s, &words(&["!!!", "...", "\"\""])).len(), 0);
        assert_eq!(uids(&s, &SearchQuery::default()).len(), 0);
        let phrase = SearchQuery {
            terms: vec![Term::Phrase("  ".into())],
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &phrase).len(), 0);
    }

    #[test]
    fn marks_without_letters_do_not_error() {
        // Alphanumeric for Rust but separators (or removed diacritics) for unicode61.
        let s = store_with(&[doc(1)]);
        for w in ["\u{0903}", "\u{0301}a", "\u{20dd}", "\u{2160}", "\u{00b2}"] {
            s.search(&words(&[w]), 10).unwrap();
        }
    }

    #[test]
    fn filters_apply_to_text_queries() {
        let docs: Vec<IndexDoc> = (1..=4)
            .map(|uid| {
                let mut d = doc(uid);
                d.body = "umowa".into();
                d.has_attachments = uid % 2 == 0;
                d
            })
            .collect();
        let s = store_with(&docs);
        let mut q = words(&["umowa"]);
        q.has_attachment = true;
        assert_eq!(uids(&s, &q), vec![4, 2], "equal rank: newest first");
        let mut q = words(&["umowa"]);
        q.after = Some(Timestamp(2 * DAY));
        q.before = Some(Timestamp(4 * DAY));
        assert_eq!(
            uids(&s, &q),
            vec![3, 2],
            "after inclusive, before exclusive"
        );
    }

    #[test]
    fn filter_only_queries_list_newest_first() {
        let docs: Vec<IndexDoc> = (1..=5)
            .map(|uid| {
                let mut d = doc(uid);
                d.has_attachments = uid != 3;
                d
            })
            .collect();
        let s = store_with(&docs);
        let att = SearchQuery {
            has_attachment: true,
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &att), vec![5, 4, 2, 1]);
        let range = SearchQuery {
            terms: vec![Term::Word("?".into())], // dropped: punctuation only
            after: Some(Timestamp(2 * DAY)),
            before: Some(Timestamp(5 * DAY)),
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &range), vec![4, 3, 2]);
        assert_eq!(s.search(&att, 2).unwrap().len(), 2, "limit");
    }

    #[test]
    fn ranking_prefers_better_matches_then_newer_messages() {
        let mut strong = doc(1);
        strong.subject = "budżet budżet budżet".into();
        strong.body = "budżet na rok".into();
        let mut weak_old = doc(2);
        weak_old.body = format!("budżet {}", "słowo ".repeat(200));
        let mut weak_new = doc(3);
        weak_new.body = weak_old.body.clone();
        let s = store_with(&[weak_old, strong, weak_new]);
        assert_eq!(uids(&s, &words(&["budzet"])), vec![1, 3, 2]);
        assert_eq!(s.search(&words(&["budzet"]), 1).unwrap(), vec![mid(1)]);
    }

    #[test]
    fn reindexing_replaces_the_old_content() {
        let mut d = doc(1);
        d.body = "stara treść".into();
        let s = store_with(&[d.clone()]);
        d.body = "nowa treść".into();
        d.has_attachments = true;
        s.index(&d).unwrap();
        assert_eq!(uids(&s, &words(&["stara"])).len(), 0);
        assert_eq!(uids(&s, &words(&["nowa"])), vec![1]);
        let mut q = words(&["tresc"]);
        q.has_attachment = true;
        assert_eq!(uids(&s, &q), vec![1], "filter columns updated too");
    }

    #[test]
    fn remove_deletes_and_tolerates_absent_ids() {
        let mut d = doc(1);
        d.body = "usuń mnie".into();
        let s = store_with(&[d]);
        s.remove(&mid(1)).unwrap();
        s.remove(&mid(1)).unwrap();
        assert_eq!(uids(&s, &words(&["usun"])).len(), 0);
        let att = SearchQuery {
            after: Some(Timestamp(0)),
            ..SearchQuery::default()
        };
        assert!(uids(&s, &att).is_empty(), "side table row gone");
    }

    #[test]
    fn same_uid_in_other_folder_or_uidvalidity_is_a_different_document() {
        let mut a = doc(1);
        a.body = "wspólne".into();
        let mut b = a.clone();
        b.id.mailbox = "Archiwum".into();
        let mut c = a.clone();
        c.id.uidvalidity = 2;
        let s = store_with(&[a, b, c]);
        assert_eq!(s.search(&words(&["wspolne"]), 10).unwrap().len(), 3);
    }

    #[test]
    fn sqlite_failures_are_storage_errors() {
        let s = store_with(&[doc(1)]);
        s.exec("DROP TABLE fts_docs;");
        let q = words(&["x"]);
        assert!(matches!(s.search(&q, 1), Err(PortError::Storage(_))));
        assert!(matches!(s.index(&doc(2)), Err(PortError::Storage(_))));
        assert!(matches!(s.remove(&mid(1)), Err(PortError::Storage(_))));
        s.exec("CREATE TABLE fts_docs (id INTEGER PRIMARY KEY);");
        assert!(
            s.index(&doc(2)).is_err(),
            "prepare fails on missing columns"
        );
    }

    #[test]
    fn failures_after_lookup_are_storage_errors() {
        let s = store_with(&[doc(1)]);
        s.exec(
            "CREATE TRIGGER no_upd BEFORE UPDATE ON fts_docs BEGIN SELECT RAISE(ABORT, 'no'); END;
             CREATE TRIGGER no_del BEFORE DELETE ON fts_docs BEGIN SELECT RAISE(ABORT, 'no'); END;",
        );
        assert!(s.index(&doc(1)).is_err(), "update rejected");
        assert!(s.remove(&mid(1)).is_err(), "delete rejected");
        s.exec(
            "CREATE TRIGGER no_ins BEFORE INSERT ON fts_docs BEGIN SELECT RAISE(ABORT, 'no'); END;",
        );
        assert!(s.index(&doc(2)).is_err(), "insert rejected");
    }

    fn arb_term() -> impl Strategy<Value = Term> {
        let text = prop_oneof![
            any::<String>(),
            "[ -~]{0,12}",
            prop::sample::select(vec![
                "AND", "OR", "NOT", "NEAR", "\"", "*", "(", ")", ":", "^"
            ])
            .prop_map(String::from),
            "[a-zżółćęśąźń]{1,8}",
        ];
        (any::<bool>(), text).prop_map(|(w, t)| if w { Term::Word(t) } else { Term::Phrase(t) })
    }

    fn arb_query() -> impl Strategy<Value = SearchQuery> {
        let terms = || prop::collection::vec(arb_term(), 0..3);
        (
            terms(),
            terms(),
            terms(),
            terms(),
            any::<bool>(),
            any::<Option<i64>>(),
            any::<Option<i64>>(),
        )
            .prop_map(
                |(terms, from, to, subject, has_attachment, after, before)| SearchQuery {
                    terms,
                    from,
                    to,
                    subject,
                    has_attachment,
                    after: after.map(Timestamp),
                    before: before.map(Timestamp),
                },
            )
    }

    #[test]
    fn rowids_follow_date_order_within_and_across_seconds() {
        let at = |uid: u32, ms: i64| {
            let mut d = doc(uid);
            d.body = "kolejność".into();
            d.date = Timestamp(ms);
            d
        };
        // Indexed out of date order; two share a second (insertion order breaks the tie).
        let s = store_with(&[at(1, 5_000), at(2, 1_000), at(3, 5_400), at(4, 9_999)]);
        let q = SearchQuery {
            after: Some(Timestamp(0)),
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &q), vec![4, 3, 1, 2]);
        assert_eq!(
            uids(&s, &words(&["kolejnosc"])),
            vec![4, 3, 1, 2],
            "equal BM25"
        );
    }

    #[test]
    fn a_full_second_moves_on_to_the_next_bucket() {
        let s = store_with(&[]);
        let base = date_key(Timestamp(7_000));
        s.exec(&format!(
            "INSERT INTO fts_docs VALUES ({}, 'x', 'X', 1, 1, 0);",
            base + SLOTS - 1
        ));
        let mut d = doc(1);
        d.date = Timestamp(7_000);
        s.index(&d).unwrap();
        let rowid: i64 = s
            .conn()
            .query_row(
                "SELECT id FROM fts_docs WHERE uid = 1 AND account = 'a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rowid, base + SLOTS);
    }

    #[test]
    fn extreme_dates_are_clamped() {
        let mut old = doc(1);
        old.date = Timestamp(i64::MIN);
        let mut future = doc(2);
        future.date = Timestamp(i64::MAX);
        let s = store_with(&[old, future]);
        let all = SearchQuery {
            after: Some(Timestamp(i64::MIN)),
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &all), vec![2, 1]);
        let before = SearchQuery {
            before: Some(Timestamp(0)),
            ..SearchQuery::default()
        };
        assert_eq!(uids(&s, &before), vec![1]);
    }

    #[test]
    fn broad_queries_rank_only_the_newest_candidates() {
        // The oldest message is the best BM25 match, but with 2 candidates only the two
        // newest matches are ranked.
        let mut best = doc(1);
        best.subject = "wakacje wakacje wakacje".into();
        best.body = "wakacje".into();
        let mut weak2 = doc(2);
        weak2.body = format!("wakacje {}", "inne ".repeat(50));
        let mut weak3 = doc(3);
        weak3.body = weak2.body.clone();
        weak3.subject = "wakacje".into();
        let s = store_with(&[best, weak2, weak3]);
        let q = words(&["wakacje"]);
        assert_eq!(uids(&s, &q), vec![1, 3, 2], "selective: all ranked");
        let capped = s.search_ranking(&q, 10, 2).unwrap();
        assert_eq!(capped.iter().map(|m| m.uid).collect::<Vec<_>>(), vec![3, 2]);
        let mut with_att = q.clone();
        with_att.has_attachment = true;
        assert_eq!(s.search_ranking(&with_att, 10, 2).unwrap().len(), 0);
    }

    /// Few cases and one shared store per property, so each test stays well under 50 ms.
    fn runner() -> TestRunner {
        TestRunner::new(ProptestConfig {
            cases: 48,
            failure_persistence: None,
            ..ProptestConfig::default()
        })
    }

    #[test]
    fn random_queries_never_error() {
        let mut d = doc(1);
        d.body = "zażółć gęślą jaźń NEAR AND".into();
        let s = store_with(&[d]);
        runner()
            .run(&arb_query(), |q| {
                let hits = s.search(&q, 5).unwrap();
                prop_assert!(hits.len() <= 1);
                if q.is_empty() {
                    prop_assert_eq!(hits.len(), 0);
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn index_and_remove_agree_with_a_set_model() {
        // Model: the set of indexed uids; every indexed doc carries the word "słowo".
        let s = Store::open_in_memory().unwrap();
        let ops = prop::collection::vec((1u32..6, any::<bool>()), 0..12);
        runner()
            .run(&ops, |ops| {
                for uid in 1..6 {
                    s.remove(&mid(uid)).unwrap();
                }
                let mut model = std::collections::BTreeSet::new();
                for (uid, add) in ops {
                    if add {
                        let mut d = doc(uid);
                        d.body = "słowo".into();
                        s.index(&d).unwrap();
                        model.insert(uid);
                    } else {
                        s.remove(&mid(uid)).unwrap();
                        model.remove(&uid);
                    }
                }
                let mut got = uids(&s, &words(&["slowo"]));
                got.sort_unstable();
                prop_assert_eq!(got, model.into_iter().collect::<Vec<_>>());
                Ok(())
            })
            .unwrap();
    }
}
