//! Fake full-text index.

use super::{Probe, lock, probe_api};
use crate::{IndexDoc, MessageId, PortResult, SearchIndex, SearchQuery, Term};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Lowercase and strip diacritics (Polish and basic Latin accents).
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            'ą' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => out.push('a'),
            'ć' | 'ç' | 'č' => out.push('c'),
            'ę' | 'è' | 'é' | 'ê' | 'ë' | 'ě' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' => out.push('i'),
            'ł' => out.push('l'),
            'ń' | 'ñ' | 'ň' => out.push('n'),
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' => out.push('o'),
            'ś' | 'š' => out.push('s'),
            'ù' | 'ú' | 'û' | 'ü' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            other => out.push(other),
        }
    }
    out
}

fn tokens(folded: &str) -> Vec<&str> {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

/// A word matches when each of its tokens is a prefix of some token of the field;
/// a phrase matches as a folded substring.
fn term_matches(term: &Term, field: &str) -> bool {
    let field = fold(field);
    match term {
        Term::Phrase(p) => field.contains(&fold(p)),
        Term::Word(w) => {
            let w = fold(w);
            let field_tokens = tokens(&field);
            tokens(&w)
                .iter()
                .all(|t| field_tokens.iter().any(|f| f.starts_with(t)))
        }
    }
}

fn all_match(terms: &[Term], fields: &[&str]) -> bool {
    terms
        .iter()
        .all(|t| fields.iter().any(|f| term_matches(t, f)))
}

fn doc_matches(doc: &IndexDoc, q: &SearchQuery) -> bool {
    all_match(
        &q.terms,
        &[
            &doc.from,
            &doc.to,
            &doc.subject,
            &doc.body,
            &doc.attachment_names,
        ],
    ) && all_match(&q.from, &[&doc.from])
        && all_match(&q.to, &[&doc.to])
        && all_match(&q.subject, &[&doc.subject])
        && (!q.has_attachment || doc.has_attachments)
        && q.after.is_none_or(|t| doc.date >= t)
        && q.before.is_none_or(|t| doc.date < t)
}

/// In-memory [`SearchIndex`] with case- and diacritic-insensitive prefix matching.
///
/// Free terms may match `from`, `to`, `subject`, `body` or attachment names; `from:`,
/// `to:` and `subject:` terms match their own field. A `Word` matches when every token of
/// it is a prefix of some token of the field; a `Phrase` matches as a substring. Results are
/// newest first (date, then UID descending), without BM25 ranking.
#[derive(Debug, Clone, Default)]
pub struct FakeSearchIndex {
    docs: Arc<Mutex<BTreeMap<MessageId, IndexDoc>>>,
    probe: Probe,
}

impl FakeSearchIndex {
    /// An empty index.
    pub fn new() -> Self {
        Self::default()
    }
    /// Number of indexed documents.
    pub fn len(&self) -> usize {
        lock(&self.docs).len()
    }
    /// True when no document is indexed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// True when `id` is indexed (bypasses failure injection).
    pub fn contains(&self, id: &MessageId) -> bool {
        lock(&self.docs).contains_key(id)
    }
    probe_api!();
}

impl SearchIndex for FakeSearchIndex {
    fn index(&self, doc: &IndexDoc) -> PortResult<()> {
        self.probe.enter("index")?;
        lock(&self.docs).insert(doc.id.clone(), doc.clone());
        Ok(())
    }

    fn remove(&self, id: &MessageId) -> PortResult<()> {
        self.probe.enter("remove")?;
        lock(&self.docs).remove(id);
        Ok(())
    }

    fn search(&self, query: &SearchQuery, limit: u32) -> PortResult<Vec<MessageId>> {
        self.probe.enter("search")?;
        let docs = lock(&self.docs);
        let mut hits: Vec<&IndexDoc> = docs.values().filter(|d| doc_matches(d, query)).collect();
        hits.sort_by(|a, b| {
            b.date
                .cmp(&a.date)
                .then(b.id.uid.cmp(&a.id.uid))
                .then(a.id.cmp(&b.id))
        });
        Ok(hits
            .into_iter()
            .take(limit as usize)
            .map(|d| d.id.clone())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, PortError, Timestamp, parse_query};

    fn doc(uid: u32, from: &str, subject: &str, body: &str, date: i64, att: bool) -> IndexDoc {
        IndexDoc {
            id: MessageId::new(AccountId::new("a"), "INBOX", 1, uid),
            from: from.into(),
            to: "Zofia Wójcik <zofia@example.pl>".into(),
            subject: subject.into(),
            body: body.into(),
            attachment_names: if att {
                "faktura.pdf".into()
            } else {
                String::new()
            },
            date: Timestamp::from_secs(date),
            has_attachments: att,
        }
    }

    fn uids(ix: &FakeSearchIndex, q: &SearchQuery, limit: u32) -> Vec<u32> {
        ix.search(q, limit)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect()
    }

    fn q(terms: &[Term]) -> SearchQuery {
        SearchQuery {
            terms: terms.to_vec(),
            ..SearchQuery::default()
        }
    }

    fn word(w: &str) -> Term {
        Term::Word(w.into())
    }

    fn sample() -> FakeSearchIndex {
        let ix = FakeSearchIndex::new();
        ix.index(&doc(
            1,
            "Łukasz Żółć <l@x.pl>",
            "Zażółć gęślą jaźń",
            "Zażółcenie",
            100,
            false,
        ))
        .unwrap();
        ix.index(&doc(
            2,
            "Anna <anna@x.pl>",
            "Invoice March",
            "Résumé attached, café",
            200,
            true,
        ))
        .unwrap();
        ix.index(&doc(
            3,
            "Bob <bob@x.pl>",
            "Hello",
            "plain body about invoices",
            300,
            false,
        ))
        .unwrap();
        ix
    }

    #[test]
    fn fold_handles_diacritics() {
        assert_eq!(fold("ĄĆĘŁŃÓŚŹŻ ąćęłńóśźż"), "acelnoszz acelnoszz");
        assert_eq!(
            fold("Café Ünï ñ Straße Æon Œuvre ý ž"),
            "cafe uni n strasse aeon oeuvre y z"
        );
        assert_eq!(
            fold("ç č ě ň š à á â ã ä å è é ê ë ì í î ï ò ô õ ö ø ù ú û ü ÿ"),
            "c c e n s a a a a a a e e e e i i i i o o o o o u u u u y"
        );
    }

    #[test]
    fn words_prefix_and_diacritics() {
        let ix = sample();
        assert_eq!(uids(&ix, &q(&[word("zazolc")]), 10), [1]);
        assert_eq!(uids(&ix, &q(&[word("ZAŻÓŁĆ")]), 10), [1]);
        assert_eq!(uids(&ix, &q(&[word("invoice")]), 10), [3, 2]);
        assert_eq!(uids(&ix, &q(&[word("resume"), word("cafe")]), 10), [2]);
        assert_eq!(uids(&ix, &q(&[word("wojcik")]), 10), [3, 2, 1]);
        assert_eq!(uids(&ix, &q(&[word("faktura")]), 10), [2]);
        assert!(uids(&ix, &q(&[word("nomatch")]), 10).is_empty());
        assert_eq!(uids(&ix, &q(&[word("anna@x.pl")]), 10), [2]);
        assert_eq!(uids(&ix, &q(&[word("--")]), 10), [3, 2, 1]);
    }

    #[test]
    fn phrases_are_substrings() {
        let ix = sample();
        assert_eq!(uids(&ix, &q(&[Term::Phrase("gęślą JAŹŃ".into())]), 10), [1]);
        assert_eq!(
            uids(&ix, &q(&[Term::Phrase("invoice mar".into())]), 10),
            [2]
        );
        assert!(uids(&ix, &q(&[Term::Phrase("march invoice".into())]), 10).is_empty());
    }

    #[test]
    fn field_filters() {
        let ix = sample();
        let mut query = SearchQuery {
            from: vec![word("anna")],
            ..SearchQuery::default()
        };
        assert_eq!(uids(&ix, &query, 10), [2]);
        query = SearchQuery {
            subject: vec![word("hell")],
            ..SearchQuery::default()
        };
        assert_eq!(uids(&ix, &query, 10), [3]);
        query = SearchQuery {
            to: vec![word("zofia")],
            ..SearchQuery::default()
        };
        assert_eq!(uids(&ix, &query, 10).len(), 3);
        query = SearchQuery {
            subject: vec![word("anna")],
            ..SearchQuery::default()
        };
        assert!(uids(&ix, &query, 10).is_empty());
        query = SearchQuery {
            has_attachment: true,
            ..SearchQuery::default()
        };
        assert_eq!(uids(&ix, &query, 10), [2]);
    }

    #[test]
    fn date_bounds_and_limit() {
        let ix = sample();
        let query = SearchQuery {
            after: Some(Timestamp::from_secs(100)),
            before: Some(Timestamp::from_secs(300)),
            ..SearchQuery::default()
        };
        assert_eq!(uids(&ix, &query, 10), [2, 1]);
        assert_eq!(uids(&ix, &SearchQuery::default(), 2), [3, 2]);
        assert!(uids(&ix, &SearchQuery::default(), 0).is_empty());
    }

    #[test]
    fn ties_break_by_uid_descending() {
        let ix = FakeSearchIndex::new();
        ix.index(&doc(1, "a", "s", "b", 50, false)).unwrap();
        ix.index(&doc(2, "a", "s", "b", 50, false)).unwrap();
        assert_eq!(uids(&ix, &SearchQuery::default(), 10), [2, 1]);
    }

    #[test]
    fn works_with_parsed_query() {
        let ix = sample();
        assert_eq!(
            uids(&ix, &parse_query("from:anna has:attachment invoice"), 10),
            [2]
        );
    }

    #[test]
    fn index_replace_remove_and_failures() {
        let ix = sample();
        assert_eq!(ix.len(), 3);
        ix.index(&doc(3, "Bob", "Replaced", "x", 300, false))
            .unwrap();
        assert_eq!(ix.len(), 3);
        assert!(uids(&ix, &q(&[word("hello")]), 10).is_empty());
        let id = doc(3, "", "", "", 0, false).id;
        assert!(ix.contains(&id));
        ix.remove(&id).unwrap();
        ix.remove(&id).unwrap();
        assert!(!ix.contains(&id));
        ix.fail_next(PortError::Storage("corrupt".into()));
        assert!(ix.search(&SearchQuery::default(), 1).is_err());
        ix.fail_always(PortError::Storage("corrupt".into()));
        assert!(ix.index(&doc(9, "", "", "", 0, false)).is_err());
        assert!(ix.remove(&id).is_err());
        ix.clear_failures();
        ix.set_offline(true);
        assert!(ix.search(&SearchQuery::default(), 1).is_err());
        ix.set_offline(false);
        assert_eq!(ix.calls().len(), 7);
        ix.clear_calls();
        assert!(!ix.is_empty());
    }
}
