//! [`ImapSession`]: one authenticated IMAP connection implementing [`ImapPort`].
//!
//! # Design
//!
//! * The `async_imap::Session` lives in a `tokio::sync::Mutex` together with the currently
//!   selected mailbox. Every method that works on a folder `SELECT`s it lazily when `path`
//!   differs from the selected one; [`ImapPort::select`] always re-selects.
//! * Commands are sent with `Session::run_command` and the replies are read with
//!   `Session::read_response` ([`Conn::exec`]); each parsed `imap-proto` response is handed to
//!   a callback. The adapter therefore sees every untagged response and every tagged response
//!   code, which `async_imap`'s typed helpers hide (`VANISHED`, `APPENDUID`, `ENABLED`,
//!   `X-GM-MSGID`), and error mapping is uniform.
//! * Unsolicited untagged responses (`EXISTS`, `EXPUNGE`, `FETCH` pushes) are ignored; the sync
//!   engine learns about changes from IDLE and its own re-syncs.
//! * After a connection-level failure ([`PortError::Offline`], including a command timeout) the
//!   session is marked broken and every later call fails with `Offline` immediately: the reply
//!   stream can no longer be trusted. The caller drops the session and reconnects.
//! * Without `UIDPLUS`, [`ImapPort::expunge`] and the COPY fallback of [`ImapPort::move_messages`]
//!   fail with [`PortError::Permanent`] instead of risking an unqualified `EXPUNGE` that would
//!   also delete messages other clients flagged `\Deleted`.

