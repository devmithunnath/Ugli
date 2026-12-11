#[path = "common/encoding.rs"]
mod encoding;

use chrono::Utc;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use ugli_core::{
    model::{
        SourceId,
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        project::Project,
        source::{Fingerprint, Source},
        timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-perc-visual-{}", Uuid::now_v7()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ms(ms: i64) -> Time {
    Time(ms * (FLICKS_PER_SECOND / 1000))
}

fn fixture_doc(media_path: PathBuf, duration_ms: i64) -> (Document, SourceId) {
    let mut project = Project::new("Visual Perception Test".into(), "default".into());
    let source_id = SourceId::new();
    let duration = ms(duration_ms);
    let source = Source {
        id: source_id,
        order: 0,
        path: media_path,
        file_fingerprint: Fingerprint {
            size_bytes: 8192,
            modified_at: Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 640,
        height: 360,
        display_width: 640,
        display_height: 360,
        rotation_degrees: 0,
        mirrored: true,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        orientation_warning: None,
        framing: Default::default(),
        has_audio: true,
        creation_time: None,
        variable_frame_rate: false,
    };
    project.add_source(source).unwrap();
    project.timed_texts.push(TimedText {
        id: Uuid::now_v7().to_string(),
        source_id: source_id.as_uuid().to_string(),
        instance_id: None,
        start_flicks: ms(2000).0,
        end_flicks: ms(6000).0,
        text: "Key Demo Step".into(),
        x: 0.5,
        y: 0.15,
        width: 0.6,
        style: TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 42.0,
            foreground_rgb: 0xFFFFFF,
            alignment: TextAlignment::Center,
            background_opacity: 0.6,
            ..TimedTextStyle::default()
        },
        label: None,
        behind_subject: false,
        ..TimedText::default()
    });
    let mut doc = Document::empty(project);
    // Cut [1000ms..3000ms] (2000ms removed): edited 1500ms maps to source 3500ms.
    let cut = Cut::new(
        source_id,
        TimeRange::new(ms(1000), ms(3000)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();
    (doc, source_id)
}

#[test]
fn storyboard_frame_and_preview_plans_map_edited_and_source_clocks_across_cuts() {
    let (mut doc, _source_id) =
        fixture_doc(std::env::temp_dir().join("unused-plan-only.mp4"), 100_000);

    // 4×4 storyboard over 16s window (1s/tile) starting at edited 0ms.
    let sb = tools::execute_on_document(
        &mut doc,
        4,
        "get_storyboard",
        &json!({
            "clock": "edited",
            "startMs": 0,
            "durationMs": 16000,
            "cols": 4,
            "rows": 4,
            "render": false
        }),
    )
    .unwrap();
    assert_eq!(sb.payload["intervalPerTileMs"], 1000.0);
    let tiles = sb.payload["tiles"].as_array().unwrap();
    assert_eq!(tiles.len(), 16);
    // Tile 0 center at edited 500ms -> source 500ms (before the [1000..3000] cut).
    assert_eq!(tiles[0]["editedTimeMs"], 500.0);
    assert_eq!(tiles[0]["sourceTimeMs"], 500.0);
    // Tile 1 center at edited 1500ms -> skips removed [1000..3000] -> source 3500ms!
    assert_eq!(tiles[1]["editedTimeMs"], 1500.0);
    assert_eq!(tiles[1]["sourceTimeMs"], 3500.0);

    // Zoom-in 4s window -> 250ms/tile.
    let zoomed = tools::execute_on_document(
        &mut doc,
        4,
        "get_storyboard",
        &json!({
            "startMs": 0,
            "durationMs": 4000,
            "render": false
        }),
    )
    .unwrap();
    assert_eq!(zoomed.payload["intervalPerTileMs"], 250.0);

    // Single frame at edited 1500ms -> source 3500ms, sees mirrored=true and active timed text!
    let frame = tools::execute_on_document(
        &mut doc,
        4,
        "get_clip_frame",
        &json!({
            "timeMs": 1500,
            "clock": "edited",
            "render": false
        }),
    )
    .unwrap();
    assert_eq!(frame.payload["sourceTimeMs"], 3500.0);
    assert_eq!(frame.payload["mirrored"], true);
    assert_eq!(
        frame.payload["activeTimedTexts"][0]["text"],
        "Key Demo Step"
    );

    // 4s preview starting at edited 0ms crosses the cut seam at 1000ms into 2 kept segments.
    let preview = tools::execute_on_document(
        &mut doc,
        4,
        "get_clip_preview",
        &json!({
            "startMs": 0,
            "durationMs": 4000,
            "clock": "edited",
            "render": false
        }),
    )
    .unwrap();
    assert_eq!(preview.payload["cutSeamsMs"], json!([1000.0]));
    let segs = preview.payload["segments"].as_array().unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0]["sourceStartMs"], 0.0);
    assert_eq!(segs[0]["sourceEndMs"], 1000.0);
    assert_eq!(segs[1]["sourceStartMs"], 3000.0);
    assert_eq!(segs[1]["sourceEndMs"], 6000.0);

    // Out-of-bounds preview duration (< 2000ms or > 8000ms) is rejected.
    let bad = tools::execute_on_document(
        &mut doc,
        4,
        "get_clip_preview",
        &json!({ "startMs": 0, "durationMs": 1000, "render": false }),
    )
    .unwrap_err();
    assert_eq!(bad.code, "invalid_arguments");
}

#[test]
fn ffmpeg_end_to_end_renders_frame_storyboard_and_seam_preview_when_available() {
    let res_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources");
    let ffmpeg = ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg;
    let dir = TempDir::new();
    let video_path = dir.path().join("synthetic.mp4");

    // Generate a tiny 6-second 320x180 test video with a 440Hz sine tone.
    let generated = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=6:size=320x180:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "1000k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&video_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "synthetic mp4 gen failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );

    let (mut doc, _sid) = fixture_doc(video_path, 6_000);
    let cache_dir = dir.path().join("caches");
    fs::create_dir_all(&cache_dir).unwrap();
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..ToolContext::default()
    };

    // 1. Real single JPEG frame + base64.
    let frame = tools::execute_with_context(
        &mut doc,
        1,
        "get_clip_frame",
        &json!({ "clock":"source", "timeMs": 1500, "maxWidth": 320 }),
        &ctx,
    )
    .unwrap();
    let frame_path = PathBuf::from(frame.payload["path"].as_str().unwrap());
    assert!(frame_path.is_file());
    assert!(frame.payload["base64"].as_str().unwrap().len() > 200);

    let saved = dir.path().join("visual.ugli");
    ugli_core::project::save(&saved, &doc).unwrap();
    let call = |name, mut args: serde_json::Value| {
        args["project"] = json!(saved);
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_ugli-mcp"))
            .env("UGLI_FFMPEG_PATH", &ffmpeg)
            .env(
                "UGLI_FFPROBE_PATH",
                ugli_core::media::locate::MediaTools::locate(&res_dir, None)
                    .unwrap()
                    .ffprobe,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let reply = child.wait_with_output().unwrap();
        assert!(reply.status.success());
        let mut envelope: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_ne!(
            envelope["result"]["isError"], true,
            "{}",
            envelope["result"]["content"][0]["text"]
        );
        envelope["result"].take()
    };
    let content = call(
        "get_clip_frame",
        json!({"clock":"source","timeMs":1500,"maxWidth":320}),
    );
    assert_eq!(content["content"][1]["type"], "image");
    assert_eq!(content["content"][1]["mimeType"], "image/jpeg");
    assert!(
        content["content"][1]["data"]
            .as_str()
            .unwrap()
            .starts_with("/9j/")
    );
    let info: serde_json::Value =
        serde_json::from_str(content["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["sourceTimeMs"], 1500.0);
    assert!(info.get("base64").is_none());
    let metadata = call(
        "get_clip_frame",
        json!({"clock":"source","timeMs":1500,"includeBase64":false}),
    );
    assert_eq!(metadata["content"].as_array().unwrap().len(), 1);
    let audio = call(
        "get_clip_preview",
        json!({"clock":"source","startMs":0,"durationMs":2000,
        "includeVideoMp4":false,"includeAudioWav":true}),
    );
    assert_eq!(audio["content"][1]["type"], "audio");
    assert!(
        audio["content"][1]["data"]
            .as_str()
            .unwrap()
            .starts_with("UklGR")
    );
    // 2. Real 2×2 storyboard contact sheet JPEG.
    let sb = tools::execute_with_context(
        &mut doc,
        1,
        "get_storyboard",
        &json!({ "clock":"source", "startMs": 0, "durationMs": 4000, "cols": 2, "rows": 2, "tileWidth": 160 }),
        &ctx,
    )
    .unwrap();
    let sb_path = PathBuf::from(sb.payload["path"].as_str().unwrap());
    assert!(sb_path.is_file());
    assert!(sb.payload["base64"].as_str().unwrap().len() > 400);

    // 3. Source-clock MP4 and 16kHz WAV. Native integration exercises the edited writer.
    let prev = tools::execute_with_context(
        &mut doc,
        1,
        "get_clip_preview",
        &json!({ "clock":"source", "startMs": 0, "durationMs": 3000, "maxWidth": 320 }),
        &ctx,
    )
    .unwrap();
    let mp4 = PathBuf::from(prev.payload["videoPath"].as_str().unwrap());
    let wav = PathBuf::from(prev.payload["audioWavPath"].as_str().unwrap());
    assert!(mp4.is_file() && fs::metadata(&mp4).unwrap().len() > 1000);
    assert!(wav.is_file() && fs::metadata(&wav).unwrap().len() > 1000);
}

#[test]
fn batch1_concurrent_edited_frames_tv_range_yuv_png_jpeg_and_xfade_eof_clamping() {
    use ugli_core::model::project::ProjectCanvas;

    // 1. Verify MCP schemas advertise only truthful formats: ["jpeg", "png"] (never "webp")
    for tool_name in ["get_storyboard", "get_clip_frame"] {
        let spec = tools::registry_specs()
            .into_iter()
            .find(|s| s.name == tool_name)
            .unwrap();
        let formats: Vec<&str> = spec.input_schema["properties"]["format"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            formats,
            vec!["jpeg", "png"],
            "unexpected format enum on {tool_name}"
        );
    }

    let res_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources");
    let ffmpeg = ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg;
    let bin_dir = ffmpeg.parent().unwrap().to_owned();
    let dir = TempDir::new();

    // Generate a 6s vertical 9:16 TV-range (limited color_range=tv) H.264 clip
    let video_path = dir.path().join("tv_range_9x16.mp4");
    let generated = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=6:size=360x640:rate=30",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6:sample_rate=48000",
            "-vf",
            "scale=in_range=full:out_range=tv,format=yuv420p",
            "-color_range",
            "tv",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "1200k",
            "-pix_fmt",
            "yuv420p",
            "-t",
            "6",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&video_path)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "TV-range 9:16 video gen failed: {}",
        String::from_utf8_lossy(&generated.stderr)
    );

    // Create a 9:16 project with an approved 1.0s cut (2.5s..3.5s -> two kept clips: 2.5s + 2.5s = 5.0s raw edited)
    // plus a 500ms xfade transition on seam 0 -> true post-xfade rendered duration = 4500ms!
    let (mut doc, sid) = fixture_doc(video_path.clone(), 6_000);
    doc.project.set_canvas(ProjectCanvas::Vertical9x16);
    tools::execute_on_document(
        &mut doc,
        0,
        "cut_by_time",
        &json!({ "sourceId": sid.as_uuid().to_string(), "startMs": 2500, "endMs": 3500, "reason": "pause", "approve": true }),
    )
    .unwrap();
    tools::execute_on_document(
        &mut doc,
        1,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "cross_dissolve", "durationMs": 500 }),
    )
    .unwrap();

    // Build a deterministic local movie-worker shim (emulating Mac worker) that renders a TV-range
    // 4.5s post-xfade sample mp4 to request.path and writes result.json atomically.
    let worker_script = dir.path().join("ugli-movie-worker");
    let script_body = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys
