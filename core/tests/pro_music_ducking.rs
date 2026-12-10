use serde_json::json;
use ugli_core::{
    audio::silence::{SilenceMap, WINDOWS_PER_SECOND},
    model::{audio_mix::compute_speech_ducking_envelope, project::Project},
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools,
};

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

#[test]
fn music_track_tools_and_speech_envelope_ducking_work_deterministically() {
    let mut doc = Document::empty(Project::new("Music Ducking".into(), "default".into()));
    let added = tools::execute_on_document(
        &mut doc,
        1,
        "set_music_track",
        &json!({
            "assetPath": "/tmp/lofi-bed.mp3",
            "baseGainDb": -12.0,
            "duckingDb": -10.0,
            "fadeInMs": 500,
            "fadeOutMs": 500
        }),
    )
    .unwrap();
    assert!(added.mutated);
    let track = doc.project.music_track.as_ref().unwrap();

    // 0..3000ms speech, 3000..5000ms silence, 5000..8000ms speech
    let silence = SilenceMap {
        duration: ms(8000),
        loudness_dbfs: vec![-16.0; 8 * WINDOWS_PER_SECOND as usize],
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -16.0,
        ranges: vec![TimeRange::new(ms(3000), ms(5000)).unwrap()],
    };
    let env = compute_speech_ducking_envelope(&silence, track, 500);
    let during_speech = env.iter().find(|k| k.time_ms == 1500).unwrap();
    let during_silence = env.iter().find(|k| k.time_ms == 4000).unwrap();
    assert!(during_speech.speech_active);
    assert!(!during_silence.speech_active);
    assert!((during_speech.gain_db - (-22.0)).abs() < 0.01);
    assert!((during_silence.gain_db - (-12.0)).abs() < 0.01);

    let cleared = tools::execute_on_document(&mut doc, 2, "clear_music_track", &json!({})).unwrap();
    assert!(cleared.mutated);
    assert!(doc.project.music_track.is_none());
}
