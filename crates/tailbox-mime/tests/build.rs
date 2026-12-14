//! Tests of message building, `format=flowed`, reply and forward drafts.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tailbox_core::{Address, Draft, DraftAttachment, ParsedMessage, Priority, Timestamp};
use tailbox_mime::build::{FLOWED_WIDTH, MAX_REFERENCES, flow_text};
use tailbox_mime::text::unflow;
use tailbox_mime::{
    MimeError, build_draft_message, build_message, envelope_recipients, forward_draft,
    parse_message, reply_draft,
};

const DATE: Timestamp = Timestamp::from_secs(1_700_000_000);

fn draft() -> Draft {
    Draft {
        from: Address::named("Ann Example", "ann@example.com"),
        to: vec![Address::new("bob@example.org")],
        subject: "Hello".into(),
        body: "Hi Bob".into(),
        ..Draft::default()
    }
}

fn build(d: &Draft) -> String {
    String::from_utf8(build_message(d, "example.com", DATE, "u1").unwrap()).unwrap()
}

fn headers(raw: &str) -> &str {
    raw.split("\r\n\r\n").next().unwrap()
}

#[test]
fn plain_message_headers() {
    let raw = build(&draft());
    let h = headers(&raw);
    assert!(h.contains("Message-ID: <u1@example.com>"), "{h}");
    assert!(h.contains("Date: Tue, 14 Nov 2023 22:13:20 +0000"), "{h}");
    assert!(h.contains("MIME-Version: 1.0"), "{h}");
    assert!(
        h.contains("Content-Type: text/plain; charset=\"utf-8\"; format=\"flowed\""),
        "{h}"
    );
    assert!(
        h.contains("Content-Transfer-Encoding: quoted-printable"),
        "{h}"
    );
    assert!(raw.contains("\r\n\r\nHi Bob"), "{raw}");
    assert!(!h.contains("X-Priority") && !h.contains("References") && !h.contains("In-Reply-To"));
    assert!(!h.contains("Disposition-Notification-To") && !h.contains("Bcc"));
}

#[test]
fn building_is_deterministic() {
    let mut d = draft();
    d.html = Some("<p>x</p>".into());
    d.attachments.push(DraftAttachment {
        filename: "a.txt".into(),
        content_type: "text/plain".into(),
        data: b"abc".to_vec(),
    });
    let a = build_message(&d, "example.com", DATE, "same").unwrap();
    let b = build_message(&d, "example.com", DATE, "same").unwrap();
    assert_eq!(a, b);
    let c = build_message(&d, "example.com", DATE, "other").unwrap();
    assert_ne!(a, c);
}

#[test]
fn snapshot_full_message() {
    let d = Draft {
        from: Address::named("Zażółć \"Gęślą\"", "ann@example.com"),
        to: vec![
            Address::new("bob@example.org"),
            Address::named("Józef", "j@example.org"),
        ],
        cc: vec![Address::new("carol@example.org")],
        bcc: vec![Address::new("secret@example.net")],
        subject: "Zażółć gęślą jaźń".into(),
        body: format!(
            "Cześć!\n> quote\n From me\nFrom you\n{}\n-- \nAnn",
            "słowo ".repeat(25)
        ),
        html: Some("<p>Cześć!</p>".into()),
        in_reply_to: Some("<parent@example.com>".into()),
        references: vec!["root@example.com".into(), "parent@example.com".into()],
        priority: Priority::High,
        request_read_receipt: true,
        attachments: vec![
            DraftAttachment {
                filename: "żółw ../x.txt".into(),
                content_type: "text/plain".into(),
                data: b"hello\nworld".to_vec(),
            },
            DraftAttachment {
                filename: "b.bin".into(),
                content_type: "bogus".into(),
                data: vec![0, 1, 2, 255],
            },
        ],
    };
    insta::assert_snapshot!("full_message", build(&d));
}

