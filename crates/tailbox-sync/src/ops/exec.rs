//! The server-side effect of one operation: folder lookup, grouping by source mailbox,
//! UIDVALIDITY check and the IMAP commands per [`OpKind`].

use crate::context::{AccountContext, blocking};
use std::collections::BTreeMap;
use tailbox_core::{
    Account, Capabilities, Flags, ImapPort, Mailbox, MailboxRole, MessageId, OpKind, PendingOp,
    PortError, PortResult,
};

/// Path of the folder with `role`: the account's `special_folders` override first, then the
/// stored folder with that role. The inbox falls back to `INBOX`.
pub(crate) fn role_path(
    account: &Account,
    mailboxes: &[Mailbox],
    role: MailboxRole,
) -> Option<String> {
    account
        .special_folders
        .iter()
        .find(|(r, _)| *r == role)
        .map(|(_, p)| p.clone())
        .or_else(|| {
            mailboxes
                .iter()
                .find(|m| m.role == role)
                .map(|m| m.path.clone())
        })
        .or_else(|| (role == MailboxRole::Inbox).then(|| "INBOX".to_owned()))
}

/// What happened to the local copy of the targets after the server applied an op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalEffect {
    /// The messages left their folder (they reappear in the destination at the next sync).
    Removed,
    /// Flags changed.
    Flags {
        /// Added.
        add: Flags,
        /// Removed.
        remove: Flags,
    },
}

/// The local effect of an op kind.
pub(crate) const fn local_effect(kind: &OpKind) -> LocalEffect {
    match kind {
        OpKind::Delete | OpKind::Archive | OpKind::Spam | OpKind::NotSpam => LocalEffect::Removed,
        OpKind::MarkRead(set) => flags_effect(delta(Flags::SEEN, *set)),
        OpKind::Star(set) => flags_effect(delta(Flags::FLAGGED, *set)),
    }
}

const fn flags_effect((add, remove): (Flags, Flags)) -> LocalEffect {
    LocalEffect::Flags { add, remove }
}

/// `(add, remove)` for setting (`true`) or clearing `flag`.
const fn delta(flag: Flags, set: bool) -> (Flags, Flags) {
    if set {
        (flag, Flags::EMPTY)
    } else {
        (Flags::EMPTY, flag)
    }
}

/// Result of [`execute_detailed`]: the targets the server applied, and the overall result
/// (the first error, if any group failed).
#[derive(Debug)]
pub(crate) struct Outcome {
    /// Targets whose group was applied successfully.
    pub(crate) applied: Vec<MessageId>,
    /// `Ok` when every group was applied.
    pub(crate) result: PortResult<()>,
}

/// Folder paths resolved for one op.
struct Folders {
    mailboxes: Vec<Mailbox>,
    trash: Option<String>,
    archive: Option<String>,
    junk: Option<String>,
    inbox: String,
}

impl Folders {
    fn new(account: &Account, mailboxes: Vec<Mailbox>) -> Self {
        let get = |role| role_path(account, &mailboxes, role);
        Self {
            trash: get(MailboxRole::Trash),
            archive: get(MailboxRole::Archive),
            junk: get(MailboxRole::Junk),
            inbox: get(MailboxRole::Inbox).unwrap_or_else(|| "INBOX".to_owned()),
            mailboxes,
        }
    }
}

fn missing(what: &str) -> PortError {
    PortError::Permanent(format!("no {what} folder"))
}

/// Move unless the messages are already there.
async fn move_to(imap: &dyn ImapPort, src: &str, uids: &[u32], dest: &str) -> PortResult<()> {
    if src == dest {
        return Ok(());
    }
    imap.move_messages(src, uids, dest).await
}

