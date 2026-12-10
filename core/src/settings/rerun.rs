//! A recoverable rerun keeps its settings baseline on disk and credential baselines only in the vault.
use super::*;
use serde::{Deserialize, Serialize};

const JOURNAL: &str = "setup-rerun.json";
#[derive(Serialize, Deserialize)]
struct UndoKey {
    provider: String,
    base: String,
    backup: String,
    existed: bool,
}
#[derive(Serialize, Deserialize)]
struct Rerun {
    before: Value,
    keys: Vec<UndoKey>,
}
impl Rerun {
    fn load(store: &Store) -> Result<Option<Self>> {
        match fs::read(store.dir.join(JOURNAL)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| SettingsError::Storage),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn save(&self, store: &Store) -> Result<()> {
        atomic(
            &store.dir,
            JOURNAL,
            &serde_json::to_vec(self).map_err(|_| SettingsError::Storage)?,
        )
    }
}
fn vault_backup(id: &str) -> Result<session_vault::Credential> {
    let uuid = Uuid::parse_str(id).map_err(|_| SettingsError::Storage)?;
    Ok(session_vault::Credential::Persistent(format!(
        "setup-undo/{uuid}"
    )))
}
fn erase(entry: session_vault::Credential) -> Result<()> {
    match entry.delete_credential() {
        Ok(()) | Err(session_vault::VaultError::NoEntry) => Ok(()),
        Err(_) => Err(SettingsError::Storage),
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_rerun_active(directory: String, preferred_language: String) -> Result<bool> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    Ok(Rerun::load(&store)?.is_some())
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn begin_setup_rerun(directory: String, preferred_language: String) -> Result<()> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    if Rerun::load(&store)?.is_some() {
        return Ok(());
    }
    let (before, _) = store.load()?;
    Rerun {
        before: before.clone(),
        keys: vec![],
    }
    .save(&store)?;
    let mut new = before.clone();
    merge(
        &mut new,
        &json!({"onboarding":{"lastStep":1,"stepId":"welcome","furthestStep":1}}),
    );
    store.transact(
        &before,
        &new,
        "setup again",
        &["/onboarding/lastStep".into()],
    )
}
/// Called before replacing or removing a key, never just for visiting a screen.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn preserve_setup_key(
    directory: String,
    preferred_language: String,
    provider: String,
    custom_base: String,
) -> Result<()> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let Some(mut journal) = Rerun::load(&store)? else {
        return Ok(());
    };
    if session_vault::active() {
        session_vault::checkpoint();
        return Ok(());
    }
    let base = if provider == "compatible" {
        connection::endpoint(&custom_base)?;
        custom_base
    } else {
        String::new()
    };
    if journal
        .keys
        .iter()
        .any(|k| k.provider == provider && k.base == base)
    {
        return Ok(());
    }
    let id = Uuid::now_v7().to_string();
    let backup = vault_backup(&id)?;
    let existed = match connection::credential(&provider, &base)?.get_password() {
        Ok(key) => {
            backup
                .set_password(&key)
                .map_err(|_| SettingsError::Storage)?;
            true
        }
        Err(session_vault::VaultError::NoEntry) => false,
        Err(_) => return Err(SettingsError::Storage),
    };
    journal.keys.push(UndoKey {
        provider,
        base,
        backup: id,
        existed,
    });
    if let Err(e) = journal.save(&store) {
        erase(backup)?;
        return Err(e);
    }
    Ok(())
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn end_setup_rerun(directory: String, preferred_language: String, cancel: bool) -> Result<()> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let Some(journal) = Rerun::load(&store)? else {
        return Ok(());
    };
    if cancel {
        for k in &journal.keys {
            let entry = connection::durable_credential(&k.provider, &k.base)?;
            if k.existed {
                let key = vault_backup(&k.backup)?
                    .get_password()
                    .map_err(|_| SettingsError::Storage)?;
                entry
                    .set_password(&key)
                    .map_err(|_| SettingsError::Storage)?;
            } else {
                erase(entry)?;
            }
        }
        let (current, _) = store.load()?;
        let mut before = journal.before.clone();
        before["permissions"] = current["permissions"].clone();
        let mut paths = vec![];
        changed_paths("", &current, &before, &mut paths);
        store.transact(&current, &before, "cancel setup", &paths)?;
    }
    session_vault::finish(cancel);
    // Restore has finished. Replaying cleanup after an interruption must never need a deleted key.
    let cleanup = store.dir.join("setup-rerun-cleanup.json");
    fs::rename(store.dir.join(JOURNAL), &cleanup)?;
    cleanup_rerun(&store)
}
pub(super) fn cleanup_rerun(store: &Store) -> Result<()> {
    let file = store.dir.join("setup-rerun-cleanup.json");
    if !file.try_exists()? {
        return Ok(());
    }
    let journal: Rerun =
        serde_json::from_slice(&fs::read(&file)?).map_err(|_| SettingsError::Storage)?;
    for key in journal.keys {
        if key.existed {
            erase(vault_backup(&key.backup)?)?;
        }
    }
    fs::remove_file(file)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_rerun_preserves_original_and_cancel_is_new_history() {
        let d = std::env::temp_dir().join(Uuid::now_v7().to_string());
        let path = d.to_str().unwrap().to_owned();
        let change = |lang| {
            commit_setup_settings(
                path.clone(),
                "en".into(),
                json!({"recording":{"language":lang}}).to_string(),
                "configure".into(),
            )
            .unwrap()
        };
        change("es");
        begin_setup_rerun(path.clone(), "en".into()).unwrap();
        change("de");
        begin_setup_rerun(path.clone(), "en".into()).unwrap();
        end_setup_rerun(path.clone(), "en".into(), true).unwrap();
        let (store, _lock) = Store::open(path.clone(), "en".into()).unwrap();
        assert_eq!(store.load().unwrap().0["recording"]["language"], "es");
        assert!(Rerun::load(&store).unwrap().is_none());
        drop(_lock);
        assert_eq!(
            setup_settings_history(path, "en".into()).unwrap()[0].source,
            "cancel setup"
        );
        fs::remove_dir_all(d).unwrap();
    }
}