#[test]
fn bcc_is_not_written_but_is_in_the_envelope() {
    let mut d = draft();
    d.bcc = vec![Address::new("secret@example.net")];
    d.cc = vec![Address::new("carol@example.org")];
    let raw = build(&d);
    assert!(!raw.contains("secret@example.net"));
    assert!(raw.contains("Cc: <carol@example.org>"));
    assert_eq!(
        envelope_recipients(&d),
        ["bob@example.org", "carol@example.org", "secret@example.net"]
    );
}

#[test]
fn envelope_deduplicates_case_insensitively() {
    let mut d = draft();
    d.cc = vec![Address::new("BOB@example.org")];
    d.bcc = vec![
        Address::new("bob@Example.org"),
        Address::new("x@example.org"),
    ];
    assert_eq!(
        envelope_recipients(&d),
        ["bob@example.org", "x@example.org"]
    );
}

#[test]
fn threading_priority_and_receipt_headers() {
    let mut d = draft();
    d.in_reply_to = Some("<p@example.com>".into());
    d.references = vec![
        "r@example.com".into(),
        " <p@example.com> ".into(),
        String::new(),
    ];
    d.priority = Priority::Low;
    d.request_read_receipt = true;
    let raw = build(&d);
    let h = headers(&raw);
    assert!(h.contains("In-Reply-To: <p@example.com>"), "{h}");
    assert!(
        h.contains("References: <r@example.com> <p@example.com>"),
        "{h}"
    );
    assert!(
        h.contains("X-Priority: 5 (Lowest)") && h.contains("Importance: low"),
        "{h}"
    );
    assert!(h.contains("Disposition-Notification-To:"), "{h}");
    assert!(h.contains("ann@example.com"), "{h}");
    d.priority = Priority::High;
    assert!(build(&d).contains("X-Priority: 1 (Highest)"));
}

#[test]
fn structure_alternative_and_mixed() {
    let mut d = draft();
    assert!(build(&d).contains("Content-Type: text/plain"));
    d.html = Some("<p>x</p>\nline".into());
    let alt = build(&d);
    assert!(alt.contains("multipart/alternative"), "{alt}");
    let p = parse_message(alt.as_bytes()).unwrap();
    assert_eq!(p.text, "Hi Bob");
    assert_eq!(
        p.html.as_deref().map(|h| h.replace("\r\n", "\n")),
        Some("<p>x</p>\nline".to_owned())
    );
    d.attachments.push(DraftAttachment {
        filename: "../evil/a b.txt".into(),
        content_type: "TEXT/Plain; charset=x".into(),
        data: b"abc".to_vec(),
    });
    d.attachments.push(DraftAttachment {
        filename: "..".into(),
        content_type: "bad type".into(),
        data: vec![1],
    });
    let mixed = build(&d);
    assert!(mixed.contains("Content-Type: multipart/mixed"), "{mixed}");
    let p = parse_message(mixed.as_bytes()).unwrap();
    assert_eq!(p.text, "Hi Bob");
    let atts: Vec<_> = p
        .attachments
        .iter()
        .map(|a| (a.filename.as_str(), a.content_type.as_str(), a.size))
        .collect();
    assert_eq!(
        atts,
        [
            ("a b.txt", "text/plain", 3),
            ("attachment", "application/octet-stream", 1)
        ]
    );
}

#[test]
fn invalid_drafts_are_rejected() {
    let bad = |d: &Draft, domain: &str| build_message(d, domain, DATE, "u").unwrap_err();
    let mut d = draft();
    d.to.clear();
    assert!(
        matches!(bad(&d, "example.com"), MimeError::InvalidDraft(m) if m.contains("recipients"))
    );
    let mut d = draft();
    d.from = Address::new("not-an-address");
    assert!(matches!(bad(&d, "example.com"), MimeError::InvalidDraft(_)));
    for evil in [
        "a@b.com\r\nBcc: x@y.com",
        "a b@c.com",
        "<a@b.com>",
        "@b.com",
        "a@",
        "a@b.com,c@d.com",
    ] {
        let mut d = draft();
        d.to = vec![Address::new(evil)];
        assert!(
            matches!(bad(&d, "example.com"), MimeError::InvalidDraft(_)),
            "{evil:?}"
        );
    }
    assert!(matches!(bad(&draft(), ""), MimeError::InvalidDraft(_)));
    assert!(matches!(
        bad(&draft(), "ex ample.com"),
        MimeError::InvalidDraft(_)
    ));
    assert!(
        MimeError::InvalidDraft("x".into())
            .to_string()
            .contains("invalid draft")
    );
}

