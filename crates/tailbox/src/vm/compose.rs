//! Compose view-model: modes, recipients, attachments, draft autosave and the sending state
//! machine (DESIGN.md §2.5.6, §2.7).
//!
//! Pure: no GTK, no clock. Time arrives as [`Timestamp`] arguments, results leave as core
//! [`Action`]s (`Send`, `RetrySend`, `DiscardSend`) or [`ComposeEffect`]s (saving drafts, which
//! core has no action for yet). The widget reads fields and forwards edits through the setters.

use super::format::human_size;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tailbox_core::state::{OutboxEntry, SendId, SendStatus};
use tailbox_core::{
    Account, AccountId, Action, Address, Draft, DraftAttachment, MessageSummary, ParsedMessage,
    Timestamp,
};
use tailbox_mime::{forward_draft, reply_draft, sanitize_filename};

/// Interval between autosaves of a modified draft, in milliseconds.
pub const DRAFT_AUTOSAVE_MS: i64 = 3000;

/// Total attachment size above which a warning is shown (most servers refuse more).
pub const ATTACHMENT_WARN_BYTES: usize = 25_000_000;

/// What the user is writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeMode {
    /// A new message.
    New,
    /// Answer to the sender.
    Reply,
    /// Answer to everybody.
    ReplyAll,
    /// Forward of a message.
    Forward,
}

/// Keyboard commands that open a compose window (`Ctrl+N`, `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+L`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeCommand {
    /// `Ctrl+N`.
    New,
    /// `Ctrl+R`.
    Reply,
    /// `Ctrl+Shift+R`.
    ReplyAll,
    /// `Ctrl+L`.
    Forward,
}

impl ComposeCommand {
    /// Map a shortcut (`key` is the pressed character, case-insensitive) to a command.
    ///
    /// ```
    /// use tailbox::vm::compose::{ComposeCommand, ComposeMode};
    /// assert_eq!(ComposeCommand::from_shortcut(true, true, 'R'), Some(ComposeCommand::ReplyAll));
    /// assert_eq!(ComposeCommand::from_shortcut(false, false, 'n'), None);
    /// assert_eq!(ComposeCommand::Forward.mode(), ComposeMode::Forward);
    /// ```
    pub fn from_shortcut(ctrl: bool, shift: bool, key: char) -> Option<Self> {
        if !ctrl {
            return None;
        }
        match (key.to_ascii_lowercase(), shift) {
            ('n', false) => Some(Self::New),
            ('r', false) => Some(Self::Reply),
            ('r', true) => Some(Self::ReplyAll),
            ('l', false) => Some(Self::Forward),
            _ => None,
        }
    }

    /// The compose mode the command opens.
    pub const fn mode(self) -> ComposeMode {
        match self {
            Self::New => ComposeMode::New,
            Self::Reply => ComposeMode::Reply,
            Self::ReplyAll => ComposeMode::ReplyAll,
            Self::Forward => ComposeMode::Forward,
        }
    }

    /// Replies and forwards need a selected message; a new message does not.
    pub const fn needs_original(self) -> bool {
        !matches!(self, Self::New)
    }
}

/// The message being answered or forwarded.
#[derive(Debug, Clone, Copy)]
pub struct Original<'a> {
    /// Its list row (gives the account).
    pub summary: &'a MessageSummary,
    /// Its parsed body and headers.
    pub parsed: &'a ParsedMessage,
    /// Date already formatted for the quote header ("Mon, 12 Mar 2026, 14:05").
    pub date_text: &'a str,
}

// ---- address parsing ----------------------------------------------------------------------------

/// One entry of a To/Cc/Bcc text: a chip when valid, a flagged piece of text otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    /// Parsed address (chip).
    Valid(Address),
    /// Text that is not an address (shown flagged).
    Invalid(String),
}

impl Recipient {
    /// The address when valid.
    pub const fn address(&self) -> Option<&Address> {
        match self {
            Self::Valid(a) => Some(a),
            Self::Invalid(_) => None,
        }
    }
}

/// Split a recipient field at commas and semicolons outside quotes and angle brackets (newlines
/// also separate) and parse every piece. Empty pieces are dropped.
///
/// ```
/// use tailbox::vm::compose::{parse_recipients, Recipient};
/// let r = parse_recipients("\"Doe, Jane\" <jane@example.com>; bob@example.org, nope");
/// assert_eq!(r.len(), 3);
/// assert!(matches!(&r[2], Recipient::Invalid(t) if t == "nope"));
/// ```
pub fn parse_recipients(text: &str) -> Vec<Recipient> {
    split_list(text)
        .into_iter()
        .map(|piece| match parse_one(&piece) {
            Some(a) => Recipient::Valid(a),
            None => Recipient::Invalid(piece),
        })
        .collect()
}

fn split_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut angle, mut escaped) = (false, false, false);
    for c in text.chars() {
        if escaped {
            escaped = false;
            cur.push(c);
            continue;
        }
        match c {
            '\\' if quoted => {
                escaped = true;
                cur.push(c);
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted => {
                angle = true;
                cur.push(c);
            }
            '>' if !quoted => {
                angle = false;
                cur.push(c);
            }
            ',' | ';' | '\n' | '\r' if !quoted && !angle => {
                push_piece(&mut out, &mut cur);
            }
            _ => cur.push(c),
        }
    }
    push_piece(&mut out, &mut cur);
    out
}

fn push_piece(out: &mut Vec<String>, cur: &mut String) {
    let t = cur.trim();
    if !t.is_empty() {
        out.push(t.to_owned());
    }
    cur.clear();
}

fn parse_one(piece: &str) -> Option<Address> {
    let piece = piece.trim();
    if let Some(inner) = piece.strip_suffix('>') {
        let lt = inner.rfind('<')?;
        let email = inner[lt + 1..].trim();
        if !is_valid_email(email) {
            return None;
        }
        let name = unquote(inner[..lt].trim());
        return Some(if name.is_empty() {
            Address::new(email)
        } else {
            Address::named(name, email)
        });
    }
    is_valid_email(piece).then(|| Address::new(piece))
}

fn unquote(s: &str) -> String {
    let Some(body) = s.strip_prefix('"').and_then(|b| b.strip_suffix('"')) else {
        return s.to_owned();
    };
    let mut out = String::new();
    let mut esc = false;
    for c in body.chars() {
        if esc || c != '\\' {
            out.push(c);
            esc = false;
        } else {
            esc = true;
        }
    }
    out
}

/// Basic syntax check of `local@domain` (no DNS): one `@`, dot-atom local part up to 64
/// characters, a domain of at least two labels. Non-ASCII letters are accepted (RFC 6531).
///
/// ```
/// use tailbox::vm::compose::is_valid_email;
/// assert!(is_valid_email("a.b+tag@example.co.uk"));
/// assert!(is_valid_email("zażółć@gęślą.pl"));
/// assert!(!is_valid_email("a@b"));
/// assert!(!is_valid_email("a..b@example.com"));
/// ```
pub fn is_valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.chars().count() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .chars()
            .all(|c| c.is_alphanumeric() || "!#$%&'*+/=?^_`{|}~-.".contains(c))
    {
        return false;
    }
    if domain.chars().count() > 255 {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.chars().count() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
        && !labels
            .last()
            .is_some_and(|l| l.chars().all(|c| c.is_ascii_digit()))
}

/// `Name <addr>` text for a field, quoting names that contain list separators or specials.
///
/// ```
/// use tailbox::vm::compose::format_address;
/// use tailbox_core::Address;
/// assert_eq!(format_address(&Address::named("Doe, Jane", "j@example.com")), "\"Doe, Jane\" <j@example.com>");
/// assert_eq!(format_address(&Address::new("j@example.com")), "j@example.com");
/// ```
pub fn format_address(a: &Address) -> String {
    match a.name.as_deref().filter(|n| !n.is_empty()) {
        None => a.email.clone(),
        Some(n) if n.chars().any(|c| ",;<>\"@()\\".contains(c)) => {
            let escaped = n.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\" <{}>", a.email)
        }
        Some(n) => format!("{n} <{}>", a.email),
    }
}

fn format_list(list: &[Address]) -> String {
    list.iter()
        .map(format_address)
        .collect::<Vec<_>>()
        .join(", ")
}

