//! Property tests: build -> parse round trip and "never panics" on arbitrary input.
//! Case counts are small on purpose (unit tests must stay under 50 ms each).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use tailbox_core::{AccountId, Address, Draft, DraftAttachment, Flags, MessageId, Timestamp};
use tailbox_mime::build::flow_text;
use tailbox_mime::text::unflow;
use tailbox_mime::{
    build_message, collapse_whitespace, html_to_text, index_text, parse_message, sanitize_filename,
    sanitize_html, split_quotes, summarize,
};

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 32,
        ..ProptestConfig::default()
    }
}

/// The full round trip is the heaviest property (one build and one parse of unicode text).
fn heavy_config() -> ProptestConfig {
    ProptestConfig {
        cases: 16,
        ..ProptestConfig::default()
    }
}

fn email() -> impl Strategy<Value = String> {
    "[a-z0-9]{1,8}@[a-z]{1,8}\\.(com|org|pl)"
}

fn name() -> impl Strategy<Value = Option<String>> {
    proptest::option::of("\\PC{1,12}".prop_filter("non-blank", |s| !s.trim().is_empty()))
}

fn address() -> impl Strategy<Value = Address> {
    (name(), email()).prop_map(|(name, email)| Address { name, email })
}

/// A body line: any printable unicode, but not starting with `>` (that is a quote marker).
fn line() -> impl Strategy<Value = String> {
    "\\PC{0,100}".prop_map(|l| {
        if l.starts_with('>') {
            format!("x{l}")
        } else {
            l
        }
    })
}

fn body() -> impl Strategy<Value = String> {
    proptest::collection::vec(line(), 0..4).prop_map(|lines| lines.join("\n"))
}

fn attachment() -> impl Strategy<Value = DraftAttachment> {
    (
        "[a-zA-Z0-9 ._ąęłóśżźćń-]{1,20}",
        prop_oneof![
            Just("text/plain"),
            Just("image/png"),
            Just("application/pdf"),
            Just("application/octet-stream")
        ],
        proptest::collection::vec(any::<u8>(), 0..100),
    )
        .prop_map(|(filename, ct, data)| DraftAttachment {
            filename,
            content_type: ct.to_owned(),
            data,
        })
}

fn same_addresses(expected: &[Address], actual: &[Address]) -> bool {
    expected.len() == actual.len()
        && expected.iter().zip(actual).all(|(e, a)| {
            e.email == a.email
                && collapse_whitespace(e.name.as_deref().unwrap_or_default())
                    == collapse_whitespace(a.name.as_deref().unwrap_or_default())
        })
}

/// What `body` should look like after flowing and unflowing: trailing blanks of lines go away.
fn normalized(body: &str) -> String {
    body.split('\n')
        .map(|l| l.trim_end_matches(' '))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

proptest! {
    #![proptest_config(heavy_config())]

    #[test]
    fn build_then_parse_round_trips(
        from in address(),
        to in proptest::collection::vec(address(), 1..3),
        cc in proptest::collection::vec(address(), 0..2),
        subject in "\\PC{0,60}",
        body in body(),
        html in proptest::option::of("[ -~]{0,80}"),
        attachments in proptest::collection::vec(attachment(), 0..2),
    ) {
        let draft = Draft {
            from: from.clone(),
            to: to.clone(),
            cc: cc.clone(),
            subject: subject.clone(),
            body: body.clone(),
            html: html.clone(),
            attachments: attachments.clone(),
            ..Draft::default()
        };
        let bytes = build_message(&draft, "example.com", Timestamp::from_secs(1_700_000_000), "p1").unwrap();
        let parsed = parse_message(&bytes).unwrap();
        prop_assert_eq!(collapse_whitespace(&parsed.subject), collapse_whitespace(&subject));
        prop_assert!(same_addresses(std::slice::from_ref(&from), parsed.from.as_slice()), "from {:?} vs {:?}", from, parsed.from);
        prop_assert!(same_addresses(&to, &parsed.to), "to {:?} vs {:?}", to, parsed.to);
        prop_assert!(same_addresses(&cc, &parsed.cc), "cc {:?} vs {:?}", cc, parsed.cc);
        prop_assert_eq!(parsed.date, Some(Timestamp::from_secs(1_700_000_000)));
        prop_assert_eq!(parsed.message_id.as_deref(), Some("p1@example.com"));
        prop_assert_eq!(parsed.text, normalized(&body));
        prop_assert_eq!(parsed.html.map(|h| h.replace("\r\n", "\n")), html.filter(|h| !h.trim().is_empty()));
        prop_assert_eq!(parsed.attachments.len(), attachments.len());
        for (got, want) in parsed.attachments.iter().zip(&attachments) {
            let expected = sanitize_filename(&want.filename).unwrap_or_else(|| "attachment".to_owned());
            prop_assert_eq!(&got.filename, &expected);
            prop_assert_eq!(got.size, want.data.len());
            prop_assert_eq!(&got.content_type, &want.content_type);
        }
    }

}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn flow_then_unflow_round_trips(text in body()) {
        let flowed = flow_text(&text);
        for l in flowed.split("\r\n") {
            // 72 plus at most one space-stuffing blank, unless it is one long unbreakable word
            prop_assert!(l.chars().count() <= 73 || !l.trim().contains(' '), "{:?}", l);
        }
        let back = unflow(&flowed, false);
        prop_assert_eq!(back.trim_end(), normalized(&text));
    }

    #[test]
    fn parse_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..1500)) {
        let _ = parse_message(&bytes);
        let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 1);
        let s = summarize(id, &bytes, Flags::EMPTY, 0, Timestamp::from_secs(0));
        prop_assert!(s.preview.chars().count() <= 140);
        let _ = index_text(&bytes);
    }

    #[test]
    fn parse_never_panics_on_mail_shaped_garbage(
        headers in proptest::collection::vec("[A-Za-z-]{1,12}: [ -~=?]{0,60}", 0..8),
        body in "[ -~\r\n=]{0,200}",
        ct in prop_oneof![Just("text/plain"), Just("text/html"), Just("multipart/mixed; boundary=\"b\""), Just("message/rfc822"), Just("x/y; charset=zz")],
    ) {
        let raw = format!("{}\r\nContent-Type: {ct}\r\n\r\n--b\r\n{body}\r\n--b--\r\n", headers.join("\r\n"));
        let _ = parse_message(raw.as_bytes());
        let _ = index_text(raw.as_bytes());
    }

    #[test]
    fn text_tools_never_panic(s in "\\PC{0,300}", width in 0usize..200) {
        let _ = html_to_text(&s, width);
        let _ = sanitize_html(&s, false);
        let _ = split_quotes(&s);
        let _ = unflow(&s, true);
        let _ = flow_text(&s);
    }

    #[test]
    fn html_tools_never_panic_on_tag_soup(s in "[<>/a-z=\" &;#0-9]{0,200}") {
        let text = html_to_text(&s, 40);
        prop_assert!(!text.contains('\r'));
        let out = sanitize_html(&s, false).html.to_lowercase();
        prop_assert!(!out.contains("<script") && !out.contains("javascript:"));
    }
}
