//! [`Redacted`]: a wrapper that keeps secret values out of `Debug`, `Display` and
//! therefore out of `tracing` fields and panic messages (DESIGN.md §6, ADR 0013).

use std::fmt;

/// Wraps a secret value. `Debug` and `Display` print `<redacted>`, never the value.
///
/// Use it for anything that must not reach logs: passwords, access and refresh tokens,
/// authorization codes, PKCE verifiers, XOAUTH2 strings. Read the value only at the point
/// where it is handed to a protocol or the keyring, with [`Redacted::expose`].
///
/// ```
/// use tailbox_auth::Redacted;
/// let token = Redacted::new(String::from("ya29.secret"));
/// assert_eq!(format!("{token:?}"), "<redacted>");
/// assert_eq!(token.to_string(), "<redacted>");
/// assert_eq!(token.expose(), "ya29.secret");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    /// Wrap a value.
    pub const fn new(value: T) -> Self {
        Self(value)
    }
    /// Borrow the secret value.
    pub const fn expose(&self) -> &T {
        &self.0
    }
    /// Unwrap the secret value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Redacted<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[cfg(test)]
mod tests {
    use super::Redacted;

    #[test]
    fn never_prints_the_value() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Holder {
            pw: Redacted<String>,
        }
        let r = Redacted::from("hunter2".to_string());
        assert_eq!(format!("{r:?}"), "<redacted>");
        assert_eq!(format!("{r:#?}"), "<redacted>");
        assert_eq!(format!("{r}"), "<redacted>");
        let h = Holder { pw: r.clone() };
        assert!(!format!("{h:?}").contains("hunter2"));
        assert_eq!(r.expose(), "hunter2");
        assert_eq!(r.into_inner(), "hunter2");
        assert_eq!(Redacted::<u8>::default(), Redacted::new(0));
    }
}
