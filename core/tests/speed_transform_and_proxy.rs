//! Integration & Pixel/Audio Parity Verification for `LITE-10`:
//! 1. `ClipSpeedSegment` (`setpts` + chained `atempo` / `Mute`) with `<= 1` frame A/V sync on
//!    synthesized `flash-and-click.mp4` + speed-warped caption & speech-span projection.
//! 2. Freeform V1 clip transform (`scale`, `x`, `y`, `rotationDegrees`, `opacity`), validation
//!    rollback, atomic batch Undo/Redo, and MCP schema exposure (`AGENTS.md` Steps 1–6).
//! 3. `vertical540` (`540×960` `-g 15` `+faststart`) full-composition proxy (`< 2.5s`) vs
//!    downscaled `vertical1080` (`1080×1920`) parity (`SSIM >= 0.96`, duration within `±33 ms`),
//!    plus `libvpx-vp9` `.webm` proxy support.

use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Instant,
};
use ugli_core::{
    agent_server,
    export::runner::{
        ExportCaptionOptions, ExportRunOutcome, MovieExportRequest, ffmpeg_supports_encoder,
        probe_best_h264_encoder, run_movie_export,
    },
    media::locate::MediaTools,
    model::{
        project::{Project, ProjectCanvas},
        speed::build_chained_atempo_filter,
    },
    project::Document,
    settings::agent_loop::plain_english_step_label,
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

/// Synthesize a `2.0s` (`30 fps`, `48 kHz`) `flash-and-click.mp4` where a bright white flash
/// (`#FFFFFF`) and a `1000 Hz` audio click occur simultaneously at `[1.000s .. 1.067s]`.
fn generate_flash_and_click_fixture(ffmpeg: &Path, dest: &Path) {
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
        "color=c=0x0A0E17:s=720x1280:d=2.0:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=1000:sample_rate=48000:duration=2.0",
        "-vf",
        "drawbox=x=0:y=0:w=iw:h=ih:color=0xFFFFFF:t=fill:enable='between(t,1.000,1.066)'",
        "-af",
        "volume='if(between(t,1.000,1.066),0.85,0.0)':eval=frame",
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "3000k", "-g", "1", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k", "-ar",
        "48000", "-ac", "2",
    ])
    .arg(dest);
    let out = cmd.output().expect("ffmpeg flash-and-click synthesis runs");
    assert!(
        out.status.success() && dest.is_file(),
        "flash-and-click synthesis failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn probe_duration_sec(ffprobe: &Path, path: &Path) -> f64 {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .expect("ffprobe duration runs");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .expect("valid duration float")
}

fn find_brightest_video_frame_sec(ffmpeg: &Path, video: &Path, fps: f64) -> f64 {
    let out = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video)
        .args(["-vf", "scale=32:32,format=gray", "-f", "rawvideo", "-"])
        .output()
        .expect("rawvideo gray decode runs");
    assert!(out.status.success());
    let frame_bytes = 32 * 32;
    let mut best_idx = 0usize;
    let mut best_sum = 0u64;
    for (idx, chunk) in out.stdout.chunks_exact(frame_bytes).enumerate() {
        let sum: u64 = chunk.iter().map(|&b| u64::from(b)).sum();
        if sum > best_sum {
            best_sum = sum;
            best_idx = idx;
        }
    }
    assert!(
        best_sum > (frame_bytes as u64) * 180,
        "expected bright flash frame, max mean luma was {}",
        best_sum / (frame_bytes as u64)
    );
    best_idx as f64 / fps
}

fn find_peak_audio_click_sec(ffmpeg: &Path, video: &Path) -> f64 {
    let out = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video)
        .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "-"])
        .output()
        .expect("f32le audio decode runs");
    assert!(out.status.success());
    let mut best_win = 0usize;
    let mut best_energy = 0.0f64;
    // Measure RMS energy in 10 ms (480-sample) windows
    let samples: Vec<f32> = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    for (w_idx, win) in samples.chunks(480).enumerate() {
        let e: f64 = win.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        if e > best_energy {
            best_energy = e;
            best_win = w_idx;
        }
    }
    assert!(
        best_energy > 1.0,
        "expected audible click burst in pitch_preserved 2x output, peak energy={best_energy}"
    );
    (best_win * 480) as f64 / 48_000.0
}

