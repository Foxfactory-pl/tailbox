//! Reader view-model: header block, text body with quotes and signature, attachment chips.

use super::colors::{account_color_index, initials};
use super::format::{full_date, human_size};
use crate::Snapshot;
use tailbox_core::state::Reader;
use tailbox_core::{Address, AttachmentMeta, MessageId, ParsedMessage};
use tailbox_mime::{Block, split_quotes};

/// A piece of the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockVm {
    /// The author's text, shown normally.
    Text(String),
    /// A quoted reply, collapsed behind a toggle.
    Quote {
        /// Toggle label: "Show quoted text (3 lines)".
        summary: String,
        /// The quoted text without `>` markers.
        text: String,
        /// Nesting level.
        depth: usize,
    },
    /// The signature, shown dimmed.
    Signature(String),
}

/// An attachment chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipVm {
    /// File name.
    pub filename: String,
    /// "1.2 MB".
    pub size: String,
    /// Symbolic icon name.
    pub icon: &'static str,
}

/// A message ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageVm {
    /// The open message.
    pub id: MessageId,
    /// Subject.
    pub subject: String,
    /// Sender name.
    pub from_name: String,
    /// Sender address (shown when it differs from the name).
    pub from_email: String,
    /// Avatar letters of the sender.
    pub initials: String,
    /// Color slot of the owning account.
    pub account_color: usize,
    /// Name of the owning account.
    pub account_name: String,
    /// "To: Ann, Bob".
    pub to: String,
    /// "Cc: ..." or empty.
    pub cc: String,
    /// "Mon, 12 Mar 2026, 14:05".
    pub date: String,
    /// Body pieces in order.
    pub blocks: Vec<BlockVm>,
    /// Real attachments (inline images excluded).
    pub attachments: Vec<ChipVm>,
}

/// The reader pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderVm {
    /// Nothing open: show the "No Message Selected" page.
    Empty,
    /// Several messages selected.
    Multi(usize),
    /// Body being fetched.
    Loading,
    /// Fetch failed; the text is the reason.
    Failed(String),
    /// A message.
    Message(Box<MessageVm>),
}

fn names(list: &[Address]) -> String {
    list.iter()
        .map(Address::display)
        .collect::<Vec<_>>()
        .join(", ")
}

fn icon_for(a: &AttachmentMeta) -> &'static str {
    let ext = a
        .filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "zip" | "gz" | "tar" | "7z" | "xz" => "package-x-generic-symbolic",
        "pdf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" => "x-office-document-symbolic",
        _ if a.content_type.starts_with("image/") => "image-x-generic-symbolic",
        _ => "text-x-generic-symbolic",
    }
}

fn blocks(text: &str) -> Vec<BlockVm> {
    split_quotes(text)
        .into_iter()
        .map(|b| match b {
            Block::Text(t) => BlockVm::Text(t),
            Block::Signature(s) => BlockVm::Signature(s),
            Block::Quoted { depth, text } => {
                let n = text.lines().count();
                BlockVm::Quote {
                    summary: format!(
                        "Show quoted text ({n} {})",
                        if n == 1 { "line" } else { "lines" }
                    ),
                    text,
                    depth,
                }
            }
        })
        .collect()
}

fn message(snap: &Snapshot, id: &MessageId, p: &ParsedMessage, utc_offset: i32) -> MessageVm {
    let from = p.from.clone().unwrap_or_default();
    let acc_idx = snap.app.accounts.iter().position(|a| a.id == id.account);
    let from_name = from.display().to_owned();
    MessageVm {
        id: id.clone(),
        subject: if p.subject.trim().is_empty() {
            "(no subject)".into()
        } else {
            p.subject.clone()
        },
        initials: initials(&from_name),
        from_email: if from.name.as_deref().is_some_and(|n| !n.is_empty()) {
            from.email.clone()
        } else {
            String::new()
        },
        from_name,
        account_color: acc_idx.map_or(0, account_color_index),
        account_name: acc_idx
            .map(|i| snap.app.accounts[i].display_name.clone())
            .unwrap_or_default(),
        to: if p.to.is_empty() {
            String::new()
        } else {
            format!("To: {}", names(&p.to))
        },
        cc: if p.cc.is_empty() {
            String::new()
        } else {
            format!("Cc: {}", names(&p.cc))
        },
        date: p.date.map(|d| full_date(d, utc_offset)).unwrap_or_default(),
        blocks: blocks(&p.text),
        attachments: p
            .attachments
            .iter()
            .filter(|a| !(a.inline && a.content_id.is_some()))
            .map(|a| ChipVm {
                filename: a.filename.clone(),
                size: human_size(a.size),
                icon: icon_for(a),
            })
            .collect(),
    }
}