job_dir = sys.argv[2]
req = json.load(open(os.path.join(job_dir, "request.json")))
out_path = req["path"]
start_ms = float(req.get("sampleStartMs", 0.0))
end_ms = min(3050.0, float(req.get("sampleEndMs", 3050.0)))
dur_sec = max(0.25, (end_ms - start_ms) / 1000.0)
encoded = subprocess.run([
    {ffmpeg:?}, "-hide_banner", "-loglevel", "error", "-y",
    "-ss", f"{{max(0.0, start_ms / 1000.0):.3f}}",
    "-t", f"{{dur_sec:.3f}}",
    "-i", {src:?},
    "-vf", "scale=in_range=full:out_range=tv,format=yuv420p",
    "-color_range", "tv",
    "-c:v", {encoder:?}, "-b:v", "1000k", "-pix_fmt", "yuv420p", "-an",
    out_path
], capture_output=True, text=True)
receipt = {{"state": "completed", "path": out_path}} if encoded.returncode == 0 else {{"state":"failed","message":encoded.stderr}}
with open(os.path.join(job_dir, "result.tmp"), "w") as f:
    json.dump(receipt, f)
os.replace(os.path.join(job_dir,"result.tmp"), os.path.join(job_dir,"result.json"))
"#,
        encoder = encoding::fixture_encoder(),
        ffmpeg = ffmpeg.to_string_lossy(),
        src = video_path.to_string_lossy()
    );
    fs::write(&worker_script, script_body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&worker_script, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(windows)]
    let worker_script = {
        // The server deliberately restricts the helper's PATH. Resolve the test
        // interpreter before launching the server, just as we do for FFmpeg.
        let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join("python.exe"))
            .find(|path| path.is_absolute() && path.is_file())
            .expect("Python 3 must be on PATH for the Windows movie-worker fixture");
        let launcher = worker_script.with_extension("cmd");
        fs::write(
            &launcher,
            format!("@echo off\r\n\"{}\" \"%~dp0ugli-movie-worker\" --ugli-movie-job \"%~2\" 2>>\"%~dp0worker-errors.log\"\r\n",
                python.to_string_lossy().replace('%', "%%")),
        )
        .unwrap();
        launcher
    };

    let cache_dir = dir.path().join("caches");
    fs::create_dir_all(&cache_dir).unwrap();
    let saved_pkg = dir.path().join("batch1.ugli");
    ugli_core::project::save(&saved_pkg, &doc).unwrap();

    // Helper invoking ugli-mcp with UGLI_MOVIE_WORKER_PATH + UGLI_MEDIA_BIN_DIR (safe, no unsafe env mutation)
    let call_mcp = |name: &str, mut args: serde_json::Value| -> serde_json::Value {
        args["project"] = json!(saved_pkg);
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_ugli-mcp"))
            .env("UGLI_MEDIA_BIN_DIR", &bin_dir)
            .env("UGLI_MOVIE_WORKER_PATH", &worker_script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        writeln!(child.stdin.take().unwrap(), "{req}").unwrap();
        let reply = child.wait_with_output().unwrap();
        assert!(reply.status.success(), "ugli-mcp exited non-zero");
        let mut env: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_ne!(
            env["result"]["isError"], true,
            "MCP error on {name}: {}",
            env["result"]["content"][0]["text"]
        );
        env["result"].take()
    };

    // 2. Concurrent get_clip_frame(clock: "edited") calls on the same project revision (0 WriteFailed!)
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let pkg = saved_pkg.clone();
            let bin = bin_dir.clone();
            let worker = worker_script.clone();
            let fmt = if i % 2 == 0 { "jpeg" } else { "png" };
            let t_ms = if i == 3 { 3400.0 } else { 1200.0 }; // i==3 intentionally past post-xfade 3050ms EOF!
            std::thread::spawn(move || {
                use std::io::Write;
                let mut child = Command::new(env!("CARGO_BIN_EXE_ugli-mcp"))
                    .env("UGLI_MEDIA_BIN_DIR", &bin)
                    .env("UGLI_MOVIE_WORKER_PATH", &worker)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let req = json!({
                    "jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"get_clip_frame","arguments":{
                        "project": pkg, "clock":"edited", "timeMs": t_ms, "format": fmt, "maxWidth": 360
                    }}
                });
                writeln!(child.stdin.take().unwrap(), "{req}").unwrap();
                let reply = child.wait_with_output().unwrap();
                assert!(reply.status.success());
                let mut env: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
                assert_ne!(
                    env["result"]["isError"], true,
                    "concurrent get_clip_frame #{i} failed: {} ({})",
                    env["result"]["content"][0]["text"],
                    fs::read_to_string(worker.with_file_name("worker-errors.log")).unwrap_or_default()
                );
                let result = env["result"].take();
                let mime = result["content"][1]["mimeType"].as_str().unwrap().to_string();
                let b64 = result["content"][1]["data"].as_str().unwrap().to_string();
                let info: serde_json::Value =
                    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
                (fmt.to_string(), mime, b64, info)
            })
        })
        .collect();

    for (idx, h) in handles.into_iter().enumerate() {
        let (fmt, mime, b64, info) = h.join().unwrap();
        assert_eq!(info["renderedDurationMs"], 3050.0);
        if fmt == "jpeg" {
            assert_eq!(mime, "image/jpeg");
            assert!(b64.starts_with("/9j/"), "invalid JPEG header");
        } else {
            assert_eq!(mime, "image/png");
            assert!(b64.starts_with("iVBOR"), "invalid PNG header");
        }
        if idx == 3 {
            assert_eq!(info["clamped"], true);
            assert!(info["timeMs"].as_f64().unwrap() < 3050.0);
        }
    }

    // 3. get_storyboard(clock: "edited") targeting the final 1.5s of the transition-shortened timeline
    //    in both jpeg and png formats!
    for fmt in ["jpeg", "png"] {
        let sb = call_mcp(
            "get_storyboard",
            json!({
                "clock": "edited",
                "startMs": 1800,
                "durationMs": 1500,
                "cols": 2,
                "rows": 2,
                "tileWidth": 160,
                "format": fmt
            }),
        );
        assert_eq!(sb["content"][1]["type"], "image");
        let expected_mime = if fmt == "png" {
            "image/png"
        } else {
            "image/jpeg"
        };
        assert_eq!(sb["content"][1]["mimeType"], expected_mime);
        let b64 = sb["content"][1]["data"].as_str().unwrap();
        if fmt == "png" {
            assert!(b64.starts_with("iVBOR"));
        } else {
            assert!(b64.starts_with("/9j/"));
        }
        let info: serde_json::Value =
            serde_json::from_str(sb["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(info["renderedDurationMs"], 3050.0);
        assert_eq!(info["tiles"].as_array().unwrap().len(), 4);
    }

    // 4. Reject deprecated "webp" cleanly at validation time
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        ..ToolContext::default()
    };
    assert!(
        tools::execute_with_context(
            &mut doc,
            1,
            "get_storyboard",
            &json!({ "clock": "source", "format": "webp" }),
            &ctx,
        )
        .is_err()
    );
}
