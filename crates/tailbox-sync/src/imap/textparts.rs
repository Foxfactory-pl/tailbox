//! Selecting and assembling the text parts of a message (`ImapPort::fetch_text_parts`).
//!
//! The search index needs the body text and the attachment names, never attachment bytes.
//! [`plan`] walks a `BODYSTRUCTURE` and keeps the `text/plain` and `text/html` leaves that are
//! not attachments (with their IMAP part numbers such as `1` or `1.2`) plus empty *stubs* for
//! the attachments (so their file names are still indexed). [`assemble`] then builds a minimal
//! RFC 5322 message from the fetched header and part data that `tailbox_mime::index_text` can
//! parse. Both are pure functions.

use super::parse::{content_type, is_attachment_leaf, part_filename};
use async_imap::imap_proto::BodyStructure;
use std::collections::HashMap;
use std::fmt::Write as _;

/// A node of the reduced message structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Node {
    /// A text part to fetch.
    Text {
        /// IMAP part number, e.g. `1.2`.
        path: String,
    },
    /// An attachment that is not fetched; only its headers are synthesized.
    Stub {
        /// `type/subtype`.
        content_type: String,
        /// File name, if the structure has one.
        filename: Option<String>,
    },
    /// A multipart container with only the retained children.
    Multi {
        /// Multipart subtype (`mixed`, `alternative`, ...).
        subtype: String,
        /// Retained children, in order.
        children: Vec<Node>,
    },
}

/// Fetched part data keyed by `(part number, is MIME header block)`.
pub(super) type PartData = HashMap<(String, bool), Vec<u8>>;

fn build(bs: &BodyStructure<'_>, prefix: &str) -> Option<Node> {
    match bs {
        BodyStructure::Multipart { common, bodies, .. } => {
            let children: Vec<Node> = bodies
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    let n = i + 1;
                    let path = if prefix.is_empty() {
                        n.to_string()
                    } else {
                        format!("{prefix}.{n}")
                    };
                    build(b, &path)
                })
                .collect();
            (!children.is_empty()).then(|| Node::Multi {
                subtype: common.ty.subtype.to_ascii_lowercase(),
                children,
            })
        }
        BodyStructure::Text { common, .. } => {
            if is_attachment_leaf(bs) {
                Some(stub(bs))
            } else if common.ty.subtype.eq_ignore_ascii_case("plain")
                || common.ty.subtype.eq_ignore_ascii_case("html")
            {
                Some(Node::Text {
                    path: prefix.to_owned(),
                })
            } else {
                None
            }
        }
        BodyStructure::Basic { .. } | BodyStructure::Message { .. } => {
            is_attachment_leaf(bs).then(|| stub(bs))
        }
    }
}

fn stub(bs: &BodyStructure<'_>) -> Node {
    Node::Stub {
        content_type: content_type(bs),
        filename: part_filename(bs),
    }
}

/// Reduce a `BODYSTRUCTURE` to the parts worth fetching. `None` when nothing is left.
pub(super) fn plan(bs: &BodyStructure<'_>) -> Option<Node> {
    match bs {
        BodyStructure::Multipart { .. } => build(bs, ""),
        // A single-part message is part number 1.
        _ => build(bs, "1"),
    }
}

fn collect_paths(n: &Node, out: &mut Vec<String>) {
    match n {
        Node::Text { path } => out.push(path.clone()),
        Node::Stub { .. } => {}
        Node::Multi { children, .. } => children.iter().for_each(|c| collect_paths(c, out)),
    }
}

/// The `FETCH` item list for a plan: the header plus every text part (with its MIME header
/// block unless the whole message is a single text part).
pub(super) fn fetch_items(root: Option<&Node>) -> String {
    let mut items = String::from("BODY.PEEK[HEADER]");
    if let Some(root) = root {
        let mut paths = Vec::new();
        collect_paths(root, &mut paths);
        let single = matches!(root, Node::Text { .. });
        for p in paths {
            if !single {
                let _ = write!(items, " BODY.PEEK[{p}.MIME]");
            }
            let _ = write!(items, " BODY.PEEK[{p}]");
        }
    }
    format!("({items})")
}

/// Header lines that describe the body and are replaced by the synthetic structure.
fn is_body_header(name: &str) -> bool {
    [
        "content-type",
        "content-transfer-encoding",
        "content-disposition",
        "content-id",
        "content-description",
        "content-length",
        "mime-version",
    ]
    .iter()
    .any(|h| name.eq_ignore_ascii_case(h))
}

