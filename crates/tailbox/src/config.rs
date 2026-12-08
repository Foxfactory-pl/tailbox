//! `config.toml` for the live backend: the core [`Config`] plus what core has no field for yet.
//!
//! The file lives at `$XDG_CONFIG_HOME/tailbox/config.toml` and never holds secrets (those are
//! in the keyring). Besides the core sections (`accounts`, `features`, `ui`, `cache`, `oauth`,
//! `index`) it has a `[usernames]` table: core `Account` has no login name, so a login that
//! differs from the e-mail address is kept here, keyed by account id.
//!
//! File access goes through the small [`ConfigFile`] port: [`FsConfigFile`] in the app,
//! [`MemoryConfigFile`] in tests. [`ConfigStore`] keeps the parsed config in memory and writes
//! the whole file on every change.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::config::{Config, ConfigError};
use tailbox_core::{Account, AccountId};

/// The app's view of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppConfig {
    /// Everything `tailbox-core` models.
    pub core: Config,
    /// Login names that differ from the account's address, by account id.
    pub usernames: BTreeMap<String, String>,
}

/// The `[usernames]` table, parsed separately from the core model (which ignores it).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Extra {
    #[serde(default)]
    usernames: BTreeMap<String, String>,
}

impl AppConfig {
    /// Parse the file's text; missing sections take defaults.
    ///
    /// ```
    /// use tailbox::config::AppConfig;
    /// let c = AppConfig::from_toml("[usernames]\nwork = \"jdoe\"\n").unwrap();
    /// assert_eq!(c.usernames["work"], "jdoe");
    /// assert!(c.core.accounts.is_empty());
    /// ```
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let core = Config::from_toml(text)?;
        let extra: Extra = toml::from_str(text)?;
        Ok(Self {
            core,
            usernames: extra.usernames,
        })
    }

    /// Serialise to TOML text (the core sections, then `[usernames]` when not empty).
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        let mut text = self.core.to_toml()?;
        if !self.usernames.is_empty() {
            let extra = toml::to_string_pretty(&Extra {
                usernames: self.usernames.clone(),
            })?;
            if !text.is_empty() && !text.ends_with("\n\n") {
                text.push('\n');
            }
            text.push_str(&extra);
        }
        Ok(text)
    }

    /// The login name of an account, when it differs from the address.
    pub fn username(&self, id: &AccountId) -> Option<&str> {
        self.usernames.get(id.as_str()).map(String::as_str)
    }

    /// Whether an account with this id is configured.
    pub fn has_account(&self, id: &AccountId) -> bool {
        self.core.accounts.iter().any(|a| &a.id == id)
    }

    /// Add (or replace, by id) an account and remember its login name when it is not the
    /// address.
    pub fn upsert_account(&mut self, account: Account, username: &str) {
        let key = account.id.as_str().to_owned();
        if username.is_empty() || username.eq_ignore_ascii_case(&account.email) {
            self.usernames.remove(&key);
        } else {
            self.usernames.insert(key, username.to_owned());
        }
        match self.core.accounts.iter_mut().find(|a| a.id == account.id) {
            Some(slot) => *slot = account,
            None => self.core.accounts.push(account),
        }
    }
}

/// Where the config text is read from and written to.
pub trait ConfigFile: Send + Sync + std::fmt::Debug {
    /// The file's text, or `None` when there is no file yet.
    fn read(&self) -> io::Result<Option<String>>;
    /// Replace the file's text.
    fn write(&self, text: &str) -> io::Result<()>;
}

/// [`ConfigFile`] on disk. Writes go to a temporary file that is renamed over the old one, so
/// a crash never leaves half a config; the file is private to the user (mode `0600`).
#[derive(Debug, Clone)]
pub struct FsConfigFile {
    path: PathBuf,
}

