//! Batch T3 Verification:
//! - Zero-token Rust macros inside `apply_project_edits`: `add_animation_preset`, `add_zoom(focus: "auto_face")`,
//!   anchored SFX, compact receipts (`created`)
//! - Unified 1-call `run_qa_and_physics`
//! - `inspect_visuals(mode: "change_keyframes", focusRangeMs: [0, 5000])` with default `includeBase64: false`
//! - Full 4-call E2E viral polish on a real 9:16 FFmpeg MP4 fixture: <= 4 calls, <= 12 KB combined JSON I/O,
//!   all QA gates pass, valid rendered storyboard JPEG, and verified MP4 export!
#[path = "common/encoding.rs"]
mod encoding;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile},
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{self, Document},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    transcribe::sentences,
};

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-t3-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg_bin() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

fn generate_real_9x16_mp4(dir: &Path) -> PathBuf {
    let mp4 = dir.join("talking_head_9x16.mp4");
    let status = Command::new(ffmpeg_bin())
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=540x960:rate=30:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=6",
            "-af",
            "volume=0.45",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "1800k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ])
        .arg(&mp4)
        .status()
        .expect("ffmpeg create test mp4");
    assert!(status.success());
    mp4
}

fn create_real_fixture(dir: &Path) -> (PathBuf, String) {
    let mp4 = generate_real_9x16_mp4(dir);
    let pkg = dir.join("t3_viral_reel.ugli");
    let mut p = Project::new("T3 Viral Polish".into(), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(6 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: mp4.clone(),
        file_fingerprint: Fingerprint {
            size_bytes: std::fs::metadata(&mp4).unwrap().len(),
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 540,
        height: 960,
        display_width: 540,
        display_height: 960,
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
    };
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);
    let make_word = |idx: u32, s: i64, e: i64, t: &str| {
        Word::new(
            t.into(),
            TimeRange::new(
                Time(s * (FLICKS_PER_SECOND / 1000)),
                Time(e * (FLICKS_PER_SECOND / 1000)),
            )
            .unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: idx,
            },
        )
    };
    let built = sentences::build(
        doc.project.sources(),
        &[
            make_word(0, 400, 1200, "Ship"),
            make_word(1, 1400, 2200, "faster"),
            make_word(2, 2700, 3600, "with"),
            make_word(3, 3800, 4800, "Ugli."),
        ],
        &[],
    )
    .unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&pkg, &doc).unwrap();
    (pkg, sid.as_uuid().to_string())
}

fn call_compact_measured(name: &str, args: Value, total_io_bytes: &mut usize) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    });
    *total_io_bytes += serde_json::to_string(&req).unwrap().len();
    let resp = handle_jsonrpc_with_profile(req, McpProfile::Compact).unwrap();
    *total_io_bytes += serde_json::to_string(&resp).unwrap().len();
    assert_ne!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "compact tool {name} failed: {resp}"
    );
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(txt).unwrap()
}

