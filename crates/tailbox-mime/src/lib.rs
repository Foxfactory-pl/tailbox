//! `tailbox-mime`: MIME parsing, HTML to text, sanitising and message building (DESIGN.md §2.7).
//!
//! The crate is pure: bytes in, values out. It reads no clock and no files, and it never panics
//! on malformed input.
//!
//! - [`parse`]: [`parse_message`], [`summarize`] (message-list rows), [`index_text`] (full-text
//!   search input), [`normalize_subject`], [`sanitize_filename`].
//! - [`text`]: [`html_to_text`] (links as footnotes, aligned tables) and `format=flowed` decoding.
//! - [`quote`]: [`split_quotes`] splits a body into text, quoted and signature blocks.
//! - [`sanitize`]: [`sanitize_html`] cleans HTML for the optional `WebKit` view and counts blocked
//!   remote images.
//! - [`build`]: [`build_message`] (deterministic, `format=flowed`), [`envelope_recipients`],
//!   [`reply_draft`], [`forward_draft`].
//!
//! ```
//! use tailbox_core::{Address, Draft, Timestamp};
//! use tailbox_mime::{build_message, parse_message};
//!
//! let draft = Draft {
//!     from: Address::new("ann@example.com"),
//!     to: vec![Address::new("bob@example.org")],
//!     subject: "Hello".into(),
//!     body: "Hi Bob".into(),
//!     ..Draft::default()
//! };
//! let bytes = build_message(&draft, "example.com", Timestamp::from_secs(0), "id1")?;
//! assert_eq!(parse_message(&bytes)?.subject, "Hello");
//! # Ok::<(), tailbox_mime::MimeError>(())
//! ```
#![deny(missing_docs)]

pub mod build;
mod error;
pub mod parse;
pub mod quote;
pub mod sanitize;
pub mod text;

pub use build::{
    build_draft_message, build_message, envelope_recipients, forward_draft, reply_draft,
};
pub use error::MimeError;
pub use parse::{
    IndexText, index_text, normalize_subject, parse_message, sanitize_filename,
    strip_untrusted_display, summarize,
};
pub use quote::{Block, split_quotes};
pub use sanitize::{SanitizedHtml, sanitize_html};
pub use text::{collapse_whitespace, html_to_text};