#[test]
fn header_injection_through_text_fields_is_impossible() {
    let mut d = draft();
    d.subject = "Hi\r\nBcc: evil@example.net".into();
    d.from = Address::named("Ann\r\nX-Evil: 1", "ann@example.com");
    d.in_reply_to = Some("a@b>\r\nX-Evil2: 1".into());
    let raw = build(&d);
    let h = headers(&raw);
    assert!(!h.contains("\r\nBcc:") && !h.contains("\r\nX-Evil"), "{h}");
    let p = parse_message(raw.as_bytes()).unwrap();
    assert_eq!(
        tailbox_mime::collapse_whitespace(&p.subject),
        "Hi Bcc: evil@example.net"
    );
}

#[test]
fn unique_token_is_sanitised() {
    let raw = String::from_utf8(build_message(&draft(), "example.com", DATE, "a b/c<d>é").unwrap())
        .unwrap();
    assert!(raw.contains("Message-ID: <abcd@example.com>"), "{raw}");
    let raw =
        String::from_utf8(build_message(&draft(), "example.com", DATE, "<>").unwrap()).unwrap();
    assert!(raw.contains("Message-ID: <0@example.com>"), "{raw}");
}

// ---- format=flowed ----

#[test]
fn flowed_wraps_at_72_and_round_trips() {
    let long = "alpha beta gamma delta ".repeat(10);
    let flowed = flow_text(long.trim_end());
    let lines: Vec<&str> = flowed.split("\r\n").collect();
    assert!(lines.len() >= 3);
    for l in &lines[..lines.len() - 1] {
        assert!(l.ends_with(' '), "soft break keeps its space: {l:?}");
        assert!(l.chars().count() <= FLOWED_WIDTH, "{l:?}");
    }
    assert!(!lines.last().unwrap().ends_with(' '));
    assert_eq!(unflow(&flowed, false), long.trim_end());
}

#[test]
fn flowed_space_stuffs_and_keeps_signature() {
    assert_eq!(
        flow_text(" lead\nFrom here\nFromage\n> q\n-- \nsig"),
        "  lead\r\n From here\r\nFromage\r\n> q\r\n-- \r\nsig"
    );
    assert_eq!(
        unflow(&flow_text(" lead\nFrom here\n-- \nsig"), false),
        " lead\nFrom here\n-- \nsig"
    );
}

#[test]
fn flowed_quotes_keep_prefix_when_wrapped() {
    let text = format!(">> {}", "word ".repeat(30).trim_end());
    let flowed = flow_text(&text);
    for l in flowed.split("\r\n") {
        assert!(l.starts_with(">> "), "{l:?}");
    }
    assert_eq!(unflow(&flowed, false), text);
    assert_eq!(flow_text("> > a\n>\n>b"), ">> a\r\n>\r\n> b");
}

#[test]
fn flowed_handles_long_words_and_trailing_spaces() {
    let word = "x".repeat(200);
    assert_eq!(flow_text(&word), word);
    assert_eq!(
        flow_text(&format!("{word} tail")),
        format!("{word} \r\ntail")
    );
    assert_eq!(flow_text("a   \nb \n"), "a\r\nb\r\n");
    assert_eq!(flow_text("a\r\nb\rc"), "a\r\nb\r\nc");
    assert_eq!(flow_text(""), "");
}

// ---- reply / forward ----

