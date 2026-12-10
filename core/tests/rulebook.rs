mod common;
use std::{fs, path::PathBuf};
use ugli_core::{
    audio::silence::SilenceMap,
    model::{piece::PieceAddress, word::Word},
    rulebook::{KeepWord, Rulebook, RulebookError, RulebookStore, Tightness},
    rules,
    time::{FLICKS_PER_SECOND as FPS, Time},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("ugli-rulebook-{}", uuid::Uuid::now_v7())))
    }
    fn store(&self) -> RulebookStore {
        RulebookStore::new(self.0.clone())
    }
    fn path(&self) -> PathBuf {
        self.0.join("default.json")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn first_launch_roundtrip_normalizes_words_and_keeps_all_preferences() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let loaded = store.load_default().unwrap();
    assert!(loaded.created);
    assert!(loaded.recovered_backup.is_none());
    let mut book = loaded.rulebook;
    book.name = " My pacing ".into();
    book.tightness = Tightness::Relaxed;
    book.pause_threshold_flicks = Some(FPS * 2);
    book.target_length_flicks = Some(FPS * 60);
    book.ai_rules = "Keep my jokes.\nPreserve the examples.".into();
    book.filler_words = vec![" UM! ".into(), "um".into(), "actually".into()];
    book.keep_words = vec![
        KeepWord {
            word: "SO,".into(),
            only_at_sentence_start: true,
        },
        KeepWord {
            word: "so".into(),
            only_at_sentence_start: false,
        },
    ];
    let saved = store.save(&book).unwrap();
    assert_eq!(saved.name, "My pacing");
    assert_eq!(saved.filler_words, ["um", "actually"]);
    assert_eq!(
        saved.keep_words,
        [KeepWord {
            word: "so".into(),
            only_at_sentence_start: false
        }]
    );
    drop(store);
    let reopened = fixture.store().load_default().unwrap();
    assert_eq!(reopened.rulebook, saved);
    assert!(!reopened.created);
    assert_eq!(
        fs::read_dir(&fixture.0).unwrap().count(),
        1,
        "No temporary files left after save"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(fixture.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn corrupt_and_invalid_files_are_preserved_byte_for_byte_before_recovery() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.load_default().unwrap();
    let invalids = vec![
        b"{broken\n".to_vec(),
        br#"{"schema_version":1}"#.to_vec(),
        {
            let mut value = serde_json::to_value(Rulebook::default()).unwrap();
            value["pause_threshold_flicks"] = (-1).into();
            serde_json::to_vec(&value).unwrap()
        },
    ];
    let mut backups = vec![];
    for bytes in invalids {
        fs::write(fixture.path(), &bytes).unwrap();
        assert!(
            store.save(&Rulebook::default()).is_err(),
            "Save must not destroy invalid original before recovery"
        );
        assert_eq!(fs::read(fixture.path()).unwrap(), bytes);
        let recovered = store.load_default().unwrap();
        let backup = recovered.recovered_backup.unwrap();
        assert_eq!(fs::read(&backup).unwrap(), bytes);
        assert_eq!(recovered.rulebook, Rulebook::default());
        assert!(!backups.contains(&backup));
        backups.push(backup);
        assert!(store.load_default().unwrap().recovered_backup.is_none());
    }
    assert!(backups.iter().all(|p| p.exists()));
}

#[test]
fn future_version_path_escape_and_nonfiles_are_never_replaced() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.load_default().unwrap();
    let future = br#"{"schema_version":99,"a_future_shape":true}"#;
    fs::write(fixture.path(), future).unwrap();
    assert_eq!(
        store.load_default().unwrap_err(),
        RulebookError::NewerVersion
    );
    assert_eq!(
        store.save(&Rulebook::default()).unwrap_err(),
        RulebookError::NewerVersion
    );
    assert_eq!(fs::read(fixture.path()).unwrap(), future);
    assert_eq!(
        store.load("../outside").unwrap_err(),
        RulebookError::Invalid
    );
    fs::remove_file(fixture.path()).unwrap();
    fs::create_dir(fixture.path()).unwrap();
    assert_eq!(store.load_default().unwrap_err(), RulebookError::Storage);
    assert_eq!(
        store.save(&Rulebook::default()).unwrap_err(),
        RulebookError::Storage
    );
    assert!(fixture.path().is_dir());
}

#[test]
fn invalid_input_cannot_change_previous_valid_file() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.load_default().unwrap();
    let before = fs::read(fixture.path()).unwrap();
    for mutate in [
        |b: &mut Rulebook| b.filler_words = vec!["you know".into()],
        |b: &mut Rulebook| {
            b.keep_words = vec![KeepWord {
                word: "!!!".into(),
                only_at_sentence_start: false,
            }]
        },
        |b: &mut Rulebook| b.target_length_flicks = Some(0),
        |b: &mut Rulebook| b.pause_threshold_flicks = Some(-1),
        |b: &mut Rulebook| b.id = "../../other".into(),
        |b: &mut Rulebook| b.schema_version = 0,
        |b: &mut Rulebook| b.name = "\n".into(),
    ] {
        let mut invalid = Rulebook::default();
        mutate(&mut invalid);
        assert!(store.save(&invalid).is_err());
        assert_eq!(fs::read(fixture.path()).unwrap(), before);
    }
}

