//! Pure helpers that turn parsed IMAP responses into port types and build command arguments.
//!
//! Nothing here touches a connection; every function is unit-tested directly.

use super::utf7;
use async_imap::imap_proto::{
    BodyParams, BodyStructure, Capability, ContentDisposition, NameAttribute, ResponseCode,
};
use std::ops::RangeInclusive;
use tailbox_core::uidset::compact_uids;
use tailbox_core::{Capabilities, Flags, MailboxRole, PortError, PortResult, Timestamp};

/// UIDs per command; longer lists are split so command lines stay short.
pub(super) const UID_CHUNK: usize = 500;

/// Upper bound on UIDs expanded from a `VANISHED` response (guards against `1:4294967295`).
const MAX_VANISHED: u64 = 10_000_000;

// ------------------------------------------------------------ arguments ----

/// Quote a string as an IMAP quoted string. CR, LF and NUL cannot be represented.
pub(super) fn quote(s: &str) -> PortResult<String> {
    if s.contains(['\r', '\n', '\0']) {
        return Err(PortError::Permanent(format!(
            "invalid character in IMAP argument {s:?}"
        )));
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    Ok(out)
}

/// A mailbox name as a command argument (modified UTF-7, quoted).
pub(super) fn mailbox_arg(path: &str) -> PortResult<String> {
    quote(&utf7::encode(path))
}

/// Format a Gmail label for `X-GM-LABELS`: system labels (`\Inbox`) stay atoms, the rest is
/// quoted (and UTF-7 encoded).
pub(super) fn label_arg(label: &str) -> PortResult<String> {
    let is_system = label
        .strip_prefix('\\')
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()));
    if is_system {
        Ok(label.to_owned())
    } else {
        quote(&utf7::encode(label))
    }
}

/// Split UIDs into sorted, deduplicated, compacted sets of at most [`UID_CHUNK`] UIDs.
pub(super) fn uid_sets(uids: &[u32]) -> Vec<String> {
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    v.chunks(UID_CHUNK).map(compact_uids).collect()
}

/// `(FLAGS ...)` argument for `STORE`, e.g. `(\Seen \Flagged)`.
pub(super) fn flag_list(flags: Flags) -> String {
    format!("({})", flags.to_imap().join(" "))
}

// ---------------------------------------------------------- capabilities ----

/// Build [`Capabilities`] from capability atoms. QRESYNC implies CONDSTORE.
pub(super) fn capabilities_from<'a>(atoms: impl IntoIterator<Item = &'a str>) -> Capabilities {
    let mut caps = Capabilities::default();
    for a in atoms {
        match a.to_ascii_uppercase().as_str() {
            "CONDSTORE" => caps.condstore = true,
            "QRESYNC" => {
                caps.qresync = true;
                caps.condstore = true;
            }
            "MOVE" => caps.move_ext = true,
            "UIDPLUS" => caps.uidplus = true,
            "SPECIAL-USE" => caps.special_use = true,
            "IDLE" => caps.idle = true,
            "X-GM-EXT-1" => caps.gmail = true,
            _ => {}
        }
    }
    caps
}

