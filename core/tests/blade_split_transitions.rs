use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    cutlist::kept::{RenderedTimelineClock, SeamKind},
    export::movie::{MovieRenderPlan, audio::AudioSlice},
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        transition::{ClipTransition, TransitionKind},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

fn make_source(order: u32, path: PathBuf, secs: i64) -> Source {
    let duration = Time(secs * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order,
        path,
        file_fingerprint: Fingerprint {
            size_bytes: 1024,
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 1080,
        height: 1920,
        display_width: 1080,
        display_height: 1920,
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
    }
}

#[test]
fn batch3_blade_split_seams_unified_post_xfade_clock_and_audio_acrossfade() {
    let mut project = Project::new("Batch 3 Blade Split Transitions".into(), "natural".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let src = make_source(0, std::env::temp_dir().join("batch3-fixture.mp4"), 20);
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    project.add_source(src).unwrap();

    let mut doc = Document::empty(project);

    // Add spoken words across the 20s clip so we can verify get_cut_transcript post-xfade mapping
    let words_spec = [
        ("First", 1000, 1600),
        ("beat", 1700, 2200),
        ("Second", 6000, 6600),
        ("beat", 6700, 7200),
        ("Third", 11000, 11600),
        ("beat", 11700, 12200),
        ("Fourth", 16000, 16600),
        ("beat", 16700, 17200),
    ];
    let mut raw_words = Vec::new();
    for (idx, (text, a_ms, b_ms)) in words_spec.iter().enumerate() {
        raw_words.push(
            Word::new(
                (*text).into(),
                TimeRange::new(
                    Time(*a_ms * FLICKS_PER_SECOND / 1000),
                    Time(*b_ms * FLICKS_PER_SECOND / 1000),
                )
                .unwrap(),
                sid,
                PieceAddress {
                    source_order: 0,
                    index: idx as u32,
                },
            )
            .with_recognition(None, Some(980)),
        );
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;

    let ctx = ToolContext::default();

    // Initially 0 seams on a single unsplit clip
    let before_split =
        tools::execute_with_context(&mut doc, 0, "list_transitions", &json!({}), &ctx).unwrap();
    assert_eq!(before_split.payload["seamCount"], 0);
    assert_eq!(before_split.payload["seams"].as_array().unwrap().len(), 0);

    // 1. Place 3 blade splits via `split_clip` at 5s, 10s, 15s (zero footage removed!)
    let mut rev = 0u64;
    for split_ms in [5000, 10000, 15000] {
        let out = tools::execute_with_context(
            &mut doc,
            rev,
            "split_clip",
            &json!({ "sourceId": sid_str, "atMs": split_ms }),
            &ctx,
        )
        .unwrap();
        assert!(out.mutated);
        rev += 1;
    }

    // Verify `list_transitions` immediately sees all 3 blade-split seams with seamKind == "split"
    let after_split =
        tools::execute_with_context(&mut doc, rev, "list_transitions", &json!({}), &ctx).unwrap();
    assert_eq!(after_split.payload["seamCount"], 3);
    let seams = after_split.payload["seams"].as_array().unwrap();
    assert_eq!(seams.len(), 3);
    for (idx, expected_ms) in [5000.0, 10000.0, 15000.0].iter().enumerate() {
        assert_eq!(seams[idx]["seamIndex"], idx);
        assert_eq!(seams[idx]["seamKind"], "split");
        assert_eq!(seams[idx]["leftSourceEndMs"], *expected_ms);
        assert_eq!(seams[idx]["rightSourceStartMs"], *expected_ms);
        assert_eq!(seams[idx]["kind"], "none");
        assert_eq!(seams[idx]["effectiveDurationMs"], 0);
        assert_eq!(seams[idx]["xfadeOffsetMs"], *expected_ms);
    }

    // Verify untransitioned blade split audio stays 100% gapless (NO 15ms afade dip!)
    let slices: Vec<AudioSlice> = [(0, 5), (5, 10), (10, 15), (15, 20)]
        .iter()
        .map(|(a, b)| AudioSlice {
            source: sid_str.clone(),
            input: 0,
            start: a * FLICKS_PER_SECOND,
            end: b * FLICKS_PER_SECOND,
            primary: Some(0),
            system: None,
        })
        .collect();
    let gapless_plan = MovieRenderPlan::default();
    let gapless_audio = gapless_plan
        .timeline_audio(slices.clone(), vec![], 1, None, 1)
        .unwrap();
    let gapless_graph = gapless_audio.filters.join(";");
    assert!(
        !gapless_graph.contains("afade=t=in") && !gapless_graph.contains("afade=t=out"),
        "Untransitioned contiguous blade splits must be sample-exact gapless with no 15ms dip: {gapless_graph}"
    );
    assert!(gapless_graph.contains("concat=n=4:v=0:a=1[primary]"));

    // 2. Apply 3 transitions across the 3 blade-split seams: 240ms + 200ms + 260ms = 700ms total overlap!
    for (seam_idx, kind, dur_ms) in [
        (0, "zoom_in", 240),
        (1, "smooth_blur", 200),
        (2, "slide_left", 260),
    ] {
        let out = tools::execute_with_context(
            &mut doc,
            rev,
            "set_transition",
            &json!({ "seamIndex": seam_idx, "kind": kind, "durationMs": dur_ms }),
            &ctx,
        )
        .unwrap();
        assert!(out.mutated);
        rev += 1;
    }

    // 3. Verify list_transitions reports exact offsets & renderedDurationMs == 20000 - 700 = 19300ms
    let with_tr =
        tools::execute_with_context(&mut doc, rev, "list_transitions", &json!({}), &ctx).unwrap();
    assert_eq!(with_tr.payload["seamCount"], 3);
    assert_eq!(with_tr.payload["editedDurationMs"], 20000.0);
    assert_eq!(with_tr.payload["renderedDurationMs"], 19300.0);
    let seams_tr = with_tr.payload["seams"].as_array().unwrap();
    assert_eq!(seams_tr[0]["seamKind"], "split");
    assert_eq!(seams_tr[0]["kind"], "zoom_in");
    assert_eq!(seams_tr[0]["effectiveDurationMs"], 240);
    assert_eq!(seams_tr[0]["xfadeOffsetMs"], 4760.0); // 5000 - 240
    assert_eq!(seams_tr[1]["effectiveDurationMs"], 200);
    assert_eq!(seams_tr[1]["xfadeOffsetMs"], 9560.0); // 4760 + 5000 - 200
    assert_eq!(seams_tr[2]["effectiveDurationMs"], 260);
    assert_eq!(seams_tr[2]["xfadeOffsetMs"], 14300.0); // 9560 + 5000 - 260

    // 4. Verify get_project_summary & get_project_state expose renderedDurationMs == 19300 alongside editedDurationMs == 20000
    let summary =
        tools::execute_with_context(&mut doc, rev, "get_project_summary", &json!({}), &ctx)
            .unwrap();
    assert_eq!(summary.payload["editedDurationMs"], 20000);
    assert_eq!(summary.payload["renderedDurationMs"], 19300);
    assert_eq!(summary.payload["counts"]["playableClips"], 4);
    assert_eq!(summary.payload["counts"]["seamCount"], 3);

    let state =
        tools::execute_with_context(&mut doc, rev, "get_project_state", &json!({}), &ctx).unwrap();
    assert_eq!(state.payload["editedDurationMs"], 20000);
    assert_eq!(state.payload["renderedDurationMs"], 19300);

    // 5. Verify get_cut_transcript shifts downstream word editedStartMs by cumulative xfade overlap (700ms for Fourth beat!)
    let transcript =
        tools::execute_with_context(&mut doc, rev, "get_cut_transcript", &json!({}), &ctx).unwrap();
    assert_eq!(transcript.payload["editedDurationMs"], 20000);
    assert_eq!(transcript.payload["renderedDurationMs"], 19300);
    let words = transcript.payload["words"].as_array().unwrap();
    let find_word = |text: &str| words.iter().find(|w| w["text"] == text).unwrap();
    assert_eq!(find_word("First")["editedStartMs"], 1000); // before any transition
    assert_eq!(find_word("Second")["editedStartMs"], 5760); // 6000 - 240
    assert_eq!(find_word("Third")["editedStartMs"], 10560); // 11000 - (240 + 200)
    assert_eq!(find_word("Fourth")["editedStartMs"], 15300); // 16000 - (240 + 200 + 260)

    // 6. Verify get_storyboard (render: false) & get_clip_frame (render: false) map editedTimeMs -> sourceTimeMs with 0ms post-xfade drift!
    let sb = tools::execute_with_context(
        &mut doc,
        rev,
        "get_storyboard",
        &json!({ "clock": "edited", "startMs": 14300, "durationMs": 5000, "cols": 2, "rows": 1, "render": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(sb.payload["renderedDurationMs"], 19300.0);
    let tiles = sb.payload["tiles"].as_array().unwrap();
    assert_eq!(tiles.len(), 2);
    // Tile 0: editedTimeMs = 14300 + 1250 = 15550ms -> sourceTimeMs = 15550 + 700 = 16250ms!
    assert!((tiles[0]["editedTimeMs"].as_f64().unwrap() - 15550.0).abs() < 1.0);
    assert!(
        (tiles[0]["sourceTimeMs"].as_f64().unwrap() - 16250.0).abs() < 1.0,
        "Expected sourceTimeMs ~16250ms (accounting for 700ms cumulative xfade), got {}",
        tiles[0]["sourceTimeMs"]
    );
    // Tile 1: editedTimeMs = 14300 + 3750 = 18050ms -> sourceTimeMs = 18050 + 700 = 18750ms!
    assert!((tiles[1]["editedTimeMs"].as_f64().unwrap() - 18050.0).abs() < 1.0);
    assert!(
        (tiles[1]["sourceTimeMs"].as_f64().unwrap() - 18750.0).abs() < 1.0,
        "Expected sourceTimeMs ~18750ms, got {}",
        tiles[1]["sourceTimeMs"]
    );

    let frame = tools::execute_with_context(
        &mut doc,
        rev,
        "get_clip_frame",
        &json!({ "clock": "edited", "timeMs": 15300, "render": false }),
        &ctx,
    )
    .unwrap();
    assert_eq!(frame.payload["renderedDurationMs"], 19300.0);
    assert!(
        (frame.payload["sourceTimeMs"].as_f64().unwrap() - 16000.0).abs() < 1.0,
        "Expected edited 15300ms -> source 16000ms after 700ms xfade, got {}",
        frame.payload["sourceTimeMs"]
    );

    // 7. Verify MovieRenderPlan::timeline_audio generates synchronized `acrossfade` filters matching exact transition durations
    let tr_plan = MovieRenderPlan::for_test_transitions(doc.project.transitions.clone());
    let tr_audio = tr_plan.timeline_audio(slices, vec![], 1, None, 1).unwrap();
    let tr_graph = tr_audio.filters.join(";");
    assert!(tr_graph.contains("acrossfade=d=0.240000:c1=tri:c2=tri"));
    assert!(tr_graph.contains("acrossfade=d=0.200000:c1=tri:c2=tri"));
    assert!(tr_graph.contains("acrossfade=d=0.260000:c1=tri:c2=tri"));
    assert!(
        !tr_graph.contains("afade=t=in") && !tr_graph.contains("afade=t=out"),
        "Transitioned seams must use acrossfade instead of 15ms fade-to-zero dips: {tr_graph}"
    );

    // 8. Verify verify_cut_seams passes cleanly (0 seam issues)
    let verify =
        tools::execute_with_context(&mut doc, rev, "verify_cut_seams", &json!({}), &ctx).unwrap();
    assert_eq!(verify.payload["remainingIssues"], 0);

    // 8b. Execute the generated acrossfade filtergraph through bundled FFmpeg to prove exact
    // post-xfade audio duration (20.0s - 0.7s = 19.3s) and clean decoding with zero filter errors!
    let ffmpeg = ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg;
    if ffmpeg.is_file() {
        let tmp = std::env::temp_dir().join(format!("ugli-b3-audio-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src_wav = tmp.join("tone.wav");
        let out_wav = tmp.join("rendered.wav");
        assert!(
            std::process::Command::new(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=20",
                    "-ac",
                    "2",
                    src_wav.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );
        let out_pad = tr_audio.output.as_deref().unwrap();
        assert!(
            std::process::Command::new(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-i",
                    src_wav.to_str().unwrap(),
                    "-filter_complex",
                    &tr_graph,
                    "-map",
                    &format!("[{out_pad}]"),
                    "-c:a",
                    "pcm_s16le",
                    out_wav.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success(),
            "FFmpeg acrossfade filtergraph failed: {tr_graph}"
        );
        let bytes = std::fs::metadata(&out_wav).unwrap().len();
        // 48000 Hz * 2 channels * 2 bytes/sample = 192000 bytes/sec -> 19.3s ~ 3,705,600 bytes (+ 44B WAV header)
        let rendered_sec = (bytes.saturating_sub(44)) as f64 / 192_000.0;
        assert!(
            (rendered_sec - 19.3).abs() < 0.05,
            "Expected FFmpeg acrossfade audio duration ~19.30s, got {rendered_sec:.3}s"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // 9. Verify clamping on short split clip (400ms clip -> 45% = 180ms clamped from requested 500ms!)
    let short_split = tools::execute_with_context(
        &mut doc,
        rev,
        "split_clip",
        &json!({ "sourceId": sid_str, "atMs": 400 }),
        &ctx,
    )
    .unwrap();
    assert!(short_split.mutated);
    doc.project.transitions = vec![ClipTransition {
        id: format!("trn-{}", Uuid::now_v7()),
        seam_index: 0,
        kind: TransitionKind::ZoomIn,
        duration_ms: 500,
        left_instance_id: None,
        right_instance_id: None,
        label: None,
        audio_lead_in_ms: 0,
        audio_trail_ms: 0,
        stinger_overlay_path: None,
        paired_sfx_id: None,
    }];
    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts).unwrap();
    assert_eq!(clock.seams[0].seam_kind, SeamKind::Split);
    assert_eq!(clock.seams[0].requested_duration_ms, 500);
    assert_eq!(clock.seams[0].effective_duration_ms, 180); // floor(400 * 0.45)
    assert!((clock.rendered_duration_ms - (20000.0 - 180.0)).abs() < 0.5);
}
