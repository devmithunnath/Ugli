//! Regression tests for `LITE-38` P0 production blockers:
//! - `#22`: Zoom + time-ranged VFX (`punch_zoom_blur`, `camera_shake`, `chromatic_aberration`) SAR `1:1`
//!   normalization across `540×960` and `1080×1920` exports + honest FFmpeg render error diagnostics.
//! - `#23`: Caption `Cue`/`WordView` `edit_start` & `edit_end` alignment with post-`xfade`
//!   `RenderedTimelineClock` across multi-transition timelines (`< 5 ms` drift vs old `180 ms × N` lag).
//! - `#24`: macOS Seatbelt (`sandbox-exec`) rule precedence for `$HOME`-subpath `GraphicsRuntime/v1` +
//!   jailed `cwd` (`uv_cwd`) + real `hyperframes v0.10.18` CLI/DOM rendering + inline `errorCode`/`errorMessage`.
//! - `#25` & `#35`: Cross-platform pure-Rust + bundled-FFmpeg `video_template` (`billboard`) preview
//!   renderer fallback when `ugli-reel-render` is absent + salient content-word keyword selection.

mod common;

use serde_json::{Value, json};
#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
#[cfg(target_os = "macos")]
use ugli_core::graphics::{
    EphemeralGraphicsJail, HyperFramesCliAdapter,
    adapter::{EngineStatus, GraphicsRendererAdapter},
    build_sandboxed_command,
};
use ugli_core::{
    captions,
    cutlist::kept::RenderedTimelineClock,
    export::runner::{ExportRunOutcome, MovieExportRequest, run_movie_export},
    media::locate::MediaTools,
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        vfx::{ClipVfxEffect, ClipVfxStack, VfxEffectKind},
        word::Word,
    },
    project::{self, Document},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

#[cfg(target_os = "macos")]
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn locate_host_ffmpeg_and_ffprobe() -> (PathBuf, PathBuf) {
    let tools =
        ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None).unwrap();
    (tools.ffmpeg, tools.ffprobe)
}

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&p).expect("create temp test dir");
        Self(p)
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn synth_test_video(ffmpeg: &Path, dest: &Path, duration_sec: u32, w: u32, h: u32) {
    let enc = if cfg!(target_os = "macos") {
        "h264_videotoolbox"
    } else {
        "libx264"
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=s={w}x{h}:r=30"),
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=220:sample_rate=48000",
        "-t",
        &duration_sec.to_string(),
        "-c:v",
        enc,
    ]);
    if enc == "h264_videotoolbox" {
        cmd.args(["-b:v", "2M"]);
    } else {
        cmd.args(["-preset", "ultrafast"]);
    }
    let status = cmd
        .args([
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-ar", "48000", "-ac", "2",
        ])
        .arg(dest)
        .status()
        .expect("run ffmpeg synth_test_video");
    assert!(status.success(), "ffmpeg failed synthesizing test clip");
}

fn make_source_from_file(path: &Path, duration_sec: i64, w: u32, h: u32) -> Source {
    let meta = fs::metadata(path).expect("source file metadata");
    let dur = Time(duration_sec * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order: 0,
        path: path.to_string_lossy().into_owned().into(),
        file_fingerprint: Fingerprint {
            size_bytes: meta.len(),
            modified_at: meta.modified().unwrap().into(),
            duration: dur,
        },
        duration: dur,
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
        framing: Default::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    }
}

