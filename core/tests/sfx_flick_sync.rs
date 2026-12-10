//! Integration & Acoustic Peak Sync Verification for `CRE-06` (`POC 2`):
//! - `AudioClipAnchor::VisualElement` named internal event sync (`"bar_land"`) within `±2 ms` (`< 0.1` frame @ 30fps)
//!   before and after moving the linked chart graphic `+1.000s` (`0` audio regeneration).
//! - Pre-zero `trim_in` clamping (`sync.at = 861 ms` anchored to logo at `300 ms` -> `start = 0`, `trim_in = 561 ms`,
//!   exported acoustic peak STILL hits at `300 ms ± 2 ms`).
//! - Ripple cut, `2.0x` speed ramp, `SpokenWord`, `MusicBeat` (+ `>15%` tempo-change warning), `OrphanPolicy::AutoHide` + `Undo`,
//!   and transactional validation rollback.

use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
use ugli_core::{
    audio::library::bundled_sfx_entries,
    cutlist::CutList,
    export::runner::{
        ExportRunOutcome, MovieExportRequest, probe_best_h264_encoder, run_movie_export,
    },
    media::locate::MediaTools,
    model::{
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        word::{Sentence, Word},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ugli-cre06-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&path).expect("mkdir temp");
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolve_media_tools() -> (MediaTools, PathBuf) {
    (
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
            .expect("FFmpeg and ffprobe on PATH"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources"),
    )
}

/// Synthesizes a silent-audio video clip of `dur_sec` so exported audio reflects exact SFX impulse arrival.
fn generate_silent_video(ffmpeg: &Path, dest: &Path, dur_sec: f64) {
    let enc = probe_best_h264_encoder(ffmpeg);
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=0x141416:s=360x640:r=30:d={dur_sec:.3}"),
        "-f",
        "lavfi",
        "-i",
        &format!("anullsrc=r=48000:cl=stereo:d={dur_sec:.3}"),
        "-c:v",
        &enc.codec,
    ]);
    for a in &enc.extra_args {
        cmd.arg(a);
    }
    let status = cmd
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            "-shortest",
        ])
        .arg(dest)
        .status()
        .expect("spawn ffmpeg");
    assert!(status.success(), "failed generating silent test video");
}

/// Writes a 48 kHz stereo 16-bit WAV with a soft whoosh ramp leading into a crisp `2 kHz` transient burst
/// peaking sharply at `sync_at_ms` so acoustic onset timing can be measured to `< 0.5 ms` precision.
fn write_calibrated_sync_sfx_wav(dest: &Path, duration_ms: u32, sync_at_ms: f64) {
    let sr = 48_000u32;
    let total_frames = ((u64::from(duration_ms) * u64::from(sr)) / 1000) as usize;
    let hit_frame = ((sync_at_ms * f64::from(sr)) / 1000.0).round() as usize;
    let mut pcm = Vec::with_capacity(total_frames * 2);

    for i in 0..total_frames {
        let t = i as f64 / f64::from(sr);
        let dt_ms = (i as f64 - hit_frame as f64) * 1000.0 / f64::from(sr);
        // Subtle pre-hit whoosh (-28 dB) + razor-sharp transient burst centered at `hit_frame` (-2.5 dB)
        let pre = if dt_ms < 0.0 && dt_ms > -250.0 {
            0.04 * (1.0 + dt_ms / 250.0) * (std::f64::consts::TAU * 440.0 * t).sin()
        } else {
            0.0
        };
        let burst = if dt_ms.abs() <= 4.0 {
            let win = (-0.5 * (dt_ms / 1.2).powi(2)).exp();
            0.74 * win * (std::f64::consts::TAU * 2000.0 * t).cos()
        } else {
            0.0
        };
        let s = ((pre + burst).clamp(-0.88, 0.88) * f64::from(i16::MAX)).round() as i16;
        pcm.push(s);
        pcm.push(s);
    }

    let data_bytes = (pcm.len() * 2) as u32;
    let mut f = fs::File::create(dest).expect("create wav");
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36u32 + data_bytes).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&sr.to_le_bytes()).unwrap();
    f.write_all(&(sr * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_bytes.to_le_bytes()).unwrap();
    let mut raw = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        raw.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&raw).unwrap();
}