/// Capabilities from a parsed `CAPABILITY` list.
pub(super) fn capabilities_from_list(list: &[Capability<'_>]) -> Capabilities {
    capabilities_from(list.iter().filter_map(|c| match c {
        Capability::Atom(a) => Some(a.as_ref()),
        _ => None,
    }))
}

// --------------------------------------------------------------- mailboxes ----

/// Role and selectability of a `LIST` entry from its attributes and name.
pub(super) fn list_entry_info(
    name: &str,
    attrs: &[NameAttribute<'_>],
) -> (Option<MailboxRole>, bool) {
    let mut role = name
        .eq_ignore_ascii_case("INBOX")
        .then_some(MailboxRole::Inbox);
    let mut selectable = true;
    for a in attrs {
        match a {
            NameAttribute::Sent => role = Some(MailboxRole::Sent),
            NameAttribute::Drafts => role = Some(MailboxRole::Drafts),
            NameAttribute::Trash => role = Some(MailboxRole::Trash),
            NameAttribute::Junk => role = Some(MailboxRole::Junk),
            NameAttribute::Archive | NameAttribute::All => role = Some(MailboxRole::Archive),
            NameAttribute::NoSelect => selectable = false,
            NameAttribute::Extension(e) => {
                if e.eq_ignore_ascii_case("\\NonExistent") {
                    selectable = false;
                } else if e.eq_ignore_ascii_case("\\Inbox") {
                    role = Some(MailboxRole::Inbox);
                }
            }
            _ => {}
        }
    }
    (role, selectable)
}

// ------------------------------------------------------------------ flags ----

/// Port flags from IMAP flag names; unknown flags and `\Recent` are ignored.
pub(super) fn flags_from<'a>(names: impl IntoIterator<Item = &'a str>) -> Flags {
    names
        .into_iter()
        .filter_map(Flags::from_imap)
        .fold(Flags::EMPTY, Flags::with)
}

// -------------------------------------------------------------------- dates ----

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an IMAP `INTERNALDATE` (`17-Jul-1996 02:44:25 -0700`) to a UTC [`Timestamp`].
pub(super) fn parse_internal_date(s: &str) -> Option<Timestamp> {
    let (date, rest) = s.trim().split_once(' ')?;
    let (time, zone) = rest.trim_start().split_once(' ')?;
    let mut d = date.split('-');
    let day: i64 = d.next()?.parse().ok()?;
    let month_name = d.next()?;
    let month = MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(month_name))?;
    let month = i64::try_from(month).ok()? + 1;
    let year: i64 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let zone = zone.trim();
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let zh: i64 = zone.get(1..3)?.parse().ok()?;
    let zm: i64 = zone.get(3..5)?.parse().ok()?;
    let offset = sign * (zh * 3600 + zm * 60);
    let secs = days_from_civil(year, month, day) * 86_400 + h * 3600 + mi * 60 + sec - offset;
    Some(Timestamp::from_secs(secs))
}

// --------------------------------------------------------------- vanished ----

