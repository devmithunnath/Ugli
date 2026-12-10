//! End-to-end integration & stress tests for Ugli 0.11.0:
//! - Silero VAD v5.1.2 GGML pre-ASR speech gating & neural silence detection
//! - Pure-Rust ShotBoundary + 64-bit DCT pHash frame dedup over real FFmpeg MP4 streams
//! - Unified SQLite + FTS5 multimodal search (`list_visual_changes`, `search_project_moments`)
//! - Real-video stress test over local UGC clips when present.
#[path = "common/encoding.rs"]
mod encoding;

use chrono::Utc;
use serde_json::json;
use std::{fs, path::PathBuf, process::Command, time::Instant};
use ugli_core::{
    audio::{
        cache::ProjectCache,
        extract::{Cancellation, ExtractOptions},
        silence::{SilenceOptions, detect as detect_silence},
        vad,
    },
    media::{
        locate::MediaTools,
        multimodal_index::{index_db_path, search_moments, sync_project_index},
        screen_index::{
            OcrTextSpan, SCREEN_INDEX_SCHEMA_VERSION, ScreenEvent, ScreenEventIndex,
            ScreenEventKind,
        },
        visual_index::analyze_media_visual_index,
    },
    model::{
        SourceId,
        piece::PieceAddress,
        project::Project,
        source::{Fingerprint, Source},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
};

fn bundled_tools() -> MediaTools {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .expect("FFmpeg and ffprobe on PATH")
}

fn make_source(path: PathBuf, duration_secs: i64) -> Source {
    let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(1024);
    Source {
        id: SourceId::new(),
        order: 0,
        path,
        duration: Time(duration_secs * FLICKS_PER_SECOND),
        file_fingerprint: Fingerprint {
            size_bytes: size,
            modified_at: Utc::now(),
            duration: Time(duration_secs * FLICKS_PER_SECOND),
        },
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 640,
        height: 360,
        display_width: 640,
        display_height: 360,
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
fn real_ffmpeg_three_scene_mp4_shot_boundary_phash_and_fts5_search() {
    let tools = bundled_tools();
    let dir = std::env::temp_dir().join(format!("ugli-011-e2e-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let mp4 = dir.join("three-scenes.mp4");

    // Generate a 9-second 3-scene MP4 with distinct visual scenes at t=0s, t=3s, t=6s.
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x1133aa:s=640x360:r=30:d=3,drawbox=x=40:y=40:w=220:h=120:color=white:t=fill",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xff5500:s=640x360:r=30:d=3,drawbox=x=320:y=160:w=260:h=140:color=black:t=fill",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0c4714:s=640x360:r=30:d=3,drawbox=x=120:y=90:w=380:h=180:color=0xfbe8c2:t=fill",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=16000:cl=mono:d=9",
            "-filter_complex",
            "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]",
            "-map",
            "[v]",
            "-map",
            "3:a",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "2000k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&mp4)
        .status()
        .expect("ffmpeg must generate fixture mp4");
    assert!(status.success(), "ffmpeg fixture generation failed");

    // 1. Run pure-Rust HSV+Sobel ShotBoundary + 64-bit pHash dedup over real MP4 stream.
    let src = make_source(mp4.clone(), 9);
    let t0 = Instant::now();
    let vis = analyze_media_visual_index(
        &tools,
        src.id.as_uuid().to_string(),
        &mp4,
        src.duration,
        1000,
    )
    .expect("visual index must succeed");
    let vis_ms = t0.elapsed().as_millis();
    assert_eq!(
        vis.shots.len(),
        3,
        "must detect all 3 distinct scenes, got {:?}",
        vis.shots
    );
    assert!(
        vis.dedup_ratio >= 0.50,
        "static frames inside each 3s scene must collapse via 64-bit pHash (got dedup_ratio={})",
        vis.dedup_ratio
    );
    assert!(
        vis_ms < 3000,
        "9s visual indexing should be fast, took {vis_ms}ms"
    );

    // 2. Build Document with speech + OCR + cached visual index and test canonical tools.
    let mut project = Project::new("0.11 E2E".into(), "0.11.0".into());
    project.add_source(src.clone()).unwrap();
    let mut doc = Document::empty(project);
    let mk_word = |text: &str, s: i64, e: i64| {
        Word::new(
            text.into(),
            TimeRange::new(Time(s * FLICKS_PER_SECOND), Time(e * FLICKS_PER_SECOND)).unwrap(),
            src.id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        )
    };
    doc.words = vec![
        mk_word("Intro", 0, 1),
        mk_word("slide.", 1, 2),
        mk_word("Now", 3, 4),
        mk_word("launch", 4, 5),
        mk_word("pricing.", 5, 6),
    ];

    let cache_root = dir.join("cache");
    let cache = ProjectCache::new(&cache_root, doc.project.id).unwrap();
    let paths = cache.source(src.id, &src.file_fingerprint).unwrap();
    vis.write_cached(&paths.visual_index).unwrap();
    ScreenEventIndex {
        schema_version: SCREEN_INDEX_SCHEMA_VERSION,
        source_id: src.id.as_uuid().to_string(),
        duration_flicks: src.duration.0,
        sample_interval_ms: 1000,
        events: vec![ScreenEvent {
            start_flicks: 3 * FLICKS_PER_SECOND,
            end_flicks: 6 * FLICKS_PER_SECOND,
            kind: ScreenEventKind::TextChange,
            motion_score: 0.72,
            summary: "Launch Pricing Slide".into(),
            ocr_texts: vec![OcrTextSpan {
                text: "Founding Offer Pricing".into(),
                confidence: 0.99,
                x: 0.1,
                y: 0.1,
                width: 0.8,
                height: 0.3,
            }],
        }],
    }
    .write_cached(&paths.screen_events)
    .unwrap();

    let res_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("resources/bin");
    let ctx = ToolContext {
        cache_root: Some(&cache_root),
        resources: Some(&res_dir),
        ..ToolContext::default()
    };

    // 2a. `list_visual_changes` canonical tool
    let vis_outcome =
        execute_with_context(&mut doc, 1, "list_visual_changes", &json!({}), &ctx).unwrap();
    assert_eq!(vis_outcome.payload["sources"][0]["shotCount"], 3);

    // 2b. `search_project_moments` warm query latency & cross-modal fusion
    let first_search = execute_with_context(
        &mut doc,
        1,
        "search_project_moments",
        &json!({ "query": "pricing" }),
        &ctx,
    )
    .unwrap();
    assert!(first_search.payload["count"].as_u64().unwrap() >= 2);
    assert_eq!(first_search.payload["indexStats"]["rebuilt"], true);

    let warm_t0 = Instant::now();
    let warm_search = execute_with_context(
        &mut doc,
        1,
        "search_project_moments",
        &json!({ "query": "Founding" }),
        &ctx,
    )
    .unwrap();
    let warm_ms = warm_t0.elapsed().as_millis();
    assert_eq!(warm_search.payload["indexStats"]["rebuilt"], false);
    assert_eq!(warm_search.payload["hits"][0]["kind"], "ocr");
    assert!(
        warm_ms < 50,
        "warm FTS5 search must be sub-50ms, took {warm_ms}ms"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sample_clips_vad_visual_and_fts5_stress() {
    let library = &std::env::var_os("UGLI_TEST_MEDIA_LIBRARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reel_templates/media")
        });
    if !library.is_dir() {
        return;
    }
    let tools = bundled_tools();
    let mut clips: Vec<PathBuf> = fs::read_dir(library)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("mov")
            })
        })
        .collect();
    clips.sort();
    clips.truncate(5);
    assert!(
        !clips.is_empty(),
        "expected real UGC clips for stress testing"
    );

    let tmp = std::env::temp_dir().join(format!("ugli-ugc-stress-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let mut project = Project::new("UGC Stress".into(), "0.11.0".into());

    for (idx, clip) in clips.iter().enumerate() {
        let probed = tools.probe(clip, idx as u32).expect("probe real UGC clip");
        let src = probed.source;
        let dur = src.duration;

        // 1. Visual perception (ShotBoundary + 64-bit pHash dedup) on real UGC video
        let t_vis = Instant::now();
        let vis = analyze_media_visual_index(&tools, src.id.as_uuid().to_string(), clip, dur, 1000)
            .expect("visual index on real UGC clip");
        assert!(vis.total_sampled_frames > 0);
        assert!(!vis.shots.is_empty());
        assert!(!vis.distinct_keyframes.is_empty());
        let vis_ms = t_vis.elapsed().as_millis();

        let cache = ProjectCache::new(&tmp, project.id).unwrap();
        // 2. Silero VAD neural silence detection on real audio when present
        let mut vad_ms = 0u128;
        let mut vad_windows = 0usize;
        if src.has_audio {
            let extracted = tools
                .extract_audio(
                    &src,
                    &cache,
                    ExtractOptions::default(),
                    &Cancellation::default(),
                )
                .expect("extract real clip PCM");
            let t_vad = Instant::now();
            let sil = detect_silence(
                &extracted.path,
                SilenceOptions::default(),
                &Cancellation::default(),
            )
            .expect("Silero VAD silence detect on real clip");
            vad_ms = t_vad.elapsed().as_millis();
            vad_windows = sil.vad_speech_prob.len();
            assert_eq!(
                sil.vad_speech_prob.len(),
                sil.loudness_dbfs.len(),
                "Silero VAD 10ms probabilities must match loudness grid"
            );
            // Also verify Silero VAD pre-ASR speech gating runs cleanly without error
            // (returns Some(windows) for speech/silence, or None fallback for loud music-only clips).
            let mut reader = ugli_core::audio::wav::PcmReader::open(&extracted.path).unwrap();
            let mut raw_i16 = vec![0i16; reader.info.samples as usize];
            let n = reader.read_samples(&mut raw_i16).unwrap();
            let pcm_f32: Vec<f32> = raw_i16[..n]
                .iter()
                .map(|&s| f32::from(s) / 32768.0)
                .collect();
            let _asr_wins = vad::speech_windows_for_asr(&pcm_f32);
            let probs = vad::score_16k(&pcm_f32).expect("Silero VAD raw scoring must succeed");
            assert!(
                !probs.is_empty(),
                "Silero VAD must score real UGC audio frames"
            );
        }

        let paths = cache.source(src.id, &src.file_fingerprint).unwrap();
        vis.write_cached(&paths.visual_index).unwrap();
        project.add_source(src).unwrap();

        eprintln!(
            "[UGC stress #{idx}] {} | frames={} distinct={} dedup={:.0}% shots={} vis={}ms | vad_wins={} vad={}ms",
            clip.file_name().unwrap().to_string_lossy(),
            vis.total_sampled_frames,
            vis.distinct_frame_count,
            vis.dedup_ratio * 100.0,
            vis.shots.len(),
            vis_ms,
            vad_windows,
            vad_ms
        );
    }

    // 3. Multi-clip SQLite FTS5 sync + warm query latency across all 5 real clips
    let doc = Document::empty(project);
    let db = index_db_path(&tmp, &doc).unwrap();
    let stats = sync_project_index(&doc, Some(&tmp), &db).unwrap();
    assert!(stats.rebuilt);
    assert!(stats.shot_rows >= 5);
    let t_q = Instant::now();
    let hits = search_moments(&db, "scene", None, None, 20).unwrap();
    let q_us = t_q.elapsed().as_micros();
    assert!(!hits.is_empty());
    assert!(q_us < 15_000, "FTS5 multi-clip search took {q_us}us");
    eprintln!(
        "[UGC stress FTS5] indexed {} shots across 5 real clips; query returned {} hits in {}us",
        stats.shot_rows,
        hits.len(),
        q_us
    );

    let _ = fs::remove_dir_all(&tmp);
}
