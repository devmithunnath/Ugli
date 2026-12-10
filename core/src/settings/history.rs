//! An intent journal makes a settings replacement and its history entry replayable.
use super::*;
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
#[derive(Serialize, Deserialize)]
struct Snapshot {
    id: Uuid,
    timestamp: DateTime<Utc>,
    source: String,
    summary: String,
    settings: Value,
}
#[derive(Serialize, Deserialize)]
struct Intent {
    before: Value,
    entry: Snapshot,
    #[serde(default)]
    before_migration: Option<Snapshot>,
}
fn summary(old: &Value, new: &Value, paths: &[String]) -> String {
    for (path, label) in [
        ("/onboarding/completedAt", "Setup finished"),
        ("/onboarding/startedAt", "Setup started"),
        ("/onboarding/dismissedAt", "Setup dismissed"),
    ] {
        if paths.iter().any(|p| p == path) && new.pointer(path).is_some_and(Value::is_string) {
            return label.into();
        }
    }
    for (path, label) in [
        ("/cuts/preset", "Cut style"),
        ("/recording/language", "Language"),
        ("/transcription/engine", "Transcription"),
        ("/assistant/provider", "Assistant"),
    ] {
        if paths.iter().any(|p| p == path) {
            return format!(
                "{label}: {} → {}",
                old.pointer(path).and_then(Value::as_str).unwrap_or("—"),
                new.pointer(path).and_then(Value::as_str).unwrap_or("—")
            );
        }
    }
    if paths.is_empty() {
        return "Settings confirmed".into();
    }
    format!(
        "Updated {}",
        paths
            .iter()
            .map(|p| p.trim_start_matches('/').replace('/', " › "))
            .collect::<Vec<_>>()
            .join(", ")
    )
}
impl Store {
    pub(super) fn transact(
        &self,
        old: &Value,
        new: &Value,
        source: &str,
        paths: &[String],
    ) -> Result<()> {
        let before_migration = (source == "migration").then(|| Snapshot {
            id: Uuid::now_v7(),
            timestamp: Utc::now(),
            source: "migration".into(),
            summary: format!("Before migration to schema {}", new["schemaVersion"]),
            settings: old.clone(),
        });
        let entry = Snapshot {
            id: Uuid::now_v7(),
            timestamp: Utc::now(),
            source: source.into(),
            summary: summary(old, new, paths),
            settings: new.clone(),
        };
        let intent = Intent {
            before: old.clone(),
            before_migration,
            entry,
        };
        atomic(
            &self.dir,
            "settings.pending.json",
            &serde_json::to_vec(&intent).map_err(|_| SettingsError::Storage)?,
        )?;
        self.finish_intent(&intent)
    }
    pub(super) fn replay(&self) -> Result<()> {
        match fs::read(self.dir.join("settings.pending.json")) {
            Ok(bytes) => self.finish_intent(
                &serde_json::from_slice(&bytes).map_err(|_| SettingsError::Storage)?,
            ),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    fn finish_intent(&self, intent: &Intent) -> Result<()> {
        let dir = self.dir.join("history");
        fs::create_dir_all(&dir)?;
        self.decode(&encoded(&intent.entry.settings)?)?;
        if let Some(snapshot) = &intent.before_migration {
            atomic(
                &self.dir,
                &format!(
                    "settings.pre-v{}.json",
                    intent.entry.settings["schemaVersion"]
                ),
                &encoded(&snapshot.settings)?,
            )?;
            atomic(
                &dir,
                &format!("{}.json", snapshot.id),
                &serde_json::to_vec_pretty(snapshot).map_err(|_| SettingsError::Storage)?,
            )?;
        }
        atomic(
            &dir,
            &format!("{}.json", intent.entry.id),
            &serde_json::to_vec_pretty(&intent.entry).map_err(|_| SettingsError::Storage)?,
        )?;
        self.save(&intent.before, &intent.entry.settings)?;
        fs::remove_file(self.dir.join("settings.pending.json"))?;
        let mut changed = Vec::new();
        changed_paths("", &intent.before, &intent.entry.settings, &mut changed);
        events::publish(&self.dir, changed);
        let cutoff = Utc::now() - Duration::days(90);
        for id in self.history_ids()?.into_iter().skip(50) {
            if let Some(ts) = id.get_timestamp() {
                let (seconds, _) = ts.to_unix();
                if seconds < cutoff.timestamp() as u64 {
                    fs::remove_file(dir.join(format!("{id}.json")))?;
                }
            }
        }
        Ok(())
    }
    fn history_ids(&self) -> Result<Vec<Uuid>> {
        let entries = match fs::read_dir(self.dir.join("history")) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        let mut ids = vec![];
        for e in entries {
            let path = e?.path();
            if path.extension().and_then(|x| x.to_str()) == Some("json")
                && let Some(id) = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|v| Uuid::parse_str(v).ok())
            {
                ids.push(id);
            }
        }
        ids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(ids)
    }
    fn snapshot(&self, id: Uuid) -> Result<Snapshot> {
        serde_json::from_slice(&fs::read(
            self.dir.join("history").join(format!("{id}.json")),
        )?)
        .map_err(|_| SettingsError::Storage)
    }
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SettingsHistoryEntry {
    pub id: String,
    pub timestamp: String,
    pub source: String,
    pub summary: String,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_settings_history(
    directory: String,
    preferred_language: String,
) -> Result<Vec<SettingsHistoryEntry>> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    store
        .history_ids()?
        .into_iter()
        .map(|id| {
            let row = store.snapshot(id)?;
            Ok(SettingsHistoryEntry {
                id: id.to_string(),
                timestamp: row.timestamp.to_rfc3339(),
                source: row.source,
                summary: row.summary,
            })
        })
        .collect()
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn restore_setup_settings(
    directory: String,
    preferred_language: String,
    id: String,
) -> Result<SettingsUpdate> {
    let id = Uuid::parse_str(&id).map_err(|_| invalid("history entry"))?;
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let (old, notice) = store.load()?;
    let mut new = store.upgrade_snapshot(store.snapshot(id)?.settings)?;
    reconcile_credentials(&mut new, |provider, base| {
        setup_key_present(provider.into(), base.into())
    })?;
    let mut paths = vec![];
    changed_paths("", &old, &new, &mut paths);
    store.transact(&old, &new, "restore", &paths)?;
    Ok(SettingsUpdate {
        settings_json: new.to_string(),
        changed_paths: paths,
        recovery_notice: notice,
    })
}

fn reconcile_credentials(
    settings: &mut Value,
    has_key: impl Fn(&str, &str) -> Result<bool>,
) -> Result<()> {
    for (path, provider, base) in [
        ("/transcription/soniox", "soniox".into(), String::new()),
        (
            "/assistant",
            settings["assistant"]["provider"]
                .as_str()
                .unwrap_or("none")
                .to_string(),
            settings["assistant"]["endpoint"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        ),
    ] {
        let row = settings.pointer_mut(path).ok_or(SettingsError::Storage)?;
        if row["status"] == "none"
            || !["soniox", "gemini", "openai", "claude", "compatible"].contains(&provider.as_str())
        {
            continue;
        }
        let local = provider == "compatible"
            && endpoint(&base).is_ok_and(|url| {
                matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            });
        if !local && !has_key(&provider, &base)? {
            row["status"] = json!("none");
            row["verifiedAt"] = Value::Null;
        }
    }
    Ok(())
}

#[cfg(test)]
mod acceptance {
    use super::*;
    #[test]
    fn history_keeps_the_latest_fifty_plus_every_entry_newer_than_ninety_days() {
        let dir = std::env::temp_dir().join(Uuid::now_v7().to_string());
        let (store, lock) = Store::open(dir.to_string_lossy().into(), "en".into()).unwrap();
        let history = dir.join("history");
        fs::create_dir_all(&history).unwrap();
        let now = Utc::now().timestamp() as u64;
        for i in 0..65 {
            let days = if i < 60 { 180 + i } else { i - 60 };
            let ts = uuid::Timestamp::from_unix(uuid::NoContext, now - days * 86400, 0);
            let id = Uuid::new_v7(ts);
            fs::write(history.join(format!("{id}.json")), b"{}").unwrap();
        }
        store
            .transact(&store.defaults, &store.defaults, "configure", &[])
            .unwrap();
        assert_eq!(store.history_ids().unwrap().len(), 50);
        for _ in 0..53 {
            store
                .transact(&store.defaults, &store.defaults, "configure", &[])
                .unwrap();
        }
        assert_eq!(store.history_ids().unwrap().len(), 59);
        drop(lock);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn restoring_missing_keys_preserves_provider_choice_and_keyless_local_model() {
        let mut settings = defaults("en");
        settings["assistant"]["provider"] = "gemini".into();
        settings["assistant"]["model"] = "example-model".into();
        settings["assistant"]["status"] = "connected".into();
        reconcile_credentials(&mut settings, |_, _| Ok(false)).unwrap();
        assert_eq!(settings["assistant"]["status"], "none");
        assert_eq!(settings["assistant"]["model"], "example-model");
        settings["assistant"]["provider"] = "compatible".into();
        settings["assistant"]["endpoint"] = "http://localhost:8080/v1".into();
        settings["assistant"]["status"] = "connected".into();
        reconcile_credentials(&mut settings, |_, _| {
            panic!("local endpoint should be keyless")
        })
        .unwrap();
        assert_eq!(settings["assistant"]["status"], "connected");
    }
}
