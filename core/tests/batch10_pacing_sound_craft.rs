//! Phase 2 Batch 10 Verification:
//! - Continuous keyframed camera drift (`startScale: 1.0 -> endScale: 1.12`) across evaluator & FFmpeg `zoompan`
//! - Non-destructive `set_clip_speed(rate: 2.0)` halving rendered duration & shifting downstream anchored SFX
//! - J-cut (`audioLeadInMs: 220`) beginning incoming audio 220ms early with smooth `acrossfade` & zero clicks
//! - Beat-aware `endMode: "musical_sting"` ending cleanly `<= -1.0 dBTP` with exact zero crossings & audible tonic chord
use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    api::dto::KeptRecord,
    export::movie::{MovieRenderPlan, audio::AudioSlice},
    model::{
        SourceId,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        zoom::evaluate_zoom_at,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
    tools::{ToolContext, execute_with_context},
};

fn make_doc() -> (Document, SourceId) {
    let mut p = Project::new("Batch10 Craft".into(), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(20 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: std::env::temp_dir().join("batch10-source.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 8192,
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
    };
    p.add_source(src).unwrap();
    (Document::empty(p), sid)
}

#[test]
fn batch10_camera_drift_speed_ramp_j_cut_and_musical_sting() {
    let tmp = std::env::temp_dir().join(format!("ugli-batch10-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let ctx = ToolContext {
        cache_root: Some(tmp.as_path()),
        ..ToolContext::default()
    };
    let (mut doc, sid) = make_doc();
    let sid_str = sid.as_uuid().to_string();
    let mut rev = 0u64;

    // 1. Continuous Ken Burns camera drift (`1.00 -> 1.12`) across 0..5000ms.
    execute_with_context(
        &mut doc,
        rev,
        "add_zoom",
        &json!({
            "sourceId": sid_str,
            "startMs": 0,
            "endMs": 5000,
            "focusX": 0.5,
            "focusY": 0.4,
            "scale": 1.12,
            "startScale": 1.0,
            "endScale": 1.12,
            "startFocusX": 0.45,
            "startFocusY": 0.42,
            "endFocusX": 0.55,
            "endFocusY": 0.36,
            "easing": "linear"
        }),
        &ctx,
    )
    .expect("add continuous drift zoom");
    rev += 1;

    let z_start = evaluate_zoom_at(&doc.project.zoom_sections, &sid_str, 0);
    let z_mid = evaluate_zoom_at(
        &doc.project.zoom_sections,
        &sid_str,
        (2.5 * FLICKS_PER_SECOND as f64) as i64,
    );
    let z_late = evaluate_zoom_at(
        &doc.project.zoom_sections,
        &sid_str,
        (4.9 * FLICKS_PER_SECOND as f64) as i64,
    );
    assert!((z_start.scale - 1.0).abs() < 1e-4);
    assert!(
        (z_mid.scale - 1.06).abs() < 1e-3,
        "mid scale={}",
        z_mid.scale
    );
    assert!(z_late.scale > 1.11 && z_late.scale <= 1.121);
    assert!(z_late.center_x > z_mid.center_x && z_mid.center_x >= z_start.center_x);

    let zoom_plan = MovieRenderPlan::for_test_zooms(doc.project.zoom_sections.clone());
    let zoom_expr = zoom_plan
        .zoom_filters(
            KeptRecord {
                source_id: sid_str.clone(),
                start_flicks: 0,
                end_flicks: 5 * FLICKS_PER_SECOND,
                instance_id: None,
            },
            1080,
            1920,
            "30/1",
        )
        .expect("zoom_filters");
    assert!(zoom_expr.contains("zoompan=z="));
    assert!(zoom_expr.contains("clip(("));

    // 2. Split at 10_000ms, anchor an SFX at seam 0, then apply `set_clip_speed(rate: 2.0)` on 2..6s (4s -> 2s).
    execute_with_context(
        &mut doc,
        rev,
        "split_clip",
        &json!({ "sourceId": sid_str, "atMs": 10000 }),
        &ctx,
    )
    .expect("split_clip");
    rev += 1;
    let sfx_out = execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_whip_pan",
            "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": 0 }
        }),
        &ctx,
    )
    .expect("add seam-anchored SFX");
    let sfx_id = sfx_out.payload["audioClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        (sfx_out.payload["audioClip"]["resolvedStartMs"]
            .as_f64()
            .unwrap()
            - 10_000.0)
            .abs()
            < 5.0
    );
    rev += 1;

    let spd_out = execute_with_context(
        &mut doc,
        rev,
        "set_clip_speed",
        &json!({
            "sourceId": sid_str,
            "startMs": 2000,
            "endMs": 6000,
            "rate": 2.0,
            "audioMode": "mute",
            "rampMs": 150
        }),
        &ctx,
    )
    .expect("set_clip_speed");
    assert!(spd_out.mutated);
    assert_eq!(spd_out.payload["renderedDurationMs"], 18_000);
    rev += 1;

    // Downstream seam-anchored SFX must now resolve at 8000ms (2000ms earlier)!
    let clips = execute_with_context(&mut doc, rev, "list_audio_clips", &json!({}), &ctx).unwrap();
    let sfx_now = clips.payload["audioClips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == sfx_id)
        .unwrap();
    assert!(
        (sfx_now["resolvedStartMs"].as_f64().unwrap() - 8_000.0).abs() < 5.0,
        "expected anchored SFX to track speed ramp to 8000ms, got {}",
        sfx_now["resolvedStartMs"]
    );

    // 3. J-cut (`audioLeadInMs: 220`) on seam 0 begins incoming audio 220ms early with smooth `acrossfade`.
    execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({
            "seamIndex": 0,
            "kind": "cross_dissolve",
            "durationMs": 200,
            "audioLeadInMs": 220
        }),
        &ctx,
    )
    .expect("set J-cut transition");
    rev += 1;
    assert_eq!(doc.project.transitions[0].audio_lead_in_ms, 220);

    let audio_plan = MovieRenderPlan::for_test_transitions(doc.project.transitions.clone());
    let graph = audio_plan
        .timeline_audio(
            vec![
                AudioSlice {
                    source: sid_str.clone(),
                    input: 0,
                    start: 0,
                    end: 10 * FLICKS_PER_SECOND,
                    primary: Some(0),
                    system: None,
                },
                AudioSlice {
                    source: sid_str.clone(),
                    input: 0,
                    start: 10 * FLICKS_PER_SECOND,
                    end: 20 * FLICKS_PER_SECOND,
                    primary: Some(0),
                    system: None,
                },
            ],
            vec![],
            1,
            None,
            1,
        )
        .expect("timeline_audio");
    let joined = graph.filters.join(";");
    assert!(
        joined.contains("atrim=start=9.780000000"),
        "expected J-cut incoming audio start at 9.780s (220ms early), got: {joined}"
    );
    assert!(
        joined.contains("acrossfade=d=0.220000"),
        "expected smooth 220ms acrossfade for J-cut, got: {joined}"
    );

    // Confirm `verify_cut_seams` passes with zero issues!
    let seam_qa = execute_with_context(&mut doc, rev, "verify_cut_seams", &json!({}), &ctx)
        .expect("verify_cut_seams");
    assert_eq!(seam_qa.payload["status"], "passed");

    // 4. Beat-aware musical ending sting (`endMode: "musical_sting"`) -> valid WAV <= -1.0 dBTP & zero crossings.
    let sting_out = execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "upbeat_creator",
            "startMs": 0,
            "endMs": 6000,
            "gainDb": -16.0,
            "endMode": "musical_sting"
        }),
        &ctx,
    )
    .expect("add musical_sting music bed");
    let sting_path = PathBuf::from(
        sting_out.payload["audioClip"]["assetPath"]
            .as_str()
            .expect("sting assetPath"),
    );
    assert!(sting_path.exists(), "sting WAV must exist: {sting_path:?}");
    let bytes = fs::read(&sting_path).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let pcm_bytes = &bytes[44..];
    let samples: Vec<i16> = pcm_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    // Exact zero-crossing edges.
    assert_eq!(samples[0], 0);
    assert_eq!(samples[1], 0);
    assert_eq!(samples[samples.len() - 2], 0);
    assert_eq!(samples[samples.len() - 1], 0);
    // Peak strictly <= -1.0 dBTP (0.89125 * 32768 ~= 29204).
    let max_abs = samples.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
    let peak_dbtp = 20.0 * (f64::from(max_abs) / 32768.0).log10();
    assert!(
        peak_dbtp <= -1.0,
        "musical sting peak {peak_dbtp:.2} dBTP > -1.0 dBTP"
    );
    // Audible energy in final 1.2s resolving sting tail.
    let tail = &samples[samples.len().saturating_sub(48_000 * 2)..];
    let tail_rms = (tail
        .iter()
        .map(|&s| {
            let v = f64::from(s) / 32768.0;
            v * v
        })
        .sum::<f64>()
        / tail.len() as f64)
        .sqrt();
    assert!(
        tail_rms > 0.01,
        "expected audible resolving cadence tail, got RMS {tail_rms}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