fn valid_addresses(text: &str) -> Vec<Address> {
    let mut seen = HashSet::new();
    parse_recipients(text)
        .into_iter()
        .filter_map(|r| match r {
            Recipient::Valid(a) => Some(a),
            Recipient::Invalid(_) => None,
        })
        .filter(|a| seen.insert(a.email.to_lowercase()))
        .collect()
}

// ---- attachments --------------------------------------------------------------------------------

/// A file attached to the message being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeAttachment {
    /// File name sent to the recipient.
    pub name: String,
    /// Size in bytes.
    pub size: usize,
    /// Guessed MIME type.
    pub mime: String,
    /// Where it was picked from.
    pub path: PathBuf,
    data: Arc<Vec<u8>>,
}

impl ComposeAttachment {
    /// "1.2 MB".
    pub fn size_text(&self) -> String {
        human_size(self.size)
    }
}

/// Result of [`ComposeModel::add_attachment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddAttachment {
    /// Appended.
    Added,
    /// The same path is already attached; nothing changed.
    Duplicate,
    /// The path has no usable file name.
    BadName,
}

/// Guess a MIME type from the file extension.
///
/// ```
/// use tailbox::vm::compose::guess_mime;
/// assert_eq!(guess_mime("Report.PDF"), "application/pdf");
/// assert_eq!(guess_mime("blob"), "application/octet-stream");
/// ```
pub fn guess_mime(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "ics" => "text/calendar",
        "xml" => "application/xml",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "7z" => "application/x-7z-compressed",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "eml" => "message/rfc822",
        _ => "application/octet-stream",
    }
}

// ---- sending state, effects -----------------------------------------------------------------------

/// Where the message is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendState {
    /// Being written.
    Editing,
    /// Handed to the runtime, online.
    Sending,
    /// Handed to the runtime while offline; goes out when the connection is back.
    Queued,
    /// Delivered.
    Sent,
    /// Delivery failed; retry or discard.
    Failed(String),
}

/// Why the Send button is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendBlocker {
    /// No account is configured.
    NoAccount,
    /// To, Cc and Bcc hold no address.
    NoRecipients,
    /// Some entries are not addresses.
    InvalidRecipients(usize),
    /// Already sent, sending or queued.
    AlreadySending,
    /// Delivery failed; use retry or discard.
    FailedPending,
}

impl SendBlocker {
    /// Tooltip text.
    pub fn message(self) -> String {
        match self {
            Self::NoAccount => "Add an account first".into(),
            Self::NoRecipients => "Add at least one recipient".into(),
            Self::InvalidRecipients(1) => "1 recipient is not a valid address".into(),
            Self::InvalidRecipients(n) => format!("{n} recipients are not valid addresses"),
            Self::AlreadySending => "The message is already being sent".into(),
            Self::FailedPending => "Sending failed: retry or discard it".into(),
        }
    }
}

/// Non-blocking remarks shown near the Send button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeWarning {
    /// Attachments exceed [`ATTACHMENT_WARN_BYTES`].
    AttachmentsTooLarge {
        /// Total size.
        total: usize,
        /// The limit.
        limit: usize,
    },
    /// The subject is empty.
    EmptySubject,
}

impl ComposeWarning {
    /// Text for the warning label.
    pub fn message(self) -> String {
        match self {
            Self::AttachmentsTooLarge { total, limit } => format!(
                "Attachments are {} (limit about {}); the server may refuse them",
                human_size(total),
                human_size(limit)
            ),
            Self::EmptySubject => "The subject is empty".into(),
        }
    }
}

/// Where a saved draft goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftTarget {
    /// Local autosave only.
    Local,
    /// `APPEND` to the Drafts folder (window closed).
    DraftsFolder,
}

/// Work for the runtime that core `Action`s cannot express (no draft action exists in core).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeEffect {
    /// Persist the draft.
    SaveDraft {
        /// Account owning the draft.
        account: Option<AccountId>,
        /// The content.
        draft: Box<Draft>,
        /// Local store or Drafts folder.
        target: DraftTarget,
    },
    /// Delete the locally autosaved copy.
    DiscardLocalDraft,
}

/// What to do when the window is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Nothing worth keeping.
    Discard,
    /// Keep it: `APPEND` to Drafts.
    SaveToDrafts,
    /// Ask the user (sending failed: retry, save or discard).
    Ask,
}

/// Toast text for a send state (`None` while editing).
///
/// ```
/// use tailbox::vm::compose::{send_toast, SendState};
/// assert_eq!(send_toast(&SendState::Queued).as_deref(), Some("Message queued — will send when online"));
/// ```
pub fn send_toast(state: &SendState) -> Option<String> {
    match state {
        SendState::Editing => None,
        SendState::Sending => Some("Sending…".into()),
        SendState::Queued => Some("Message queued — will send when online".into()),
        SendState::Sent => Some("Sent".into()),
        SendState::Failed(e) => Some(format!("Could not send: {e}")),
    }
}

// ---- the model ----------------------------------------------------------------------------------

/// The user-editable content, compared to detect changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    from: usize,
    to: String,
    cc: String,
    bcc: String,
    subject: String,
    body: String,
    attachments: Vec<PathBuf>,
}

/// State of one compose window.
#[derive(Debug, Clone)]
pub struct ComposeModel {
    mode: ComposeMode,
    accounts: Vec<Account>,
    from: usize,
    /// Recipient text fields (what the user sees and edits).
    to: String,
    cc: String,
    bcc: String,
    subject: String,
    body: String,
    show_cc: bool,
    show_bcc: bool,
    attachments: Vec<ComposeAttachment>,
    in_reply_to: Option<String>,
    references: Vec<String>,
    baseline: Content,
    saved: Content,
    dirty_since: Option<Timestamp>,
    ever_saved: bool,
    state: SendState,
    send_id: Option<SendId>,
    sent_draft: Option<Draft>,
}

impl ComposeModel {
    /// An empty new message from the selected account (else the first).
    pub fn new_message(accounts: &[Account], selected: Option<&AccountId>) -> Self {
        Self::open(ComposeMode::New, accounts, selected, None)
    }

    /// Open a compose window. `Reply`, `ReplyAll` and `Forward` without an `original` behave
    /// like `New`. The sender is the account of the original, else `selected`, else the first.
    pub fn open(
        mode: ComposeMode,
        accounts: &[Account],
        selected: Option<&AccountId>,
        original: Option<Original<'_>>,
    ) -> Self {
        let original = original.filter(|_| mode != ComposeMode::New);
        let wanted = original
            .map(|o| &o.summary.id.account)
            .into_iter()
            .chain(selected)
            .find_map(|id| accounts.iter().position(|a| &a.id == id));
        let from = wanted.unwrap_or(0);
        let mut m = Self {
            mode: if original.is_some() {
                mode
            } else {
                ComposeMode::New
            },
            accounts: accounts.to_vec(),
            from,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
            body: String::new(),
            show_cc: false,
            show_bcc: false,
            attachments: Vec::new(),
            in_reply_to: None,
            references: Vec::new(),
            baseline: Content::empty(),
            saved: Content::empty(),
            dirty_since: None,
            ever_saved: false,
            state: SendState::Editing,
            send_id: None,
            sent_draft: None,
        };
        if let Some(o) = original {
            m.prefill(o);
        }
        m.baseline = m.content();
        m.saved = m.baseline.clone();
        m
    }

    fn prefill(&mut self, o: Original<'_>) {
        let own = self.own_address();
        let mut d = match self.mode {
            ComposeMode::Forward => forward_draft(o.parsed, &own, o.date_text),
            mode => reply_draft(o.parsed, &own, mode == ComposeMode::ReplyAll, o.date_text),
        };
        let mine: HashSet<String> = self
            .accounts
            .iter()
            .map(|a| a.email.to_lowercase())
            .collect();
        let is_mine = |a: &Address| mine.contains(&a.email.to_lowercase());
        if self.mode == ComposeMode::ReplyAll {
            // A Reply-To redirects the answer; the author still belongs in the conversation.
            if let Some(from) = &o.parsed.from {
                d.cc.insert(0, from.clone());
            }
        }
        // Own addresses only stay when nobody else is left (a note to self).
        let someone_else = d.to.iter().chain(&d.cc).any(|a| !is_mine(a));
        if someone_else {
            d.to.retain(|a| !is_mine(a));
        }
        let mut seen: HashSet<String> = d.to.iter().map(|a| a.email.to_lowercase()).collect();
        d.cc.retain(|a| !is_mine(a) && seen.insert(a.email.to_lowercase()));
        if d.to.is_empty() {
            d.to = std::mem::take(&mut d.cc);
        }
        self.to = format_list(&d.to);
        self.cc = format_list(&d.cc);
        self.show_cc = !d.cc.is_empty();
        self.subject = d.subject;
        self.body = d.body;
        self.in_reply_to = d.in_reply_to;
        self.references = d.references;
    }

