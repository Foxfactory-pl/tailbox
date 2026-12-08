//! Search view-model: the debounce of the search box, the result list and match highlighting.
//!
//! Everything here is pure. The debounce works on timestamps handed in by the caller (the
//! widget passes the app clock), so tests drive it with plain numbers.

use super::EmptyKind;
use super::format::TimeCtx;
use super::list::{ListVm, RowVm, row};
use crate::Snapshot;
use std::collections::HashMap;
use tailbox_core::state::SearchState;
use tailbox_core::{MessageSummary, SearchQuery, Term, Timestamp};

/// Quiet time after the last keystroke before a search starts (DESIGN.md §7, M6).
pub const DEBOUNCE_MS: i64 = 80;

/// Delays the search while the user is typing.
///
/// Feed every change of the search box to [`input`](Self::input) and call
/// [`poll`](Self::poll) from a timer scheduled for [`due_in_ms`](Self::due_in_ms). Clearing
/// the box is never delayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Debouncer {
    delay_ms: i64,
    /// Text waiting for its quiet time, and when it is due.
    pending: Option<(String, Timestamp)>,
    /// Text last handed out.
    emitted: String,
}

impl Default for Debouncer {
    fn default() -> Self {
        Self::new(DEBOUNCE_MS)
    }
}

impl Debouncer {
    /// A debouncer that waits `delay_ms` after the last change.
    pub const fn new(delay_ms: i64) -> Self {
        Self {
            delay_ms,
            pending: None,
            emitted: String::new(),
        }
    }

    /// The search box now holds `text`. Returns the text to search for right away (an empty
    /// string clears at once); otherwise the search is armed and comes from [`poll`](Self::poll).
    pub fn input(&mut self, text: &str, now: Timestamp) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            self.pending = None;
            return self.take_if_new(String::new());
        }
        if text == self.emitted {
            self.pending = None;
            return None;
        }
        self.pending = Some((text.to_owned(), now.plus_millis(self.delay_ms)));
        None
    }

    /// The text whose quiet time has passed at `now`, once.
    pub fn poll(&mut self, now: Timestamp) -> Option<String> {
        let (_, due) = self.pending.as_ref()?;
        if now < *due {
            return None;
        }
        let (text, _) = self.pending.take()?;
        self.take_if_new(text)
    }

    /// Milliseconds until [`poll`](Self::poll) will yield, if something is pending.
    pub fn due_in_ms(&self, now: Timestamp) -> Option<u64> {
        let (_, due) = self.pending.as_ref()?;
        Some(u64::try_from(due.as_millis() - now.as_millis()).unwrap_or(0))
    }

    /// Forget pending input and the last emitted text (Escape, or the box was closed).
    pub fn reset(&mut self) {
        self.pending = None;
        self.emitted.clear();
    }

    fn take_if_new(&mut self, text: String) -> Option<String> {
        if text == self.emitted {
            return None;
        }
        self.emitted.clone_from(&text);
        Some(text)
    }
}

/// True while the list shows search results instead of a folder.
pub fn search_active(snap: &Snapshot) -> bool {
    snap.app.search.state != SearchState::Idle
}

/// The messages the list shows, top to bottom: search hits during a search, else the folder.
pub fn visible_items(snap: &Snapshot) -> Vec<&MessageSummary> {
    if search_active(snap) {
        let by_id: HashMap<_, _> = snap
            .app
            .search
            .summaries
            .iter()
            .map(|m| (&m.id, m))
            .collect();
        snap.app
            .search
            .results
            .iter()
            .filter_map(|id| by_id.get(id).copied())
            .collect()
    } else {
        snap.app
            .current_list()
            .map(|l| l.items.iter().collect())
            .unwrap_or_default()
    }
}

/// The words and phrases to highlight, lower-cased. Filters other than text are ignored.
pub fn highlight_terms(q: &SearchQuery) -> Vec<String> {
    q.terms
        .iter()
        .chain(&q.from)
        .chain(&q.to)
        .chain(&q.subject)
        .map(|t| match t {
            Term::Word(w) | Term::Phrase(w) => w.to_lowercase(),
        })
        .filter(|t| !t.is_empty())
        .collect()
}