fn original() -> ParsedMessage {
    ParsedMessage {
        message_id: Some("orig@example.com".into()),
        from: Some(Address::named("Ann", "ann@example.com")),
        to: vec![
            Address::new("me@example.com"),
            Address::named("Bob", "bob@example.com"),
        ],
        cc: vec![
            Address::new("CAROL@example.com"),
            Address::new("bob@example.com"),
        ],
        subject: "Plan".into(),
        text: "Line one\n\n> already quoted\nLast\n-- \nAnn's signature".into(),
        references: vec!["root@example.com".into()],
        ..ParsedMessage::default()
    }
}

fn me() -> Address {
    Address::named("Me", "ME@example.com")
}

#[test]
fn reply_basic() {
    let d = reply_draft(&original(), &me(), false, "1 Jan 2024 10:00");
    assert_eq!(d.from, me());
    assert_eq!(d.to, [Address::named("Ann", "ann@example.com")]);
    assert!(d.cc.is_empty() && d.bcc.is_empty());
    assert_eq!(d.subject, "Re: Plan");
    assert_eq!(d.in_reply_to.as_deref(), Some("orig@example.com"));
    assert_eq!(d.references, ["root@example.com", "orig@example.com"]);
    assert_eq!(
        d.body,
        "On 1 Jan 2024 10:00, Ann <ann@example.com> wrote:\n> Line one\n>\n>> already quoted\n> Last\n\n"
    );
    assert!(!d.request_read_receipt && d.html.is_none() && d.attachments.is_empty());
}

#[test]
fn reply_all_removes_own_and_duplicates() {
    let d = reply_draft(&original(), &me(), true, "");
    assert_eq!(d.to, [Address::named("Ann", "ann@example.com")]);
    assert_eq!(
        d.cc,
        [
            Address::named("Bob", "bob@example.com"),
            Address::new("CAROL@example.com")
        ]
    );
    assert!(d.body.starts_with("Ann <ann@example.com> wrote:\n"));
}

#[test]
fn reply_prefers_reply_to_and_never_duplicates_to_in_cc() {
    let mut o = original();
    o.reply_to = vec![
        Address::new("list@example.org"),
        Address::new("bob@example.com"),
    ];
    let d = reply_draft(&o, &me(), true, "d");
    assert_eq!(d.to, o.reply_to);
    assert_eq!(d.cc, [Address::new("CAROL@example.com")]);
}

#[test]
fn reply_to_own_message_goes_to_original_recipients() {
    let mut o = original();
    o.from = Some(Address::new("me@example.com"));
    let d = reply_draft(&o, &me(), false, "d");
    assert_eq!(d.to, [Address::named("Bob", "bob@example.com")]);
    // a note to self stays possible
    let mut o = original();
    o.from = Some(Address::new("me@example.com"));
    o.to.clear();
    assert_eq!(
        reply_draft(&o, &me(), false, "d").to,
        [Address::new("me@example.com")]
    );
}

#[test]
fn reply_subject_does_not_stack() {
    for (subject, expected) in [
        ("Plan", "Re: Plan"),
        ("Re: Plan", "Re: Plan"),
        ("RE: Plan", "RE: Plan"),
        ("Odp: Plan", "Odp: Plan"),
        ("Re[2]: Plan", "Re[2]: Plan"),
        ("Fwd: Plan", "Re: Fwd: Plan"),
        ("Real plan", "Re: Real plan"),
        ("", "Re: "),
    ] {
        let mut o = original();
        o.subject = subject.into();
        assert_eq!(
            reply_draft(&o, &me(), false, "").subject,
            expected,
            "{subject:?}"
        );
    }
}

