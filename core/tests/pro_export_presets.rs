use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf, process::Command};
use ugli_core::{
    export::presets::{ExportPresetId, ExportPresetSpec, recommend_preset_for_project},
    model::{
        SourceId,
        project::Project,
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools,
};
use uuid::Uuid;

fn ms(v: i64) -> Time {
    Time(v * (FLICKS_PER_SECOND / 1000))
}

fn bundled_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

#[test]
fn export_presets_recommend_hdr_and_encode_with_the_host_encoder() {
    let mut project = Project::new("HDR Export".into(), "default".into());
    let duration = ms(5000);
    project
        .add_source(Source {
            id: SourceId::new(),
            order: 0,
            path: std::env::temp_dir().join("iphone-hdr.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 8192,
                modified_at: Utc::now(),
                duration,
            },
            duration,
            frame_rate: FrameRate::new(60, 1).unwrap(),
            width: 3840,
            height: 2160,
            display_width: 3840,
            display_height: 2160,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: true,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        })
        .unwrap();
    let mut doc = Document::empty(project);

    assert_eq!(
        recommend_preset_for_project(&doc),
        ExportPresetId::Hdr10Bit4k60
    );

    let listed =
        tools::execute_on_document(&mut doc, 1, "list_export_presets", &json!({})).unwrap();
    assert_eq!(listed.payload["recommendedPresetId"], "hdr10_bit4k60");
    assert_eq!(listed.payload["presets"].as_array().unwrap().len(), 4);

    let hdr = ExportPresetSpec::by_id(ExportPresetId::Hdr10Bit4k60);
    let hdr_args = hdr.ffmpeg_encode_args();
    let expected_hevc = if cfg!(target_os = "macos") {
        "hevc_videotoolbox"
    } else {
        "libx265"
    };
    assert!(hdr_args.contains(&expected_hevc.to_owned()));
    assert!(hdr_args.contains(&"smpte2084".to_string()));
    assert!(hdr_args.contains(&"hvc1".to_string()));

    // Verify Social1080p host encoder args actually encode a real MP4 with bundled FFmpeg!
    let out_mp4 = std::env::temp_dir().join(format!("ugli-pro06-{}.mp4", Uuid::now_v7()));
    let preset = ExportPresetSpec::by_id(ExportPresetId::Social1080p);
    let mut cmd = Command::new(bundled_ffmpeg());
    cmd.args([
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
    ]);
    cmd.args(preset.ffmpeg_encode_args());
    cmd.arg(&out_mp4);
    let status = cmd.status().expect("ffmpeg must run");
    let _ = fs::remove_file(&out_mp4);
    assert!(status.success(), "Host export preset encode failed");
}