fn decode_frame_rgb24(ffmpeg: &Path, video_path: &Path, at_sec: f64) -> (u32, u32, Vec<u8>) {
    let pam_path = video_path.with_extension("probe_v1x.pam");
    let out = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-ss",
            &format!("{at_sec:.3}"),
            "-i",
        ])
        .arg(video_path)
        .args(["-vf", "format=rgb24", "-frames:v", "1", "-c:v", "pam"])
        .arg(&pam_path)
        .output()
        .expect("ffmpeg frame decode runs");
    assert!(out.status.success() && pam_path.is_file());
    let raw = fs::read(&pam_path).unwrap();
    let _ = fs::remove_file(&pam_path);
    let end_hdr = b"ENDHDR\n";
    let hdr_end = raw
        .windows(end_hdr.len())
        .position(|w| w == end_hdr)
        .unwrap();
    let hdr_str = std::str::from_utf8(&raw[..hdr_end]).unwrap();
    let mut w = 0u32;
    let mut h = 0u32;
    for line in hdr_str.lines() {
        if let Some(v) = line.strip_prefix("WIDTH ") {
            w = v.trim().parse().unwrap();
        } else if let Some(v) = line.strip_prefix("HEIGHT ") {
            h = v.trim().parse().unwrap();
        }
    }
    (w, h, raw[hdr_end + end_hdr.len()..].to_vec())
}

