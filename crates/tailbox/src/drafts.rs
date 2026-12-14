//! Local copies of messages being written.
//!
//! The compose window autosaves every few seconds ([`ComposeEffect::SaveDraft`] with
//! [`DraftTarget::Local`]); the copy lives as an `.eml` file in `$XDG_DATA_HOME/tailbox/drafts`
//! so an unfinished message survives a crash. [`DraftStore`] writes the file through the
//! [`DraftFiles`] port (tests use an in-memory fake or a temp dir). [`apply_effect`] maps a
//! [`ComposeEffect`] to store calls and tells the caller which backend [`Effect`] to send (the
//! `APPEND` to the Drafts folder when the window is closed).

use crate::vm::compose::{ComposeEffect, DraftTarget};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use tailbox_core::{AccountId, Draft, Effect, Timestamp};
use tailbox_mime::build_draft_message;

/// Copies older than this are deleted at start-up of a compose window (30 days).
pub const MAX_AGE_MS: i64 = 30 * 24 * 3600 * 1000;

/// File access of the store: a flat directory of named files.
pub trait DraftFiles: Send + Sync {
    /// Create or replace `name`.
    ///
    /// # Errors
    /// Any IO failure.
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()>;
    /// Delete `name`; a missing file is not an error.
    ///
    /// # Errors
    /// Any IO failure other than "not found".
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Names and modification times (ms since the epoch) of all files.
    ///
    /// # Errors
    /// Any IO failure other than a missing directory (which lists as empty).
    fn list(&self) -> io::Result<Vec<(String, i64)>>;
}

/// [`DraftFiles`] on a real directory.
#[derive(Debug, Clone)]
pub struct FsDraftFiles {
    dir: PathBuf,
}

impl FsDraftFiles {
    /// Files under `dir` (created on the first write).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl DraftFiles for FsDraftFiles {
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // Drafts hold whole messages: private directory, private file, fsynced rename.
        crate::fsutil::create_private_dir(&self.dir)?;
        crate::fsutil::write_private_atomic(&self.dir, name, bytes)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        match std::fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn list(&self) -> io::Result<Vec<(String, i64)>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in rd {
            let entry = entry?;
            let ms = entry
                .metadata()?
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            out.push((entry.file_name().to_string_lossy().into_owned(), ms));
        }
        Ok(out)
    }
}

/// [`DraftFiles`] for when there is no private place to keep drafts (no data directory): every
/// write fails, so the failure is reported instead of writing into a shared location.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDraftFiles;

impl DraftFiles for NoDraftFiles {
    fn write(&self, _name: &str, _bytes: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no data directory for local drafts",
        ))
    }

    fn remove(&self, _name: &str) -> io::Result<()> {
        Ok(())
    }

    fn list(&self) -> io::Result<Vec<(String, i64)>> {
        Ok(Vec::new())
    }
}

/// Why a draft could not be stored.
#[derive(Debug, thiserror::Error)]
pub enum DraftError {
    /// The message could not be serialised (for example an invalid sender address).
    #[error("cannot build the draft: {0}")]
    Build(#[from] tailbox_mime::MimeError),
    /// The file could not be written.
    #[error("cannot write the draft: {0}")]
    Io(#[from] io::Error),
}

/// Stores one `.eml` file per compose window.
#[derive(Clone)]
pub struct DraftStore {
    files: Arc<dyn DraftFiles>,
}

impl std::fmt::Debug for DraftStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DraftStore").finish_non_exhaustive()
    }
}

impl DraftStore {
    /// A store over `files`.
    pub fn new(files: Arc<dyn DraftFiles>) -> Self {
        Self { files }
    }

    /// File name for a compose session key: letters, digits, `-` and `_` only.
    pub fn file_name(key: &str) -> String {
        let clean: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{clean}.eml")
    }

