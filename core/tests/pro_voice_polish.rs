use serde_json::json;
use std::{path::PathBuf, process::Command};
use ugli_core::{
    model::{audio_mix::LoudnormMeasurement, project::Project},
    project::Document,
    tools,
};

fn bundled_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

#[test]
fn voice_polish_builds_valid_two_pass_loudnorm_filter_and_runs_in_bundled_ffmpeg() {
    let mut doc = Document::empty(Project::new("Voice Polish".into(), "default".into()));
    let res = tools::execute_on_document(
        &mut doc,
        1,
        "set_voice_polish",
        &json!({
            "enabled": true,
            "noiseReduction": 0.5,
            "voiceIsolation": true,
            "targetLufs": -14.0,
            "truePeakDbtp": -1.0
        }),
    )
    .unwrap();
    assert!(res.mutated);

    let pass1 = doc.project.voice_polish.build_ffmpeg_filter(None).unwrap();
    assert!(pass1.contains("afftdn"));
    assert!(pass1.contains("loudnorm=I=-14.0"));

    // Verify bundled LGPL FFmpeg executes the exact generated filter chain cleanly!
    let status = Command::new(bundled_ffmpeg())
        .args([
            "-hide_banner",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-af",
            &pass1,
            "-f",
            "null",
            "-",
        ])
        .status()
        .expect("ffmpeg must run");
    assert!(
        status.success(),
        "voice polish pass-1 filter failed in ffmpeg"
    );

    let pass2 = doc
        .project
        .voice_polish
        .build_ffmpeg_filter(Some(&LoudnormMeasurement {
            measured_i: -22.5,
            measured_lra: 6.0,
            measured_tp: -12.0,
            measured_thresh: -33.0,
            offset: 0.4,
        }))
        .unwrap();
    assert!(pass2.contains("linear=true"));
}