#[test]
fn p0_22_zoom_plus_timeranged_vfx_and_transitions_export_cleanly_at_540p_and_1080p() {
    let (ffmpeg, ffprobe) = locate_host_ffmpeg_and_ffprobe();
    let tmp = TempDirGuard::new("ugli-lite38-p0-22");

    let clip_path = tmp.0.join("source.mp4");
    synth_test_video(&ffmpeg, &clip_path, 9, 1280, 720);

    let mut proj = Project::new("P0-22 VFX SAR Stress".into(), "natural".into());
    let src = make_source_from_file(&clip_path, 9, 1280, 720);
    let sid_str = src.id.as_uuid().to_string();
    proj.add_source(src).unwrap();
    proj.set_canvas(ProjectCanvas::Vertical9x16);

    // Add time-ranged `punch_zoom_blur`, `camera_shake`, and `chromatic_aberration`
    proj.clip_vfx_stacks.push(ClipVfxStack {
        id: "vfx1".into(),
        source_id: sid_str.clone(),
        instance_id: None,
        start_flicks: Some(150 * (FLICKS_PER_SECOND / 1000)),
        end_flicks: Some(750 * (FLICKS_PER_SECOND / 1000)),
        enabled: true,
        effects: vec![
            ClipVfxEffect {
                kind: VfxEffectKind::PunchZoomBlur,
                intensity: 0.65,
                enabled: true,
                key_color_hex: None,
                similarity: None,
                blend: None,
                keyframes: vec![],
            },
            ClipVfxEffect {
                kind: VfxEffectKind::ChromaticAberration,
                intensity: 0.45,
                enabled: true,
                key_color_hex: None,
                similarity: None,
                blend: None,
                keyframes: vec![],
            },
        ],
    });
    proj.clip_vfx_stacks.push(ClipVfxStack {
        id: "vfx2".into(),
        source_id: sid_str.clone(),
        instance_id: None,
        start_flicks: Some(3300 * (FLICKS_PER_SECOND / 1000)),
        end_flicks: Some(4100 * (FLICKS_PER_SECOND / 1000)),
        enabled: true,
        effects: vec![ClipVfxEffect {
            kind: VfxEffectKind::CameraShake,
            intensity: 0.55,
            enabled: true,
            key_color_hex: None,
            similarity: None,
            blend: None,
            keyframes: vec![],
        }],
    });

    let mut doc = Document::empty(proj);
    let ctx = ToolContext::default();
    tools::execute_with_context(
        &mut doc,
        0,
        "add_zoom",
        &json!({ "sourceId": sid_str, "startMs": 200, "endMs": 1500, "scale": 1.18, "focusX": 0.5, "focusY": 0.42 }),
        &ctx,
    )
    .unwrap();
    tools::execute_with_context(
        &mut doc,
        1,
        "add_zoom",
        &json!({ "sourceId": sid_str, "startMs": 3400, "endMs": 4800, "scale": 1.22, "focusX": 0.48, "focusY": 0.40 }),
        &ctx,
    )
    .unwrap();
    // Create 3 segments (segments 0 & 1 have VFX, segment 2 has NO VFX -> tests FFmpeg `concat` SAR `1:1` compatibility!)
    tools::execute_with_context(
        &mut doc,
        2,
        "cut_by_time",
        &json!({ "sourceId": sid_str, "startMs": 2600, "endMs": 3100 }),
        &ctx,
    )
    .unwrap();
    tools::execute_with_context(
        &mut doc,
        3,
        "cut_by_time",
        &json!({ "sourceId": sid_str, "startMs": 5600, "endMs": 6200 }),
        &ctx,
    )
    .unwrap();
    tools::execute_with_context(
        &mut doc,
        4,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "cross_dissolve", "durationMs": 180 }),
        &ctx,
    )
    .unwrap();

    let tools_bin = MediaTools {
        ffmpeg: ffmpeg.clone(),
        ffprobe: ffprobe.clone(),
    };
    let cancel = AtomicBool::new(false);

    for (preset, exp_w, exp_h) in [
        ("vertical540", 540u64, 960u64),
        ("vertical1080", 1080u64, 1920u64),
    ] {
        let out_mp4 = tmp.0.join(format!("export-{preset}.mp4"));
        let res = run_movie_export(
            &doc,
            3,
            &tools_bin,
            &MovieExportRequest {
                path: out_mp4.clone(),
                resolution: Some(preset.to_owned()),
                format: Some("mp4".to_owned()),
                captions: None,
                sample_start_ms: None,
                sample_end_ms: None,
                replace_existing: true,
            },
            &cancel,
            None,
            None,
        )
        .unwrap_or_else(|(e, detail)| panic!("Export at {preset} failed: {e} — {detail}"));

        match res {
            ExportRunOutcome::Completed { output_path, .. } => {
                assert!(output_path.is_file());
                let probe_out = Command::new(&ffprobe)
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "v:0",
                        "-show_entries",
                        "stream=width,height,sample_aspect_ratio",
                        "-of",
                        "json",
                    ])
                    .arg(&output_path)
                    .output()
                    .unwrap();
                assert!(probe_out.status.success());
                let v: Value = serde_json::from_slice(&probe_out.stdout).unwrap();
                assert_eq!(v["streams"][0]["width"].as_u64(), Some(exp_w));
                assert_eq!(v["streams"][0]["height"].as_u64(), Some(exp_h));
                let sar = v["streams"][0]["sample_aspect_ratio"]
                    .as_str()
                    .unwrap_or("1:1");
                assert!(
                    sar == "1:1" || sar == "N/A",
                    "Expected SAR 1:1 on {preset}, got {sar}"
                );
            }
            ExportRunOutcome::Cancelled => panic!("unexpected cancel"),
        }
    }
}

