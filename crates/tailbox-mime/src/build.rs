//! Building outgoing messages and reply/forward drafts.
//!
//! Everything here is pure: the caller passes the date and a unique token, nothing reads the
//! clock or a random source, so the same input always gives the same bytes.

use crate::error::MimeError;
use crate::parse::{
    FALLBACK_ATTACHMENT_NAME, FORWARD_PREFIXES, REPLY_PREFIXES, leading_prefix, sanitize_filename,
};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as BAddress;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::MimePart;
use std::collections::HashSet;
use std::fmt::Write as _;
use tailbox_core::{Address, Draft, DraftAttachment, ParsedMessage, Priority, Timestamp};

/// Maximum line length (in characters, including quote markers) of `format=flowed` output.
pub const FLOWED_WIDTH: usize = 72;

/// Longest `References` chain written; older entries in the middle are dropped.
pub const MAX_REFERENCES: usize = 20;

/// Serialise a [`Draft`] to RFC 5322 bytes (CRLF line endings), ready for SMTP `DATA`.
///
/// - `Bcc` is **not** written; use [`envelope_recipients`] for the SMTP envelope.
/// - The plain-text body is written as `text/plain; charset=utf-8; format=flowed`
///   (see [`flow_text`]); the transfer encoding (7bit, quoted-printable or base64) is chosen by
///   the builder. With `html` a `multipart/alternative` is written, with attachments the whole
///   is wrapped in `multipart/mixed`.
/// - `Message-ID` is `<unique@message_id_domain>`; `unique` should consist of `[A-Za-z0-9._-]`
///   (other characters are dropped) and be different for every message. MIME boundaries are
///   derived from `unique` as well. `date` is written as the `Date` header (UTC, second
///   resolution).
/// - Also written: `In-Reply-To`, `References`, `X-Priority` and `Importance` (not for normal
///   priority), `Disposition-Notification-To` (the sender) when a read receipt is requested.
///
/// Fails with [`MimeError::InvalidDraft`] when the sender or an address is not a plain
/// `local@domain` (this prevents header injection), when there is no recipient, or when the
/// domain is empty or contains characters other than letters, digits, `.` and `-`.
///
/// ```
/// use tailbox_core::{Address, Draft, Timestamp};
/// use tailbox_mime::{build_message, parse_message};
/// let draft = Draft {
///     from: Address::named("Ann", "ann@example.com"),
///     to: vec![Address::new("bob@example.org")],
///     bcc: vec![Address::new("secret@example.net")],
///     subject: "Cześć".into(),
///     body: "Hello Bob".into(),
///     ..Draft::default()
/// };
/// let bytes = build_message(&draft, "example.com", Timestamp::from_secs(1_700_000_000), "u1").unwrap();
/// let text = String::from_utf8_lossy(&bytes);
/// assert!(text.contains("Message-ID: <u1@example.com>"));
/// assert!(!text.contains("secret@example.net"));
/// let parsed = parse_message(&bytes).unwrap();
/// assert_eq!(parsed.subject, "Cześć");
/// assert_eq!(parsed.text, "Hello Bob");
/// ```
pub fn build_message(
    draft: &Draft,
    message_id_domain: &str,
    date: Timestamp,
    unique: &str,
) -> Result<Vec<u8>, MimeError> {
    validate(draft, message_id_domain, true)?;
    build_validated(draft, message_id_domain, date, unique, false)
}

/// Like [`build_message`] but for a message that is saved, not sent: it may have no
/// recipients yet (an unfinished draft). Addresses that are present must still be plain
/// `local@domain`. Unlike [`build_message`] it keeps the `Bcc` header, so reopening a draft
/// does not lose the hidden recipients (a draft is never transmitted; the SMTP envelope comes
/// from [`envelope_recipients`]).
///
/// ```
/// use tailbox_core::{Address, Draft, Timestamp};
/// use tailbox_mime::{build_draft_message, parse_message};
/// let draft = Draft {
///     from: Address::new("ann@example.com"),
///     subject: "Later".into(),
///     ..Draft::default()
/// };
/// let bytes = build_draft_message(&draft, "example.com", Timestamp::from_secs(0), "d1").unwrap();
/// assert_eq!(parse_message(&bytes).unwrap().subject, "Later");
/// ```
pub fn build_draft_message(
    draft: &Draft,
    message_id_domain: &str,
    date: Timestamp,
    unique: &str,
) -> Result<Vec<u8>, MimeError> {
    validate(draft, message_id_domain, false)?;
    build_validated(draft, message_id_domain, date, unique, true)
}

