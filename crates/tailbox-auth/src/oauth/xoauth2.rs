//! SASL XOAUTH2 (Google and Microsoft IMAP/SMTP).

use crate::Redacted;
use base64::Engine as _;
use tailbox_core::Secret;

/// The XOAUTH2 initial client response:
/// `user=<user>\x01auth=Bearer <token>\x01\x01`. IMAP libraries usually base64-encode
/// it themselves; use [`xoauth2_base64`] for raw `AUTHENTICATE XOAUTH2 <...>` commands.
///
/// ```
/// use tailbox_auth::xoauth2_string;
/// use tailbox_core::Secret;
/// let s = xoauth2_string("me@gmail.com", &Secret::new("ya29.t"));
/// assert_eq!(s.expose(), "user=me@gmail.com\x01auth=Bearer ya29.t\x01\x01");
/// assert_eq!(format!("{s:?}"), "<redacted>");
/// ```
pub fn xoauth2_string(user: &str, access_token: &Secret) -> Redacted<String> {
    Redacted::new(format!(
        "user={user}\x01auth=Bearer {}\x01\x01",
        access_token.expose()
    ))
}

/// [`xoauth2_string`], base64-encoded (standard alphabet, padded).
pub fn xoauth2_base64(user: &str, access_token: &Secret) -> Redacted<String> {
    Redacted::new(
        base64::engine::general_purpose::STANDARD
            .encode(xoauth2_string(user, access_token).expose()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_googles_documented_example() {
        // Example from Google's XOAUTH2 protocol documentation.
        let b64 = xoauth2_base64(
            "someuser@example.com",
            &Secret::new("ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg"),
        );
        assert_eq!(
            b64.expose(),
            "dXNlcj1zb21ldXNlckBleGFtcGxlLmNvbQFhdXRoPUJlYXJlciB5YTI5LnZGOWRmdDRxbVRjMk52YjNSbGNrQmhkSFJoZG1semRHRXVZMjl0Q2cBAQ=="
        );
        assert_eq!(b64.to_string(), "<redacted>");
    }
}
