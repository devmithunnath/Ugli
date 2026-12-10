use serde_json::{Value, json};
use std::fs;
use ugli_core::settings::{commit_setup_settings, read_setup_settings};
struct Profile(String);
impl Profile {
    fn new() -> Self {
        Self(
            std::env::temp_dir()
                .join(uuid::Uuid::now_v7().to_string())
                .to_string_lossy()
                .into_owned(),
        )
    }
    fn read(&self) -> Value {
        serde_json::from_str(
            &read_setup_settings(self.0.clone(), "es-MX".into())
                .unwrap()
                .settings_json,
        )
        .unwrap()
    }
    fn write(&self, p: Value) -> bool {
        commit_setup_settings(
            self.0.clone(),
            "es-MX".into(),
            p.to_string(),
            "onboarding".into(),
        )
        .is_ok()
    }
    fn file(&self, n: &str) -> std::path::PathBuf {
        std::path::Path::new(&self.0).join(n)
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn partial_files_preserve_future_fields_and_validate_before_replacement() {
    let p = Profile::new();
    assert_eq!(p.read()["recording"]["language"], "es");
    fs::write(
        p.file("settings.json"),
        r#"{"newField":32,"cuts":{"preset":"gentle","future":"keep"}}"#,
    )
    .unwrap();
    assert!(p.write(json!({"cuts":{"paddingSec":0.3}})));
    let v = p.read();
    assert_eq!(v["newField"], 32);
    assert_eq!(v["cuts"]["future"], "keep");
    for invalid in [
        json!({"assistant":{"apiKey":"secret"}}),
        json!({"assistant":{"endpoint":"http://remote.example/v1"}}),
        json!({"cuts":{"pauseMinSec":-1}}),
        json!({"cuts":{"detect":{"retakes":1}}}),
        json!({"recording":{"language":"zzz"}}),
    ] {
        assert!(!p.write(invalid));
    }
    assert_eq!(v, p.read());
}
#[test]
fn corrupt_primary_recovers_backup_then_defaults() {
    let p = Profile::new();
    assert!(p.write(json!({"recording":{"language":"ja"}})));
    assert!(p.write(json!({"recording":{"language":"hi"}})));
    fs::write(p.file("settings.json"), "broken").unwrap();
    assert_eq!(p.read()["recording"]["language"], "ja");
    for n in ["settings.json", "settings.bak.json"] {
        fs::write(p.file(n), "broken").unwrap();
    }
    assert_eq!(p.read()["recording"]["language"], "es");
}
#[test]
fn restore_adds_a_new_entry_and_never_serializes_a_rejected_credential() {
    use ugli_core::settings::{restore_setup_settings, setup_settings_history};
    let p = Profile::new();
    assert!(p.write(json!({"recording":{"language":"ja"}})));
    assert!(p.write(json!({"recording":{"language":"en"}})));
    let history = || setup_settings_history(p.0.clone(), "en".into()).unwrap();
    assert_eq!(history().len(), 2);
    let id = history()[1].id.clone();
    restore_setup_settings(p.0.clone(), "en".into(), id).unwrap();
    assert_eq!(history().len(), 3);
    assert_eq!(history()[0].source, "restore");
    assert_eq!(p.read()["recording"]["language"], "ja");
    assert!(!p.write(json!({"transcription":{"soniox":{"key":"fake-secret-qualifier"}}})));
    for e in fs::read_dir(p.file("history")).unwrap() {
        assert!(
            !fs::read_to_string(e.unwrap().path())
                .unwrap()
                .contains("fake-secret-qualifier")
        );
    }
}

#[test]
fn recovery_receipt_survives_restart_until_dismissed() {
    use ugli_core::settings::acknowledge_setup_recovery;
    let p = Profile::new();
    assert!(p.write(json!({"cuts":{"preset":"tight"}})));
    fs::write(p.file("settings.json"), "incomplete").unwrap();
    let read = || read_setup_settings(p.0.clone(), "en".into()).unwrap();
    assert!(read().recovery_notice.is_some());
    assert!(read().recovery_notice.is_some());
    acknowledge_setup_recovery(p.0.clone(), "en".into()).unwrap();
    assert!(read().recovery_notice.is_none());
}

#[test]
fn killed_writer_reopens_a_complete_generation_and_keeps_secrets_out_of_all_files() {
    const CHILD: &str = "UGLI_SETTINGS_TEST_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        let dir = path.to_string_lossy().into_owned();
        for i in 0..10000 {
            commit_setup_settings(
                dir.clone(),
                "en".into(),
                json!({"cuts":{"paddingSec":(i % 10) as f64 / 10.0}}).to_string(),
                "configure".into(),
            )
            .unwrap();
        }
        return;
    }
    let p = Profile::new();
    assert!(p.write(json!({"recording":{"language":"es"}})));
    let marker = "fixture-key-DO-NOT-SAVE-7b18843c";
    let error = commit_setup_settings(
        p.0.clone(),
        "en".into(),
        json!({"assistant":{"apiKey":marker}}).to_string(),
        "configure".into(),
    )
    .err()
    .unwrap();
    assert!(!error.to_string().contains(marker));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "killed_writer_reopens_a_complete_generation_and_keeps_secrets_out_of_all_files",
        ])
        .env(CHILD, &p.0)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut observed = false;
    while std::time::Instant::now() < deadline {
        if p.file("settings.pending.json").is_file() {
            observed = true;
            break;
        }
        std::thread::yield_now();
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        observed,
        "child never reached a durable settings transaction"
    );
    assert_eq!(p.read()["recording"]["language"], "es");
    fn scan(dir: &std::path::Path, marker: &str) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, marker)
            } else {
                assert!(!String::from_utf8_lossy(&fs::read(path).unwrap()).contains(marker))
            }
        }
    }
    scan(std::path::Path::new(&p.0), marker);
}

#[test]
fn applied_caption_defaults_are_validated_and_seed_only_new_tracks() {
    use ugli_core::captions::Captions;
    let profile = Profile::new();
    let existing = Captions::from_settings(&profile.read());
    let mut style = json!({"preset":"bold","font":"JetBrains Mono","weight":800,"size":72,
        "color":"#FFFFFF","background":"outline","position":{"x":0.5,"y":0.82},
        "highlight":true,"highlightColor":"#FFDD70","avoidBubble":true});
    assert!(profile.write(json!({"captions":{"appearance":style}})));
    let new = Captions::from_settings(&profile.read());
    assert_eq!(new.visuals.style.as_ref().unwrap().font, "JetBrains Mono");
    assert!(existing.visuals.is_empty());
    style["size"] = json!(0);
    assert!(!profile.write(json!({"captions":{"appearance":style}})));
    assert_eq!(
        Captions::from_settings(&profile.read()).visuals,
        new.visuals
    );
}
