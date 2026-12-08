//! Parsed search queries (DESIGN.md §2.4). The parser itself is in [`parse_query`](crate::query::parse_query).

use crate::Timestamp;

/// A parsed search query. All filters are combined with AND.
///
/// Produced by [`parse_query`](crate::query::parse_query); executed by `SearchIndex` implementations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    /// Free-text terms; each must match somewhere (from, to, subject, body, attachment names).
    pub terms: Vec<Term>,
    /// `from:` terms.
    pub from: Vec<Term>,
    /// `to:` terms.
    pub to: Vec<Term>,
    /// `subject:` terms.
    pub subject: Vec<Term>,
    /// `has:attachment` was given.
    pub has_attachment: bool,
    /// `after:` — messages dated at or after this instant (start of day, UTC).
    pub after: Option<Timestamp>,
    /// `before:` — messages dated strictly before this instant (start of day, UTC).
    pub before: Option<Timestamp>,
}

/// One search term: a word or a quoted phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// A single word (prefix matching is the index's business).
    Word(String),
    /// A quoted phrase.
    Phrase(String),
}

impl SearchQuery {
    /// True when the query has no terms and no filters.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
