//! Error types of the store and their mapping into [`PortError`].

use tailbox_core::PortError;
use thiserror::Error;

/// Failure while opening a database or body cache, or while migrating its schema.
///
/// ```
/// use tailbox_core::PortError;
/// use tailbox_store::StoreError;
///
/// let e = StoreError::Io(std::io::Error::other("disk full"));
/// assert!(matches!(PortError::from(e), PortError::Storage(_)));
/// ```
#[derive(Debug, Error)]
pub enum StoreError {
    /// Creating a file or directory, or changing its permissions, failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite reported an error.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Applying the embedded migrations failed.
    #[error("migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),
}

impl From<StoreError> for PortError {
    fn from(e: StoreError) -> Self {
        Self::Storage(e.to_string())
    }
}

/// Map a SQLite error into the port error kind used by every storage call.
#[allow(clippy::needless_pass_by_value)] // shaped for `map_err(..)`
pub(crate) fn db_err(e: rusqlite::Error) -> PortError {
    PortError::Storage(e.to_string())
}

/// Map an I/O error into the port error kind used by every storage call.
#[allow(clippy::needless_pass_by_value)] // shaped for `map_err(..)`
pub(crate) fn io_err(e: std::io::Error) -> PortError {
    PortError::Storage(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_maps_to_storage() {
        let sqlite = StoreError::from(rusqlite::Error::InvalidQuery);
        let mig = StoreError::from(rusqlite_migration::Error::Hook("x".into()));
        let io = StoreError::from(std::io::Error::other("x"));
        for e in [sqlite, mig, io] {
            let msg = e.to_string();
            assert_eq!(PortError::from(e), PortError::Storage(msg));
        }
        assert!(matches!(
            db_err(rusqlite::Error::InvalidQuery),
            PortError::Storage(_)
        ));
        assert!(matches!(
            io_err(std::io::Error::other("y")),
            PortError::Storage(_)
        ));
    }
}