#[test]
fn p0_23_captions_align_with_post_xfade_rendered_timeline_across_five_180ms_transitions() {
    let mut proj = Project::new("P0-23 Caption xfade Sync".into(), "natural".into());
    let src = common::source(0, 20 * FLICKS_PER_SECOND);
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    proj.add_source(src).unwrap();
    proj.set_canvas(ProjectCanvas::Vertical9x16);

    let mut doc = Document::empty(proj);
    let ctx = ToolContext::default();
    let mut rev = 0u64;
    // 5 cuts of 1.0s each separating 6 kept segments:
    // Seg 0: [0.0..2.0], Cut 0: [2.0..3.0]
    // Seg 1: [3.0..5.0], Cut 1: [5.0..6.0]
    // Seg 2: [6.0..8.0], Cut 2: [8.0..9.0]
    // Seg 3: [9.0..11.0], Cut 3: [11.0..12.0]
    // Seg 4: [12.0..14.0], Cut 4: [14.0..15.0]
    // Seg 5: [15.0..20.0]
    for i in 0..5i64 {
        let cut_s_ms = (2 + i * 3) * 1000;
        let cut_e_ms = cut_s_ms + 1000;
        tools::execute_with_context(
            &mut doc,
            rev,
            "cut_by_time",
            &json!({ "sourceId": sid_str, "startMs": cut_s_ms, "endMs": cut_e_ms }),
            &ctx,
        )
        .unwrap();
        rev += 1;
    }

    // 5 transitions of 180 ms each across seams 0..5 -> 900 ms cumulative overlap on segment 5!
    for seam in 0..5u32 {
        tools::execute_with_context(
            &mut doc,
            rev,
            "set_transition",
            &json!({ "seamIndex": seam, "kind": "cross_dissolve", "durationMs": 180 }),
            &ctx,
        )
        .unwrap();
        rev += 1;
    }

    // Place one spoken word at +0.60s inside each of the 6 segments.
    let seg_starts_sec = [0.0, 3.0, 6.0, 9.0, 12.0, 15.0];
    for (idx, &s0) in seg_starts_sec.iter().enumerate() {
        let ws = ((s0 + 0.60) * FLICKS_PER_SECOND as f64).round() as i64;
        let we = ((s0 + 1.10) * FLICKS_PER_SECOND as f64).round() as i64;
        doc.words.push(Word::new(
            format!("Segment{idx}."),
            TimeRange::new(Time(ws), Time(we)).unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: idx as u32,
            },
        ));
    }

    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts).unwrap();
    let cues: Vec<_> = captions::cues(&doc)
        .into_iter()
        .filter(|c| !c.removed)
        .collect();
    assert_eq!(cues.len(), 6, "Expected 6 kept cues across 6 segments");

    for (idx, cue) in cues.iter().enumerate() {
        let w = &cue.words[0];
        let expected_ms = clock
            .source_to_rendered(
                sid,
                Time((w.start * FLICKS_PER_SECOND as f64).round() as i64),
            )
            .expect("word inside kept segment");
        let actual_word_ms = w.edit_start.expect("kept word edit_start") * 1000.0;
        let actual_cue_ms = cue.edit_start * 1000.0;

        // Pre-fix segment 5 would be at 10600 ms instead of 9700 ms (900 ms late!).
        if idx == 5 {
            assert!(
                (expected_ms - 9700.0).abs() < 5.0,
                "Expected post-xfade word 5 at ~9700 ms, got {expected_ms}"
            );
        }
        assert!(
            (actual_word_ms - expected_ms).abs() < 5.0,
            "Segment {idx} word.edit_start ({actual_word_ms:.1} ms) drifted from RenderedTimelineClock ({expected_ms:.1} ms)"
        );
        assert!(
            (actual_cue_ms - expected_ms).abs() < 5.0,
            "Segment {idx} cue.edit_start ({actual_cue_ms:.1} ms) drifted from RenderedTimelineClock ({expected_ms:.1} ms)"
        );
    }

    // Verify `verify_visual_composition` reports 0 `caption_audio_sync_drift` findings,
    // even when a wider 450 ms transition overlaps a seam-adjacent trailing word (`120 ms` before cut)
    // and Incoming word (`120 ms` after cut) that triggers non-overlap clamping on the outgoing cue!
    let mut seam_clamp_doc = doc.clone();
    seam_clamp_doc.words.push(Word::new(
        "tailword".into(),
        TimeRange::new(
            Time((1.72 * FLICKS_PER_SECOND as f64).round() as i64),
            Time((1.92 * FLICKS_PER_SECOND as f64).round() as i64),
        )
        .unwrap(),
        sid,
        PieceAddress {
            source_order: 0,
            index: 100,
        },
    ));
    seam_clamp_doc.words.push(Word::new(
        "leadword".into(),
        TimeRange::new(
            Time((3.12 * FLICKS_PER_SECOND as f64).round() as i64),
            Time((3.35 * FLICKS_PER_SECOND as f64).round() as i64),
        )
        .unwrap(),
        sid,
        PieceAddress {
            source_order: 0,
            index: 101,
        },
    ));
    seam_clamp_doc
        .words
        .sort_by_key(|w| (w.source_id, w.range.start()));
    for (idx, w) in seam_clamp_doc.words.iter_mut().enumerate() {
        w.piece.index = idx as u32;
    }
    let built = ugli_core::transcribe::sentences::build(
        seam_clamp_doc.project.sources(),
        &seam_clamp_doc.words,
        &[],
    )
    .unwrap();
    seam_clamp_doc.words = built.words;
    seam_clamp_doc.sentences = built.sentences;
    tools::execute_with_context(
        &mut seam_clamp_doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "cross_dissolve", "durationMs": 450 }),
        &ctx,
    )
    .unwrap();
    let qa = tools::execute_with_context(
        &mut seam_clamp_doc,
        rev + 1,
        "verify_visual_composition",
        &json!({ "platform": "all" }),
        &ctx,
    )
    .unwrap();
    let drift_findings: Vec<_> = qa.payload["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "caption_audio_sync_drift")
        .collect();
    assert!(
        drift_findings.is_empty(),
        "Expected 0 caption_audio_sync_drift findings even across 450 ms overlap clamp, got {drift_findings:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn p0_24_macos_seatbelt_allows_home_subpath_runtime_while_blocking_home_canary_and_renders_hf() {
    let (ffmpeg, ffprobe) = locate_host_ffmpeg_and_ffprobe();
    let home = dirs::home_dir().expect("host home dir");

    // 1. Place BOTH a secret canary AND a whitelisted runtime directory directly under `$HOME`!
    let uid = Uuid::now_v7().simple().to_string();
    let canary_path = home.join(format!(".ugli_lite38_canary_{uid}.tmp"));
    let home_rt_dir = home.join(format!(".ugli_lite38_rt_{uid}"));
    fs::write(&canary_path, b"TOP_SECRET_HOME_CANARY").unwrap();
    fs::create_dir_all(home_rt_dir.join("node_modules/hyperframes/bin")).unwrap();
    let probe_mjs = home_rt_dir.join("node_modules/hyperframes/bin/hyperframes.mjs");
    fs::write(&probe_mjs, b"export const VERSION = '0.10.18';\n").unwrap();

    struct Cleanup(PathBuf, PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_dir_all(&self.1);
        }
    }
    let _cleanup = Cleanup(canary_path.clone(), home_rt_dir.clone());

    let mut files = BTreeMap::new();
    files.insert("index.html".into(), "<body>ok</body>".into());
    let jail =
        EphemeralGraphicsJail::create_from_memory_files(None, &files, &BTreeMap::new(), None)
            .unwrap();

    // Verify `/bin/cat` inside `build_sandboxed_command` (with `home_rt_dir` whitelisted!):
    // - BLOCKS reading `$HOME/.ugli_lite38_canary_<uid>.tmp` (`EPERM`), AND
    // - ALLOWS reading `$HOME/.ugli_lite38_rt_<uid>/node_modules/hyperframes/bin/hyperframes.mjs`!
    let ro_roots = vec![home_rt_dir.clone()];
    let mut block_cmd = build_sandboxed_command(
        Path::new("/bin/cat"),
        &[canary_path.to_string_lossy().into_owned()],
        &jail,
        &ro_roots,
        &[],
        &[],
    );
    let block_out = block_cmd.output().unwrap();
    assert!(
        !block_out.status.success()
            && !String::from_utf8_lossy(&block_out.stdout).contains("TOP_SECRET_HOME_CANARY"),
        "Seatbelt must still block non-whitelisted $HOME canary files!"
    );

    let mut allow_cmd = build_sandboxed_command(
        Path::new("/bin/cat"),
        &[probe_mjs.to_string_lossy().into_owned()],
        &jail,
        &ro_roots,
        &[],
        &[],
    );
    let allow_out = allow_cmd.output().unwrap();
    assert!(
        allow_out.status.success()
            && String::from_utf8_lossy(&allow_out.stdout).contains("0.10.18"),
        "Seatbelt must allow reading whitelisted runtime pack under $HOME! stderr={}",
        String::from_utf8_lossy(&allow_out.stderr)
    );

    // 2. If the real managed `~/Library/Application Support/Ugli/GraphicsRuntime/v1` pack is installed on this Mac,
    //    verify `detect_availability()` reports `Installed` AND `manage_motion_graphics(create_from_template)`
    //    renders a real `hf.metric_counter_card` 540x960 alpha draft end-to-end!
    let real_rt = HyperFramesCliAdapter::default_managed_runtime_dir();
    if real_rt.join("bin/node").is_file() {
        let tools_bin = MediaTools {
            ffmpeg: ffmpeg.clone(),
            ffprobe: ffprobe.clone(),
        };
        let adapter = HyperFramesCliAdapter::new(tools_bin, None);
        let avail = adapter.detect_availability();
        assert!(
            matches!(avail, EngineStatus::Installed { .. }),
            "Expected Installed for real GraphicsRuntime/v1 under Seatbelt, got {avail:?}"
        );

        let tmp = TempDirGuard::new("ugli-lite38-real-hf");
        let pkg = tmp.0.join("hf-test.ugli");
        let proj = Project::new("HF Seatbelt Live".into(), "natural".into());
        let mut doc = Document::empty(proj);
        project::save(&pkg, &doc).unwrap();

        let resources = repo_root().join("resources");
        let ctx = ToolContext {
            resources: resources.is_dir().then_some(&resources),
            cache_root: Some(&tmp.0),
            project_path: Some(&pkg),
            ..Default::default()
        };
        let out = tools::execute_with_context(
            &mut doc,
            0,
            "manage_motion_graphics",
            &json!({
                "action": "create_from_template",
                "templateId": "hf.metric_counter_card",
                "durationMs": 800,
                "parameters": {
                    "eyebrow": "SEATBELT VERIFIED",
                    "toValue": 110
                },
                "autoRenderDraft": true
            }),
            &ctx,
        )
        .expect("create_from_template hf.metric_counter_card");

        assert_eq!(
            out.payload["renderStatus"].as_str(),
            Some("draft_ready"),
            "Expected real hf.metric_counter_card draft_ready under Seatbelt, got payload: {}",
            out.payload
        );
        assert_eq!(out.payload["previewFramesReady"].as_bool(), Some(true));
    }
}