    /// Write (or replace) the copy of session `key`.
    ///
    /// # Errors
    /// [`DraftError`] when the draft cannot be serialised or written.
    pub fn save(&self, key: &str, draft: &Draft, now: Timestamp) -> Result<(), DraftError> {
        let domain = draft
            .from
            .email
            .rsplit_once('@')
            .map_or("localhost", |(_, d)| d);
        let raw = build_draft_message(draft, domain, now, &format!("local-{key}"))?;
        self.files.write(&Self::file_name(key), &raw)?;
        Ok(())
    }

    /// Delete the copy of session `key` (none is fine).
    ///
    /// # Errors
    /// An IO failure.
    pub fn discard(&self, key: &str) -> io::Result<()> {
        self.files.remove(&Self::file_name(key))
    }

    /// Delete copies not modified for `max_age_ms`. Returns how many were removed.
    ///
    /// # Errors
    /// An IO failure while listing.
    pub fn prune(&self, now: Timestamp, max_age_ms: i64) -> io::Result<usize> {
        let mut removed = 0;
        for (name, modified) in self.files.list()? {
            if std::path::Path::new(&name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("eml"))
                && now.as_millis() - modified > max_age_ms
                && self.files.remove(&name).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Carry out a [`ComposeEffect`] for session `key`. Returns the backend effect to forward, if
/// any: closing with [`DraftTarget::DraftsFolder`] saves the local copy too (so nothing is lost
/// while offline) and asks the backend to `APPEND` to the account's Drafts folder.
///
/// # Errors
/// [`DraftError`] when the local copy fails; the backend effect is then not produced.
pub fn apply_effect(
    store: &DraftStore,
    key: &str,
    effect: ComposeEffect,
    now: Timestamp,
) -> Result<Option<Effect>, DraftError> {
    match effect {
        ComposeEffect::DiscardLocalDraft => {
            store.discard(key)?;
            Ok(None)
        }
        ComposeEffect::SaveDraft {
            account,
            draft,
            target,
        } => {
            let local = store.save(key, &draft, now);
            match (target, account) {
                (DraftTarget::DraftsFolder, Some(account)) => {
                    // The server copy matters more than the local one.
                    Ok(Some(upload(account, draft)))
                }
                _ => local.map(|()| None),
            }
        }
    }
}

fn upload(account: AccountId, draft: Box<Draft>) -> Effect {
    Effect::SaveDraft { account, draft }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use tailbox_core::Address;

    #[derive(Default)]
    struct MemFiles(Mutex<BTreeMap<String, (Vec<u8>, i64)>>, Mutex<i64>);

    impl DraftFiles for MemFiles {
        fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
            let t = *self.1.lock().unwrap();
            self.0
                .lock()
                .unwrap()
                .insert(name.into(), (bytes.to_vec(), t));
            Ok(())
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            self.0.lock().unwrap().remove(name);
            Ok(())
        }
        fn list(&self) -> io::Result<Vec<(String, i64)>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(n, (_, t))| (n.clone(), *t))
                .collect())
        }
    }

    fn draft() -> Draft {
        Draft {
            from: Address::new("me@example.org"),
            subject: "Half".into(),
            body: "written".into(),
            ..Draft::default()
        }
    }

    fn now() -> Timestamp {
        Timestamp::from_secs(1_700_000_000)
    }

    fn store() -> (DraftStore, Arc<MemFiles>) {
        let files = Arc::new(MemFiles::default());
        (DraftStore::new(files.clone()), files)
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(DraftStore::file_name("d-1_x"), "d-1_x.eml");
        assert_eq!(DraftStore::file_name("../etc/passwd"), "___etc_passwd.eml");
    }

    #[test]
    fn save_writes_an_eml_and_replaces_it() {
        let (s, files) = store();
        s.save("k", &draft(), now()).unwrap();
        let text = String::from_utf8(files.0.lock().unwrap()["k.eml"].0.clone()).unwrap();
        assert!(text.contains("Subject: Half"), "{text}");
        let mut d = draft();
        d.subject = "Later".into();
        s.save("k", &d, now()).unwrap();
        assert_eq!(files.0.lock().unwrap().len(), 1);
        s.discard("k").unwrap();
        s.discard("k").unwrap();
        assert!(files.0.lock().unwrap().is_empty());
        assert!(format!("{s:?}").contains("DraftStore"));
    }

    #[test]
    fn bad_sender_is_a_build_error() {
        let (s, _) = store();
        let mut d = draft();
        d.from = Address::new("nonsense");
        let e = s.save("k", &d, now()).unwrap_err();
        assert!(matches!(e, DraftError::Build(_)));
        assert!(e.to_string().contains("cannot build"));
    }

    #[test]
    fn prune_removes_only_old_eml_files() {
        let (s, files) = store();
        *files.1.lock().unwrap() = now().as_millis() - 10_000;
        s.save("old", &draft(), now()).unwrap();
        *files.1.lock().unwrap() = now().as_millis();
        s.save("new", &draft(), now()).unwrap();
        files.write("notes.txt", b"x").unwrap();
        assert_eq!(s.prune(now(), 5_000).unwrap(), 1);
        let names: Vec<String> = files.0.lock().unwrap().keys().cloned().collect();
        assert_eq!(names, ["new.eml", "notes.txt"]);
    }

    #[test]
    fn local_autosave_stays_local() {
        let (s, files) = store();
        let e = ComposeEffect::SaveDraft {
            account: Some(AccountId::new("a")),
            draft: Box::new(draft()),
            target: DraftTarget::Local,
        };
        assert_eq!(apply_effect(&s, "k", e, now()).unwrap(), None);
        assert_eq!(files.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn closing_uploads_to_the_drafts_folder_and_keeps_the_local_copy() {
        let (s, files) = store();
        let e = ComposeEffect::SaveDraft {
            account: Some(AccountId::new("a")),
            draft: Box::new(draft()),
            target: DraftTarget::DraftsFolder,
        };
        let out = apply_effect(&s, "k", e, now()).unwrap();
        assert_eq!(
            out,
            Some(Effect::SaveDraft {
                account: AccountId::new("a"),
                draft: Box::new(draft())
            })
        );
        assert_eq!(files.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn closing_without_an_account_only_saves_locally() {
        let (s, _) = store();
        let e = ComposeEffect::SaveDraft {
            account: None,
            draft: Box::new(draft()),
            target: DraftTarget::DraftsFolder,
        };
        assert_eq!(apply_effect(&s, "k", e, now()).unwrap(), None);
    }

    #[test]
    fn discard_effect_removes_the_copy() {
        let (s, files) = store();
        s.save("k", &draft(), now()).unwrap();
        let out = apply_effect(&s, "k", ComposeEffect::DiscardLocalDraft, now()).unwrap();
        assert_eq!(out, None);
        assert!(files.0.lock().unwrap().is_empty());
    }

    #[test]
    fn local_failure_is_reported_for_autosave() {
        let (s, _) = store();
        let mut d = draft();
        d.from = Address::new("nonsense");
        let e = ComposeEffect::SaveDraft {
            account: None,
            draft: Box::new(d),
            target: DraftTarget::Local,
        };
        assert!(apply_effect(&s, "k", e, now()).is_err());
    }

    #[test]
    fn fs_files_round_trip_in_a_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let files = FsDraftFiles::new(dir.path().join("drafts"));
        assert!(files.list().unwrap().is_empty(), "missing dir lists empty");
        files.remove("nope.eml").unwrap();
        let s = DraftStore::new(Arc::new(files.clone()));
        s.save("k", &draft(), now()).unwrap();
        let listed = files.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "k.eml");
        assert_eq!(
            s.prune(Timestamp::from_millis(listed[0].1), 1000).unwrap(),
            0
        );
        let far = Timestamp::from_millis(listed[0].1 + MAX_AGE_MS + 1);
        assert_eq!(s.prune(far, MAX_AGE_MS).unwrap(), 1);
        assert!(files.list().unwrap().is_empty());
    }
}
