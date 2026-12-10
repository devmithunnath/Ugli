#[path = "common/encoding.rs"]
mod encoding;

use serde_json::json;
use std::{fs, path::PathBuf, process::Command};
use ugli_core::{
    model::project::Project,
    project::Document,
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-ver04-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bundled_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

#[test]
fn verify_export_file_passes_clean_mp4_and_flags_black_frame_mp4() {
    let dir = TempDir::new();
    let ffmpeg = bundled_ffmpeg();

    // 1. Render a clean 2s colorful video with audible -16 dB sine tone using LGPL h264_videotoolbox.
    let good_mp4 = dir.path().join("clean_export.mp4");
    let status = Command::new(&ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-af",
            "volume=-4dB",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "1200k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-shortest",
        ])
        .arg(&good_mp4)
        .status()
        .expect("ffmpeg must run");
    assert!(status.success(), "clean fixture ffmpeg render failed");

    let mut doc = Document::empty(Project::new("QC Test".into(), "default".into()));
    let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources");
    let ctx = ToolContext {
        resources: Some(&resources),
        ..ToolContext::default()
    };

    let good_report = tools::execute_with_context(
        &mut doc,
        1,
        "verify_export_file",
        &json!({
            "filePath": good_mp4.to_string_lossy(),
            "expectedDurationMs": 2000,
            "maxAvDeltaMs": 100
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        good_report.payload["status"], "passed",
        "report={}",
        good_report.payload
    );
    assert!(
        good_report.payload["blackSegments"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 2. Render a 2s all-black video and confirm QC flags `black_frames` and fails!
    let black_mp4 = dir.path().join("black_export.mp4");
    let status2 = Command::new(&ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=640x360:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-af",
            "volume=-4dB",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "800k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&black_mp4)
        .status()
        .expect("ffmpeg must run");
    assert!(status2.success(), "black fixture ffmpeg render failed");

    let black_report = tools::execute_with_context(
        &mut doc,
        1,
        "verify_export_file",
        &json!({
            "filePath": black_mp4.to_string_lossy(),
            "maxBlackDurationMs": 400
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(black_report.payload["status"], "failed");
    assert!(
        !black_report.payload["blackSegments"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