/// Markup around a match: a translucent marker, readable in light and dark themes and on
/// bold (unread) text.
const OPEN: &str = "<span background=\"#f5c211\" bgalpha=\"45%\">";
const CLOSE: &str = "</span>";

fn escape(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        c => out.push(c),
    }
}

/// `text` as Pango markup with every case-insensitive occurrence of a term highlighted. `None`
/// when nothing matches (the caller then shows plain text).
///
/// ```
/// use tailbox::vm::search::highlight_markup;
/// let m = highlight_markup("Invoice <March>", &["invoice".to_owned()]);
/// assert_eq!(m.as_deref(), Some("<span background=\"#f5c211\" bgalpha=\"45%\">Invoice</span> &lt;March&gt;"));
/// ```
pub fn highlight_markup(text: &str, terms: &[String]) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let mut marked = vec![false; chars.len()];
    let mut any = false;
    for term in terms {
        let needle: Vec<char> = term.chars().collect();
        if needle.is_empty() || needle.len() > lower.len() {
            continue;
        }
        for start in 0..=(lower.len() - needle.len()) {
            if lower[start..start + needle.len()] == needle[..] {
                marked[start..start + needle.len()].fill(true);
                any = true;
            }
        }
    }
    if !any {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut open = false;
    for (c, &m) in chars.iter().zip(&marked) {
        if m != open {
            out.push_str(if m { OPEN } else { CLOSE });
            open = m;
        }
        escape(&mut out, *c);
    }
    if open {
        out.push_str(CLOSE);
    }
    Some(out)
}

