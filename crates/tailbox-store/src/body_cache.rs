//! [`BodyCache`] in a directory: raw messages as files, indexed by a small SQLite file.
//!
//! Layout under the cache root (DESIGN.md §2.4, `$XDG_CACHE_HOME/tailbox/bodies/`):
//!
//! ```text
//! index.sqlite            entries(message id → file, size, last_use) + LRU clock
//! 3f/3fa2…c1.eml          one raw RFC 5322 message per file, mode 0600
//! ```
//!
//! - File names are the 64-bit FNV-1a hash of the [`MessageId`] (stable across Rust
//!   versions, unlike `DefaultHasher`), sharded by the first byte. The index maps each
//!   id to its file, so a hash collision gets a `-N` suffix instead of returning another
//!   message's body.
//! - The index lives next to the files (not in the main database), so wiping the cache
//!   directory also wipes its index and the two cannot disagree for long.
//! - Recency is a logical clock stored in the index (no wall time); `get` and `put`
//!   both count as a use. After a `put` the least recently used entries are evicted
//!   until the total size is at or below the cap. A message larger than the cap is not
//!   cached.
//! - Writes go to a temporary file that is renamed into place, so a crash never leaves
//!   a half-written body under the final name. An index entry whose file is missing or
//!   has the wrong size is dropped and reported as a miss.

use crate::db::{open_private_db, restrict_side_files};
use crate::error::{StoreError, db_err, io_err};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rusqlite_migration::{M, Migrations};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tailbox_core::{BodyCache, MessageId, PortResult};

/// Default size cap of the body cache: 500 MB (DESIGN.md §2.4).
pub const DEFAULT_BODY_CACHE_CAP: u64 = 500 * 1024 * 1024;

/// Orphan files younger than this are left alone by the open-time sweep.
const ORPHAN_MIN_AGE: Duration = Duration::from_secs(60);

/// File name of the index database inside the cache root.
const INDEX_FILE: &str = "index.sqlite";

const MIGRATION_LIST: &[M<'static>] = &[M::up(include_str!("../migrations/body_cache_0001.sql"))];
const MIGRATIONS: Migrations<'static> = Migrations::from_slice(MIGRATION_LIST);

/// Content-addressed, LRU-capped cache of raw messages in a directory.
///
/// ```
/// use tailbox_core::{AccountId, BodyCache, MessageId};
/// use tailbox_store::BodyCacheDir;
///
/// let dir = tempfile::tempdir()?;
/// let cache = BodyCacheDir::open_with_cap(dir.path(), 10)?;
/// let a = MessageId::new(AccountId::new("acc"), "INBOX", 1, 1);
/// let b = MessageId::new(AccountId::new("acc"), "INBOX", 1, 2);
/// cache.put(&a, b"123456")?;
/// cache.put(&b, b"7890")?;
/// assert_eq!(cache.size_bytes()?, 10);
/// cache.get(&a)?; // `a` is now the most recently used entry
/// cache.put(&MessageId::new(AccountId::new("acc"), "INBOX", 1, 3), b"xy")?;
/// assert_eq!(cache.get(&b)?, None); // evicted
/// assert_eq!(cache.get(&a)?.as_deref(), Some(&b"123456"[..]));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct BodyCacheDir {
    root: PathBuf,
    cap: u64,
    index: Mutex<Connection>,
}

