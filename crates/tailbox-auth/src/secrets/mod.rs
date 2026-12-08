//! [`KeyringSecretStore`]: the core `SecretStore` port on top of `oo7` (ADR 0009).
//!
//! `oo7::Keyring::new()` talks to the Secret Service (GNOME Keyring, `KWallet`'s Secret
//! Service bridge) on the host and switches to the Flatpak secret portal automatically
//! inside a sandbox. Each entry is one keyring item with these attributes:
//!
//! | Attribute | Value |
//! |---|---|
//! | `xdg:schema` | `pl.foxfactory.Tailbox.Secret` |
//! | `application` | `tailbox` |
//! | `account` | the account id |
//! | `kind` | `password` or `refresh-token` |
//!
//! The store logic (attributes, labels, decoding, error mapping) is written against the
//! small [`KeyringBackend`] trait so it is unit-tested with an in-memory backend; only
//! the D-Bus glue in `keyring.rs` needs a real session bus (see `docs/TESTING.md`).

mod keyring;

use async_trait::async_trait;
use std::sync::Arc;
use tailbox_core::{PortError, PortResult, Secret, SecretKey, SecretKind, SecretStore};

/// `xdg:schema` attribute of every Tailbox keyring item.
pub const SCHEMA: &str = "pl.foxfactory.Tailbox.Secret";

/// Attribute map of a keyring item (a sorted list, for deterministic tests).
pub type Attributes = Vec<(&'static str, String)>;

/// Value of the `kind` attribute.
pub const fn kind_attribute(kind: SecretKind) -> &'static str {
    match kind {
        SecretKind::Password => "password",
        SecretKind::RefreshToken => "refresh-token",
    }
}

/// The attributes that identify the item for `key`.
pub fn attributes(key: &SecretKey) -> Attributes {
    vec![
        ("account", key.account.as_str().to_string()),
        ("application", "tailbox".to_string()),
        ("kind", kind_attribute(key.kind).to_string()),
        ("xdg:schema", SCHEMA.to_string()),
    ]
}

/// The human-readable label shown in Seahorse / GNOME Passwords.
pub fn label(key: &SecretKey) -> String {
    let what = match key.kind {
        SecretKind::Password => "password",
        SecretKind::RefreshToken => "OAuth refresh token",
    };
    format!("Tailbox {what} for {}", key.account)
}

/// Minimal keyring operations [`KeyringSecretStore`] needs. Errors are messages; the
/// store maps them to [`PortError::Storage`].
#[async_trait]
pub trait KeyringBackend: Send + Sync {
    /// Create or replace the item with exactly these attributes.
    async fn store(
        &self,
        label: &str,
        attributes: &Attributes,
        secret: &[u8],
    ) -> Result<(), String>;
    /// The secret of the first item matching the attributes.
    async fn lookup(&self, attributes: &Attributes) -> Result<Option<Vec<u8>>, String>;
    /// Delete every item matching the attributes.
    async fn remove(&self, attributes: &Attributes) -> Result<(), String>;
}

/// [`SecretStore`] backed by the system keyring.
///
/// ```no_run
/// # async fn demo() -> tailbox_core::PortResult<()> {
/// use tailbox_auth::KeyringSecretStore;
/// use tailbox_core::{AccountId, Secret, SecretKey, SecretKind, SecretStore};
/// let store = KeyringSecretStore::open().await?;
/// let key = SecretKey { account: AccountId::new("me@example.org"), kind: SecretKind::Password };
/// store.set(&key, Secret::new("app-password")).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct KeyringSecretStore {
    backend: Arc<dyn KeyringBackend>,
}

impl std::fmt::Debug for KeyringSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyringSecretStore").finish_non_exhaustive()
    }
}

impl KeyringSecretStore {
    /// Connect to the Secret Service, or to the secret portal inside Flatpak.
    pub async fn open() -> PortResult<Self> {
        let backend = keyring::Oo7Backend::open().await.map_err(|e| storage(&e))?;
        Ok(Self::with_backend(Arc::new(backend)))
    }

    /// A store on a custom backend (tests, or an alternative keyring).
    pub fn with_backend(backend: Arc<dyn KeyringBackend>) -> Self {
        Self { backend }
    }
}

fn storage(msg: &str) -> PortError {
    PortError::Storage(format!("keyring: {msg}"))
}

#[async_trait]
impl SecretStore for KeyringSecretStore {
    async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>> {
        let Some(bytes) = self
            .backend
            .lookup(&attributes(key))
            .await
            .map_err(|e| storage(&e))?
        else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .map(|s| Some(Secret::new(s)))
            .map_err(|_| storage(&format!("secret for {} is not UTF-8", key.account)))
    }