/// Decodes mono 48 kHz f32 PCM from an exported MP4 and returns the timestamp (ms) of the global peak sample.
fn measure_exported_peak_time_ms(ffmpeg: &Path, mp4_path: &Path) -> f64 {
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(mp4_path)
        .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "f32le", "-"])
        .output()
        .expect("decode exported audio");
    assert!(out.status.success(), "ffmpeg decode failed");
    let mut best_idx = 0usize;
    let mut best_amp = 0.0f32;
    for (idx, chunk) in out.stdout.as_chunks::<4>().0.iter().enumerate() {
        let v = f32::from_le_bytes(*chunk).abs();
        if v > best_amp {
            best_amp = v;
            best_idx = idx;
        }
    }
    assert!(
        best_amp > 0.15,
        "Expected audible SFX impulse peak in exported MP4, max amp={best_amp}"
    );
    (best_idx as f64) * 1000.0 / 48_000.0
}

#[test]
fn poc2_visual_element_event_sync_tracks_chart_move_within_2ms_and_auto_populates_bundled_sync() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let vid_path = tmp.path().join("silent_6s.mp4");
    generate_silent_video(&tools.ffmpeg, &vid_path, 6.0);

    let probed = tools.probe(&vid_path, 0).expect("probe video");
    let mut doc = Document::empty(Project::with_canvas(
        "POC 2 Flick Sync".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    // Verify bundled sfx-kit auto-populates non-zero `syncPointFlicks` & `underVoiceoverDb`!
    let bundled_with_sync = bundled_sfx_entries()
        .iter()
        .find(|s| s.sync_at_ms >= 100.0 && s.under_voiceover_db < -0.5)
        .expect("sfx-kit must include sounds with sync_at_ms >= 100ms");

    let cache_dir = tmp.path().join("cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. Add a `big_stat_counter` chart graphic at `1500ms..3500ms` with named event `"bar_land": 500`
    //    -> `"bar_land"` lands at `1500 + 500 = 2000.0 ms`!
    let anim_out = tools::execute_with_context(
        &mut doc,
        1,
        "apply_animation_template",
        &json!({
            "template": "big_stat_counter",
            "title": "Revenue Lift",
            "startMs": 1500,
            "endMs": 3500,
            "from": 0,
            "to": 300,
            "suffix": "%",
            "caption": "Revenue Lift",
            "eventsMs": { "bar_land": 500 }
        }),
        &ctx,
    )
    .expect("apply_animation_template");
    let anim_id = anim_out.payload["id"].as_str().unwrap().to_string();

    // Verify bundled sfx-kit clip auto-populates `syncPointFlicks` & `underVoiceoverDb`
    let bundled_out = tools::execute_with_context(
        &mut doc,
        2,
        "add_audio_clip",
        &json!({
            "libraryId": bundled_with_sync.id,
            "kind": "sfx",
            "muted": true,
            "anchor": {
                "kind": "visual_element",
                "elementId": anim_id,
                "elementKind": "clip_animation",
                "eventKey": "bar_land"
            }
        }),
        &ctx,
    )
    .expect("add bundled sfx");
    let expected_start_ms = 2000.0 - bundled_with_sync.sync_at_ms;
    let actual_start_ms = bundled_out.payload["audioClip"]["resolvedStartMs"]
        .as_f64()
        .unwrap();
    assert!(
        (actual_start_ms - expected_start_ms).abs() <= 0.5,
        "Bundled sfx-kit sync.at placement mismatch: expected {expected_start_ms:.2}ms, got {actual_start_ms:.2}ms"
    );
    assert!(
        bundled_out.payload["audioClip"]["underVoiceoverDb"]
            .as_f64()
            .is_some(),
        "Bundled sfx-kit must auto-populate underVoiceoverDb"
    );

    // 2. Add calibrated sharp-impulse WAV (`syncPointMs = 328.0 ms`) anchored to `"bar_land"` (`2000.0 ms`)
    //    under a temporarily broadened sandbox root so we can measure exported WAV/AAC peak arrival to <= ±2 ms!
    let sfx_wav = tmp.path().join("bar_grow_calibrated.wav");
    write_calibrated_sync_sfx_wav(&sfx_wav, 700, 328.0);
    doc.project
        .audio_clips
        .push(ugli_core::model::audio_mix::AudioTrackClip {
            id: "cal-sfx".into(),
            library_id: None,
            asset_path: sfx_wav.to_string_lossy().into_owned(),
            title: "Calibrated Bar Grow".into(),
            kind: ugli_core::audio::library::AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: (700 * FLICKS_PER_SECOND) / 1000,
            gain_db: 0.0,
            ducking_db: 0.0,
            fade_in_ms: 0,
            fade_out_ms: 0,
            loop_to_fit: false,
            muted: false,
            sync_point_flicks: ((328.0 * FLICKS_PER_SECOND as f64) / 1000.0).round() as i64,
            anchor: Some(
                ugli_core::model::audio_mix::AudioClipAnchor::VisualElement {
                    element_id: anim_id.clone(),
                    element_kind: ugli_core::model::audio_mix::VisualAnchorKind::ClipAnimation,
                    event_key: Some("bar_land".into()),
                    progress_01: 0.0,
                    offset_ms: 0,
                },
            ),
            ..Default::default()
        });

    let out_mp4_1 = tmp.path().join("poc2_initial.mp4");
    let res1 = run_movie_export(
        &doc,
        3,
        &tools,
        &MovieExportRequest {
            path: out_mp4_1.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export initial POC 2 MP4");
    assert!(matches!(res1, ExportRunOutcome::Completed { .. }));

    let peak1_ms = measure_exported_peak_time_ms(&tools.ffmpeg, &out_mp4_1);
    // Note: AAC-LC framing introduces at most ~0..1.5ms priming compensation in FFmpeg's native AAC encoder/decoder;
    // POC 2 criterion requires `|peak - 2000.0| <= 2.0 ms` (`< 0.1` frame at 30fps) AND exact `+1500.0 ms` delta on move!
    assert!(
        (peak1_ms - 2000.0).abs() <= 2.0,
        "POC 2 FAIL: Initial SFX peak expected at 2000.0 ± 2.0 ms, got {peak1_ms:.3} ms"
    );

    // 3. Move the chart graphic `+1500 ms` later (`1500..3500` -> `3000..5000`) -> `"bar_land"` moves to `3500.0 ms`!
    tools::execute_with_context(
        &mut doc,
        3,
        "patch_clip_animation",
        &json!({
            "animationId": anim_id,
            "patch": {
                "startMs": 3000,
                "endMs": 5000
            }
        }),
        &ctx,
    )
    .expect("move chart graphic +1.5s");

    let out_mp4_2 = tmp.path().join("poc2_moved.mp4");
    let res2 = run_movie_export(
        &doc,
        4,
        &tools,
        &MovieExportRequest {
            path: out_mp4_2.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export moved POC 2 MP4");
    assert!(matches!(res2, ExportRunOutcome::Completed { .. }));

    let peak2_ms = measure_exported_peak_time_ms(&tools.ffmpeg, &out_mp4_2);
    assert!(
        (peak2_ms - 3500.0).abs() <= 2.0,
        "POC 2 FAIL: Moved SFX peak expected at 3500.0 ± 2.0 ms, got {peak2_ms:.3} ms"
    );
    assert!(
        ((peak2_ms - peak1_ms) - 1500.0).abs() <= 1.0,
        "Delta after +1500ms graphic move should be 1500.0 ± 1.0 ms, got {:.3} ms",
        peak2_ms - peak1_ms
    );
}

#[test]
fn pre_zero_sting_clamp_advances_trim_in_so_hit_still_lands_at_300ms() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let vid_path = tmp.path().join("silent_3s.mp4");
    generate_silent_video(&tools.ffmpeg, &vid_path, 3.0);

    let probed = tools.probe(&vid_path, 0).unwrap();
    let mut doc = Document::empty(Project::with_canvas(
        "Pre-Zero Sting Clamp".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    let ctx = ToolContext {
        resources: Some(&res_dir),
        ..Default::default()
    };

    // Add a logo title starting at `300 ms` on the edited sequence clock
    let tt_out = tools::execute_with_context(
        &mut doc,
        1,
        "apply_text_template",
        &json!({
            "templateId": "clean_studio_title",
            "text": "UGLI LITE",
            "editedStartMs": 300,
            "editedEndMs": 1800
        }),
        &ctx,
    )
    .expect("add logo timed text at 300ms");
    let tt_id = tt_out.payload["timedText"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Long lead-in sting (`1400 ms` total, perceptual hit at `sync.at = 861.0 ms`):
    // `300 ms - 861 ms = -561 ms < 0` -> must clamp `start = 0 ms` and advance `trim_in` by `561 ms`!
    let sting_wav = tmp.path().join("long_sting_861.wav");
    write_calibrated_sync_sfx_wav(&sting_wav, 1400, 861.0);
    doc.project
        .audio_clips
        .push(ugli_core::model::audio_mix::AudioTrackClip {
            id: "prezero-sting".into(),
            library_id: None,
            asset_path: sting_wav.to_string_lossy().into_owned(),
            title: "Airy Long Sting".into(),
            kind: ugli_core::audio::library::AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: (1400 * FLICKS_PER_SECOND) / 1000,
            gain_db: 0.0,
            ducking_db: 0.0,
            fade_in_ms: 0,
            fade_out_ms: 0,
            loop_to_fit: false,
            muted: false,
            sync_point_flicks: ((861.0 * FLICKS_PER_SECOND as f64) / 1000.0).round() as i64,
            anchor: Some(
                ugli_core::model::audio_mix::AudioClipAnchor::VisualElement {
                    element_id: tt_id,
                    element_kind: ugli_core::model::audio_mix::VisualAnchorKind::TimedText,
                    event_key: None,
                    progress_01: 0.0,
                    offset_ms: 0,
                },
            ),
            ..Default::default()
        });

    let resolved =
        ugli_core::model::audio_mix::resolve_audio_clips_with_words(&doc.project, &doc.cuts, &[]);
    assert_eq!(resolved[0].resolved_start_flicks, 0);
    let expected_trim_in = ((561.0 * FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
    assert!(
        (resolved[0].effective_source_offset_flicks - expected_trim_in).abs() <= 10,
        "Expected pre-zero trim_in ~561ms ({expected_trim_in} flicks), got {}",
        resolved[0].effective_source_offset_flicks
    );

    let out_mp4 = tmp.path().join("prezero_sting_out.mp4");
    let export_res = run_movie_export(
        &doc,
        2,
        &tools,
        &MovieExportRequest {
            path: out_mp4.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: true,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("export pre-zero sting MP4");
    assert!(matches!(export_res, ExportRunOutcome::Completed { .. }));

    let peak_ms = measure_exported_peak_time_ms(&tools.ffmpeg, &out_mp4);
    assert!(
        (peak_ms - 300.0).abs() <= 2.0,
        "Pre-zero clamped sting peak MUST still hit at 300.0 ± 2.0 ms, got {peak_ms:.3} ms"
    );
}

#[test]
fn ripple_cut_speed_ramp_spoken_word_music_beat_orphan_autohide_undo_and_validation() {
    let tmp = TempDir::new();
    let (tools, res_dir) = resolve_media_tools();
    let vid_path = tmp.path().join("silent_8s.mp4");
    generate_silent_video(&tools.ffmpeg, &vid_path, 8.0);

    let probed = tools.probe(&vid_path, 0).unwrap();
    let sid = probed.source.id;
    let sid_str = sid.as_uuid().to_string();
    let mut doc = Document::empty(Project::with_canvas(
        "Mutations & Anchors".into(),
        "default".into(),
        ProjectCanvas::Vertical9x16,
    ));
    doc.project.add_source(probed.source).unwrap();
    doc.cuts = CutList::new(doc.project.sources()).unwrap();

    // Seed a spoken word at `4.000s..4.400s` on the source clock
    let word = Word::new(
        "Launch".into(),
        TimeRange::new(
            Time(4 * FLICKS_PER_SECOND),
            Time(4 * FLICKS_PER_SECOND + (400 * FLICKS_PER_SECOND) / 1000),
        )
        .unwrap(),
        sid,
        PieceAddress {
            source_order: 0,
            index: 0,
        },
    );
    let word_id_str = word.word_id().to_string();
    doc.words = vec![word];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, 1).unwrap()];

    let cache_dir = tmp.path().join("cache_mut");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..Default::default()
    };

    // 1. Add a title (`TimedText`), a `SpokenWord`-anchored SFX, a `VisualElement`-anchored SFX,
    //    an `82 BPM` music bed (`lofi_drift`), and a `MusicBeat`-anchored SFX (beat #4).
    let tt_res = tools::execute_with_context(
        &mut doc,
        1,
        "apply_text_template",
        &json!({
            "templateId": "clean_studio_title",
            "text": "CHAPTER 1",
            "editedStartMs": 2000,
            "editedEndMs": 3200
        }),
        &ctx,
    )
    .unwrap();
    let tt_id = tt_res.payload["timedText"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mus_res = tools::execute_with_context(
        &mut doc,
        2,
        "add_audio_clip",
        &json!({
            "id": "bed-main",
            "libraryId": "lofi_drift",
            "kind": "music"
        }),
        &ctx,
    )
    .unwrap();
    assert!(mus_res.mutated);

    tools::execute_with_context(
        &mut doc,
        3,
        "apply_project_edits",
        &json!({
            "expectedRevision": 3,
            "operations": [
                {
                    "op": "add_audio_clip",
                    "id": "sfx-word",
                    "libraryId": "sfx_whoosh",
                    "kind": "sfx",
                    "syncPointMs": 100.0,
                    "anchor": {
                        "kind": "spoken_word",
                        "wordId": word_id_str,
                        "snapEdge": "start_onset"
                    }
                },
                {
                    "op": "add_audio_clip",
                    "id": "sfx-title",
                    "libraryId": "sfx_whoosh",
                    "kind": "sfx",
                    "orphanPolicy": "auto_hide",
                    "anchor": {
                        "kind": "visual_element",
                        "elementId": tt_id,
                        "elementKind": "timed_text"
                    }
                },
                {
                    "op": "add_audio_clip",
                    "id": "sfx-beat4",
                    "libraryId": "sfx_whoosh",
                    "kind": "sfx",
                    "anchor": {
                        "kind": "music_beat",
                        "musicClipId": "bed-main",
                        "beatIndex": 4
                    }
                }
            ]
        }),
        &ctx,
    )
    .expect("add 3 anchored SFX clips");

    // Word at 4000ms minus 100ms syncPoint = 3900ms
    let list1 =
        tools::execute_with_context(&mut doc, 4, "list_audio_clips", &json!({}), &ctx).unwrap();
    let find_clip = |payload: &serde_json::Value, id: &str| -> serde_json::Value {
        payload["audioClips"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"].as_str() == Some(id))
            .cloned()
            .unwrap()
    };
    assert!(
        (find_clip(&list1.payload, "sfx-word")["resolvedStartMs"]
            .as_f64()
            .unwrap()
            - 3900.0)
            .abs()
            < 0.5
    );

    // 2. Ripple cut `0..1000ms` AND apply `2.0x` speed on `1000..3000ms` (2000ms compressed to 1000ms):
    //    Source `4000ms` becomes: `0` (0..1000 cut) + `1000ms` (1000..3000 @ 2x) + `1000ms` (3000..4000 @ 1x) = `2000ms`!
    //    Minus `100ms` `syncPointMs` -> `sfx-word` MUST land at `1900.0 ms`!
    tools::execute_with_context(
        &mut doc,
        4,
        "apply_project_edits",
        &json!({
            "expectedRevision": 4,
            "operations": [
                {
                    "op": "cut_by_time",
                    "sourceId": sid_str,
                    "startMs": 0.0,
                    "endMs": 1000.0,
                    "reason": "pause",
                    "approve": true
                },
                {
                    "op": "set_clip_speed",
                    "sourceId": sid_str,
                    "startMs": 1000,
                    "endMs": 3000,
                    "rate": 2.0
                }
            ]
        }),
        &ctx,
    )
    .expect("ripple cut + 2x speed ramp");

    let list2 =
        tools::execute_with_context(&mut doc, 5, "list_audio_clips", &json!({}), &ctx).unwrap();
    let word_after_speed = find_clip(&list2.payload, "sfx-word")["resolvedStartMs"]
        .as_f64()
        .unwrap();
    assert!(
        (word_after_speed - 1900.0).abs() <= 1.0,
        "Expected SpokenWord SFX after 1s cut + 2x speed ramp to land at 1900.0ms, got {word_after_speed}"
    );

    // 3. Replace `82 BPM` `lofi_drift` with `118 BPM` `upbeat_creator` (>15% tempo jump) -> emits warning & re-resolves beat #4!
    let swap_music = tools::execute_with_context(
        &mut doc,
        5,
        "apply_project_edits",
        &json!({
            "expectedRevision": 5,
            "operations": [
                { "op": "delete_audio_clip", "id": "bed-main" },
                { "op": "add_audio_clip", "id": "bed-main", "libraryId": "upbeat_creator", "kind": "music" }
            ]
        }),
        &ctx,
    )
    .expect("swap music tempo");
    let warnings = swap_music.payload["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("Music tempo changed")),
        "Expected >15% tempo change warning, got {warnings:?}"
    );

    // 4. Delete the linked `TimedText` -> `sfx-title` becomes `suppressedOrphan == true` (`AutoHide`),
    //    and `undo` restores both the title and `suppressedOrphan == false`!
    tools::execute_with_context(
        &mut doc,
        6,
        "delete_timed_text",
        &json!({ "id": tt_id }),
        &ctx,
    )
    .expect("delete linked title");
    let list_orph =
        tools::execute_with_context(&mut doc, 7, "list_audio_clips", &json!({}), &ctx).unwrap();
    assert_eq!(
        find_clip(&list_orph.payload, "sfx-title")["suppressedOrphan"],
        true
    );
    assert!(
        !ugli_core::model::audio_mix::resolved_audio_clips_for_playback(&doc.project, &doc.cuts)
            .iter()
            .any(|c| c.id == "sfx-title"),
        "AutoHide orphan must be omitted from playback/export clips"
    );

    tools::execute_with_context(&mut doc, 7, "undo", &json!({}), &ctx).expect("undo delete title");
    let list_restored =
        tools::execute_with_context(&mut doc, 8, "list_audio_clips", &json!({}), &ctx).unwrap();
    assert_eq!(
        find_clip(&list_restored.payload, "sfx-title")["suppressedOrphan"],
        false
    );
    assert_eq!(
        find_clip(&list_restored.payload, "sfx-title")["anchorResolved"],
        true
    );

    // 5. Validation rollback: invalid `rate: 3.5` leaves Document unchanged
    let snap = doc.project.clone();
    assert!(
        tools::execute_with_context(
            &mut doc,
            8,
            "update_audio_clip",
            &json!({ "id": "sfx-word", "rate": 3.5 }),
            &ctx,
        )
        .is_err()
    );
    assert_eq!(doc.project, snap);

    // 6. Regression coverage for:
    //    - `ProjectRecord::from_project_cuts_and_words` preserving `SpokenWord` & `"c-"`-prefixed `CaptionCue` SFX
    //    - Word-anchored `TimedText` + `SlatePosition::Start` intro-slate offset
    //    - User-imported local WAV (`library_id: None`) `MusicBeat` anchor resolution
    let cue_sfx_id = "sfx-caption-cue";
    tools::execute_with_context(
        &mut doc,
        8,
        "add_audio_clip",
        &json!({
            "id": cue_sfx_id,
            "libraryId": "sfx_pop_soft",
            "kind": "sfx",
            "anchor": {
                "kind": "visual_element",
                "elementId": format!("c-{word_id_str}"),
                "elementKind": "caption_cue",
                "progress01": 0.0
            }
        }),
        &ctx,
    )
    .expect("add c-prefixed caption cue SFX");

    let record_with_words = ugli_core::api::dto::ProjectRecord::from_project_cuts_and_words(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    let dto_clips: Vec<ugli_core::model::audio_mix::AudioTrackClip> =
        serde_json::from_str(&record_with_words.audio_clips_json).unwrap();
    assert!(
        dto_clips.iter().any(|c| c.id == "sfx-word"),
        "ProjectRecord::from_project_cuts_and_words must preserve SpokenWord-anchored SFX"
    );
    assert!(
        dto_clips.iter().any(|c| c.id == cue_sfx_id),
        "ProjectRecord::from_project_cuts_and_words must resolve `c-<word_id>` CaptionCue SFX"
    );
    assert!(
        record_with_words.playback_effects_key.is_some(),
        "Project::playback_effects_key must include active audio_clips"
    );

    // Word-anchored TimedText + 1000 ms Start Slate -> VisualElement::TimedText includes intro slate offset!
    doc.project
        .slate_clips
        .push(ugli_core::model::slate::SlateClip {
            id: Uuid::now_v7().to_string(),
            position: ugli_core::model::slate::SlatePosition::Start,
            duration_ms: 1000,
            background_hex: "#111113".into(),
            gradient_end_hex: None,
            title: Some("Intro".into()),
            subtitle: None,
            accent_hex: "#FF5500".into(),
        });
    let word_tt = tools::execute_with_context(
        &mut doc,
        9,
        "apply_text_template",
        &json!({
            "templateId": "clean_studio_title",
            "text": "WORD LOCKED",
            "anchoredWordId": word_id_str
        }),
        &ctx,
    )
    .expect("add word-anchored timed text");
    let word_tt_id = word_tt.payload["timedText"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    tools::execute_with_context(
        &mut doc,
        10,
        "add_audio_clip",
        &json!({
            "id": "sfx-word-tt",
            "libraryId": "sfx_pop",
            "kind": "sfx",
            "anchor": {
                "kind": "visual_element",
                "elementId": word_tt_id,
                "elementKind": "timed_text"
            }
        }),
        &ctx,
    )
    .expect("anchor sfx to word-anchored timed text");
    let list_slate =
        tools::execute_with_context(&mut doc, 11, "list_audio_clips", &json!({}), &ctx).unwrap();
    let word_hit_ms = find_clip(&list_slate.payload, "sfx-word")["anchorHitMs"]
        .as_f64()
        .unwrap();
    let word_tt_hit_ms = find_clip(&list_slate.payload, "sfx-word-tt")["anchorHitMs"]
        .as_f64()
        .unwrap();
    assert!(
        word_tt_hit_ms >= 1000.0 && (word_tt_hit_ms - word_hit_ms).abs() <= 1.0,
        "Word-anchored TimedText SFX must include 1000ms intro slate and match SpokenWord anchorHitMs: tt={word_tt_hit_ms}, word={word_hit_ms}"
    );

    // Custom local WAV music bed (`library_id: None`) resolves `MusicBeat` via cached `rustfft` beat grid!
    let custom_music_wav = tmp.path().join("custom_120bpm_click.wav");
    {
        let sr = 48_000u32;
        let frames = (sr * 4) as usize;
        let mut pcm = vec![0i16; frames * 2];
        // Sharp kick/click every 0.500s (120 BPM)
        for beat in 0..8usize {
            let b_start = beat * (sr as usize / 2);
            for k in 0..960usize {
                if b_start + k < frames {
                    let env = (-(k as f64) / 180.0).exp();
                    let v = (0.8
                        * env
                        * (std::f64::consts::TAU * 110.0 * (k as f64 / sr as f64)).sin()
                        * f64::from(i16::MAX)) as i16;
                    pcm[(b_start + k) * 2] = v;
                    pcm[(b_start + k) * 2 + 1] = v;
                }
            }
        }
        let data_bytes = (pcm.len() * 2) as u32;
        let mut f = fs::File::create(&custom_music_wav).unwrap();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36u32 + data_bytes).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&sr.to_le_bytes()).unwrap();
        f.write_all(&(sr * 4).to_le_bytes()).unwrap();
        f.write_all(&4u16.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_bytes.to_le_bytes()).unwrap();
        for s in pcm {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
    }
    doc.project
        .audio_clips
        .push(ugli_core::model::audio_mix::AudioTrackClip {
            id: "custom-bed".into(),
            library_id: None,
            asset_path: custom_music_wav.to_string_lossy().into_owned(),
            title: "Custom 120 BPM".into(),
            kind: ugli_core::audio::library::AudioClipKind::Music,
            start_flicks: FLICKS_PER_SECOND / 2, // starts at 500ms, anchored to SourceTime 1200ms below!
            end_flicks: 4 * FLICKS_PER_SECOND,
            anchor: Some(ugli_core::model::audio_mix::AudioClipAnchor::Seam {
                seam_index: 0,
                offset_ms: 0,
            }),
            ..Default::default()
        });
    doc.project
        .audio_clips
        .push(ugli_core::model::audio_mix::AudioTrackClip {
            id: "sfx-on-custom-beat".into(),
            library_id: None,
            asset_path: custom_music_wav.to_string_lossy().into_owned(),
            title: "Custom Beat Hit".into(),
            kind: ugli_core::audio::library::AudioClipKind::Sfx,
            start_flicks: 0,
            end_flicks: FLICKS_PER_SECOND / 4,
            anchor: Some(ugli_core::model::audio_mix::AudioClipAnchor::MusicBeat {
                music_clip_id: Some("custom-bed".into()),
                beat_index: 1,
                downbeats_only: false,
                offset_ms: 0,
            }),
            ..Default::default()
        });
    let resolved_custom = ugli_core::model::audio_mix::resolve_audio_clips_with_words(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    let custom_bed_res = resolved_custom
        .iter()
        .find(|r| r.clip.id == "custom-bed")
        .unwrap();
    let custom_sfx_res = resolved_custom
        .iter()
        .find(|r| r.clip.id == "sfx-on-custom-beat")
        .unwrap();
    assert!(
        custom_sfx_res.anchor_resolved && !custom_sfx_res.suppressed_orphan,
        "MusicBeat anchor on user-imported local WAV must resolve via cached rustfft beat grid"
    );
    assert!(
        custom_sfx_res.resolved_start_ms > custom_bed_res.resolved_start_ms,
        "MusicBeat SFX must offset from anchored music bed's resolved start ({} > {})",
        custom_sfx_res.resolved_start_ms,
        custom_bed_res.resolved_start_ms
    );
}
