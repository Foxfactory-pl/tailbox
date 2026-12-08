//! The IMAP adapter: [`TlsImapConnector`] opens TLS-secured sessions, [`ImapSession`]
//! implements [`ImapPort`](tailbox_core::ImapPort) on top of `async-imap`.
//!
//! Layout:
//!
//! - `tls`: TCP, TLS (rustls with the platform verifier) and the connector. The only
//!   code that needs a real network; kept small.
//! - `auth`: greeting, plaintext `STARTTLS` negotiation, `LOGIN` / `XOAUTH2`, credential
//!   invalidation on rejection. Generic over the stream.
//! - `session`: [`ImapSession`], the port implementation (see its module docs for the design).
//! - `idle`: [`ImapIdleSession`], the `IDLE` wrapper behind [`IdleSession`](crate::connect::IdleSession).
//! - `parse`, `textparts`, `utf7`, `error`: pure helpers (response mapping, `BODYSTRUCTURE`
//!   part selection, modified UTF-7 mailbox names, error classification).
//!
//! `async-imap` is used for the transport, tagging and response framing; commands are issued
//! with `run_command` and replies read as parsed `imap-proto` responses so that `VANISHED`,
//! `APPENDUID` and `X-GM-MSGID`, which its typed helpers do not surface, are available.
//!
//! Tests drive the real session code over `tokio::io::duplex` against scripted server
//! transcripts (`script`); no network is involved.

mod auth;
mod error;
mod idle;
mod parse;
mod session;
mod textparts;
mod tls;
mod utf7;

#[cfg(test)]
mod script;
#[cfg(test)]
mod tests;

pub use idle::ImapIdleSession;
pub use session::{ImapSession, ImapStream};
pub use tls::{TlsImapConnector, certs_from_pem};
