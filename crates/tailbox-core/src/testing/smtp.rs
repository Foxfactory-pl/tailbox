//! Fake SMTP submission.

use super::{Probe, lock, probe_api};
use crate::{Envelope, PortResult, SmtpPort};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

/// One accepted message: envelope and raw bytes.
type SentMail = (Envelope, Vec<u8>);

/// [`SmtpPort`] that records every accepted message.
#[derive(Debug, Clone, Default)]
pub struct FakeSmtp {
    sent: Arc<Mutex<Vec<SentMail>>>,
    probe: Probe,
}

impl FakeSmtp {
    /// A server that has accepted nothing.
    pub fn new() -> Self {
        Self::default()
    }
    /// Accepted `(envelope, raw message)` pairs, oldest first.
    pub fn sent(&self) -> Vec<SentMail> {
        lock(&self.sent).clone()
    }
    /// Forget the accepted messages.
    pub fn clear_sent(&self) {
        lock(&self.sent).clear();
    }
    probe_api!();
}

#[async_trait]
impl SmtpPort for FakeSmtp {
    async fn send(&self, envelope: &Envelope, raw: &[u8]) -> PortResult<()> {
        self.probe.enter(format!(
            "SEND {} -> {}",
            envelope.from,
            envelope.recipients.join(",")
        ))?;
        lock(&self.sent).push((envelope.clone(), raw.to_vec()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PortError;

    fn env() -> Envelope {
        Envelope {
            from: "a@x".into(),
            recipients: vec!["b@y".into(), "c@z".into()],
        }
    }

    #[tokio::test]
    async fn records_sent_messages() {
        let s = FakeSmtp::new();
        s.send(&env(), b"raw").await.unwrap();
        assert_eq!(s.sent(), vec![(env(), b"raw".to_vec())]);
        assert_eq!(s.calls(), ["SEND a@x -> b@y,c@z"]);
        s.clear_sent();
        s.clear_calls();
        assert!(s.sent().is_empty() && s.calls().is_empty());
    }

    #[tokio::test]
    async fn failures_do_not_record() {
        let s = FakeSmtp::new();
        s.fail_next(PortError::Transient("try later".into()));
        assert!(s.send(&env(), b"x").await.is_err());
        s.fail_always(PortError::Permanent("rejected".into()));
        assert!(s.send(&env(), b"x").await.is_err());
        s.clear_failures();
        s.set_offline(true);
        assert!(matches!(
            s.send(&env(), b"x").await,
            Err(PortError::Offline(_))
        ));
        assert!(s.sent().is_empty());
    }
}
