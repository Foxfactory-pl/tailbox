//! Account colors and avatar initials.

/// Number of account colors; the CSS defines `.account-color-0` … `.account-color-7`.
pub const ACCOUNT_COLORS: usize = 8;

/// Color slot of the account at `index` in the account list. Stable while accounts keep order.
///
/// ```
/// use tailbox::vm::{account_color_index, ACCOUNT_COLORS};
/// assert_eq!(account_color_index(1), 1);
/// assert_eq!(account_color_index(ACCOUNT_COLORS + 2), 2);
/// ```
pub const fn account_color_index(index: usize) -> usize {
    index % ACCOUNT_COLORS
}

/// Up to two uppercase letters for an avatar: first letters of the first two words, or the first
/// two letters of a single word. Empty input gives `?`.
///
/// ```
/// use tailbox::vm::initials;
/// assert_eq!(initials("Maya Okafor"), "MO");
/// assert_eq!(initials("work"), "WO");
/// assert_eq!(initials("  "), "?");
/// ```
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let out: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).flat_map(char::to_uppercase).collect(),
        [a, b, ..] => a
            .chars()
            .take(1)
            .chain(b.chars().take(1))
            .flat_map(char::to_uppercase)
            .collect(),
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_wraps() {
        assert_eq!(account_color_index(0), 0);
        assert_eq!(account_color_index(8), 0);
        assert_eq!(account_color_index(9), 1);
    }

    #[test]
    fn initials_cases() {
        assert_eq!(initials("ann lee"), "AL");
        assert_eq!(initials("Łukasz"), "ŁU");
        assert_eq!(initials("A"), "A");
        assert_eq!(initials("a b c"), "AB");
        assert_eq!(initials(""), "?");
    }
}