/// The message header without the body-describing fields and without the terminating blank line.
fn strip_body_headers(header: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header.len());
    let mut skipping = false;
    for line in header.split_inclusive(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
        if trimmed.is_empty() {
            break;
        }
        if trimmed[0] == b' ' || trimmed[0] == b'\t' {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let name_end = trimmed
            .iter()
            .position(|&b| b == b':')
            .unwrap_or(trimmed.len());
        let name = String::from_utf8_lossy(&trimmed[..name_end]);
        skipping = is_body_header(name.trim());
        if !skipping {
            out.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out
}

/// Header block that ends with a blank line (added when the server omitted it).
fn with_blank_line(block: &[u8]) -> Vec<u8> {
    let mut v = block.to_vec();
    if v.ends_with(b"\r\n\r\n") || v.ends_with(b"\n\n") {
        return v;
    }
    if !v.is_empty() && !v.ends_with(b"\n") {
        v.extend_from_slice(b"\r\n");
    }
    v.extend_from_slice(b"\r\n");
    v
}

fn quote_param(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn stub_headers(content_type: &str, filename: Option<&str>) -> String {
    match filename {
        Some(f) => {
            let f = quote_param(f);
            format!(
                "Content-Type: {content_type}; name=\"{f}\"\r\nContent-Disposition: attachment; filename=\"{f}\"\r\n"
            )
        }
        None => format!("Content-Type: {content_type}\r\nContent-Disposition: attachment\r\n"),
    }
}

fn boundary(depth: usize) -> String {
    format!("tailbox-part-{depth}")
}

fn render_children(children: &[Node], depth: usize, data: &PartData, out: &mut Vec<u8>) {
    let b = boundary(depth);
    for child in children {
        out.extend_from_slice(format!("--{b}\r\n").as_bytes());
        match child {
            Node::Text { path } => {
                match data.get(&(path.clone(), true)) {
                    Some(mime) => out.extend_from_slice(&with_blank_line(mime)),
                    None => out.extend_from_slice(b"Content-Type: text/plain\r\n\r\n"),
                }
                if let Some(body) = data.get(&(path.clone(), false)) {
                    out.extend_from_slice(body);
                }
                out.extend_from_slice(b"\r\n");
            }
            Node::Stub {
                content_type,
                filename,
            } => {
                out.extend_from_slice(stub_headers(content_type, filename.as_deref()).as_bytes());
                out.extend_from_slice(b"\r\n\r\n");
            }
            Node::Multi { subtype, children } => {
                let inner = boundary(depth + 1);
                out.extend_from_slice(
                    format!("Content-Type: multipart/{subtype}; boundary=\"{inner}\"\r\n\r\n")
                        .as_bytes(),
                );
                render_children(children, depth + 1, data, out);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
}

/// Build the minimal message from the fetched header and parts.
pub(super) fn assemble(header: &[u8], root: Option<&Node>, data: &PartData) -> Vec<u8> {
    match root {
        None => {
            let mut v = strip_body_headers(header);
            v.extend_from_slice(b"Content-Type: text/plain\r\n\r\n");
            v
        }
        Some(Node::Text { path }) => {
            let mut v = with_blank_line(header);
            if let Some(body) = data.get(&(path.clone(), false)) {
                v.extend_from_slice(body);
            }
            v
        }
        Some(Node::Stub {
            content_type,
            filename,
        }) => {
            let mut v = strip_body_headers(header);
            v.extend_from_slice(stub_headers(content_type, filename.as_deref()).as_bytes());
            v.extend_from_slice(b"\r\n");
            v
        }
        Some(Node::Multi { subtype, children }) => {
            let mut v = strip_body_headers(header);
            v.extend_from_slice(
                format!(
                    "MIME-Version: 1.0\r\nContent-Type: multipart/{subtype}; boundary=\"{}\"\r\n\r\n",
                    boundary(0)
                )
                .as_bytes(),
            );
            render_children(children, 0, data, &mut v);
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::tests::with_bodystructure;
    use super::*;

    /// mixed( alternative(plain, html), pdf attachment, png attachment with name )
    const NESTED: &str = r#"((("text" "plain" ("charset" "utf-8") NIL NIL "7bit" 5 1)("text" "html" ("charset" "utf-8") NIL NIL "7bit" 9 1) "alternative")("application" "pdf" ("name" "Faktura 1.pdf") NIL NIL "base64" 100 NIL ("attachment" ("filename" "Faktura 1.pdf")) NIL)("image" "png" ("name" "x\"y.png") NIL NIL "base64" 1 NIL NIL NIL) "mixed")"#;

    fn p(path: &str) -> Node {
        Node::Text { path: path.into() }
    }

    #[test]
    fn nested_plan_keeps_text_and_stubs() {
        let node = with_bodystructure(NESTED, plan).expect("plan");
        assert_eq!(
            node,
            Node::Multi {
                subtype: "mixed".into(),
                children: vec![
                    Node::Multi {
                        subtype: "alternative".into(),
                        children: vec![p("1.1"), p("1.2")],
                    },
                    Node::Stub {
                        content_type: "application/pdf".into(),
                        filename: Some("Faktura 1.pdf".into())
                    },
                    Node::Stub {
                        content_type: "image/png".into(),
                        filename: Some("x\"y.png".into())
                    },
                ],
            }
        );
        assert_eq!(
            fetch_items(Some(&node)),
            "(BODY.PEEK[HEADER] BODY.PEEK[1.1.MIME] BODY.PEEK[1.1] BODY.PEEK[1.2.MIME] BODY.PEEK[1.2])"
        );
    }

    #[test]
    fn single_part_and_empty_plans() {
        let single = r#"("text" "html" ("charset" "utf-8") NIL NIL "7bit" 1 1)"#;
        let node = with_bodystructure(single, plan);
        assert_eq!(node, Some(p("1")));
        assert_eq!(
            fetch_items(node.as_ref()),
            "(BODY.PEEK[HEADER] BODY.PEEK[1])"
        );
        assert_eq!(fetch_items(None), "(BODY.PEEK[HEADER])");
        // other text subtypes and plain binaries are skipped
        let cal = r#"("text" "calendar" NIL NIL NIL "7bit" 1 1)"#;
        assert_eq!(with_bodystructure(cal, plan), None);
        let bin = r#"("application" "octet-stream" NIL NIL NIL "base64" 1)"#;
        assert_eq!(with_bodystructure(bin, plan), None);
        let pdf = r#"("application" "pdf" ("name" "a.pdf") NIL NIL "base64" 1)"#;
        assert!(matches!(
            with_bodystructure(pdf, plan),
            Some(Node::Stub { .. })
        ));
        let only_cal = r#"(("text" "calendar" NIL NIL NIL "7bit" 1 1) "mixed")"#;
        assert_eq!(with_bodystructure(only_cal, plan), None);
    }

    fn data(entries: &[(&str, bool, &str)]) -> PartData {
        entries
            .iter()
            .map(|(p, m, d)| (((*p).to_owned(), *m), d.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn assembled_message_is_indexable() {
        let node = with_bodystructure(NESTED, plan);
        let d = data(&[
            (
                "1.1",
                true,
                "Content-Type: text/plain; charset=utf-8\r\n\r\n",
            ),
            ("1.1", false, "hello plain"),
            ("1.2", true, "Content-Type: text/html; charset=utf-8"),
            ("1.2", false, "<p>hello html</p>"),
        ]);
        let header = b"Subject: Test\r\nContent-Type: multipart/mixed; boundary=\"orig\"\r\n\tcharset=x\r\nFrom: a@b.pl\r\nMIME-Version: 1.0\r\n\r\n";
        let raw = assemble(header, node.as_ref(), &d);
        let text = String::from_utf8(raw.clone()).unwrap();
        assert!(text.starts_with("Subject: Test\r\nFrom: a@b.pl\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"tailbox-part-0\"\r\n\r\n"));
        assert!(!text.contains("orig"));
        assert!(text.contains("boundary=\"tailbox-part-1\""));
        assert!(text.contains("filename=\"x\\\"y.png\""));
        assert!(text.ends_with("--tailbox-part-0--\r\n"));
        let idx = tailbox_mime::index_text(&raw);
        assert!(idx.body.contains("hello"), "body: {:?}", idx.body);
        assert!(idx.attachment_names.contains("Faktura 1.pdf"));
    }

    #[test]
    fn single_text_stub_and_empty_assembly() {
        let header = b"Subject: S\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n";
        let one = assemble(header, Some(&p("1")), &data(&[("1", false, "just text")]));
        assert_eq!(
            String::from_utf8(one.clone()).unwrap(),
            "Subject: S\r\nContent-Type: text/plain; charset=utf-8\r\n\r\njust text"
        );
        assert_eq!(tailbox_mime::index_text(&one).body, "just text");
        // header without blank line gets one
        let one = assemble(b"Subject: S", Some(&p("1")), &data(&[("1", false, "x")]));
        assert_eq!(one, b"Subject: S\r\n\r\nx");
        let stub = Node::Stub {
            content_type: "application/pdf".into(),
            filename: None,
        };
        let s = assemble(header, Some(&stub), &PartData::new());
        assert_eq!(
            String::from_utf8(s).unwrap(),
            "Subject: S\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment\r\n\r\n"
        );
        let e = assemble(header, None, &PartData::new());
        assert_eq!(
            String::from_utf8(e).unwrap(),
            "Subject: S\r\nContent-Type: text/plain\r\n\r\n"
        );
    }

    #[test]
    fn missing_part_data_degrades() {
        let node = Node::Multi {
            subtype: "mixed".into(),
            children: vec![p("1")],
        };
        let raw = assemble(b"Subject: S\r\n\r\n", Some(&node), &PartData::new());
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("--tailbox-part-0\r\nContent-Type: text/plain\r\n\r\n\r\n"));
    }

    #[test]
    fn header_helpers() {
        // LF-only headers and a missing final newline
        let h = strip_body_headers(b"A: 1\nContent-Type: x\n  folded\nB: 2");
        assert_eq!(h, b"A: 1\nB: 2\r\n");
        assert_eq!(with_blank_line(b"A: 1\r\n\r\n"), b"A: 1\r\n\r\n");
        assert_eq!(with_blank_line(b"A: 1\n\n"), b"A: 1\n\n");
        assert_eq!(with_blank_line(b""), b"\r\n");
        assert_eq!(quote_param("a\r\"b"), "a\\\"b");
    }
}
