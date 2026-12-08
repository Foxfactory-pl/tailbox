//! Detection of quoted replies and signatures for the reader's collapse/dim UI.

/// One run of lines of a plain-text body.
///
/// ```
/// use tailbox_mime::quote::{split_quotes, Block};
/// let blocks = split_quotes("Thanks!\n\nOn Mon, Ann wrote:\n> hi\n\n-- \nBob");
/// assert_eq!(blocks[0], Block::Text("Thanks!".into()));
/// assert!(matches!(&blocks[1], Block::Quoted { depth: 1, .. }));
/// assert_eq!(blocks[2], Block::Signature("-- \nBob".into()));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// The author's own text.
    Text(String),
    /// Quoted text. `text` has the `>` markers removed and starts with the attribution line
    /// (`On ... wrote:`) when there is one. `depth` is the number of `>` markers (1 or more).
    Quoted {
        /// Nesting level, `1` for `> text`, `2` for `> > text`.
        depth: usize,
        /// The lines without quote markers, joined with `\n`.
        text: String,
    },
    /// The signature, starting with the `-- ` delimiter line and running to the end.
    Signature(String),
}

impl Block {
    /// The text of the block whatever its kind.
    ///
    /// ```
    /// assert_eq!(tailbox_mime::quote::Block::Text("a".into()).text(), "a");
    /// ```
    pub fn text(&self) -> &str {
        match self {
            Self::Text(t) | Self::Signature(t) | Self::Quoted { text: t, .. } => t,
        }
    }
}

/// Bare `--` counts as signature delimiter only when this few lines (or fewer) follow it.
const BARE_DELIMITER_MAX_LINES: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Blank,
    Quoted(usize),
}

