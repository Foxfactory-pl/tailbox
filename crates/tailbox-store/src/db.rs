//! Opening the database: private file creation, pragmas and embedded migrations.

use crate::error::StoreError;
use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};
use std::fs::{self, OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Embedded schema migrations of the main database, applied in order.
const MIGRATION_LIST: &[M<'static>] = &[
    M::up(include_str!("../migrations/0001_schema.sql")),
    M::up(include_str!("../migrations/0002_search.sql")),
    M::up(include_str!("../migrations/0003_outbox.sql")),
];

/// Migrations of the main database.
pub(crate) const MIGRATIONS: Migrations<'static> = Migrations::from_slice(MIGRATION_LIST);

/// How long a writer waits for a lock held by another connection.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The Tailbox database: header cache, sync state, operation queue and search index.
///
/// One `Store` wraps a single SQLite connection behind a mutex, so it is `Send + Sync`
/// and can be shared as `Arc<dyn MailRepository>` and `Arc<dyn SearchIndex>`. Calls
/// block; async callers wrap them in `spawn_blocking`.
///
/// ```
/// use tailbox_store::Store;
///
/// let dir = tempfile::tempdir()?;
/// let store = Store::open(&dir.path().join("tailbox.db"))?;
/// drop(store);
/// let _again = Store::open(&dir.path().join("tailbox.db"))?; // migrations are idempotent
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    /// Open (or create) the database file at `path` and migrate it to the latest schema.
    ///
    /// The file is created with `0600` permissions before SQLite writes anything; the
    /// `-wal` / `-shm` side files are restricted too (best effort). The connection runs
    /// in WAL mode with `synchronous=NORMAL`, foreign keys on and a 5 s busy timeout.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let mut conn = open_private_db(path)?;
        MIGRATIONS.to_latest(&mut conn)?;
        restrict_side_files(path);
        Ok(Self::from_connection(conn))
    }

    /// A fresh, migrated in-memory database (tests and previews).
    ///
    /// ```
    /// use tailbox_core::MailRepository;
    /// let store = tailbox_store::Store::open_in_memory()?;
    /// assert_eq!(store.pending_ops()?.len(), 0);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        configure(&conn, false)?;
        MIGRATIONS.to_latest(&mut conn)?;
        Ok(Self::from_connection(conn))
    }

    fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
        }
    }

    /// Lock the connection. A panic in another thread cannot leave a transaction
    /// half-applied (it rolls back on drop), so a poisoned lock is simply recovered.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Create `path` (if needed) with mode `0600`, then open it with SQLite and apply the
/// connection pragmas.
pub(crate) fn open_private_db(path: &Path) -> Result<Connection, StoreError> {
    create_private_file(path)?;
    let conn = Connection::open(path)?;
    configure(&conn, true)?;
    Ok(conn)
}

/// Create the file if it does not exist and force its mode to `0600`.
fn create_private_file(path: &Path) -> std::io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))
}

/// Restrict the WAL side files to `0600` when they exist. SQLite already copies the
/// database file's mode to them; this is a second line of defence.
pub(crate) fn restrict_side_files(path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = PathBuf::from(path.as_os_str());
        side.as_mut_os_string().push(suffix);
        let _ = fs::set_permissions(&side, Permissions::from_mode(0o600));
    }
}

/// Connection pragmas. WAL only applies to file databases.
fn configure(conn: &Connection, file: bool) -> rusqlite::Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    if file {
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -32000;",
    )
}

#[cfg(test)]
impl Store {
    /// Run raw SQL against the connection (tests provoke errors this way).
    pub(crate) fn exec(&self, sql: &str) {
        self.conn().execute_batch(sql).expect("test SQL");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use tailbox_core::MailRepository;

    #[test]
    fn migrations_validate() {
        MIGRATIONS.validate().expect("valid migrations");
    }

    #[test]
    fn each_migration_applies_to_an_empty_database() {
        for version in 1..=MIGRATION_LIST.len() {
            let mut conn = Connection::open_in_memory().unwrap();
            MIGRATIONS.to_version(&mut conn, version).unwrap();
            let v: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(v, i64::try_from(version).unwrap());
        }
    }

    #[test]
    fn bundled_sqlite_supports_contentless_delete() {
        // contentless_delete needs SQLite >= 3.43 (ADR 0008, risk R7).
        assert!(
            rusqlite::version_number() >= 3_043_000,
            "{}",
            rusqlite::version()
        );
    }

    #[test]
    fn open_creates_private_files_in_wal_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let store = Store::open(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let mode: String = store
            .conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let fk: i64 = store
            .conn()
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        let sync: i64 = store
            .conn()
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sync, 1, "NORMAL");
        let wal = dir.path().join("t.db-wal");
        assert_eq!(fs::metadata(&wal).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn open_tightens_permissions_of_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        Store::open(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn data_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let first = Store::open(&path).unwrap().next_op_id().unwrap();
        let second = Store::open(&path).unwrap().next_op_id().unwrap();
        assert!(second > first);
    }

    #[test]
    fn open_fails_in_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let err = Store::open(&dir.path().join("missing/t.db")).unwrap_err();
        assert!(matches!(err, StoreError::Io(_)), "{err}");
    }

    #[test]
    fn open_fails_on_a_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        fs::write(&path, vec![0x5a; 8192]).unwrap();
        let err = Store::open(&path).unwrap_err();
        assert!(matches!(err, StoreError::Sqlite(_)), "{err}");
    }

    #[test]
    fn open_fails_when_database_is_newer_than_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        drop(Store::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version = 999").unwrap();
        drop(conn);
        let err = Store::open(&path).unwrap_err();
        assert!(matches!(err, StoreError::Migration(_)), "{err}");
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let s2 = store.clone();
        let _ = std::thread::spawn(move || {
            let _guard = s2.conn();
            panic!("poison");
        })
        .join();
        assert_eq!(store.pending_ops().unwrap().len(), 0);
    }
}