#[test]
fn presets_generate_different_safe_cuts_and_explicit_override_wins() {
    let source = common::source(0, FPS * 10);
    let silence = SilenceMap {
        duration: source.duration,
        loudness_dbfs: vec![],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -10.0,
        ranges: vec![common::range(FPS, FPS * 2), common::range(FPS * 4, FPS * 6)],
    };
    let word = Word::new(
        "UM!".into(),
        common::range(FPS * 7, FPS * 8),
        source.id,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    let mut pause_results = vec![];
    let mut filler_results = vec![];
    for preset in [Tightness::Tight, Tightness::Normal, Tightness::Relaxed] {
        let mut book = Rulebook {
            tightness: preset,
            pause_threshold_flicks: None,
            ..Rulebook::default()
        };
        let rules = book.rules().unwrap();
        let pauses = rules::pauses(&source, &silence, &rules);
        assert!(!pauses.is_empty());
        pause_results.push(pauses);
        filler_results.push(rules::fillers(&source, std::slice::from_ref(&word), &rules));
        book.pause_threshold_flicks = Some(FPS * 3);
        assert!(rules::pauses(&source, &silence, &book.rules().unwrap()).is_empty());
        book.pause_threshold_flicks = None;
        assert_eq!(book.rules().unwrap().pause_threshold, rules.pause_threshold);
    }
    assert_eq!(
        pause_results.iter().map(Vec::len).collect::<Vec<_>>(),
        [2, 2, 1]
    );
    assert!(pause_results[0][0].range.duration() > pause_results[1][0].range.duration());
    assert!(filler_results[0][0].range.duration() > filler_results[1][0].range.duration());
    assert!(filler_results[1][0].range.duration() > filler_results[2][0].range.duration());
    let normal = Rulebook::default().rules().unwrap();
    let current = rules::Rules::default();
    assert_eq!(normal.pause_threshold, current.pause_threshold);
    assert_eq!(normal.pause_left, current.pause_left);
    assert_eq!(normal.safety_gap, current.safety_gap);
    assert_eq!(normal.minimum_cut, current.minimum_cut);
    assert_eq!(normal.fillers, current.fillers);
    assert_eq!(normal.keep, current.keep);
    assert_eq!(normal.pause_threshold, Time(FPS / 2));
}

#[test]
fn oversized_corruption_is_streamed_to_backup_without_truncation() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.load_default().unwrap();
    let bytes = vec![b'x'; 1024 * 1024 + 19];
    fs::write(fixture.path(), &bytes).unwrap();
    let backup = store.load_default().unwrap().recovered_backup.unwrap();
    assert_eq!(fs::read(backup).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn symbolic_links_do_not_overwrite_their_target() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.0).unwrap();
    let target = fixture.0.join("original.json");
    fs::write(&target, b"original").unwrap();
    std::os::unix::fs::symlink(&target, fixture.path()).unwrap();
    assert_eq!(
        fixture.store().load_default().unwrap_err(),
        RulebookError::Storage
    );
    assert_eq!(
        fixture.store().save(&Rulebook::default()).unwrap_err(),
        RulebookError::Storage
    );
    assert_eq!(fs::read(target).unwrap(), b"original");
}
