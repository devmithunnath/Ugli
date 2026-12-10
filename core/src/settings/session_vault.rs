//! Explicit session-only credentials for Linux accounts without an unlocked Secret Service.
use super::*;
use secrecy::{ExposeSecret, SecretString};
use std::{
    collections::HashMap,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Optional host key store. The headless default holds credentials in process memory.
pub trait CredentialStore: Send + Sync {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, SettingsError>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn remove(&self, key: &str) -> Result<()>;
}
static HOST_STORE: std::sync::OnceLock<Box<dyn CredentialStore>> = std::sync::OnceLock::new();
pub fn install_credential_store(
    store: Box<dyn CredentialStore>,
) -> std::result::Result<(), Box<dyn CredentialStore>> {
    HOST_STORE.set(store)
}
static SESSION: AtomicBool = AtomicBool::new(false);
type Keys = HashMap<String, SecretString>;
#[derive(Default)]
struct Memory {
    keys: Keys,
    before: Option<Keys>,
}
static VAULT: LazyLock<Mutex<Memory>> = LazyLock::new(Default::default);

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn use_session_only_setup_keys() -> Result<()> {
    SESSION.store(true, Ordering::SeqCst);
    Ok(())
}
pub(super) fn active() -> bool {
    SESSION.load(Ordering::SeqCst) || HOST_STORE.get().is_none()
}
pub(super) fn checkpoint() {
    let mut v = VAULT.lock().unwrap_or_else(|e| e.into_inner());
    if v.before.is_none() {
        v.before = Some(v.keys.clone());
    }
}
pub(super) fn finish(cancel: bool) {
    let mut v = VAULT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(before) = v.before.take()
        && cancel
    {
        v.keys = before;
    }
}
#[derive(Debug)]
pub(super) enum VaultError {
    NoEntry,
    Storage,
}
pub(super) enum Credential {
    Persistent(String),
    Memory(String),
}
impl Credential {
    pub(super) fn get_password(&self) -> std::result::Result<String, VaultError> {
        match self {
            Self::Persistent(id) => HOST_STORE
                .get()
                .ok_or(VaultError::Storage)?
                .get(id)
                .map_err(|_| VaultError::Storage)?
                .ok_or(VaultError::NoEntry),
            Self::Memory(id) => VAULT
                .lock()
                .map_err(|_| VaultError::Storage)?
                .keys
                .get(id)
                .map(|s| s.expose_secret().to_owned())
                .ok_or(VaultError::NoEntry),
        }
    }
    pub(super) fn set_password(&self, key: &str) -> std::result::Result<(), VaultError> {
        match self {
            Self::Persistent(id) => HOST_STORE
                .get()
                .ok_or(VaultError::Storage)?
                .set(id, key)
                .map_err(|_| VaultError::Storage),
            Self::Memory(id) => {
                VAULT
                    .lock()
                    .map_err(|_| VaultError::Storage)?
                    .keys
                    .insert(id.clone(), key.into());
                Ok(())
            }
        }
    }
    pub(super) fn delete_credential(&self) -> std::result::Result<(), VaultError> {
        match self {
            Self::Persistent(id) => HOST_STORE
                .get()
                .ok_or(VaultError::Storage)?
                .remove(id)
                .map_err(|_| VaultError::Storage),
            Self::Memory(id) => VAULT
                .lock()
                .map_err(|_| VaultError::Storage)?
                .keys
                .remove(id)
                .map(|_| ())
                .ok_or(VaultError::NoEntry),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_only_changes_can_be_cancelled_without_creating_a_file() {
        let key = Credential::Memory("fixture-provider".into());
        key.set_password("test-original").unwrap();
        checkpoint();
        key.set_password("test-changed").unwrap();
        finish(true);
        assert_eq!(key.get_password().unwrap(), "test-original");
        key.delete_credential().unwrap();
        assert!(matches!(key.get_password(), Err(VaultError::NoEntry)));
    }
}
