//! Golden-corpus tests: every `tests/corpus/*.eml` must parse without panicking, and the
//! decoded results are pinned with `insta` snapshots (review changes with `cargo insta review`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use tailbox_core::{AccountId, Flags, MessageId, ParsedMessage, Timestamp};
use tailbox_mime::{
    Block, html_to_text, index_text, parse_message, sanitize_html, split_quotes, summarize,
};

macro_rules! corpus {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("corpus/", $name, ".eml")) as &[u8])),*]
    };
}

const CORPUS: &[(&str, &[u8])] = corpus![
    "01_plain_ascii",
    "02_utf8_polish_body_qp",
    "03_polish_headers_rfc2047_b",
    "04_polish_headers_rfc2047_q",
    "05_iso8859_2_polish",
    "06_windows1250_polish",
    "07_unknown_charset",
    "08_invalid_utf8_labelled_utf8",
    "09_html_only",
    "10_nested_mixed_alternative_related",
    "11_base64_body",
    "12_missing_headers",
    "13_missing_date",
    "14_garbage_date",
    "15_folded_headers",
    "16_huge_header",
    "17_empty_body",
    "18_weird_attachment_filenames",
    "19_attachment_rfc2231",
    "20_inline_cid_image",
    "21_calendar_invite",
    "22_message_rfc822_attachment",
    "23_bounce_dsn",
    "24_mailing_list_signature",
    "25_top_posted_reply",
    "26_bottom_posted_reply",
    "27_nested_quotes",
    "28_tracking_pixel_newsletter",
    "29_xss_html",
    "30_multiple_from",
    "31_empty_subject",
    "32_only_crlf",
    "33_truncated_missing_boundary_end",
    "34_8bit_no_charset",
    "35_priority_headers",
    "36_address_groups",
    "37_format_flowed_polish",
    "38_references_chain",
    "39_garbage_binary",
    "40_html_table_links",
    "41_polish_attribution_reply",
    "42_headers_only",
    "43_multipart_without_boundary_param",
    "44_unnamed_attachments",
    "45_nul_and_control_chars",
    "46_utf16_body",
    "47_lf_only_and_cr_mixed",
    "48_long_unbroken_line_preview",
    "49_quoted_only_body",
    "50_signature_only_dashes",
];

fn get(name: &str) -> &'static [u8] {
    CORPUS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, b)| *b)
        .unwrap_or_default()
}

fn parsed(name: &str) -> ParsedMessage {
    parse_message(get(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn corpus_has_at_least_30_files_and_all_are_listed() {
    assert!(CORPUS.len() >= 30, "only {} corpus files", CORPUS.len());
    let on_disk =
        std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/corpus")).map_or(0, |d| {
            d.filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "eml"))
                .count()
        });
    assert_eq!(
        on_disk,
        CORPUS.len(),
        "a corpus file is missing from the CORPUS list"
    );
}

#[test]
fn every_corpus_file_parses_without_panic() {
    for (name, raw) in CORPUS {
        let _ = parse_message(raw);
        let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 1);
        let s = summarize(id, raw, Flags::EMPTY, 1, Timestamp::from_secs(1));
        assert!(s.preview.chars().count() <= 140, "{name}");
        let _ = index_text(raw);
        // header-only prefixes (what the sync engine fetches first) are fine too
        let cut = raw
            .iter()
            .position(|&b| b == b'\n')
            .map_or(raw.len(), |i| i + 1);
        let _ = parse_message(&raw[..cut]);
    }
}

fn trunc(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        // cut at a word boundary so snapshots never contain half words
        let t = t
            .rsplit_once(char::is_whitespace)
            .map_or(t.as_str(), |(head, _)| head);
        format!("{t:?}...")
    } else {
        format!("{t:?}")
    }
}

