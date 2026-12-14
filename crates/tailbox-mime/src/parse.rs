//! Parsing of received messages: [`parse_message`], [`summarize`] and [`index_text`].

use crate::error::MimeError;
use crate::quote::{Block, split_quotes};
use crate::text::{collapse_whitespace, html_to_text, tidy, unflow};
use mail_parser::{AddressList, Message, MessageParser, MessagePart, PartKind};
use std::borrow::Cow;
use tailbox_core::{
    Address, AttachmentMeta, Flags, MessageId, MessageSummary, PREVIEW_MAX_CHARS, ParsedMessage,
    Priority, Timestamp,
};

/// Column width used when HTML has to be converted to the stored plain-text body.
pub const HTML_TEXT_WIDTH: usize = 78;

/// File name used when an attachment has no usable name and its type gives no hint.
pub const FALLBACK_ATTACHMENT_NAME: &str = "attachment";

const MAX_FILENAME_CHARS: usize = 200;
/// Characters of a text part decoded for a list preview.
const PREVIEW_SCAN_CHARS: usize = 4_000;

fn open(raw: &[u8]) -> Result<Message<'_>, MimeError> {
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Err(MimeError::Empty);
    }
    MessageParser::new().parse(raw).ok_or(MimeError::Unparsable)
}

/// Parse a complete RFC 5322 message.
///
/// Never panics. Broken input yields a best-effort result; only input that is empty (or only
/// whitespace) gives [`MimeError::Empty`]. Charsets (including unknown ones, which fall back to
/// UTF-8), RFC 2047 words and RFC 2231 file names are decoded. `text` is the `text/plain` part
/// (decoded from `format=flowed`) or, when there is none, the HTML converted with
/// [`html_to_text`]; `html` is the raw HTML part. Message ids are returned without angle
/// brackets, the date as UTC milliseconds (`None` when missing or unparsable).
///
/// ```
/// use tailbox_mime::parse_message;
/// let raw = b"From: =?UTF-8?Q?Za=C5=BC=C3=B3=C5=82=C4=87?= <z@example.com>\r\n\
///             To: a@example.com, B <b@example.com>\r\n\
///             Subject: Hi\r\nMessage-ID: <1@example.com>\r\n\
///             Date: Thu, 01 Jan 1970 00:00:10 +0000\r\n\r\nHello\r\n";
/// let m = parse_message(raw).unwrap();
/// assert_eq!(m.from.unwrap().name.as_deref(), Some("Zażółć"));
/// assert_eq!(m.to.len(), 2);
/// assert_eq!(m.message_id.as_deref(), Some("1@example.com"));
/// assert_eq!(m.date.unwrap().as_millis(), 10_000);
/// assert_eq!(m.text, "Hello");
/// ```
pub fn parse_message(raw: &[u8]) -> Result<ParsedMessage, MimeError> {
    let msg = open(raw)?;
    Ok(ParsedMessage {
        message_id: msg.message_id().and_then(clean_id),
        in_reply_to: ids(msg.in_reply_to()),
        references: ids(msg.references()),
        from: first_from(&msg),
        reply_to: addresses(msg.reply_to()),
        to: addresses(msg.to()),
        cc: addresses(msg.cc()),
        bcc: addresses(msg.bcc()),
        subject: single_line(msg.subject().unwrap_or_default()),
        date: date(&msg),
        priority: priority(&msg),
        text: body_text(&msg, None, true),
        html: body_html(&msg),
        attachments: attachments(&msg),
    })
}