/// The list pane while a search is active.
pub fn search_list(snap: &Snapshot, ctx: TimeCtx) -> ListVm {
    let terms = highlight_terms(&snap.app.search.query);
    let multi_account = snap.app.accounts.len() > 1;
    let rows: Vec<RowVm> = visible_items(snap)
        .into_iter()
        .map(|m| {
            let mut r = row(snap, m, ctx, false);
            r.subject_markup = highlight_markup(&r.subject, &terms);
            r.preview_markup = highlight_markup(&r.preview, &terms);
            r.stripe = multi_account
                .then(|| {
                    snap.app
                        .accounts
                        .iter()
                        .position(|a| a.id == m.id.account)
                        .map(super::colors::account_color_index)
                })
                .flatten();
            r
        })
        .collect();
    let state = &snap.app.search.state;
    let searching = *state == SearchState::Searching;
    let empty = match state {
        SearchState::Failed(_) => Some(EmptyKind::SearchFailed),
        SearchState::Done if rows.is_empty() => Some(EmptyKind::NoResults),
        _ => None,
    };
    let subtitle = match (state, rows.len()) {
        (SearchState::Done, 1) => "1 result".to_owned(),
        (SearchState::Done, n) => format!("{n} results"),
        _ => String::new(),
    };
    ListVm {
        title: "Search".into(),
        subtitle,
        rows,
        empty,
        loading: searching,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{account, summary};
    use crate::vm::{list_vm, neighbour};
    use tailbox_core::{AccountId, Action, reduce};

    const NOW: i64 = 1_800_000_000;

    /// Expected markup written with `<b>` for readability.
    fn b(s: &str) -> String {
        s.replace("<b>", OPEN).replace("</b>", CLOSE)
    }

    fn t(ms: i64) -> Timestamp {
        Timestamp::from_millis(1_000_000 + ms)
    }

    // ---- debounce -------------------------------------------------------------------------

    #[test]
    fn typing_fires_once_after_the_quiet_time() {
        let mut d = Debouncer::default();
        assert_eq!(d.input("h", t(0)), None);
        assert_eq!(d.input("he", t(30)), None);
        assert_eq!(d.input("hello", t(60)), None);
        // 79 ms after the last key: still waiting
        assert_eq!(d.poll(t(139)), None);
        assert_eq!(d.due_in_ms(t(100)), Some(40));
        assert_eq!(d.poll(t(140)), Some("hello".into()));
        // fires once
        assert_eq!(d.poll(t(500)), None);
        assert_eq!(d.due_in_ms(t(500)), None);
    }

    #[test]
    fn due_in_never_underflows() {
        let mut d = Debouncer::new(10);
        d.input("x", t(0));
        assert_eq!(d.due_in_ms(t(50)), Some(0));
    }

    #[test]
    fn clearing_is_immediate_and_cancels_pending() {
        let mut d = Debouncer::default();
        d.input("abc", t(0));
        assert_eq!(d.poll(t(80)), Some("abc".into()));
        d.input("abcd", t(100));
        assert_eq!(d.input("   ", t(110)), Some(String::new()));
        assert_eq!(d.poll(t(1000)), None);
        // already clear: nothing to emit
        assert_eq!(d.input("", t(1100)), None);
    }

    #[test]
    fn retyping_the_emitted_text_cancels_the_pending_change() {
        let mut d = Debouncer::default();
        d.input("abc", t(0));
        assert_eq!(d.poll(t(80)), Some("abc".into()));
        d.input("abcd", t(100));
        assert_eq!(d.input("abc ", t(120)), None);
        assert_eq!(d.poll(t(1000)), None);
    }

    #[test]
    fn whitespace_is_trimmed_and_reset_forgets() {
        let mut d = Debouncer::default();
        d.input("  a  ", t(0));
        assert_eq!(d.poll(t(80)), Some("a".into()));
        d.reset();
        d.input("a", t(100));
        assert_eq!(d.poll(t(180)), Some("a".into()));
        d.input("b", t(200));
        d.reset();
        assert_eq!(d.poll(t(1000)), None);
    }

    // ---- highlighting ---------------------------------------------------------------------

    fn terms(q: &str) -> Vec<String> {
        highlight_terms(&tailbox_core::parse_query(q))
    }

    #[test]
    fn terms_come_from_every_text_filter() {
        assert_eq!(
            terms(r#"Foo from:Ann to:bob subject:"Big Deal" has:attachment after:2024-01-01"#),
            vec!["foo", "ann", "bob", "big deal"]
        );
        assert!(terms("has:attachment").is_empty());
    }

    #[test]
    fn highlight_is_case_insensitive_and_escapes() {
        let t = |s: &str| vec![s.to_owned()];
        assert_eq!(
            highlight_markup("Invoice <March> & invoices", &t("invoice")).as_deref(),
            Some(b("<b>Invoice</b> &lt;March&gt; &amp; <b>invoice</b>s").as_str())
        );
        assert_eq!(highlight_markup("none", &t("x")), None);
        assert_eq!(highlight_markup("none", &[]), None);
        assert_eq!(highlight_markup("none", &t("")), None);
        assert_eq!(highlight_markup("ab", &t("abc")), None);
        assert_eq!(
            highlight_markup("it's \"q\"", &t("it")).as_deref(),
            Some(b("<b>it</b>&#39;s &quot;q&quot;").as_str())
        );
    }

    #[test]
    fn overlapping_terms_merge_and_polish_letters_match() {
        let t = vec!["abc".to_owned(), "bcd".to_owned()];
        assert_eq!(
            highlight_markup("xabcdx", &t).as_deref(),
            Some(b("x<b>abcd</b>x").as_str())
        );
        assert_eq!(
            highlight_markup("ŁÓDŹ", &["łódź".to_owned()]).as_deref(),
            Some(b("<b>ŁÓDŹ</b>").as_str())
        );
        // a match at the start opens the tag first
        assert_eq!(
            highlight_markup("end", &["en".to_owned()]).as_deref(),
            Some(b("<b>en</b>d").as_str())
        );
        // a match at the very end closes the tag
        assert_eq!(
            highlight_markup("fox", &["ox".to_owned()]).as_deref(),
            Some(b("f<b>ox</b>").as_str())
        );
    }

    // ---- list -----------------------------------------------------------------------------

    fn snap() -> Snapshot {
        let mut s = Snapshot::default();
        reduce(
            &mut s.app,
            Action::AccountsLoaded(vec![account("a", "Work"), account("b", "Home")]),
        );
        reduce(
            &mut s.app,
            Action::HeadersSynced {
                account: AccountId::new("a"),
                mailbox: "INBOX".into(),
                messages: vec![summary("a", 9, NOW - 60, "Folder row")],
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        );
        s
    }

    fn searched(s: &mut Snapshot, text: &str, hits: &[(&str, u32, &str)]) {
        reduce(&mut s.app, Action::Search(text.into()));
        reduce(
            &mut s.app,
            Action::SearchResults {
                text: text.into(),
                ids: hits
                    .iter()
                    .map(|(a, u, _)| summary(a, *u, 0, "").id)
                    .collect(),
            },
        );
        reduce(
            &mut s.app,
            Action::SearchSummaries {
                text: text.into(),
                messages: hits
                    .iter()
                    .rev()
                    .map(|(a, u, subj)| summary(a, *u, NOW - 10, subj))
                    .collect(),
            },
        );
    }

    #[test]
    fn idle_search_shows_the_folder() {
        let s = snap();
        assert!(!search_active(&s));
        assert_eq!(
            list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW))).title,
            "Unified Inbox"
        );
        assert_eq!(visible_items(&s).len(), 1);
    }

    #[test]
    fn results_are_ordered_by_rank_highlighted_and_striped() {
        let mut s = snap();
        searched(
            &mut s,
            "report",
            &[("b", 2, "Annual Report"), ("a", 5, "other")],
        );
        let vm = list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)));
        assert_eq!(vm.title, "Search");
        assert_eq!(vm.subtitle, "2 results");
        assert!(!vm.loading);
        assert_eq!(vm.empty, None);
        assert_eq!(vm.rows[0].subject, "Annual Report");
        assert_eq!(
            vm.rows[0].subject_markup.as_deref(),
            Some(b("Annual <b>Report</b>").as_str())
        );
        assert_eq!(vm.rows[1].subject_markup, None);
        assert_eq!(vm.rows[0].stripe, Some(1));
        assert_eq!(vm.rows[1].stripe, Some(0));
    }

    #[test]
    fn single_result_and_single_account() {
        let mut s = snap();
        s.app.accounts.truncate(1);
        searched(&mut s, "x", &[("a", 5, "x marks")]);
        let vm = list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)));
        assert_eq!(vm.subtitle, "1 result");
        assert_eq!(vm.rows[0].stripe, None);
    }

    #[test]
    fn hits_without_summaries_are_skipped_until_they_arrive() {
        let mut s = snap();
        reduce(&mut s.app, Action::Search("q".into()));
        let vm = list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)));
        assert!(vm.loading);
        assert!(vm.rows.is_empty());
        assert_eq!(vm.empty, None);
        reduce(
            &mut s.app,
            Action::SearchResults {
                text: "q".into(),
                ids: vec![summary("a", 1, 0, "").id],
            },
        );
        assert!(
            list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)))
                .rows
                .is_empty()
        );
    }

    #[test]
    fn no_results_and_failure_pages() {
        let mut s = snap();
        searched(&mut s, "zzz", &[]);
        let vm = list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)));
        assert_eq!(vm.empty, Some(EmptyKind::NoResults));
        assert_eq!(vm.subtitle, "0 results");
        reduce(&mut s.app, Action::Search("boom".into()));
        reduce(
            &mut s.app,
            Action::SearchFailed {
                text: "boom".into(),
                error: "x".into(),
            },
        );
        let vm = list_vm(&s, TimeCtx::utc(Timestamp::from_secs(NOW)));
        assert_eq!(vm.empty, Some(EmptyKind::SearchFailed));
        assert_eq!(vm.subtitle, "");
    }

    #[test]
    fn arrow_keys_walk_the_results() {
        let mut s = snap();
        searched(&mut s, "r", &[("b", 2, "one"), ("a", 5, "two")]);
        let first = neighbour(&s, 1).unwrap();
        assert_eq!(first.uid, 2);
        reduce(&mut s.app, Action::SelectMessage(Some(first)));
        assert_eq!(neighbour(&s, 1).unwrap().uid, 5);
    }
}