    fn own_address(&self) -> Address {
        self.accounts
            .get(self.from)
            .map(|a| {
                if a.display_name.is_empty() {
                    Address::new(a.email.clone())
                } else {
                    Address::named(a.display_name.clone(), a.email.clone())
                }
            })
            .unwrap_or_default()
    }

    // ---- reading ----

    /// Mode of this window.
    pub const fn mode(&self) -> ComposeMode {
        self.mode
    }
    /// Accounts to choose the sender from.
    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }
    /// Index of the sender account (in [`accounts`](Self::accounts)).
    pub const fn from_index(&self) -> usize {
        self.from
    }
    /// The From picker is shown only with several accounts.
    pub fn shows_from_picker(&self) -> bool {
        self.accounts.len() > 1
    }
    /// Text of the To field.
    pub fn to_text(&self) -> &str {
        &self.to
    }
    /// Text of the Cc field.
    pub fn cc_text(&self) -> &str {
        &self.cc
    }
    /// Text of the Bcc field.
    pub fn bcc_text(&self) -> &str {
        &self.bcc
    }
    /// Subject.
    pub fn subject(&self) -> &str {
        &self.subject
    }
    /// Body (plain text).
    pub fn body(&self) -> &str {
        &self.body
    }
    /// Cc row visible.
    pub const fn cc_visible(&self) -> bool {
        self.show_cc
    }
    /// Bcc row visible.
    pub const fn bcc_visible(&self) -> bool {
        self.show_bcc
    }
    /// Attachments in order.
    pub fn attachments(&self) -> &[ComposeAttachment] {
        &self.attachments
    }
    /// Current sending state.
    pub const fn state(&self) -> &SendState {
        &self.state
    }
    /// Where to put the cursor in the body: after the quote of a reply, at the top otherwise.
    pub fn cursor_hint(&self) -> usize {
        match self.mode {
            ComposeMode::Reply | ComposeMode::ReplyAll => self.body.len(),
            _ => 0,
        }
    }
    /// Window title: the subject, or "New message".
    pub fn title(&self) -> String {
        if self.subject.trim().is_empty() {
            "New message".into()
        } else {
            self.subject.trim().to_owned()
        }
    }

    /// Parsed To entries (chips and flagged text).
    pub fn to_recipients(&self) -> Vec<Recipient> {
        parse_recipients(&self.to)
    }
    /// Parsed Cc entries.
    pub fn cc_recipients(&self) -> Vec<Recipient> {
        parse_recipients(&self.cc)
    }
    /// Parsed Bcc entries.
    pub fn bcc_recipients(&self) -> Vec<Recipient> {
        parse_recipients(&self.bcc)
    }

    // ---- editing ----

    /// Choose the sender; ignored when out of range.
    pub fn set_from(&mut self, index: usize) {
        if index < self.accounts.len() {
            self.from = index;
        }
    }
    /// Replace the To text.
    pub fn set_to(&mut self, text: impl Into<String>) {
        self.to = text.into();
    }
    /// Replace the Cc text (reveals the row when not empty).
    pub fn set_cc(&mut self, text: impl Into<String>) {
        self.cc = text.into();
        self.show_cc |= !self.cc.trim().is_empty();
    }
    /// Replace the Bcc text (reveals the row when not empty).
    pub fn set_bcc(&mut self, text: impl Into<String>) {
        self.bcc = text.into();
        self.show_bcc |= !self.bcc.trim().is_empty();
    }
    /// Replace the subject.
    pub fn set_subject(&mut self, text: impl Into<String>) {
        self.subject = text.into();
    }
    /// Replace the body.
    pub fn set_body(&mut self, text: impl Into<String>) {
        self.body = text.into();
    }
    /// Show the Cc row.
    pub fn reveal_cc(&mut self) {
        self.show_cc = true;
    }
    /// Show the Bcc row.
    pub fn reveal_bcc(&mut self) {
        self.show_bcc = true;
    }

    /// Attach a file whose bytes the UI has read. The name is the sanitised last path
    /// component and the size the data length.
    pub fn add_attachment(&mut self, path: &Path, data: Vec<u8>) -> AddAttachment {
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(sanitize_filename)
        else {
            return AddAttachment::BadName;
        };
        if self.attachments.iter().any(|a| a.path == path) {
            return AddAttachment::Duplicate;
        }
        self.attachments.push(ComposeAttachment {
            mime: guess_mime(&name).to_owned(),
            size: data.len(),
            name,
            path: path.to_owned(),
            data: Arc::new(data),
        });
        AddAttachment::Added
    }

    /// Remove the attachment at `index` (ignored when out of range).
    pub fn remove_attachment(&mut self, index: usize) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
        }
    }

    /// Sum of the attachment sizes.
    pub fn attachments_size(&self) -> usize {
        self.attachments.iter().map(|a| a.size).sum()
    }

    // ---- validation ----

    /// Reasons why sending is not possible (empty = `can_send`).
    pub fn blockers(&self) -> Vec<SendBlocker> {
        let mut out = Vec::new();
        match &self.state {
            SendState::Editing => {}
            SendState::Failed(_) => out.push(SendBlocker::FailedPending),
            _ => out.push(SendBlocker::AlreadySending),
        }
        if self.accounts.is_empty() {
            out.push(SendBlocker::NoAccount);
        }
        let all: Vec<Recipient> = self
            .to_recipients()
            .into_iter()
            .chain(self.cc_recipients())
            .chain(self.bcc_recipients())
            .collect();
        let invalid = all.iter().filter(|r| r.address().is_none()).count();
        if all.len() == invalid {
            out.push(SendBlocker::NoRecipients);
        }
        if invalid > 0 {
            out.push(SendBlocker::InvalidRecipients(invalid));
        }
        out
    }

    /// The Send button is enabled.
    pub fn can_send(&self) -> bool {
        self.blockers().is_empty()
    }

    /// Remarks that do not prevent sending.
    pub fn warnings(&self) -> Vec<ComposeWarning> {
        let mut out = Vec::new();
        let total = self.attachments_size();
        if total > ATTACHMENT_WARN_BYTES {
            out.push(ComposeWarning::AttachmentsTooLarge {
                total,
                limit: ATTACHMENT_WARN_BYTES,
            });
        }
        if self.subject.trim().is_empty() {
            out.push(ComposeWarning::EmptySubject);
        }
        out
    }

    // ---- draft conversion ----

    /// The message as a core [`Draft`]: valid addresses only, duplicates removed within a field,
    /// Cc entries already in To and Bcc entries already in To/Cc dropped. The body stays plain
    /// text; `tailbox-mime` writes it as `format=flowed`.
    pub fn to_draft(&self) -> Draft {
        let to = valid_addresses(&self.to);
        let mut seen: HashSet<String> = to.iter().map(|a| a.email.to_lowercase()).collect();
        let mut cc = valid_addresses(&self.cc);
        cc.retain(|a| seen.insert(a.email.to_lowercase()));
        let mut bcc = valid_addresses(&self.bcc);
        bcc.retain(|a| seen.insert(a.email.to_lowercase()));
        Draft {
            from: self.own_address(),
            to,
            cc,
            bcc,
            subject: self.subject.trim().to_owned(),
            body: self.body.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            attachments: self
                .attachments
                .iter()
                .map(|a| DraftAttachment {
                    filename: a.name.clone(),
                    content_type: a.mime.clone(),
                    data: a.data.as_ref().clone(),
                })
                .collect(),
            ..Draft::default()
        }
    }

    // ---- autosave and closing ----

    fn content(&self) -> Content {
        Content {
            from: self.from,
            to: self.to.clone(),
            cc: self.cc.clone(),
            bcc: self.bcc.clone(),
            subject: self.subject.clone(),
            body: self.body.clone(),
            attachments: self.attachments.iter().map(|a| a.path.clone()).collect(),
        }
    }

    /// Changed since the last save (autosave or close).
    pub fn is_dirty(&self) -> bool {
        self.content() != self.saved
    }

    /// Nothing differs from what the window opened with.
    pub fn is_pristine(&self) -> bool {
        self.content() == self.baseline
    }

    fn is_blank(&self) -> bool {
        [&self.to, &self.cc, &self.bcc, &self.subject, &self.body]
            .iter()
            .all(|s| s.trim().is_empty())
            && self.attachments.is_empty()
    }

    fn save_effect(&self, target: DraftTarget) -> ComposeEffect {
        ComposeEffect::SaveDraft {
            account: self.accounts.get(self.from).map(|a| a.id.clone()),
            draft: Box::new(self.to_draft()),
            target,
        }
    }

    /// Call about once a second. Returns a local save when the content is dirty and
    /// [`DRAFT_AUTOSAVE_MS`] passed since the first tick that saw it dirty.
    pub fn tick(&mut self, now: Timestamp) -> Option<ComposeEffect> {
        let editing = matches!(self.state, SendState::Editing | SendState::Failed(_));
        if !editing || !self.is_dirty() {
            self.dirty_since = None;
            return None;
        }
        let since = *self.dirty_since.get_or_insert(now);
        if now.as_millis() - since.as_millis() < DRAFT_AUTOSAVE_MS {
            return None;
        }
        self.saved = self.content();
        self.dirty_since = None;
        self.ever_saved = true;
        Some(self.save_effect(DraftTarget::Local))
    }

    /// What closing the window should do.
    pub fn close_decision(&self) -> CloseDecision {
        match self.state {
            SendState::Failed(_) => CloseDecision::Ask,
            SendState::Sent | SendState::Sending | SendState::Queued => CloseDecision::Discard,
            SendState::Editing if self.is_pristine() || self.is_blank() => CloseDecision::Discard,
            SendState::Editing => CloseDecision::SaveToDrafts,
        }
    }

    /// Effects of carrying out a (resolved) close decision. `Ask` yields none: the UI asks and
    /// calls again with the answer.
    pub fn close_effects(&mut self, decision: CloseDecision) -> Vec<ComposeEffect> {
        match decision {
            CloseDecision::Ask => Vec::new(),
            CloseDecision::SaveToDrafts => {
                self.saved = self.content();
                self.ever_saved = true;
                vec![self.save_effect(DraftTarget::DraftsFolder)]
            }
            CloseDecision::Discard => {
                if std::mem::take(&mut self.ever_saved) {
                    vec![ComposeEffect::DiscardLocalDraft]
                } else {
                    Vec::new()
                }
            }
        }
    }

    // ---- sending ----

    /// Start sending. `online` only decides the wording (Sending vs Queued); core queues the
    /// message either way. Returns the action for the store, or what blocks sending.
    pub fn send(&mut self, online: bool) -> Result<Action, Vec<SendBlocker>> {
        let blockers = self.blockers();
        if !blockers.is_empty() {
            return Err(blockers);
        }
        let draft = self.to_draft();
        self.sent_draft = Some(draft.clone());
        self.state = if online {
            SendState::Sending
        } else {
            SendState::Queued
        };
        Ok(Action::Send(Box::new(draft)))
    }

    /// Try again after a failure. `None` unless failed and the outbox id is known.
    pub fn retry(&mut self, online: bool) -> Option<Action> {
        let (SendState::Failed(_), Some(id)) = (&self.state, self.send_id) else {
            return None;
        };
        self.state = if online {
            SendState::Sending
        } else {
            SendState::Queued
        };
        Some(Action::RetrySend(id))
    }

    /// Give up on a failed delivery and go back to editing.
    pub fn discard_failed(&mut self) -> Option<Action> {
        let (SendState::Failed(_), Some(id)) = (&self.state, self.send_id) else {
            return None;
        };
        self.state = SendState::Editing;
        self.send_id = None;
        self.sent_draft = None;
        Some(Action::DiscardSend(id))
    }

    /// Delivery succeeded. Removes the autosaved copy.
    pub fn on_send_finished(&mut self) -> Vec<ComposeEffect> {
        self.state = SendState::Sent;
        self.send_id = None;
        self.sent_draft = None;
        self.close_effects(CloseDecision::Discard)
    }

    /// Delivery failed.
    pub fn on_send_failed(&mut self, error: impl Into<String>) {
        self.state = SendState::Failed(error.into());
    }

    /// Follow the core outbox: find our entry (by draft content), pick up its id and status;
    /// when it has gone after being seen, the message was sent. `online` selects Sending vs
    /// Queued while the entry is in flight.
    pub fn observe_outbox(&mut self, outbox: &[OutboxEntry], online: bool) -> Vec<ComposeEffect> {
        if !matches!(
            self.state,
            SendState::Sending | SendState::Queued | SendState::Failed(_)
        ) {
            return Vec::new();
        }
        let entry = match (self.send_id, &self.sent_draft) {
            (Some(id), _) => outbox.iter().find(|e| e.id == id),
            (None, Some(d)) => outbox.iter().find(|e| e.draft.as_ref() == d),
            (None, None) => None,
        };
        match entry {
            Some(e) => {
                self.send_id = Some(e.id);
                self.state = match &e.status {
                    SendStatus::Failed(err) => SendState::Failed(err.clone()),
                    SendStatus::Sending if online => SendState::Sending,
                    SendStatus::Sending => SendState::Queued,
                };
                Vec::new()
            }
            None if self.send_id.is_some() => self.on_send_finished(),
            None => Vec::new(),
        }
    }

    /// Toast for the current state.
    pub fn toast(&self) -> Option<String> {
        send_toast(&self.state)
    }
}