impl BodyCacheDir {
    /// Open (or create) a cache in `dir` with the default 500 MB cap.
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        Self::open_with_cap(dir, DEFAULT_BODY_CACHE_CAP)
    }

    /// Open (or create) a cache in `dir` holding at most `cap_bytes` bytes of bodies.
    ///
    /// The directory is created with mode `0700` and the index file with `0600`. If the
    /// cap is smaller than what is already cached, entries are evicted right away.
    pub fn open_with_cap(dir: &Path, cap_bytes: u64) -> Result<Self, StoreError> {
        create_private_dir(dir)?;
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        let index_path = dir.join(INDEX_FILE);
        let mut conn = open_private_db(&index_path)?;
        MIGRATIONS.to_latest(&mut conn)?;
        restrict_side_files(&index_path);
        let cache = Self {
            root: dir.to_path_buf(),
            cap: cap_bytes,
            index: Mutex::new(conn),
        };
        // A crash between writing a body and committing its row leaves files nothing points
        // at; reclaim them (a failure here must not keep the app from starting).
        if let Err(e) = cache.sweep_orphans(ORPHAN_MIN_AGE) {
            tracing::warn!(error = %e, "body cache sweep failed");
        }
        cache
            .evict_now()
            .map_err(|e| StoreError::Io(std::io::Error::other(e)))?;
        Ok(cache)
    }

    /// Delete `*.tmp` files and body files that have no index row and are older than
    /// `min_age` (younger ones may belong to a write that is still in flight).
    fn sweep_orphans(&self, min_age: Duration) -> std::io::Result<()> {
        let known: HashSet<String> = {
            let conn = self.conn();
            let mut st = conn
                .prepare("SELECT file FROM entries")
                .map_err(std::io::Error::other)?;
            let rows = st
                .query_map([], |r| r.get(0))
                .map_err(std::io::Error::other)?;
            rows.collect::<Result<_, _>>()
                .map_err(std::io::Error::other)?
        };
        for shard in fs::read_dir(&self.root)? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path())? {
                let entry = entry?;
                let name = format!(
                    "{}/{}",
                    shard.file_name().to_string_lossy(),
                    entry.file_name().to_string_lossy()
                );
                let old_enough = entry
                    .metadata()?
                    .modified()
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age >= min_age);
                if old_enough
                    && !known.contains(&name)
                    && let Err(e) = remove_file_if_exists(&entry.path())
                {
                    tracing::warn!(file = %name, error = %e, "cannot remove orphan body file");
                }
            }
        }
        Ok(())
    }

    /// The configured size cap in bytes.
    ///
    /// ```
    /// let dir = tempfile::tempdir()?;
    /// let cache = tailbox_store::BodyCacheDir::open(dir.path())?;
    /// assert_eq!(cache.cap_bytes(), tailbox_store::DEFAULT_BODY_CACHE_CAP);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn cap_bytes(&self) -> u64 {
        self.cap
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn evict_now(&self) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        evict(&tx, &self.root, self.cap)?;
        tx.commit().map_err(db_err)
    }
}

/// 64-bit FNV-1a, continuing from `hash`.
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// FNV-1a offset basis.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// Stable hash of a message id (length-prefixed fields, so `("ab","c")` ≠ `("a","bc")`).
fn id_hash(id: &MessageId) -> u64 {
    let mut h = FNV_OFFSET;
    for field in [id.account.as_str(), id.mailbox.as_str()] {
        h = fnv1a(h, &(field.len() as u64).to_le_bytes());
        h = fnv1a(h, field.as_bytes());
    }
    h = fnv1a(h, &id.uidvalidity.to_le_bytes());
    fnv1a(h, &id.uid.to_le_bytes())
}