/// Build the message-list row from a header block or a whole message.
///
/// Only what the list needs is decoded: the preview is made from the first part of the text
/// (quoted lines, attribution lines and the signature are skipped, whitespace is collapsed,
/// at most [`PREVIEW_MAX_CHARS`] characters). `date` falls back to `internal_date` when the
/// `Date` header is missing or invalid. Garbage or empty input yields a row with empty fields.
///
/// `thread_key` is the lowercase root `Message-ID` (first `References` entry, else
/// `In-Reply-To`, else the message's own id) or, when the message has none of them,
/// `subject:` followed by [`normalize_subject`] (empty when there is no subject either).
///
/// ```
/// use tailbox_core::{AccountId, Flags, MessageId, Timestamp};
/// use tailbox_mime::summarize;
/// let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 7);
/// let raw = b"From: x@example.com\r\nSubject: Re: Plan\r\nReferences: <Root@Example.com> <b@example.com>\r\n\r\nSure.\r\n> old\r\n";
/// let s = summarize(id, raw, Flags::SEEN, 123, Timestamp::from_secs(5));
/// assert_eq!(s.thread_key, "root@example.com");
/// assert_eq!(s.preview, "Sure.");
/// assert_eq!(s.date, Timestamp::from_secs(5));
/// ```
pub fn summarize(
    id: MessageId,
    header_or_raw: &[u8],
    flags: Flags,
    size: u32,
    internal_date: Timestamp,
) -> MessageSummary {
    let Ok(msg) = open(header_or_raw) else {
        return MessageSummary {
            id,
            from: None,
            to: Vec::new(),
            subject: String::new(),
            date: internal_date,
            flags,
            preview: String::new(),
            has_attachments: false,
            size,
            thread_key: String::new(),
        };
    };
    let subject = single_line(msg.subject().unwrap_or_default());
    let thread_key = thread_key(&msg, &subject);
    MessageSummary {
        id,
        from: first_from(&msg),
        to: addresses(msg.to()),
        subject,
        date: date(&msg).unwrap_or(internal_date),
        flags,
        preview: preview(&body_text(&msg, Some(PREVIEW_SCAN_CHARS), false)),
        has_attachments: attachments(&msg).iter().any(|a| !a.inline),
        size,
        thread_key,
    }
}

/// Text handed to the full-text indexer.
///
/// ```
/// use tailbox_mime::index_text;
/// let t = index_text(b"Subject: x\r\n\r\nbody text\r\n");
/// assert_eq!(t.body, "body text");
/// assert_eq!(t.attachment_names, "");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexText {
    /// The plain-text body (HTML converted when there is no `text/plain`), quotes included.
    pub body: String,
    /// Real file names of the attachments (no fallback names), separated by single spaces.
    pub attachment_names: String,
}

/// Extract the body text and attachment names for the search index.
///
/// Never fails: unparsable input gives an empty [`IndexText`].
///
/// ```
/// use tailbox_mime::index_text;
/// let raw = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhello\r\n--b\r\nContent-Type: application/pdf; name=\"Faktura 1.pdf\"\r\nContent-Disposition: attachment\r\n\r\nxx\r\n--b--\r\n";
/// let t = index_text(raw);
/// assert_eq!(t.body, "hello");
/// assert_eq!(t.attachment_names, "Faktura 1.pdf");
/// ```
pub fn index_text(raw: &[u8]) -> IndexText {
    let Ok(msg) = open(raw) else {
        return IndexText::default();
    };
    let names: Vec<String> = msg
        .attachments()
        .filter_map(|p| p.attachment_name().and_then(sanitize_filename))
        .collect();
    IndexText {
        body: body_text(&msg, None, false),
        attachment_names: names.join(" "),
    }
}