use super::error::{Failure, classify_failure, closed, map_imap_error, map_io_error};
use super::parse::{
    append_uid, capabilities_from_list, expand_vanished, flag_list, flags_from, has_attachments,
    label_arg, list_entry_info, mailbox_arg, parse_internal_date, uid_sets,
};
use super::textparts::{Node, PartData, assemble, fetch_items, plan};
use super::utf7;
use crate::time;
use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, MessageSection, RequestId, Response, ResponseCode, SectionPath,
    Status,
};
use async_imap::{Client, Session};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Debug, Write as _};
use std::time::Duration;
use tailbox_core::{
    Capabilities, Credentials, Flags, ImapPort, MailboxChanges, MailboxStatus, PortError,
    PortResult, RemoteHeader, RemoteMailbox, Timestamp,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

/// A command that takes longer than this is treated as a dead connection.
pub(super) const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// Bound for the streams an [`ImapSession`] can run over.
pub trait ImapStream: AsyncRead + AsyncWrite + Unpin + Send + Debug + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug + 'static> ImapStream for T {}

fn failure_error(resp: &Response<'_>) -> PortError {
    let Response::Done {
        status, outcome, ..
    } = resp
    else {
        return PortError::Permanent("unexpected response".into());
    };
    let mut text = String::new();
    if let Some(code) = &outcome.code {
        let _ = write!(text, "{code:?} ");
    }
    text.push_str(outcome.information.as_deref().unwrap_or(""));
    match status {
        Status::No => classify_failure(Failure::No, &text),
        Status::Bad => classify_failure(Failure::Bad, &text),
        other => PortError::Permanent(format!("unexpected status {other:?}: {text}")),
    }
}

/// How [`pump`] ended.
#[derive(Debug, PartialEq, Eq)]
enum Pumped {
    /// The tagged `OK` arrived.
    Done,
    /// A continuation request (`+`) arrived.
    Continue,
}

/// Read responses for command `id`, handing each one (the final tagged `OK` included) to `f`.
/// With `stop_at_continue` it also stops at the first continuation request.
async fn pump<S: ImapStream>(
    session: &mut Session<S>,
    id: &RequestId,
    stop_at_continue: bool,
    f: &mut impl FnMut(&Response<'_>),
) -> PortResult<Pumped> {
    loop {
        let resp = match session.read_response().await {
            Err(e) => return Err(map_io_error(&e)),
            Ok(None) => return Err(PortError::Offline("connection closed by server".into())),
            Ok(Some(r)) => r,
        };
        let parsed = resp.parsed();
        match parsed {
            Response::Done { tag, status, .. } if tag == id => {
                if matches!(status, Status::Ok) {
                    f(parsed);
                    return Ok(Pumped::Done);
                }
                return Err(failure_error(parsed));
            }
            Response::Continue(_) if stop_at_continue => return Ok(Pumped::Continue),
            Response::Data {
                status: Status::Bye,
                ..
            } => {
                return Err(PortError::Offline(
                    "server closed the connection (BYE)".into(),
                ));
            }
            other => f(other),
        }
    }
}

async fn run<S: ImapStream>(
    session: &mut Session<S>,
    cmd: &str,
    f: &mut impl FnMut(&Response<'_>),
) -> PortResult<()> {
    let id = session
        .run_command(cmd)
        .await
        .map_err(|e| map_imap_error(&e))?;
    pump(session, &id, false, f).await.map(|_| ())
}

/// `APPEND`: send the command, wait for the continuation, send the literal, read the result.
async fn run_append<S: ImapStream>(
    session: &mut Session<S>,
    cmd: &str,
    raw: &[u8],
    f: &mut impl FnMut(&Response<'_>),
) -> PortResult<()> {
    let id = session
        .run_command(cmd)
        .await
        .map_err(|e| map_imap_error(&e))?;
    // A tagged OK before the continuation would be a protocol violation; treat it as done.
    if pump(session, &id, true, f).await? == Pumped::Done {
        return Ok(());
    }
    let stream: &mut S = session.as_mut();
    let io = async {
        stream.write_all(raw).await?;
        stream.write_all(b"\r\n").await?;
        stream.flush().await
    };
    io.await.map_err(|e| map_io_error(&e))?;
    pump(session, &id, false, f).await.map(|_| ())
}

struct Selected {
    path: String,
    uidvalidity: u32,
}

/// The attributes of a `FETCH` response.
fn fetch_attrs<'a, 'b>(r: &'a Response<'b>) -> Option<&'a [AttributeValue<'b>]> {
    match r {
        Response::Fetch(_, attrs) => Some(attrs),
        _ => None,
    }
}

fn attr_uid(attrs: &[AttributeValue<'_>]) -> Option<u32> {
    attrs.iter().find_map(|a| match a {
        AttributeValue::Uid(u) => Some(*u),
        _ => None,
    })
}

fn flag_pair(attrs: &[AttributeValue<'_>]) -> Option<(u32, Flags)> {
    let uid = attrs.iter().find_map(|a| match a {
        AttributeValue::Uid(u) => Some(*u),
        _ => None,
    })?;
    let flags = attrs
        .iter()
        .find_map(|a| match a {
            AttributeValue::Flags(f) => Some(flags_from(f.iter().map(AsRef::as_ref))),
            _ => None,
        })
        .unwrap_or(Flags::EMPTY);
    Some((uid, flags))
}

fn header_from_attrs(attrs: &[AttributeValue<'_>]) -> Option<RemoteHeader> {
    let mut h = RemoteHeader {
        uid: 0,
        flags: Flags::EMPTY,
        header: Vec::new(),
        size: 0,
        has_attachments: false,
        internal_date: Timestamp::from_secs(0),
    };
    let mut have_uid = false;
    for a in attrs {
        match a {
            AttributeValue::Uid(u) => {
                h.uid = *u;
                have_uid = true;
            }
            AttributeValue::Flags(f) => h.flags = flags_from(f.iter().map(AsRef::as_ref)),
            AttributeValue::Rfc822Size(s) => h.size = *s,
            AttributeValue::InternalDate(d) => {
                if let Some(t) = parse_internal_date(d) {
                    h.internal_date = t;
                }
            }
            AttributeValue::BodyStructure(bs) => h.has_attachments = has_attachments(bs),
            AttributeValue::BodySection {
                section: Some(SectionPath::Full(MessageSection::Header)),
                data: Some(d),
                ..
            } => h.header = d.to_vec(),
            _ => {}
        }
    }
    have_uid.then_some(h)
}

/// Connection state behind the mutex.
struct Conn<S: ImapStream> {
    session: Session<S>,
    selected: Option<Selected>,
    caps: Capabilities,
    broken: bool,
}

impl<S: ImapStream> Conn<S> {
    /// Run a command with the dead-connection guard and the command timeout; `f` sees every
    /// response of the command.
    async fn exec(&mut self, cmd: &str, mut f: impl FnMut(&Response<'_>)) -> PortResult<()> {
        if self.broken {
            return Err(closed());
        }
        let r = time::timeout(COMMAND_TIMEOUT, run(&mut self.session, cmd, &mut f))
            .await
            .unwrap_or_else(|| Err(PortError::Offline("command timed out".into())));
        self.note(&r);
        r
    }

    /// Run a command whose responses are not needed.
    async fn exec_ok(&mut self, cmd: &str) -> PortResult<()> {
        self.exec(cmd, |_| {}).await
    }

    fn note<T>(&mut self, r: &PortResult<T>) {
        if matches!(r, Err(PortError::Offline(_))) {
            self.broken = true;
        }
    }

    async fn select_raw(&mut self, path: &str) -> PortResult<MailboxStatus> {
        let arg = mailbox_arg(path)?;
        let cmd = if self.caps.condstore {
            format!("SELECT {arg} (CONDSTORE)")
        } else {
            format!("SELECT {arg}")
        };
        let previous = self.selected.take();
        let (mut validity, mut next, mut modseq, mut exists) = (None, 0, None, 0);
        self.exec(&cmd, |r| match r {
            Response::Data {
                status: Status::Ok,
                outcome,
            } => match &outcome.code {
                Some(ResponseCode::UidValidity(v)) => validity = Some(*v),
                Some(ResponseCode::UidNext(n)) => next = *n,
                Some(ResponseCode::HighestModSeq(m)) => modseq = Some(*m),
                _ => {}
            },
            Response::MailboxData(MailboxDatum::Exists(n)) => exists = *n,
            _ => {}
        })
        .await?;
        let uidvalidity = validity
            .ok_or_else(|| PortError::Permanent("SELECT reported no UIDVALIDITY".into()))?;
        if let Some(p) = previous {
            if p.path == path && p.uidvalidity != uidvalidity {
                tracing::warn!(
                    path,
                    old = p.uidvalidity,
                    new = uidvalidity,
                    "UIDVALIDITY changed"
                );
            }
        }
        self.selected = Some(Selected {
            path: path.to_owned(),
            uidvalidity,
        });
        Ok(MailboxStatus {
            uidvalidity,
            uidnext: next,
            highestmodseq: modseq,
            exists,
        })
    }

    async fn ensure_selected(&mut self, path: &str) -> PortResult<()> {
        if self.selected.as_ref().is_some_and(|s| s.path == path) {
            return Ok(());
        }
        self.select_raw(path).await.map(|_| ())
    }

    async fn list_mailboxes(&mut self) -> PortResult<Vec<RemoteMailbox>> {
        let cmd = if self.caps.special_use {
            "LIST \"\" \"*\" RETURN (SPECIAL-USE)"
        } else {
            "LIST \"\" \"*\""
        };
        let mut out = Vec::new();
        self.exec(cmd, |r| {
            if let Response::MailboxData(MailboxDatum::List(d)) = r {
                let (role, selectable) = list_entry_info(&d.name, &d.name_attributes);
                out.push(RemoteMailbox {
                    path: utf7::decode(&d.name),
                    role,
                    selectable,
                });
            }
        })
        .await?;
        Ok(out)
    }

    async fn list_uids(&mut self, path: &str) -> PortResult<Vec<u32>> {
        self.ensure_selected(path).await?;
        let mut uids = Vec::new();
        self.exec("UID SEARCH ALL", |r| {
            if let Response::MailboxData(MailboxDatum::Search(v)) = r {
                uids.extend_from_slice(v);
            }
        })
        .await?;
        uids.sort_unstable();
        uids.dedup();
        Ok(uids)
    }

    async fn fetch_headers(&mut self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.ensure_selected(path).await?;
        let mut found: HashMap<u32, RemoteHeader> = HashMap::new();
        for set in uid_sets(uids) {
            let cmd = format!(
                "UID FETCH {set} (UID FLAGS RFC822.SIZE INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER])"
            );
            self.exec(&cmd, |r| {
                if let Some(h) = fetch_attrs(r).and_then(header_from_attrs) {
                    found.insert(h.uid, h);
                }
            })
            .await?;
        }
        let mut seen = HashSet::new();
        Ok(uids
            .iter()
            .filter(|u| seen.insert(**u))
            .filter_map(|u| found.remove(u))
            .collect())
    }

    async fn fetch_flag_pairs(&mut self, cmd: &str) -> PortResult<Vec<(u32, Flags)>> {
        let mut out = Vec::new();
        self.exec(cmd, |r| {
            if let Some(p) = fetch_attrs(r).and_then(flag_pair) {
                out.push(p);
            }
        })
        .await?;
        Ok(out)
    }

    async fn fetch_flags(&mut self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        self.ensure_selected(path).await?;
        let mut out = Vec::new();
        for set in uid_sets(uids) {
            out.extend(
                self.fetch_flag_pairs(&format!("UID FETCH {set} (UID FLAGS)"))
                    .await?,
            );
        }
        Ok(out)
    }

    async fn fetch_flags_since(
        &mut self,
        path: &str,
        modseq: u64,
    ) -> PortResult<Vec<(u32, Flags)>> {
        self.ensure_selected(path).await?;
        self.fetch_flag_pairs(&format!(
            "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE {modseq})"
        ))
        .await
    }

    async fn fetch_changes_since(&mut self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        if !self.caps.qresync {
            return Ok(MailboxChanges {
                flags: self.fetch_flags_since(path, modseq).await?,
                vanished: None,
            });
        }
        self.ensure_selected(path).await?;
        let mut flags = Vec::new();
        let mut ranges = Vec::new();
        self.exec(
            &format!("UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE {modseq} VANISHED)"),
            |r| match r {
                Response::Vanished { uids, .. } => ranges.extend(uids.iter().cloned()),
                other => {
                    if let Some(p) = fetch_attrs(other).and_then(flag_pair) {
                        flags.push(p);
                    }
                }
            },
        )
        .await?;
        Ok(MailboxChanges {
            flags,
            vanished: Some(expand_vanished(&ranges)?),
        })
    }

    async fn fetch_raw(&mut self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.ensure_selected(path).await?;
        let mut body = None;
        self.exec(&format!("UID FETCH {uid} BODY.PEEK[]"), |r| {
            for a in fetch_attrs(r).unwrap_or_default() {
                match a {
                    AttributeValue::BodySection {
                        section: None,
                        data: Some(d),
                        ..
                    }
                    | AttributeValue::Rfc822(Some(d)) => body = Some(d.to_vec()),
                    _ => {}
                }
            }
        })
        .await?;
        body.ok_or_else(|| PortError::NotFound(format!("UID {uid} in {path}")))
    }

    /// The text parts of `uids`: one `BODYSTRUCTURE` fetch for all of them, then one part fetch
    /// per group of messages whose structure yields the same item list. UIDs the server does
    /// not answer for are left out.
    async fn fetch_text_parts(
        &mut self,
        path: &str,
        uids: &[u32],
    ) -> PortResult<Vec<(u32, Vec<u8>)>> {
        self.ensure_selected(path).await?;
        let mut roots: HashMap<u32, Option<Node>> = HashMap::new();
        for set in uid_sets(uids) {
            self.exec(&format!("UID FETCH {set} (BODYSTRUCTURE)"), |r| {
                let attrs = fetch_attrs(r).unwrap_or_default();
                let bs = attrs.iter().find_map(|a| match a {
                    AttributeValue::BodyStructure(bs) => Some(bs),
                    _ => None,
                });
                if let (Some(uid), Some(bs)) = (attr_uid(attrs), bs) {
                    roots.insert(uid, plan(bs));
                }
            })
            .await?;
        }
        let mut groups: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (uid, root) in &roots {
            groups
                .entry(fetch_items(root.as_ref()))
                .or_default()
                .push(*uid);
        }
        let mut fetched: HashMap<u32, (Vec<u8>, PartData)> = HashMap::new();
        for (items, group) in &groups {
            for set in uid_sets(group) {
                self.exec(&format!("UID FETCH {set} {items}"), |r| {
                    let attrs = fetch_attrs(r).unwrap_or_default();
                    let Some(uid) = attr_uid(attrs) else { return };
                    let (header, parts) = fetched.entry(uid).or_default();
                    for a in attrs {
                        let AttributeValue::BodySection {
                            section: Some(section),
                            data: Some(d),
                            ..
                        } = a
                        else {
                            continue;
                        };
                        match section {
                            SectionPath::Full(MessageSection::Header) => *header = d.to_vec(),
                            SectionPath::Part(nums, kind) => {
                                let key = nums
                                    .iter()
                                    .map(u32::to_string)
                                    .collect::<Vec<_>>()
                                    .join(".");
                                match kind {
                                    Some(MessageSection::Mime) => {
                                        parts.insert((key, true), d.to_vec());
                                    }
                                    None => {
                                        parts.insert((key, false), d.to_vec());
                                    }
                                    Some(_) => {}
                                }
                            }
                            SectionPath::Full(_) => {}
                        }
                    }
                })
                .await?;
            }
        }
        let mut seen = HashSet::new();
        Ok(uids
            .iter()
            .filter(|u| seen.insert(**u))
            .filter_map(|u| {
                let (header, parts) = fetched.get(u)?;
                let root = roots.get(u)?.as_ref();
                Some((*u, assemble(header, root, parts)))
            })
            .collect())
    }

    async fn store_flags(
        &mut self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        if uids.is_empty() || (add.is_empty() && remove.is_empty()) {
            return Ok(());
        }
        self.ensure_selected(path).await?;
        for set in uid_sets(uids) {
            if !add.is_empty() {
                self.exec_ok(&format!("UID STORE {set} +FLAGS.SILENT {}", flag_list(add)))
                    .await?;
            }
            if !remove.is_empty() {
                self.exec_ok(&format!(
                    "UID STORE {set} -FLAGS.SILENT {}",
                    flag_list(remove)
                ))
                .await?;
            }
        }
        Ok(())
    }

    async fn delete_and_expunge(&mut self, set: &str) -> PortResult<()> {
        self.exec_ok(&format!("UID STORE {set} +FLAGS.SILENT (\\Deleted)"))
            .await?;
        self.exec_ok(&format!("UID EXPUNGE {set}")).await
    }

    async fn move_messages(&mut self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        if uids.is_empty() {
            return Ok(());
        }
        if !self.caps.move_ext && !self.caps.uidplus {
            return Err(PortError::Permanent(
                "server supports neither MOVE nor UIDPLUS; cannot move messages safely".into(),
            ));
        }
        let dest = mailbox_arg(dest)?;
        self.ensure_selected(path).await?;
        for set in uid_sets(uids) {
            if self.caps.move_ext {
                self.exec_ok(&format!("UID MOVE {set} {dest}")).await?;
            } else {
                self.exec_ok(&format!("UID COPY {set} {dest}")).await?;
                self.delete_and_expunge(&set).await?;
            }
        }
        Ok(())
    }

    async fn expunge(&mut self, path: &str, uids: &[u32]) -> PortResult<()> {
        if uids.is_empty() {
            return Ok(());
        }
        if !self.caps.uidplus {
            return Err(PortError::Permanent(
                "server lacks UIDPLUS; refusing an unqualified EXPUNGE".into(),
            ));
        }
        self.ensure_selected(path).await?;
        for set in uid_sets(uids) {
            self.delete_and_expunge(&set).await?;
        }
        Ok(())
    }

    async fn append(&mut self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        if self.broken {
            return Err(closed());
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" {}", flag_list(flags))
        };
        let cmd = format!("APPEND {}{flags} {{{}}}", mailbox_arg(path)?, raw.len());
        let mut uid = None;
        let mut on_response = |r: &Response<'_>| {
            if let Response::Done { outcome, .. } = r {
                uid = outcome.code.as_ref().and_then(append_uid);
            }
        };
        let r = time::timeout(
            COMMAND_TIMEOUT,
            run_append(&mut self.session, &cmd, raw, &mut on_response),
        )
        .await
        .unwrap_or_else(|| Err(PortError::Offline("command timed out".into())));
        self.note(&r);
        r?;
        Ok(uid)
    }

    fn require_gmail(&self) -> PortResult<()> {
        if self.caps.gmail {
            Ok(())
        } else {
            Err(PortError::Permanent("X-GM-EXT-1 not supported".into()))
        }
    }

    async fn gmail_message_ids(&mut self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        self.require_gmail()?;
        self.ensure_selected(path).await?;
        let mut out = Vec::new();
        for set in uid_sets(uids) {
            self.exec(&format!("UID FETCH {set} (UID X-GM-MSGID)"), |r| {
                let attrs = fetch_attrs(r).unwrap_or_default();
                let uid = attrs.iter().find_map(|a| match a {
                    AttributeValue::Uid(u) => Some(*u),
                    _ => None,
                });
                let id = attrs.iter().find_map(|a| match a {
                    AttributeValue::GmailMsgId(i) => Some(*i),
                    _ => None,
                });
                if let (Some(u), Some(i)) = (uid, id) {
                    out.push((u, i));
                }
            })
            .await?;
        }
        Ok(out)
    }

    async fn gmail_remove_labels(
        &mut self,
        path: &str,
        uids: &[u32],
        labels: &[String],
    ) -> PortResult<()> {
        self.require_gmail()?;
        if uids.is_empty() || labels.is_empty() {
            return Ok(());
        }
        let list = labels
            .iter()
            .map(|l| label_arg(l))
            .collect::<PortResult<Vec<_>>>()?
            .join(" ");
        self.ensure_selected(path).await?;
        for set in uid_sets(uids) {
            self.exec_ok(&format!("UID STORE {set} -X-GM-LABELS ({list})"))
                .await?;
        }
        Ok(())
    }
}

/// One authenticated IMAP connection implementing [`ImapPort`].
///
/// Generic over the byte stream so tests can run it over `tokio::io::duplex`; production uses
/// a rustls stream over TCP (see [`TlsImapConnector`](super::TlsImapConnector)). All methods take
/// `&self` and serialize on an internal mutex, so one session runs one command at a time.
pub struct ImapSession<S: ImapStream> {
    conn: Mutex<Conn<S>>,
}

impl<S: ImapStream> Debug for ImapSession<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImapSession").finish_non_exhaustive()
    }
}

impl<S: ImapStream> ImapSession<S> {
    /// Authenticate an unauthenticated client (`LOGIN` for passwords, `AUTHENTICATE XOAUTH2`
    /// for `OAuth2` tokens) and prepare the session: read `CAPABILITY` and enable QRESYNC when
    /// the server offers it. The server greeting must already have been consumed.
    ///
    /// A rejected login is [`PortError::Auth`].
    pub async fn from_client(client: Client<S>, creds: &Credentials) -> PortResult<Self> {
        Self::from_session(super::auth::authenticate(client, creds).await?).await
    }

    /// Prepare an already authenticated `async_imap` session (see [`ImapSession::from_client`]).
    pub async fn from_session(session: Session<S>) -> PortResult<Self> {
        let mut conn = Conn {
            session,
            selected: None,
            caps: Capabilities::default(),
            broken: false,
        };
        let mut caps = Capabilities::default();
        conn.exec("CAPABILITY", |r| {
            if let Response::Capabilities(list) = r {
                caps = capabilities_from_list(list);
            }
        })
        .await?;
        conn.caps = caps;
        if conn.caps.qresync {
            match conn.exec_ok("ENABLE QRESYNC").await {
                Ok(()) => {}
                Err(e @ PortError::Offline(_)) => return Err(e),
                Err(e) => {
                    tracing::warn!(error = %e, "ENABLE QRESYNC failed; continuing with CONDSTORE");
                    conn.caps.qresync = false;
                }
            }
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// `SELECT` `path` and turn this session into an IDLE session on it.
    ///
    /// Fails with [`PortError::Permanent`] when the server has no IDLE.
    pub async fn into_idle(self, path: &str) -> PortResult<super::ImapIdleSession<S>> {
        let mut conn = self.conn.into_inner();
        if !conn.caps.idle {
            return Err(PortError::Permanent("server does not support IDLE".into()));
        }
        conn.select_raw(path).await?;
        Ok(super::ImapIdleSession::new(conn.session))
    }
}

#[async_trait]
impl<S: ImapStream> ImapPort for ImapSession<S> {
    async fn capabilities(&self) -> PortResult<Capabilities> {
        Ok(self.conn.lock().await.caps)
    }

    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
        self.conn.lock().await.list_mailboxes().await
    }

    async fn select(&self, path: &str) -> PortResult<MailboxStatus> {
        self.conn.lock().await.select_raw(path).await
    }

    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>> {
        self.conn.lock().await.list_uids(path).await
    }

    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.conn.lock().await.fetch_headers(path, uids).await
    }

    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>> {
        self.conn.lock().await.fetch_flags_since(path, modseq).await
    }

    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.conn.lock().await.fetch_raw(path, uid).await
    }

    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>> {
        self.conn.lock().await.fetch_text_parts(path, uids).await
    }

    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        self.conn
            .lock()
            .await
            .store_flags(path, uids, add, remove)
            .await
    }

    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        self.conn.lock().await.move_messages(path, uids, dest).await
    }

    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()> {
        self.conn.lock().await.expunge(path, uids).await
    }

    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        self.conn.lock().await.append(path, flags, raw).await
    }

    async fn fetch_flags(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        self.conn.lock().await.fetch_flags(path, uids).await
    }

    async fn fetch_changes_since(&self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        self.conn
            .lock()
            .await
            .fetch_changes_since(path, modseq)
            .await
    }

    async fn gmail_message_ids(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        self.conn.lock().await.gmail_message_ids(path, uids).await
    }

    async fn gmail_remove_labels(
        &self,
        path: &str,
        uids: &[u32],
        labels: &[String],
    ) -> PortResult<()> {
        self.conn
            .lock()
            .await
            .gmail_remove_labels(path, uids, labels)
            .await
    }
}
