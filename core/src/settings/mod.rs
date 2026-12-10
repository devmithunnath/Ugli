//! Per-user settings shared by setup, Configure and new recordings.
pub mod agent_loop;
pub mod animation;
pub(crate) mod cli_transport;
mod connection;
mod discovery;
pub mod dsp_router;
pub mod memory;
pub mod model_policy;
pub mod paths;
pub mod skills;
pub use discovery::*;
pub use model_policy::*;
pub mod job_client;
mod providers;
pub use providers::*;
pub mod agents;
pub use agents::*;
mod events;
mod history;
pub use events::*;
mod migration;
mod session_vault;
pub use session_vault::{CredentialStore, install_credential_store, use_session_only_setup_keys};
mod rerun;
pub use rerun::*;
mod lifecycle;
use chrono::DateTime;
pub use connection::*;
pub use history::*;
pub use lifecycle::*;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum SettingsError {
    #[error("Ugli couldn't read or save your settings.")]
    Storage,
    #[error("Invalid setting: {field}")]
    Invalid { field: String },
    #[error("These settings require a newer version of Ugli.")]
    Newer,
}
type Result<T> = std::result::Result<T, SettingsError>;
impl From<std::io::Error> for SettingsError {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}
fn invalid(field: &str) -> SettingsError {
    SettingsError::Invalid {
        field: field.into(),
    }
}