fn build_validated(
    draft: &Draft,
    message_id_domain: &str,
    date: Timestamp,
    unique: &str,
    with_bcc: bool,
) -> Result<Vec<u8>, MimeError> {
    let token = id_token(unique);
    let seed = fnv1a(unique.as_bytes());

    let mut builder = MessageBuilder::new()
        .from(to_builder(&draft.from))
        .subject(single_line(&draft.subject))
        .date(date.as_secs())
        .message_id(format!("{token}@{message_id_domain}"));
    if !draft.to.is_empty() {
        builder = builder.to(builder_list(&draft.to));
    }
    if !draft.cc.is_empty() {
        builder = builder.cc(builder_list(&draft.cc));
    }
    // Only a saved draft keeps its Bcc list; a message that is sent never carries it.
    if with_bcc && !draft.bcc.is_empty() {
        builder = builder.bcc(builder_list(&draft.bcc));
    }
    if let Some(parent) = draft
        .in_reply_to
        .as_deref()
        .map(clean_id)
        .filter(|p| !p.is_empty())
    {
        builder = builder.in_reply_to(parent);
    }
    let refs: Vec<String> = draft
        .references
        .iter()
        .map(|r| clean_id(r))
        .filter(|r| !r.is_empty())
        .collect();
    if !refs.is_empty() {
        builder = builder.references(refs);
    }
    match draft.priority {
        Priority::High => {
            builder = builder
                .header("X-Priority", Raw::new("1 (Highest)"))
                .header("Importance", Raw::new("high"));
        }
        Priority::Low => {
            builder = builder
                .header("X-Priority", Raw::new("5 (Lowest)"))
                .header("Importance", Raw::new("low"));
        }
        Priority::Normal => {}
    }
    if draft.request_read_receipt {
        builder = builder.header("Disposition-Notification-To", to_builder(&draft.from));
    }

    let body = body_part(draft, seed);
    let root = if draft.attachments.is_empty() {
        body
    } else {
        let mut parts = vec![body];
        parts.extend(draft.attachments.iter().map(attachment_part));
        multipart("mixed", seed, parts)
    };
    builder
        .body(root)
        .write_to_vec()
        .map_err(|e| MimeError::Build(e.to_string()))
}

/// Addresses for the SMTP envelope: `To`, `Cc` and `Bcc` in that order, duplicates (compared
/// case-insensitively) removed.
///
/// ```
/// use tailbox_core::{Address, Draft};
/// let d = Draft {
///     to: vec![Address::new("a@example.com")],
///     cc: vec![Address::new("A@example.com"), Address::new("b@example.com")],
///     bcc: vec![Address::new("c@example.com")],
///     ..Draft::default()
/// };
/// assert_eq!(tailbox_mime::envelope_recipients(&d), ["a@example.com", "b@example.com", "c@example.com"]);
/// ```
pub fn envelope_recipients(draft: &Draft) -> Vec<String> {
    let mut seen = HashSet::new();
    draft
        .to
        .iter()
        .chain(&draft.cc)
        .chain(&draft.bcc)
        .filter(|a| seen.insert(a.email.to_lowercase()))
        .map(|a| a.email.clone())
        .collect()
}

/// Encode text as `format=flowed` (RFC 3676) with CRLF line endings.
///
/// Lines longer than [`FLOWED_WIDTH`] characters are broken after a space and the space is kept
/// at the end of the line (soft break). Lines starting with a space, `>` (when not a quote) or
/// `From ` are space-stuffed. Quote prefixes (`>`, `> >`) are normalised to `>> text` and kept
/// on wrapped lines. The signature delimiter `-- ` is kept verbatim. Trailing spaces of hard
/// lines are removed (otherwise they would read as soft breaks).
///
/// ```
/// use tailbox_mime::build::flow_text;
/// use tailbox_mime::text::unflow;
/// let long = "word ".repeat(30);
/// let flowed = flow_text(long.trim_end());
/// assert!(flowed.lines().all(|l| l.chars().count() <= 73));
/// assert_eq!(unflow(&flowed, false), long.trim_end());
/// assert_eq!(flow_text("> quoted\n From x\n-- \nme"), "> quoted\r\n  From x\r\n-- \r\nme");
/// ```
pub fn flow_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    for line in normalized.split('\n') {
        if line == "-- " {
            out.push(line.to_owned());
            continue;
        }
        let (depth, content) = split_quote_prefix(line);
        let content = content.trim_end_matches(' ');
        let marker = if depth > 0 {
            ">".repeat(depth)
        } else {
            String::new()
        };
        let prefix_len = if depth > 0 { depth + 1 } else { 0 };
        for segment in wrap(content, FLOWED_WIDTH.saturating_sub(prefix_len).max(1)) {
            out.push(if depth > 0 {
                if segment.is_empty() {
                    marker.clone()
                } else {
                    format!("{marker} {segment}")
                }
            } else if segment.starts_with(' ')
                || segment.starts_with('>')
                || segment.starts_with("From ")
            {
                format!(" {segment}")
            } else {
                segment
            });
        }
    }
    out.join("\r\n")
}

