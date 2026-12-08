//! Error type shared by all ports.

use thiserror::Error;

/// Failure of a port call. Adapters map their own errors into these kinds so the
/// core can decide between retry (`Offline`, `Transient`) and revert (`Permanent`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PortError {
    /// No network / server unreachable; retry with backoff.
    #[error("offline: {0}")]
    Offline(String),
    /// Temporary server-side failure; retry with backoff.
    #[error("temporary failure: {0}")]
    Transient(String),
    /// The server or store rejected the request for good; do not retry.
    #[error("permanent failure: {0}")]
    Permanent(String),
    /// Authentication failed or credentials are missing.
    #[error("authentication failed: {0}")]
    Auth(String),
    /// The requested item does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Local storage failure.
    #[error("storage error: {0}")]
    Storage(String),
}

impl PortError {
    /// True for errors worth retrying later.
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Offline(_) | Self::Transient(_))
    }
}

/// Result alias for port calls.
pub type PortResult<T> = Result<T, PortError>;

#[cfg(test)]
mod tests {
    use super::PortError;

    #[test]
    fn only_offline_and_transient_are_retryable() {
        assert!(PortError::Offline("x".into()).is_retryable());
        assert!(PortError::Transient("x".into()).is_retryable());
        for e in [
            PortError::Permanent("x".into()),
            PortError::Auth("x".into()),
            PortError::NotFound("x".into()),
            PortError::Storage("x".into()),
        ] {
            assert!(!e.is_retryable());
        }
        assert_eq!(
            PortError::Auth("bad".into()).to_string(),
            "authentication failed: bad"
        );
    }
}
