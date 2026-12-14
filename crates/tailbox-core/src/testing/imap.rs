//! Fake IMAP server.

use super::{Probe, lock, probe_api};
use crate::{
    Capabilities, Flags, ImapPort, MailboxChanges, MailboxRole, MailboxStatus, PortError,
    PortResult, RemoteHeader, RemoteMailbox, Timestamp,
};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Msg {
    raw: Vec<u8>,
    flags: Flags,
    internal_date: Timestamp,
    modseq: u64,
    gm_msgid: u64,
}

#[derive(Debug, Clone)]
struct Folder {
    role: Option<MailboxRole>,
    selectable: bool,
    uidvalidity: u32,
    uidnext: u32,
    modseq: u64,
    msgs: BTreeMap<u32, Msg>,
    /// `(uid, modseq)` of expunged messages, for QRESYNC `VANISHED`.
    vanished: Vec<(u32, u64)>,
}

impl Folder {
    fn new(role: Option<MailboxRole>, selectable: bool) -> Self {
        Self {
            role,
            selectable,
            uidvalidity: 1,
            uidnext: 1,
            modseq: 1,
            msgs: BTreeMap::new(),
            vanished: Vec::new(),
        }
    }

    fn insert(&mut self, raw: &[u8], flags: Flags, internal_date: Timestamp, gm_msgid: u64) -> u32 {
        let uid = self.uidnext;
        self.uidnext += 1;
        self.modseq += 1;
        self.msgs.insert(
            uid,
            Msg {
                raw: raw.to_vec(),
                flags,
                internal_date,
                modseq: self.modseq,
                gm_msgid,
            },
        );
        uid
    }

    /// Remove messages, remembering them for `VANISHED`.
    fn remove(&mut self, uids: &[u32]) -> Vec<Msg> {
        self.modseq += 1;
        let mut out = Vec::new();
        for u in uids {
            if let Some(m) = self.msgs.remove(u) {
                self.vanished.push((*u, self.modseq));
                out.push(m);
            }
        }
        out
    }
}

#[derive(Debug)]
struct State {
    caps: Capabilities,
    folders: BTreeMap<String, Folder>,
    text_parts: HashMap<(String, u32), Vec<u8>>,
    next_gm_msgid: u64,
}

impl State {
    fn folder(&self, path: &str) -> PortResult<&Folder> {
        self.folders
            .get(path)
            .ok_or_else(|| PortError::NotFound(format!("mailbox {path}")))
    }
    fn folder_mut(&mut self, path: &str) -> PortResult<&mut Folder> {
        self.folders
            .get_mut(path)
            .ok_or_else(|| PortError::NotFound(format!("mailbox {path}")))
    }
}