/// Build the reader pane. `utc_offset` is the local zone offset in seconds.
pub fn reader_vm(snap: &Snapshot, utc_offset: i32) -> ReaderVm {
    let multi = snap.app.selection.multi.len();
    if multi > 1 {
        return ReaderVm::Multi(multi);
    }
    match &snap.app.reader {
        Reader::None => ReaderVm::Empty,
        Reader::Loading(_) => ReaderVm::Loading,
        Reader::Failed { error, .. } => ReaderVm::Failed(error.clone()),
        Reader::Loaded { id, parsed } => {
            ReaderVm::Message(Box::new(message(snap, id, parsed, utc_offset)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::account;
    use std::sync::Arc;
    use tailbox_core::{AccountId, Timestamp};

    fn id() -> MessageId {
        MessageId::new(AccountId::new("b"), "INBOX", 1, 1)
    }

    fn snap_with(parsed: ParsedMessage) -> Snapshot {
        let mut s = Snapshot::default();
        s.app.accounts = vec![account("a", "Work"), account("b", "Home")];
        s.app.reader = Reader::Loaded {
            id: id(),
            parsed: Arc::new(parsed),
        };
        s
    }

    fn att(name: &str, ct: &str, inline: bool) -> AttachmentMeta {
        AttachmentMeta {
            filename: name.into(),
            content_type: ct.into(),
            size: 1_500_000,
            content_id: inline.then(|| "cid".into()),
            inline,
        }
    }

    #[test]
    fn full_message() {
        let parsed = ParsedMessage {
            from: Some(Address::named("Ann Lee", "ann@example.com")),
            to: vec![
                Address::new("me@example.org"),
                Address::named("Bob", "bob@example.org"),
            ],
            cc: vec![Address::new("c@example.org")],
            subject: "Plans".into(),
            date: Some(Timestamp::from_secs(0)),
            text: "Sounds good.\n\nOn Mon, Ann wrote:\n> one\n> two\n\n-- \nBob".into(),
            attachments: vec![
                att("a.zip", "application/zip", false),
                att("r.PDF", "application/pdf", false),
                att("pic.png", "image/png", false),
                att("notes", "text/plain", false),
                att("logo.png", "image/png", true),
            ],
            ..ParsedMessage::default()
        };
        let ReaderVm::Message(m) = reader_vm(&snap_with(parsed), 0) else {
            panic!("expected a message");
        };
        assert_eq!(m.subject, "Plans");
        assert_eq!(m.from_name, "Ann Lee");
        assert_eq!(m.from_email, "ann@example.com");
        assert_eq!(m.initials, "AL");
        assert_eq!(m.account_name, "Home");
        assert_eq!(m.account_color, 1);
        assert_eq!(m.to, "To: me@example.org, Bob");
        assert_eq!(m.cc, "Cc: c@example.org");
        assert_eq!(m.date, "Thu, 1 Jan 1970, 00:00");
        assert_eq!(m.blocks.len(), 3);
        assert_eq!(m.blocks[0], BlockVm::Text("Sounds good.".into()));
        let BlockVm::Quote { summary, depth, .. } = &m.blocks[1] else {
            panic!("expected quote");
        };
        assert_eq!(summary, "Show quoted text (3 lines)");
        assert_eq!(*depth, 1);
        assert!(matches!(m.blocks[2], BlockVm::Signature(_)));
        let icons: Vec<_> = m.attachments.iter().map(|c| c.icon).collect();
        assert_eq!(
            icons,
            vec![
                "package-x-generic-symbolic",
                "x-office-document-symbolic",
                "image-x-generic-symbolic",
                "text-x-generic-symbolic"
            ]
        );
        assert_eq!(m.attachments[0].size, "1.5 MB");
    }

    #[test]
    fn minimal_message_has_fallbacks() {
        let parsed = ParsedMessage {
            from: Some(Address::new("x@example.com")),
            text: "> only a quote".into(),
            ..ParsedMessage::default()
        };
        let ReaderVm::Message(m) = reader_vm(&snap_with(parsed), 0) else {
            panic!()
        };
        assert_eq!(m.subject, "(no subject)");
        assert_eq!(m.from_name, "x@example.com");
        assert_eq!(m.from_email, "");
        assert!(m.to.is_empty() && m.cc.is_empty() && m.date.is_empty());
        let BlockVm::Quote { summary, .. } = &m.blocks[0] else {
            panic!()
        };
        assert_eq!(summary, "Show quoted text (1 line)");
    }

    #[test]
    fn missing_from_and_unknown_account() {
        let mut s = snap_with(ParsedMessage::default());
        s.app.accounts.clear();
        let ReaderVm::Message(m) = reader_vm(&s, 0) else {
            panic!()
        };
        assert_eq!(m.from_name, "");
        assert_eq!(m.initials, "?");
        assert_eq!(m.account_name, "");
    }

    #[test]
    fn other_states() {
        let mut s = Snapshot::default();
        assert_eq!(reader_vm(&s, 0), ReaderVm::Empty);
        s.app.reader = Reader::Loading(id());
        assert_eq!(reader_vm(&s, 0), ReaderVm::Loading);
        s.app.reader = Reader::Failed {
            id: id(),
            error: "boom".into(),
        };
        assert_eq!(reader_vm(&s, 0), ReaderVm::Failed("boom".into()));
        s.app.selection.multi = vec![id(), id()];
        assert_eq!(reader_vm(&s, 0), ReaderVm::Multi(2));
    }
}