impl FsConfigFile {
    /// The config file at `path` (its directory is created on the first write).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ConfigFile for FsConfigFile {
    fn read(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write(&self, text: &str) -> io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("toml.tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)
    }
}

/// In-memory [`ConfigFile`] for tests; clones share the text.
#[derive(Debug, Clone, Default)]
pub struct MemoryConfigFile {
    text: Arc<Mutex<Option<String>>>,
    fail_writes: Arc<Mutex<bool>>,
}

impl MemoryConfigFile {
    /// A file holding `text`.
    pub fn with_text(text: &str) -> Self {
        let f = Self::default();
        *f.text.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
        f
    }

    /// The current text (`None` until something was written).
    pub fn text(&self) -> Option<String> {
        self.text
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Make every later write fail (disk full, read-only home ...).
    pub fn fail_writes(&self) {
        *self
            .fail_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
    }
}

impl ConfigFile for MemoryConfigFile {
    fn read(&self) -> io::Result<Option<String>> {
        Ok(self.text())
    }

    fn write(&self, text: &str) -> io::Result<()> {
        if *self
            .fail_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return Err(io::Error::other("writes disabled"));
        }
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
        Ok(())
    }
}

/// The loaded config plus the file it came from. Every [`ConfigStore::update`] writes the
/// file at once; the in-memory copy changes only when the write succeeded.
#[derive(Debug)]
pub struct ConfigStore {
    file: Arc<dyn ConfigFile>,
    config: Mutex<AppConfig>,
}

impl ConfigStore {
    /// Read and parse the file (defaults when it does not exist).
    ///
    /// # Errors
    /// A message naming the problem when the file cannot be read or parsed. The file is
    /// never overwritten in that case.
    pub fn load(file: Arc<dyn ConfigFile>) -> Result<Self, String> {
        let text = file
            .read()
            .map_err(|e| format!("cannot read the configuration: {e}"))?;
        let config = match text {
            Some(t) => AppConfig::from_toml(&t).map_err(|e| e.to_string())?,
            None => AppConfig::default(),
        };
        let problems = config.core.validate();
        if !problems.is_empty() {
            return Err(format!("invalid config: {}", problems.join("; ")));
        }
        Ok(Self {
            file,
            config: Mutex::new(config),
        })
    }

    /// A copy of the current config.
    pub fn get(&self) -> AppConfig {
        self.lock().clone()
    }

