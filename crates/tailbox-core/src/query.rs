//! Search query parser. (stub: implemented by the query task)
use crate::search::SearchQuery;

/// Parse user search input into a [`SearchQuery`]. Never fails.
pub fn parse_query(_input: &str) -> SearchQuery {
    SearchQuery::default()
}
