//! End-to-End Pure-Rust Cross-Platform Movie Export, Sample Preview & Cancellation Verification (`LITE-09`).
//!
//! Proves `prepare_movie_export`, `start_movie_export`, `get_movie_export`, `cancel_movie_export`,
//! `get_clip_frame` (`sample_movie`), and `verify_export_file` execute 100% in pure Rust + `ffmpeg`
//! with **zero** `Ugli.app` / Swift worker dependency across macOS, Windows, and Linux.

use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use ugli_core::{
    export::{
        ExportError,
        runner::{
            ExportCaptionOptions, ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder,
            run_movie_export,
        },
    },
    media::locate::MediaTools,
    model::{
        project::{Project, ProjectCanvas},
        slate::{FreezeFrameHold, FreezeFramePosition, SlateClip, SlatePosition},
    },
    project::Document,
    tools::{self, ToolContext},
};
use uuid::Uuid;

fn resolve_test_media_tools() -> (MediaTools, PathBuf) {
    (
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
            .expect("FFmpeg and ffprobe on PATH"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources"),
    )
}

fn generate_talking_head_fixture(
    ffmpeg: &Path,
    dest: &Path,
    color_hex: &str,
    freq_hz: u32,
    dur_sec: f64,
) {
    let enc = probe_best_h264_encoder(ffmpeg);
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=0x{color_hex}:s=720x1280:d={dur_sec:.2}:r=30"),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency={freq_hz}:sample_rate=48000:duration={dur_sec:.2}"),
        "-af",
        "volume=-16dB",
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "1200k", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k", "-ar", "48000",
        "-ac", "2",
    ])
    .arg(dest);
    let out = cmd.output().expect("ffmpeg fixture synthesis runs");
    assert!(
        out.status.success() && dest.is_file(),
        "failed generating fixture `{}`: {}",
        dest.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn pure_rust_movie_export_renders_multi_clip_reel_with_overlays_captions_slates_and_passes_verify_export_file()
 {
    let (tools, resources_dir) = resolve_test_media_tools();
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    assert!(!enc.codec.is_empty());

    let work_dir = std::env::temp_dir().join(format!("ugli-lite09-e2e-{}", Uuid::now_v7()));
    let cache_dir = work_dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();

    let clip_a_path = work_dir.join("clip_a.mp4");
    let clip_b_path = work_dir.join("clip_b.mp4");
    generate_talking_head_fixture(&tools.ffmpeg, &clip_a_path, "1E3A8A", 220, 1.8);
    generate_talking_head_fixture(&tools.ffmpeg, &clip_b_path, "14532D", 330, 1.6);

    let probed_a = tools.probe(&clip_a_path, 0).expect("probe clip_a");
    let probed_b = tools.probe(&clip_b_path, 1).expect("probe clip_b");
    let sid_a = probed_a.source.id.as_uuid().to_string();

    let mut project = Project::new("Ugli Core Pure Rust Reel".into(), "natural".into());
    project.set_canvas(ProjectCanvas::Vertical9x16);
    project.add_source(probed_a.source).unwrap();
    project.add_source(probed_b.source).unwrap();
    let mut doc = Document::empty(project);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&resources_dir),
        ..ToolContext::default()
    };

    // 1. Cut 0.3s off Clip A [0.0..0.3s], add dissolve transition, color grade, zoom, motion graphic,
    //    animated sequence-clock TimedText, viral `active_word_pill` captions, CC0 FLAC SFX, voice polish,
    //    intro slate, and end freeze-frame hold!
    let mut rev = 0u64;
    tools::execute_with_context(
        &mut doc,
        rev,
        "apply_project_edits",
        &json!({
            "operations": [
                {
                    "op": "cut_by_time",
                    "sourceId": sid_a,
                    "startMs": 0.0,
                    "endMs": 300.0,
                    "reason": "pause",
                    "approve": true
                },
                {
                    "op": "set_transition",
                    "seamIndex": 0,
                    "kind": "dissolve",
                    "durationMs": 250
                },
                {
                    "op": "set_clip_filters",
                    "sourceId": sid_a,
                    "contrast": 1.06,
                    "saturation": 1.08
                },
                {
                    "op": "add_zoom",
                    "sourceId": sid_a,
                    "startMs": 350,
                    "endMs": 1200,
                    "scale": 1.15,
                    "focusX": 0.5,
                    "focusY": 0.42
                },
                {
                    "op": "apply_animation_template",
                    "sourceId": sid_a,
                    "template": "hook_title_card",
                    "title": "Pure Rust Export",
                    "subtitle": "Mac · Win · Linux",
                    "startMs": 300,
                    "endMs": 1700
                },
                {
                    "op": "apply_text_template",
                    "templateId": "lower_third_pro",
                    "text": "100% Headless FFmpeg",
                    "editedStartMs": 400,
                    "editedEndMs": 2600,
                    "entrancePreset": "anim.pop"
                },
                {
                    "op": "import_subtitles",
                    "content": "1\n00:00:00,100 --> 00:00:01,400\nBuild 10X FASTER reels\n\n2\n00:00:01,500 --> 00:00:02,700\nShip cross platform today\n",
                    "language": "en"
                },
                {
                    "op": "set_caption_style",
                    "style": { "viralPreset": "cap.active_word_pill" }
                },
                {
                    "op": "add_audio_clip",
                    "kind": "sfx",
                    "libraryId": "sfx_whoosh",
                    "startMs": 200,
                    "endMs": 550,
                    "gainDb": -8.0
                },
                {
                    "op": "set_voice_polish",
                    "enabled": true,
                    "targetLufs": -16.0
                }
            ]
        }),
        &ctx,
    )
    .expect("multi-domain reel edit succeeds");
    rev += 1;

    doc.project.slate_clips.push(SlateClip {
        id: "slate-start".into(),
        position: SlatePosition::Start,
        duration_ms: 400,
        background_hex: "#141416".into(),
        gradient_end_hex: Some("#241712".into()),
        title: Some("UGLI LITE".into()),
        subtitle: Some("Pure-Rust Engine".into()),
        accent_hex: "#FF5500".into(),
    });
    doc.project.freeze_frames.push(FreezeFrameHold {
        id: "freeze-end".into(),
        source_id: sid_a.clone(),
        at_ms: 1200,
        duration_ms: 350,
        position: FreezeFramePosition::End,
    });
    doc.validate()
        .expect("doc validates with slates & freeze holds");

    // 2. Verify `prepare_movie_export` -> `start_movie_export` -> `get_movie_export` background lifecycle
    //    with NO `UGLI_MOVIE_WORKER_PATH` and NO `MacOS/Ugli` bundle!
    let prep = tools::execute_with_context(&mut doc, rev, "prepare_movie_export", &json!({}), &ctx)
        .expect("prepare_movie_export succeeds");
    assert_eq!(prep.payload["clips"], 2);

    let export_mp4 = work_dir.join("final-reel.mp4");
    let start_out = tools::execute_with_context(
        &mut doc,
        rev,
        "start_movie_export",
        &json!({
            "path": export_mp4,
            "expectedRevision": rev,
            "confirmExport": true,
            "resolution": "vertical720",
            "captions": {
                "burn": "en",
                "embedded": ["en"],
                "sidecars": { "en": ["srt"] }
            }
        }),
        &ctx,
    )
    .expect("start_movie_export launches pure-Rust worker");
    let job_id = start_out.payload["jobId"].as_str().unwrap().to_owned();

    let deadline = Instant::now() + Duration::from_secs(90);
    let final_receipt = loop {
        let status = tools::execute_with_context(
            &mut doc,
            rev,
            "get_movie_export",
            &json!({ "jobId": job_id }),
            &ctx,
        )
        .expect("get_movie_export succeeds");
        match status.payload["state"].as_str() {
            Some("completed") => break status.payload,
            Some("failed") | Some("cancelled") => {
                panic!("movie export failed unexpectedly: {}", status.payload);
            }
            _ => {
                assert!(
                    Instant::now() < deadline,
                    "movie export timed out: {}",
                    status.payload
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
    };

    assert_eq!(
        Path::new(final_receipt["path"].as_str().unwrap()),
        export_mp4.as_path()
    );
    assert!(export_mp4.is_file());

    // Sidecar `.en.srt` was published alongside the MP4, and `.ugli-export-*` staging folder was cleaned up!
    let entries: Vec<String> = fs::read_dir(&work_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let srt_name = entries
        .iter()
        .find(|n| n.ends_with(".en.srt"))
        .unwrap_or_else(|| panic!("expected published .en.srt sidecar in {entries:?}"));
    let srt_body = fs::read_to_string(work_dir.join(srt_name)).unwrap();
    assert!(
        srt_body.contains("00:00:00,500 -->"),
        "expected intro SlateClip (400ms) to shift 100ms SRT cue start to 500ms, got:\n{srt_body}"
    );
    assert!(
        !entries.iter().any(|n| n.starts_with(".ugli-export-")),
        "expected .ugli-export-* staging directory cleanup, found {entries:?}"
    );

    // 3. Verify exported MP4 passes `verify_export_file` QC (`video_stream`, `av_sync`, `black_frames`, `audio_peak`, `audio_loudness`)!
    let qc = tools::execute_with_context(
        &mut doc,
        rev,
        "verify_export_file",
        &json!({
            "filePath": export_mp4,
            "expectedDurationMs": 3600
        }),
        &ctx,
    )
    .expect("verify_export_file runs");
    assert_eq!(
        qc.payload["status"], "passed",
        "verify_export_file failed: {}",
        qc.payload
    );

    // 4. Verify `get_clip_frame` (`sample_movie` preview cache) also runs 100% in pure Rust!
    let frame_out = tools::execute_with_context(
        &mut doc,
        rev,
        "get_clip_frame",
        &json!({
            "timeMs": 800.0,
            "clock": "edited",
            "maxWidth": 360,
            "includeBase64": false
        }),
        &ctx,
    )
    .expect("get_clip_frame via pure-Rust sample_movie succeeds");
    let frame_img = PathBuf::from(frame_out.payload["path"].as_str().unwrap());
    assert!(frame_img.is_file());

    // Mutating `timed_texts` at the same `(project_id, rev)` MUST produce a distinct sample cache key!
    doc.project.timed_texts[0].text = "Updated Cache Busting Title".into();
    let frame_out_2 = tools::execute_with_context(
        &mut doc,
        rev,
        "get_clip_frame",
        &json!({
            "timeMs": 800.0,
            "clock": "edited",
            "maxWidth": 360,
            "includeBase64": false
        }),
        &ctx,
    )
    .expect("second get_clip_frame succeeds");
    let frame_img_2 = PathBuf::from(frame_out_2.payload["path"].as_str().unwrap());
    assert!(frame_img_2.is_file());
    assert_ne!(
        frame_img, frame_img_2,
        "sample_cache_key must invalidate when timed_texts/captions/picture state changes at same rev"
    );

    // 5. Verify instant cooperative cancellation leaves zero partial output file!
    let cancelled_mp4 = work_dir.join("cancelled-reel.mp4");
    let pre_cancelled = AtomicBool::new(true);
    let cancel_outcome = run_movie_export(
        &doc,
        rev,
        &tools,
        &MovieExportRequest {
            path: cancelled_mp4.clone(),
            resolution: Some("vertical720".into()),
            format: None,
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: false,
        },
        &pre_cancelled,
        None,
        None,
    )
    .expect("cancelled export returns cleanly");
    assert_eq!(cancel_outcome, ExportRunOutcome::Cancelled);
    assert!(!cancelled_mp4.exists());

    let _ = fs::remove_dir_all(&work_dir);
}

#[test]
fn split_clip_inline_freeze_and_caption_gating_preserve_exact_seam_sync_and_error_semantics() {
    let (tools, resources_dir) = resolve_test_media_tools();
    let work_dir = std::env::temp_dir().join(format!("ugli-lite09-seams-{}", Uuid::now_v7()));
    let cache_dir = work_dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();

    let clip_path = work_dir.join("single_clip.mp4");
    generate_talking_head_fixture(&tools.ffmpeg, &clip_path, "312E81", 260, 2.4);
    let probed = tools.probe(&clip_path, 0).expect("probe single_clip");
    let sid = probed.source.id.as_uuid().to_string();

    let mut project = Project::new("Split And Inline Freeze".into(), "natural".into());
    project.set_canvas(ProjectCanvas::Vertical9x16);
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&resources_dir),
        ..ToolContext::default()
    };

    // 1. Blade-split single 2.4s clip at 1.2s (`kept_splits`), place a 200ms dissolve on split seam 0,
    //    THEN splice a 400ms `Inline` FreezeFrameHold at 0.5s inside part 0 + import captions.
    //    Remapped seam must crossfade `[0.5..1.2s]` into `[1.2..2.4s]`:
    //    Total duration = 0.5s + 0.4s (inline freeze) + 0.7s + 1.2s - 0.2s (xfade) = 2.60s (2600ms)!
    let mut rev = 0u64;
    tools::execute_with_context(
        &mut doc,
        rev,
        "apply_project_edits",
        &json!({
            "operations": [
                {
                    "op": "split_clip",
                    "sourceId": sid,
                    "atMs": 1200.0
                },
                {
                    "op": "set_transition",
                    "seamIndex": 0,
                    "kind": "dissolve",
                    "durationMs": 200
                },
                {
                    "op": "add_freeze_frame",
                    "sourceId": sid,
                    "atMs": 500,
                    "durationMs": 400,
                    "position": "inline"
                },
                {
                    "op": "import_subtitles",
                    "content": "1\n00:00:00,200 --> 00:00:01,500\nSplit seam test\n",
                    "language": "en"
                },
                {
                    "op": "set_voice_polish",
                    "enabled": true,
                    "targetLufs": -16.0
                }
            ]
        }),
        &ctx,
    )
    .expect("split_clip + set_transition + inline freeze batch succeeds");
    rev += 1;

    // 2. Requesting an unknown `captions.burn` language (`"fr"`) MUST fail with `ExportError::InvalidEdit`!
    let bad_burn = run_movie_export(
        &doc,
        rev,
        &tools,
        &MovieExportRequest {
            path: work_dir.join("bad-burn.mp4"),
            resolution: Some("vertical720".into()),
            format: None,
            captions: Some(ExportCaptionOptions {
                burn: Some("fr".into()),
                embedded: Vec::new(),
                sidecars: std::collections::BTreeMap::new(),
            }),
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: false,
        },
        &AtomicBool::new(false),
        None,
        None,
    );
    assert!(
        matches!(bad_burn, Err((ExportError::InvalidEdit, _))),
        "expected InvalidEdit for unknown burn language `fr`, got {bad_burn:?}"
    );

    // 3. Disabling captions (`doc.captions.enabled = false`) MUST suppress sidecars & embedded `mov_text`!
    doc.captions.enabled = false;
    let out_mp4 = work_dir.join("split-freeze-reel.mp4");
    let mut sidecars = std::collections::BTreeMap::new();
    sidecars.insert("en".to_owned(), vec!["srt".to_owned()]);
    let res = run_movie_export(
        &doc,
        rev,
        &tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
            resolution: Some("vertical720".into()),
            format: None,
            captions: Some(ExportCaptionOptions {
                burn: Some("en".into()),
                embedded: vec!["en".into()],
                sidecars,
            }),
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: false,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export with disabled captions + split_clip + InlineFreeze succeeds");
    assert!(matches!(res, ExportRunOutcome::Completed { .. }));

    let dir_entries: Vec<String> = fs::read_dir(&work_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !dir_entries.iter().any(|n| n.ends_with(".srt")),
        "disabled captions must not emit sidecar .srt files, found {dir_entries:?}"
    );

    let qc = tools::execute_with_context(
        &mut doc,
        rev,
        "verify_export_file",
        &json!({
            "filePath": out_mp4,
            "expectedDurationMs": 2600
        }),
        &ctx,
    )
    .expect("verify_export_file runs on split+freeze export");
    assert_eq!(
        qc.payload["status"], "passed",
        "split_clip + InlineFreeze + set_transition export failed QC: {}",
        qc.payload
    );

    let _ = fs::remove_dir_all(&work_dir);
}
