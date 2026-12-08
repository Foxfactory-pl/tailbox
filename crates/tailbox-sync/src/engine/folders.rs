//! Folder sync: `LIST` + role assignment.

use super::SyncEngine;
use crate::roles::assign_roles;
use std::collections::HashMap;
use tailbox_core::{Mailbox, PortResult};

impl SyncEngine {
    /// `LIST`, assign roles ([`assign_roles`] with the account's `special_folders`), upsert into
    /// the repository (keeping the stored UIDVALIDITY / UIDNEXT / HIGHESTMODSEQ of known
    /// folders) and return all selectable folders in listing order.
    pub async fn sync_folders(&self) -> PortResult<Vec<Mailbox>> {
        let listing = self.imap.list_mailboxes().await?;
        let roles = assign_roles(&listing, &self.ctx.account.special_folders);
        let stored: HashMap<String, Mailbox> = self
            .repo(|r, a| r.mailboxes(a))
            .await?
            .into_iter()
            .map(|m| (m.path.clone(), m))
            .collect();
        let account = self.account_id();
        let mailboxes: Vec<Mailbox> = roles
            .into_iter()
            .map(|(path, role)| match stored.get(&path) {
                Some(m) => Mailbox { role, ..m.clone() },
                None => Mailbox::new(account.clone(), path, role),
            })
            .collect();
        let rows = mailboxes.clone();
        self.repo(move |r, _| r.upsert_mailboxes(&rows)).await?;
        Ok(mailboxes)
    }
}