    async fn set(&self, key: &SecretKey, value: Secret) -> PortResult<()> {
        tracing::debug!(account = %key.account, kind = ?key.kind, "storing secret");
        self.backend
            .store(&label(key), &attributes(key), value.expose().as_bytes())
            .await
            .map_err(|e| storage(&e))
    }

    async fn delete(&self, key: &SecretKey) -> PortResult<()> {
        self.backend
            .remove(&attributes(key))
            .await
            .map_err(|e| storage(&e))
    }
}

/// In-memory [`KeyringBackend`] for tests: items keyed by their attribute list.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryBackend {
    pub(crate) items: std::sync::Mutex<std::collections::HashMap<Attributes, (String, Vec<u8>)>>,
    pub(crate) fail: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl MemoryBackend {
    fn check(&self) -> Result<(), String> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err("org.freedesktop.Secret.Error.IsLocked".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
#[async_trait]
impl KeyringBackend for MemoryBackend {
    async fn store(&self, label: &str, a: &Attributes, s: &[u8]) -> Result<(), String> {
        self.check()?;
        let mut items = self.items.lock().map_err(|e| e.to_string())?;
        items.insert(a.clone(), (label.to_string(), s.to_vec()));
        Ok(())
    }
    async fn lookup(&self, a: &Attributes) -> Result<Option<Vec<u8>>, String> {
        self.check()?;
        let items = self.items.lock().map_err(|e| e.to_string())?;
        Ok(items.get(a).map(|(_, s)| s.clone()))
    }
    async fn remove(&self, a: &Attributes) -> Result<(), String> {
        self.check()?;
        self.items.lock().map_err(|e| e.to_string())?.remove(a);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use tailbox_core::AccountId;

    fn key(kind: SecretKind) -> SecretKey {
        SecretKey {
            account: AccountId::new("acc-1"),
            kind,
        }
    }

    #[test]
    fn attributes_and_labels() {
        let a = attributes(&key(SecretKind::Password));
        assert_eq!(
            a,
            vec![
                ("account", "acc-1".to_string()),
                ("application", "tailbox".to_string()),
                ("kind", "password".to_string()),
                ("xdg:schema", SCHEMA.to_string()),
            ]
        );
        assert_ne!(a, attributes(&key(SecretKind::RefreshToken)));
        assert_eq!(kind_attribute(SecretKind::RefreshToken), "refresh-token");
        assert_eq!(
            label(&key(SecretKind::Password)),
            "Tailbox password for acc-1"
        );
        assert_eq!(
            label(&key(SecretKind::RefreshToken)),
            "Tailbox OAuth refresh token for acc-1"
        );
    }

    #[tokio::test]
    async fn roundtrip_per_kind() {
        let backend = Arc::new(MemoryBackend::default());
        let store = KeyringSecretStore::with_backend(backend.clone());
        let pw = key(SecretKind::Password);
        let rt = key(SecretKind::RefreshToken);
        assert_eq!(store.get(&pw).await.unwrap(), None);
        store.set(&pw, Secret::new("hunter2")).await.unwrap();
        store.set(&rt, Secret::new("1//refresh")).await.unwrap();
        store.set(&pw, Secret::new("hunter3")).await.unwrap(); // replace
        assert_eq!(store.get(&pw).await.unwrap().unwrap().expose(), "hunter3");
        assert_eq!(
            store.get(&rt).await.unwrap().unwrap().expose(),
            "1//refresh"
        );
        assert_eq!(backend.items.lock().unwrap().len(), 2);
        store.delete(&pw).await.unwrap();
        store.delete(&pw).await.unwrap();
        assert_eq!(store.get(&pw).await.unwrap(), None);
        assert!(format!("{store:?}").contains("KeyringSecretStore"));
    }

    #[tokio::test]
    async fn errors_map_to_storage_and_hide_secrets() {
        let backend = Arc::new(MemoryBackend::default());
        let store = KeyringSecretStore::with_backend(backend.clone());
        let pw = key(SecretKind::Password);
        backend
            .items
            .lock()
            .unwrap()
            .insert(attributes(&pw), (String::new(), vec![0xff, 0xfe]));
        let err = store.get(&pw).await.unwrap_err();
        assert!(matches!(err, PortError::Storage(ref m) if m.contains("not UTF-8")));
        backend.fail.store(true, Ordering::SeqCst);
        for err in [
            store.get(&pw).await.unwrap_err(),
            store.set(&pw, Secret::new("hunter2")).await.unwrap_err(),
            store.delete(&pw).await.unwrap_err(),
        ] {
            assert!(matches!(err, PortError::Storage(ref m) if m.contains("IsLocked")));
            assert!(!format!("{err:?}").contains("hunter2"));
        }
    }
}