/// Relative file name for collision slot `n` of a hash.
fn file_name(hash: u64, n: u32) -> String {
    let shard = hash >> 56;
    if n == 0 {
        format!("{shard:02x}/{hash:016x}.eml")
    } else {
        format!("{shard:02x}/{hash:016x}-{n}.eml")
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Remove a file; a missing file is not an error.
fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Write `data` to `root/rel` atomically (temp file + rename), mode `0600`.
fn write_atomic(root: &Path, rel: &str, data: &[u8]) -> std::io::Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let tmp = path.with_extension("tmp");
    remove_file_if_exists(&tmp)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(data)?;
    drop(file);
    fs::rename(&tmp, &path)
}

/// Advance the logical LRU clock and return the new value.
fn tick(tx: &Transaction<'_>) -> rusqlite::Result<i64> {
    tx.query_row(
        "UPDATE counters SET value = value + 1 WHERE name = 'use_clock' RETURNING value",
        [],
        |r| r.get(0),
    )
}

/// `(file, size)` of a cached message.
fn lookup(tx: &Transaction<'_>, id: &MessageId) -> rusqlite::Result<Option<(String, u64)>> {
    tx.prepare_cached(
        "SELECT file, size FROM entries
         WHERE account = ?1 AND mailbox = ?2 AND uidvalidity = ?3 AND uid = ?4",
    )?
    .query_row(
        params![id.account.as_str(), id.mailbox, id.uidvalidity, id.uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// First collision slot whose file name no other entry uses.
fn free_name(tx: &Transaction<'_>, id: &MessageId) -> rusqlite::Result<String> {
    let hash = id_hash(id);
    let mut st = tx.prepare_cached("SELECT 1 FROM entries WHERE file = ?1")?;
    let mut n = 0;
    loop {
        let name = file_name(hash, n);
        if !st.exists([&name])? {
            return Ok(name);
        }
        n += 1;
    }
}

fn delete_entry(tx: &Transaction<'_>, file: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM entries WHERE file = ?1")?
        .execute([file])
        .map(drop)
}

/// Evict least recently used entries until the total size is at most `cap`.
fn evict(tx: &Transaction<'_>, root: &Path, cap: u64) -> PortResult<()> {
    let mut total: u64 = tx
        .query_row("SELECT coalesce(sum(size), 0) FROM entries", [], |r| {
            r.get(0)
        })
        .map_err(db_err)?;
    if total <= cap {
        return Ok(());
    }
    let victims: Vec<(String, u64)> = tx
        .prepare_cached("SELECT file, size FROM entries ORDER BY last_use")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .map_err(db_err)?;
    for (file, size) in victims {
        if total <= cap {
            break;
        }
        delete_entry(tx, &file).map_err(db_err)?;
        // A file that cannot be unlinked must not wedge the cache; the open-time sweep
        // reclaims it later.
        if let Err(e) = remove_file_if_exists(&root.join(&file)) {
            tracing::warn!(%file, error = %e, "cannot remove evicted body file");
        }
        total -= size;
    }
    Ok(())
}

/// A row of the `entries` table.
struct Entry<'a> {
    id: &'a MessageId,
    file: &'a str,
    size: u64,
    last_use: i64,
}

/// Insert or replace `entry`, evict above `cap` and commit.
fn record(tx: Transaction<'_>, entry: &Entry<'_>, root: &Path, cap: u64) -> PortResult<()> {
    let id = entry.id;
    tx.execute(
        "INSERT OR REPLACE INTO entries
         (account, mailbox, uidvalidity, uid, file, size, last_use)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id.account.as_str(),
            id.mailbox,
            id.uidvalidity,
            id.uid,
            entry.file,
            entry.size,
            entry.last_use
        ],
    )
    .map_err(db_err)?;
    evict(&tx, root, cap)?;
    tx.commit().map_err(db_err)
}

impl BodyCache for BodyCacheDir {
    fn get(&self, id: &MessageId) -> PortResult<Option<Vec<u8>>> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        let Some((file, size)) = lookup(&tx, id).map_err(db_err)? else {
            return Ok(None);
        };
        let path = self.root.join(&file);
        let found = match fs::read(&path) {
            Ok(bytes) if bytes.len() as u64 == size => {
                let now = tick(&tx).map_err(db_err)?;
                tx.execute(
                    "UPDATE entries SET last_use = ?1 WHERE file = ?2",
                    params![now, file],
                )
                .map_err(db_err)?;
                Some(bytes)
            }
            Ok(_) => {
                // Truncated or replaced behind our back: drop it.
                delete_entry(&tx, &file).map_err(db_err)?;
                remove_file_if_exists(&path).map_err(io_err)?;
                None
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                delete_entry(&tx, &file).map_err(db_err)?;
                None
            }
            Err(e) => return Err(io_err(e)),
        };
        tx.commit().map_err(db_err)?;
        Ok(found)
    }

    fn put(&self, id: &MessageId, raw: &[u8]) -> PortResult<()> {
        let size = raw.len() as u64;
        if size > self.cap {
            return self.remove(id);
        }
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        let now = tick(&tx).map_err(db_err)?;
        let (file, is_new) = match lookup(&tx, id).map_err(db_err)? {
            Some((file, _)) => (file, false),
            None => (free_name(&tx, id).map_err(db_err)?, true),
        };
        write_atomic(&self.root, &file, raw).map_err(io_err)?;
        let entry = Entry {
            id,
            file: &file,
            size,
            last_use: now,
        };
        let result = record(tx, &entry, &self.root, self.cap);
        if result.is_err() && is_new {
            // Nothing points at the new file: do not leave it behind.
            let _ = fs::remove_file(self.root.join(&file));
        }
        result
    }

    fn remove(&self, id: &MessageId) -> PortResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(db_err)?;
        if let Some((file, _)) = lookup(&tx, id).map_err(db_err)? {
            delete_entry(&tx, &file).map_err(db_err)?;
            remove_file_if_exists(&self.root.join(&file)).map_err(io_err)?;
        }
        tx.commit().map_err(db_err)
    }

    fn size_bytes(&self) -> PortResult<u64> {
        self.conn()
            .query_row("SELECT coalesce(sum(size), 0) FROM entries", [], |r| {
                r.get(0)
            })
            .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use tailbox_core::{AccountId, PortError};

    fn mid(uid: u32) -> MessageId {
        MessageId::new(AccountId::new("a"), "INBOX", 1, uid)
    }

    fn file_of(cache: &BodyCacheDir, id: &MessageId) -> PathBuf {
        let mut conn = cache.conn();
        let tx = conn.transaction().unwrap();
        cache.root.join(lookup(&tx, id).unwrap().unwrap().0)
    }

    #[test]
    fn fnv1a_matches_reference_vectors() {
        assert_eq!(fnv1a(FNV_OFFSET, b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(FNV_OFFSET, b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(FNV_OFFSET, b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn id_hash_is_stable_and_field_separated() {
        let a = MessageId::new(AccountId::new("ab"), "c", 1, 2);
        let b = MessageId::new(AccountId::new("a"), "bc", 1, 2);
        assert_ne!(id_hash(&a), id_hash(&b));
        assert_eq!(id_hash(&a), id_hash(&a.clone()));
        assert_eq!(
            file_name(0xab00_0000_0000_0001, 0),
            "ab/ab00000000000001.eml"
        );
        assert_eq!(
            file_name(0xab00_0000_0000_0001, 2),
            "ab/ab00000000000001-2.eml"
        );
    }

    #[test]
    fn put_get_remove_round_trip_with_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bodies");
        let cache = BodyCacheDir::open(&root).unwrap();
        assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(root.join(INDEX_FILE)).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(cache.get(&mid(1)).unwrap(), None);
        cache.put(&mid(1), b"Subject: hi\r\n\r\nbody").unwrap();
        let path = file_of(&cache, &mid(1));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            cache.get(&mid(1)).unwrap().unwrap(),
            b"Subject: hi\r\n\r\nbody"
        );
        assert_eq!(cache.size_bytes().unwrap(), 19);
        cache.put(&mid(1), b"shorter").unwrap();
        assert_eq!(cache.get(&mid(1)).unwrap().unwrap(), b"shorter");
        assert_eq!(cache.size_bytes().unwrap(), 7);
        assert!(!path.with_extension("tmp").exists());
        cache.remove(&mid(1)).unwrap();
        cache.remove(&mid(1)).unwrap();
        assert_eq!(cache.get(&mid(1)).unwrap(), None);
        assert!(!path.exists());
        assert_eq!(cache.size_bytes().unwrap(), 0);
    }

    #[test]
    fn lru_eviction_respects_cap_and_recency() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open_with_cap(dir.path(), 10).unwrap();
        cache.put(&mid(1), b"aaaa").unwrap();
        cache.put(&mid(2), b"bbbb").unwrap();
        assert!(cache.get(&mid(1)).unwrap().is_some()); // 2 is now the oldest
        cache.put(&mid(3), b"cccc").unwrap();
        assert_eq!(cache.get(&mid(2)).unwrap(), None);
        assert!(cache.get(&mid(1)).unwrap().is_some());
        assert!(cache.get(&mid(3)).unwrap().is_some());
        assert_eq!(cache.size_bytes().unwrap(), 8);
        cache.put(&mid(4), b"0123456789").unwrap(); // exactly the cap: evicts the rest
        assert_eq!(cache.size_bytes().unwrap(), 10);
        assert!(cache.get(&mid(4)).unwrap().is_some());
    }

    #[test]
    fn oversized_bodies_are_not_cached_and_drop_an_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open_with_cap(dir.path(), 4).unwrap();
        cache.put(&mid(1), b"ab").unwrap();
        cache.put(&mid(1), b"too large").unwrap();
        assert_eq!(cache.get(&mid(1)).unwrap(), None);
        assert_eq!(cache.size_bytes().unwrap(), 0);
    }

    #[test]
    fn index_survives_reopen_and_a_smaller_cap_evicts() {
        let dir = tempfile::tempdir().unwrap();
        {
            let cache = BodyCacheDir::open(dir.path()).unwrap();
            cache.put(&mid(1), b"first").unwrap();
            cache.put(&mid(2), b"second").unwrap();
            cache.get(&mid(1)).unwrap();
        }
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        assert_eq!(cache.size_bytes().unwrap(), 11);
        assert_eq!(cache.get(&mid(2)).unwrap().unwrap(), b"second");
        drop(cache);
        let small = BodyCacheDir::open_with_cap(dir.path(), 6).unwrap();
        assert_eq!(small.cap_bytes(), 6);
        assert_eq!(
            small.get(&mid(1)).unwrap(),
            None,
            "least recently used went first"
        );
        assert_eq!(small.get(&mid(2)).unwrap().unwrap(), b"second");
    }

    #[test]
    fn missing_or_truncated_files_are_misses() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        cache.put(&mid(1), b"one").unwrap();
        cache.put(&mid(2), b"two").unwrap();
        fs::remove_file(file_of(&cache, &mid(1))).unwrap();
        fs::write(file_of(&cache, &mid(2)), b"2").unwrap();
        assert_eq!(cache.get(&mid(1)).unwrap(), None);
        assert_eq!(cache.get(&mid(2)).unwrap(), None);
        assert_eq!(cache.size_bytes().unwrap(), 0, "stale entries dropped");
        cache.put(&mid(3), b"three").unwrap();
        fs::remove_file(file_of(&cache, &mid(3))).unwrap();
        cache.remove(&mid(3)).unwrap();
        assert_eq!(cache.size_bytes().unwrap(), 0);
    }

    #[test]
    fn hash_collisions_never_return_another_body() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        // Pretend another message already owns the file name `mid(1)` hashes to.
        let taken = file_name(id_hash(&mid(1)), 0);
        cache
            .conn()
            .execute(
                "INSERT INTO entries VALUES ('other', 'X', 1, 1, ?1, 5, 0)",
                params![taken],
            )
            .unwrap();
        write_atomic(&cache.root, &taken, b"other").unwrap();
        cache.put(&mid(1), b"mine").unwrap();
        assert_eq!(
            file_of(&cache, &mid(1)),
            cache.root.join(file_name(id_hash(&mid(1)), 1))
        );
        assert_eq!(cache.get(&mid(1)).unwrap().unwrap(), b"mine");
        let other = MessageId::new(AccountId::new("other"), "X", 1, 1);
        assert_eq!(cache.get(&other).unwrap().unwrap(), b"other");
    }

    #[test]
    fn sweep_removes_orphans_and_temp_files_but_keeps_entries() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        cache.put(&mid(1), b"kept").unwrap();
        let kept = file_of(&cache, &mid(1));
        let shard = cache.root.join("ab");
        create_private_dir(&shard).unwrap();
        let (orphan, tmp) = (shard.join("orphan.eml"), shard.join("x.tmp"));
        fs::write(&orphan, b"nobody points here").unwrap();
        fs::write(&tmp, b"half").unwrap();
        // Fresh files may be an in-flight write: left alone with a grace period.
        cache.sweep_orphans(Duration::from_secs(3600)).unwrap();
        assert!(orphan.exists() && tmp.exists());
        cache.sweep_orphans(Duration::ZERO).unwrap();
        assert!(!orphan.exists() && !tmp.exists());
        assert!(kept.exists());
        assert_eq!(cache.get(&mid(1)).unwrap().unwrap(), b"kept");
    }

    #[test]
    fn stale_temp_files_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        let rel = file_name(id_hash(&mid(1)), 0);
        let tmp = cache.root.join(&rel).with_extension("tmp");
        create_private_dir(tmp.parent().unwrap()).unwrap();
        fs::write(&tmp, b"half written").unwrap();
        cache.put(&mid(1), b"whole").unwrap();
        assert_eq!(cache.get(&mid(1)).unwrap().unwrap(), b"whole");
        assert!(!tmp.exists());
    }

    #[test]
    fn open_fails_in_read_only_parent() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o500)).unwrap();
        let err = BodyCacheDir::open(&dir.path().join("bodies")).unwrap_err();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(err, StoreError::Io(_)), "{err}");
    }

    #[test]
    fn open_fails_on_corrupt_index() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(INDEX_FILE), vec![0x5a; 8192]).unwrap();
        assert!(matches!(
            BodyCacheDir::open(dir.path()),
            Err(StoreError::Sqlite(_))
        ));
    }

    #[test]
    fn open_fails_when_the_index_is_newer_than_the_code() {
        let dir = tempfile::tempdir().unwrap();
        drop(BodyCacheDir::open(dir.path()).unwrap());
        let conn = Connection::open(dir.path().join(INDEX_FILE)).unwrap();
        conn.execute_batch("PRAGMA user_version = 99").unwrap();
        drop(conn);
        assert!(matches!(
            BodyCacheDir::open(dir.path()),
            Err(StoreError::Migration(_))
        ));
    }

    #[test]
    fn eviction_failure_at_open_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        drop(BodyCacheDir::open(dir.path()).unwrap());
        let conn = Connection::open(dir.path().join(INDEX_FILE)).unwrap();
        conn.execute_batch("DROP TABLE entries;").unwrap();
        drop(conn);
        assert!(matches!(
            BodyCacheDir::open_with_cap(dir.path(), 1),
            Err(StoreError::Io(_))
        ));
    }

    #[test]
    fn file_system_errors_are_storage_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open_with_cap(dir.path(), 8).unwrap();
        cache.put(&mid(1), b"one").unwrap();
        // Replace the body file by a non-empty directory: reading and removing fail.
        let path = file_of(&cache, &mid(1));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("x"), b"").unwrap();
        assert!(matches!(cache.get(&mid(1)), Err(PortError::Storage(_))));
        assert!(matches!(cache.remove(&mid(1)), Err(PortError::Storage(_))));
        // Eviction cannot unlink it either; that is logged and does not fail the put (the
        // open-time sweep reclaims such files later).
        cache.put(&mid(2), b"12345678").unwrap();
        assert_eq!(cache.get(&mid(2)).unwrap().unwrap(), b"12345678");
        // Writing into a read-only shard fails.
        let shard = cache
            .root
            .join(file_name(id_hash(&mid(3)), 0))
            .parent()
            .unwrap()
            .to_path_buf();
        create_private_dir(&shard).unwrap();
        fs::set_permissions(&shard, Permissions::from_mode(0o500)).unwrap();
        let res = cache.put(&mid(3), b"x");
        fs::set_permissions(&shard, Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(res, Err(PortError::Storage(_))));
    }

    #[test]
    fn truncated_file_that_cannot_be_removed_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        cache.put(&mid(1), b"one").unwrap();
        let path = file_of(&cache, &mid(1));
        fs::write(&path, b"1").unwrap();
        let shard = path.parent().unwrap().to_path_buf();
        fs::set_permissions(&shard, Permissions::from_mode(0o500)).unwrap();
        let res = cache.get(&mid(1));
        fs::set_permissions(&shard, Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(res, Err(PortError::Storage(_))));
    }

    #[test]
    fn index_failures_are_storage_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open(dir.path()).unwrap();
        cache.put(&mid(1), b"one").unwrap();
        cache.conn().execute_batch("DROP TABLE counters;").unwrap();
        assert!(
            matches!(cache.get(&mid(1)), Err(PortError::Storage(_))),
            "tick fails"
        );
        assert!(matches!(
            cache.put(&mid(2), b"x"),
            Err(PortError::Storage(_))
        ));
        cache.conn().execute_batch("DROP TABLE entries;").unwrap();
        assert!(matches!(cache.get(&mid(1)), Err(PortError::Storage(_))));
        assert!(matches!(cache.remove(&mid(1)), Err(PortError::Storage(_))));
        assert!(matches!(cache.size_bytes(), Err(PortError::Storage(_))));
    }

    #[test]
    fn index_write_failures_are_storage_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BodyCacheDir::open_with_cap(dir.path(), 4).unwrap();
        cache.put(&mid(1), b"one").unwrap();
        cache.put(&mid(2), b"tw").unwrap(); // evicts 1
        cache
            .conn()
            .execute_batch(
                "CREATE TRIGGER no_del BEFORE DELETE ON entries BEGIN SELECT RAISE(ABORT, 'no'); END;
                 CREATE TRIGGER no_upd BEFORE UPDATE ON entries BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )
            .unwrap();
        assert!(cache.get(&mid(2)).is_err(), "touch rejected");
        assert!(cache.remove(&mid(2)).is_err(), "delete rejected");
        assert!(
            cache.put(&mid(3), b"abc").is_err(),
            "eviction delete rejected"
        );
        let orphan = cache.root.join(file_name(id_hash(&mid(3)), 0));
        assert!(!orphan.exists(), "new file removed after the failed put");
        fs::remove_file(file_of(&cache, &mid(2))).unwrap();
        assert!(cache.get(&mid(2)).is_err(), "stale delete rejected");
        cache
            .conn()
            .execute_batch(
                "CREATE TRIGGER no_ins BEFORE INSERT ON entries BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )
            .unwrap();
        assert!(cache.put(&mid(9), b"z").is_err(), "insert rejected");
    }
}