fn describe(name: &str, raw: &[u8]) -> String {
    let mut out = format!("== {name}\n");
    match parse_message(raw) {
        Err(e) => {
            let _ = writeln!(out, "error: {e}");
        }
        Ok(p) => {
            let _ = writeln!(out, "message_id: {:?}", p.message_id);
            let _ = writeln!(out, "in_reply_to: {:?}", p.in_reply_to);
            let _ = writeln!(
                out,
                "references: {} {:?}",
                p.references.len(),
                p.references.iter().take(5).collect::<Vec<_>>()
            );
            let addr =
                |l: &[tailbox_core::Address]| l.iter().map(ToString::to_string).collect::<Vec<_>>();
            let _ = writeln!(out, "from: {:?}", p.from.as_ref().map(ToString::to_string));
            let _ = writeln!(out, "reply_to: {:?}", addr(&p.reply_to));
            let _ = writeln!(out, "to: {:?}", addr(&p.to));
            let _ = writeln!(out, "cc: {:?}", addr(&p.cc));
            let _ = writeln!(out, "subject: {}", trunc(&p.subject, 120));
            let _ = writeln!(out, "date_ms: {:?}", p.date.map(Timestamp::as_millis));
            let _ = writeln!(out, "priority: {:?}", p.priority);
            let _ = writeln!(out, "text: {}", trunc(&p.text, 400));
            let _ = writeln!(
                out,
                "html: {}",
                p.html
                    .as_deref()
                    .map_or_else(|| "None".to_owned(), |h| trunc(h, 80))
            );
            for a in &p.attachments {
                let _ = writeln!(
                    out,
                    "attachment: {:?} {} size={} cid={:?} inline={}",
                    a.filename, a.content_type, a.size, a.content_id, a.inline
                );
            }
        }
    }
    out
}

#[test]
fn snapshot_parsed_messages() {
    let all: String = CORPUS
        .iter()
        .map(|(n, raw)| describe(n, raw))
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!("parsed_messages", all);
}

#[test]
fn snapshot_summaries() {
    let mut out = String::new();
    for (name, raw) in CORPUS {
        let id = MessageId::new(AccountId::new("acc"), "INBOX", 7, 1);
        let s = summarize(
            id,
            raw,
            Flags::SEEN,
            u32::try_from(raw.len()).unwrap_or(u32::MAX),
            Timestamp::from_secs(1_000),
        );
        let _ = writeln!(
            out,
            "== {name}\nfrom: {:?}\nto: {}\nsubject: {:?}\ndate_ms: {}\npreview: {:?}\nattachments: {}\nthread_key: {:?}\nsize: {}\n",
            s.from.as_ref().map(ToString::to_string),
            s.to.len(),
            s.subject,
            s.date.as_millis(),
            s.preview,
            s.has_attachments,
            s.thread_key,
            s.size
        );
    }
    insta::assert_snapshot!("summaries", out);
}

#[test]
fn snapshot_index_text() {
    let mut out = String::new();
    for (name, raw) in CORPUS {
        let t = index_text(raw);
        let _ = writeln!(
            out,
            "== {name}\nbody: {}\nnames: {:?}\n",
            trunc(&t.body, 160),
            t.attachment_names
        );
    }
    insta::assert_snapshot!("index_text", out);
}

#[test]
fn snapshot_html_to_text() {
    let mut out = String::new();
    for (name, raw) in CORPUS {
        if let Some(html) = parse_message(raw).ok().and_then(|p| p.html) {
            let _ = writeln!(out, "== {name}\n{}\n", html_to_text(&html, 60));
        }
    }
    insta::assert_snapshot!("html_to_text", out);
}