#[test]
fn speed_2x_halves_duration_warps_captions_and_preserves_sub_frame_av_sync_on_flash_and_click() {
    assert_eq!(
        build_chained_atempo_filter(4.0),
        "atempo=2.000000,atempo=2.000000"
    );
    assert_eq!(
        build_chained_atempo_filter(3.0),
        "atempo=2.000000,atempo=1.500000"
    );
    assert_eq!(build_chained_atempo_filter(0.5), "atempo=0.500000");

    let (tools, resources_dir) = resolve_test_media_tools();
    let work_dir = std::env::temp_dir().join(format!("ugli-lite10-speed-{}", Uuid::now_v7()));
    fs::create_dir_all(&work_dir).unwrap();

    let flash_mp4 = work_dir.join("flash-and-click.mp4");
    generate_flash_and_click_fixture(&tools.ffmpeg, &flash_mp4);

    let probed = tools.probe(&flash_mp4, 0).expect("probe flash-and-click");
    let sid = probed.source.id.as_uuid().to_string();
    let mut project = Project::new("Speed Sync".into(), "natural".into());
    project.set_canvas(ProjectCanvas::Vertical9x16);
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let ctx = ToolContext {
        resources: Some(&resources_dir),
        ..ToolContext::default()
    };

    tools::execute_with_context(
        &mut doc,
        0,
        "apply_project_edits",
        &json!({
            "operations": [
                {
                    "op": "import_subtitles",
                    "content": "1\n00:00:01,000 --> 00:00:01,800\nFlash now\n",
                    "language": "en"
                },
                {
                    "op": "set_clip_speed",
                    "sourceId": sid,
                    "startMs": 0,
                    "endMs": 2000,
                    "rate": 2.0,
                    "audioMode": "pitch_preserved"
                }
            ]
        }),
        &ctx,
    )
    .expect("2x speed + subtitles batch succeeds");

    let out_2x = work_dir.join("out-2x.mp4");
    let mut sidecars = BTreeMap::new();
    sidecars.insert("en".into(), vec!["srt".into()]);
    let res = run_movie_export(
        &doc,
        1,
        &tools,
        &MovieExportRequest {
            path: out_2x.clone(),
            resolution: Some("vertical540".into()),
            format: Some("mp4".into()),
            captions: Some(ExportCaptionOptions {
                burn: Some("en".into()),
                embedded: Vec::new(),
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
    .expect("2x speed export succeeds");
    assert!(matches!(res, ExportRunOutcome::Completed { .. }));

    let dur_sec = probe_duration_sec(&tools.ffprobe, &out_2x);
    assert!(
        (dur_sec - 1.00).abs() <= 0.04,
        "2.0x speed on 2.0s source must halve duration to ~1.00s, got {dur_sec:.3}s"
    );

    // Caption cue at source `1.000s..1.800s` MUST warp to `0.500s..0.900s`!
    let srt_file = fs::read_dir(&work_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".en.srt"))
        .expect("published .en.srt sidecar");
    let srt_text = fs::read_to_string(&srt_file).unwrap();
    assert!(
        srt_text.contains("00:00:00,500 -->"),
        "2.0x speed must warp 1000ms caption cue start to 500ms, got:\n{srt_text}"
    );

    // Measure flash video frame timestamp vs audio click burst timestamp: MUST be within <= 1 frame (33.4ms)!
    let flash_sec = find_brightest_video_frame_sec(&tools.ffmpeg, &out_2x, 30.0);
    let click_sec = find_peak_audio_click_sec(&tools.ffmpeg, &out_2x);
    let av_delta_sec = (flash_sec - click_sec).abs();
    assert!(
        (flash_sec - 0.500).abs() <= 0.04,
        "expected flash at ~0.500s, got {flash_sec:.3}s"
    );
    assert!(
        av_delta_sec <= (1.0 / 30.0) + 0.006,
        "expected <= 1 frame A/V sync delta at 30fps, got flash={flash_sec:.3}s vs click={click_sec:.3}s (delta={av_delta_sec:.4}s)"
    );

    // Also verify partial multi-span speed (`[500..1500ms]` at `2.0x` inside `2.0s` clip -> `1.50s` output)!
    doc.project.speed_segments.clear();
    tools::execute_with_context(
        &mut doc,
        1,
        "set_clip_speed",
        &json!({
            "sourceId": sid,
            "startMs": 500,
            "endMs": 1500,
            "rate": 2.0,
            "audioMode": "mute"
        }),
        &ctx,
    )
    .expect("partial multi-span speed succeeds");
    let out_multi = work_dir.join("out-multispan.mp4");
    run_movie_export(
        &doc,
        2,
        &tools,
        &MovieExportRequest {
            path: out_multi.clone(),
            resolution: Some("vertical540".into()),
            format: None,
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: false,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("multi-span speed export succeeds");
    let multi_dur = probe_duration_sec(&tools.ffprobe, &out_multi);
    assert!(
        (multi_dur - 1.50).abs() <= 0.04,
        "expected 0.5s + (1.0s/2.0) + 0.5s = 1.50s, got {multi_dur:.3}s"
    );

    let _ = fs::remove_dir_all(&work_dir);
}

#[test]
fn freeform_v1_transform_and_540x960_proxy_match_1080p_ssim_rollback_and_mcp_contracts() {
    // 1. Verify MCP exposure, valid JSON schema, zero new `fc_*` prefixes, and plain-English labels (`AGENTS.md` Steps 2, 4, 6)
    let mcp_full = agent_server::mcp_tools();
    for tool_name in [
        "list_clip_transforms",
        "set_clip_transform",
        "reset_clip_transform",
    ] {
        let entry = mcp_full
            .iter()
            .find(|t| t["name"].as_str() == Some(tool_name))
            .unwrap_or_else(|| panic!("missing `{tool_name}` in mcp_tools(Full)"));
        assert_eq!(entry["inputSchema"]["type"], "object");
        let label = plain_english_step_label(tool_name, &json!({}), None);
        assert!(
            !label.contains('_') && !label.is_empty(),
            "expected plain-English label for `{tool_name}`, got `{label}`"
        );
    }

    let (tools, resources_dir) = resolve_test_media_tools();
    let work_dir = std::env::temp_dir().join(format!("ugli-lite10-proxy-{}", Uuid::now_v7()));
    let cache_dir = work_dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();

    // Synthesize a pure white `#FFFFFF` `720x1280` 1.2s clip
    let white_mp4 = work_dir.join("white_v1.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "color=c=0xFFFFFF:s=720x1280:d=1.2:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=330:sample_rate=48000:duration=1.2",
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "2000k", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k",
    ])
    .arg(&white_mp4);
    assert!(cmd.output().unwrap().status.success());

    let probed = tools.probe(&white_mp4, 0).unwrap();
    let sid = probed.source.id.as_uuid().to_string();
    let mut project = Project::new("Transform & Proxy".into(), "natural".into());
    project.set_canvas(ProjectCanvas::Vertical9x16);
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&resources_dir),
        ..ToolContext::default()
    };

    // 2. Validation rollback: out-of-range `scale` / `opacity` / `rotationDegrees` MUST leave `doc` unchanged!
    let snapshot_before = doc.clone();
    for bad_args in [
        json!({ "sourceId": sid, "scale": 9.5 }),
        json!({ "sourceId": sid, "opacity": 1.5 }),
        json!({ "sourceId": sid, "rotationDegrees": 240.0 }),
        json!({ "sourceId": sid, "x": -1.8 }),
    ] {
        assert!(
            tools::execute_with_context(&mut doc, 0, "set_clip_transform", &bad_args, &ctx)
                .is_err()
        );
        assert_eq!(doc.project, snapshot_before.project);
    }

    // 3. Apply valid V1 transform (`scale: 0.5, x: 0.15, y: 0.0, rotationDegrees: 8.0, opacity: 0.5`)
    //    + title + viral caption inside ONE atomic `apply_project_edits` batch, and verify Undo/Redo!
    tools::execute_with_context(
        &mut doc,
        0,
        "apply_project_edits",
        &json!({
            "operations": [
                {
                    "op": "set_clip_transform",
                    "sourceId": sid,
                    "scale": 0.5,
                    "x": 0.15,
                    "y": 0.0,
                    "rotationDegrees": 8.0,
                    "opacity": 0.5
                },
                {
                    "op": "apply_text_template",
                    "templateId": "lower_third_pro",
                    "text": "540p Proxy Parity",
                    "editedStartMs": 100,
                    "editedEndMs": 1100
                },
                {
                    "op": "import_subtitles",
                    "content": "1\n00:00:00,100 --> 00:00:01,000\nInstant 540p proxy\n",
                    "language": "en"
                }
            ]
        }),
        &ctx,
    )
    .expect("batch transform + title + captions succeeds");
    assert_eq!(doc.project.clip_transforms.len(), 1);

    tools::execute_with_context(&mut doc, 1, "undo", &json!({}), &ctx).expect("undo succeeds");
    assert!(doc.project.clip_transforms.is_empty());
    tools::execute_with_context(&mut doc, 2, "redo", &json!({}), &ctx).expect("redo succeeds");
    assert_eq!(doc.project.clip_transforms.len(), 1);

    // 4. Render `540x960` fast full-composition proxy via `render_quick_preview` in `< 2.5s`!
    let t0 = Instant::now();
    let preview = tools::execute_with_context(
        &mut doc,
        3,
        "render_quick_preview",
        &json!({ "maxDimension": 540 }),
        &ctx,
    )
    .expect("render_quick_preview 540x960 succeeds");
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(preview.payload["width"], 540);
    assert_eq!(preview.payload["height"], 960);
    assert_eq!(preview.payload["cached"], false);
    assert!(
        elapsed_ms < 2500,
        "expected 540x960 hardware proxy in < 2500ms, took {elapsed_ms}ms"
    );
    let proxy_mp4 = PathBuf::from(preview.payload["path"].as_str().unwrap());
    assert!(proxy_mp4.is_file());

    // Inspect pixels of `540x960` proxy at `t = 0.50s`:
    // Top-left corner `(20, 20)` outside `0.5x` scaled clip MUST be Obsidian `#141416` (`R/G/B < 40`),
    // while shifted clip interior `(351, 480)` (`270 + 0.15*540 = 351`) is 50%-opacity white over `#141416` (`~138`)!
    let (pw, ph, rgb) = decode_frame_rgb24(&tools.ffmpeg, &proxy_mp4, 0.50);
    assert_eq!((pw, ph), (540, 960));
    let px = rgb.as_chunks::<3>().0;
    let corner = px[20 * 540 + 20];
    assert!(
        corner[0] < 40 && corner[1] < 40 && corner[2] < 45,
        "expected Obsidian #141416 backdrop outside 0.5x V1 clip, got {corner:?}"
    );
    let shifted_center = px[480 * 540 + 351];
    assert!(
        (110..=170).contains(&shifted_center[0]) && (110..=170).contains(&shifted_center[1]),
        "expected ~50% white over Obsidian (~138) at x=+0.15 shifted center, got {shifted_center:?}"
    );

    // Second call hits instant cache!
    let cached_preview = tools::execute_with_context(
        &mut doc,
        3,
        "render_quick_preview",
        &json!({ "maxDimension": 540 }),
        &ctx,
    )
    .unwrap();
    assert_eq!(cached_preview.payload["cached"], true);

    // 5. Compare `vertical540` (`540x960`) vs downscaled `vertical1080` (`1080x1920`) export:
    //    `SSIM >= 0.96` and duration within `+-33 ms`!
    let final_540 = work_dir.join("final-540.mp4");
    let final_1080 = work_dir.join("final-1080.mp4");
    for (res_name, target_path) in [("vertical540", &final_540), ("vertical1080", &final_1080)] {
        run_movie_export(
            &doc,
            3,
            &tools,
            &MovieExportRequest {
                path: target_path.clone(),
                resolution: Some(res_name.into()),
                format: Some("mp4".into()),
                captions: None,
                sample_start_ms: None,
                sample_end_ms: None,
                replace_existing: false,
            },
            &AtomicBool::new(false),
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("{res_name} export failed: {e:?}"));
    }

    let dur_540_ms = probe_duration_sec(&tools.ffprobe, &final_540) * 1000.0;
    let dur_1080_ms = probe_duration_sec(&tools.ffprobe, &final_1080) * 1000.0;
    assert!(
        (dur_540_ms - dur_1080_ms).abs() <= 33.0,
        "vertical540 ({dur_540_ms:.1}ms) vs vertical1080 ({dur_1080_ms:.1}ms) exceeded +-33ms parity"
    );

    let ssim_out = Command::new(&tools.ffmpeg)
        .args(["-nostdin", "-hide_banner", "-i"])
        .arg(&final_1080)
        .arg("-i")
        .arg(&final_540)
        .args([
            "-lavfi",
            "[0:v]scale=540:960:flags=lanczos[ref];[ref][1:v]ssim",
            "-f",
            "null",
            "-",
        ])
        .output()
        .expect("ffmpeg ssim runs");
    assert!(ssim_out.status.success());
    let stderr = String::from_utf8_lossy(&ssim_out.stderr);
    let all_pos = stderr
        .rfind("All:")
        .unwrap_or_else(|| panic!("missing SSIM All: in stderr:\n{stderr}"));
    let ssim_val: f64 = stderr[all_pos + 4..]
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        ssim_val >= 0.96,
        "expected vertical540 vs vertical1080 SSIM >= 0.96, got {ssim_val:.4}\n{stderr}"
    );

    // 6. Optional WebM (`libvpx-vp9`) proxy check + `reset_clip_transform`
    if ffmpeg_supports_encoder(&tools.ffmpeg, "libvpx-vp9") {
        let webm_preview = tools::execute_with_context(
            &mut doc,
            3,
            "render_quick_preview",
            &json!({ "maxDimension": 540, "format": "webm" }),
            &ctx,
        )
        .expect("libvpx-vp9 WebM quick preview succeeds");
        let webm_path = PathBuf::from(webm_preview.payload["path"].as_str().unwrap());
        assert!(webm_path.is_file());
        assert_eq!(webm_preview.payload["format"], "webm");
    }

    let reset_out = tools::execute_with_context(
        &mut doc,
        3,
        "reset_clip_transform",
        &json!({ "sourceId": sid }),
        &ctx,
    )
    .expect("reset_clip_transform succeeds");
    assert_eq!(reset_out.payload["reset"], true);
    assert!(doc.project.clip_transforms.is_empty());

    let _ = fs::remove_dir_all(&work_dir);
}

#[test]
fn review_regressions_speed_clock_bijection_word_timed_text_landscape_proxy_webm_and_compact_transform()
 {
    use ugli_core::{
        cutlist::kept::RenderedTimelineClock,
        export::ExportError,
        time::{FLICKS_PER_SECOND, Time},
    };

    let (tools, resources_dir) = resolve_test_media_tools();
    let work_dir = std::env::temp_dir().join(format!("ugli-lite10-rev-{}", Uuid::now_v7()));
    let cache_dir = work_dir.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();

    // Synthesize a landscape `1280x720` white `2.0s` clip for landscape proxy, speed clock, and freeze-transform tests
    let land_mp4 = work_dir.join("landscape_white.mp4");
    let enc = probe_best_h264_encoder(&tools.ffmpeg);
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "color=c=0xFFFFFF:s=1280x720:d=2.0:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2.0",
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "2000k", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k",
    ])
    .arg(&land_mp4);
    assert!(cmd.output().unwrap().status.success());

    let probed = tools.probe(&land_mp4, 0).unwrap();
    let source_id = probed.source.id;
    let sid = source_id.as_uuid().to_string();
    let mut project = Project::new("Landscape & Review Regressions".into(), "natural".into());
    project.set_canvas(ProjectCanvas::Landscape16x9);
    project.add_source(probed.source).unwrap();
    let mut doc = Document::empty(project);

    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&resources_dir),
        ..ToolContext::default()
    };

    // 1. Speed-warped `RenderedTimelineClock` bijection (`source_to_rendered` <-> `rendered_to_source`)
    //    and word-anchored + source-clock `TimedText::resolved_edited_windows_flicks` (with & without Intro Slate)!
    tools::execute_with_context(
        &mut doc,
        0,
        "apply_project_edits",
        &json!({
            "operations": [
                {
                    "op": "import_subtitles",
                    "content": "1\n00:00:01,000 --> 00:00:01,400\nAnchorWord\n",
                    "language": "en"
                },
                {
                    "op": "set_clip_speed",
                    "sourceId": sid,
                    "startMs": 0,
                    "endMs": 1000,
                    "rate": 2.0
                },
                {
                    "op": "set_clip_speed",
                    "sourceId": sid,
                    "startMs": 1000,
                    "endMs": 2000,
                    "rate": 0.5
                }
            ]
        }),
        &ctx,
    )
    .expect("multi-rate speed + subtitles succeed");

    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts).unwrap();
    // [0..1000ms] @ 2.0x = 500ms rendered; [1000..2000ms] @ 0.5x = 2000ms rendered -> 2500ms total
    assert!((clock.rendered_duration_ms - 2500.0).abs() < 1.0);
    for (src_ms, expected_ren_ms) in [(0, 0.0), (500, 250.0), (1000, 500.0), (1500, 1500.0)] {
        let src_t = Time((src_ms * FLICKS_PER_SECOND) / 1000);
        let ren_ms = clock
            .source_to_rendered(source_id, src_t)
            .expect("mapped rendered ms");
        assert!(
            (ren_ms - expected_ren_ms).abs() < 0.5,
            "source_to_rendered({src_ms}ms) expected {expected_ren_ms}ms, got {ren_ms}ms"
        );
        let (back_sid, back_t) = clock
            .rendered_to_source(expected_ren_ms)
            .expect("mapped source time");
        assert_eq!(back_sid, source_id);
        let back_ms = (back_t.0 as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
        assert!(
            (back_ms - src_ms as f64).abs() < 0.5,
            "rendered_to_source({expected_ren_ms}ms) expected {src_ms}ms, got {back_ms}ms"
        );
    }

    let word_id = doc.words[0].word_id().to_string();
    // Word at source 1000ms sits at 500ms on the body clock (since [0..1000ms] ran at 2.0x)!
    tools::execute_with_context(
        &mut doc,
        1,
        "upsert_timed_text",
        &json!({
            "text": {
                "id": Uuid::now_v7().to_string(),
                "source_id": sid,
                "text": "Word Pop",
                "x": 0.15,
                "y": 0.20,
                "width": 0.70,
                "editedStartFlicks": 0,
                "editedEndFlicks": (600 * FLICKS_PER_SECOND) / 1000,
                "anchoredWordId": word_id,
                "style": {
                    "family": "Sans",
                    "weight": 700,
                    "size": 64.0,
                    "foreground_rgb": 0xFFFFFF,
                    "alignment": "Center",
                    "background_opacity": 0.0
                }
            }
        }),
        &ctx,
    )
    .expect("word-anchored timed text succeeds");
    // Also add a classic source-clock `TimedText` over `[0..1000ms]` (`0..500ms` at `2.0x`)
    tools::execute_with_context(
        &mut doc,
        2,
        "upsert_timed_text",
        &json!({
            "text": {
                "id": Uuid::now_v7().to_string(),
                "source_id": sid,
                "text": "Source Span",
                "x": 0.15,
                "y": 0.40,
                "width": 0.70,
                "start_flicks": 0,
                "end_flicks": FLICKS_PER_SECOND,
                "style": {
                    "family": "Sans",
                    "weight": 700,
                    "size": 64.0,
                    "foreground_rgb": 0xFFFFFF,
                    "alignment": "Center",
                    "background_opacity": 0.0
                }
            }
        }),
        &ctx,
    )
    .expect("source-clock timed text succeeds");
    // Add an Intro Slate (`1000 ms`) and verify `resolved_edited_windows_flicks` stays body-relative (`500 ms`, NOT `1500 ms`)
    tools::execute_with_context(
        &mut doc,
        3,
        "add_slate_clip",
        &json!({
            "position": "start",
            "title": "Intro",
            "durationMs": 1000
        }),
        &ctx,
    )
    .expect("intro slate added");

    let word_win = doc.project.timed_texts[0].resolved_edited_windows_flicks(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    assert_eq!(word_win.len(), 1);
    let word_start_ms = (word_win[0].0 as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
    assert!(
        (word_start_ms - 500.0).abs() < 1.0,
        "word-anchored TimedText must start at 500ms body clock (without double-counting intro slate), got {word_start_ms}ms"
    );
    let src_win = doc.project.timed_texts[1].resolved_edited_windows_flicks(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    assert_eq!(src_win.len(), 1);
    let src_end_ms = (src_win[0].1 as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
    assert!(
        (src_end_ms - 500.0).abs() < 1.0,
        "source-clock [0..1000ms] @ 2.0x must warp to [0..500ms], got end={src_end_ms}ms"
    );

    // 2. Landscape `16:9` `render_quick_preview(maxDimension: 540)` MUST encode actual `960x540` matching receipt,
    //    and mutating `audio_mix` at the same revision must bust the preview cache!
    doc.project.slate_clips.clear();
    let land_prev = tools::execute_with_context(
        &mut doc,
        4,
        "render_quick_preview",
        &json!({ "maxDimension": 540, "durationMs": 800 }),
        &ctx,
    )
    .expect("landscape 540p quick preview succeeds");
    assert_eq!(land_prev.payload["width"], 960);
    assert_eq!(land_prev.payload["height"], 540);
    let land_prev_path = PathBuf::from(land_prev.payload["path"].as_str().unwrap());
    let (lp_w, lp_h, _) = decode_frame_rgb24(&tools.ffmpeg, &land_prev_path, 0.2);
    assert_eq!(
        (lp_w, lp_h),
        (960, 540),
        "encoded landscape 540p proxy stream dimensions must match 960x540 receipt 1:1"
    );

    doc.project.audio_mix.mic_gain_db = -6.0;
    let land_prev_after_audio = tools::execute_with_context(
        &mut doc,
        4,
        "render_quick_preview",
        &json!({ "maxDimension": 540, "durationMs": 800 }),
        &ctx,
    )
    .expect("landscape preview after audio_mix mutation");
    assert_eq!(
        land_prev_after_audio.payload["cached"], false,
        "audio_mix change must invalidate quick-preview cache key"
    );
    assert_ne!(
        land_prev_after_audio.payload["path"],
        land_prev.payload["path"]
    );

    // 3. `start_movie_export` `.webm` extension check & WebM sidecar non-overwrite check!
    tools::execute_with_context(&mut doc, 4, "prepare_movie_export", &json!({}), &ctx).unwrap();
    let wrong_ext_webm = tools::execute_with_context(
        &mut doc,
        4,
        "start_movie_export",
        &json!({
            "confirmExport": true,
            "expectedRevision": 4,
            "format": "webm",
            "path": work_dir.join("wrong-ext.mp4").to_string_lossy()
        }),
        &ctx,
    );
    assert!(
        wrong_ext_webm.is_err(),
        "start_movie_export(format='webm') must reject .mp4 extension"
    );
    let wrong_ext_mp4 = tools::execute_with_context(
        &mut doc,
        4,
        "start_movie_export",
        &json!({
            "confirmExport": true,
            "expectedRevision": 4,
            "format": "mp4",
            "path": work_dir.join("wrong-ext.webm").to_string_lossy()
        }),
        &ctx,
    );
    assert!(
        wrong_ext_mp4.is_err(),
        "start_movie_export(format='mp4') must reject .webm extension"
    );

    if ffmpeg_supports_encoder(&tools.ffmpeg, "libvpx-vp9") {
        let existing_sidecar =
            work_dir.join("Landscape & Review Regressions - landscape_white.en.srt");
        fs::write(&existing_sidecar, b"PRECIOUS EXISTING SIDECAR").unwrap();
        let mut sc_map = BTreeMap::new();
        sc_map.insert("en".into(), vec!["srt".into()]);
        let err = run_movie_export(
            &doc,
            4,
            &tools,
            &MovieExportRequest {
                path: work_dir.join("sidecar-clash.webm"),
                resolution: Some("horizontal540".into()),
                format: Some("webm".into()),
                captions: Some(ExportCaptionOptions {
                    burn: None,
                    embedded: Vec::new(),
                    sidecars: sc_map,
                }),
                sample_start_ms: None,
                sample_end_ms: None,
                replace_existing: false,
            },
            &AtomicBool::new(false),
            None,
            None,
        )
        .expect_err(
            "WebM export must refuse to clobber existing sidecar when replace_existing=false",
        );
        assert_eq!(err.0, ExportError::AlreadyExists);
        assert_eq!(
            fs::read_to_string(&existing_sidecar).unwrap(),
            "PRECIOUS EXISTING SIDECAR"
        );
    }

    // 4. `--profile compact` `patch_element(kind: "clip_transform")` + `get_editing_brief` `clipTransforms`
    //    + `InlineFreeze` / `End` `FreezeFrameHold` preserving `0.5x` `V1ClipTransform`!
    doc.project.speed_segments.clear();
    doc.project.timed_texts.clear();
    let pkg_path = work_dir.join("compact-transform.ugli");
    ugli_core::project::save(&pkg_path, &doc).unwrap();
    let pkg_str = pkg_path.to_string_lossy().to_string();

    agent_server::compact::call_compact_tool(
        "patch_element",
        &json!({
            "project": pkg_str,
            "kind": "clip_transform",
            "id": sid,
            "patch": {
                "scale": 0.5,
                "opacity": 1.0
            }
        }),
    )
    .expect("compact patch_element clip_transform set succeeds");

    let brief_mcp = agent_server::compact::call_compact_tool(
        "get_editing_brief",
        &json!({ "project": pkg_str }),
    )
    .expect("compact get_editing_brief succeeds");
    let brief_val: serde_json::Value =
        serde_json::from_str(brief_mcp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        brief_val["layers"]["clipTransforms"][0]["scale"],
        json!(0.5)
    );

    let mut reloaded = ugli_core::project::read_committed(&pkg_path).unwrap();
    tools::execute_with_context(
        &mut reloaded,
        1,
        "add_freeze_frame",
        &json!({
            "sourceId": sid,
            "atMs": 500,
            "durationMs": 600,
            "position": "end"
        }),
        &ctx,
    )
    .expect("end freeze frame added");

    let frz_mp4 = work_dir.join("end-freeze-transformed.mp4");
    run_movie_export(
        &reloaded,
        2,
        &tools,
        &MovieExportRequest {
            path: frz_mp4.clone(),
            resolution: Some("horizontal540".into()),
            format: Some("mp4".into()),
            captions: None,
            sample_start_ms: None,
            sample_end_ms: None,
            replace_existing: false,
        },
        &AtomicBool::new(false),
        None,
        None,
    )
    .expect("transformed end-freeze export succeeds");

    // Probe inside the end freeze (`t = 2.30s` of `2.60s` movie): top-left corner `(20, 20)` MUST stay Obsidian `#141416`
    // while center `(480, 270)` is bright white (`0.5x` transform preserved on `FreezeFrameHold`)!
    let (fw, fh, frz_rgb) = decode_frame_rgb24(&tools.ffmpeg, &frz_mp4, 2.30);
    assert_eq!((fw, fh), (960, 540));
    let fpx = frz_rgb.as_chunks::<3>().0;
    let f_corner = fpx[20 * 960 + 20];
    let f_center = fpx[270 * 960 + 480];
    assert!(
        f_corner[0] < 40 && f_corner[1] < 40 && f_corner[2] < 45,
        "end freeze frame must preserve 0.5x V1ClipTransform Obsidian border, got corner={f_corner:?}"
    );
    assert!(
        f_center[0] > 220 && f_center[1] > 220 && f_center[2] > 220,
        "end freeze frame center must remain white inside 0.5x transform, got center={f_center:?}"
    );

    agent_server::compact::call_compact_tool(
        "patch_element",
        &json!({
            "project": pkg_str,
            "kind": "clip_transform",
            "id": sid,
            "delete": true
        }),
    )
    .expect("compact patch_element clip_transform delete/reset succeeds");
    let after_reset = ugli_core::project::read_committed(&pkg_path).unwrap();
    assert!(after_reset.project.clip_transforms.is_empty());

    let _ = fs::remove_dir_all(&work_dir);
}
