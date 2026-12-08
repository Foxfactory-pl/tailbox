//! Plain-text helpers: HTML to text, `format=flowed` decoding, whitespace collapsing.

/// Convert HTML to readable plain text wrapped at `width` columns.
///
/// Links become numbered footnotes (`[1]` in the text, `[1]: url` at the end), tables are
/// aligned, `<script>` and `<style>` content is dropped and broken markup is tolerated.
/// The result never contains `\r`, trailing spaces or more than one blank line in a row.
///
/// ```
/// use tailbox_mime::html_to_text;
/// let text = html_to_text("<p>Hello <b>world</b>, see <a href=\"https://example.com/\">this</a>.</p><script>alert(1)</script>", 72);
/// assert!(text.starts_with("Hello world, see [this][1]."));
/// assert!(text.contains("[1]: https://example.com/"));
/// assert!(!text.contains("alert"));
/// ```
pub fn html_to_text(html: &str, width: usize) -> String {
    let width = width.clamp(MIN_WIDTH, MAX_WIDTH);
    let rendered = html2text::config::plain_no_decorate()
        .link_footnotes(true)
        .string_from_read(html.as_bytes(), width)
        .unwrap_or_else(|_| strip_tags(html));
    tidy(&defang_footnotes(&rendered))
}

/// Footnote targets with a script-capable scheme are replaced, so a UI that makes URLs in the
/// text view clickable cannot be led into `javascript:` links.
fn defang_footnotes(rendered: &str) -> String {
    rendered
        .lines()
        .map(|line| match line.split_once("]: ") {
            Some((head, url)) if head.starts_with('[') && is_unsafe_scheme(url) => {
                format!("{head}]: (unsafe link removed)")
            }
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_unsafe_scheme(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    ["javascript:", "vbscript:", "data:"]
        .iter()
        .any(|s| u.starts_with(s))
}

const MIN_WIDTH: usize = 20;
const MAX_WIDTH: usize = 500;

/// Last-resort fallback when the renderer refuses the input: drop everything between `<` and `>`.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Normalise newlines, strip trailing blanks and collapse runs of blank lines.
pub(crate) fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0;
    for line in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

/// Collapse every run of whitespace (including newlines) into one space and trim.
///
/// ```
/// assert_eq!(tailbox_mime::collapse_whitespace("  a \n\t b  "), "a b");
/// ```
pub fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decode `format=flowed` text (RFC 3676 section 4.5): join soft-broken lines, remove
/// space-stuffing and re-emit quote prefixes as `> `.
///
/// `del_sp` is the `DelSp=yes` flag: the trailing space of a soft break is then removed.
///
/// ```
/// use tailbox_mime::text::unflow;
/// assert_eq!(unflow("hello \nworld\n-- \nsig", false), "hello world\n-- \nsig");
/// assert_eq!(unflow("> a \n> b\n c", false), "> a b\nc");
/// ```
pub fn unflow(text: &str, del_sp: bool) -> String {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < lines.len() {
        let (depth, mut content) = split_flowed_line(lines[i]);
        let mut current = content.to_owned();
        while is_soft_break(content) && i + 1 < lines.len() {
            let (next_depth, next_content) = split_flowed_line(lines[i + 1]);
            if next_depth != depth {
                break;
            }
            if del_sp {
                current.pop();
            }
            current.push_str(next_content);
            content = next_content;
            i += 1;
        }
        if depth > 0 {
            out.push_str(&">".repeat(depth));
            if !current.is_empty() {
                out.push(' ');
            }
        }
        out.push_str(&current);
        i += 1;
        if i < lines.len() {
            out.push('\n');
        }
    }
    out
}

/// Quote depth and content (space-stuffing removed) of one flowed line.
fn split_flowed_line(line: &str) -> (usize, &str) {
    let depth = line.bytes().take_while(|&b| b == b'>').count();
    let rest = &line[depth..];
    (depth, rest.strip_prefix(' ').unwrap_or(rest))
}

fn is_soft_break(content: &str) -> bool {
    content.ends_with(' ') && content != "-- "
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_basic_and_footnotes() {
        let t = html_to_text("<p>Hi <a href=\"https://example.org/x\">link</a></p>", 40);
        assert!(t.contains("Hi [link][1]"), "{t}");
        assert!(t.contains("[1]: https://example.org/x"), "{t}");
    }

    #[test]
    fn html_drops_script_and_style() {
        let t = html_to_text(
            "<style>p{color:red}</style><script>evil()</script><p>ok</p>",
            40,
        );
        assert_eq!(t, "ok");
    }

    #[test]
    fn html_broken_markup_does_not_panic() {
        let t = html_to_text("<div><p>unclosed <b>bold <table><tr><td>cell", 40);
        assert!(t.contains("unclosed"), "{t}");
        assert!(t.contains("cell"), "{t}");
    }

    #[test]
    fn unsafe_link_targets_are_removed() {
        let t = html_to_text(
            "<a href=\"javascript:alert(1)\">x</a> <a href=\"https://example.com/\">y</a>",
            40,
        );
        assert!(!t.contains("javascript"), "{t}");
        assert!(t.contains("(unsafe link removed)"), "{t}");
        assert!(t.contains("https://example.com/"), "{t}");
    }

    #[test]
    fn html_width_is_clamped() {
        assert_eq!(html_to_text("<p>x</p>", 0), "x");
        assert_eq!(html_to_text("<p>x</p>", usize::MAX), "x");
    }

    #[test]
    fn strip_tags_fallback() {
        assert_eq!(strip_tags("<b>a</b> > <i>b</i>"), "a > b");
    }

    #[test]
    fn tidy_collapses_blank_runs() {
        assert_eq!(tidy("a  \r\n\r\n\r\n\r\nb\r\n"), "a\n\nb");
    }

    #[test]
    fn collapse() {
        assert_eq!(collapse_whitespace(""), "");
        assert_eq!(collapse_whitespace(" a\r\n b "), "a b");
    }

    #[test]
    fn unflow_joins_and_unstuffs() {
        assert_eq!(
            unflow("one \ntwo\n  stuffed\n>> q1 \n>> q2\n>x", false),
            "one two\n stuffed\n>> q1 q2\n> x"
        );
    }

    #[test]
    fn unflow_delsp() {
        assert_eq!(unflow("ab \ncd", true), "abcd");
    }

    #[test]
    fn unflow_keeps_signature_delimiter() {
        assert_eq!(
            unflow("text\n-- \nsig \nmore", false),
            "text\n-- \nsig more"
        );
    }

    #[test]
    fn unflow_different_depth_does_not_join() {
        assert_eq!(unflow("a \n> b", false), "a \n> b");
    }

    #[test]
    fn unflow_trailing_soft_break_on_last_line() {
        assert_eq!(unflow("a ", false), "a ");
    }
}
