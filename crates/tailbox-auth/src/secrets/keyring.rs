//! The `oo7` glue behind [`KeyringBackend`](super::KeyringBackend).
//!
//! Needs a D-Bus session with a Secret Service (or the Flatpak portal), so it is not
//! exercised by the unit suite; it is listed in `docs/TESTING.md` and covered by the
//! manual checks in `docs/QA_CHECKLIST.md`. Keep it free of logic.

use super::{Attributes, KeyringBackend};
use async_trait::async_trait;
use std::collections::HashMap;

pub(super) struct Oo7Backend {
    keyring: oo7::Keyring,
}

impl Oo7Backend {
    pub(super) async fn open() -> Result<Self, String> {
        let keyring = oo7::Keyring::new().await.map_err(|e| e.to_string())?;
        Ok(Self { keyring })
    }

    async fn unlocked(&self) -> Result<&oo7::Keyring, String> {
        if self.keyring.is_locked().await.map_err(|e| e.to_string())? {
            self.keyring.unlock().await.map_err(|e| e.to_string())?;
        }
        Ok(&self.keyring)
    }
}

fn map(attributes: &Attributes) -> HashMap<&str, &str> {
    attributes.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

#[async_trait]
impl KeyringBackend for Oo7Backend {
    async fn store(&self, label: &str, a: &Attributes, secret: &[u8]) -> Result<(), String> {
        self.unlocked()
            .await?
            .create_item(label, &map(a), secret, true)
            .await
            .map_err(|e| e.to_string())
    }

    async fn lookup(&self, a: &Attributes) -> Result<Option<Vec<u8>>, String> {
        let items = self
            .unlocked()
            .await?
            .search_items(&map(a))
            .await
            .map_err(|e| e.to_string())?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let secret = item.secret().await.map_err(|e| e.to_string())?;
        Ok(Some(secret.as_bytes().to_vec()))
    }

    async fn remove(&self, a: &Attributes) -> Result<(), String> {
        self.unlocked()
            .await?
            .delete(&map(a))
            .await
            .map_err(|e| e.to_string())
    }
}
