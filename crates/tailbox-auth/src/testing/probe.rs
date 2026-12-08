//! [`FakeServerProbe`]: connection tests that succeed unless told otherwise.

use crate::setup::ServerProbe;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::testing::Probe;
use tailbox_core::{Credentials, PortError, PortResult, ServerCfg};

/// [`ServerProbe`] whose checks pass, except for hosts given an error with
/// [`FakeServerProbe::fail_host`]. Calls are recorded as
/// `"imap host:port user kind"` / `"smtp host:port user kind"` (`kind` is `password`
/// or `oauth2`; secrets are never recorded).
#[derive(Debug, Clone, Default)]
pub struct FakeServerProbe {
    failing: Arc<Mutex<HashMap<String, PortError>>>,
    probe: Probe,
}

impl FakeServerProbe {
    /// A probe that accepts everything.
    pub fn new() -> Self {
        Self::default()
    }

    /// Make every check against `host` fail with `err`.
    pub fn fail_host(&self, host: &str, err: PortError) {
        self.failing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_string(), err);
    }

    /// Failure injection for all hosts, and the call log.
    pub fn probe(&self) -> &Probe {
        &self.probe
    }

    /// Recorded checks, oldest first.
    pub fn calls(&self) -> Vec<String> {
        self.probe.calls()
    }

    fn check(&self, proto: &str, server: &ServerCfg, creds: &Credentials) -> PortResult<()> {
        let (user, kind) = match creds {
            Credentials::Password { user, .. } => (user, "password"),
            Credentials::OAuth2 { user, .. } => (user, "oauth2"),
        };
        let failing = self
            .failing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&server.host)
            .cloned();
        if let Some(err) = failing {
            return Err(err);
        }
        self.probe.enter(format!(
            "{proto} {}:{} {user} {kind}",
            server.host, server.port
        ))
    }
}

#[async_trait]
impl ServerProbe for FakeServerProbe {
    async fn check_imap(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()> {
        self.check("imap", server, credentials)
    }
    async fn check_smtp(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()> {
        self.check("smtp", server, credentials)
    }
}
