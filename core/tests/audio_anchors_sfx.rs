use serde_json::json;
use std::{fs, path::PathBuf};
use ugli_core::{
    api::dto::ProjectRecord,
    audio::library::{AudioClipKind, builtin_audio_library, ensure_library_wav},
    model::{
        SourceId,
        audio_mix::{AudioTrackClip, resolve_audio_clips},
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time},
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
fn batch4_seam_source_and_animation_audio_anchors_track_upstream_transitions() {
    let mut project = Project::new("Batch 4 Anchored SFX".into(), "natural".into());
    project.canvas = ProjectCanvas::Vertical9x16;
    let src = make_source(0, std::env::temp_dir().join("batch4-fixture.mp4"), 18);
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    project.add_source(src).unwrap();
    let mut doc = Document::empty(project);
    let ctx = ToolContext::default();

    // Split into 3 playable segments: [0..6s], [6..12s], [12..18s] -> Seam 0 @ 6000ms, Seam 1 @ 12000ms
    let mut rev = 0u64;
    for split_ms in [6000, 12000] {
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

    // 1. Place a seam-anchored `sfx_whip_pan` on Seam 1 with offsetMs: -120
    let add_seam = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_whip_pan",
            "anchor": { "kind": "seam", "seamIndex": 1, "offsetMs": -120 }
        }),
        &ctx,
    )
    .unwrap();
    assert!(add_seam.mutated);
    rev += 1;
    let seam_clip_id = add_seam.payload["audioClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(add_seam.payload["audioClip"]["resolvedStartMs"], 11880.0); // 12000 - 120
    assert_eq!(add_seam.payload["audioClip"]["resolvedEndMs"], 12200.0); // + 320ms duration
    assert_eq!(add_seam.payload["audioClip"]["anchorResolved"], true);

    // 2. Place a source_time-anchored `sfx_pop_soft` at source 14000ms (offsetMs: 0)
    let add_src = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_pop_soft",
            "anchor": { "kind": "source_time", "sourceId": sid_str, "sourceMs": 14000.0, "offsetMs": 0 }
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    let src_clip_id = add_src.payload["audioClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(add_src.payload["audioClip"]["resolvedStartMs"], 14000.0);

    // 3. Place an animation-anchored `sfx_swish_out` on animation exit edge (15s = 15 * FLICKS_PER_SECOND, offsetMs: -50)
    let anim_start = 13 * FLICKS_PER_SECOND;
    let anim_end = 15 * FLICKS_PER_SECOND;
    let add_anim = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_swish_out",
            "anchor": {
                "kind": "animation",
                "animationScope": { "source": sid_str, "start": anim_start, "end": anim_end },
                "edge": "end",
                "offsetMs": -50
            }
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    let anim_clip_id = add_anim.payload["audioClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(add_anim.payload["audioClip"]["resolvedStartMs"], 14950.0);

    // 4. Add a static unanchored clip to verify 100% backward compatibility
    let add_static = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_ui_click",
            "startMs": 2000,
            "endMs": 2140
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    let static_clip_id = add_static.payload["audioClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(add_static.payload["audioClip"]["resolvedStartMs"], 2000.0);

    // 5. Now add transitions on Seam 0 (400ms) and Seam 1 (300ms):
    //    - Seam 0 xfadeOffset = 6000 - 400 = 5600ms
    //    - Seam 1 xfadeOffset = 5600 + 6000 - 300 = 11300ms!
    //    - Downstream Segment 2 starts at 11300ms (total shift = -700ms)!
    tools::execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "smooth_blur", "durationMs": 400 }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    tools::execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 1, "kind": "zoom_in", "durationMs": 300 }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    // Verify `list_audio_clips` automatically shifts every anchored clip!
    let listed =
        tools::execute_with_context(&mut doc, rev, "list_audio_clips", &json!({}), &ctx).unwrap();
    let clips = listed.payload["audioClips"].as_array().unwrap();
    let find = |id: &str| clips.iter().find(|c| c["id"] == id).unwrap();

    // Seam 1 whip_pan: 11300 - 120 = 11180ms!
    assert_eq!(find(&seam_clip_id)["resolvedStartMs"], 11180.0);
    assert_eq!(find(&seam_clip_id)["resolvedEndMs"], 11500.0);
    // Source-time pop_soft (14000ms in seg 2 = 2000ms past 12000ms -> 11300 + 2000 = 13300ms!)
    assert_eq!(find(&src_clip_id)["resolvedStartMs"], 13300.0);
    // Animation exit swish_out (15000ms -> 11300 + 3000 - 50 = 14250ms!)
    assert_eq!(find(&anim_clip_id)["resolvedStartMs"], 14250.0);
    // Static unanchored ui_click stays unchanged at 2000ms!
    assert_eq!(find(&static_clip_id)["resolvedStartMs"], 2000.0);

    // 6. Change Seam 0 transition duration from 400ms -> 600ms (+200ms overlap) -> Seam 1 shifts by -200ms!
    tools::execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "smooth_blur", "durationMs": 600 }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    let resolved_after = resolve_audio_clips(&doc.project, &doc.cuts);
    let seam_res = resolved_after
        .iter()
        .find(|r| r.clip.id == seam_clip_id)
        .unwrap();
    assert_eq!(seam_res.resolved_start_ms, 10980.0); // 11100 - 120

    // 7. Verify ProjectRecord::from_project_and_cuts emits resolved playback startFlicks to Studio & MovieExport!
    let record = ProjectRecord::from_project_and_cuts(&doc.project, &doc.cuts);
    let dto_clips: Vec<AudioTrackClip> = serde_json::from_str(&record.audio_clips_json).unwrap();
    let dto_seam = dto_clips.iter().find(|c| c.id == seam_clip_id).unwrap();
    let dto_start_ms = (dto_seam.start_flicks as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
    assert!((dto_start_ms - 10980.0).abs() < 1.0);

    // 8. Verify clearing an anchor via `update_audio_clip(anchor: null)` works cleanly
    let cleared = tools::execute_with_context(
        &mut doc,
        rev,
        "update_audio_clip",
        &json!({ "id": seam_clip_id, "anchor": null, "startMs": 9000, "endMs": 9320 }),
        &ctx,
    )
    .unwrap();
    assert!(cleared.payload["audioClip"].get("anchor").is_none());
    assert_eq!(cleared.payload["audioClip"]["resolvedStartMs"], 9000.0);
}

#[test]
fn batch4_all_builtin_sfx_materialize_with_peak_under_minus_1_dbtp_and_zero_crossings() {
    let cache = std::env::temp_dir().join(format!("ugli-b4-sfx-{}", Uuid::now_v7()));
    fs::create_dir_all(&cache).unwrap();

    let library = builtin_audio_library();
    let sfx_tracks: Vec<_> = library
        .iter()
        .filter(|t| t.kind == AudioClipKind::Sfx)
        .collect();

    // All 8 Batch 4 SFX + all 16 existing SFX must be present (24 total)
    let required_new = [
        "sfx_whoosh_soft",
        "sfx_whip_pan",
        "sfx_pop_soft",
        "sfx_ui_click",
        "sfx_keystroke_burst",
        "sfx_sub_hit",
        "sfx_swish_out",
        "sfx_sparkle_reveal",
    ];
    for id in required_new {
        assert!(
            sfx_tracks.iter().any(|t| t.id == id),
            "Missing required Batch 4 SFX `{id}` in builtin_audio_library"
        );
    }
    assert!(sfx_tracks.len() >= 24);

    // Ceiling for -1.0 dBTP: 10^(-1.0 / 20.0) = 0.89125 -> <= 29204 out of 32767
    let max_allowed_peak = (f64::from(i16::MAX) * 10_f64.powf(-1.0 / 20.0)).floor() as i32;

    for track in &sfx_tracks {
        let wav_path = ensure_library_wav(&track.id, &cache)
            .unwrap_or_else(|e| panic!("Failed to materialize `{}`: {e}", track.id));
        let bytes = fs::read(&wav_path).unwrap();
        assert!(bytes.len() > 44, "WAV too small for `{}`", track.id);
        assert_eq!(
            &bytes[0..4],
            b"RIFF",
            "Missing RIFF header for `{}`",
            track.id
        );
        assert_eq!(
            &bytes[8..12],
            b"WAVE",
            "Missing WAVE header for `{}`",
            track.id
        );

        let pcm = &bytes[44..];
        assert_eq!(pcm.len() % 4, 0, "Unaligned stereo PCM for `{}`", track.id);
        let samples: Vec<i16> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert!(!samples.is_empty());

        // Zero-crossing edges: exact 0 on first and last stereo frames
        assert_eq!(samples[0], 0, "Non-zero start L for `{}`", track.id);
        assert_eq!(samples[1], 0, "Non-zero start R for `{}`", track.id);
        assert_eq!(
            samples[samples.len() - 2],
            0,
            "Non-zero end L for `{}`",
            track.id
        );
        assert_eq!(
            samples[samples.len() - 1],
            0,
            "Non-zero end R for `{}`",
            track.id
        );

        let mut peak: i32 = 0;
        let mut sum_sq: f64 = 0.0;
        for &s in &samples {
            let abs = i32::from(s).abs();
            if abs > peak {
                peak = abs;
            }
            let norm = f64::from(s) / f64::from(i16::MAX);
            sum_sq += norm * norm;
        }
        let rms = (sum_sq / samples.len() as f64).sqrt();
        assert!(
            peak <= max_allowed_peak,
            "SFX `{}` peak {peak} exceeds -1.0 dBTP ceiling ({max_allowed_peak})",
            track.id
        );
        assert!(
            rms > 0.005,
            "SFX `{}` has near-silent RMS ({rms:.6})",
            track.id
        );
    }

    let _ = fs::remove_dir_all(&cache);
}
