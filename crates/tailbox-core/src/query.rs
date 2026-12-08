//! Search query parser (DESIGN.md §2.4). Pure and total: it never fails.
use crate::Timestamp;
use crate::search::{SearchQuery, Term};

const MS_PER_DAY: i64 = 86_400_000;

/// Split input on whitespace that is outside double quotes. An unterminated quote
/// swallows the rest of the input.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    for c in input.chars() {
        if c == '"' {
            in_quote = !in_quote;
            cur.push(c);
        } else if c.is_whitespace() && !in_quote {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Split a value that may start with a quote into (term, leftover). `None` for empty values.
fn split_value(v: &str) -> Option<(Term, &str)> {
    if let Some(rest) = v.strip_prefix('"') {
        let (inner, after) = rest.split_once('"').unwrap_or((rest, ""));
        if inner.is_empty() {
            return None;
        }
        Some((Term::Phrase(inner.to_string()), after))
    } else if v.is_empty() {
        None
    } else {
        Some((Term::Word(v.to_string()), ""))
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Parse `YYYY-MM-DD` or `YYYY/MM/DD` to the start of that day (UTC).
fn parse_date(s: &str) -> Option<Timestamp> {
    let sep = if s.contains('-') { '-' } else { '/' };
    let mut it = s.split(sep);
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some()
        || y.len() != 4
        || !(1..=2).contains(&m.len())
        || !(1..=2).contains(&d.len())
    {
        return None;
    }
    let num = |p: &str| -> Option<i64> {
        p.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| p.parse().ok())
            .flatten()
    };
    let (y, m, d) = (num(y)?, num(m)?, num(d)?);
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some(Timestamp::from_millis(
        days_from_civil(y, m, d) * MS_PER_DAY,
    ))
}

/// Parse user search input into a [`SearchQuery`]. Never fails.
///
/// Syntax: plain words, `"quoted phrases"`, `from:`, `to:`, `subject:` (word or quoted
/// phrase), `has:attachment`, `before:YYYY-MM-DD` and `after:YYYY-MM-DD` (also with `/`).
/// Keys are case-insensitive. Anything that does not parse as a filter (unknown keys,
/// bad dates, empty values) is kept as a plain word. An unterminated quote runs to the end.
///
/// ```
/// use tailbox_core::{parse_query, Term};
/// let q = parse_query(r#"invoice from:anna subject:"hello world" has:attachment"#);
/// assert_eq!(q.terms, vec![Term::Word("invoice".into())]);
/// assert_eq!(q.from, vec![Term::Word("anna".into())]);
/// assert_eq!(q.subject, vec![Term::Phrase("hello world".into())]);
/// assert!(q.has_attachment);
/// ```
pub fn parse_query(input: &str) -> SearchQuery {
    let mut q = SearchQuery::default();
    for tok in tokenize(input) {
        apply_token(&mut q, &tok);
    }
    q
}

fn apply_token(q: &mut SearchQuery, tok: &str) {
    if tok.starts_with('"') {
        push_free(q, tok);
        return;
    }
    let Some((key, value)) = tok.split_once(':') else {
        q.terms.push(Term::Word(tok.to_string()));
        return;
    };
    let key = key.to_lowercase();
    match key.as_str() {
        "from" | "to" | "subject" => match split_value(value) {
            Some((term, after)) => {
                match key.as_str() {
                    "from" => q.from.push(term),
                    "to" => q.to.push(term),
                    _ => q.subject.push(term),
                }
                push_free(q, after);
            }
            None => q.terms.push(Term::Word(tok.to_string())),
        },
        "has" if value.eq_ignore_ascii_case("attachment") => q.has_attachment = true,
        "before" | "after" => match parse_date(value) {
            Some(ts) if key == "before" => q.before = Some(ts),
            Some(ts) => q.after = Some(ts),
            None => q.terms.push(Term::Word(tok.to_string())),
        },
        _ => q.terms.push(Term::Word(tok.to_string())),
    }
}

/// Push a free-text fragment that may begin with a quoted phrase.
fn push_free(q: &mut SearchQuery, s: &str) {
    if s.is_empty() {
        return;
    }
    if s.starts_with('"') {
        if let Some((term, after)) = split_value(s) {
            q.terms.push(term);
            push_free(q, after);
        } else {
            // empty phrase `""`: drop it and keep whatever follows
            push_free(q, s.strip_prefix("\"\"").unwrap_or(""));
        }
    } else {
        q.terms.push(Term::Word(s.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn w(s: &str) -> Term {
        Term::Word(s.into())
    }
    fn p(s: &str) -> Term {
        Term::Phrase(s.into())
    }
    #[allow(clippy::unnecessary_wraps)]
    fn day(y: i64, m: i64, d: i64) -> Option<Timestamp> {
        Some(Timestamp::from_millis(
            days_from_civil(y, m, d) * MS_PER_DAY,
        ))
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn table() {
        let cases: Vec<(&str, SearchQuery)> = vec![
            ("", SearchQuery::default()),
            ("   \t ", SearchQuery::default()),
            (
                "hello world",
                SearchQuery {
                    terms: vec![w("hello"), w("world")],
                    ..Default::default()
                },
            ),
            (
                r#""hello world" x"#,
                SearchQuery {
                    terms: vec![p("hello world"), w("x")],
                    ..Default::default()
                },
            ),
            (
                "from:anna",
                SearchQuery {
                    from: vec![w("anna")],
                    ..Default::default()
                },
            ),
            (
                "FROM:anna To:bob",
                SearchQuery {
                    from: vec![w("anna")],
                    to: vec![w("bob")],
                    ..Default::default()
                },
            ),
            (
                r#"subject:"hello world" tail"#,
                SearchQuery {
                    subject: vec![p("hello world")],
                    terms: vec![w("tail")],
                    ..Default::default()
                },
            ),
            (
                r#"from:"Jan Kowalski""#,
                SearchQuery {
                    from: vec![p("Jan Kowalski")],
                    ..Default::default()
                },
            ),
            (
                "has:attachment",
                SearchQuery {
                    has_attachment: true,
                    ..Default::default()
                },
            ),
            (
                "HAS:Attachment",
                SearchQuery {
                    has_attachment: true,
                    ..Default::default()
                },
            ),
            (
                "has:foo",
                SearchQuery {
                    terms: vec![w("has:foo")],
                    ..Default::default()
                },
            ),
            (
                "foo:bar",
                SearchQuery {
                    terms: vec![w("foo:bar")],
                    ..Default::default()
                },
            ),
            (
                "a:b:c",
                SearchQuery {
                    terms: vec![w("a:b:c")],
                    ..Default::default()
                },
            ),
            (
                ":x",
                SearchQuery {
                    terms: vec![w(":x")],
                    ..Default::default()
                },
            ),
            (
                "from:",
                SearchQuery {
                    terms: vec![w("from:")],
                    ..Default::default()
                },
            ),
            (
                r#"subject:"""#,
                SearchQuery {
                    terms: vec![w(r#"subject:"""#)],
                    ..Default::default()
                },
            ),
            (
                "before:2024-02-29",
                SearchQuery {
                    before: day(2024, 2, 29),
                    ..Default::default()
                },
            ),
            (
                "after:2024/03/01",
                SearchQuery {
                    after: day(2024, 3, 1),
                    ..Default::default()
                },
            ),
            (
                "after:2024-3-1",
                SearchQuery {
                    after: day(2024, 3, 1),
                    ..Default::default()
                },
            ),
            (
                "before:2023-02-29",
                SearchQuery {
                    terms: vec![w("before:2023-02-29")],
                    ..Default::default()
                },
            ),
            (
                "before:2024-13-01",
                SearchQuery {
                    terms: vec![w("before:2024-13-01")],
                    ..Default::default()
                },
            ),
            (
                "before:2024-00-10",
                SearchQuery {
                    terms: vec![w("before:2024-00-10")],
                    ..Default::default()
                },
            ),
            (
                "before:2024-04-31",
                SearchQuery {
                    terms: vec![w("before:2024-04-31")],
                    ..Default::default()
                },
            ),
            (
                "after:2024-01-00",
                SearchQuery {
                    terms: vec![w("after:2024-01-00")],
                    ..Default::default()
                },
            ),
            (
                "after:24-01-01",
                SearchQuery {
                    terms: vec![w("after:24-01-01")],
                    ..Default::default()
                },
            ),
            (
                "after:2024-01",
                SearchQuery {
                    terms: vec![w("after:2024-01")],
                    ..Default::default()
                },
            ),
            (
                "after:2024-01-01-01",
                SearchQuery {
                    terms: vec![w("after:2024-01-01-01")],
                    ..Default::default()
                },
            ),
            (
                "after:2024-ab-01",
                SearchQuery {
                    terms: vec![w("after:2024-ab-01")],
                    ..Default::default()
                },
            ),
            (
                "after:soon",
                SearchQuery {
                    terms: vec![w("after:soon")],
                    ..Default::default()
                },
            ),
            (
                r#""open ended phrase"#,
                SearchQuery {
                    terms: vec![p("open ended phrase")],
                    ..Default::default()
                },
            ),
            (
                r#"x subject:"open end"#,
                SearchQuery {
                    terms: vec![w("x")],
                    subject: vec![p("open end")],
                    ..Default::default()
                },
            ),
            (r#""""#, SearchQuery::default()),
            (
                r#""" a"#,
                SearchQuery {
                    terms: vec![w("a")],
                    ..Default::default()
                },
            ),
            (
                r#""a b"c"#,
                SearchQuery {
                    terms: vec![p("a b"), w("c")],
                    ..Default::default()
                },
            ),
            (
                r#""a""b""#,
                SearchQuery {
                    terms: vec![p("a"), p("b")],
                    ..Default::default()
                },
            ),
            (
                r#"""x"#,
                SearchQuery {
                    terms: vec![w("x")],
                    ..Default::default()
                },
            ),
            (
                r#"from:"a b"c"#,
                SearchQuery {
                    from: vec![p("a b")],
                    terms: vec![w("c")],
                    ..Default::default()
                },
            ),
            (
                "faktura FROM:Łukasz subject:\"zażółć gęślą\" after:2024-01-02",
                SearchQuery {
                    terms: vec![w("faktura")],
                    from: vec![w("Łukasz")],
                    subject: vec![p("zażółć gęślą")],
                    after: day(2024, 1, 2),
                    ..Default::default()
                },
            ),
            (
                "İ:x",
                SearchQuery {
                    terms: vec![w("İ:x")],
                    ..Default::default()
                },
            ),
        ];
        for (input, want) in cases {
            assert_eq!(parse_query(input), want, "input: {input:?}");
        }
    }

    #[test]
    fn epoch_values() {
        assert_eq!(parse_date("1970-01-01"), Some(Timestamp::from_millis(0)));
        assert_eq!(
            parse_date("1970-01-02"),
            Some(Timestamp::from_millis(86_400_000))
        );
        assert_eq!(
            parse_date("2000-03-01"),
            Some(Timestamp::from_secs(951_868_800))
        );
        assert_eq!(
            parse_date("2024-02-29"),
            Some(Timestamp::from_secs(1_709_164_800))
        );
        assert_eq!(
            parse_date("1969-12-31"),
            Some(Timestamp::from_millis(-86_400_000))
        );
        assert!(parse_date("1900-02-29").is_none());
        assert!(parse_date("2000-02-29").is_some());
        assert!(parse_date("2100-02-29").is_none());
    }

    #[test]
    fn month_lengths() {
        for (m, n) in [
            (1, 31),
            (2, 28),
            (3, 31),
            (4, 30),
            (5, 31),
            (6, 30),
            (7, 31),
            (8, 31),
            (9, 30),
            (10, 31),
            (11, 30),
            (12, 31),
        ] {
            assert_eq!(days_in_month(2023, m), n);
        }
    }

    #[test]
    fn last_filter_wins_and_is_empty() {
        let q = parse_query("after:2024-01-01 after:2024-02-01");
        assert_eq!(q.after, day(2024, 2, 1));
        assert!(!q.is_empty());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]
        #[test]
        fn never_panics(s in any::<String>()) {
            let _ = parse_query(&s);
        }

        #[test]
        fn never_panics_syntaxy(s in r#"[a-zA-Z:"/\- 0-9łŻ]{0,40}"#) {
            let _ = parse_query(&s);
        }
    }
}