/// Split a plain-text body into text, quoted and signature blocks.
///
/// - Lines starting with `>` are quoted; the depth is the number of `>` markers. Consecutive
///   lines of the same depth form one block; blank lines between quoted lines belong to the
///   quote.
/// - An attribution line (`On ... wrote:`, `W dniu ... napisał(a):`, also when wrapped over two
///   lines) directly before a quote (blank lines allowed in between) belongs to that quoted
///   block.
/// - The first unquoted `-- ` line starts the signature, which runs to the end. A bare `--` is
///   accepted when 12 or fewer lines follow.
///
/// Leading and trailing blank lines of each block are removed; empty blocks are dropped.
///
/// ```
/// use tailbox_mime::quote::{split_quotes, Block};
/// let blocks = split_quotes("W dniu pon., 1 sty 2024 Ann napisał(a):\n> a\n>> b\nreply");
/// assert_eq!(blocks.len(), 3);
/// assert_eq!(blocks[0].text(), "W dniu pon., 1 sty 2024 Ann napisał(a):\na");
/// assert!(matches!(&blocks[1], Block::Quoted { depth: 2, .. }));
/// assert_eq!(blocks[2], Block::Text("reply".into()));
/// ```
pub fn split_quotes(text: &str) -> Vec<Block> {
    let normalized = text.replace("\r\n", "\n");
    let all: Vec<&str> = normalized.split('\n').collect();
    let sig_at = find_signature(&all);
    let body = &all[..sig_at.unwrap_or(all.len())];

    let mut kinds: Vec<(Kind, &str)> = body.iter().map(|l| classify(l)).collect();
    absorb_blank_lines(&mut kinds);
    absorb_attributions(&mut kinds);

    let mut blocks = Vec::new();
    let mut i = 0;
    while i < kinds.len() {
        let kind = kinds[i].0;
        let mut j = i;
        while j < kinds.len() && same_run(kind, kinds[j].0) {
            j += 1;
        }
        let joined = trim_blank_lines(
            &kinds[i..j]
                .iter()
                .map(|(_, l)| *l)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if !joined.is_empty() {
            blocks.push(match kind {
                Kind::Quoted(depth) => Block::Quoted {
                    depth,
                    text: joined,
                },
                Kind::Text | Kind::Blank => Block::Text(joined),
            });
        }
        i = j;
    }
    if let Some(at) = sig_at {
        let sig = trim_trailing_blank(&all[at..].join("\n"));
        blocks.push(Block::Signature(sig));
    }
    blocks
}

fn same_run(a: Kind, b: Kind) -> bool {
    matches!((a, b), (Kind::Text | Kind::Blank, Kind::Text | Kind::Blank)) || a == b
}

fn trim_blank_lines(s: &str) -> String {
    s.trim_matches(|c| c == '\n' || c == '\r')
        .trim_end()
        .to_owned()
}

fn trim_trailing_blank(s: &str) -> String {
    s.trim_end_matches(['\n', '\r']).to_owned()
}

fn find_signature(lines: &[&str]) -> Option<usize> {
    lines.iter().enumerate().find_map(|(i, l)| {
        let remaining = lines.len() - i - 1;
        (*l == "-- " || (l.trim_end() == "--" && remaining <= BARE_DELIMITER_MAX_LINES))
            .then_some(i)
    })
}

fn classify(line: &str) -> (Kind, &str) {
    let trimmed = line.trim_start();
    let depth = quote_depth_of(trimmed);
    if depth == 0 {
        return (
            if line.trim().is_empty() {
                Kind::Blank
            } else {
                Kind::Text
            },
            line,
        );
    }
    // strip markers (with optional single spaces between them) and one space after the last
    let mut rest = trimmed;
    let mut seen = 0;
    while seen < depth {
        rest = rest.strip_prefix('>').unwrap_or(rest);
        seen += 1;
        if seen < depth {
            rest = rest.trim_start_matches(' ');
        }
    }
    (Kind::Quoted(depth), rest.strip_prefix(' ').unwrap_or(rest))
}

/// Number of `>` markers at the start of `line`, allowing spaces between them (`> > x`).
fn quote_depth_of(line: &str) -> usize {
    let mut depth = 0;
    for c in line.chars() {
        match c {
            '>' => depth += 1,
            ' ' if depth > 0 => {}
            _ => break,
        }
    }
    depth
}

/// A blank line between two quoted lines is part of the quote.
fn absorb_blank_lines(kinds: &mut [(Kind, &str)]) {
    let mut i = 0;
    while i < kinds.len() {
        if kinds[i].0 == Kind::Blank {
            let start = i;
            while i < kinds.len() && kinds[i].0 == Kind::Blank {
                i += 1;
            }
            if start > 0 && i < kinds.len() {
                if let (Kind::Quoted(a), Kind::Quoted(b)) = (kinds[start - 1].0, kinds[i].0) {
                    if a == b {
                        for k in &mut kinds[start..i] {
                            k.0 = Kind::Quoted(a);
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
}

/// An attribution line right before a quote joins the quoted block.
fn absorb_attributions(kinds: &mut [(Kind, &str)]) {
    for i in 0..kinds.len() {
        if kinds[i].0 != Kind::Text {
            continue;
        }
        let wrapped = i + 1 < kinds.len()
            && kinds[i + 1].0 == Kind::Text
            && is_wrapped_attribution(kinds[i].1, kinds[i + 1].1);
        let last = if wrapped { i + 1 } else { i };
        if !wrapped && !is_attribution(kinds[i].1) {
            continue;
        }
        let mut next = last + 1;
        while next < kinds.len() && kinds[next].0 == Kind::Blank {
            next += 1;
        }
        if let Some((Kind::Quoted(depth), _)) = kinds.get(next).copied() {
            for k in &mut kinds[i..next] {
                k.0 = Kind::Quoted(depth);
            }
        }
    }
}

const MAX_ATTRIBUTION_LEN: usize = 300;

fn is_attribution(line: &str) -> bool {
    let l = line.trim();
    if l.len() > MAX_ATTRIBUTION_LEN {
        return false;
    }
    let lower = l.to_lowercase();
    ((lower.starts_with("on ") || lower.starts_with("le ") || lower.starts_with("am "))
        && (lower.ends_with("wrote:")
            || lower.ends_with("a écrit :")
            || lower.ends_with("schrieb:")))
        || ((lower.starts_with("w dniu ") || lower.starts_with("dnia ")) && is_polish_wrote(&lower))
}

fn is_polish_wrote(lower: &str) -> bool {
    [
        "napisał(a):",
        "napisał:",
        "napisała:",
        "napisał(a) :",
        "pisze:",
    ]
    .iter()
    .any(|s| lower.ends_with(s))
}

/// `On Mon, 1 Jan 2024 at 10:00, Ann <ann@example.com>` followed by a line `wrote:`.
fn is_wrapped_attribution(first: &str, second: &str) -> bool {
    let f = first.trim().to_lowercase();
    let s = second.trim().to_lowercase();
    (f.starts_with("on ") || f.starts_with("w dniu "))
        && f.len() <= MAX_ATTRIBUTION_LEN
        && !f.ends_with(':')
        && (s == "wrote:" || s == "napisał(a):" || s == "napisał:" || s == "napisała:")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Block {
        Block::Text(s.into())
    }
    fn q(depth: usize, s: &str) -> Block {
        Block::Quoted {
            depth,
            text: s.into(),
        }
    }

    #[test]
    fn plain_text_only() {
        assert_eq!(split_quotes("hello\nworld"), vec![t("hello\nworld")]);
        assert_eq!(split_quotes(""), Vec::<Block>::new());
    }

    #[test]
    fn bottom_posting() {
        let b = split_quotes(
            "On Mon, 1 Jan 2024, Ann <a@example.com> wrote:\n> q1\n> q2\n\nMy answer\n",
        );
        assert_eq!(
            b,
            vec![
                q(1, "On Mon, 1 Jan 2024, Ann <a@example.com> wrote:\nq1\nq2"),
                t("My answer")
            ]
        );
    }

    #[test]
    fn top_posting() {
        let b = split_quotes("Answer first\n\nOn Mon, Ann wrote:\n> orig\n");
        assert_eq!(b, vec![t("Answer first"), q(1, "On Mon, Ann wrote:\norig")]);
    }

    #[test]
    fn nested_depths_split_blocks() {
        let b = split_quotes("> a\n>> b\n>> c\n> d\n> > e\n>>>f");
        assert_eq!(
            b,
            vec![q(1, "a"), q(2, "b\nc"), q(1, "d"), q(2, "e"), q(3, "f")]
        );
    }

    #[test]
    fn blank_line_between_quoted_lines_is_absorbed() {
        assert_eq!(split_quotes("> a\n\n> b"), vec![q(1, "a\n\nb")]);
        assert_eq!(split_quotes("> a\n\n>> b"), vec![q(1, "a"), q(2, "b")]);
    }

    #[test]
    fn polish_attribution() {
        let b = split_quotes(
            "W dniu 1 sty 2024 o 10:00 Jan Kowalski <jan@example.com> napisał(a):\n> cześć",
        );
        assert_eq!(b.len(), 1);
        assert!(matches!(&b[0], Block::Quoted { depth: 1, text } if text.ends_with("cześć")));
        let b = split_quotes("Dnia pon, 1 sty 2024 Jan napisał:\n\n> cześć");
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn wrapped_attribution() {
        let b = split_quotes("On Mon, 1 Jan 2024 at 10:00, Ann <a@example.com>\nwrote:\n> hi");
        assert_eq!(
            b,
            vec![q(
                1,
                "On Mon, 1 Jan 2024 at 10:00, Ann <a@example.com>\nwrote:\nhi"
            )]
        );
    }

    #[test]
    fn attribution_without_quote_stays_text() {
        assert_eq!(
            split_quotes("On Monday Ann wrote:\nnothing quoted"),
            vec![t("On Monday Ann wrote:\nnothing quoted")]
        );
        assert_eq!(
            split_quotes("On Mon, 1 Jan Ann\nwrote:\nnothing"),
            vec![t("On Mon, 1 Jan Ann\nwrote:\nnothing")]
        );
    }

    #[test]
    fn signature_delimiter() {
        let b = split_quotes("body\n-- \nBob\nCEO\n");
        assert_eq!(b, vec![t("body"), Block::Signature("-- \nBob\nCEO".into())]);
    }

    #[test]
    fn bare_dashes_need_a_short_tail() {
        let b = split_quotes("body\n--\nBob");
        assert_eq!(b, vec![t("body"), Block::Signature("--\nBob".into())]);
        let long: String = std::iter::once("body\n--\n".to_owned())
            .chain((0..20).map(|i| format!("line {i}\n")))
            .collect();
        assert_eq!(split_quotes(&long).len(), 1);
    }

    #[test]
    fn quoted_signature_is_not_a_signature() {
        let b = split_quotes("> text\n> -- \n> Ann\nme");
        assert_eq!(b, vec![q(1, "text\n-- \nAnn"), t("me")]);
    }

    #[test]
    fn crlf_input() {
        assert_eq!(split_quotes("a\r\n> b\r\n"), vec![t("a"), q(1, "b")]);
    }

    #[test]
    fn empty_quoted_lines() {
        assert_eq!(split_quotes(">\n>"), vec![]);
        assert_eq!(split_quotes("> a\n>\n> b"), vec![q(1, "a\n\nb")]);
    }

    #[test]
    fn block_text_accessor() {
        assert_eq!(q(1, "x").text(), "x");
        assert_eq!(Block::Signature("s".into()).text(), "s");
    }
}