#[test]
fn snapshot_html_to_text_snippets() {
    let snippets = [
        "<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>22222</td></tr></table>",
        "<ul><li>one<ul><li>nested</li></ul></li><li>two</li></ul><ol><li>x</li><li>y</li></ol>",
        "<p>Text with <a href=\"https://a.example.com/\">first</a> and <a href=\"https://b.example.com/\">second</a> and <a href=\"https://a.example.com/\">first again</a>.</p>",
        "<p>Entities: &amp; &lt; &gt; &quot; &nbsp; &eacute; &#x142; &#322; &unknown;</p>",
        "<div>unclosed <b>bold <i>both</div> after",
        "<pre>  preformatted\n    block</pre><hr><blockquote>quoted text</blockquote>",
        "<h1>Title</h1><h2>Sub</h2><p>para</p><br><br>end",
        "<style>.x{display:none}</style><p class=x>visible?</p><!-- comment --><script>var a = '<p>no</p>';</script>",
        "<img src=\"https://example.com/i.png\" alt=\"A picture\"><img src=\"x.png\">",
        "plain text without any tags",
        "",
    ];
    let out: String = snippets.iter().fold(String::new(), |mut acc, s| {
        let _ = writeln!(acc, "--- {s:?}\n{:?}", html_to_text(s, 40));
        acc
    });
    insta::assert_snapshot!("html_to_text_snippets", out);
}

#[test]
fn snapshot_sanitized_html() {
    let mut out = String::new();
    for name in [
        "29_xss_html",
        "28_tracking_pixel_newsletter",
        "10_nested_mixed_alternative_related",
        "20_inline_cid_image",
    ] {
        let html = parsed(name).html.unwrap_or_default();
        let blocked = sanitize_html(&html, false);
        let allowed = sanitize_html(&html, true);
        let _ = writeln!(
            out,
            "== {name}\nblocked={}\n{}\nallowed={}\n{}\n",
            blocked.blocked_remote_images,
            blocked.html,
            allowed.blocked_remote_images,
            allowed.html
        );
    }
    insta::assert_snapshot!("sanitized_html", out);
}

#[test]
fn snapshot_split_quotes() {
    let mut out = String::new();
    for name in [
        "24_mailing_list_signature",
        "25_top_posted_reply",
        "26_bottom_posted_reply",
        "27_nested_quotes",
        "41_polish_attribution_reply",
        "49_quoted_only_body",
        "50_signature_only_dashes",
        "37_format_flowed_polish",
    ] {
        let _ = writeln!(out, "== {name}");
        for b in split_quotes(&parsed(name).text) {
            let _ = match &b {
                Block::Text(t) => writeln!(out, "Text {t:?}"),
                Block::Quoted { depth, text } => writeln!(out, "Quoted({depth}) {text:?}"),
                Block::Signature(t) => writeln!(out, "Signature {t:?}"),
            };
        }
        out.push('\n');
    }
    insta::assert_snapshot!("split_quotes", out);
}

// ---- targeted assertions (what the snapshots should say, written down explicitly) ----

#[test]
fn polish_charsets_decode() {
    for name in [
        "02_utf8_polish_body_qp",
        "05_iso8859_2_polish",
        "06_windows1250_polish",
        "11_base64_body",
        "46_utf16_body",
    ] {
        let t = parsed(name).text;
        assert!(t.contains("gęślą"), "{name}: {t:?}");
        assert!(t.contains('ż') || t.contains('Ż'), "{name}: {t:?}");
    }
    assert_eq!(parsed("05_iso8859_2_polish").subject, "Wiadomość");
}

#[test]
fn rfc2047_names_decode() {
    let p = parsed("03_polish_headers_rfc2047_b");
    assert_eq!(p.from.and_then(|a| a.name).as_deref(), Some("Zażółć Gęślą"));
    assert_eq!(p.subject, "Zaproszenie na spotkanie: łódź");
    let q = parsed("04_polish_headers_rfc2047_q");
    assert_eq!(
        q.from.and_then(|a| a.name).as_deref(),
        Some("Małgorzata Świętek")
    );
    assert_eq!(q.subject, "Zażółć gęślą jaźń");
}