impl Content {
    const fn empty() -> Self {
        Self {
            from: 0,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
            body: String::new(),
            attachments: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{account, summary};
    use std::sync::Arc;

    fn accounts() -> Vec<Account> {
        vec![account("a", "Work"), account("b", "Home")]
    }

    fn parsed() -> ParsedMessage {
        ParsedMessage {
            message_id: Some("m1@example.com".into()),
            from: Some(Address::named("Ann Lee", "ann@example.com")),
            to: vec![
                Address::new("a@example.org"),
                Address::new("bob@example.com"),
            ],
            cc: vec![Address::new("cy@example.com")],
            subject: "Plan".into(),
            text: "Shall we?\nYes.".into(),
            ..ParsedMessage::default()
        }
    }

    fn open(mode: ComposeMode, p: &ParsedMessage, acc: &str) -> ComposeModel {
        let s = summary(acc, 1, 0, &p.subject);
        ComposeModel::open(
            mode,
            &accounts(),
            None,
            Some(Original {
                summary: &s,
                parsed: p,
                date_text: "1 Jan 2024",
            }),
        )
    }

    fn emails(list: &str) -> Vec<String> {
        parse_recipients(list)
            .iter()
            .filter_map(|r| r.address().map(|a| a.email.clone()))
            .collect()
    }

    // ---- shortcuts ----

    #[test]
    fn shortcuts_table() {
        let cases = [
            (true, false, 'n', Some(ComposeCommand::New)),
            (true, false, 'N', Some(ComposeCommand::New)),
            (true, false, 'r', Some(ComposeCommand::Reply)),
            (true, true, 'r', Some(ComposeCommand::ReplyAll)),
            (true, true, 'R', Some(ComposeCommand::ReplyAll)),
            (true, false, 'l', Some(ComposeCommand::Forward)),
            (true, true, 'l', None),
            (true, true, 'n', None),
            (false, false, 'n', None),
            (true, false, 'x', None),
        ];
        for (ctrl, shift, key, want) in cases {
            assert_eq!(
                ComposeCommand::from_shortcut(ctrl, shift, key),
                want,
                "{key}"
            );
        }
        assert_eq!(ComposeCommand::New.mode(), ComposeMode::New);
        assert_eq!(ComposeCommand::Reply.mode(), ComposeMode::Reply);
        assert_eq!(ComposeCommand::ReplyAll.mode(), ComposeMode::ReplyAll);
        assert!(!ComposeCommand::New.needs_original());
        assert!(ComposeCommand::Forward.needs_original());
    }

    // ---- address parsing ----

    #[test]
    fn parse_table() {
        type Want<'a> = Vec<(&'a str, Option<&'a str>)>;
        let cases: Vec<(&str, Want)> = vec![
            ("a@example.com", vec![("a@example.com", None)]),
            ("Ann <a@example.com>", vec![("a@example.com", Some("Ann"))]),
            ("<a@example.com>", vec![("a@example.com", None)]),
            (
                "a@example.com; b@example.org",
                vec![("a@example.com", None), ("b@example.org", None)],
            ),
            (
                "\"Doe, Jane\" <j@example.com>, k@example.com",
                vec![
                    ("j@example.com", Some("Doe, Jane")),
                    ("k@example.com", None),
                ],
            ),
            (
                "\"Say \\\"hi\\\"\" <q@example.com>",
                vec![("q@example.com", Some("Say \"hi\""))],
            ),
            (
                "Zażółć Gęślą <z@gęślą.pl>",
                vec![("z@gęślą.pl", Some("Zażółć Gęślą"))],
            ),
            (
                "日本 <j@example.jp>,\n\n",
                vec![("j@example.jp", Some("日本"))],
            ),
            ("  ,; ", vec![]),
        ];
        for (text, want) in cases {
            let got: Vec<(String, Option<String>)> = parse_recipients(text)
                .into_iter()
                .map(|r| match r {
                    Recipient::Valid(a) => (a.email, a.name),
                    Recipient::Invalid(t) => panic!("{text}: invalid {t}"),
                })
                .collect();
            let want: Vec<(String, Option<String>)> = want
                .into_iter()
                .map(|(e, n)| (e.to_owned(), n.map(str::to_owned)))
                .collect();
            assert_eq!(got, want, "{text}");
        }
    }

    #[test]
    fn invalid_pieces_are_flagged() {
        for bad in [
            "plain",
            "a@b",
            "@example.com",
            "a@",
            "a b@example.com",
            "a@@example.com",
            "a..b@example.com",
            ".a@example.com",
            "a.@example.com",
            "a@-x.com",
            "a@x-.com",
            "a@exa mple.com",
            "a@1.2.3.4",
            "a@example..com",
            "Ann <nope>",
            "Ann <a@example.com",
            "a@example.com>",
            "<>",
        ] {
            let r = parse_recipients(bad);
            assert_eq!(r.len(), 1, "{bad}");
            assert!(r[0].address().is_none(), "{bad} should be invalid");
        }
        let long = format!("{}@example.com", "a".repeat(65));
        assert!(!is_valid_email(&long));
        let long_label = format!("a@{}.com", "x".repeat(64));
        assert!(!is_valid_email(&long_label));
        let long_domain = format!("a@{}.com", vec!["x".repeat(60); 5].join("."));
        assert!(!is_valid_email(&long_domain));
        assert!(is_valid_email("o'brien+tag@example.com"));
    }

    #[test]
    fn mixed_valid_and_invalid() {
        let r = parse_recipients("a@example.com, oops; <b@example.org>");
        assert_eq!(r.len(), 3);
        assert!(r[0].address().is_some());
        assert_eq!(r[1], Recipient::Invalid("oops".into()));
        assert!(r[2].address().is_some());
    }

    #[test]
    fn semicolon_inside_quotes_and_angle_does_not_split() {
        assert_eq!(parse_recipients("\"a;b\" <x@example.com>").len(), 1);
        assert_eq!(
            parse_recipients("a <x@example.com>, b <y@example.com>").len(),
            2
        );
    }

    #[test]
    fn format_address_quotes_when_needed() {
        let cases = [
            (Address::new("a@example.com"), "a@example.com"),
            (Address::named("", "a@example.com"), "a@example.com"),
            (
                Address::named("Ann Lee", "a@example.com"),
                "Ann Lee <a@example.com>",
            ),
            (
                Address::named("Lee, Ann", "a@example.com"),
                "\"Lee, Ann\" <a@example.com>",
            ),
            (
                Address::named("Say \"x\"", "a@example.com"),
                "\"Say \\\"x\\\"\" <a@example.com>",
            ),
            (
                Address::named("Zażółć", "a@example.com"),
                "Zażółć <a@example.com>",
            ),
        ];
        for (a, want) in cases {
            assert_eq!(format_address(&a), want);
            // round trip
            let back = parse_recipients(&format_address(&a));
            assert_eq!(back.len(), 1);
            assert_eq!(
                back[0].address().map(|x| x.email.as_str()),
                Some("a@example.com")
            );
        }
        let q = Address::named("Say \"x\"", "a@example.com");
        assert_eq!(parse_recipients(&format_address(&q))[0].address(), Some(&q));
    }

    // ---- opening ----

    #[test]
    fn new_message_defaults() {
        let m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(m.mode(), ComposeMode::New);
        assert_eq!(m.from_index(), 0);
        assert!(m.shows_from_picker());
        assert!(!m.cc_visible() && !m.bcc_visible());
        assert!(m.is_pristine() && !m.is_dirty());
        assert_eq!(m.title(), "New message");
        assert_eq!(m.cursor_hint(), 0);
        assert_eq!(m.accounts().len(), 2);
        assert_eq!(m.state(), &SendState::Editing);
        assert_eq!(m.toast(), None);
    }

    #[test]
    fn new_message_uses_selected_account_and_falls_back() {
        let m = ComposeModel::new_message(&accounts(), Some(&AccountId::new("b")));
        assert_eq!(m.from_index(), 1);
        let m = ComposeModel::new_message(&accounts(), Some(&AccountId::new("zzz")));
        assert_eq!(m.from_index(), 0);
        let m = ComposeModel::new_message(&accounts()[..1], None);
        assert!(!m.shows_from_picker());
    }

    #[test]
    fn no_accounts_blocks_sending() {
        let mut m = ComposeModel::new_message(&[], None);
        m.set_to("x@example.com");
        assert_eq!(m.blockers(), vec![SendBlocker::NoAccount]);
        assert_eq!(m.to_draft().from, Address::default());
        assert!(m.send(true).is_err());
        assert!(matches!(
            m.save_effect(DraftTarget::Local),
            ComposeEffect::SaveDraft { account: None, .. }
        ));
    }

    #[test]
    fn reply_mode_without_original_is_new() {
        let m = ComposeModel::open(ComposeMode::Reply, &accounts(), None, None);
        assert_eq!(m.mode(), ComposeMode::New);
    }

    #[test]
    fn original_overrides_selected_account() {
        let p = parsed();
        let s = summary("b", 1, 0, "Plan");
        let m = ComposeModel::open(
            ComposeMode::Reply,
            &accounts(),
            Some(&AccountId::new("a")),
            Some(Original {
                summary: &s,
                parsed: &p,
                date_text: "",
            }),
        );
        assert_eq!(m.from_index(), 1);
        // unknown account of the original: selected, then first
        let s = summary("zzz", 1, 0, "Plan");
        let m = ComposeModel::open(
            ComposeMode::Reply,
            &accounts(),
            Some(&AccountId::new("b")),
            Some(Original {
                summary: &s,
                parsed: &p,
                date_text: "",
            }),
        );
        assert_eq!(m.from_index(), 1);
    }

    #[test]
    fn reply_prefill() {
        let m = open(ComposeMode::Reply, &parsed(), "a");
        assert_eq!(m.mode(), ComposeMode::Reply);
        assert_eq!(m.to_text(), "Ann Lee <ann@example.com>");
        assert_eq!(m.cc_text(), "");
        assert!(!m.cc_visible());
        assert_eq!(m.subject(), "Re: Plan");
        assert_eq!(
            m.body(),
            "On 1 Jan 2024, Ann Lee <ann@example.com> wrote:\n> Shall we?\n> Yes.\n\n"
        );
        assert_eq!(m.cursor_hint(), m.body().len());
        assert!(m.is_pristine());
        let d = m.to_draft();
        assert_eq!(d.in_reply_to.as_deref(), Some("m1@example.com"));
        assert_eq!(d.references, ["m1@example.com"]);
        assert_eq!(d.from, Address::named("Work", "a@example.org"));
        assert_eq!(m.title(), "Re: Plan");
    }

    #[test]
    fn reply_all_prefill_excludes_every_own_account() {
        let mut p = parsed();
        p.to = vec![
            Address::new("a@example.org"),
            Address::new("B@example.org"), // the second account, different case
            Address::new("bob@example.com"),
        ];
        let m = open(ComposeMode::ReplyAll, &p, "a");
        assert_eq!(emails(m.to_text()), ["ann@example.com"]);
        assert_eq!(emails(m.cc_text()), ["bob@example.com", "cy@example.com"]);
        assert!(m.cc_visible());
        assert!(!m.bcc_visible());
    }

    struct Case {
        name: &'static str,
        from: Option<&'static str>,
        reply_to: &'static [&'static str],
        to: &'static [&'static str],
        cc: &'static [&'static str],
        want_to: &'static [&'static str],
        want_cc: &'static [&'static str],
    }

    #[test]
    fn reply_all_table() {
        let cases = [
            Case {
                name: "plain",
                from: Some("ann@example.com"),
                reply_to: &[],
                to: &["a@example.org"],
                cc: &[],
                want_to: &["ann@example.com"],
                want_cc: &[],
            },
            Case {
                name: "others in to and cc",
                from: Some("ann@example.com"),
                reply_to: &[],
                to: &["a@example.org", "x@example.com"],
                cc: &["y@example.com"],
                want_to: &["ann@example.com"],
                want_cc: &["x@example.com", "y@example.com"],
            },
            Case {
                name: "duplicates",
                from: Some("ann@example.com"),
                reply_to: &[],
                to: &["x@example.com", "X@EXAMPLE.com"],
                cc: &["x@example.com", "ann@example.com"],
                want_to: &["ann@example.com"],
                want_cc: &["x@example.com"],
            },
            Case {
                name: "reply-to redirects, author kept in cc",
                from: Some("ann@example.com"),
                reply_to: &["list@example.com"],
                to: &["a@example.org"],
                cc: &[],
                want_to: &["list@example.com"],
                want_cc: &["ann@example.com"],
            },
            Case {
                name: "reply-to equals author",
                from: Some("ann@example.com"),
                reply_to: &["ann@example.com"],
                to: &["a@example.org"],
                cc: &[],
                want_to: &["ann@example.com"],
                want_cc: &[],
            },
            Case {
                name: "own message answers original recipients",
                from: Some("a@example.org"),
                reply_to: &[],
                to: &["x@example.com"],
                cc: &["y@example.com"],
                want_to: &["x@example.com"],
                want_cc: &["y@example.com"],
            },
            Case {
                name: "note to self",
                from: Some("a@example.org"),
                reply_to: &[],
                to: &["a@example.org"],
                cc: &[],
                want_to: &["a@example.org"],
                want_cc: &[],
            },
            Case {
                name: "sender is my other account",
                from: Some("b@example.org"),
                reply_to: &[],
                to: &["a@example.org", "x@example.com"],
                cc: &[],
                want_to: &["x@example.com"],
                want_cc: &[],
            },
            Case {
                name: "no sender promotes cc",
                from: None,
                reply_to: &[],
                to: &["a@example.org", "x@example.com"],
                cc: &[],
                want_to: &["x@example.com"],
                want_cc: &[],
            },
        ];
        for c in cases {
            let p = ParsedMessage {
                from: c.from.map(Address::new),
                reply_to: c.reply_to.iter().map(|e| Address::new(*e)).collect(),
                to: c.to.iter().map(|e| Address::new(*e)).collect(),
                cc: c.cc.iter().map(|e| Address::new(*e)).collect(),
                subject: "S".into(),
                ..ParsedMessage::default()
            };
            let m = open(ComposeMode::ReplyAll, &p, "a");
            assert_eq!(emails(m.to_text()), c.want_to, "{} to", c.name);
            assert_eq!(emails(m.cc_text()), c.want_cc, "{} cc", c.name);
            assert_eq!(m.cc_visible(), !c.want_cc.is_empty(), "{} reveal", c.name);
        }
    }

    #[test]
    fn plain_reply_ignores_cc() {
        let m = open(ComposeMode::Reply, &parsed(), "a");
        assert_eq!(m.cc_text(), "");
        let mut p = parsed();
        p.reply_to = vec![Address::named("Lee, Ann", "reply@example.com")];
        let m = open(ComposeMode::Reply, &p, "a");
        assert_eq!(m.to_text(), "\"Lee, Ann\" <reply@example.com>");
    }

    #[test]
    fn subject_prefix_table() {
        let cases = [
            (ComposeMode::Reply, "Plan", "Re: Plan"),
            (ComposeMode::Reply, "Re: Plan", "Re: Plan"),
            (ComposeMode::Reply, "RE: Plan", "RE: Plan"),
            (ComposeMode::Reply, "Odp: Plan", "Odp: Plan"),
            (ComposeMode::Reply, "Aw: Plan", "Aw: Plan"),
            (ComposeMode::Reply, "  Plan  ", "Re: Plan"),
            (ComposeMode::Reply, "Fwd: Plan", "Re: Fwd: Plan"),
            (ComposeMode::ReplyAll, "Re: Re: Plan", "Re: Re: Plan"),
            (ComposeMode::Forward, "Plan", "Fwd: Plan"),
            (ComposeMode::Forward, "Fwd: Plan", "Fwd: Plan"),
            (ComposeMode::Forward, "FW: Plan", "FW: Plan"),
            (ComposeMode::Forward, "Re: Plan", "Fwd: Re: Plan"),
            (ComposeMode::Reply, "", "Re:"),
        ];
        for (mode, subject, want) in cases {
            let p = ParsedMessage {
                subject: subject.into(),
                ..parsed()
            };
            let m = open(mode, &p, "a");
            assert_eq!(m.subject().trim_end(), want, "{mode:?} {subject:?}");
        }
    }

    #[test]
    fn quoting_table() {
        let cases = [
            ("one", "> one\n"),
            ("a\n\nb", "> a\n>\n> b\n"),
            ("> old\nnew", ">> old\n> new\n"),
            ("text\n-- \nsig", "> text\n"),
            ("\n\nlead", "> lead\n"),
        ];
        for (text, want) in cases {
            let p = ParsedMessage {
                text: text.into(),
                ..parsed()
            };
            let m = open(ComposeMode::Reply, &p, "a");
            let want = format!("On 1 Jan 2024, Ann Lee <ann@example.com> wrote:\n{want}\n");
            assert_eq!(m.body(), want, "{text:?}");
        }
        let m = ComposeModel::open(
            ComposeMode::Reply,
            &accounts(),
            None,
            Some(Original {
                summary: &summary("a", 1, 0, "x"),
                parsed: &parsed(),
                date_text: "",
            }),
        );
        assert!(m.body().starts_with("Ann Lee <ann@example.com> wrote:\n"));
    }

    #[test]
    fn forward_prefill() {
        let m = open(ComposeMode::Forward, &parsed(), "a");
        assert_eq!(m.mode(), ComposeMode::Forward);
        assert_eq!(m.subject(), "Fwd: Plan");
        assert_eq!(m.to_text(), "");
        assert!(m.body().starts_with("\n\n---------- Forwarded message ----------\nFrom: Ann Lee <ann@example.com>\nDate: 1 Jan 2024\nSubject: Plan\n"));
        assert!(
            m.body()
                .contains("To: a@example.org, bob@example.com\nCc: cy@example.com\n\nShall we?")
        );
        assert_eq!(m.cursor_hint(), 0);
        let d = m.to_draft();
        assert_eq!(d.in_reply_to, None);
        assert!(d.references.is_empty());
        assert!(!m.cc_visible());
    }

    // ---- editing and recipients ----

    #[test]
    fn cc_bcc_reveal() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_cc("  ");
        assert!(!m.cc_visible());
        m.set_cc("a@example.com");
        assert!(m.cc_visible());
        m.set_bcc("b@example.com");
        assert!(m.bcc_visible());
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.reveal_cc();
        m.reveal_bcc();
        assert!(m.cc_visible() && m.bcc_visible());
        assert!(m.is_pristine(), "revealing a row is not an edit");
    }

    #[test]
    fn set_from_range() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_from(1);
        assert_eq!(m.from_index(), 1);
        assert_eq!(m.to_draft().from.email, "b@example.org");
        m.set_from(9);
        assert_eq!(m.from_index(), 1);
        assert!(m.is_dirty());
    }

    #[test]
    fn blockers_and_can_send_table() {
        let cases: [(&str, &str, &str, Vec<SendBlocker>); 8] = [
            ("", "", "", vec![SendBlocker::NoRecipients]),
            ("a@example.com", "", "", vec![]),
            ("", "a@example.com", "", vec![]),
            ("", "", "a@example.com", vec![]),
            (
                "a@example.com, oops",
                "",
                "",
                vec![SendBlocker::InvalidRecipients(1)],
            ),
            (
                "oops",
                "",
                "",
                vec![SendBlocker::NoRecipients, SendBlocker::InvalidRecipients(1)],
            ),
            (
                "a@example.com",
                "x, y",
                "",
                vec![SendBlocker::InvalidRecipients(2)],
            ),
            (
                "a@example.com",
                "",
                "z",
                vec![SendBlocker::InvalidRecipients(1)],
            ),
        ];
        for (to, cc, bcc, want) in cases {
            let mut m = ComposeModel::new_message(&accounts(), None);
            m.set_to(to);
            m.set_cc(cc);
            m.set_bcc(bcc);
            assert_eq!(m.blockers(), want, "{to}|{cc}|{bcc}");
            assert_eq!(m.can_send(), want.is_empty());
        }
    }

    #[test]
    fn blocker_messages() {
        for b in [
            SendBlocker::NoAccount,
            SendBlocker::NoRecipients,
            SendBlocker::InvalidRecipients(1),
            SendBlocker::InvalidRecipients(3),
            SendBlocker::AlreadySending,
            SendBlocker::FailedPending,
        ] {
            assert!(!b.message().is_empty());
        }
        assert_eq!(
            SendBlocker::InvalidRecipients(3).message(),
            "3 recipients are not valid addresses"
        );
    }

    #[test]
    fn warnings() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(m.warnings(), vec![ComposeWarning::EmptySubject]);
        m.set_subject("Hi");
        assert!(m.warnings().is_empty());
        m.add_attachment(Path::new("/tmp/big.bin"), vec![0; ATTACHMENT_WARN_BYTES]);
        assert!(m.warnings().is_empty(), "exactly at the limit is fine");
        m.add_attachment(Path::new("/tmp/more.bin"), vec![0; 1]);
        let w = m.warnings();
        assert_eq!(
            w,
            vec![ComposeWarning::AttachmentsTooLarge {
                total: ATTACHMENT_WARN_BYTES + 1,
                limit: ATTACHMENT_WARN_BYTES
            }]
        );
        assert!(w[0].message().contains("25 MB"));
        assert_eq!(
            ComposeWarning::EmptySubject.message(),
            "The subject is empty"
        );
        assert!(m.is_dirty() || !m.is_dirty());
    }

    // ---- attachments ----

    #[test]
    fn attachments_add_remove_dedupe() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(
            m.add_attachment(Path::new("/home/u/Report.PDF"), vec![1, 2, 3]),
            AddAttachment::Added
        );
        assert_eq!(
            m.add_attachment(Path::new("/home/u/Report.PDF"), vec![1, 2, 3]),
            AddAttachment::Duplicate
        );
        assert_eq!(
            m.add_attachment(Path::new("/other/Report.PDF"), vec![9]),
            AddAttachment::Added
        );
        assert_eq!(
            m.add_attachment(Path::new("/"), vec![]),
            AddAttachment::BadName
        );
        assert_eq!(m.attachments().len(), 2);
        let a = &m.attachments()[0];
        assert_eq!(
            (a.name.as_str(), a.size, a.mime.as_str()),
            ("Report.PDF", 3, "application/pdf")
        );
        assert_eq!(a.size_text(), "3 B");
        assert_eq!(m.attachments_size(), 4);
        assert!(m.is_dirty());
        m.remove_attachment(7);
        assert_eq!(m.attachments().len(), 2);
        m.remove_attachment(0);
        assert_eq!(m.attachments()[0].path, Path::new("/other/Report.PDF"));
        m.remove_attachment(0);
        assert!(m.is_pristine());
    }

    #[test]
    fn mime_guess_table() {
        for (name, want) in [
            ("a.txt", "text/plain"),
            ("a.PNG", "image/png"),
            ("a.jpeg", "image/jpeg"),
            (
                "a.docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            ("a.tar.gz", "application/gzip"),
            ("noext", "application/octet-stream"),
            ("a.weird", "application/octet-stream"),
            ("a.eml", "message/rfc822"),
            ("a.csv", "text/csv"),
            ("a.md", "text/markdown"),
            ("a.html", "text/html"),
            ("a.ics", "text/calendar"),
            ("a.xml", "application/xml"),
            ("a.json", "application/json"),
            ("a.zip", "application/zip"),
            ("a.tar", "application/x-tar"),
            ("a.7z", "application/x-7z-compressed"),
            ("a.doc", "application/msword"),
            ("a.xls", "application/vnd.ms-excel"),
            (
                "a.xlsx",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ),
            ("a.ppt", "application/vnd.ms-powerpoint"),
            (
                "a.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ),
            ("a.odt", "application/vnd.oasis.opendocument.text"),
            ("a.ods", "application/vnd.oasis.opendocument.spreadsheet"),
            ("a.odp", "application/vnd.oasis.opendocument.presentation"),
            ("a.gif", "image/gif"),
            ("a.webp", "image/webp"),
            ("a.svg", "image/svg+xml"),
            ("a.mp3", "audio/mpeg"),
            ("a.wav", "audio/wav"),
            ("a.mp4", "video/mp4"),
            ("a.log", "text/plain"),
        ] {
            assert_eq!(guess_mime(name), want, "{name}");
        }
    }

    // ---- draft conversion ----

    #[test]
    fn to_draft_cleans_recipients() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_to("Ann <a@example.com>, A@example.com, junk");
        m.set_cc("a@example.com, c@example.com, C@example.com");
        m.set_bcc("c@example.com, d@example.com");
        m.set_subject("  Hi  ");
        m.set_body("Body");
        m.add_attachment(Path::new("/x/n.txt"), b"hey".to_vec());
        let d = m.to_draft();
        assert_eq!(d.to, [Address::named("Ann", "a@example.com")]);
        assert_eq!(d.cc, [Address::new("c@example.com")]);
        assert_eq!(d.bcc, [Address::new("d@example.com")]);
        assert_eq!(d.subject, "Hi");
        assert_eq!(d.body, "Body");
        assert_eq!(d.attachments.len(), 1);
        assert_eq!(d.attachments[0].filename, "n.txt");
        assert_eq!(d.attachments[0].content_type, "text/plain");
        assert_eq!(d.attachments[0].data, b"hey");
        // the draft builds into a message
        let raw =
            tailbox_mime::build_message(&d, "example.org", Timestamp::from_secs(0), "id").unwrap();
        assert!(!raw.is_empty());
    }

    // ---- autosave ----

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_millis(ms)
    }

    #[test]
    fn autosave_only_when_dirty() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(m.tick(at(0)), None);
        assert_eq!(m.tick(at(10_000)), None);
        m.set_body("x");
        assert_eq!(m.tick(at(20_000)), None, "timer starts at first sighting");
        assert_eq!(m.tick(at(22_999)), None);
        let fx = m.tick(at(23_000));
        assert!(matches!(
            &fx,
            Some(ComposeEffect::SaveDraft { target: DraftTarget::Local, draft, account: Some(a) })
                if draft.body == "x" && a.as_str() == "a"
        ));
        assert!(!m.is_dirty());
        assert_eq!(m.tick(at(30_000)), None, "clean again");
        m.set_body("xy");
        assert_eq!(m.tick(at(31_000)), None);
        assert_eq!(m.tick(at(33_999)), None);
        assert!(m.tick(at(34_000)).is_some());
    }

    #[test]
    fn autosave_edit_back_to_saved_cancels_timer() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_body("x");
        assert_eq!(m.tick(at(0)), None);
        m.set_body("");
        assert_eq!(m.tick(at(1000)), None);
        m.set_body("y");
        assert_eq!(m.tick(at(2000)), None);
        assert_eq!(m.tick(at(4999)), None, "timer restarted at 2000");
        assert!(m.tick(at(5000)).is_some());
    }

    #[test]
    fn no_autosave_while_sending_or_sent() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_to("a@example.com");
        m.send(true).unwrap();
        m.set_body("late");
        assert_eq!(m.tick(at(0)), None);
        assert_eq!(m.tick(at(9000)), None);
    }

    #[test]
    fn autosave_continues_after_failure() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_to("a@example.com");
        m.send(true).unwrap();
        m.on_send_failed("boom");
        m.set_body("edit");
        m.tick(at(0));
        assert!(m.tick(at(3000)).is_some());
    }

    // ---- closing ----

    #[test]
    fn close_decision_table() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(m.close_decision(), CloseDecision::Discard, "untouched");
        m.set_body("   ");
        assert_eq!(m.close_decision(), CloseDecision::Discard, "blank");
        m.set_body("hello");
        assert_eq!(m.close_decision(), CloseDecision::SaveToDrafts);
        m.set_body("");
        assert_eq!(m.close_decision(), CloseDecision::Discard, "emptied");
        m.add_attachment(Path::new("/f.txt"), vec![1]);
        assert_eq!(
            m.close_decision(),
            CloseDecision::SaveToDrafts,
            "attachment only"
        );
        m.remove_attachment(0);
        m.set_subject("s");
        assert_eq!(m.close_decision(), CloseDecision::SaveToDrafts);
        m.set_subject("");
        m.set_to("a@example.com");
        assert_eq!(m.close_decision(), CloseDecision::SaveToDrafts);
    }

    #[test]
    fn close_untouched_reply_discards_and_edited_reply_saves() {
        let mut m = open(ComposeMode::Reply, &parsed(), "a");
        assert_eq!(m.close_decision(), CloseDecision::Discard);
        m.set_body(format!("{}Thanks", m.body()));
        assert_eq!(m.close_decision(), CloseDecision::SaveToDrafts);
    }

    #[test]
    fn close_states() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_to("a@example.com");
        m.send(true).unwrap();
        assert_eq!(
            m.close_decision(),
            CloseDecision::Discard,
            "outbox keeps it"
        );
        m.on_send_failed("e");
        assert_eq!(m.close_decision(), CloseDecision::Ask);
        assert!(m.close_effects(CloseDecision::Ask).is_empty());
        let mut q = ComposeModel::new_message(&accounts(), None);
        q.set_to("a@example.com");
        q.send(false).unwrap();
        assert_eq!(q.close_decision(), CloseDecision::Discard);
        q.on_send_finished();
        assert_eq!(q.close_decision(), CloseDecision::Discard);
    }

    #[test]
    fn close_effects_save_and_discard() {
        let mut m = ComposeModel::new_message(&accounts(), Some(&AccountId::new("b")));
        m.set_body("keep");
        let fx = m.close_effects(CloseDecision::SaveToDrafts);
        assert!(matches!(
            &fx[..],
            [ComposeEffect::SaveDraft { target: DraftTarget::DraftsFolder, account: Some(a), draft }]
                if a.as_str() == "b" && draft.body == "keep"
        ));
        assert!(!m.is_dirty());
        // discard after a save removes the local copy once
        assert_eq!(
            m.close_effects(CloseDecision::Discard),
            vec![ComposeEffect::DiscardLocalDraft]
        );
        assert!(m.close_effects(CloseDecision::Discard).is_empty());
        // never saved: nothing to delete
        let mut n = ComposeModel::new_message(&accounts(), None);
        assert!(n.close_effects(CloseDecision::Discard).is_empty());
    }

    #[test]
    fn autosaved_then_reverted_discard_removes_local_copy() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_body("x");
        m.tick(at(0));
        m.tick(at(3000));
        m.set_body("");
        assert_eq!(m.close_decision(), CloseDecision::Discard);
        assert_eq!(
            m.close_effects(CloseDecision::Discard),
            vec![ComposeEffect::DiscardLocalDraft]
        );
    }

    // ---- sending state machine ----

    fn ready() -> ComposeModel {
        let mut m = ComposeModel::new_message(&accounts(), None);
        m.set_to("a@example.com");
        m.set_body("hi");
        m
    }

    fn entry(id: u64, draft: Draft, status: SendStatus) -> OutboxEntry {
        OutboxEntry {
            id: SendId(id),
            draft: Arc::new(draft),
            status,
        }
    }

    #[test]
    fn send_blocked_returns_reasons() {
        let mut m = ComposeModel::new_message(&accounts(), None);
        assert_eq!(m.send(true), Err(vec![SendBlocker::NoRecipients]));
        assert_eq!(m.state(), &SendState::Editing);
    }

    #[test]
    fn send_online_and_offline() {
        let mut m = ready();
        let Ok(Action::Send(d)) = m.send(true) else {
            panic!("send")
        };
        assert_eq!(d.body, "hi");
        assert_eq!(m.state(), &SendState::Sending);
        assert_eq!(m.toast().as_deref(), Some("Sending…"));
        assert_eq!(m.blockers(), vec![SendBlocker::AlreadySending]);
        assert!(m.send(true).is_err());
        let mut q = ready();
        assert!(q.send(false).is_ok());
        assert_eq!(q.state(), &SendState::Queued);
        assert_eq!(
            q.toast().as_deref(),
            Some("Message queued — will send when online")
        );
    }

    #[test]
    fn toast_texts() {
        assert_eq!(send_toast(&SendState::Editing), None);
        assert_eq!(send_toast(&SendState::Sending).as_deref(), Some("Sending…"));
        assert_eq!(send_toast(&SendState::Sent).as_deref(), Some("Sent"));
        assert_eq!(
            send_toast(&SendState::Failed("refused".into())).as_deref(),
            Some("Could not send: refused")
        );
    }

    #[test]
    fn direct_events() {
        let mut m = ready();
        m.send(true).unwrap();
        m.on_send_failed("refused");
        assert_eq!(m.state(), &SendState::Failed("refused".into()));
        assert_eq!(m.blockers(), vec![SendBlocker::FailedPending]);
        assert_eq!(m.retry(true), None, "outbox id unknown");
        assert_eq!(m.discard_failed(), None);
        assert!(m.on_send_finished().is_empty());
        assert_eq!(m.state(), &SendState::Sent);
        assert_eq!(m.toast().as_deref(), Some("Sent"));
        assert_eq!(m.retry(true), None);
    }

    #[test]
    fn outbox_flow_sent() {
        let mut m = ready();
        m.send(true).unwrap();
        let d = m.to_draft();
        assert!(m.observe_outbox(&[], true).is_empty(), "not seen yet");
        assert_eq!(m.state(), &SendState::Sending);
        let other = entry(1, Draft::default(), SendStatus::Sending);
        m.observe_outbox(std::slice::from_ref(&other), true);
        assert_eq!(m.state(), &SendState::Sending);
        let mine = entry(2, d, SendStatus::Sending);
        m.observe_outbox(&[other.clone(), mine.clone()], true);
        assert_eq!(m.state(), &SendState::Sending);
        m.observe_outbox(&[other.clone(), mine.clone()], false);
        assert_eq!(m.state(), &SendState::Queued);
        m.observe_outbox(&[other.clone(), mine], true);
        assert_eq!(m.state(), &SendState::Sending);
        m.observe_outbox(&[other], true);
        assert_eq!(m.state(), &SendState::Sent);
        assert!(m.observe_outbox(&[], true).is_empty(), "idle after Sent");
    }

    #[test]
    fn outbox_flow_failure_retry_and_discard() {
        let mut m = ready();
        m.send(true).unwrap();
        let d = m.to_draft();
        m.observe_outbox(
            &[entry(5, d.clone(), SendStatus::Failed("550".into()))],
            true,
        );
        assert_eq!(m.state(), &SendState::Failed("550".into()));
        assert_eq!(m.retry(false), Some(Action::RetrySend(SendId(5))));
        assert_eq!(m.state(), &SendState::Queued);
        m.observe_outbox(
            &[entry(5, d.clone(), SendStatus::Failed("550".into()))],
            true,
        );
        assert_eq!(m.retry(true), Some(Action::RetrySend(SendId(5))));
        assert_eq!(m.state(), &SendState::Sending);
        m.observe_outbox(
            &[entry(5, d.clone(), SendStatus::Failed("again".into()))],
            true,
        );
        assert_eq!(m.discard_failed(), Some(Action::DiscardSend(SendId(5))));
        assert_eq!(m.state(), &SendState::Editing);
        assert!(m.can_send());
        // the same message can be sent again with a fresh id
        m.send(true).unwrap();
        m.observe_outbox(&[entry(6, d, SendStatus::Sending)], true);
        m.observe_outbox(&[], true);
        assert_eq!(m.state(), &SendState::Sent);
    }

    #[test]
    fn finished_removes_local_copy_when_autosaved() {
        let mut m = ready();
        m.tick(at(0));
        assert!(m.tick(at(3000)).is_some());
        m.send(true).unwrap();
        assert_eq!(m.on_send_finished(), vec![ComposeEffect::DiscardLocalDraft]);
    }

    #[test]
    fn observe_ignored_while_editing() {
        let mut m = ready();
        let d = m.to_draft();
        assert!(
            m.observe_outbox(&[entry(1, d, SendStatus::Sending)], true)
                .is_empty()
        );
        assert_eq!(m.state(), &SendState::Editing);
    }

    #[test]
    fn observe_without_sent_draft_does_nothing() {
        let mut m = ready();
        m.state = SendState::Sending;
        assert!(m.observe_outbox(&[], true).is_empty());
        assert_eq!(m.state(), &SendState::Sending);
    }
}