/// Quote depth and content of a line (`> > x` is depth 2, content `x`).
fn split_quote_prefix(line: &str) -> (usize, &str) {
    let mut depth = 0;
    let mut end = 0;
    for (i, c) in line.char_indices() {
        match c {
            '>' => {
                depth += 1;
                end = i + 1;
            }
            ' ' if depth > 0 => {}
            _ => break,
        }
    }
    let rest = &line[end..];
    if depth == 0 {
        return (0, line);
    }
    (depth, rest.strip_prefix(' ').unwrap_or(rest))
}

/// Break `content` into segments of at most `avail` characters after spaces; every segment but
/// the last ends with a space.
fn wrap(content: &str, avail: usize) -> Vec<String> {
    let mut segments = Vec::new();
    let mut rest = content;
    while rest.chars().count() > avail {
        let limit_byte = rest
            .char_indices()
            .nth(avail)
            .map_or(rest.len(), |(i, _)| i);
        let split = rest[..limit_byte]
            .rfind(' ')
            .or_else(|| rest[limit_byte..].find(' ').map(|i| i + limit_byte));
        let Some(at) = split else { break };
        segments.push(rest[..=at].to_owned());
        rest = &rest[at + 1..];
    }
    segments.push(rest.to_owned());
    segments
}

fn body_part(draft: &Draft, seed: u64) -> MimePart<'static> {
    let text = MimePart::new(
        ContentType::new("text/plain")
            .attribute("charset", "utf-8")
            .attribute("format", "flowed"),
        quoted_printable(&flow_text(&draft.body)),
    )
    .transfer_encoding("quoted-printable");
    match &draft.html {
        Some(html) => {
            let html = MimePart::new(
                ContentType::new("text/html").attribute("charset", "utf-8"),
                quoted_printable(&html.replace("\r\n", "\n").replace('\n', "\r\n")),
            )
            .transfer_encoding("quoted-printable");
            multipart("alternative", seed, vec![text, html])
        }
        None => text,
    }
}

/// Longest quoted-printable line before the soft-break `=` (RFC 2045 allows 76 with it).
const QP_LINE: usize = 75;

/// Quoted-printable (RFC 2045) for text with CRLF line breaks. Always used for the text parts:
/// unlike 8bit it needs no server support, and unlike base64 it keeps the message readable
/// and spam-filter friendly. Trailing blanks of a line are escaped, so the trailing space of
/// a `format=flowed` soft break survives mail transfer agents that strip whitespace.
fn quoted_printable(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (n, line) in text.split("\r\n").enumerate() {
        if n > 0 {
            out.push_str("\r\n");
        }
        let bytes = line.as_bytes();
        let mut width = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let blank_at_end = (b == b' ' || b == b'\t') && i + 1 == bytes.len();
            let literal =
                (b == b' ' || b == b'\t' || (33..=126).contains(&b)) && b != b'=' && !blank_at_end;
            let size = if literal { 1 } else { 3 };
            if width + size > QP_LINE {
                out.push_str("=\r\n");
                width = 0;
            }
            if literal {
                out.push(char::from(b));
            } else {
                out.push('=');
                out.push(char::from(HEX[usize::from(b >> 4)]));
                out.push(char::from(HEX[usize::from(b & 15)]));
            }
            width += size;
        }
    }
    out
}

fn multipart(kind: &str, seed: u64, parts: Vec<MimePart<'static>>) -> MimePart<'static> {
    let boundary = format!("tailbox-{kind}-{seed:016x}");
    MimePart::new(
        ContentType::new(format!("multipart/{kind}")).attribute("boundary", boundary),
        parts,
    )
}

fn attachment_part(att: &DraftAttachment) -> MimePart<'static> {
    let name =
        sanitize_filename(&att.filename).unwrap_or_else(|| FALLBACK_ATTACHMENT_NAME.to_owned());
    MimePart::new(
        ContentType::new(content_type_or_default(&att.content_type)),
        att.data.clone(),
    )
    .attachment(name)
}

