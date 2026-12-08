//! `--ephemeral`: a real session (real accounts, real network) that leaves nothing behind.
//!
//! Config, database, cache and drafts live in a private temporary directory that is removed
//! when the app quits, and passwords and tokens are kept in memory instead of the keyring.
//! A killed process (`SIGKILL`, a crash) cannot remove the directory; it is left in the
//! system temp directory, named `tailbox-ephemeral-*`, until the next reboot or cleanup.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use tailbox_core::PortResult;
use tailbox_core::paths::Paths;
use tailbox_core::ports::{Secret, SecretKey, SecretStore};

/// A temporary data root; removed (recursively) on drop.
#[derive(Debug)]
pub struct EphemeralRoot {
    dir: tempfile::TempDir,
}

impl EphemeralRoot {
    /// Create a new private (`0700`) directory in the system temp directory.
    ///
    /// ```
    /// let root = tailbox::ephemeral::EphemeralRoot::create().unwrap();
    /// let dir = root.path();
    /// assert!(dir.is_dir());
    /// drop(root);
    /// assert!(!dir.exists());
    /// ```
    ///
    /// # Errors
    /// When the directory cannot be created.
    pub fn create() -> io::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("tailbox-ephemeral-")
            .tempdir()?;
        Ok(Self { dir })
    }

    /// The directory itself.
    pub fn path(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    /// Config, data and cache directories under the root.
    pub fn paths(&self) -> Paths {
        Paths::under(self.dir.path())
    }

    /// Where the compose dialog keeps drafts.
    pub fn drafts_dir(&self) -> PathBuf {
        self.dir.path().join("drafts")
    }
}

/// A [`SecretStore`] that forgets everything when the process ends.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    secrets: Mutex<HashMap<SecretKey, Secret>>,
}

impl MemorySecretStore {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<SecretKey, Secret>> {
        self.secrets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>> {
        Ok(self.map().get(key).cloned())
    }

    async fn set(&self, key: &SecretKey, value: Secret) -> PortResult<()> {
        self.map().insert(key.clone(), value);
        Ok(())
    }

    async fn delete(&self, key: &SecretKey) -> PortResult<()> {
        self.map().remove(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::AccountId;
    use tailbox_core::ports::SecretKind;

    fn key(kind: SecretKind) -> SecretKey {
        SecretKey {
            account: AccountId::new("a@example.com"),
            kind,
        }
    }

    #[tokio::test]
    async fn memory_store_round_trips_and_deletes() {
        let s = MemorySecretStore::default();
        assert!(s.get(&key(SecretKind::Password)).await.unwrap().is_none());
        s.set(&key(SecretKind::Password), Secret::new("pw"))
            .await
            .unwrap();
        s.set(&key(SecretKind::RefreshToken), Secret::new("rt"))
            .await
            .unwrap();
        let got = s.get(&key(SecretKind::Password)).await.unwrap().unwrap();
        assert_eq!(got.expose(), "pw");
        s.delete(&key(SecretKind::Password)).await.unwrap();
        s.delete(&key(SecretKind::Password)).await.unwrap(); // absent: no error
        assert!(s.get(&key(SecretKind::Password)).await.unwrap().is_none());
        assert!(
            s.get(&key(SecretKind::RefreshToken))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn root_lays_out_dirs_and_is_removed_on_drop() {
        let root = EphemeralRoot::create().unwrap();
        let dir = root.path();
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("tailbox-ephemeral-")
        );
        let p = root.paths();
        assert!(p.config_dir.starts_with(&dir) && p.data_dir.starts_with(&dir));
        assert!(root.drafts_dir().starts_with(&dir));
        std::fs::create_dir_all(&p.data_dir).unwrap();
        std::fs::write(p.data_dir.join("tailbox.db"), b"x").unwrap();
        drop(root);
        assert!(!dir.exists());
    }
}