/// Expand `VANISHED` UID ranges into a sorted, deduplicated list.
pub(super) fn expand_vanished(ranges: &[RangeInclusive<u32>]) -> PortResult<Vec<u32>> {
    let mut total = 0u64;
    let mut out = Vec::new();
    for r in ranges {
        let (a, b) = (*r.start().min(r.end()), *r.start().max(r.end()));
        total += u64::from(b) - u64::from(a) + 1;
        if total > MAX_VANISHED {
            return Err(PortError::Permanent(
                "VANISHED response too large to expand".into(),
            ));
        }
        out.extend(a..=b);
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

// ------------------------------------------------------------ bodystructure ----

fn param<'a>(params: &'a BodyParams<'_>, key: &str) -> Option<&'a str> {
    params
        .as_ref()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_ref())
}

/// Undo the backslash escapes of a quoted string that `imap-proto` leaves in place.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// The part's content type and disposition.
pub(super) fn common<'a, 'b>(
    bs: &'b BodyStructure<'a>,
) -> &'b async_imap::imap_proto::BodyContentCommon<'a> {
    match bs {
        BodyStructure::Basic { common, .. }
        | BodyStructure::Text { common, .. }
        | BodyStructure::Message { common, .. }
        | BodyStructure::Multipart { common, .. } => common,
    }
}

fn is_attachment_disposition(d: Option<&ContentDisposition<'_>>) -> bool {
    d.is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"))
}

/// File name of a part: `filename` of the disposition, else `name` of the content type.
pub(super) fn part_filename(bs: &BodyStructure<'_>) -> Option<String> {
    let c = common(bs);
    c.disposition
        .as_ref()
        .and_then(|d| param(&d.params, "filename"))
        .or_else(|| param(&c.ty.params, "name"))
        .map(unescape)
}

/// True when the part is an attachment: disposition `attachment`, or (for a leaf that is not
/// `text/*`) any file name.
pub(super) fn is_attachment_leaf(bs: &BodyStructure<'_>) -> bool {
    match bs {
        BodyStructure::Multipart { .. } => false,
        BodyStructure::Text { common, .. } => {
            is_attachment_disposition(common.disposition.as_ref())
        }
        BodyStructure::Basic { common, .. } | BodyStructure::Message { common, .. } => {
            is_attachment_disposition(common.disposition.as_ref()) || part_filename(bs).is_some()
        }
    }
}

/// True when any part of the message is a real attachment.
pub(super) fn has_attachments(bs: &BodyStructure<'_>) -> bool {
    match bs {
        BodyStructure::Multipart { bodies, .. } => bodies.iter().any(has_attachments),
        leaf => is_attachment_leaf(leaf),
    }
}

/// `type/subtype` of a part, lower-cased.
pub(super) fn content_type(bs: &BodyStructure<'_>) -> String {
    let t = &common(bs).ty;
    format!("{}/{}", t.ty, t.subtype).to_ascii_lowercase()
}

/// Appended-message UID from an `APPENDUID` response code.
pub(super) fn append_uid(code: &ResponseCode<'_>) -> Option<u32> {
    use async_imap::imap_proto::rfc4315::UidSetMember;
    match code {
        ResponseCode::AppendUid(_, set) => set.first().map(|m| match m {
            UidSetMember::Uid(u) => *u,
            UidSetMember::UidRange(r) => *r.start(),
        }),
        _ => None,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use async_imap::imap_proto::{AttributeValue, Response};

    /// Parse a `BODYSTRUCTURE` out of a FETCH line and hand it to `f`.
    pub(in crate::imap) fn with_bodystructure<R>(
        bs: &str,
        f: impl FnOnce(&BodyStructure<'_>) -> R,
    ) -> R {
        let line = format!("* 1 FETCH (BODYSTRUCTURE {bs})\r\n");
        let (_, resp) = Response::parse(line.as_bytes()).expect("parse");
        let Response::Fetch(_, attrs) = resp else {
            panic!("not a fetch")
        };
        let Some(AttributeValue::BodyStructure(b)) = attrs.first() else {
            panic!("no bodystructure")
        };
        f(b)
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a b").unwrap(), "\"a b\"");
        assert_eq!(quote("a\"b\\").unwrap(), "\"a\\\"b\\\\\"");
        assert!(quote("a\nb").is_err());
        assert_eq!(mailbox_arg("Wysłane").unwrap(), "\"Wys&AUI-ane\"");
        assert_eq!(label_arg("\\Inbox").unwrap(), "\\Inbox");
        assert_eq!(label_arg("My Label").unwrap(), "\"My Label\"");
        assert_eq!(label_arg("\\").unwrap(), "\"\\\\\"");
    }

    #[test]
    fn sets_and_flags() {
        assert_eq!(uid_sets(&[3, 1, 2, 2, 9]), vec!["1:3,9"]);
        assert_eq!(uid_sets(&[]).len(), 0);
        let many: Vec<u32> = (1..=1200).map(|i| i * 2).collect();
        let sets = uid_sets(&many);
        assert_eq!(sets.len(), 3);
        assert!(sets[0].starts_with("2,4,6"));
        assert_eq!(
            flag_list(Flags::SEEN.with(Flags::FLAGGED)),
            "(\\Seen \\Flagged)"
        );
        assert_eq!(
            flags_from(["\\Seen", "\\Recent", "$Junk", "Custom"]),
            Flags::SEEN.with(Flags::JUNK)
        );
    }

    #[test]
    fn capability_parsing() {
        let c = capabilities_from(
            "IMAP4rev1 qresync MOVE uidplus SPECIAL-USE IDLE X-GM-EXT-1 ENABLE".split(' '),
        );
        assert_eq!(
            c,
            Capabilities {
                condstore: true,
                qresync: true,
                move_ext: true,
                uidplus: true,
                special_use: true,
                idle: true,
                gmail: true,
            }
        );
        assert!(capabilities_from(["CONDSTORE"]).condstore);
        assert!(!capabilities_from(["CONDSTORE"]).qresync);
        assert_eq!(capabilities_from([]), Capabilities::default());
        let list = [
            Capability::Imap4rev1,
            Capability::Auth("PLAIN".into()),
            Capability::Atom("IDLE".into()),
        ];
        assert!(capabilities_from_list(&list).idle);
    }

    #[test]
    fn list_roles() {
        let info = |n: &str, a: &[NameAttribute<'_>]| list_entry_info(n, a);
        assert_eq!(info("inbox", &[]), (Some(MailboxRole::Inbox), true));
        assert_eq!(
            info("Sent", &[NameAttribute::Sent]),
            (Some(MailboxRole::Sent), true)
        );
        assert_eq!(
            info("D", &[NameAttribute::Drafts]),
            (Some(MailboxRole::Drafts), true)
        );
        assert_eq!(
            info("T", &[NameAttribute::Trash]),
            (Some(MailboxRole::Trash), true)
        );
        assert_eq!(
            info("J", &[NameAttribute::Junk]),
            (Some(MailboxRole::Junk), true)
        );
        assert_eq!(
            info("A", &[NameAttribute::Archive]),
            (Some(MailboxRole::Archive), true)
        );
        assert_eq!(
            info("All", &[NameAttribute::All]),
            (Some(MailboxRole::Archive), true)
        );
        assert_eq!(info("[Gmail]", &[NameAttribute::NoSelect]), (None, false));
        assert_eq!(
            info("X", &[NameAttribute::Extension("\\NonExistent".into())]),
            (None, false)
        );
        assert_eq!(
            info("X", &[NameAttribute::Extension("\\Inbox".into())]),
            (Some(MailboxRole::Inbox), true)
        );
        assert_eq!(
            info("X", &[NameAttribute::Extension("\\Important".into())]),
            (None, true)
        );
        assert_eq!(info("X", &[NameAttribute::Marked]), (None, true));
    }

    #[test]
    fn internal_dates() {
        let ts = |s| parse_internal_date(s).map(Timestamp::as_secs);
        assert_eq!(ts("01-Jan-1970 00:00:00 +0000"), Some(0));
        assert_eq!(ts("17-Jul-1996 02:44:25 -0700"), Some(837_596_665));
        assert_eq!(ts(" 7-Jul-1996 02:44:25 +0130"), Some(836_702_065));
        assert_eq!(ts("29-Feb-2024 23:59:59 +0000"), Some(1_709_251_199));
        assert_eq!(ts("nonsense"), None);
        assert_eq!(ts("32-Jul-1996 02:44:25 +0000"), None);
        assert_eq!(ts("1-Foo-1996 02:44:25 +0000"), None);
        assert_eq!(ts("1-Jul-1996 02:44:25 0000"), None);
        assert_eq!(ts("1-Jul-1996 25:44:25 +0000"), None);
        assert_eq!(ts("1-Jul-1996 02:44 +0000"), None);
    }

    #[test]
    #[allow(
        clippy::single_range_in_vec_init,
        clippy::reversed_empty_ranges,
        reason = "single and reversed ranges are exactly the inputs under test"
    )]
    fn vanished_expansion() {
        assert_eq!(
            expand_vanished(&[5..=6, 1..=3, 2..=2]).unwrap(),
            vec![1, 2, 3, 5, 6]
        );
        assert_eq!(expand_vanished(&[3..=1]).unwrap(), vec![1, 2, 3]);
        assert!(expand_vanished(&[1..=u32::MAX]).is_err());
        assert_eq!(expand_vanished(&[]).unwrap().len(), 0);
    }

    #[test]
    fn attachment_detection() {
        // (alternative(plain, html), pdf)
        let nested = r#"((("text" "plain" NIL NIL NIL "7bit" 1 1)("text" "html" NIL NIL NIL "7bit" 1 1) "alternative")("application" "pdf" ("name" "a.pdf") NIL NIL "base64" 100 NIL ("attachment" ("filename" "a.pdf")) NIL) "mixed")"#;
        assert!(with_bodystructure(nested, has_attachments));
        let plain_only = r#"(("text" "plain" NIL NIL NIL "7bit" 1 1)("text" "html" NIL NIL NIL "7bit" 1 1) "alternative")"#;
        assert!(!with_bodystructure(plain_only, has_attachments));
        let single = r#"("text" "plain" ("charset" "utf-8") NIL NIL "7bit" 1 1)"#;
        assert!(!with_bodystructure(single, has_attachments));
        // text attachment by disposition
        let txt = r#"("text" "plain" NIL NIL NIL "7bit" 1 1 NIL ("attachment" ("filename" "n.txt")) NIL)"#;
        assert!(with_bodystructure(txt, has_attachments));
        // inline image with a name counts, inline image without does not
        let img = r#"(("text" "plain" NIL NIL NIL "7bit" 1 1)("image" "png" ("name" "x.png") NIL NIL "base64" 1 NIL NIL NIL) "related")"#;
        assert!(with_bodystructure(img, has_attachments));
        let img2 = r#"(("text" "plain" NIL NIL NIL "7bit" 1 1)("image" "png" NIL NIL NIL "base64" 1) "related")"#;
        assert!(!with_bodystructure(img2, has_attachments));
        with_bodystructure(nested, |b| {
            assert_eq!(content_type(b), "multipart/mixed");
        });
        with_bodystructure(single, |b| {
            assert_eq!(part_filename(b), None);
        });
    }

    #[test]
    fn append_uid_from_code() {
        use async_imap::imap_proto::rfc4315::UidSetMember;
        assert_eq!(
            append_uid(&ResponseCode::AppendUid(7, vec![UidSetMember::Uid(42)])),
            Some(42)
        );
        assert_eq!(
            append_uid(&ResponseCode::AppendUid(
                7,
                vec![UidSetMember::UidRange(5..=9)]
            )),
            Some(5)
        );
        assert_eq!(append_uid(&ResponseCode::AppendUid(7, vec![])), None);
        assert_eq!(append_uid(&ResponseCode::ReadWrite), None);
    }
}