/// Apply `kind` to `uids` of one source folder.
async fn apply_group(
    imap: &dyn ImapPort,
    caps: &Capabilities,
    folders: &Folders,
    kind: &OpKind,
    src: &str,
    uids: &[u32],
) -> PortResult<()> {
    match kind {
        OpKind::Delete => {
            let trash = folders.trash.as_deref().ok_or_else(|| missing("Trash"))?;
            if src == trash {
                imap.expunge(src, uids).await
            } else {
                imap.move_messages(src, uids, trash).await
            }
        }
        OpKind::Archive => {
            if caps.gmail && src == folders.inbox {
                return imap
                    .gmail_remove_labels(src, uids, &["\\Inbox".to_owned()])
                    .await;
            }
            let archive = folders
                .archive
                .as_deref()
                .ok_or_else(|| missing("Archive"))?;
            move_to(imap, src, uids, archive).await
        }
        OpKind::Spam => {
            let junk = folders.junk.as_deref().ok_or_else(|| missing("Junk"))?;
            imap.store_flags(src, uids, Flags::JUNK, Flags::NOT_JUNK)
                .await?;
            move_to(imap, src, uids, junk).await
        }
        OpKind::NotSpam => {
            imap.store_flags(src, uids, Flags::NOT_JUNK, Flags::JUNK)
                .await?;
            move_to(imap, src, uids, &folders.inbox).await
        }
        OpKind::MarkRead(set) => {
            let (add, remove) = delta(Flags::SEEN, *set);
            imap.store_flags(src, uids, add, remove).await
        }
        OpKind::Star(set) => {
            let (add, remove) = delta(Flags::FLAGGED, *set);
            imap.store_flags(src, uids, add, remove).await
        }
    }
}

/// Execute `op` group by group (one group per source folder, in path order) and report which
/// targets were applied. Stale targets (UIDVALIDITY differs from the stored folder's, or the
/// folder is unknown) are never sent; they make the result a permanent failure after the
/// valid groups ran. The first retryable error stops the remaining groups.
pub(crate) async fn execute_detailed(
    ctx: &AccountContext,
    imap: &dyn ImapPort,
    caps: &Capabilities,
    op: &PendingOp,
) -> Outcome {
    let repo = ctx.repo.clone();
    let account_id = ctx.account.id.clone();
    let mailboxes = match blocking(move || repo.mailboxes(&account_id)).await {
        Ok(m) => m,
        Err(e) => {
            return Outcome {
                applied: Vec::new(),
                result: Err(e),
            };
        }
    };
    let folders = Folders::new(&ctx.account, mailboxes);

    let mut groups: BTreeMap<&str, Vec<&MessageId>> = BTreeMap::new();
    for t in &op.targets {
        groups.entry(t.mailbox.as_str()).or_default().push(t);
    }

    let mut applied = Vec::new();
    let mut stale: Option<PortError> = None;
    for (src, targets) in groups {
        let stored = folders.mailboxes.iter().find(|m| m.path == src);
        let (fresh, old): (Vec<&MessageId>, Vec<&MessageId>) =
            targets.into_iter().partition(|t| match stored {
                Some(m) => m.uidvalidity == 0 || m.uidvalidity == t.uidvalidity,
                None => false,
            });
        if !old.is_empty() {
            tracing::warn!(
                op = op.id.0,
                mailbox = src,
                count = old.len(),
                "stale op targets"
            );
            stale.get_or_insert_with(|| {
                PortError::Permanent(match stored {
                    Some(_) => format!("UIDVALIDITY of {src} changed"),
                    None => format!("unknown mailbox {src}"),
                })
            });
        }
        if fresh.is_empty() {
            continue;
        }
        let mut uids: Vec<u32> = fresh.iter().map(|t| t.uid).collect();
        uids.sort_unstable();
        uids.dedup();
        if let Err(e) = apply_group(imap, caps, &folders, &op.kind, src, &uids).await {
            return Outcome {
                applied,
                result: Err(e),
            };
        }
        applied.extend(fresh.into_iter().cloned());
    }
    Outcome {
        applied,
        result: stale.map_or(Ok(()), Err),
    }
}

/// The server-side effect of one op (DESIGN.md §2.5 step 5); no local state is changed.
///
/// Folders come from `repo.mailboxes` (roles, overridden by `account.special_folders`):
///
/// | kind | commands per source folder |
/// |---|---|
/// | `Delete` | `move_messages(src, Trash)`; in Trash itself `expunge` |
/// | `Archive` | Gmail in the inbox: `gmail_remove_labels(\Inbox)`; else move to Archive |
/// | `Spam` | `store_flags(+$Junk -$NotJunk)`, move to Junk |
/// | `NotSpam` | `store_flags(+$NotJunk -$Junk)`, move to the inbox |
/// | `MarkRead(b)` / `Star(b)` | `store_flags(±\Seen)` / `store_flags(±\Flagged)` |
///
/// A missing Trash / Archive / Junk folder, an unknown source folder or a UIDVALIDITY
/// mismatch is a [`PortError::Permanent`]. Targets of valid folders are still applied in
/// that case.
pub async fn execute_op(
    ctx: &AccountContext,
    imap: &dyn ImapPort,
    caps: &Capabilities,
    op: &PendingOp,
) -> PortResult<()> {
    execute_detailed(ctx, imap, caps, op).await.result
}
