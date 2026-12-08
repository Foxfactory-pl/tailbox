//! Filesystem locations as plain values. Only [`Paths::from_xdg`] reads the environment.
use std::path::{Path, PathBuf};

use directories::BaseDirs;

/// Directory name used under each XDG base directory.
const APP_DIR: &str = "tailbox";

/// Where Tailbox keeps its configuration, data and cache.
///
/// ```
/// use std::path::Path;
/// use tailbox_core::paths::Paths;
/// let p = Paths::under(Path::new("/tmp/x"));
/// assert_eq!(p.config_file(), Path::new("/tmp/x/config/config.toml"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Directory holding `config.toml`.
    pub config_dir: PathBuf,
    /// Directory holding the database.
    pub data_dir: PathBuf,
    /// Directory holding disposable caches.
    pub cache_dir: PathBuf,
}

impl Paths {
    /// Build from explicit directories.
    pub fn new(
        config_dir: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        cache_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config_dir: config_dir.into(),
            data_dir: data_dir.into(),
            cache_dir: cache_dir.into(),
        }
    }

    /// `root/config`, `root/data`, `root/cache`; meant for tests.
    pub fn under(root: &Path) -> Self {
        Self::new(root.join("config"), root.join("data"), root.join("cache"))
    }

    /// XDG locations: `$XDG_CONFIG_HOME/tailbox`, `$XDG_DATA_HOME/tailbox`,
    /// `$XDG_CACHE_HOME/tailbox` (with the usual `~/.config` etc. fallbacks).
    ///
    /// Returns `None` when no home directory can be determined.
    pub fn from_xdg() -> Option<Self> {
        let base = BaseDirs::new()?;
        Some(Self::new(
            base.config_dir().join(APP_DIR),
            base.data_dir().join(APP_DIR),
            base.cache_dir().join(APP_DIR),
        ))
    }

    /// `config_dir/config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// `data_dir/tailbox.db`.
    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("tailbox.db")
    }

    /// `cache_dir/bodies`.
    pub fn bodies_dir(&self) -> PathBuf {
        self.cache_dir.join("bodies")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_and_accessors() {
        let p = Paths::under(Path::new("/r"));
        assert_eq!(p.config_dir, Path::new("/r/config"));
        assert_eq!(p.data_dir, Path::new("/r/data"));
        assert_eq!(p.cache_dir, Path::new("/r/cache"));
        assert_eq!(p.config_file(), Path::new("/r/config/config.toml"));
        assert_eq!(p.database_file(), Path::new("/r/data/tailbox.db"));
        assert_eq!(p.bodies_dir(), Path::new("/r/cache/bodies"));
        assert_eq!(p.clone(), p);
    }

    #[test]
    fn new_keeps_dirs() {
        let p = Paths::new("a", "b", "c");
        assert_eq!(p.config_dir, Path::new("a"));
        assert_eq!(p.data_dir, Path::new("b"));
        assert_eq!(p.cache_dir, Path::new("c"));
    }

    #[test]
    fn from_xdg_uses_tailbox_dirs() {
        // Depends on the environment having a home directory; skip silently otherwise.
        if let Some(p) = Paths::from_xdg() {
            for d in [&p.config_dir, &p.data_dir, &p.cache_dir] {
                assert_eq!(d.file_name().and_then(|n| n.to_str()), Some("tailbox"));
            }
        }
    }
}
