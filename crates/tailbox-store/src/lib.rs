//! `tailbox-store`: scaffold stub (milestone M0). See `docs/ARCHITECTURE.md`.
#![deny(missing_docs)]

/// Name of this crate, used by the scaffold smoke test and diagnostics.
pub const CRATE_NAME: &str = "tailbox-store";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_matches_package() {
        assert_eq!(CRATE_NAME, env!("CARGO_PKG_NAME"));
    }
}