#[test]
fn reply_references_chain() {
    let mut o = original();
    o.references.clear();
    o.in_reply_to = vec!["parent@example.com".into()];
    assert_eq!(
        reply_draft(&o, &me(), false, "").references,
        ["parent@example.com", "orig@example.com"]
    );
    o.message_id = None;
    o.in_reply_to.clear();
    let d = reply_draft(&o, &me(), false, "");
    assert!(d.references.is_empty() && d.in_reply_to.is_none());
    o.message_id = Some("orig@example.com".into());
    o.references = (0..30).map(|i| format!("r{i}@example.com")).collect();
    let d = reply_draft(&o, &me(), false, "");
    assert_eq!(d.references.len(), MAX_REFERENCES);
    assert_eq!(d.references[0], "r0@example.com");
    assert_eq!(
        d.references.last().map(String::as_str),
        Some("orig@example.com")
    );
    o.references = vec!["orig@example.com".into()];
    assert_eq!(
        reply_draft(&o, &me(), false, "").references,
        ["orig@example.com"]
    );
}

#[test]
fn reply_without_sender_or_text() {
    let o = ParsedMessage::default();
    let d = reply_draft(&o, &me(), true, "");
    assert_eq!(d.to, Vec::<Address>::new());
    assert_eq!(d.body, "someone wrote:\n\n");
}

#[test]
fn reply_draft_builds() {
    let d = reply_draft(&original(), &me(), true, "1 Jan 2024");
    let raw = build_message(&d, "example.com", DATE, "r1").unwrap();
    let p = parse_message(&raw).unwrap();
    assert_eq!(p.in_reply_to, ["orig@example.com"]);
    assert_eq!(p.subject, "Re: Plan");
    assert!(
        p.text
            .starts_with("On 1 Jan 2024, Ann <ann@example.com> wrote:\n> Line one")
    );
}

#[test]
fn forward_basic() {
    let d = forward_draft(&original(), &me(), "1 Jan 2024");
    assert_eq!(d.subject, "Fwd: Plan");
    assert!(d.to.is_empty() && d.in_reply_to.is_none() && d.references.is_empty());
    assert_eq!(
        d.body,
        "\n\n---------- Forwarded message ----------\nFrom: Ann <ann@example.com>\nDate: 1 Jan 2024\nSubject: Plan\n\
         To: me@example.com, Bob <bob@example.com>\nCc: CAROL@example.com, bob@example.com\n\n\
         Line one\n\n> already quoted\nLast\n-- \nAnn's signature\n"
    );
}

#[test]
fn forward_subject_and_optional_lines() {
    for (subject, expected) in [
        ("Fwd: Plan", "Fwd: Plan"),
        ("FW: Plan", "FW: Plan"),
        ("Re: Plan", "Fwd: Re: Plan"),
        ("Plan", "Fwd: Plan"),
    ] {
        let mut o = original();
        o.subject = subject.into();
        assert_eq!(forward_draft(&o, &me(), "").subject, expected);
    }
    let o = ParsedMessage {
        text: "t".into(),
        ..ParsedMessage::default()
    };
    let d = forward_draft(&o, &me(), "");
    assert_eq!(
        d.body,
        "\n\n---------- Forwarded message ----------\nSubject: \n\nt\n"
    );
}

#[test]
fn draft_message_may_have_no_recipients_but_not_bad_addresses() {
    let mut d = draft();
    d.to.clear();
    assert!(build_message(&d, "example.com", DATE, "u1").is_err());
    let raw = build_draft_message(&d, "example.com", DATE, "u1").unwrap();
    let parsed = parse_message(&raw).unwrap();
    assert_eq!(parsed.subject, "Hello");
    assert_eq!(parsed.to.len(), 0);
    d.to = vec![Address::new("not an address")];
    assert!(build_draft_message(&d, "example.com", DATE, "u1").is_err());
}

#[test]
fn saved_draft_keeps_bcc_but_sent_message_does_not() {
    let mut d = draft();
    d.bcc = vec![Address::new("secret@example.net")];
    let saved = build_draft_message(&d, "example.com", DATE, "u1").unwrap();
    let parsed = parse_message(&saved).unwrap();
    assert_eq!(parsed.bcc, vec![Address::new("secret@example.net")]);
    let sent = build_message(&d, "example.com", DATE, "u1").unwrap();
    assert_eq!(parse_message(&sent).unwrap().bcc, Vec::<Address>::new());
}