fn content_type_or_default(raw: &str) -> String {
    let base = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let token = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&^_.+-".contains(c))
    };
    match base.split_once('/') {
        Some((a, b)) if token(a) && token(b) => base,
        _ => "application/octet-stream".to_owned(),
    }
}

fn to_builder(a: &Address) -> BAddress<'static> {
    BAddress::new_address(
        a.name.as_deref().map(single_line).filter(|n| !n.is_empty()),
        a.email.clone(),
    )
}

fn builder_list(list: &[Address]) -> BAddress<'static> {
    BAddress::new_list(list.iter().map(to_builder).collect())
}

fn validate(draft: &Draft, domain: &str, need_recipients: bool) -> Result<(), MimeError> {
    let bad = |what: &str| Err(MimeError::InvalidDraft(what.to_owned()));
    if domain.is_empty()
        || !domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return bad(
            "message-id domain must be non-empty and contain only letters, digits, '.' and '-'",
        );
    }
    if need_recipients && draft.to.is_empty() && draft.cc.is_empty() && draft.bcc.is_empty() {
        return bad("no recipients");
    }
    for a in std::iter::once(&draft.from)
        .chain(&draft.to)
        .chain(&draft.cc)
        .chain(&draft.bcc)
    {
        if !valid_email(&a.email) {
            return Err(MimeError::InvalidDraft(format!(
                "invalid address {:?}",
                a.email
            )));
        }
    }
    Ok(())
}

fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !email
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "<>,;:\"()[]\\".contains(c))
}

fn id_token(unique: &str) -> String {
    let t: String = unique
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if t.is_empty() { "0".to_owned() } else { t }
}

fn clean_id(s: &str) -> String {
    s.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect()
}

fn single_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Create the draft of a reply.
///
/// - Subject: `Re: ` added unless the subject already starts with a reply prefix
///   (`Re:`, `Odp:`, `Aw:`, ...), so prefixes never stack.
/// - `To`: the `Reply-To` addresses, else the sender. When the original was sent by `own`, the
///   reply goes to the original recipients instead.
/// - `reply_all`: `Cc` gets the other `To` and `Cc` recipients without `own` and without
///   anyone already in `To`; duplicates (case-insensitive) are removed everywhere.
/// - `In-Reply-To` is the original `Message-ID`; `References` is the original chain (or its
///   `In-Reply-To` when it had none) plus the original id, capped at [`MAX_REFERENCES`].
/// - Body: `date_text` is the already formatted date of the original (the crate has no
///   locale or clock): `On {date_text}, {sender} wrote:` (just `{sender} wrote:` when empty),
///   then the original text with each line prefixed by `> `, without its signature, then two
///   blank lines for the answer.
///
/// ```
/// use tailbox_core::{Address, ParsedMessage};
/// use tailbox_mime::reply_draft;
/// let original = ParsedMessage {
///     message_id: Some("m1@example.com".into()),
///     from: Some(Address::named("Ann", "ann@example.com")),
///     to: vec![Address::new("me@example.com"), Address::new("bob@example.com")],
///     subject: "Re: Plan".into(),
///     text: "Shall we?".into(),
///     ..ParsedMessage::default()
/// };
/// let d = reply_draft(&original, &Address::new("me@example.com"), true, "1 Jan 2024");
/// assert_eq!(d.subject, "Re: Plan");
/// assert_eq!(d.to, [Address::named("Ann", "ann@example.com")]);
/// assert_eq!(d.cc, [Address::new("bob@example.com")]);
/// assert_eq!(d.body, "On 1 Jan 2024, Ann <ann@example.com> wrote:\n> Shall we?\n\n");
/// assert_eq!(d.references, ["m1@example.com"]);
/// ```
pub fn reply_draft(
    original: &ParsedMessage,
    own: &Address,
    reply_all: bool,
    date_text: &str,
) -> Draft {
    let own_key = own.email.to_lowercase();
    let from_own = original
        .from
        .as_ref()
        .is_some_and(|f| f.email.to_lowercase() == own_key);
    let mut to: Vec<Address> = if !original.reply_to.is_empty() {
        original.reply_to.clone()
    } else if from_own && !original.to.is_empty() {
        original.to.clone()
    } else {
        original.from.iter().cloned().collect()
    };
    let mut cc = Vec::new();
    if reply_all {
        cc = original.to.iter().chain(&original.cc).cloned().collect();
    }
    let mut seen = HashSet::from([own_key]);
    // `own` never appears as a recipient, except when it is the only possible one (a note to self).
    let only_self = to.iter().all(|a| a.email.eq_ignore_ascii_case(&own.email));
    to.retain(|a| !seen.contains(&a.email.to_lowercase()) || only_self);
    to.retain(|a| seen.insert(a.email.to_lowercase()) || only_self);
    cc.retain(|a| seen.insert(a.email.to_lowercase()));

    let mut references = if original.references.is_empty() {
        original.in_reply_to.clone()
    } else {
        original.references.clone()
    };
    if let Some(id) = &original.message_id {
        if !references.contains(id) {
            references.push(id.clone());
        }
    }
    if references.len() > MAX_REFERENCES {
        let tail = references.split_off(references.len() - (MAX_REFERENCES - 1));
        references.truncate(1);
        references.extend(tail);
    }

    Draft {
        from: own.clone(),
        to,
        cc,
        subject: prefixed_subject(&original.subject, "Re", &REPLY_PREFIXES),
        body: reply_body(original, date_text),
        in_reply_to: original.message_id.clone(),
        references,
        ..Draft::default()
    }
}

