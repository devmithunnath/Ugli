//! End-to-end Split-Brain Architecture stress suite (Ugli 0.7.0):
//! 1. Hermetic CI test verifying both paths (Local DSP Fast-Path & LLM Director + Post-LLM DSP Enforcement).
//! 2. Local real-footage stress test (`-- --ignored --nocapture`) exercising real MP4/MOV clips
//!    from `external media directory` (never committed).
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use ugli_core::{
    audio::{
        extract::Cancellation,
        silence::{SilenceMap, SilenceOptions, WINDOW_FLICKS, detect as detect_silences},
    },
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source, SourceFraming},
        word::{Sentence, Word},
    },
    project::Document,
    recording::telemetry::{
        MouseEvent, MouseEventKind, MouseTelemetryTrack, cached_telemetry_path,
    },
    settings::agent_loop::{AgentRunConfig, run_agent_loop_with_completer},
    time::{FLICKS_PER_SECOND as FPS, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

fn ms(m: i64) -> Time {
    Time(m * (FPS / 1000))
}

fn click_event(time_ms: i64, x: f32, y: f32) -> MouseEvent {
    MouseEvent {
        time_flicks: ms(time_ms).0,
        kind: MouseEventKind::LeftDown,
        x,
        y,
        cursor_style: None,
        app_name: None,
        window_title: None,
    }
}

fn synthetic_split_brain_fixture(canvas: ProjectCanvas) -> (Document, Source, SilenceMap, PathBuf) {
    let tmp = std::env::temp_dir().join(format!("ugli-split-brain-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();

    let mut project = Project::new("Split Brain Stress".into(), "default".into());
    project.canvas = canvas;
    let duration = Time(12 * FPS);
    let sid = SourceId::new();
    let (w, h) = match canvas {
        ProjectCanvas::Vertical9x16 => (1080, 1920),
        _ => (1920, 1080),
    };
    let source = Source {
        id: sid,
        order: 0,
        path: tmp.join("demo.mov"),
        file_fingerprint: Fingerprint {
            size_bytes: 2_048_000,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: w,
        height: h,
        display_width: w,
        display_height: h,
        rotation_degrees: 0,
        mirrored: false,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: SourceFraming::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    };
    project.add_source(source.clone()).unwrap();

    let mut doc = Document::empty(project);
    let piece = ugli_core::model::piece::PieceAddress {
        source_order: doc.project.sources()[0].order,
        index: 0,
    };
    doc.words = vec![
        Word::new(
            "Welcome".into(),
            TimeRange::new(ms(600), ms(1200)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "um".into(),
            TimeRange::new(ms(1600), ms(2000)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "today".into(),
            TimeRange::new(ms(3800), ms(4400)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "uh".into(),
            TimeRange::new(ms(4800), ms(5150)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "we".into(),
            TimeRange::new(ms(7000), ms(7300)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "ship".into(),
            TimeRange::new(ms(7350), ms(7900)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "fast".into(),
            TimeRange::new(ms(8000), ms(8600)).unwrap(),
            sid,
            piece,
        ),
    ];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, doc.words.len()).unwrap()];

    // Build realistic 10ms loudness profile: -16 dBFS on spoken words, -58 dBFS in silences.
    let total_windows = ((duration.0) / WINDOW_FLICKS) as usize;
    let mut loudness = vec![-58.0_f32; total_windows];
    for word in &doc.words {
        let a = (word.range.start().0 / WINDOW_FLICKS) as usize;
        let b = ((word.range.end().0 / WINDOW_FLICKS) as usize).min(total_windows);
        for slot in &mut loudness[a..b] {
            *slot = -16.0;
        }
    }
    let silence = SilenceMap {
        duration,
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -16.0,
        ranges: vec![
            TimeRange::new(ms(0), ms(600)).unwrap(),
            TimeRange::new(ms(2000), ms(3800)).unwrap(),
            TimeRange::new(ms(5150), ms(7000)).unwrap(),
            TimeRange::new(ms(8600), ms(12000)).unwrap(),
        ],
    };

    // Write cached mouse click telemetry for click-cluster auto-zoom & smart-layout testing.
    let cache_root = tmp.join("cache");
    if let Some(tpath) = cached_telemetry_path(doc.project.id, &source, &cache_root) {
        if let Some(parent) = tpath.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let track = MouseTelemetryTrack {
            schema_version: 1,
            source_id: source.id.as_uuid().to_string(),
            cursor_hidden_in_video: false,
            capture_width: w,
            capture_height: h,
            duration_flicks: duration.0,
            events: vec![
                click_event(3900, 0.72, 0.30),
                click_event(4200, 0.74, 0.31),
                click_event(7400, 0.28, 0.65),
            ],
        };
        fs::write(&tpath, serde_json::to_vec(&track).unwrap()).unwrap();
    }

    (doc, source, silence, tmp)
}

#[test]
fn split_brain_fast_path_and_director_enforcement_stress() {
    let (mut doc, source, silence, tmp) =
        synthetic_split_brain_fixture(ProjectCanvas::Landscape16x9);
    let cache_root = tmp.join("cache");
    let mut silences = BTreeMap::new();
    silences.insert(source.id, Arc::new(silence));
    let ctx = ToolContext {
        silences: Some(&silences),
        cache_root: Some(cache_root.as_path()),
        ..ToolContext::default()
    };
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();

    // 1. Local DSP Fast-Path: compound mechanical request -> 0 LLM calls, < 500ms, cuts + zooms + voice polish!
    let llm_calls = AtomicUsize::new(0);
    let fast = run_agent_loop_with_completer(
        &mut doc,
        1,
        "remove fillers and pauses, add auto zooms, and polish voice",
        &cfg,
        &ctx,
        &cancel,
        |_, _, _, _| {
            llm_calls.fetch_add(1, Ordering::SeqCst);
            panic!("LLM must NOT be called for local DSP fast path");
        },
    )
    .unwrap();
    assert_eq!(llm_calls.load(Ordering::SeqCst), 0);
    assert_eq!(fast.turns, 0);
    assert!(fast.mutated);
    assert_eq!(fast.receipt.execution_mode, "local_dsp");
    assert_eq!(fast.receipt.estimated_input_tokens, 0);
    assert_eq!(fast.receipt.estimated_output_tokens, 0);
    assert!(
        fast.receipt.latency_ms < 500,
        "expected < 500ms local DSP latency, got {}ms",
        fast.receipt.latency_ms
    );
    assert!(
        !doc.cuts.for_source(source.id).is_empty(),
        "expected filler/pause cuts"
    );
    assert!(
        !doc.project.zoom_sections.is_empty(),
        "expected click-cluster zooms"
    );
    assert!(doc.project.voice_polish.enabled);
    assert_eq!(doc.project.voice_polish.target_lufs, -14.0);

    // Zero seam or composition issues left after fast path.
    let seam_res = tools::execute_with_context(
        &mut doc,
        5,
        "verify_cut_seams",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(seam_res.payload["remainingIssues"], 0);
    let vis_res = tools::execute_with_context(
        &mut doc,
        5,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(vis_res.payload["remainingIssues"], 0);

    // 2. Creative Director Path: intentionally messy titles + cut -> LLM invoked, post-Director DSP fixes all!
    let sid = source.id.as_uuid().to_string();
    let mut dir_doc = doc.clone();
    dir_doc.project.canvas = ProjectCanvas::Vertical9x16;
    let mut turn = 0usize;
    let creative = run_agent_loop_with_completer(
        &mut dir_doc,
        6,
        "Make this a vertical Short with two hook chapter titles",
        &cfg,
        &ctx,
        &cancel,
        |_, _, _, _| {
            llm_calls.fetch_add(1, Ordering::SeqCst);
            turn += 1;
            if turn == 1 {
                Ok(json!({
                    "action": "call_tools",
                    "calls": [
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": Uuid::now_v7().to_string(),
                                    "source_id": sid,
                                    "start_flicks": FPS,
                                    "end_flicks": 4 * FPS,
                                    "text": "Hook Line",
                                    "x": 0.01,
                                    "y": 0.05,
                                    "width": 0.80,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 700,
                                        "size": 52.0,
                                        "foreground_rgb": 0x777777,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        },
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": Uuid::now_v7().to_string(),
                                    "source_id": sid,
                                    "start_flicks": FPS,
                                    "end_flicks": 4 * FPS,
                                    "text": "Sub Hook",
                                    "x": 0.08,
                                    "y": 0.14,
                                    "width": 0.72,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 600,
                                        "size": 36.0,
                                        "foreground_rgb": 0x777777,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        }
                    ],
                    "reply": "",
                    "undoLabel": "",
                    "summaryPills": []
                }))
            } else {
                Ok(json!({
                    "action": "final",
                    "calls": [],
                    "reply": "Added your vertical Short hook titles.",
                    "undoLabel": "Add Short hook titles",
                    "summaryPills": ["2 titles added"]
                }))
            }
        },
    )
    .unwrap();
    assert_eq!(llm_calls.load(Ordering::SeqCst), 2);
    assert_eq!(creative.receipt.execution_mode, "director_plus_dsp");
    assert!(
        creative
            .steps
            .iter()
            .any(|s| s.tool_name == "run_dsp_physics_pass" && s.mutated)
    );

    let vis_after = tools::execute_with_context(
        &mut dir_doc,
        10,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(vis_after.payload["remainingIssues"], 0);

    let _ = fs::remove_dir_all(&tmp);
}

fn find_ffmpeg_pair() -> Option<(PathBuf, PathBuf)> {
    let tools = ugli_core::media::locate::MediaTools::locate(Path::new(""), None).ok()?;
    Some((tools.ffmpeg, tools.ffprobe))
}

fn probe_real_clip(ffprobe: &Path, path: &Path) -> (f64, u32, u32) {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(out.status.success(), "ffprobe failed on {}", path.display());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let dur = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(10.0);
    let vs = v["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["codec_type"] == "video")
        .unwrap();
    let w = vs["width"].as_u64().unwrap_or(1920) as u32;
    let h = vs["height"].as_u64().unwrap_or(1080) as u32;
    (dur, w, h)
}

fn build_real_clip_doc(
    clip_path: &Path,
    canvas: ProjectCanvas,
    ffmpeg: &Path,
    ffprobe: &Path,
    tmp: &Path,
) -> (Document, Source, SilenceMap) {
    let (dur_sec, w, h) = probe_real_clip(ffprobe, clip_path);
    let duration = Time((dur_sec * FPS as f64).round() as i64);
    let meta = fs::metadata(clip_path).unwrap();
    let sid = SourceId::new();

    let mut project = Project::new("Real Footage Split-Brain".into(), "default".into());
    project.canvas = canvas;
    let source = Source {
        id: sid,
        order: 0,
        path: clip_path.to_path_buf(),
        file_fingerprint: Fingerprint {
            size_bytes: meta.len(),
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: w,
        height: h,
        display_width: w,
        display_height: h,
        rotation_degrees: 0,
        mirrored: false,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: SourceFraming::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    };
    project.add_source(source.clone()).unwrap();

    // Extract REAL 16kHz PCM audio from the real clip and run Ugli's real DSP SilenceMap detector!
    let pcm_path = tmp.join(format!("{}.wav", sid.as_uuid()));
    let ff_status = Command::new(ffmpeg)
        .args(["-y", "-v", "error", "-i"])
        .arg(clip_path)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&pcm_path)
        .status()
        .expect("run ffmpeg pcm extract");
    assert!(
        ff_status.success(),
        "ffmpeg pcm extract failed on {}",
        clip_path.display()
    );
    let cancel = Cancellation::default();
    let silence = detect_silences(&pcm_path, SilenceOptions::default(), &cancel)
        .expect("detect real silences")
        .clamped_to(duration);

    let mut doc = Document::empty(project);
    let piece = ugli_core::model::piece::PieceAddress {
        source_order: doc.project.sources()[0].order,
        index: 0,
    };
    // Place realistic transcript words (including fillers) inside the clip's real duration.
    let dur_ms = (dur_sec * 1000.0) as i64;
    let word_specs = [
        ("Welcome", 400, 900),
        ("um", 1300, 1650),
        ("to", 2100, 2350),
        ("our", 2400, 2700),
        ("launch", 2750, 3250),
        ("uh", 4100, 4450),
        ("demo", 5400, 6000),
        ("today", 6100, 6700),
    ];
    for (text, s_ms, e_ms) in word_specs {
        if e_ms + 300 < dur_ms {
            doc.words.push(Word::new(
                text.into(),
                TimeRange::new(ms(s_ms), ms(e_ms)).unwrap(),
                sid,
                piece,
            ));
        }
    }
    if !doc.words.is_empty() {
        doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, doc.words.len()).unwrap()];
    }

    // Attach real mouse click telemetry in project cache for auto-zoom & auto-layout stress tests.
    let cache_root = tmp.join("cache");
    if let Some(tpath) = cached_telemetry_path(doc.project.id, &source, &cache_root) {
        if let Some(parent) = tpath.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let track = MouseTelemetryTrack {
            schema_version: 1,
            source_id: source.id.as_uuid().to_string(),
            cursor_hidden_in_video: false,
            capture_width: w,
            capture_height: h,
            duration_flicks: duration.0,
            events: vec![
                click_event(2600, 0.75, 0.25),
                click_event(2950, 0.77, 0.26),
                click_event(5600, 0.30, 0.70),
            ],
        };
        fs::write(&tpath, serde_json::to_vec(&track).unwrap()).unwrap();
    }

    (doc, source, silence)
}

#[test]
#[ignore = "local real-footage stress test"]
fn real_footage_split_brain_stress_test() {
    let footage_dir = std::env::var_os("UGLI_TEST_MEDIA_LIBRARY")
        .map(PathBuf::from)
        .expect("set UGLI_TEST_MEDIA_LIBRARY for this optional stress test");
    if !footage_dir.is_dir() {
        eprintln!(
            "Skipping real-footage stress test: {} not present",
            footage_dir.display()
        );
        return;
    }
    let (ffmpeg, ffprobe) = find_ffmpeg_pair().expect("bundled Ugli ffmpeg/ffprobe");
    let tmp = std::env::temp_dir().join(format!("ugli-real-split-brain-{}", Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let cache_root = tmp.join("cache");
    let cancel = AtomicBool::new(false);
    let cfg = AgentRunConfig::default();

    // --- Clip A: 19.4s 1920x1080 landscape clip -> Local DSP Fast-Path ---
    let clip_a = footage_dir.join("landscape.mov");
    assert!(clip_a.is_file(), "missing {}", clip_a.display());
    let (mut doc_a, src_a, sil_a) = build_real_clip_doc(
        &clip_a,
        ProjectCanvas::Landscape16x9,
        &ffmpeg,
        &ffprobe,
        &tmp,
    );
    let mut sil_map_a = BTreeMap::new();
    sil_map_a.insert(src_a.id, Arc::new(sil_a));
    let ctx_a = ToolContext {
        silences: Some(&sil_map_a),
        cache_root: Some(cache_root.as_path()),
        ..ToolContext::default()
    };

    let out_a = run_agent_loop_with_completer(
        &mut doc_a,
        1,
        "remove fillers and pauses, add auto zooms, add smart layouts, and polish voice",
        &cfg,
        &ctx_a,
        &cancel,
        |_, _, _, _| panic!("Local DSP Fast-Path must never invoke LLM on Clip A"),
    )
    .unwrap();
    eprintln!(
        "[Clip A 1080p Local DSP] mode={} latency={}ms tokens={} cuts={} zooms={} layouts={} voice_polish={}",
        out_a.receipt.execution_mode,
        out_a.receipt.latency_ms,
        out_a.receipt.estimated_input_tokens,
        doc_a.cuts.for_source(src_a.id).len(),
        doc_a.project.zoom_sections.len(),
        doc_a
            .project
            .recording_layouts
            .iter()
            .map(|l| l.sections.len())
            .sum::<usize>(),
        doc_a.project.voice_polish.enabled
    );
    assert_eq!(out_a.turns, 0);
    assert_eq!(out_a.receipt.execution_mode, "local_dsp");
    assert!(out_a.receipt.latency_ms < 500);
    assert!(!doc_a.cuts.for_source(src_a.id).is_empty());
    assert!(!doc_a.project.zoom_sections.is_empty());
    assert!(doc_a.project.voice_polish.enabled);
    let seam_a = tools::execute_with_context(
        &mut doc_a,
        5,
        "verify_cut_seams",
        &json!({ "autoRepair": false }),
        &ctx_a,
    )
    .unwrap();
    // Real reaction clips may have continuous background music (-10 dBFS) that surfaces as
    // `needsHumanAudition`, but DSP must guarantee ZERO clipped words across every cut seam.
    for f in seam_a.payload["findings"].as_array().unwrap() {
        assert!(
            f["clippedStartWord"].is_null(),
            "Clip A clipped start word: {f}"
        );
        assert!(
            f["clippedEndWord"].is_null(),
            "Clip A clipped end word: {f}"
        );
    }
    let vis_a = tools::execute_with_context(
        &mut doc_a,
        5,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
        &ctx_a,
    )
    .unwrap();
    assert_eq!(
        vis_a.payload["remainingIssues"], 0,
        "Clip A visual issues: {}",
        vis_a.payload
    );

    // --- Clip B: 19.4s 1080x1920 9:16 vertical clip -> Creative Director + Automatic Post-LLM DSP ---
    let clip_b = footage_dir.join("portrait.mov");
    assert!(clip_b.is_file(), "missing {}", clip_b.display());
    let (mut doc_b, src_b, sil_b) = build_real_clip_doc(
        &clip_b,
        ProjectCanvas::Vertical9x16,
        &ffmpeg,
        &ffprobe,
        &tmp,
    );
    let sid_b = src_b.id.as_uuid().to_string();
    let mut sil_map_b = BTreeMap::new();
    sil_map_b.insert(src_b.id, Arc::new(sil_b));
    let ctx_b = ToolContext {
        silences: Some(&sil_map_b),
        cache_root: Some(cache_root.as_path()),
        ..ToolContext::default()
    };

    let mut turn_b = 0usize;
    let out_b = run_agent_loop_with_completer(
        &mut doc_b,
        1,
        "Turn this into a punchy 9:16 Short with two stacked hook titles and cut the stumble",
        &cfg,
        &ctx_b,
        &cancel,
        |_, _, _, _| {
            turn_b += 1;
            if turn_b == 1 {
                Ok(json!({
                    "action": "call_tools",
                    "calls": [
                        {
                            "name": "cut_by_time",
                            "argumentsJson": json!({
                                "sourceId": sid_b,
                                "startMs": 700,  // intentionally clips "Welcome" (400..900ms)
                                "endMs": 2200,   // intentionally clips "to" (2100..2350ms)
                                "reason": "retake",
                                "approve": true
                            }).to_string()
                        },
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": Uuid::now_v7().to_string(),
                                    "source_id": sid_b,
                                    "start_flicks": FPS,
                                    "end_flicks": 4 * FPS,
                                    "text": "Watch This",
                                    "x": 0.01,
                                    "y": 0.03,
                                    "width": 0.80,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 700,
                                        "size": 52.0,
                                        "foreground_rgb": 0x7a7a7a,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        },
                        {
                            "name": "upsert_timed_text",
                            "argumentsJson": json!({
                                "text": {
                                    "id": Uuid::now_v7().to_string(),
                                    "source_id": sid_b,
                                    "start_flicks": FPS,
                                    "end_flicks": 4 * FPS,
                                    "text": "Launch Day",
                                    "x": 0.09,
                                    "y": 0.14,
                                    "width": 0.70,
                                    "style": {
                                        "family": "Sans",
                                        "weight": 600,
                                        "size": 38.0,
                                        "foreground_rgb": 0x7a7a7a,
                                        "alignment": "Center",
                                        "background_opacity": 0.0
                                    }
                                }
                            }).to_string()
                        }
                    ],
                    "reply": "",
                    "undoLabel": "",
                    "summaryPills": []
                }))
            } else {
                Ok(json!({
                    "action": "final",
                    "calls": [],
                    "reply": "Cut the stumble and added two vertical Short hook titles.",
                    "undoLabel": "Create Short hook",
                    "summaryPills": ["2 titles added"]
                }))
            }
        },
    )
    .unwrap();
    eprintln!(
        "[Clip B 9:16 Director+DSP] mode={} turns={} steps={} latency={}ms summary={}",
        out_b.receipt.execution_mode,
        out_b.turns,
        out_b.steps.len(),
        out_b.receipt.latency_ms,
        out_b.receipt.summary_line
    );
    assert_eq!(out_b.turns, 2);
    assert_eq!(out_b.receipt.execution_mode, "director_plus_dsp");
    let seam_b = tools::execute_with_context(
        &mut doc_b,
        5,
        "verify_cut_seams",
        &json!({ "autoRepair": false }),
        &ctx_b,
    )
    .unwrap();
    for f in seam_b.payload["findings"].as_array().unwrap() {
        assert!(
            f["clippedStartWord"].is_null(),
            "Clip B clipped start word: {f}"
        );
        assert!(
            f["clippedEndWord"].is_null(),
            "Clip B clipped end word: {f}"
        );
    }
    assert!(
        out_b
            .steps
            .iter()
            .any(|s| s.tool_name == "run_dsp_physics_pass" && s.mutated)
    );
    let vis_b = tools::execute_with_context(
        &mut doc_b,
        5,
        "verify_visual_composition",
        &json!({ "autoRepair": false }),
        &ctx_b,
    )
    .unwrap();
    assert_eq!(
        vis_b.payload["remainingIssues"], 0,
        "Clip B visual issues: {}",
        vis_b.payload
    );

    // --- Clip C: 10.6s MP4 -> Offline Local DSP compound command (captions + podcast loudness) ---
    let clip_c = footage_dir.join("long-form.mp4");
    assert!(clip_c.is_file(), "missing {}", clip_c.display());
    let (mut doc_c, src_c, sil_c) = build_real_clip_doc(
        &clip_c,
        ProjectCanvas::Landscape16x9,
        &ffmpeg,
        &ffprobe,
        &tmp,
    );
    let mut sil_map_c = BTreeMap::new();
    sil_map_c.insert(src_c.id, Arc::new(sil_c));
    let ctx_c = ToolContext {
        silences: Some(&sil_map_c),
        cache_root: Some(cache_root.as_path()),
        ..ToolContext::default()
    };

    let out_c = run_agent_loop_with_completer(
        &mut doc_c,
        1,
        "clean up video, polish voice for podcast loudness, and turn on captions",
        &cfg,
        &ctx_c,
        &cancel,
        |_, _, _, _| panic!("Local DSP Fast-Path must never invoke LLM on Clip C"),
    )
    .unwrap();
    eprintln!(
        "[Clip C MP4 Local DSP] mode={} latency={}ms captions={} lufs={}",
        out_c.receipt.execution_mode,
        out_c.receipt.latency_ms,
        doc_c.captions.enabled,
        doc_c.project.voice_polish.target_lufs
    );
    assert_eq!(out_c.turns, 0);
    assert_eq!(out_c.receipt.execution_mode, "local_dsp");
    assert!(out_c.receipt.latency_ms < 500);
    assert!(doc_c.captions.enabled);
    assert_eq!(doc_c.project.voice_polish.target_lufs, -16.0);

    let _ = fs::remove_dir_all(&tmp);
}
