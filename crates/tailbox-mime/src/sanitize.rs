//! HTML sanitising for the optional `WebKit` view (DESIGN.md §2.7 and §6).

use ammonia::{Builder, UrlRelative};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Result of [`sanitize_html`].
///
/// ```
/// use tailbox_mime::sanitize_html;
/// let out = sanitize_html("<p>hi</p><img src=\"https://track.example.com/p.gif\">", false);
/// assert_eq!(out.blocked_remote_images, 1);
/// assert!(!out.html.contains("track.example.com"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedHtml {
    /// Safe markup: only formatting tags, no scripts, forms, styles or event handlers.
    pub html: String,
    /// Number of remote images (`http`, `https` or protocol-relative `src`) that were removed.
    /// Always `0` when remote images were allowed.
    pub blocked_remote_images: usize,
}

/// Clean untrusted HTML mail.
///
/// - Scripts, styles, iframes, objects, forms, inputs, `<link>`/`<meta>`, event handlers and the
///   `style` attribute are removed; so are `javascript:` and `data:` URLs.
/// - Links keep `href` with the schemes `http`, `https` and `mailto` (and a few harmless
///   others), get `rel="noopener noreferrer"` and lose `target`.
/// - `cid:` images (inline attachments) are always kept.
/// - Remote images (`http://`, `https://`, `//host/...`) lose their `src` unless
///   `allow_remote_images` is true; every removed one is counted.
///
/// ```
/// use tailbox_mime::sanitize_html;
/// let out = sanitize_html(
///     "<a href=\"https://example.com\" target=\"_blank\" onclick=\"x()\">go</a><script>bad()</script>",
///     false,
/// );
/// assert_eq!(out.html, "<a href=\"https://example.com\" rel=\"noopener noreferrer\">go</a>");
/// ```
pub fn sanitize_html(html: &str, allow_remote_images: bool) -> SanitizedHtml {
    let blocked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&blocked);

    let mut builder = Builder::default();
    builder
        .link_rel(Some("noopener noreferrer"))
        .url_relative(UrlRelative::PassThrough)
        .strip_comments(true)
        .url_schemes(HashSet::from(["http", "https", "mailto", "cid", "tel"]))
        .attribute_filter(move |element, attribute, value| {
            if element != "img" || attribute != "src" {
                return Some(value.into());
            }
            if is_remote(value) {
                if allow_remote_images {
                    return Some(value.into());
                }
                counter.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            // only inline attachments may be shown; relative URLs have nothing to resolve against
            value
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("cid:")
                .then(|| value.into())
        });
    let cleaned = builder.clean(html).to_string();
    SanitizedHtml {
        html: cleaned,
        blocked_remote_images: blocked.load(Ordering::Relaxed),
    }
}

fn is_remote(src: &str) -> bool {
    let s = src.trim_start().to_ascii_lowercase();
    s.starts_with("http://") || s.starts_with("https://") || s.starts_with("//")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(html: &str) -> String {
        sanitize_html(html, false).html
    }

    #[test]
    fn xss_vectors_are_neutralised() {
        let vectors = [
            "<script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "<a href=\"javascript:alert(1)\">x</a>",
            "<a href=\" JaVaScRiPt:alert(1)\">x</a>",
            "<a href=\"jav&#x09;ascript:alert(1)\">x</a>",
            "<iframe src=\"https://evil.example.com\"></iframe>",
            "<object data=\"x\"></object><embed src=\"x\">",
            "<form action=\"https://evil.example.com\"><input name=a><button>go</button></form>",
            "<svg onload=alert(1)><circle/></svg>",
            "<body onload=alert(1)>",
            "<div style=\"background:url(javascript:alert(1))\">x</div>",
            "<div style=\"background:url(https://evil.example.com/t.png)\">x</div>",
            "<meta http-equiv=\"refresh\" content=\"0;url=https://evil.example.com\">",
            "<link rel=stylesheet href=\"https://evil.example.com/a.css\">",
            "<style>@import url(https://evil.example.com/a.css);</style>",
            "<img src=\"data:text/html;base64,PHNjcmlwdD4=\">",
            "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
            "<math><mtext><script>alert(1)</script></mtext></math>",
            "<!--[if IE]><script>alert(1)</script><![endif]-->",
            "<p onmouseover=\"alert(1)\">x</p>",
            "<base href=\"https://evil.example.com/\">",
            "<a href=\"vbscript:msgbox(1)\">x</a>",
        ];
        for v in vectors {
            let out = clean(v).to_lowercase();
            for needle in [
                "script",
                "alert",
                "onerror",
                "onload",
                "onmouseover",
                "javascript:",
                "vbscript",
                "<iframe",
                "<form",
                "<input",
                "<style",
                "style=",
                "<object",
                "<embed",
                "<meta",
                "<link",
                "<base",
                "data:",
                "evil.example.com",
            ] {
                assert!(
                    !out.contains(needle),
                    "vector {v:?} produced {out:?} containing {needle:?}"
                );
            }
        }
    }

    #[test]
    fn links_get_rel_and_lose_target() {
        let out = clean("<a href=\"https://example.com/a\" target=\"_blank\" rel=\"opener\">x</a>");
        assert_eq!(
            out,
            "<a href=\"https://example.com/a\" rel=\"noopener noreferrer\">x</a>"
        );
    }

    #[test]
    fn mailto_links_survive() {
        assert!(clean("<a href=\"mailto:a@example.com\">m</a>").contains("mailto:a@example.com"));
    }

    #[test]
    fn cid_images_are_kept_and_not_counted() {
        let out = sanitize_html("<img src=\"cid:logo@example.com\" alt=\"logo\">", false);
        assert!(out.html.contains("cid:logo@example.com"));
        assert_eq!(out.blocked_remote_images, 0);
    }

    #[test]
    fn remote_images_are_blocked_and_counted() {
        let html = "<img src=\"http://a.example.com/1.gif\"><img src=\"https://b.example.com/2.png\" width=1><img src=\"//c.example.com/3.png\"><img src=\"/relative.png\">";
        let out = sanitize_html(html, false);
        assert_eq!(out.blocked_remote_images, 3);
        assert!(!out.html.contains("example.com"));
        assert!(!out.html.contains("relative.png"));
    }

    #[test]
    fn remote_images_pass_when_allowed() {
        let out = sanitize_html("<img src=\"https://b.example.com/2.png\">", true);
        assert_eq!(out.blocked_remote_images, 0);
        assert!(out.html.contains("https://b.example.com/2.png"));
    }

    #[test]
    fn formatting_survives() {
        let out = clean(
            "<h1>T</h1><p>a <b>b</b> <i>i</i></p><ul><li>x</li></ul><table><tr><td>c</td></tr></table>",
        );
        assert!(out.contains("<h1>T</h1>"));
        assert!(out.contains("<b>b</b>"));
        assert!(out.contains("<li>x</li>"));
        assert!(out.contains("<td>c</td>"));
    }

    #[test]
    fn garbage_input() {
        assert_eq!(clean(""), "");
        let _ = clean("<<<>>><a href=<p>&&&\u{0}");
    }
}