#[test]
fn nested_multipart_has_text_html_and_attachments() {
    let p = parsed("10_nested_mixed_alternative_related");
    assert_eq!(p.text, "Plain version with logo.");
    assert!(
        p.html
            .as_deref()
            .is_some_and(|h| h.contains("cid:logo@example.com"))
    );
    let names: Vec<_> = p
        .attachments
        .iter()
        .map(|a| (a.filename.as_str(), a.inline, a.content_id.as_deref()))
        .collect();
    assert!(
        names.contains(&("logo.png", true, Some("logo@example.com"))),
        "{names:?}"
    );
    assert!(names.contains(&("report.pdf", false, None)), "{names:?}");
}

#[test]
fn html_only_converts_text() {
    let p = parsed("09_html_only");
    assert!(p.text.contains("Hello"));
    assert!(p.text.contains("[our page][1]"), "{}", p.text);
    assert!(!p.text.contains("alert"));
    assert!(
        p.html.as_deref().is_some_and(|h| h.contains("<script>")),
        "html is the raw part"
    );
}

#[test]
fn weird_filenames_are_sanitized() {
    let p = parsed("18_weird_attachment_filenames");
    let names: Vec<&str> = p.attachments.iter().map(|a| a.filename.as_str()).collect();
    assert!(names.contains(&"passwd"), "{names:?}");
    assert!(names.contains(&"C:WindowsSystem32evil.exe"), "{names:?}");
    assert!(names.contains(&"evil2.exe"), "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| !n.contains(['/', '\\']) && *n != ".." && !n.is_empty()),
        "{names:?}"
    );
    assert!(names.iter().all(|n| !n.contains('\u{202e}')), "{names:?}");
}

#[test]
fn format_flowed_is_unflowed() {
    let t = parsed("37_format_flowed_polish").text;
    assert!(t.starts_with("Ten akapit jest zapisany w formacie flowed i dlatego jego wiersze zostały złamione miękko po spacji, ale powinny zostać połączone w jeden. \n> Cytat"), "{t:?}");
    assert!(
        t.contains("\n Wiersz z wcięciem (space-stuffed).\n-- \nStopka"),
        "{t:?}"
    );
}

#[test]
fn rfc2231_filenames_decode() {
    let p = parsed("19_attachment_rfc2231");
    let names: Vec<&str> = p.attachments.iter().map(|a| a.filename.as_str()).collect();
    assert!(
        names.contains(&"Sprawozdanie końcowe za rok 2023.pdf"),
        "{names:?}"
    );
    assert!(names.contains(&"żółw.jpg"), "{names:?}");
}

#[test]
fn unnamed_attachments_get_derived_names() {
    let names: Vec<String> = parsed("44_unnamed_attachments")
        .attachments
        .into_iter()
        .map(|a| a.filename)
        .collect();
    assert_eq!(names, ["attachment.pdf", "attachment"]);
}

#[test]
fn message_rfc822_and_calendar_are_attachments() {
    let p = parsed("22_message_rfc822_attachment");
    assert_eq!(p.text, "Forwarding the message below.");
    assert_eq!(p.attachments.len(), 1);
    assert_eq!(p.attachments[0].content_type, "message/rfc822");
    assert_eq!(p.attachments[0].filename, "attachment.eml");
    assert!(
        parsed("21_calendar_invite")
            .text
            .starts_with("You are invited")
    );
}

#[test]
fn bounce_has_text_and_attachments() {
    let p = parsed("23_bounce_dsn");
    assert!(p.text.contains("User unknown"));
    assert!(p.attachments.len() >= 2);
}

#[test]
fn dates_and_ids() {
    assert_eq!(
        parsed("01_plain_ascii").date,
        Some(Timestamp::from_secs(1_705_311_000))
    );
    assert_eq!(parsed("13_missing_date").date, None);
    assert_eq!(parsed("14_garbage_date").date, None);
    let p = parsed("38_references_chain");
    assert_eq!(p.in_reply_to, ["Parent@Example.com"]);
    assert_eq!(
        p.references,
        ["Root@Example.com", "Mid@example.com", "Parent@Example.com"]
    );
    assert_eq!(parsed("15_folded_headers").to.len(), 3);
}

