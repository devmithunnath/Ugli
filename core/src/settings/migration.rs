//! Migrate each saved schema in order. A journal covers both history rows and the versioned backup.
use super::*;

impl Store {
    pub(super) fn upgrade_snapshot(&self, mut value: Value) -> Result<Value> {
        let target = self.defaults["schemaVersion"]
            .as_u64()
            .ok_or(SettingsError::Storage)?;
        let mut version = value["schemaVersion"].as_u64().unwrap_or(target);
        while version < target {
            match version {
                // The first numbered format keeps the same fields as the initial unversioned draft.
                0 => {}
                // A test-only future schema exercises the same migration and journal as production.
                #[cfg(test)]
                1 => {
                    value["newFeatureEnabled"] = json!(false);
                }
                _ => return Err(SettingsError::Newer),
            }
            version += 1;
            value["schemaVersion"] = json!(version);
        }
        self.decode(&encoded(&value)?)
    }
    pub(super) fn migrate(&self, old: Value) -> Result<Value> {
        let new = self.upgrade_snapshot(old.clone())?;
        self.transact(&old, &new, "migration", &["/schemaVersion".into()])?;
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrate_v1_to_test_v2_keeps_settings_and_backs_up_before_change() {
        let dir = std::env::temp_dir().join(Uuid::now_v7().to_string());
        let (mut store, lock) =
            Store::open(dir.to_string_lossy().into_owned(), "en".into()).unwrap();
        let mut old = store.defaults.clone();
        old["recording"]["language"] = json!("es");
        old["future"] = json!({"unchanged":true});
        fs::write(dir.join("settings.json"), encoded(&old).unwrap()).unwrap();
        store.defaults["schemaVersion"] = json!(2);
        let migrated = store.load().unwrap().0;
        assert_eq!(migrated["schemaVersion"], 2);
        assert_eq!(migrated["recording"], old["recording"]);
        assert_eq!(migrated["future"], old["future"]);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(dir.join("settings.pre-v2.json")).unwrap())
                .unwrap(),
            old
        );
        assert_eq!(fs::read_dir(dir.join("history")).unwrap().count(), 2);
        assert_eq!(store.load().unwrap().0, migrated);
        drop(lock);
        fs::remove_dir_all(dir).unwrap();
    }
}