    /// Change the config and write the file.
    ///
    /// # Errors
    /// A message when the file cannot be written; the in-memory config stays unchanged.
    pub fn update(&self, change: impl FnOnce(&mut AppConfig)) -> Result<(), String> {
        let mut guard = self.lock();
        let mut next = guard.clone();
        change(&mut next);
        let text = next.to_toml().map_err(|e| e.to_string())?;
        self.file
            .write(&text)
            .map_err(|e| format!("cannot write the configuration: {e}"))?;
        *guard = next;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AppConfig> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::{AuthKind, FeatureFlags, Security, ServerCfg};

    fn account(id: &str, email: &str) -> Account {
        let server = |host: &str, port| ServerCfg {
            host: host.into(),
            port,
            security: Security::Tls,
        };
        Account {
            id: AccountId::new(id),
            display_name: id.into(),
            email: email.into(),
            imap: server("imap.example.com", 993),
            smtp: server("smtp.example.com", 465),
            auth: AuthKind::Password,
            special_folders: vec![],
        }
    }

    #[test]
    fn round_trip_with_usernames() {
        let mut c = AppConfig::default();
        c.upsert_account(account("a", "a@example.com"), "a@example.com");
        c.upsert_account(account("b", "b@example.com"), "bee");
        c.core.features.star = true;
        let text = c.to_toml().unwrap();
        assert!(text.contains("[usernames]"), "{text}");
        let back = AppConfig::from_toml(&text).unwrap();
        assert_eq!(back, c);
        assert_eq!(back.username(&AccountId::new("b")), Some("bee"));
        assert_eq!(back.username(&AccountId::new("a")), None);
    }

    #[test]
    fn empty_config_has_no_usernames_table() {
        let text = AppConfig::default().to_toml().unwrap();
        assert!(!text.contains("usernames"));
        assert_eq!(AppConfig::from_toml("").unwrap(), AppConfig::default());
        // An empty core section still gets a separating newline.
        let mut c = AppConfig::default();
        c.usernames.insert("x".into(), "y".into());
        assert_eq!(AppConfig::from_toml(&c.to_toml().unwrap()).unwrap(), c);
    }

    #[test]
    fn upsert_replaces_and_forgets_usernames() {
        let mut c = AppConfig::default();
        c.upsert_account(account("a", "a@example.com"), "login");
        let mut renamed = account("a", "a@example.com");
        renamed.display_name = "Renamed".into();
        c.upsert_account(renamed, "A@Example.com");
        assert_eq!(c.core.accounts.len(), 1);
        assert_eq!(c.core.accounts[0].display_name, "Renamed");
        assert!(c.usernames.is_empty());
        assert!(c.has_account(&AccountId::new("a")));
        assert!(!c.has_account(&AccountId::new("b")));
        c.upsert_account(account("b", "b@example.com"), "");
        assert!(c.usernames.is_empty());
    }

    #[test]
    fn invalid_text_is_an_error() {
        assert!(AppConfig::from_toml("[usernames]\nx = 1\n").is_err());
        assert!(AppConfig::from_toml("= =").is_err());
    }

    #[test]
    fn store_loads_defaults_and_writes_on_update() {
        let file = MemoryConfigFile::default();
        let store = ConfigStore::load(Arc::new(file.clone())).unwrap();
        assert_eq!(store.get(), AppConfig::default());
        assert_eq!(file.text(), None);
        let flags = FeatureFlags {
            threading: true,
            ..FeatureFlags::default()
        };
        store.update(|c| c.core.features = flags).unwrap();
        let written = AppConfig::from_toml(&file.text().unwrap()).unwrap();
        assert_eq!(written.core.features, flags);
        assert_eq!(store.get().core.features, flags);
    }

    #[test]
    fn failed_write_keeps_the_old_config() {
        let file = MemoryConfigFile::with_text("[features]\nstar = true\n");
        let store = ConfigStore::load(Arc::new(file.clone())).unwrap();
        file.fail_writes();
        let err = store.update(|c| c.core.features.star = false).unwrap_err();
        assert!(err.contains("cannot write"), "{err}");
        assert!(store.get().core.features.star);
    }

    #[test]
    fn load_rejects_bad_files() {
        let bad = MemoryConfigFile::with_text("[ui]\ncolor_scheme = \"neon\"\n");
        assert!(ConfigStore::load(Arc::new(bad)).is_err());
        let mut c = AppConfig::default();
        c.core.accounts = vec![account("a", "a@x.org"), account("a", "a@x.org")];
        let dup = MemoryConfigFile::with_text(&c.to_toml().unwrap());
        let err = ConfigStore::load(Arc::new(dup)).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");
    }

    #[derive(Debug)]
    struct Unreadable;
    impl ConfigFile for Unreadable {
        fn read(&self) -> io::Result<Option<String>> {
            Err(io::Error::other("denied"))
        }
        fn write(&self, _: &str) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let err = ConfigStore::load(Arc::new(Unreadable)).unwrap_err();
        assert!(err.contains("denied"), "{err}");
        assert!(Unreadable.write("").is_ok());
    }

    #[test]
    fn fs_file_reads_writes_and_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let f = FsConfigFile::new(dir.path().join("sub/config.toml"));
        assert_eq!(f.read().unwrap(), None);
        f.write("a = 1\n").unwrap();
        f.write("b = 2\n").unwrap();
        assert_eq!(f.read().unwrap().as_deref(), Some("b = 2\n"));
        let mode = std::fs::metadata(f.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // A directory in place of the file cannot be read.
        let d = FsConfigFile::new(dir.path());
        assert!(d.read().is_err());
    }
}
