//! [`ImapIdleSession`]: a connection that sits in IMAP `IDLE` on one mailbox.

use super::error::{closed, map_imap_error};
use super::session::{COMMAND_TIMEOUT, ImapStream};
use crate::connect::{IdleEvent, IdleSession};
use crate::time;
use async_imap::Session;
use async_imap::extensions::idle::IdleResponse;
use async_trait::async_trait;
use std::time::Duration;
use tailbox_core::{PortError, PortResult};

/// A selected mailbox that can wait for changes with `IDLE` (RFC 2177).
///
/// Create it with [`ImapSession::into_idle`](super::ImapSession::into_idle). Each
/// [`IdleSession::wait`] issues `IDLE`, waits, and leaves IDLE with `DONE`. After an error the
/// session is unusable and every further `wait` fails with [`PortError::Offline`].
#[derive(Debug)]
pub struct ImapIdleSession<S: ImapStream> {
    session: Option<Session<S>>,
}

impl<S: ImapStream> ImapIdleSession<S> {
    pub(super) fn new(session: Session<S>) -> Self {
        Self {
            session: Some(session),
        }
    }
}

#[async_trait]
impl<S: ImapStream> IdleSession for ImapIdleSession<S> {
    async fn wait(&mut self, max: Duration) -> PortResult<IdleEvent> {
        let session = self.session.take().ok_or_else(closed)?;
        let mut handle = session.idle();
        match time::timeout(COMMAND_TIMEOUT, handle.init()).await {
            None => return Err(PortError::Offline("IDLE timed out".into())),
            Some(Err(e)) => return Err(map_imap_error(&e)),
            Some(Ok(())) => {}
        }
        let outcome = {
            // The stop source must outlive the wait: dropping it would interrupt the stream.
            let (wait, _stop) = handle.wait_with_timeout(max);
            wait.await
        };
        let event = match outcome {
            Ok(IdleResponse::Timeout) => IdleEvent::Timeout,
            Ok(IdleResponse::NewData(_)) => IdleEvent::Changed,
            Ok(IdleResponse::ManualInterrupt) => {
                return Err(PortError::Offline("connection closed during IDLE".into()));
            }
            Err(e) => return Err(map_imap_error(&e)),
        };
        match time::timeout(COMMAND_TIMEOUT, handle.done()).await {
            None => Err(PortError::Offline("DONE timed out".into())),
            Some(Err(e)) => Err(map_imap_error(&e)),
            Some(Ok(session)) => {
                self.session = Some(session);
                Ok(event)
            }
        }
    }
}
