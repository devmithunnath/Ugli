use chrono::Utc;
use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    model::{
        SourceId,
        audio_mix::AudioMixSettings,
        project::Project,
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools,
};

fn ms(ms: i64) -> Time {
    Time(ms * (FLICKS_PER_SECOND / 1000))
}

fn make_doc() -> Document {
    let mut project = Project::new("Audio Mix Test".into(), "default".into());
    let duration = ms(10_000);
    project
        .add_source(Source {
            id: SourceId::new(),
            order: 0,
            path: PathBuf::from("/tmp/ugli-audiomix.mp4"),
            file_fingerprint: Fingerprint {
                size_bytes: 2048,
                modified_at: Utc::now(),
                duration,
            },
            duration,
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        })
        .unwrap();
    Document::empty(project)
}

#[test]
fn audio_mix_tools_validate_persist_and_build_ducking_filter() {
    let mut doc = make_doc();
    let initial = tools::execute_on_document(&mut doc, 1, "get_audio_mix", &json!({})).unwrap();
    assert!(!initial.mutated);
    assert_eq!(initial.payload["audioMix"]["micGainDb"], 0.0);
    assert_eq!(initial.payload["audioMix"]["systemGainDb"], -6.0);

    let updated = tools::execute_on_document(
        &mut doc,
        1,
        "set_audio_mix",
        &json!({
            "micGainDb": 2.5,
            "systemGainDb": -9.0,
            "systemAudioDuckingDb": -14.0,
            "captureSystemAudio": true
        }),
    )
    .unwrap();
    assert!(updated.mutated);
    assert_eq!(doc.project.audio_mix.mic_gain_db, 2.5);
    assert_eq!(doc.project.audio_mix.system_gain_db, -9.0);
    assert_eq!(doc.project.audio_mix.system_audio_ducking_db, -14.0);
    assert!(doc.project.audio_mix.capture_system_audio);

    let filter = doc.project.audio_mix.build_ffmpeg_mix_filter(true);
    assert!(filter.contains("sidechaincompress"));
    assert!(filter.contains("amix=inputs=2"));

    // Out-of-range gain must fail cleanly without mutating document
    let err =
        tools::execute_on_document(&mut doc, 2, "set_audio_mix", &json!({ "micGainDb": 42.0 }))
            .unwrap_err();
    assert_eq!(err.code, "invalid_arguments");
    assert_eq!(doc.project.audio_mix.mic_gain_db, 2.5);

    // Linear gain helper
    assert_eq!(AudioMixSettings::linear_gain(0.0, true), 0.0);
    assert!((AudioMixSettings::linear_gain(0.0, false) - 1.0).abs() < 1e-9);
}
