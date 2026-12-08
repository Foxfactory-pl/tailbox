//! Mapping of IMAP, I/O and TLS failures to [`PortError`] kinds.
//!
//! All functions are pure so every branch is unit-tested without a connection.

use async_imap::error::Error as ImapError;
use std::io;
use tailbox_core::PortError;

/// Which tagged status a failure text belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    /// `NO`.
    No,
    /// `BAD`.
    Bad,
}

/// Classify the text of a failed tagged response (response code plus human text).
///
/// Response codes are matched case-insensitively anywhere in the text so the same function
/// serves our own responses and the `Debug`-formatted ones inside `async_imap` errors.
pub(super) fn classify_failure(kind: Failure, text: &str) -> PortError {
    let up = text.to_ascii_uppercase();
    let has = |code: &str| up.contains(code);
    let msg = format!(
        "{} {}",
        if kind == Failure::No { "NO" } else { "BAD" },
        text.trim()
    );
    if has("NONEXISTENT") || has("TRYCREATE") {
        PortError::NotFound(msg)
    } else if has("UNAVAILABLE") || has("INUSE") || has("LIMIT") {
        PortError::Transient(msg)
    } else if has("AUTHENTICATIONFAILED") || has("AUTHORIZATIONFAILED") || has("EXPIRED") {
        PortError::Auth(msg)
    } else {
        PortError::Permanent(msg)
    }
}

/// Map an I/O error. TLS failures (rustls errors wrapped in `io::Error`) are permanent with a
/// clear message; everything else means the network failed.
pub(super) fn map_io_error(e: &io::Error) -> PortError {
    if let Some(tls) = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        return match tls {
            rustls::Error::InvalidCertificate(c) => {
                PortError::Permanent(format!("TLS certificate rejected: {c:?}"))
            }
            other => PortError::Permanent(format!("TLS error: {other}")),
        };
    }
    PortError::Offline(format!("i/o error: {e}"))
}

/// Map an `async_imap` error.
pub(super) fn map_imap_error(e: &ImapError) -> PortError {
    match e {
        ImapError::Io(io) => map_io_error(io),
        ImapError::ConnectionLost => PortError::Offline("connection lost".into()),
        ImapError::No(t) => classify_failure(Failure::No, t),
        ImapError::Bad(t) => classify_failure(Failure::Bad, t),
        ImapError::Parse(p) => PortError::Permanent(format!("unparsable server response: {p}")),
        ImapError::Validate(v) => PortError::Permanent(format!("invalid command argument: {v}")),
        ImapError::Append => PortError::Permanent("server refused APPEND".into()),
        // `Error` is non-exhaustive.
        other => PortError::Permanent(format!("imap error: {other}")),
    }
}

/// Map an error from a login / `AUTHENTICATE` attempt: a rejection is an [`PortError::Auth`].
pub(super) fn map_auth_error(e: &ImapError) -> PortError {
    match e {
        ImapError::No(t) => PortError::Auth(t.clone()),
        other => map_imap_error(other),
    }
}

/// The error for a session that already failed with [`PortError::Offline`].
pub(super) fn closed() -> PortError {
    PortError::Offline("session closed after a connection failure".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::CertificateError;

    #[test]
    fn classifies_by_response_code() {
        use Failure::{Bad, No};
        assert!(matches!(
            classify_failure(No, "[NONEXISTENT] Unknown Mailbox"),
            PortError::NotFound(_)
        ));
        assert!(matches!(
            classify_failure(No, "TryCreate nope"),
            PortError::NotFound(_)
        ));
        for c in ["[UNAVAILABLE] x", "[inuse] x", "[LIMIT] x"] {
            assert!(matches!(classify_failure(No, c), PortError::Transient(_)));
        }
        assert!(matches!(
            classify_failure(No, "[AUTHENTICATIONFAILED] bad"),
            PortError::Auth(_)
        ));
        assert!(matches!(
            classify_failure(No, "[EXPIRED]"),
            PortError::Auth(_)
        ));
        let p = classify_failure(Bad, " parse error ");
        assert_eq!(p, PortError::Permanent("BAD parse error".into()));
        assert_eq!(
            classify_failure(No, "quota"),
            PortError::Permanent("NO quota".into())
        );
    }

    #[test]
    fn io_and_tls_errors() {
        let e = io::Error::new(io::ErrorKind::ConnectionReset, "reset");
        assert!(matches!(map_io_error(&e), PortError::Offline(_)));
        let cert = io::Error::other(rustls::Error::InvalidCertificate(CertificateError::Expired));
        match map_io_error(&cert) {
            PortError::Permanent(m) => assert!(m.contains("certificate") && m.contains("Expired")),
            other => panic!("{other:?}"),
        }
        let other = io::Error::other(rustls::Error::HandshakeNotComplete);
        match map_io_error(&other) {
            PortError::Permanent(m) => assert!(m.starts_with("TLS error")),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn imap_errors() {
        assert!(matches!(
            map_imap_error(&ImapError::ConnectionLost),
            PortError::Offline(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::Io(io::Error::other("x"))),
            PortError::Offline(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::No("[UNAVAILABLE]".into())),
            PortError::Transient(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::Bad("x".into())),
            PortError::Permanent(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::Append),
            PortError::Permanent(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::Validate(async_imap::error::ValidateError('\n'))),
            PortError::Permanent(_)
        ));
        assert!(matches!(
            map_imap_error(&ImapError::Parse(async_imap::error::ParseError::Invalid(
                vec![]
            ))),
            PortError::Permanent(_)
        ));
    }

    #[test]
    fn auth_rejection_is_auth() {
        assert_eq!(
            map_auth_error(&ImapError::No("nope".into())),
            PortError::Auth("nope".into())
        );
        assert!(matches!(
            map_auth_error(&ImapError::ConnectionLost),
            PortError::Offline(_)
        ));
        assert!(matches!(closed(), PortError::Offline(_)));
    }
}
