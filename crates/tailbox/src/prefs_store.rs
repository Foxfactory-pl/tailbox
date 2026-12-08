//! Where the preferences dialog reads and writes the settings that are not feature flags
//! (appearance and cache limits). Feature flags go through `Action::SetFeatures` instead.

use crate::config::ConfigStore;
use std::sync::{Mutex, PoisonError};
use tailbox_core::config::{CacheConfig, UiConfig};

/// Storage of the non-flag preferences.
pub trait PrefsStore: Send + Sync + std::fmt::Debug {
    /// The saved values.
    fn load(&self) -> (UiConfig, CacheConfig);
    /// Replace the saved values.
    ///
    /// # Errors
    /// A message when they could not be saved.
    fn save(&self, ui: &UiConfig, cache: &CacheConfig) -> Result<(), String>;
}

impl PrefsStore for ConfigStore {
    fn load(&self) -> (UiConfig, CacheConfig) {
        let c = self.get().core;
        (c.ui, c.cache)
    }

    fn save(&self, ui: &UiConfig, cache: &CacheConfig) -> Result<(), String> {
        self.update(|c| {
            c.core.ui = ui.clone();
            c.core.cache = cache.clone();
        })
    }
}

/// Keeps the values in memory only (demo mode and tests).
#[derive(Debug, Default)]
pub struct MemoryPrefs(Mutex<(UiConfig, CacheConfig)>);

impl PrefsStore for MemoryPrefs {
    fn load(&self) -> (UiConfig, CacheConfig) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn save(&self, ui: &UiConfig, cache: &CacheConfig) -> Result<(), String> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (ui.clone(), cache.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemoryConfigFile;
    use std::sync::Arc;
    use tailbox_core::config::ColorScheme;

    fn changed() -> (UiConfig, CacheConfig) {
        (
            UiConfig {
                color_scheme: ColorScheme::Dark,
                animations: false,
            },
            CacheConfig {
                body_cache_max_mb: 250,
            },
        )
    }

    #[test]
    fn config_store_persists_to_the_file() {
        let file = Arc::new(MemoryConfigFile::default());
        let store = ConfigStore::load(file.clone()).unwrap();
        assert_eq!(store.load(), (UiConfig::default(), CacheConfig::default()));
        let (ui, cache) = changed();
        store.save(&ui, &cache).unwrap();
        let text = file.text().unwrap();
        assert!(text.contains("color_scheme = \"dark\"") && text.contains("250"));
        let again = ConfigStore::load(file).unwrap();
        assert_eq!(again.load(), (ui, cache));
    }

    #[test]
    fn failed_write_is_reported() {
        let file = Arc::new(MemoryConfigFile::default());
        file.fail_writes();
        let store = ConfigStore::load(file).unwrap();
        let (ui, cache) = changed();
        assert!(store.save(&ui, &cache).is_err());
        assert_eq!(store.load().0, UiConfig::default());
    }

    #[test]
    fn memory_prefs_round_trip() {
        let m = MemoryPrefs::default();
        let (ui, cache) = changed();
        m.save(&ui, &cache).unwrap();
        assert_eq!(m.load(), (ui, cache));
    }
}
