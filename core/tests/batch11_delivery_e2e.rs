//! Phase 2 Batch 11 End-to-End Acceptance Test:
//! "1-shot viral launch reel" combining Phase 1 + Phase 2 tools against a real
//! FFmpeg-generated 9:16 H.264/AAC MP4 fixture.
#[path = "common/encoding.rs"]
mod encoding;

use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use ugli_core::{
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
    transcribe::sentences,
};

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-batch11-{}", uuid::Uuid::now_v7()));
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

/// Generate a real 6-second 9:16 (540x960) H.264/AAC MP4 with crisp geometric shapes
/// (so Laplacian sharpness is strongly positive) and speech-like modulated audio.
fn generate_test_reel_mp4(dir: &Path) -> PathBuf {
    let mp4 = dir.join("launch_reel_raw.mp4");
    let ffmpeg = ffmpeg_bin();
    let status = Command::new(&ffmpeg)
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
            "volume=0.25",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "2000k",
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
        .expect("launch ffmpeg to create test reel MP4");
    assert!(status.success(), "ffmpeg failed to create test reel MP4");
    assert!(mp4.is_file());
    mp4
}

fn make_reel_doc(mp4_path: &Path) -> (Document, String) {
    let mut project = Project::new("Phase 2 Viral Launch Reel".into(), "default".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(6 * FLICKS_PER_SECOND);
    let size_bytes = std::fs::metadata(mp4_path)
        .map(|m| m.len())
        .unwrap_or(100_000);
    let src = Source {
        id: sid,
        order: 0,
        path: mp4_path.to_path_buf(),
        file_fingerprint: Fingerprint {
            size_bytes,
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
    let src_id = sid.as_uuid().to_string();
    project.add_source(src).unwrap();
    let mut doc = Document::empty(project);
    let make_word = |idx: u32, start_ms: i64, end_ms: i64, text: &str| {
        Word::new(
            text.into(),
            TimeRange::new(
                Time(start_ms * (FLICKS_PER_SECOND / 1000)),
                Time(end_ms * (FLICKS_PER_SECOND / 1000)),
            )
            .unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: idx,
            },
        )
    };
    let raw_words = vec![
        make_word(0, 400, 1100, "Ship"),
        make_word(1, 1300, 2100, "ten"),
        make_word(2, 2600, 3500, "times"),
        make_word(3, 3700, 4600, "faster"),
    ];
    let built = sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    (doc, src_id)
}

#[test]
fn one_shot_viral_launch_reel_e2e_delivery() {
    let tmp = TempDirGuard::new();
    let cache_dir = tmp.path().join("cache");
    let mp4 = generate_test_reel_mp4(tmp.path());
    let (mut doc, src_id) = make_reel_doc(&mp4);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        ..ToolContext::default()
    };
    let mut rev = 1u64;

    // 1. Agent "Eyes & Ears": inspect framing + speech energy + music beats.
    let framing = execute_with_context(
        &mut doc,
        rev,
        "get_subject_framing",
        &json!({ "sampleIntervalMs": 2000 }),
        &ctx,
    )
    .expect("get_subject_framing");
    assert!(!framing.mutated);
    assert!(
        !framing.payload["framing"]["freeZones"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let energy = execute_with_context(
        &mut doc,
        rev,
        "get_speech_energy",
        &json!({ "clock": "edited", "topN": 3 }),
        &ctx,
    )
    .expect("get_speech_energy");
    assert!(!energy.mutated);
    assert!(energy.payload["words"].as_array().unwrap().len() == 4);

    let beats = execute_with_context(
        &mut doc,
        rev,
        "get_audio_beats",
        &json!({ "libraryId": "upbeat_creator" }),
        &ctx,
    )
    .expect("get_audio_beats");
    assert!(!beats.mutated);
    assert!(beats.payload["bpm"].as_f64().unwrap() > 80.0);

    // 2. ONE atomic `apply_project_edits` v2 call applying full Phase 1 + Phase 2 polish:
    //    split + J-cut transition + hook_title_card + Ken Burns camera drift + speed ramp
    //    + musical_sting music bed + seam-anchored SFX + voice polish + outro slate.
    let batch = execute_with_context(
        &mut doc,
        rev,
        "apply_project_edits",
        &json!({
            "expectedRevision": rev,
            "idempotencyKey": "e2e-viral-launch-reel-v1",
            "label": "1-shot viral launch reel polish",
            "operations": [
                { "op": "split_clip", "sourceId": src_id, "atMs": 2500.0 },
                { "op": "set_transition", "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "audioLeadInMs": 220, "label": "hook_jcut" },
                {
                    "op": "apply_animation_template",
                    "template": "hook_title_card",
                    "sourceId": src_id,
                    "startMs": 100,
                    "endMs": 2100,
                    "title": "SHIP 10X FASTER",
                    "eyebrow": "UGLI 0.19"
                },
                {
                    "op": "add_zoom",
                    "sourceId": src_id,
                    "startMs": 2500.0,
                    "endMs": 5500.0,
                    "scale": 1.15,
                    "focusX": 0.52,
                    "focusY": 0.38,
                    "startScale": 1.0,
                    "endScale": 1.15,
                    "startFocusX": 0.45,
                    "startFocusY": 0.42,
                    "endFocusX": 0.52,
                    "endFocusY": 0.38,
                    "label": "hero_drift"
                },
                {
                    "op": "set_clip_speed",
                    "sourceId": src_id,
                    "startMs": 4500,
                    "endMs": 5500,
                    "rate": 1.25,
                    "audioMode": "pitch_preserved"
                },
                {
                    "op": "add_audio_clip",
                    "libraryId": "upbeat_creator",
                    "startMs": 0,
                    "endMs": 5800,
                    "gainDb": -14.0,
                    "duckingDb": -10.0,
                    "endMode": "musical_sting",
                    "label": "launch_bed"
                },
                {
                    "op": "add_audio_clip",
                    "libraryId": "sfx_whoosh_soft",
                    "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -120 },
                    "gainDb": -9.0,
                    "label": "seam_whoosh"
                },
                {
                    "op": "set_voice_polish",
                    "enabled": true,
                    "voiceIsolation": true,
                    "targetLufs": -14.0,
                    "truePeakDbtp": -1.0
                },
                {
                    "op": "add_slate_clip",
                    "position": "end",
                    "durationMs": 1200,
                    "title": "TRY UGLI FREE",
                    "subtitle": "ugli.app"
                }
            ]
        }),
        &ctx,
    )
    .expect("atomic 1-shot viral launch reel batch");
    assert!(batch.mutated);
    rev += 1;
    let receipts = batch.payload["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 9);
    // Grab the hook animation ID from the receipt for review-note resolution later.
    let hook_anim_id = doc
        .project
        .animations
        .first()
        .expect("hook animation created")
        .id
        .clone();

    // 3. Automated QA: visual composition (Reels HUD safe zones), cut seams, audio mix + autoRepair.
    let visual_qa = execute_with_context(
        &mut doc,
        rev,
        "verify_visual_composition",
        &json!({ "platform": "reels" }),
        &ctx,
    )
    .expect("verify_visual_composition");
    assert_eq!(visual_qa.payload["platform"].as_str(), Some("reels"));

    let seam_qa = execute_with_context(&mut doc, rev, "verify_cut_seams", &json!({}), &ctx)
        .expect("verify_cut_seams");
    assert!(seam_qa.payload.is_object());

    let audio_qa = execute_with_context(
        &mut doc,
        rev,
        "verify_audio_mix",
        &json!({ "autoRepair": true }),
        &ctx,
    )
    .expect("verify_audio_mix");
    assert!(audio_qa.payload["passed"].as_bool().is_some());
    if audio_qa.mutated {
        rev += 1;
    }

    // 4. Fast draft quick preview MP4 + cache deduplication check.
    let t0 = Instant::now();
    let preview1 = execute_with_context(
        &mut doc,
        rev,
        "render_quick_preview",
        &json!({ "maxDimension": 540, "includeAudio": true }),
        &ctx,
    )
    .expect("render_quick_preview cold");
    let cold_ms = t0.elapsed().as_millis();
    assert!(!preview1.mutated);
    assert_eq!(preview1.payload["cached"].as_bool(), Some(false));
    let preview_path = PathBuf::from(preview1.payload["path"].as_str().unwrap());
    assert!(preview_path.is_file());
    assert!(std::fs::metadata(&preview_path).unwrap().len() > 10_000);
    eprintln!(
        "[Batch 11 E2E] render_quick_preview cold latency: {}ms (reported {}ms), file: {}",
        cold_ms,
        preview1.payload["renderMs"].as_u64().unwrap_or(0),
        preview_path.display()
    );

    let preview2 = execute_with_context(
        &mut doc,
        rev,
        "render_quick_preview",
        &json!({ "maxDimension": 540, "includeAudio": true }),
        &ctx,
    )
    .expect("render_quick_preview warm cache");
    assert_eq!(preview2.payload["cached"].as_bool(), Some(true));
    assert_eq!(preview2.payload["path"], preview1.payload["path"]);

    // 5. Cover frame finder + policy-gated export_cover_frame (PNG & JPEG).
    let covers = execute_with_context(
        &mut doc,
        rev,
        "find_best_cover_frame",
        &json!({ "topK": 3 }),
        &ctx,
    )
    .expect("find_best_cover_frame");
    let candidates = covers.payload["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty());
    let best_time_ms = candidates[0]["editedTimeMs"].as_f64().unwrap();
    assert!(candidates[0]["score"].as_f64().unwrap() > 0.0);

    // Must reject when confirmExport is false.
    let denied = execute_with_context(
        &mut doc,
        rev,
        "export_cover_frame",
        &json!({ "timeMs": best_time_ms, "confirmExport": false }),
        &ctx,
    );
    assert!(
        denied.is_err(),
        "export_cover_frame must require confirmExport: true"
    );

    let png_out = tmp.path().join("launch-cover.png");
    let exported_png = execute_with_context(
        &mut doc,
        rev,
        "export_cover_frame",
        &json!({
            "timeMs": best_time_ms,
            "confirmExport": true,
            "format": "png",
            "outputPath": png_out.to_string_lossy(),
            "titleOverlay": { "headline": "SHIP 10X FASTER", "accentHex": "#FF5500" }
        }),
        &ctx,
    )
    .expect("export_cover_frame PNG");
    assert_eq!(exported_png.payload["width"].as_u64(), Some(1080));
    assert_eq!(exported_png.payload["height"].as_u64(), Some(1920));
    let png_bytes = std::fs::read(&png_out).unwrap();
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "valid PNG signature"
    );

    // 6. Timestamped Review Notes loop: creator drops note -> agent lists -> patches animation -> resolves note.
    let added_note = execute_with_context(
        &mut doc,
        rev,
        "add_review_note",
        &json!({
            "editedTimeMs": 900.0,
            "elementId": hook_anim_id,
            "author": "creator",
            "text": "Punch up the hook headline slightly and make it pop"
        }),
        &ctx,
    )
    .expect("add_review_note");
    assert!(added_note.mutated);
    rev += 1;
    let note_id = added_note.payload["note"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let open_notes = execute_with_context(
        &mut doc,
        rev,
        "list_review_notes",
        &json!({ "status": "open" }),
        &ctx,
    )
    .expect("list_review_notes open");
    assert_eq!(open_notes.payload["count"].as_u64(), Some(1));

    // Agent patches the animation surgically and resolves the note!
    let patched = execute_with_context(
        &mut doc,
        rev,
        "patch_clip_animation",
        &json!({
            "animationId": hook_anim_id,
            "patch": { "label": "hook_title_punched_up" }
        }),
        &ctx,
    )
    .expect("patch_clip_animation");
    assert!(patched.mutated);
    rev += 1;

    let resolved = execute_with_context(
        &mut doc,
        rev,
        "resolve_review_note",
        &json!({
            "id": note_id,
            "resolutionNote": "Updated hook title card in rev"
        }),
        &ctx,
    )
    .expect("resolve_review_note");
    assert!(resolved.mutated);
    assert_eq!(
        resolved.payload["note"]["status"].as_str(),
        Some("resolved")
    );
    assert_eq!(
        resolved.payload["note"]["resolvedInRevision"].as_u64(),
        Some(rev + 1)
    );
    rev += 1;

    let remaining_open = execute_with_context(
        &mut doc,
        rev,
        "list_review_notes",
        &json!({ "status": "open" }),
        &ctx,
    )
    .expect("list_review_notes after resolve");
    assert_eq!(remaining_open.payload["count"].as_u64(), Some(0));

    // 7. Verify the rendered quick preview MP4 passes `verify_export_file` (H.264/AAC, non-black, audio present).
    let verified = execute_with_context(
        &mut doc,
        rev,
        "verify_export_file",
        &json!({ "filePath": preview_path.to_string_lossy() }),
        &ctx,
    )
    .expect("verify_export_file");
    assert_eq!(
        verified.payload["status"].as_str(),
        Some("passed"),
        "verify_export_file failed: {}",
        verified.payload
    );
}