mod cuts;
pub use cuts::*;
mod language;
pub use language::*;
fn defaults(preference: &str) -> Value {
    let code = preference.split(['-', '_']).next().unwrap_or("en");
    json!({
        "schemaVersion":1,
        "onboarding":{"version":0,"startedAt":null,"completedAt":null,"dismissedAt":null,"bannerHidden":false,"lastStep":1,"furthestStep":1,"stepId":null,"upgradingTo":null},
        "recording":{"language":if language(code).is_some(){code}else{"en"}},
        "permissions":{"requested":{"screen":null,"camera":null,"mic":null},"linux":{"screencastRestoreToken":null}},
        "cuts":{"preset":"balanced","pauseMinSec":0.65,"paddingSec":0.16,"detect":{"retakes":true,"fillers":true,"pauses":true},"fillers":{}},
        "captions":{"defaultOn":true,"improveWithAi":false,"hideFillers":true,"rules":crate::captions::Rules::default(),"style":crate::captions::Style::default(),"appearance":null},
        "glossary":{"app":[]},
        "transcription":{"engine":"local","soniox":{"region":"us","model":null,"status":"none","verifiedAt":null}},
        "assistant":{"provider":"none","model":null,"endpoint":null,"status":"none","verifiedAt":null,
            "backup":{"provider":"none","model":null,"endpoint":null},
            "features":{"smartRetakes":true,"subtitles":true,"translatedSubtitles":false},
            "agent":{"claudeCode":{"registeredAt":null},"codex":{"registeredAt":null},"antigravity":{"registeredAt":null}}}
    })
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Some(map), Some(additions)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in additions {
            merge(map.entry(k).or_insert(Value::Null), v);
        }
    } else {
        base.clone_from(patch);
    }
}
fn assistant_connected(settings: &Value) -> bool {
    matches!(
        settings["assistant"]["provider"].as_str(),
        Some(
            "gemini"
                | "claude"
                | "openai"
                | "compatible"
                | "cli_claude"
                | "cli_codex"
                | "cli_antigravity"
        )
    ) && matches!(
        settings["assistant"]["status"].as_str(),
        Some("connected" | "manualModel")
    )
}
fn caption_preferences(settings: &mut Value, patch: &Value, previous: Option<&Value>) {
    if let Some(enabled) = patch
        .pointer("/captions/defaultOn")
        .or_else(|| patch.pointer("/assistant/features/subtitles"))
        .and_then(Value::as_bool)
    {
        settings["captions"]["defaultOn"] = json!(enabled);
        settings["assistant"]["features"]["subtitles"] = json!(enabled);
    }
    if patch.pointer("/captions/improveWithAi").is_none()
        && previous.is_none_or(|old| assistant_connected(old) != assistant_connected(settings))
    {
        settings["captions"]["improveWithAi"] = json!(assistant_connected(settings));
    }
}
fn check_shape(path: &str, shape: &Value, value: &Value, partial: bool) -> Result<()> {
    if path == "/captions/appearance" {
        return if value.is_null()
            || serde_json::from_value::<crate::captions::appearance::Appearance>(value.clone())
                .is_ok_and(|s| s.valid())
        {
            Ok(())
        } else {
            Err(invalid(path))
        };
    }
    if path == "/captions/rules" || path == "/captions/style" {
        let mut merged = shape.clone();
        merge(&mut merged, value);
        let ok = if path.ends_with("rules") {
            serde_json::from_value::<crate::captions::Rules>(merged).is_ok_and(|r| r.valid())
        } else {
            serde_json::from_value::<crate::captions::Style>(merged).is_ok_and(|s| s.valid())
        };
        return if ok { Ok(()) } else { Err(invalid(path)) };
    }
    if path == "/glossary/app" {
        return if serde_json::from_value::<Vec<crate::captions::Term>>(value.clone())
            .is_ok_and(|v| v.len() <= 512 && v.iter().all(|t| t.valid()))
        {
            Ok(())
        } else {
            Err(invalid(path))
        };
    }
    if path == "/cuts/fillers" {
        for (code, edit) in value.as_object().ok_or_else(|| invalid(path))? {
            if language(code).is_none() {
                return Err(invalid(path));
            }
            check_shape(
                "/cuts/fillers/language",
                &json!({"added":[],"removed":[]}),
                edit,
                partial,
            )?;
        }
        return Ok(());
    }
    if let Some(defs) = shape.as_object() {
        for (k, v) in value.as_object().ok_or_else(|| invalid(path))? {
            if let Some(template) = defs.get(k) {
                check_shape(&format!("{path}/{k}"), template, v, partial)?;
            } else if partial {
                return Err(invalid("unknown field"));
            }
        }
        return Ok(());
    }
    let status = ["none", "connected", "unverified", "rateLimited"];
    let one_of = |options: &[&str]| value.as_str().is_some_and(|v| options.contains(&v));
    let valid = match path {
        "/schemaVersion" => value == shape,
        "/recording/language" => value.as_str().is_some_and(|code| language(code).is_some()),
        "/onboarding/lastStep" | "/onboarding/furthestStep" => {
            value.as_u64().is_some_and(|n| (1..=6).contains(&n))
        }
        "/onboarding/stepId" => {
            value.is_null()
                || one_of(&[
                    "welcome",
                    "permissions",
                    "language",
                    "cuts",
                    "services",
                    "ready",
                ])
        }
        "/onboarding/upgradingTo" => value.is_null() || value.as_u64().is_some(),
        "/onboarding/version" => value.as_u64().is_some(),
        "/cuts/preset" => one_of(&["gentle", "balanced", "tight", "custom"]),
        "/cuts/pauseMinSec" => value.as_f64().is_some_and(|n| n > 0.0 && n <= 3600.0),
        "/cuts/paddingSec" => value.as_f64().is_some_and(|n| (0.0..=3600.0).contains(&n)),
        "/transcription/engine" => one_of(&["local", "soniox"]),
        "/transcription/soniox/region" => one_of(&["us", "eu", "jp"]),
        "/transcription/soniox/status" | "/assistant/status" => one_of(&status),
        "/assistant/provider" | "/assistant/backup/provider" => one_of(&[
            "none",
            "agent",
            "gemini",
            "claude",
            "openai",
            "compatible",
            "cli_claude",
            "cli_codex",
            "cli_antigravity",
        ]),
        "/assistant/endpoint" | "/assistant/backup/endpoint" => {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|v| v.len() <= 2048 && endpoint(v).is_ok())
        }
        "/transcription/soniox/model"
        | "/assistant/model"
        | "/assistant/backup/model"
        | "/permissions/linux/screencastRestoreToken" => {
            value.is_null()
                || value.as_str().is_some_and(|s| {
                    !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                })
        }
        p if p.ends_with("At") || p.starts_with("/permissions/requested/") => {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok())
        }
        _ if shape.is_array() => value.as_array().is_some_and(|v| {
            v.len() <= 512
                && v.iter().all(|w| {
                    w.as_str().is_some_and(|s| {
                        !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
                    })
                })
        }),
        _ if shape.is_boolean() => value.is_boolean(),
        _ => false,
    };
    if valid { Ok(()) } else { Err(invalid(path)) }
}
fn atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let tmp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    let result = (|| -> Result<()> {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dir.join(name))?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn encoded(v: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(v).map_err(|_| SettingsError::Storage)
}
fn changed_paths(path: &str, old: &Value, new: &Value, changed: &mut Vec<String>) {
    if old == new {
        return;
    }
    if let (Some(a), Some(b)) = (old.as_object(), new.as_object()) {
        for (k, v) in b {
            changed_paths(
                &format!("{path}/{k}"),
                a.get(k).unwrap_or(&Value::Null),
                v,
                changed,
            );
        }
    } else {
        changed.push(path.into());
    }
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SettingsUpdate {
    pub settings_json: String,
    pub changed_paths: Vec<String>,
    pub recovery_notice: Option<String>,
}
pub struct Store {
    dir: PathBuf,
    defaults: Value,
}
impl Store {
    fn open(directory: String, preferred_language: String) -> Result<(Self, File)> {
        let dir = PathBuf::from(directory);
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("settings.lock"))?;
        lock.lock()?;
        let store = Self {
            dir,
            defaults: defaults(&preferred_language),
        };
        store.replay()?;
        rerun::cleanup_rerun(&store)?;
        Ok((store, lock))
    }
    fn decode(&self, data: &[u8]) -> Result<Value> {
        let value: Value = serde_json::from_slice(data).map_err(|_| invalid("settings file"))?;
        if value["schemaVersion"]
            .as_u64()
            .is_some_and(|v| v > self.defaults["schemaVersion"].as_u64().unwrap_or(1))
        {
            return Err(SettingsError::Newer);
        }
        check_shape("", &self.defaults, &value, false)?;
        let mut merged = self.defaults.clone();
        merge(&mut merged, &value);
        caption_preferences(&mut merged, &value, None);
        Ok(merged)
    }
    fn load(&self) -> Result<(Value, Option<String>)> {
        let path = self.dir.join("settings.json");
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((self.defaults.clone(), None)),
            Err(e) => return Err(e.into()),
        };
        if let Ok(raw) = serde_json::from_slice::<Value>(&data)
            && let Some(version) = raw["schemaVersion"].as_u64()
            && version < self.defaults["schemaVersion"].as_u64().unwrap_or(1)
        {
            return Ok((self.migrate(raw)?, self.recovery_notice()?));
        }
        match self.decode(&data) {
            Ok(v) => Ok((v, self.recovery_notice()?)),
            Err(SettingsError::Newer) => Err(SettingsError::Newer),
            Err(_) => {
                let (value, from) = match fs::read(self.dir.join("settings.bak.json")) {
                    Ok(b) => match self.decode(&b) {
                        Ok(v) => (v, "the last good copy"),
                        Err(SettingsError::Newer) => return Err(SettingsError::Newer),
                        Err(_) => (self.defaults.clone(), "your defaults"),
                    },
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        (self.defaults.clone(), "your defaults")
                    }
                    Err(e) => return Err(e.into()),
                };
                atomic(
                    &self.dir,
                    &format!("settings.corrupt-{}.json", Uuid::now_v7()),
                    &data,
                )?;
                let notice = format!("Your settings file was damaged, so Ugli restored {from}.");
                atomic(&self.dir, "recovery-notice", notice.as_bytes())?;
                atomic(&self.dir, "settings.json", &encoded(&value)?)?;
                Ok((value, Some(notice)))
            }
        }
    }
    fn recovery_notice(&self) -> Result<Option<String>> {
        match fs::read_to_string(self.dir.join("recovery-notice")) {
            Ok(notice) => Ok(Some(notice)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn save(&self, old: &Value, new: &Value) -> Result<()> {
        atomic(&self.dir, "settings.bak.json", &encoded(old)?)?;
        atomic(&self.dir, "settings.json", &encoded(new)?)
    }
}
/// Read a merged, validated snapshot under the same lock as section commits.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn read_setup_settings(
    directory: String,
    preferred_language: String,
) -> Result<SettingsUpdate> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let (v, notice) = store.load()?;
    Ok(SettingsUpdate {
        settings_json: v.to_string(),
        changed_paths: vec![],
        recovery_notice: notice,
    })
}
/// Commit a patch of known settings. Unrecognized on-disk fields survive every commit.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn commit_setup_settings(
    directory: String,
    preferred_language: String,
    patch_json: String,
    source: String,
) -> Result<SettingsUpdate> {
    if ![
        "onboarding",
        "configure",
        "permissions",
        "restore",
        "recording",
    ]
    .contains(&source.as_str())
    {
        return Err(invalid("source"));
    }
    let (store, _lock) = Store::open(directory, preferred_language)?;
    let mut patch: Value = serde_json::from_str(&patch_json).map_err(|_| invalid("changes"))?;
    if patch.get("schemaVersion").is_some() {
        return Err(invalid("schemaVersion"));
    }
    check_shape("", &store.defaults, &patch, true)?;
    if matches!(source.as_str(), "onboarding" | "configure") {
        lifecycle::canonical_step(&mut patch)?;
    }
    let (old, notice) = store.load()?;
    let mut new = old.clone();
    merge(&mut new, &patch);
    caption_preferences(&mut new, &patch, Some(&old));
    let mut changed = vec![];
    changed_paths("", &old, &new, &mut changed);
    store.transact(&old, &new, &source, &changed)?;
    Ok(SettingsUpdate {
        settings_json: new.to_string(),
        changed_paths: changed,
        recovery_notice: notice,
    })
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn acknowledge_setup_recovery(directory: String, preferred_language: String) -> Result<()> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    match fs::remove_file(store.dir.join("recovery-notice")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn agent_glossary(
    directory: String,
    add: Option<crate::captions::Term>,
) -> Result<Value> {
    let (store, _lock) = Store::open(directory, "en".into())?;
    let (old, _) = store.load()?;
    if let Some(term) = add {
        if !term.valid() {
            return Err(invalid("glossary term"));
        }
        let mut next = old.clone();
        let terms = next["glossary"]["app"]
            .as_array_mut()
            .ok_or_else(|| invalid("glossary"))?;
        if !terms.iter().any(|v| {
            v["text"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(&term.text))
        }) {
            if terms.len() >= 512 {
                return Err(invalid("glossary limit"));
            }
            terms.push(json!(term));
            store.transact(&old, &next, "agent", &["glossary.app".to_owned()])?;
        }
        Ok(next["glossary"]["app"].clone())
    } else {
        Ok(old["glossary"]["app"].clone())
    }
}
