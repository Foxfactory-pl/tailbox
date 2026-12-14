//! The IDLE task of one account (DESIGN.md §2.5 step 7).
//!
//! A second connection sits in IDLE on the Inbox. Each wait lasts at most
//! `settings.idle_reissue` (25 min, below the 29 min after which RFC 2177 lets servers drop
//! the command); a timeout simply re-issues IDLE. A change asks the actor for a
//! [`SyncMailbox`](super::ActorCommand::SyncMailbox) of the Inbox with `new_mail: true`. Any
//! error drops the IDLE session and reconnects it after a jittered backoff of its own
//! (`reconnect_base` .. `reconnect_max`), independent of the command session.
//!
//! The task holds only a weak sender to the actor, so it never keeps the actor alive; it ends
//! when the actor is gone (or is aborted by the actor on shutdown).

use super::{ActorCommand, WeakActorHandle};
use crate::backoff::Backoff;
use crate::connect::{IdleEvent, ImapConnector};
use crate::settings::SyncSettings;
use crate::time::sleep;
use std::sync::Arc;
use tailbox_core::PortError;

/// Salt mixed into the account seed so the IDLE jitter differs from the command session's.
const IDLE_SEED_SALT: u64 = 0x1D1E_5EED_0000_0001;

/// Run the IDLE loop on `path` until the actor goes away.
pub(super) async fn run(
    connector: Arc<dyn ImapConnector>,
    path: String,
    settings: SyncSettings,
    actor: WeakActorHandle,
    seed: u64,
) {
    let mut backoff = Backoff::new(
        settings.reconnect_base,
        settings.reconnect_max,
        seed ^ IDLE_SEED_SALT,
    );
    loop {
        match connector.connect_idle(&path).await {
            Ok(mut session) => loop {
                match session.wait(settings.idle_reissue).await {
                    Ok(event) => {
                        backoff.reset();
                        let Some(handle) = actor.upgrade() else {
                            return;
                        };
                        if event == IdleEvent::Changed {
                            tracing::debug!(mailbox = %path, "IDLE: mailbox changed");
                            handle.send(ActorCommand::SyncMailbox {
                                path: path.clone(),
                                new_mail: true,
                            });
                        }
                    }
                    Err(e) => {
                        tracing::info!(mailbox = %path, error = %e, "IDLE session lost");
                        break;
                    }
                }
            },
            Err(e) => {
                tracing::info!(mailbox = %path, error = %e, "IDLE connect failed");
                if matches!(e, PortError::Auth(_)) {
                    // Rejected credentials: the command session reports it, and a second
                    // login attempt per backoff step only risks a lockout.
                    return;
                }
            }
        }
        if actor.upgrade().is_none() {
            return;
        }
        sleep(backoff.next_delay()).await;
    }
}