#[test]
fn p0_25_and_35_billboard_preview_renders_without_swift_helper_and_picks_salient_keywords() {
    let (ffmpeg, ffprobe) = locate_host_ffmpeg_and_ffprobe();
    let tmp = TempDirGuard::new("ugli-lite38-p0-25");

    // Stage an isolated Resources/bin directory containing ONLY `ffmpeg` and `ffprobe`
    // (explicitly omitting `ugli-reel-render`!) to prove the pure-Rust cross-platform fallback works!
    let fake_res = tmp.0.join("Resources");
    let fake_bin = fake_res.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&ffmpeg, fake_bin.join("ffmpeg")).unwrap();
        std::os::unix::fs::symlink(&ffprobe, fake_bin.join("ffprobe")).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::copy(&ffmpeg, fake_bin.join("ffmpeg.exe")).unwrap();
        fs::copy(&ffprobe, fake_bin.join("ffprobe.exe")).unwrap();
    }
    assert!(!fake_bin.join("ugli-reel-render").exists());

    let clip_path = tmp.0.join("talking.mp4");
    synth_test_video(&ffmpeg, &clip_path, 5, 1280, 720);

    let pkg = tmp.0.join("billboard.ugli");
    let mut proj = Project::new("Billboard Fallback".into(), "natural".into());
    let src = make_source_from_file(&clip_path, 5, 1280, 720);
    let sid = src.id;
    proj.add_source(src).unwrap();
    proj.set_canvas(ProjectCanvas::Vertical9x16);

    let mut doc = Document::empty(proj);
    let tokens = [
        ("Move", 0.10, 0.30),
        ("a", 0.32, 0.40),
        ("little", 0.42, 0.65),
        ("toward", 0.67, 0.92),
        ("your", 0.94, 1.10),
        ("camera.", 1.12, 1.65),
        ("Try", 2.30, 2.50),
        ("another", 2.52, 2.78),
        ("window.", 2.82, 3.45),
    ];
    for (i, (text, s, e)) in tokens.into_iter().enumerate() {
        let range = TimeRange::new(
            Time((s * FLICKS_PER_SECOND as f64).round() as i64),
            Time((e * FLICKS_PER_SECOND as f64).round() as i64),
        )
        .unwrap();
        doc.words.push(Word::new(
            text.into(),
            range,
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&pkg, &doc).unwrap();

    let ctx = ToolContext {
        resources: Some(&fake_res),
        cache_root: Some(&tmp.0),
        project_path: Some(&pkg),
        ..Default::default()
    };

    let plan_out = tools::execute_with_context(
        &mut doc,
        0,
        "plan_video_template",
        &json!({ "templateId": "billboard" }),
        &ctx,
    )
    .expect("plan_video_template billboard");
    let plan_id = plan_out.payload["plan"]["planId"]
        .as_str()
        .expect("planId")
        .to_owned();
    let slots = plan_out.payload["plan"]["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 2);
    let kw0 = slots[0]["label"].as_str().unwrap_or("").to_uppercase();
    let kw1 = slots[1]["label"].as_str().unwrap_or("").to_uppercase();
    assert_eq!(
        kw0, "CAMERA",
        "Phrase 1 must pick CAMERA instead of weak stopwords, got {kw0}"
    );
    assert_eq!(
        kw1, "WINDOW",
        "Phrase 2 must pick WINDOW instead of ANOTHER, got {kw1}"
    );

    let preview_out = tools::execute_with_context(
        &mut doc,
        0,
        "render_template_preview",
        &json!({ "planId": plan_id }),
        &ctx,
    )
    .expect("render_template_preview must succeed via pure-Rust fallback without ugli-reel-render");

    let preview_path = PathBuf::from(
        preview_out.payload["previewPath"]
            .as_str()
            .or_else(|| preview_out.payload["path"].as_str())
            .expect("preview output path"),
    );
    assert!(
        preview_path.is_file(),
        "Preview MP4 missing at {}",
        preview_path.display()
    );

    let probe = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,width,height",
            "-of",
            "json",
        ])
        .arg(&preview_path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let pj: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = pj["streams"].as_array().unwrap();
    assert!(
        streams
            .iter()
            .any(|s| s["codec_type"] == "video" && s["width"] == 540 && s["height"] == 960)
    );
    assert!(streams.iter().any(|s| s["codec_type"] == "audio"));
}