#[test]
fn address_groups_are_flattened() {
    let p = parsed("36_address_groups");
    let emails: Vec<&str> = p.to.iter().map(|a| a.email.as_str()).collect();
    assert_eq!(
        emails,
        ["alice@example.com", "bob@example.com", "carol@example.org"]
    );
    assert_eq!(p.to[1].name.as_deref(), Some("Bob, the Builder"));
    assert_eq!(p.cc[0].name.as_deref(), Some("Zbigniew Głóg"));
}

#[test]
fn priority_is_read() {
    assert_eq!(
        parsed("35_priority_headers").priority,
        tailbox_core::Priority::High
    );
    assert_eq!(
        parsed("01_plain_ascii").priority,
        tailbox_core::Priority::Normal
    );
}

#[test]
fn degenerate_inputs() {
    assert!(parse_message(get("32_only_crlf")).is_err());
    assert_eq!(parsed("17_empty_body").text, "");
    assert_eq!(parsed("31_empty_subject").subject, "");
    assert!(parsed("12_missing_headers").from.is_none());
    assert_eq!(parsed("42_headers_only").text, "");
    let p = parsed("33_truncated_missing_boundary_end");
    assert!(p.text.starts_with("First part is fine."));
    assert_eq!(p.attachments.len(), 1);
}

#[test]
fn summaries_for_replies_and_threads() {
    let id = || MessageId::new(AccountId::new("a"), "INBOX", 1, 1);
    let sum = |name: &str| summarize(id(), get(name), Flags::EMPTY, 1, Timestamp::from_secs(9));
    assert_eq!(sum("38_references_chain").thread_key, "root@example.com");
    assert_eq!(sum("25_top_posted_reply").thread_key, "m25root@example.org");
    assert_eq!(
        sum("25_top_posted_reply").preview,
        "Sounds good, see you at noon."
    );
    assert_eq!(
        sum("26_bottom_posted_reply").preview,
        "Yes, let's go. See you at noon."
    );
    assert_eq!(
        sum("41_polish_attribution_reply").preview,
        "Dziękuję, będę na miejscu."
    );
    assert_eq!(sum("01_plain_ascii").thread_key, "m01@example.com");
    assert_eq!(sum("13_missing_date").date, Timestamp::from_secs(9));
    assert_eq!(sum("31_empty_subject").subject, "");
    assert!(sum("10_nested_mixed_alternative_related").has_attachments);
    assert!(!sum("20_inline_cid_image").has_attachments);
    assert!(
        sum("48_long_unbroken_line_preview")
            .preview
            .starts_with("Hello there, this is a preview test. word word")
    );
    assert_eq!(
        sum("48_long_unbroken_line_preview").preview.chars().count(),
        140
    );
    assert_eq!(sum("12_missing_headers").thread_key, "");
    assert_eq!(
        sum("49_quoted_only_body").preview,
        "On Mon, Anna wrote: only quoted text here second line"
    );
    assert_eq!(sum("32_only_crlf").date, Timestamp::from_secs(9));
}

#[test]
fn sanitized_corpus_html_is_safe() {
    let html = parsed("29_xss_html").html.unwrap_or_default();
    let out = sanitize_html(&html, false).html.to_lowercase();
    for bad in [
        "<script",
        "onload",
        "onclick",
        "onerror",
        "javascript:",
        "<iframe",
        "<form",
        "<input",
        "style=",
        "evil.example.com/frame",
    ] {
        assert!(!out.contains(bad), "{bad} in {out}");
    }
    assert!(out.contains("rel=\"noopener noreferrer\""));
    let news = sanitize_html(
        &parsed("28_tracking_pixel_newsletter")
            .html
            .unwrap_or_default(),
        false,
    );
    assert_eq!(news.blocked_remote_images, 2);
    assert!(!news.html.contains("track.example.com"));
}
