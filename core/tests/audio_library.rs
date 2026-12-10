mod common;
use std::{fs, sync::Arc};
use ugli_core::{
    audio::library::{
        AudioClipKind, LIBRARY_SAMPLE_RATE, builtin_audio_library, ensure_library_wav,
    },
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    model::{audio_mix::AudioTrackClip, project::Project},
    project::{self, Document},
    time::FLICKS_PER_SECOND,
};

struct Silent;
impl EngineListener for Silent {
    fn on_event(&self, _: EngineEventBatch) {}
}

#[test]
fn builtin_audio_library_synthesizes_valid_audible_stereo_wavs() {
    let cache = std::env::temp_dir().join(format!("ugli-aud-lib-{}", uuid::Uuid::now_v7()));
    let tracks = builtin_audio_library();
    assert!(tracks.len() >= 22);
    assert!(tracks.iter().any(|t| t.kind == AudioClipKind::Music));
    let sfx_ids: Vec<&str> = tracks
        .iter()
        .filter(|t| t.kind == AudioClipKind::Sfx)
        .map(|t| t.id.as_str())
        .collect();
    for expected in [
        "sfx_whoosh",
        "sfx_cinematic_whoosh",
        "sfx_riser",
        "sfx_metal_hit",
        "sfx_old_flash",
        "sfx_quick_flash",
        "sfx_camera_click",
        "sfx_digital_text",
        "sfx_nextel",
        "sfx_pop",
        "sfx_shine",
        "sfx_chime",
        "sfx_night_vision",
        "sfx_counter",
        "sfx_bicycle_chain",
        "sfx_8bit_talking",
    ] {
        assert!(
            sfx_ids.contains(&expected),
            "missing expected SFX `{expected}` in builtin_audio_library"
        );
    }

    for track in &tracks {
        let wav_path = ensure_library_wav(&track.id, &cache).expect("synthesize track");
        let bytes = fs::read(&wav_path).expect("read wav");
        assert!(bytes.len() > 44);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let channels = u16::from_le_bytes([bytes[22], bytes[23]]);
        let sample_rate = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        assert_eq!(channels, 2);
        assert_eq!(sample_rate, LIBRARY_SAMPLE_RATE);

        // Verify audio is genuinely audible (non-silent) and never clips full-scale
        let pcm = &bytes[44..];
        let mut sum_sq = 0.0_f64;
        let mut peak = 0i16;
        let sample_count = pcm.len() / 2;
        for chunk in pcm.as_chunks::<2>().0 {
            let s = i16::from_le_bytes(*chunk);
            peak = peak.max(s.saturating_abs());
            let norm = f64::from(s) / f64::from(i16::MAX);
            sum_sq += norm * norm;
        }
        let rms = (sum_sq / sample_count.max(1) as f64).sqrt();
        assert!(rms > 0.01, "track {} RMS too quiet ({rms})", track.id);
        assert!(peak < i16::MAX, "track {} clipped ({peak})", track.id);
    }

    fs::remove_dir_all(cache).unwrap();
}

#[test]
fn audio_clips_crud_projection_persistence_and_undo_redo() {
    let path = std::env::temp_dir().join(format!("{}.ugli", uuid::Uuid::now_v7()));
    let mut p = Project::new("Audio Track Test".into(), "natural".into());
    let src = common::source(0, 12 * FLICKS_PER_SECOND);
    p.add_source(src).unwrap();
    project::save(&path, &Document::empty(p)).unwrap();

    let engine = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();

    // List library (music + SFX category filtering)
    let lib: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "list_audio_library".into(),
                serde_json::json!({ "kind": "music" }).to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert!(lib["count"].as_u64().unwrap() >= 6);

    let sfx_transitions: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "list_audio_library".into(),
                serde_json::json!({ "kind": "sfx", "category": "Camera & Flash" }).to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sfx_transitions["count"].as_u64().unwrap(), 3);
    assert!(
        sfx_transitions["sfxCategories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("Transitions"))
    );

    // Add music clip from built-in library
    let added: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "add_audio_clip".into(),
                serde_json::json!({
                    "libraryId": "lofi_drift",
                    "startMs": 0,
                    "endMs": 12000,
                    "gainDb": -15.0,
                    "duckingDb": -10.0
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let clip_id = added["audioClip"]["id"].as_str().unwrap().to_string();
    let asset_path = added["audioClip"]["assetPath"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(std::path::Path::new(&asset_path).is_file());

    // Projected on EngineSnapshot
    let snap = engine.snapshot().unwrap();
    let projected: Vec<AudioTrackClip> =
        serde_json::from_str(&snap.project.audio_clips_json).unwrap();
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].id, clip_id);
    assert_eq!(projected[0].title, "Lo-Fi Drift");

    // Add an SFX clip
    let sfx: serde_json::Value = serde_json::from_str(
        &engine
            .execute_tool_json(
                "add_audio_clip".into(),
                serde_json::json!({
                    "libraryId": "sfx_whoosh",
                    "startMs": 4000
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let sfx_id = sfx["audioClip"]["id"].as_str().unwrap().to_string();

    // Update music gain & mute
    engine
        .execute_tool_json(
            "update_audio_clip".into(),
            serde_json::json!({
                "id": clip_id,
                "gainDb": -18.0,
                "muted": true
            })
            .to_string(),
        )
        .unwrap();

    // Save and reopen verifies persistence
    engine
        .save_project(path.to_string_lossy().into_owned())
        .unwrap();
    let reopened = Engine::open_project(
        "/tmp".into(),
        path.to_string_lossy().into_owned(),
        Arc::new(Silent),
    )
    .unwrap();
    let reloaded: Vec<AudioTrackClip> =
        serde_json::from_str(&reopened.snapshot().unwrap().project.audio_clips_json).unwrap();
    assert_eq!(reloaded.len(), 2);
    assert!(
        reloaded
            .iter()
            .any(|c| c.id == clip_id && c.muted && (c.gain_db - (-18.0)).abs() < 0.01)
    );
    assert!(
        reloaded
            .iter()
            .any(|c| c.id == sfx_id && c.kind == AudioClipKind::Sfx)
    );

    // Delete SFX + Undo restores it
    engine
        .execute_tool_json(
            "delete_audio_clip".into(),
            serde_json::json!({ "id": sfx_id }).to_string(),
        )
        .unwrap();
    let after_del: Vec<AudioTrackClip> =
        serde_json::from_str(&engine.snapshot().unwrap().project.audio_clips_json).unwrap();
    assert_eq!(after_del.len(), 1);
    engine.undo_review(false).unwrap();
    let after_undo: Vec<AudioTrackClip> =
        serde_json::from_str(&engine.snapshot().unwrap().project.audio_clips_json).unwrap();
    assert_eq!(after_undo.len(), 2);

    fs::remove_dir_all(path).unwrap();
}