#[test]
fn four_call_e2e_viral_polish_under_12kb_with_real_mp4_verification() {
    let tmp = TempDirGuard::new();
    let (pkg, src_id) = create_real_fixture(tmp.path());
    let pkg_str = pkg.to_string_lossy().to_string();

    let mut total_io = 0usize;

    // Call 1: 1-call project bootstrap
    let brief = call_compact_measured(
        "get_editing_brief",
        json!({ "project": pkg_str }),
        &mut total_io,
    );
    assert_eq!(brief["sources"].as_array().unwrap().len(), 1);

    // Call 2: 1 atomic full-domain edit using zero-token macros!
    let edit = call_compact_measured(
        "apply_project_edits",
        json!({
            "project": pkg_str,
            "operations": [
                { "op": "split_clip", "sourceId": src_id, "atMs": 2500.0 },
                { "op": "set_transition", "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "audioLeadInMs": 200, "label": "seam0" },
                {
                    "op": "add_animation_preset",
                    "template": "hook_title_card",
                    "title": "SHIP FASTER",
                    "eyebrow": "UGLI 0.20",
                    "startMs": 150,
                    "endMs": 2100,
                    "placement": "auto",
                    "label": "hook_card"
                },
                {
                    "op": "add_zoom",
                    "startMs": 2600.0,
                    "endMs": 5400.0,
                    "startScale": 1.0,
                    "endScale": 1.14,
                    "focus": "auto_face",
                    "label": "auto_drift"
                },
                { "op": "set_voice_polish", "enabled": true, "voiceIsolation": true, "targetLufs": -14.0, "truePeakDbtp": -1.0 },
                { "op": "add_audio_clip", "libraryId": "upbeat_creator", "startMs": 0, "endMs": 5500, "gainDb": -22.0, "duckingDb": -10.0, "endMode": "musical_sting", "label": "bed" },
                { "op": "add_audio_clip", "libraryId": "sfx_whoosh_soft", "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -100 }, "gainDb": -10.0, "label": "whoosh" }
            ]
        }),
        &mut total_io,
    );
    assert_eq!(edit["applied"].as_u64(), Some(7));
    assert!(edit["created"].as_array().unwrap().len() >= 4);

    // Call 3: Unified 1-call QA (seams + Reels HUD visuals + audio mix with autoRepair)
    let qa = call_compact_measured(
        "run_qa_and_physics",
        json!({ "project": pkg_str, "platform": "reels", "autoRepair": true }),
        &mut total_io,
    );
    assert_eq!(qa["seams"]["passed"].as_bool(), Some(true), "qa={qa}");
    assert_eq!(qa["visuals"]["passed"].as_bool(), Some(true), "qa={qa}");
    assert_eq!(qa["audioMix"]["passed"].as_bool(), Some(true), "qa={qa}");
    assert_eq!(qa["status"].as_str(), Some("passed"), "qa={qa}");

    // Call 4: Token-smart visual check (`change_keyframes` + `focusRangeMs`, default `includeBase64: false`)
    let vis = call_compact_measured(
        "inspect_visuals",
        json!({
            "project": pkg_str,
            "mode": "change_keyframes",
            "clock": "source",
            "focusRangeMs": [0, 5000]
        }),
        &mut total_io,
    );
    let tiles = vis["tiles"].as_array().unwrap();
    assert!(
        !tiles.is_empty() && tiles.len() <= 6,
        "tiles={}",
        tiles.len()
    );
    assert!(
        vis.get("base64").is_none(),
        "default includeBase64 must be false"
    );
    let sheet_path = PathBuf::from(vis["path"].as_str().unwrap());
    assert!(sheet_path.is_file(), "storyboard JPEG must exist on disk");
    let jpeg_bytes = std::fs::read(&sheet_path).unwrap();
    assert!(
        jpeg_bytes.starts_with(&[0xFF, 0xD8]),
        "valid JPEG signature"
    );

    eprintln!(
        "[Batch T3 4-call E2E] combined JSON I/O = {} bytes (~{} tokens), {} change_keyframes tiles",
        total_io,
        total_io / 4,
        tiles.len()
    );
    assert!(
        total_io <= 12 * 1024,
        "4-call E2E combined JSON I/O must be <= 12 KB, got {} bytes",
        total_io
    );

    // Bonus: render quick preview MP4 and verify with `export_media(action: "verify")` (`verify_export_file`)!
    let mut extra = 0usize;
    let preview = call_compact_measured(
        "inspect_visuals",
        json!({ "project": pkg_str, "mode": "quick_preview", "params": { "maxDimension": 540 } }),
        &mut extra,
    );
    let mp4_out = preview["path"].as_str().unwrap();
    let verified = call_compact_measured(
        "export_media",
        json!({ "project": pkg_str, "action": "verify", "filePath": mp4_out }),
        &mut extra,
    );
    assert_eq!(
        verified["status"].as_str(),
        Some("passed"),
        "verified={verified}"
    );
}