/// Make a file name safe to use: keep the last path component (both `/` and `\` separate),
/// remove control and bidirectional-override characters, trim and cut to 200 characters.
/// Returns `None` when nothing usable is left (empty, `.` or `..`).
///
/// ```
/// use tailbox_mime::sanitize_filename;
/// assert_eq!(sanitize_filename("../../etc/passwd").as_deref(), Some("passwd"));
/// assert_eq!(sanitize_filename("C:\\dir\\a.txt").as_deref(), Some("a.txt"));
/// assert_eq!(sanitize_filename(".."), None);
/// ```
pub fn sanitize_filename(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .take(MAX_FILENAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    (!cleaned.chars().all(|c| c == '.')).then(|| cleaned.to_owned())
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Invisible characters that let a sender disguise text: bidi controls (U+202A-202E,
/// U+2066-2069, LRM, RLM, ALM), zero-width characters (U+200B-200D, U+2060, BOM) and the soft
/// hyphen.
fn is_invisible_format(c: char) -> bool {
    is_bidi_control(c)
        || matches!(
            c,
            '\u{061c}' | '\u{00ad}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}'
        )
}

/// Make text from an untrusted header (subject, display name) safe to show on one line:
/// control characters and the line/paragraph separators U+2028/2029 become spaces, bidi
/// overrides and zero-width characters are dropped, the result is trimmed. Without this a
/// name like `\u{202e}moc.knab@oof` is displayed reversed and `"ceo@bank.com"` tricks are
/// harder to spot.
///
/// ```
/// use tailbox_mime::strip_untrusted_display;
/// assert_eq!(strip_untrusted_display("a\u{202e}b\u{200b}c\nd"), "abc d");
/// ```
pub fn strip_untrusted_display(s: &str) -> String {
    s.chars()
        .filter(|c| !is_invisible_format(*c))
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Strip reply/forward prefixes and normalise a subject for thread matching: removes any
/// number of `Re:`, `Fwd:`, `Fw:`, `Odp:`, `Aw:`, `Sv:`, `Antw:`, `Wg:`, `Tr:`, `Pd:` prefixes (also
/// `Re[2]:`), collapses whitespace and lowercases.
///
/// ```
/// use tailbox_mime::normalize_subject;
/// assert_eq!(normalize_subject("Re: RE: Odp:  Fwd: Lunch  plan"), "lunch plan");
/// assert_eq!(normalize_subject("Real estate"), "real estate");
/// ```
pub fn normalize_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    while let Some((_, after)) = leading_prefix(rest) {
        rest = after.trim_start();
    }
    collapse_whitespace(rest).to_lowercase()
}

/// Reply or forward prefix kinds recognised in subjects.
pub(crate) const REPLY_PREFIXES: [&str; 5] = ["re", "odp", "aw", "sv", "antw"];
pub(crate) const FORWARD_PREFIXES: [&str; 5] = ["fwd", "fw", "wg", "tr", "pd"];

/// The first prefix of `subject` (`Re:`, `Fwd:`, `Re[3]:` ...) and the text after it.
pub(crate) fn leading_prefix(subject: &str) -> Option<(&'static str, &str)> {
    let s = subject.trim_start();
    let word_end = s
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(s.len());
    let word = s[..word_end].to_ascii_lowercase();
    let known = REPLY_PREFIXES
        .iter()
        .chain(FORWARD_PREFIXES.iter())
        .find(|p| **p == word)?;
    let mut rest = &s[word_end..];
    if let Some(inner) = rest.strip_prefix(['[', '(']) {
        let digits = inner.find(|c: char| !c.is_ascii_digit())?;
        if digits == 0 || !matches!(inner[digits..].chars().next(), Some(']' | ')')) {
            return None;
        }
        rest = &inner[digits + 1..];
    }
    let rest = rest.trim_start_matches(' ').strip_prefix(':')?;
    Some((known, rest))
}

fn thread_key(msg: &Message<'_>, subject: &str) -> String {
    let root = ids(msg.references())
        .into_iter()
        .next()
        .or_else(|| ids(msg.in_reply_to()).into_iter().next())
        .or_else(|| msg.message_id().and_then(clean_id));
    if let Some(root) = root {
        return root.to_lowercase();
    }
    let normalized = normalize_subject(subject);
    if normalized.is_empty() {
        String::new()
    } else {
        format!("subject:{normalized}")
    }
}

fn preview(text: &str) -> String {
    let blocks = split_quotes(text);
    let pick = |wanted: fn(&Block) -> bool| {
        blocks
            .iter()
            .filter(|b| wanted(b))
            .map(Block::text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    // the author's own words first; a message that only quotes still gets a preview
    let mut source = pick(|b| matches!(b, Block::Text(_)));
    if source.trim().is_empty() {
        source = pick(|b| !matches!(b, Block::Signature(_)));
    }
    let collapsed = collapse_whitespace(&source);
    collapsed
        .chars()
        .take(PREVIEW_MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn single_line(s: &str) -> String {
    strip_untrusted_display(s)
}

fn clean_id(raw: &str) -> Option<String> {
    let id = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    (!id.is_empty()).then(|| id.to_owned())
}

fn ids(list: Option<mail_parser::TextList<'_>>) -> Vec<String> {
    list.map(|l| l.iter().filter_map(clean_id).collect())
        .unwrap_or_default()
}

fn address(name: Option<&str>, email: Option<&str>) -> Option<Address> {
    let email = email?.trim();
    if email.is_empty() {
        return None;
    }
    let name = name.map(single_line).filter(|n| !n.is_empty());
    Some(Address {
        name,
        email: email.to_owned(),
    })
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<Address> {
    list.map(|l| {
        l.mailboxes()
            .filter_map(|m| address(m.name(), m.address()))
            .collect()
    })
    .unwrap_or_default()
}

/// The first mailbox of the first `From` field (a message with several `From` fields is invalid;
/// the first one is the most likely to be the real sender).
fn first_from(msg: &Message<'_>) -> Option<Address> {
    let mailbox = msg.all_from().next()?.first()?;
    address(mailbox.name(), mailbox.address())
}

fn date(msg: &Message<'_>) -> Option<Timestamp> {
    msg.date().map(|d| Timestamp::from_secs(d.to_timestamp()))
}

fn priority(msg: &Message<'_>) -> Priority {
    let headers = msg.headers();
    let value = |name: &str| {
        headers.get(name).map(|h| {
            String::from_utf8_lossy(h.raw_value())
                .trim()
                .to_ascii_lowercase()
        })
    };
    if let Some(v) = value("X-Priority") {
        match v.chars().next() {
            Some('1' | '2') => return Priority::High,
            Some('4' | '5') => return Priority::Low,
            _ => {}
        }
    }
    match value("Importance").as_deref() {
        Some("high") => return Priority::High,
        Some("low") => return Priority::Low,
        _ => {}
    }
    match value("Priority").as_deref() {
        Some("urgent") => Priority::High,
        Some("non-urgent") => Priority::Low,
        _ => Priority::Normal,
    }
}

/// Plain text of the text body. `limit` bounds the decoded characters per part (list previews).
fn body_text(msg: &Message<'_>, limit: Option<usize>, reading: bool) -> String {
    let mut pieces: Vec<String> = Vec::new();
    for part in msg.text_body() {
        let piece = match part.kind() {
            PartKind::Text => plain_part(&part, limit),
            PartKind::Html => html_part(&part, limit, reading),
            _ => continue,
        };
        if !piece.trim().is_empty() {
            pieces.push(piece);
        }
    }
    pieces.join("\n\n")
}

fn part_str<'m>(part: &MessagePart<'m>, limit: Option<usize>) -> Cow<'m, str> {
    let text = match limit {
        Some(n) => part.text_prefix(n),
        None => part.text(),
    };
    text.unwrap_or_default()
}

fn plain_part(part: &MessagePart<'_>, limit: Option<usize>) -> String {
    let text = part_str(part, limit);
    let ct = part.content_type();
    let flowed = ct.is_some_and(|c| {
        c.attribute("format")
            .is_some_and(|f| f.eq_ignore_ascii_case("flowed"))
    });
    let text = if flowed {
        let del_sp = ct.is_some_and(|c| {
            c.attribute("delsp")
                .is_some_and(|f| f.eq_ignore_ascii_case("yes"))
        });
        unflow(&text, del_sp)
    } else {
        text.replace("\r\n", "\n").replace('\r', "\n")
    };
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// `reading`: the full conversion for the reader (tables, footnotes). Otherwise (previews, search
/// index) the cheap tag stripper of the parser is used: no markup noise, much faster.
fn html_part(part: &MessagePart<'_>, limit: Option<usize>, reading: bool) -> String {
    let html = part_str(part, limit.map(|n| n.saturating_mul(HTML_SCAN_FACTOR)));
    if reading {
        html_to_text(&html, HTML_TEXT_WIDTH)
    } else {
        tidy(&mail_parser::html_to_text(&html))
    }
}

/// A preview of HTML needs more source characters than text because of markup.
const HTML_SCAN_FACTOR: usize = 8;

fn body_html(msg: &Message<'_>) -> Option<String> {
    let parts: Vec<String> = msg
        .html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.html_utf8())
        .map(Cow::into_owned)
        .filter(|h| !h.trim().is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn attachments(msg: &Message<'_>) -> Vec<AttachmentMeta> {
    msg.attachments()
        .filter(|part| !is_multipart(part))
        .map(|part| attachment_meta(&part))
        .collect()
}

/// Containers that the parser could not open (no boundary, cut off) are not attachments.
fn is_multipart(part: &MessagePart<'_>) -> bool {
    part.is_multipart()
        || part
            .content_type()
            .is_some_and(|c| c.ctype().eq_ignore_ascii_case("multipart"))
}

fn attachment_meta(part: &MessagePart<'_>) -> AttachmentMeta {
    let content_type = part
        .content_type()
        .map(|c| match c.subtype() {
            Some(sub) => format!("{}/{sub}", c.ctype()),
            None => c.ctype().to_owned(),
        })
        .map_or_else(
            || "application/octet-stream".to_owned(),
            |s| s.to_ascii_lowercase(),
        );
    let filename = part
        .attachment_name()
        .and_then(sanitize_filename)
        .unwrap_or_else(|| fallback_name(&content_type));
    AttachmentMeta {
        filename,
        size: if part.is_message() {
            part.raw_body().len()
        } else {
            part.decoded_len()
        },
        content_id: part.content_id().and_then(clean_id),
        inline: part.is_inline(),
        content_type,
    }
}

fn fallback_name(content_type: &str) -> String {
    let ext = match content_type {
        "message/rfc822" => "eml",
        "text/calendar" => "ics",
        "text/plain" | "message/delivery-status" => "txt",
        "text/html" => "html",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        _ => return FALLBACK_ATTACHMENT_NAME.to_owned(),
    };
    format!("{FALLBACK_ATTACHMENT_NAME}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::AccountId;

    fn mid() -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, 1)
    }

    fn parse(headers: &str, body: &str) -> ParsedMessage {
        parse_message(format!("{headers}\r\n\r\n{body}").as_bytes()).unwrap()
    }

    #[test]
    fn priority_headers() {
        let p = |h: &str| parse(h, "x").priority;
        assert_eq!(p("X-Priority: 2"), Priority::High);
        assert_eq!(p("X-Priority: 4 (Low)"), Priority::Low);
        assert_eq!(p("X-Priority: 5"), Priority::Low);
        assert_eq!(p("X-Priority: 3"), Priority::Normal);
        assert_eq!(p("Importance: High"), Priority::High);
        assert_eq!(p("Importance: low"), Priority::Low);
        assert_eq!(p("Importance: normal"), Priority::Normal);
        assert_eq!(p("Priority: urgent"), Priority::High);
        assert_eq!(p("Priority: non-urgent"), Priority::Low);
        assert_eq!(p("Priority: normal"), Priority::Normal);
        assert_eq!(p("Subject: none"), Priority::Normal);
        // X-Priority wins over Importance
        assert_eq!(p("X-Priority: 1\r\nImportance: low"), Priority::High);
    }

    #[test]
    fn subject_normalisation() {
        assert_eq!(
            normalize_subject("  Re: re[2]: FW: Odp: Aw: Sv: Antw: WG: TR: PD: Hi   There "),
            "hi there"
        );
        assert_eq!(normalize_subject("Re(3): x"), "x");
        assert_eq!(normalize_subject("Re[x]: x"), "re[x]: x");
        assert_eq!(normalize_subject("Re[]: x"), "re[]: x");
        assert_eq!(normalize_subject("Re [2]: x"), "re [2]: x");
        assert_eq!(normalize_subject("Re  : x"), "x");
        assert_eq!(normalize_subject("Resume: x"), "resume: x");
        assert_eq!(normalize_subject("Re:"), "");
        assert_eq!(normalize_subject(""), "");
        assert_eq!(normalize_subject("Zażółć"), "zażółć");
    }

    #[test]
    fn thread_key_falls_back_to_subject() {
        let s = |raw: &str| {
            summarize(
                mid(),
                raw.as_bytes(),
                Flags::EMPTY,
                0,
                Timestamp::from_secs(0),
            )
            .thread_key
        };
        assert_eq!(
            s("Subject: Re: Fwd: Lunch plan\r\n\r\nx"),
            "subject:lunch plan"
        );
        assert_eq!(s("Subject: Re:\r\n\r\nx"), "");
        assert_eq!(s("In-Reply-To: <A@B>\r\nSubject: s\r\n\r\nx"), "a@b");
        assert_eq!(
            s("Message-ID: <Own@Host>\r\nIn-Reply-To:\r\n\r\nx"),
            "own@host"
        );
        assert_eq!(s("References: <>\r\nMessage-ID: <z@h>\r\n\r\nx"), "z@h");
    }

    #[test]
    fn summarize_of_garbage_uses_defaults() {
        let s = summarize(mid(), b"  \r\n", Flags::SEEN, 42, Timestamp::from_secs(7));
        assert_eq!(s.date, Timestamp::from_secs(7));
        assert_eq!((s.size, s.flags), (42, Flags::SEEN));
        assert!(
            s.from.is_none() && s.to.is_empty() && s.subject.is_empty() && s.preview.is_empty()
        );
        assert!(!s.has_attachments && s.thread_key.is_empty());
    }

    #[test]
    fn preview_is_collapsed_and_capped() {
        let long = "word ".repeat(100);
        let s = summarize(
            mid(),
            format!("Subject: s\r\n\r\n  {long}\r\n").as_bytes(),
            Flags::EMPTY,
            0,
            Timestamp::from_secs(0),
        );
        assert_eq!(s.preview.chars().count(), PREVIEW_MAX_CHARS - 1); // cut after a space, then trimmed
        assert!(s.preview.starts_with("word word"));
        let s = summarize(
            mid(),
            "Subject: s\r\n\r\n".as_bytes(),
            Flags::EMPTY,
            0,
            Timestamp::from_secs(0),
        );
        assert_eq!(s.preview, "");
    }

    #[test]
    fn delsp_flowed_text() {
        let m = parse(
            "Content-Type: text/plain; format=flowed; delsp=yes",
            "abc \r\ndef",
        );
        assert_eq!(m.text, "abcdef");
        let m = parse("Content-Type: text/plain; format=Flowed", "abc \r\ndef");
        assert_eq!(m.text, "abc def");
    }

    #[test]
    fn attachment_types_and_fallback_names() {
        let part = |ct: &str| {
            format!("--b\r\nContent-Type: {ct}\r\nContent-Disposition: attachment\r\n\r\ndata\r\n")
        };
        let types = [
            "text/html",
            "text/plain",
            "application/zip",
            "image/png",
            "image/jpeg",
            "image/gif",
            "application/pdf",
            "weird",
        ];
        let body: String = types.iter().map(|t| part(t)).collect::<String>() + "--b--\r\n";
        let m = parse("Content-Type: multipart/mixed; boundary=b", &body);
        let names: Vec<&str> = m.attachments.iter().map(|a| a.filename.as_str()).collect();
        assert_eq!(
            names,
            [
                "attachment.html",
                "attachment.txt",
                "attachment.zip",
                "attachment.png",
                "attachment.jpg",
                "attachment.gif",
                "attachment.pdf",
                "attachment"
            ]
        );
        assert_eq!(m.attachments[7].content_type, "weird");
    }

    #[test]
    fn attachment_without_content_type() {
        let m = parse(
            "Content-Type: multipart/mixed; boundary=b",
            "--b\r\nContent-Type: text/plain\r\n\r\nbody\r\n--b\r\nContent-Disposition: attachment; filename=x.bin\r\n\r\nzz\r\n--b--\r\n",
        );
        assert_eq!(m.text, "body");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].filename, "x.bin");
    }

    #[test]
    fn index_text_keeps_real_names_only() {
        let t = index_text(b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: image/png\r\nContent-Disposition: attachment\r\n\r\nx\r\n--b\r\nContent-Type: image/png; name=\"a.png\"\r\nContent-Disposition: attachment\r\n\r\nx\r\n--b--\r\n");
        assert_eq!(t.body, "hi");
        assert_eq!(t.attachment_names, "a.png");
        assert_eq!(index_text(b""), IndexText::default());
    }

    #[test]
    fn filename_sanitising() {
        assert_eq!(sanitize_filename("a/b\\c.txt").as_deref(), Some("c.txt"));
        assert_eq!(
            sanitize_filename("  spaced name.txt \u{7}").as_deref(),
            Some("spaced name.txt")
        );
        assert_eq!(sanitize_filename(".hidden").as_deref(), Some(".hidden"));
        for bad in ["", ".", "..", "...", "a/", "dir\\", " ", "\u{202e}"] {
            assert_eq!(sanitize_filename(bad), None, "{bad:?}");
        }
        assert_eq!(
            sanitize_filename(&"x".repeat(500)).map(|s| s.chars().count()),
            Some(MAX_FILENAME_CHARS)
        );
    }

    #[test]
    fn address_without_mailbox_is_skipped() {
        let m = parse("From: undisclosed\r\nTo: <>, a@example.com", "x");
        assert_eq!(m.from, None);
        assert_eq!(m.to, [Address::new("a@example.com")]);
    }
}
