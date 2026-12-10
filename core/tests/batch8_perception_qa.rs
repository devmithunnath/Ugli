//! Phase 2 Batch 8 Verification:
//! - `get_subject_framing` returns bounding boxes & freeZones and caches results cleanly
//! - `get_speech_energy` ranks louder emphasized words strictly above flat filler words
//! - `get_audio_beats` returns exact BPM / barLengthMs / beatsMs / downbeatsMs for every built-in music track
//! - `verify_audio_mix` catches an intentionally loud -4 dB music bed under speech and fixes it with `autoRepair: true`
//! - `verify_visual_composition(platform: "reels")` catches right-edge Reels HUD column occlusion & `faceBox` overlap
use serde_json::json;
use std::{f64::consts::TAU, fs, path::PathBuf};
use ugli_core::{
    audio::library::{AudioClipKind, builtin_audio_library},
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
};

fn write_test_speech_wav(path: &std::path::Path) {
    // 6-second 16 kHz mono 16-bit PCM WAV:
    // 0.5-1.5s: quiet filler ("um", amp 0.04 ~ -28 dBFS)
    // 2.0-3.0s: loud emphasized punch word ("BOOM", amp 0.55 ~ -5 dBFS + higher harmonic)
    // 3.5-4.5s: quiet filler ("like", amp 0.05 ~ -26 dBFS)
    let sr = 16_000u32;
    let total = sr * 6;
    let mut pcm = Vec::with_capacity(total as usize);
    for i in 0..total {
        let t = i as f64 / sr as f64;
        let sample = if (0.5..1.5).contains(&t) {
            0.04 * (TAU * 220.0 * t).sin()
        } else if (2.0..3.0).contains(&t) {
            0.55 * (TAU * 440.0 * t).sin() + 0.20 * (TAU * 1320.0 * t).sin()
        } else if (3.5..4.5).contains(&t) {
            0.05 * (TAU * 210.0 * t).sin()
        } else {
            0.002 * (TAU * 120.0 * t).sin()
        };
        pcm.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    let data_bytes = (pcm.len() * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&sr.to_le_bytes());
    buf.extend_from_slice(&(sr * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for s in pcm {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    fs::write(path, buf).unwrap();
}

fn make_doc(wav_path: PathBuf) -> (Document, SourceId) {
    let mut p = Project::new("Batch8 QA".into(), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(6 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: wav_path,
        file_fingerprint: Fingerprint {
            size_bytes: 192_044,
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
    let mut doc = Document::empty(p);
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
        make_word(0, 500, 1500, "um"),
        make_word(1, 2000, 3000, "BOOM"),
        make_word(2, 3500, 4500, "like"),
    ];
    let built = ugli_core::transcribe::sentences::build(doc.project.sources(), &raw_words, &[])
        .expect("build sentences");
    doc.words = built.words;
    doc.sentences = built.sentences;
    (doc, sid)
}

#[test]
fn batch8_subject_framing_speech_energy_beats_mix_qa_and_platform_safe_zones() {
    let tmp = std::env::temp_dir().join(format!("ugli-batch8-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&tmp).unwrap();
    let wav = tmp.join("speech.wav");
    write_test_speech_wav(&wav);
    let cache = tmp.join("cache");
    let ctx = ToolContext {
        cache_root: Some(cache.as_path()),
        ..ToolContext::default()
    };
    let (mut doc, sid) = make_doc(wav);
    let sid_str = sid.as_uuid().to_string();
    let mut rev = 0u64;

    // 1. `get_subject_framing` returns freeZones & caches cleanly.
    let f1 = execute_with_context(&mut doc, rev, "get_subject_framing", &json!({}), &ctx)
        .expect("subject framing 1");
    assert_eq!(f1.payload["cached"], false);
    assert!(
        !f1.payload["framing"]["freeZones"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let f2 = execute_with_context(&mut doc, rev, "get_subject_framing", &json!({}), &ctx)
        .expect("subject framing cached");
    assert_eq!(f2.payload["cached"], true);

    // 2. `get_speech_energy` ranks loud emphasized "BOOM" strictly above flat fillers "um"/"like".
    let energy = execute_with_context(
        &mut doc,
        rev,
        "get_speech_energy",
        &json!({ "clock": "edited", "topN": 2 }),
        &ctx,
    )
    .expect("get_speech_energy");
    let top_word = energy.payload["topEmphasisMoments"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(top_word, "BOOM");
    let words = energy.payload["words"].as_array().unwrap();
    let um_score = words[0]["emphasisScore"].as_f64().unwrap();
    let boom_score = words[1]["emphasisScore"].as_f64().unwrap();
    let like_score = words[2]["emphasisScore"].as_f64().unwrap();
    assert!(
        boom_score > um_score && boom_score > like_score,
        "BOOM ({boom_score}) must outrank um ({um_score}) and like ({like_score})"
    );

    // 3. `get_audio_beats` returns exact BPM / barLengthMs / downbeatsMs for EVERY built-in music track.
    for track in builtin_audio_library()
        .into_iter()
        .filter(|t| t.kind == AudioClipKind::Music)
    {
        let expected_bpm = f64::from(track.bpm.unwrap());
        let expected_bar = (60_000.0 / expected_bpm) * 4.0;
        let out = execute_with_context(
            &mut doc,
            rev,
            "get_audio_beats",
            &json!({ "libraryId": track.id }),
            &ctx,
        )
        .expect("get_audio_beats");
        assert_eq!(out.payload["bpm"].as_f64().unwrap(), expected_bpm);
        assert!(
            (out.payload["barLengthMs"].as_f64().unwrap() - expected_bar).abs() < 0.2,
            "barLengthMs mismatch for {}",
            track.id
        );
        let beats = out.payload["beatsMs"].as_array().unwrap();
        let downbeats = out.payload["downbeatsMs"].as_array().unwrap();
        assert!(beats.len() >= 4);
        assert_eq!(downbeats[0].as_f64().unwrap(), 0.0);
        assert!((downbeats[1].as_f64().unwrap() - expected_bar).abs() < 0.2);
    }

    // 4. `verify_audio_mix` catches an intentionally loud -4 dB music bed (0 dB ducking) under speech
    //    and fixes it automatically with `autoRepair: true`.
    execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "upbeat_creator",
            "startMs": 0,
            "endMs": 6000,
            "gainDb": -4.0,
            "duckingDb": 0.0
        }),
        &ctx,
    )
    .expect("add hot music bed");
    rev += 1;

    let mix_bad = execute_with_context(
        &mut doc,
        rev,
        "verify_audio_mix",
        &json!({ "autoRepair": false }),
        &ctx,
    )
    .expect("verify_audio_mix bad");
    assert_eq!(mix_bad.payload["passed"], false);
    assert!(
        mix_bad.payload["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "music_too_hot_under_speech"),
        "expected music_too_hot_under_speech finding: {}",
        mix_bad.payload
    );

    let mix_fixed = execute_with_context(
        &mut doc,
        rev,
        "verify_audio_mix",
        &json!({ "autoRepair": true }),
        &ctx,
    )
    .expect("verify_audio_mix autoRepair");
    assert!(mix_fixed.mutated);
    rev += 1;
    assert_eq!(mix_fixed.payload["repaired"], true);
    assert_eq!(mix_fixed.payload["passed"], true);
    assert!(
        mix_fixed.payload["voiceToMusicSeparationDb"]
            .as_f64()
            .unwrap()
            >= 14.0
    );

    // 5. `verify_visual_composition(platform: "reels")` catches BOTH Reels right-edge HUD occlusion
    //    AND `faceBox` overlap against cached subject framing!
    let framing_cache = cache
        .join("ugli/projects")
        .join(doc.project.id.as_uuid().to_string())
        .join(format!("subject_framing_{}_192044.json", sid.as_uuid()));
    fs::write(
        &framing_cache,
        serde_json::to_vec_pretty(&json!({
            "sampledFrames": 4,
            "faceDetected": true,
            "faceBox": { "x": 0.32, "y": 0.24, "width": 0.36, "height": 0.26 },
            "eyeLineY": 0.33,
            "subjectBox": { "x": 0.20, "y": 0.24, "width": 0.60, "height": 0.72 },
            "recommendedFocusX": 0.50,
            "recommendedFocusY": 0.33,
            "freeZones": [
                { "region": "top", "xMin": 0.08, "xMax": 0.92, "yMin": 0.06, "yMax": 0.20 }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    // Text #1 inside Instagram Reels right-edge icon column (x=0.80, width=0.14 -> right=0.94, y=0.55)
    doc.project.timed_texts.push(TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        source_id: sid_str.clone(),
        start_flicks: 0,
        end_flicks: 2 * FLICKS_PER_SECOND,
        text: "Follow".into(),
        x: 0.80,
        y: 0.55,
        width: 0.14,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 42.0,
            foreground_rgb: 0xFFFFFF,
            alignment: TextAlignment::Center,
            background_opacity: 0.8,
            ..TimedTextStyle::default()
        },
        instance_id: None,
        label: Some("HUD Colliding Badge".into()),
        behind_subject: false,
        ..TimedText::default()
    });
    // Text #2 directly covering speaker's faceBox (x=0.35, y=0.30)
    doc.project.timed_texts.push(TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        source_id: sid_str,
        start_flicks: 2 * FLICKS_PER_SECOND,
        end_flicks: 4 * FLICKS_PER_SECOND,
        text: "Covering Face".into(),
        x: 0.35,
        y: 0.30,
        width: 0.30,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 48.0,
            foreground_rgb: 0xFFFFFF,
            alignment: TextAlignment::Center,
            background_opacity: 0.8,
            ..TimedTextStyle::default()
        },
        instance_id: None,
        label: Some("Face Colliding Title".into()),
        behind_subject: false,
        ..TimedText::default()
    });

    let vis = execute_with_context(
        &mut doc,
        rev,
        "verify_visual_composition",
        &json!({ "platform": "reels", "autoRepair": false }),
        &ctx,
    )
    .expect("verify_visual_composition reels");
    let findings = vis.payload["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["kind"] == "platform_hud_occlusion" && f["zone"] == "right_action_column"),
        "expected Reels right_action_column HUD finding: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f["kind"] == "face_occlusion"),
        "expected face_occlusion finding: {findings:?}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn run_qa_and_physics_respects_auto_repair_false_and_avoids_phantom_revision_bump() {
    let tmp = std::env::temp_dir().join(format!("ugli_lite35_qa_{}", uuid::Uuid::now_v7()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let wav = tmp.join("speech.wav");
    write_test_speech_wav(&wav);
    let (mut doc, sid) = make_doc(wav);
    let source_str = sid.as_uuid().to_string();

    // Add an out-of-bounds low-contrast title so physics has deterministic repairs available.
    doc.project.timed_texts.push(TimedText {
        id: uuid::Uuid::now_v7().to_string(),
        source_id: source_str.clone(),
        start_flicks: FLICKS_PER_SECOND,
        end_flicks: 3 * FLICKS_PER_SECOND,
        text: "Unsafe Edge Title".into(),
        x: 0.01,
        y: 0.04,
        width: 0.85,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 48.0,
            foreground_rgb: 0x808080,
            alignment: TextAlignment::Center,
            background_opacity: 0.0,
            ..TimedTextStyle::default()
        },
        instance_id: None,
        label: Some("Edge Title".into()),
        behind_subject: false,
        ..TimedText::default()
    });
    // Also add a sloppy cut overlapping a spoken word ("um" at 0.5..1.5s) so physics seam repair triggers.
    let sloppy = ugli_core::model::cut::Cut::new(
        sid,
        TimeRange::new(
            Time(FLICKS_PER_SECOND * 3 / 10),
            Time(FLICKS_PER_SECOND * 8 / 10),
        )
        .unwrap(),
        ugli_core::model::cut::CutReason::Pause,
        ugli_core::model::cut::CutOrigin::Ai,
        ugli_core::model::cut::Confidence::Sure,
    );
    let sloppy_id = sloppy.id;
    doc.cuts.add(sloppy).unwrap();
    doc.cuts
        .set_status(sloppy_id, ugli_core::model::cut::CutStatus::Approved)
        .unwrap();

    let ctx = ToolContext {
        cache_root: Some(&tmp),
        ..ToolContext::default()
    };

    // 1. Dry-run: `runPhysics: true, autoRepair: false` MUST NOT mutate `doc`!
    let before_doc = doc.clone();
    let dry = execute_with_context(
        &mut doc,
        4,
        "run_qa_and_physics",
        &json!({
            "targetPlatform": "universal",
            "autoRepair": false,
            "runPhysics": true
        }),
        &ctx,
    )
    .expect("run_qa_and_physics dry-run");
    assert!(!dry.mutated, "autoRepair: false must never mutate document");
    assert_eq!(doc.project, before_doc.project);
    assert_eq!(doc.cuts, before_doc.cuts);
    assert_eq!(doc.captions, before_doc.captions);
    assert_eq!(doc.words, before_doc.words);
    assert_eq!(doc.conversation, before_doc.conversation);
    assert_eq!(dry.payload["autoRepaired"], false);
    assert_eq!(dry.payload["revision"], 4);
    assert_eq!(dry.payload["physics"]["mutated"], false);
    assert_eq!(dry.payload["physics"]["dryRun"], true);
    assert_eq!(dry.payload["physics"]["wouldMutate"], true);
    assert_eq!(dry.payload["status"], "needs_review");
    assert!(
        dry.payload["remainingIssues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["domain"] == "physics"),
        "expected dry-run physics finding in remainingIssues: {}",
        dry.payload
    );

    // 2. Live save via MCP server `agent_transaction` with `autoRepair: false` must NOT bump revision,
    //    and with `autoRepair: true` must bump revision strictly by +1 (no phantom +2 / empty diff)!
    let pkg = tmp.join("qa-rev-check.ugli");
    ugli_core::project::save(&pkg, &doc).expect("save project");
    let pkg_str = pkg.to_string_lossy().to_string();

    let dry_mcp = ugli_core::agent_server::call_tool(&json!({
        "name": "run_qa_and_physics",
        "arguments": {
            "project": pkg_str,
            "targetPlatform": "universal",
            "autoRepair": false,
            "runPhysics": true
        }
    }))
    .expect("mcp dry-run qa");
    let dry_json: serde_json::Value =
        serde_json::from_str(dry_mcp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(dry_json["autoRepaired"], false);
    let after_dry = ugli_core::project::load(&pkg).unwrap();
    assert_eq!(
        after_dry.document.captions.agent_revision, 0,
        "read-only QA must not bump saved agent_revision"
    );

    let repair_mcp = ugli_core::agent_server::call_tool(&json!({
        "name": "run_qa_and_physics",
        "arguments": {
            "project": pkg_str,
            "targetPlatform": "universal",
            "autoRepair": true,
            "runPhysics": true
        }
    }))
    .expect("mcp autoRepair qa");
    let repair_json: serde_json::Value =
        serde_json::from_str(repair_mcp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(repair_json["autoRepaired"], true);
    assert_eq!(repair_json["revision"], 1);
    let after_repair = ugli_core::project::load(&pkg).unwrap();
    assert_eq!(
        after_repair.document.captions.agent_revision, 1,
        "run_qa_and_physics(autoRepair: true, runPhysics: true) must bump agent_revision by strictly +1, not +2"
    );

    // `diff_revisions(0 -> 1)` must report real changed domains (never an empty-domain phantom bump).
    let diff_mcp = ugli_core::agent_server::call_tool(&json!({
        "name": "diff_revisions",
        "arguments": {
            "project": pkg_str,
            "fromRevision": 0,
            "toRevision": 1
        }
    }))
    .expect("diff_revisions 0->1");
    let diff_json: serde_json::Value =
        serde_json::from_str(diff_mcp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        !diff_json["changedDomains"].as_array().unwrap().is_empty(),
        "expected non-empty changedDomains across rev 0 -> 1: {diff_json}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
