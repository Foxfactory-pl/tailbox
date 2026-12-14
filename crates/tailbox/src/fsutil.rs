//! Private, crash-safe file writes shared by the config and the local drafts.

use std::fs::{DirBuilder, File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::Path;

/// Create `dir` (and parents) with mode `0700`; an existing `dir` is tightened to `0700`.
///
/// # Errors
/// Any IO failure, including a directory owned by somebody else.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, Permissions::from_mode(0o700))
}

/// Atomically replace `dir/name` with `bytes`, readable by the owner only.
///
/// The data goes to a freshly created, randomly named `0600` file in `dir` (never an existing
/// path or symlink), is fsynced, renamed over the target, and the directory is fsynced, so a
/// power loss leaves either the old or the new content.
///
/// # Errors
/// Any IO failure; the target is then unchanged.
pub fn write_private_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(name)).map_err(|e| e.error)?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_private_files_in_a_private_dir() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("a/drafts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);

        write_private_atomic(&dir, "x.eml", b"one").unwrap();
        write_private_atomic(&dir, "x.eml", b"two").unwrap();
        assert_eq!(std::fs::read(dir.join("x.eml")).unwrap(), b"two");
        assert_eq!(mode(&dir.join("x.eml")), 0o600);
        // No temp files are left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn does_not_write_through_a_planted_symlink() {
        let root = tempfile::tempdir().unwrap();
        let victim = root.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, root.path().join("x.eml")).unwrap();
        write_private_atomic(root.path(), "x.eml", b"draft").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(root.path().join("x.eml")).unwrap(), b"draft");
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }
}