/// Create the draft of a forward.
///
/// Subject gets `Fwd: ` unless it already has a forward prefix. The body starts with two blank
/// lines for the user's note, then a `---------- Forwarded message ----------` block with
/// `From`, `Date` (only when `date_text` is not empty), `Subject`, `To` and `Cc` (only when
/// present), a blank line and the original text unquoted. No recipients are set, and
/// `In-Reply-To`/`References` stay empty.
///
/// Attachments of the original are **not** carried over: [`ParsedMessage`] only has their
/// metadata. The caller can fetch the parts and push them to [`Draft::attachments`].
///
/// ```
/// use tailbox_core::{Address, ParsedMessage};
/// use tailbox_mime::forward_draft;
/// let original = ParsedMessage {
///     from: Some(Address::new("ann@example.com")),
///     subject: "Plan".into(),
///     text: "Body".into(),
///     ..ParsedMessage::default()
/// };
/// let d = forward_draft(&original, &Address::new("me@example.com"), "");
/// assert_eq!(d.subject, "Fwd: Plan");
/// assert!(d.body.contains("---------- Forwarded message ----------\nFrom: ann@example.com\nSubject: Plan\n\nBody"));
/// ```
pub fn forward_draft(original: &ParsedMessage, own: &Address, date_text: &str) -> Draft {
    let mut body = String::from("\n\n---------- Forwarded message ----------\n");
    if let Some(from) = &original.from {
        let _ = writeln!(body, "From: {from}");
    }
    if !date_text.is_empty() {
        let _ = writeln!(body, "Date: {date_text}");
    }
    let _ = writeln!(body, "Subject: {}", original.subject);
    for (label, list) in [("To", &original.to), ("Cc", &original.cc)] {
        if !list.is_empty() {
            let joined: Vec<String> = list.iter().map(ToString::to_string).collect();
            let _ = writeln!(body, "{label}: {}", joined.join(", "));
        }
    }
    body.push('\n');
    body.push_str(original.text.trim_end());
    body.push('\n');
    Draft {
        from: own.clone(),
        subject: prefixed_subject(&original.subject, "Fwd", &FORWARD_PREFIXES),
        body,
        ..Draft::default()
    }
}

fn prefixed_subject(subject: &str, prefix: &str, same_kind: &[&str]) -> String {
    match leading_prefix(subject) {
        Some((kind, _)) if same_kind.contains(&kind) => subject.trim().to_owned(),
        _ => format!("{prefix}: {}", subject.trim()),
    }
}

fn reply_body(original: &ParsedMessage, date_text: &str) -> String {
    let sender = original
        .from
        .as_ref()
        .map_or_else(|| "someone".to_owned(), ToString::to_string);
    let attribution = if date_text.is_empty() {
        format!("{sender} wrote:")
    } else {
        format!("On {date_text}, {sender} wrote:")
    };
    let text = original.text.replace("\r\n", "\n");
    let own_part = text.split("\n-- \n").next().unwrap_or_default().trim_end();
    let mut body = attribution;
    body.push('\n');
    for line in own_part.lines().skip_while(|l| l.trim().is_empty()) {
        if line.starts_with('>') {
            body.push('>');
            body.push_str(line);
        } else if line.is_empty() {
            body.push('>');
        } else {
            body.push_str("> ");
            body.push_str(line);
        }
        body.push('\n');
    }
    body.push('\n');
    body
}