fn uid_list(uids: &[u32]) -> String {
    uids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Bytes up to and including the first blank line (or everything when there is none).
fn header_block(raw: &[u8]) -> &[u8] {
    let crlf = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
    let lf = raw.windows(2).position(|w| w == b"\n\n").map(|p| p + 2);
    match (crlf, lf) {
        (Some(a), Some(b)) => &raw[..a.min(b)],
        (Some(n), None) | (None, Some(n)) => &raw[..n],
        (None, None) => raw,
    }
}

fn has_attachment(raw: &[u8]) -> bool {
    String::from_utf8_lossy(raw)
        .to_ascii_lowercase()
        .contains("content-disposition: attachment")
}

fn flag_delta(add: Flags, remove: Flags) -> String {
    let mut parts: Vec<String> = add.to_imap().iter().map(|f| format!("+{f}")).collect();
    parts.extend(remove.to_imap().iter().map(|f| format!("-{f}")));
    parts.join(" ")
}

/// An in-memory IMAP account implementing [`ImapPort`].
///
/// Setup helpers (`add_*`, `bump_uidvalidity`, `expunge_remote`, ...) change the "server"
/// directly and are not logged. Every [`ImapPort`] call that passes failure injection
/// appends a line to the command log ([`FakeImap::commands`]), for example
/// `"MOVE INBOX 1,2 -> Trash"`, `"SELECT INBOX"`, `"STORE INBOX 3 +\\Seen"`.
///
/// Defaults: UIDVALIDITY 1, UIDNEXT 1, HIGHESTMODSEQ 1 per mailbox; capabilities
/// CONDSTORE, MOVE, UIDPLUS, SPECIAL-USE and IDLE on (see [`FakeImap::set_capabilities`]).
/// Without `special_use` the server lists no roles; without `condstore` `SELECT` reports no
/// HIGHESTMODSEQ and `fetch_flags_since` fails; without `uidplus` `append` returns `None`.
#[derive(Debug, Clone)]
pub struct FakeImap {
    state: Arc<Mutex<State>>,
    probe: Probe,
}

impl Default for FakeImap {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeImap {
    /// A server with no mailboxes.
    pub fn new() -> Self {
        let caps = Capabilities {
            condstore: true,
            qresync: false,
            move_ext: true,
            uidplus: true,
            special_use: true,
            idle: true,
            gmail: false,
        };
        Self {
            state: Arc::new(Mutex::new(State {
                caps,
                folders: BTreeMap::new(),
                text_parts: HashMap::new(),
                next_gm_msgid: 1,
            })),
            probe: Probe::new(),
        }
    }

    /// Replace the advertised capabilities.
    pub fn set_capabilities(&self, caps: Capabilities) {
        lock(&self.state).caps = caps;
    }

    /// Create (or reset) a selectable mailbox with an optional SPECIAL-USE role.
    pub fn add_mailbox(&self, path: &str, role: Option<MailboxRole>) {
        lock(&self.state)
            .folders
            .insert(path.to_owned(), Folder::new(role, true));
    }

    /// Create (or reset) a `\Noselect` mailbox.
    pub fn add_noselect_mailbox(&self, path: &str) {
        lock(&self.state)
            .folders
            .insert(path.to_owned(), Folder::new(None, false));
    }

    /// Add a message with internal date `1_700_000_000 s + uid`; creates the mailbox
    /// (without role) when missing. Returns the assigned UID.
    pub fn add_message(&self, path: &str, raw: &[u8], flags: Flags) -> u32 {
        let uid = lock(&self.state).folders.get(path).map_or(1, |f| f.uidnext);
        self.add_message_at(
            path,
            raw,
            flags,
            Timestamp::from_secs(1_700_000_000 + i64::from(uid)),
        )
    }

    /// Like [`FakeImap::add_message`] with an explicit internal date.
    pub fn add_message_at(
        &self,
        path: &str,
        raw: &[u8],
        flags: Flags,
        internal_date: Timestamp,
    ) -> u32 {
        let mut s = lock(&self.state);
        let gm = s.next_gm_msgid;
        s.next_gm_msgid += 1;
        s.folders
            .entry(path.to_owned())
            .or_insert_with(|| Folder::new(None, true))
            .insert(raw, flags, internal_date, gm)
    }

    /// Override the Gmail `X-GM-MSGID` of a message (by default every added message gets a
    /// fresh id from a counter; moves keep the id, like labels on Gmail).
    pub fn set_gmail_msgid(&self, path: &str, uid: u32, id: u64) {
        if let Some(m) = lock(&self.state)
            .folders
            .get_mut(path)
            .and_then(|f| f.msgs.get_mut(&uid))
        {
            m.gm_msgid = id;
        }
    }

    /// Simulate a UIDVALIDITY change: the value increases and the surviving messages are
    /// renumbered `1..` in their old order. Returns the new UIDVALIDITY (0 if no such mailbox).
    pub fn bump_uidvalidity(&self, path: &str) -> u32 {
        let mut s = lock(&self.state);
        let Some(f) = s.folders.get_mut(path) else {
            return 0;
        };
        f.uidvalidity += 1;
        f.vanished.clear();
        let old = std::mem::take(&mut f.msgs);
        f.uidnext = 1;
        for (_, m) in old {
            f.modseq += 1;
            f.msgs.insert(
                f.uidnext,
                Msg {
                    modseq: f.modseq,
                    ..m
                },
            );
            f.uidnext += 1;
        }
        f.uidvalidity
    }

    /// Remove messages as if another client expunged them (no command is logged).
    pub fn expunge_remote(&self, path: &str, uids: &[u32]) {
        if let Some(f) = lock(&self.state).folders.get_mut(path) {
            f.remove(uids);
        }
    }

    /// Overwrite the flags of a message as if another client changed them (bumps its modseq).
    pub fn set_flags_remote(&self, path: &str, uid: u32, flags: Flags) {
        if let Some(f) = lock(&self.state).folders.get_mut(path) {
            f.modseq += 1;
            let modseq = f.modseq;
            if let Some(m) = f.msgs.get_mut(&uid) {
                m.flags = flags;
                m.modseq = modseq;
            }
        }
    }

    /// Make `fetch_text_parts` return `bytes` for this message instead of the raw message.
    pub fn set_text_parts(&self, path: &str, uid: u32, bytes: &[u8]) {
        lock(&self.state)
            .text_parts
            .insert((path.to_owned(), uid), bytes.to_vec());
    }

    /// Paths of all mailboxes, sorted.
    pub fn mailbox_paths(&self) -> Vec<String> {
        lock(&self.state).folders.keys().cloned().collect()
    }

    /// UIDs in a mailbox, ascending (empty when the mailbox is missing).
    pub fn uids(&self, path: &str) -> Vec<u32> {
        lock(&self.state)
            .folders
            .get(path)
            .map(|f| f.msgs.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Current flags of a message.
    pub fn flags_of(&self, path: &str, uid: u32) -> Option<Flags> {
        lock(&self.state)
            .folders
            .get(path)?
            .msgs
            .get(&uid)
            .map(|m| m.flags)
    }

    /// Raw bytes of a message.
    pub fn raw_of(&self, path: &str, uid: u32) -> Option<Vec<u8>> {
        lock(&self.state)
            .folders
            .get(path)?
            .msgs
            .get(&uid)
            .map(|m| m.raw.clone())
    }

    /// Current status of a mailbox as `SELECT` would report it (always with HIGHESTMODSEQ).
    pub fn status_of(&self, path: &str) -> Option<MailboxStatus> {
        let s = lock(&self.state);
        let f = s.folders.get(path)?;
        Some(MailboxStatus {
            uidvalidity: f.uidvalidity,
            uidnext: f.uidnext,
            highestmodseq: Some(f.modseq),
            exists: u32::try_from(f.msgs.len()).unwrap_or(u32::MAX),
        })
    }

    /// The command log: one line per protocol command that reached the server.
    pub fn commands(&self) -> Vec<String> {
        self.probe.calls()
    }

    /// Forget the command log.
    pub fn clear_commands(&self) {
        self.probe.clear_calls();
    }

    probe_api!();
}

#[async_trait]
impl ImapPort for FakeImap {
    async fn capabilities(&self) -> PortResult<Capabilities> {
        self.probe.enter("CAPABILITY")?;
        Ok(lock(&self.state).caps)
    }

    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
        self.probe.enter("LIST")?;
        let s = lock(&self.state);
        Ok(s.folders
            .iter()
            .map(|(path, f)| RemoteMailbox {
                path: path.clone(),
                role: if s.caps.special_use { f.role } else { None },
                selectable: f.selectable,
            })
            .collect())
    }

    async fn select(&self, path: &str) -> PortResult<MailboxStatus> {
        self.probe.enter(format!("SELECT {path}"))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        if !f.selectable {
            return Err(PortError::Permanent(format!("{path} is \\Noselect")));
        }
        Ok(MailboxStatus {
            uidvalidity: f.uidvalidity,
            uidnext: f.uidnext,
            highestmodseq: s.caps.condstore.then_some(f.modseq),
            exists: u32::try_from(f.msgs.len()).unwrap_or(u32::MAX),
        })
    }

    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>> {
        self.probe.enter(format!("UID SEARCH ALL {path}"))?;
        Ok(lock(&self.state)
            .folder(path)?
            .msgs
            .keys()
            .copied()
            .collect())
    }

    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.probe
            .enter(format!("UID FETCH {path} {} HEADERS", uid_list(uids)))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        Ok(uids
            .iter()
            .filter_map(|u| {
                f.msgs.get(u).map(|m| RemoteHeader {
                    uid: *u,
                    flags: m.flags,
                    header: header_block(&m.raw).to_vec(),
                    size: u32::try_from(m.raw.len()).unwrap_or(u32::MAX),
                    has_attachments: has_attachment(&m.raw),
                    internal_date: m.internal_date,
                })
            })
            .collect())
    }

    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>> {
        self.probe
            .enter(format!("UID FETCH {path} FLAGS CHANGEDSINCE {modseq}"))?;
        let s = lock(&self.state);
        if !s.caps.condstore {
            return Err(PortError::Permanent("CONDSTORE not supported".into()));
        }
        Ok(s.folder(path)?
            .msgs
            .iter()
            .filter(|(_, m)| m.modseq > modseq)
            .map(|(u, m)| (*u, m.flags))
            .collect())
    }

    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.probe.enter(format!("UID FETCH {path} {uid} RFC822"))?;
        let s = lock(&self.state);
        s.folder(path)?
            .msgs
            .get(&uid)
            .map(|m| m.raw.clone())
            .ok_or_else(|| PortError::NotFound(format!("{path} uid {uid}")))
    }

    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>> {
        let list = uids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        self.probe.enter(format!("UID FETCH {path} {list} TEXT"))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        let mut seen = std::collections::HashSet::new();
        Ok(uids
            .iter()
            .filter(|u| seen.insert(**u))
            .filter_map(|u| {
                let m = f.msgs.get(u)?;
                let text = s
                    .text_parts
                    .get(&(path.to_owned(), *u))
                    .cloned()
                    .unwrap_or_else(|| m.raw.clone());
                Some((*u, text))
            })
            .collect())
    }

    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        self.probe.enter(format!(
            "STORE {path} {} {}",
            uid_list(uids),
            flag_delta(add, remove)
        ))?;
        let mut s = lock(&self.state);
        let f = s.folder_mut(path)?;
        for u in uids {
            if f.msgs.contains_key(u) {
                f.modseq += 1;
                let modseq = f.modseq;
                if let Some(m) = f.msgs.get_mut(u) {
                    m.flags = m.flags.apply(add, remove);
                    m.modseq = modseq;
                }
            }
        }
        Ok(())
    }

    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        let verb = if lock(&self.state).caps.move_ext {
            "MOVE"
        } else {
            "COPY+EXPUNGE"
        };
        self.probe
            .enter(format!("{verb} {path} {} -> {dest}", uid_list(uids)))?;
        let mut s = lock(&self.state);
        s.folder(path)?;
        s.folder(dest)?;
        let moved = s.folder_mut(path)?.remove(uids);
        let target = s.folder_mut(dest)?;
        for m in moved {
            target.insert(&m.raw, m.flags, m.internal_date, m.gm_msgid);
        }
        Ok(())
    }

    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()> {
        self.probe
            .enter(format!("UID EXPUNGE {path} {}", uid_list(uids)))?;
        let mut s = lock(&self.state);
        s.folder_mut(path)?.remove(uids);
        Ok(())
    }

    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        self.probe
            .enter(format!("APPEND {path} {}", flags.to_imap().join(" ")))?;
        let mut s = lock(&self.state);
        let uidplus = s.caps.uidplus;
        let gm = s.next_gm_msgid;
        s.next_gm_msgid += 1;
        let uid = s
            .folder_mut(path)?
            .insert(raw, flags, Timestamp::default(), gm);
        Ok(uidplus.then_some(uid))
    }

    async fn fetch_flags(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        self.probe
            .enter(format!("UID FETCH {path} {} FLAGS", uid_list(uids)))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        Ok(uids
            .iter()
            .filter_map(|u| f.msgs.get(u).map(|m| (*u, m.flags)))
            .collect())
    }

    /// With QRESYNC on: flags changed since `modseq` plus `vanished` UIDs expunged after it.
    /// Without QRESYNC it behaves like the trait default (`vanished: None`).
    async fn fetch_changes_since(&self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        if !lock(&self.state).caps.qresync {
            return Ok(MailboxChanges {
                flags: self.fetch_flags_since(path, modseq).await?,
                vanished: None,
            });
        }
        self.probe.enter(format!(
            "UID FETCH {path} FLAGS CHANGEDSINCE {modseq} VANISHED"
        ))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        let flags = f
            .msgs
            .iter()
            .filter(|(_, m)| m.modseq > modseq)
            .map(|(u, m)| (*u, m.flags))
            .collect();
        let mut vanished: Vec<u32> = f
            .vanished
            .iter()
            .filter(|(_, ms)| *ms > modseq)
            .map(|(u, _)| *u)
            .collect();
        vanished.sort_unstable();
        vanished.dedup();
        Ok(MailboxChanges {
            flags,
            vanished: Some(vanished),
        })
    }

    async fn gmail_message_ids(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        if !lock(&self.state).caps.gmail {
            return Err(PortError::Permanent("X-GM-EXT-1 not supported".into()));
        }
        self.probe
            .enter(format!("UID FETCH {path} {} X-GM-MSGID", uid_list(uids)))?;
        let s = lock(&self.state);
        let f = s.folder(path)?;
        Ok(uids
            .iter()
            .filter_map(|u| f.msgs.get(u).map(|m| (*u, m.gm_msgid)))
            .collect())
    }

    /// Logs `STORE path uids -X-GM-LABELS (labels)`. Removing `\Inbox` from messages in a
    /// folder named `INBOX` (or with the Inbox role) removes them from that folder.
    async fn gmail_remove_labels(
        &self,
        path: &str,
        uids: &[u32],
        labels: &[String],
    ) -> PortResult<()> {
        if !lock(&self.state).caps.gmail {
            return Err(PortError::Permanent("X-GM-EXT-1 not supported".into()));
        }
        self.probe.enter(format!(
            "STORE {path} {} -X-GM-LABELS ({})",
            uid_list(uids),
            labels.join(" ")
        ))?;
        let mut s = lock(&self.state);
        let f = s.folder_mut(path)?;
        let inbox = path.eq_ignore_ascii_case("INBOX") || f.role == Some(MailboxRole::Inbox);
        if inbox && labels.iter().any(|l| l.eq_ignore_ascii_case("\\Inbox")) {
            f.remove(uids);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &[u8] = b"Subject: a\r\nFrom: x@y\r\n\r\nbody text";

    fn server() -> FakeImap {
        let s = FakeImap::new();
        s.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        s.add_mailbox("Trash", Some(MailboxRole::Trash));
        s.add_noselect_mailbox("Parent");
        s
    }

    #[test]
    fn header_block_variants() {
        assert_eq!(header_block(b"A: 1\r\n\r\nbody"), b"A: 1\r\n\r\n");
        assert_eq!(header_block(b"A: 1\n\nbody"), b"A: 1\n\n");
        assert_eq!(header_block(b"A: 1\n\nb\r\n\r\nc"), b"A: 1\n\n");
        assert_eq!(header_block(b"A: 1\r\n\r\nb\n\nc"), b"A: 1\r\n\r\n");
        assert_eq!(header_block(b"A: 1"), b"A: 1");
    }

    #[tokio::test]
    async fn capabilities_and_list() {
        let s = server();
        let caps = s.capabilities().await.unwrap();
        assert!(caps.condstore && caps.move_ext && !caps.gmail);
        let l = s.list_mailboxes().await.unwrap();
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].path, "INBOX");
        assert_eq!(l[0].role, Some(MailboxRole::Inbox));
        assert!(!l[1].selectable);
        s.set_capabilities(Capabilities::default());
        assert_eq!(s.capabilities().await.unwrap(), Capabilities::default());
        assert!(
            s.list_mailboxes()
                .await
                .unwrap()
                .iter()
                .all(|m| m.role.is_none())
        );
        assert_eq!(s.mailbox_paths(), ["INBOX", "Parent", "Trash"]);
        assert_eq!(s.commands(), ["CAPABILITY", "LIST", "CAPABILITY", "LIST"]);
    }

    #[tokio::test]
    async fn select_status_and_errors() {
        let s = server();
        let uid = s.add_message("INBOX", RAW, Flags::EMPTY);
        let st = s.select("INBOX").await.unwrap();
        assert_eq!(
            (st.uidvalidity, st.uidnext, st.exists, st.highestmodseq),
            (1, uid + 1, 1, Some(2))
        );
        assert_eq!(s.status_of("INBOX"), Some(st));
        assert_eq!(s.status_of("nope"), None);
        assert!(matches!(
            s.select("nope").await,
            Err(PortError::NotFound(_))
        ));
        assert!(matches!(
            s.select("Parent").await,
            Err(PortError::Permanent(_))
        ));
        s.set_capabilities(Capabilities::default());
        assert_eq!(s.select("INBOX").await.unwrap().highestmodseq, None);
    }

    #[tokio::test]
    async fn add_message_and_fetches() {
        let s = FakeImap::new();
        let a = s.add_message("New", RAW, Flags::SEEN);
        let b = s.add_message_at("New", b"A: b\n\nx", Flags::EMPTY, Timestamp(5));
        assert_eq!((a, b), (1, 2));
        assert_eq!(s.list_uids("New").await.unwrap(), [1, 2]);
        assert_eq!(s.flags_of("New", 1), Some(Flags::SEEN));
        assert_eq!(s.flags_of("New", 9), None);
        assert_eq!(s.flags_of("zz", 1), None);
        assert_eq!(s.raw_of("New", 2).unwrap(), b"A: b\n\nx");
        assert_eq!(s.raw_of("zz", 2), None);
        let h = s.fetch_headers("New", &[2, 7, 1]).await.unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].uid, 2);
        assert_eq!(h[0].header, b"A: b\n\n");
        assert_eq!(h[0].internal_date, Timestamp(5));
        assert_eq!(h[0].size, 7);
        assert!(!h[0].has_attachments);
        assert_eq!(h[1].header, b"Subject: a\r\nFrom: x@y\r\n\r\n");
        assert_eq!(h[1].flags, Flags::SEEN);
        assert_eq!(h[1].internal_date, Timestamp::from_secs(1_700_000_001));
        assert_eq!(s.fetch_raw("New", 1).await.unwrap(), RAW);
        assert_eq!(
            s.fetch_text_parts("New", &[1]).await.unwrap(),
            vec![(1, RAW.to_vec())]
        );
        s.set_text_parts("New", 1, b"just text");
        // one probe entry per call; order of the request, duplicates once, missing left out
        assert_eq!(
            s.fetch_text_parts("New", &[9, 2, 1, 2]).await.unwrap(),
            vec![(2, b"A: b\n\nx".to_vec()), (1, b"just text".to_vec())]
        );
        assert!(matches!(
            s.fetch_raw("New", 9).await,
            Err(PortError::NotFound(_))
        ));
        assert!(s.fetch_text_parts("New", &[9]).await.unwrap().is_empty());
        assert!(s.list_uids("zz").await.is_err());
        assert!(s.fetch_headers("zz", &[1]).await.is_err());
        assert!(s.fetch_raw("zz", 1).await.is_err());
        assert!(s.fetch_text_parts("zz", &[1]).await.is_err());
    }

    #[tokio::test]
    async fn attachment_detection() {
        let s = server();
        s.add_message(
            "INBOX",
            b"Content-Type: multipart/mixed\r\n\r\nContent-Disposition: Attachment; filename=a",
            Flags::EMPTY,
        );
        assert!(s.fetch_headers("INBOX", &[1]).await.unwrap()[0].has_attachments);
    }

    #[tokio::test]
    async fn flags_since_uses_modseq() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::EMPTY);
        let b = s.add_message("INBOX", RAW, Flags::EMPTY);
        let base = s.status_of("INBOX").unwrap().highestmodseq.unwrap();
        assert!(s.fetch_flags_since("INBOX", base).await.unwrap().is_empty());
        s.store_flags("INBOX", &[a, 99], Flags::SEEN, Flags::EMPTY)
            .await
            .unwrap();
        s.set_flags_remote("INBOX", b, Flags::FLAGGED);
        s.set_flags_remote("INBOX", 99, Flags::FLAGGED);
        s.set_flags_remote("zz", 1, Flags::FLAGGED);
        let ch = s.fetch_flags_since("INBOX", base).await.unwrap();
        assert_eq!(ch, [(a, Flags::SEEN), (b, Flags::FLAGGED)]);
        s.store_flags("INBOX", &[a], Flags::FLAGGED, Flags::SEEN)
            .await
            .unwrap();
        assert_eq!(s.flags_of("INBOX", a), Some(Flags::FLAGGED));
        assert!(s.fetch_flags_since("zz", 0).await.is_err());
        assert!(
            s.store_flags("zz", &[1], Flags::SEEN, Flags::EMPTY)
                .await
                .is_err()
        );
        assert!(
            s.commands()
                .contains(&"STORE INBOX 1,99 +\\Seen".to_string())
        );
        assert!(
            s.commands()
                .contains(&"STORE INBOX 1 +\\Flagged -\\Seen".to_string())
        );
        s.set_capabilities(Capabilities::default());
        assert!(matches!(
            s.fetch_flags_since("INBOX", 0).await,
            Err(PortError::Permanent(_))
        ));
    }

    #[tokio::test]
    async fn move_assigns_new_uids() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::SEEN);
        let b = s.add_message("INBOX", b"A: b\r\n\r\n", Flags::EMPTY);
        s.add_message("Trash", RAW, Flags::EMPTY);
        s.clear_commands();
        s.move_messages("INBOX", &[a, b, 42], "Trash")
            .await
            .unwrap();
        assert_eq!(s.commands(), ["MOVE INBOX 1,2,42 -> Trash"]);
        assert!(s.uids("INBOX").is_empty());
        assert_eq!(s.uids("Trash"), [1, 2, 3]);
        assert_eq!(s.flags_of("Trash", 2), Some(Flags::SEEN));
        assert_eq!(s.raw_of("Trash", 3).unwrap(), b"A: b\r\n\r\n");
        assert!(matches!(
            s.move_messages("INBOX", &[1], "Nope").await,
            Err(PortError::NotFound(_))
        ));
        assert!(matches!(
            s.move_messages("Nope", &[1], "Trash").await,
            Err(PortError::NotFound(_))
        ));
        s.set_capabilities(Capabilities::default());
        s.move_messages("Trash", &[1], "INBOX").await.unwrap();
        assert_eq!(
            s.commands().last().unwrap(),
            "COPY+EXPUNGE Trash 1 -> INBOX"
        );
        assert_eq!(s.uids("INBOX"), [3]);
    }

    #[tokio::test]
    async fn expunge_and_append() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::EMPTY);
        s.expunge("INBOX", &[a, 9]).await.unwrap();
        assert!(s.uids("INBOX").is_empty());
        assert!(s.expunge("zz", &[1]).await.is_err());
        let u = s
            .append("INBOX", Flags::SEEN | Flags::DRAFT, RAW)
            .await
            .unwrap();
        assert_eq!(u, Some(2));
        assert_eq!(s.flags_of("INBOX", 2), Some(Flags::SEEN | Flags::DRAFT));
        assert!(
            s.commands()
                .contains(&"APPEND INBOX \\Seen \\Draft".to_string())
        );
        assert!(matches!(
            s.append("zz", Flags::EMPTY, RAW).await,
            Err(PortError::NotFound(_))
        ));
        s.set_capabilities(Capabilities::default());
        assert_eq!(s.append("INBOX", Flags::EMPTY, RAW).await.unwrap(), None);
        assert_eq!(s.uids("INBOX"), [2, 3]);
    }

    #[tokio::test]
    async fn uidvalidity_bump_and_remote_expunge() {
        let s = server();
        s.add_message("INBOX", RAW, Flags::EMPTY);
        s.add_message("INBOX", RAW, Flags::SEEN);
        s.add_message("INBOX", RAW, Flags::EMPTY);
        s.expunge_remote("INBOX", &[1]);
        s.expunge_remote("zz", &[1]);
        assert_eq!(s.uids("INBOX"), [2, 3]);
        assert_eq!(s.bump_uidvalidity("INBOX"), 2);
        assert_eq!(s.bump_uidvalidity("zz"), 0);
        assert_eq!(s.uids("INBOX"), [1, 2]);
        assert_eq!(s.flags_of("INBOX", 1), Some(Flags::SEEN));
        let st = s.select("INBOX").await.unwrap();
        assert_eq!((st.uidvalidity, st.uidnext), (2, 3));
        assert!(s.uids("zz").is_empty());
    }

    #[tokio::test]
    async fn failure_injection_blocks_commands() {
        let s = server();
        s.fail_next(PortError::Transient("busy".into()));
        assert!(s.capabilities().await.is_err());
        s.set_offline(true);
        assert!(matches!(
            s.list_mailboxes().await,
            Err(PortError::Offline(_))
        ));
        s.set_offline(false);
        s.fail_always(PortError::Auth("bad".into()));
        assert!(s.select("INBOX").await.is_err());
        assert!(s.move_messages("INBOX", &[1], "Trash").await.is_err());
        assert!(s.commands().is_empty());
        s.clear_failures();
        assert!(s.select("INBOX").await.is_ok());
        assert_eq!(s.calls(), ["SELECT INBOX"]);
        s.clear_calls();
        assert!(s.commands().is_empty());
    }

    #[tokio::test]
    async fn changes_since_without_qresync_has_no_vanished() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::EMPTY);
        let ms = s.status_of("INBOX").unwrap().highestmodseq.unwrap();
        s.set_flags_remote("INBOX", a, Flags::SEEN);
        let c = s.fetch_changes_since("INBOX", ms).await.unwrap();
        assert_eq!(c.flags, vec![(a, Flags::SEEN)]);
        assert_eq!(c.vanished, None);
    }

    #[tokio::test]
    async fn changes_since_with_qresync_reports_vanished() {
        let s = server();
        s.set_capabilities(Capabilities {
            qresync: true,
            condstore: true,
            ..Capabilities::default()
        });
        let a = s.add_message("INBOX", RAW, Flags::EMPTY);
        let b = s.add_message("INBOX", RAW, Flags::EMPTY);
        let c = s.add_message("INBOX", RAW, Flags::EMPTY);
        s.expunge_remote("INBOX", &[a]);
        let ms = s.status_of("INBOX").unwrap().highestmodseq.unwrap();
        s.expunge_remote("INBOX", &[b]);
        s.set_flags_remote("INBOX", c, Flags::FLAGGED);
        let ch = s.fetch_changes_since("INBOX", ms).await.unwrap();
        assert_eq!(ch.flags, vec![(c, Flags::FLAGGED)]);
        assert_eq!(ch.vanished, Some(vec![b]));
        assert_eq!(
            s.commands().last().unwrap(),
            &format!("UID FETCH INBOX FLAGS CHANGEDSINCE {ms} VANISHED")
        );
        assert!(s.fetch_changes_since("Nope", 0).await.is_err());
    }

    #[tokio::test]
    async fn flags_only_fetch() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::SEEN);
        assert_eq!(
            s.fetch_flags("INBOX", &[a, 42]).await.unwrap(),
            vec![(a, Flags::SEEN)]
        );
        assert_eq!(s.commands(), [format!("UID FETCH INBOX {a},42 FLAGS")]);
        assert!(s.fetch_flags("Nope", &[1]).await.is_err());
    }

    /// The trait defaults, exercised through a port that overrides nothing optional.
    #[tokio::test]
    async fn trait_defaults() {
        struct Plain(FakeImap);
        #[async_trait]
        impl ImapPort for Plain {
            async fn capabilities(&self) -> PortResult<Capabilities> {
                self.0.capabilities().await
            }
            async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
                self.0.list_mailboxes().await
            }
            async fn select(&self, p: &str) -> PortResult<MailboxStatus> {
                self.0.select(p).await
            }
            async fn list_uids(&self, p: &str) -> PortResult<Vec<u32>> {
                self.0.list_uids(p).await
            }
            async fn fetch_headers(&self, p: &str, u: &[u32]) -> PortResult<Vec<RemoteHeader>> {
                self.0.fetch_headers(p, u).await
            }
            async fn fetch_flags_since(&self, p: &str, m: u64) -> PortResult<Vec<(u32, Flags)>> {
                self.0.fetch_flags_since(p, m).await
            }
            async fn fetch_raw(&self, p: &str, u: u32) -> PortResult<Vec<u8>> {
                self.0.fetch_raw(p, u).await
            }
            async fn fetch_text_parts(
                &self,
                p: &str,
                u: &[u32],
            ) -> PortResult<Vec<(u32, Vec<u8>)>> {
                self.0.fetch_text_parts(p, u).await
            }
            async fn store_flags(&self, p: &str, u: &[u32], a: Flags, r: Flags) -> PortResult<()> {
                self.0.store_flags(p, u, a, r).await
            }
            async fn move_messages(&self, p: &str, u: &[u32], d: &str) -> PortResult<()> {
                self.0.move_messages(p, u, d).await
            }
            async fn expunge(&self, p: &str, u: &[u32]) -> PortResult<()> {
                self.0.expunge(p, u).await
            }
            async fn append(&self, p: &str, f: Flags, r: &[u8]) -> PortResult<Option<u32>> {
                self.0.append(p, f, r).await
            }
        }
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::DRAFT);
        let p = Plain(s.clone());
        assert_eq!(
            p.fetch_flags("INBOX", &[a]).await.unwrap(),
            vec![(a, Flags::DRAFT)]
        );
        let c = p.fetch_changes_since("INBOX", 0).await.unwrap();
        assert_eq!(c.flags, vec![(a, Flags::DRAFT)]);
        assert_eq!(c.vanished, None);
        assert!(p.gmail_message_ids("INBOX", &[a]).await.is_err());
        assert!(p.gmail_remove_labels("INBOX", &[a], &[]).await.is_err());
        // the delegated calls are covered too
        assert!(p.capabilities().await.is_ok() && p.list_mailboxes().await.is_ok());
        assert!(p.select("INBOX").await.is_ok() && p.list_uids("INBOX").await.is_ok());
        assert!(
            p.fetch_raw("INBOX", a).await.is_ok()
                && p.fetch_text_parts("INBOX", &[a]).await.is_ok()
        );
        p.store_flags("INBOX", &[a], Flags::SEEN, Flags::EMPTY)
            .await
            .unwrap();
        assert!(p.append("INBOX", Flags::EMPTY, RAW).await.is_ok());
        p.move_messages("INBOX", &[a], "Trash").await.unwrap();
        p.expunge("Trash", &[1]).await.unwrap();
    }

    #[tokio::test]
    async fn gmail_extensions() {
        let s = server();
        let a = s.add_message("INBOX", RAW, Flags::EMPTY);
        let labels = vec!["\\Inbox".to_owned()];
        assert!(s.gmail_message_ids("INBOX", &[a]).await.is_err());
        assert!(s.gmail_remove_labels("INBOX", &[a], &labels).await.is_err());
        s.set_capabilities(Capabilities {
            gmail: true,
            ..Capabilities::default()
        });
        let b = s.add_message("INBOX", RAW, Flags::EMPTY);
        s.set_gmail_msgid("INBOX", b, 777);
        let ids = s.gmail_message_ids("INBOX", &[a, b, 99]).await.unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[1], (b, 777));
        assert_ne!(ids[0].1, 777);
        // moves keep the msgid
        s.move_messages("INBOX", &[b], "Trash").await.unwrap();
        let t = s.uids("Trash")[0];
        assert_eq!(
            s.gmail_message_ids("Trash", &[t]).await.unwrap(),
            vec![(t, 777)]
        );
        // removing another label keeps the message; removing \Inbox archives it
        s.gmail_remove_labels("INBOX", &[a], &["Work".to_owned()])
            .await
            .unwrap();
        assert_eq!(s.uids("INBOX"), vec![a]);
        s.gmail_remove_labels("INBOX", &[a], &labels).await.unwrap();
        assert!(s.uids("INBOX").is_empty());
        assert!(
            s.commands()
                .last()
                .unwrap()
                .contains("-X-GM-LABELS (\\Inbox)")
        );
        // Trash is not an inbox: nothing removed
        s.gmail_remove_labels("Trash", &[t], &labels).await.unwrap();
        assert_eq!(s.uids("Trash"), vec![t]);
        s.set_gmail_msgid("Nope", 1, 1);
        assert!(s.gmail_message_ids("Nope", &[1]).await.is_err());
    }

    #[test]
    fn default_is_new() {
        assert!(FakeImap::default().mailbox_paths().is_empty());
    }
}
