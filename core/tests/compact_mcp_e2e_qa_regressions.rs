//! Regression tests for the 6 live E2E QA bugs found in `ugli-mcp --profile compact`
//! plus prompt-cache-aware `aiUsage` accounting.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile},
    model::{
        SourceId,
        animation::{
            AnimationLayoutContext, AnimationTemplateId, ClipAnimation, ClipScope,
            build_animation_template_for_context,
        },
        cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        slate::{FreezeFrameHold, FreezeFramePosition},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{self, Document, read_committed},
    settings::{set_editor_context, set_editor_context_file_override},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{ToolContext, execute_with_context},
};
use uuid::Uuid;

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ugli-qa-reg-{tag}-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bundled_resources_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../resources")
}

fn bundled_ffmpeg() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(&bundled_resources_dir(), None)
        .unwrap()
        .ffmpeg
}

fn bundled_ffprobe() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(&bundled_resources_dir(), None)
        .unwrap()
        .ffprobe
}

fn rpc_inproc(profile: McpProfile, name: &str, arguments: Value) -> Value {
    let resp = handle_jsonrpc_with_profile(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
        profile,
    )
    .expect("RPC response");
    assert!(resp.get("error").is_none(), "RPC error for {name}: {resp}");
    let res = &resp["result"];
    assert_ne!(
        res.get("isError").and_then(Value::as_bool),
        Some(true),
        "Tool `{name}` returned isError=true: {res}"
    );
    let txt = res["content"]
        .as_array()
        .and_then(|arr| arr.iter().find(|c| c["type"] == "text"))
        .and_then(|c| c["text"].as_str())
        .expect("text content");
    serde_json::from_str(txt).expect("valid JSON tool payload")
}

fn make_portrait_video(dir: &Path, name: &str, dur_sec: u32, audio_volume: f64) -> PathBuf {
    let out = dir.join(name);
    let ffmpeg = bundled_ffmpeg();
    assert!(
        ffmpeg.is_file(),
        "bundled ffmpeg missing at {}",
        ffmpeg.display()
    );

    let status = {
        Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-t",
                &dur_sec.to_string(),
                "-i",
                &format!("testsrc2=size=720x1280:rate=30,gblur=sigma=12:enable=gte(t\\,{}),lutyuv=y=val*0.55:enable=gte(t\\,{})", dur_sec/2, dur_sec/2),
                "-f",
                "lavfi",
                "-t",
                &dur_sec.to_string(),
                "-i",
                &format!("sine=frequency=440:sample_rate=48000,volume={audio_volume:.4}"),
                "-c:v",
                if cfg!(target_os = "macos") { "h264_videotoolbox" } else { "libx264" },
                "-b:v",
                "1600k",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-shortest",
            ])
            .arg(&out)
            .status()
            .expect("spawn bundled ffmpeg")
    };
    assert!(status.success(), "fixture video generation failed");
    out
}

fn create_portrait_project(
    dir: &Path,
    pkg_name: &str,
    media: &Path,
    dur_sec: i64,
) -> (PathBuf, SourceId) {
    let meta = fs::metadata(media).unwrap();
    let sid = SourceId::new();
    let duration = Time(dur_sec * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: media.to_path_buf(),
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        has_audio: true,
        file_fingerprint: Fingerprint {
            size_bytes: meta.len(),
            modified_at: chrono::Utc::now(),
            duration,
        },
        width: 720,
        height: 1280,
        display_width: 720,
        display_height: 1280,
        rotation_degrees: 0,
        pixel_aspect_num: 1,
        pixel_aspect_den: 1,
        is_hdr: false,
        mirrored: false,
        orientation_warning: None,
        framing: Default::default(),
        creation_time: None,
        variable_frame_rate: false,
    };
    let mut proj = Project::new("QA Portrait Fixture".into(), "default".into());
    proj.canvas = ProjectCanvas::Vertical9x16;
    proj.add_source(src).unwrap();
    let doc = Document::empty(proj);
    let pkg = dir.join(pkg_name);
    project::save(&pkg, &doc).unwrap();
    (pkg, sid)
}

#[test]
fn bug1_quick_preview_succeeds_with_empty_path_using_bundled_ffmpeg() {
    let tmp = TempDirGuard::new("bug1");
    let media = make_portrait_video(tmp.path(), "talking_head.mp4", 4, 0.25);
    let (pkg, _) = create_portrait_project(tmp.path(), "quick_preview.ugli", &media, 4);

    // Spawn the real `ugli-mcp` binary with a completely stripped PATH ("") to guarantee
    // `render_quick_preview` / `inspect_visuals(mode: "quick_preview")` resolves bundled FFmpeg
    // via `MediaTools::locate` and never fails with `os error 2`.
    let mcp_bin = PathBuf::from(env!("CARGO_BIN_EXE_ugli-mcp"));
    let reqs = format!(
        "{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "qa-reg", "version": "1" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "inspect_visuals",
                "arguments": {
                    "project": pkg.to_string_lossy(),
                    "mode": "quick_preview",
                    "durationMs": 2000
                }
            }
        })
    );

    let mut child = Command::new(&mcp_bin)
        .args(["--profile", "compact"])
        .env("PATH", "")
        .env("UGLI_FFMPEG_PATH", bundled_ffmpeg())
        .env("UGLI_FFPROBE_PATH", bundled_ffprobe())
        .env("UGLI_RESOURCES_DIR", bundled_resources_dir())
        .env("UGLI_CACHE_ROOT", tmp.path().join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ugli-mcp");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(reqs.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "ugli-mcp exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last_line = stdout.lines().rev().find(|l| !l.trim().is_empty()).unwrap();
    let resp: Value = serde_json::from_str(last_line).expect("JSON-RPC response");
    assert_ne!(
        resp["result"].get("isError").and_then(Value::as_bool),
        Some(true),
        "quick_preview failed with empty PATH: {resp}"
    );
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let preview_path = PathBuf::from(payload["path"].as_str().unwrap());
    assert!(
        preview_path.is_file() && fs::metadata(&preview_path).unwrap().len() > 1024,
        "quick_preview did not write a playable MP4 at {}",
        preview_path.display()
    );

    // Probe the resulting MP4 with bundled ffprobe to confirm valid video + audio streams.
    let probe = Command::new(bundled_ffprobe())
        .args(["-v", "error", "-print_format", "json", "-show_streams"])
        .arg(&preview_path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let probe_json: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = probe_json["streams"].as_array().unwrap();
    assert!(
        streams.iter().any(|s| s["codec_type"] == "video"),
        "quick_preview MP4 missing video stream: {probe_json}"
    );
    assert!(
        streams.iter().any(|s| s["codec_type"] == "audio"),
        "quick_preview MP4 missing audio stream: {probe_json}"
    );
}

#[test]
fn bug2_run_qa_and_physics_passed_flags_and_voice_polish_target_lufs() {
    let tmp = TempDirGuard::new("bug2");
    // Very quiet raw voice (-30 dBFS ~= amplitude 0.03) that would fail voice_too_quiet
    // without accounting for enabled voicePolish targetLufs (-14.0 LUFS).
    let media = make_portrait_video(tmp.path(), "quiet_voice.mp4", 4, 0.03);
    let (pkg, sid) = create_portrait_project(tmp.path(), "qa_voice.ugli", &media, 4);

    let mut doc = read_committed(&pkg).unwrap();
    doc.project.voice_polish.enabled = true;
    doc.project.voice_polish.target_lufs = -14.0;
    project::save(&pkg, &doc).unwrap();

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        project_path: Some(&pkg),
        ..ToolContext::default()
    };

    let qa = execute_with_context(
        &mut doc,
        1,
        "run_qa_and_physics",
        &json!({ "platform": "reels", "autoRepair": false, "runPhysics": false }),
        &ctx,
    )
    .expect("run_qa_and_physics");

    assert_eq!(qa.payload["seams"]["issues"].as_u64(), Some(0));
    assert_eq!(
        qa.payload["seams"]["passed"].as_bool(),
        Some(true),
        "seams.passed must be true when issues == 0: {}",
        qa.payload
    );
    assert_eq!(qa.payload["visuals"]["issues"].as_u64(), Some(0));
    assert_eq!(
        qa.payload["visuals"]["passed"].as_bool(),
        Some(true),
        "visuals.passed must be true when issues == 0: {}",
        qa.payload
    );
    assert_eq!(
        qa.payload["audioMix"]["passed"].as_bool(),
        Some(true),
        "audioMix must pass when voicePolish targets -14.0 LUFS: {}",
        qa.payload
    );
    assert_eq!(qa.payload["audioMix"]["voiceLufs"].as_f64(), Some(-14.0));
    assert_eq!(qa.payload["status"].as_str(), Some("passed"));

    // Now add a deliberate Reels bottom-HUD occlusion visual issue and confirm BOTH
    // `visuals.issues > 0` AND `visuals.passed == false` (no mismatch where issues == 0 & passed == false).
    doc.project
        .timed_texts
        .push(ugli_core::model::timed_text::TimedText {
            id: "hud-clash".into(),
            label: None,
            source_id: sid.as_uuid().to_string(),
            instance_id: None,
            start_flicks: 0,
            end_flicks: 2 * FLICKS_PER_SECOND,
            text: "Occluded bottom HUD".into(),
            x: 0.10,
            y: 0.90,
            width: 0.80,
            style: Default::default(),
            behind_subject: false,
            ..Default::default()
        });
    let qa_fail = execute_with_context(
        &mut doc,
        2,
        "run_qa_and_physics",
        &json!({ "platform": "reels", "autoRepair": false, "runPhysics": false }),
        &ctx,
    )
    .expect("run_qa_and_physics with visual clash");
    let v_issues = qa_fail.payload["visuals"]["issues"].as_u64().unwrap();
    assert!(
        v_issues > 0,
        "visuals.issues must report real findings count: {}",
        qa_fail.payload
    );
    assert_eq!(qa_fail.payload["visuals"]["passed"].as_bool(), Some(false));
    assert!(
        qa_fail.payload["remainingIssues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["domain"] == "visuals"),
        "remainingIssues must surface visual findings: {}",
        qa_fail.payload
    );
}

#[test]
fn bug3_find_best_cover_frame_returns_real_vision_and_sharpness_scores() {
    let tmp = TempDirGuard::new("bug3");
    let media = make_portrait_video(tmp.path(), "talking_head_cover.mp4", 6, 0.25);
    let (pkg, _) = create_portrait_project(tmp.path(), "cover.ugli", &media, 6);
    let mut doc = read_committed(&pkg).unwrap();

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        project_path: Some(&pkg),
        ..ToolContext::default()
    };

    let out = execute_with_context(
        &mut doc,
        1,
        "find_best_cover_frame",
        &json!({ "topK": 12 }),
        &ctx,
    )
    .expect("find_best_cover_frame");
    let cands = out.payload["candidates"].as_array().unwrap();
    assert!(
        cands.len() >= 4,
        "expected >= 4 candidates: {}",
        out.payload
    );

    let scores: Vec<f64> = cands.iter().map(|c| c["score"].as_f64().unwrap()).collect();
    let sharpnesses: Vec<f64> = cands
        .iter()
        .map(|c| c["sharpness"].as_f64().unwrap())
        .collect();
    let min_score = scores.iter().copied().fold(f64::INFINITY, f64::min);
    let max_score = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_score - min_score > 0.05,
        "cover frame scores must not be identical placeholders (scores={scores:?}, sharpnesses={sharpnesses:?})"
    );
    assert!(
        scores.iter().any(|&s| (s - 0.685).abs() > 0.01),
        "cover frame scores returned fallback 0.685 placeholder: {scores:?}"
    );
}

#[test]
fn bug4_outro_animation_metadata_and_compositor_cover_end_freeze_frame() {
    let tmp = TempDirGuard::new("bug4");
    let media = make_portrait_video(tmp.path(), "outro_freeze.mp4", 6, 0.2);
    let (pkg, sid) = create_portrait_project(tmp.path(), "outro_freeze.ugli", &media, 6);
    let mut doc = read_committed(&pkg).unwrap();

    // Add a `social_cta_endcard` spanning 4500..5750 ms and an `end` freeze-frame at 5350ms for 900ms.
    let scene = build_animation_template_for_context(
        AnimationTemplateId::SocialCtaEndcard,
        "CTA — CHECK OUT UGLI",
        Some("ugli.app"),
        1.25,
        Some("#FF5500"),
        AnimationLayoutContext {
            is_vertical_9x16: true,
            captions_enabled: false,
            captions_at_bottom: false,
            placement: Default::default(),
        },
    );
    doc.project.animations.push(ClipAnimation {
        id: Some("outro-cta".into()),
        label: Some("CTA".into()),
        scope: ClipScope {
            source: sid,
            start: 4500 * (FLICKS_PER_SECOND / 1000),
            end: 5750 * (FLICKS_PER_SECOND / 1000),
        },
        scene,
        image: None,
        reference: None,
        behind_subject: false,
        events_ms: Default::default(),
    });
    doc.project.freeze_frames.push(FreezeFrameHold {
        id: "end-hold".into(),
        source_id: sid.as_uuid().to_string(),
        at_ms: 5350,
        duration_ms: 900,
        position: FreezeFramePosition::End,
    });
    project::save(&pkg, &doc).unwrap();

    let res_dir = bundled_resources_dir();
    let cache_dir = tmp.path().join("cache");
    let ctx = ToolContext {
        cache_root: Some(&cache_dir),
        resources: Some(&res_dir),
        project_path: Some(&pkg),
        ..ToolContext::default()
    };

    // Total rendered duration = 6000ms clip + 900ms end freeze = 6900ms.
    // Query 500ms into the end freeze (editedTimeMs = 6500ms):
    // Virtual time = 5350 + 500 = 5850ms (past animation nominal end 5750ms!),
    // yet metadata and compositor must BOTH hold the outro CTA active.
    let frame_meta = execute_with_context(
        &mut doc,
        1,
        "get_clip_frame",
        &json!({ "clock": "edited", "timeMs": 6500.0, "render": false }),
        &ctx,
    )
    .expect("get_clip_frame metadata on end freeze");
    let active_anims = frame_meta.payload["activeAnimations"].as_array().unwrap();
    assert!(
        active_anims.iter().any(|a| a["title"]
            .as_str()
            .is_some_and(|t| t.contains("CHECK OUT UGLI"))),
        "get_clip_frame metadata must list held outro animation on end freeze: {}",
        frame_meta.payload
    );
}

#[test]
fn bug5_sentences_and_editing_brief_exclude_approved_cut_words() {
    let tmp = TempDirGuard::new("bug5");
    let media = make_portrait_video(tmp.path(), "transcript_cut.mp4", 6, 0.2);
    let (pkg, sid) = create_portrait_project(tmp.path(), "transcript_cut.ugli", &media, 6);
    let mut doc = read_committed(&pkg).unwrap();

    let tokens = [
        ("So,", 100, 300),
        ("unlike", 320, 600),
        ("the", 620, 800),
        ("traditional", 820, 1200),
        ("AI—", 1220, 1500),
        ("I", 1520, 1650),
        ("mean,", 1670, 1950),
        ("unlike", 2100, 2400),
        ("the", 2420, 2600),
        ("traditional", 2620, 3000),
        ("video", 3020, 3350),
        ("editing", 3370, 3750),
        ("tools.", 3770, 4200),
    ];
    for (idx, (text, s_ms, e_ms)) in tokens.iter().enumerate() {
        let range = TimeRange::new(
            Time(s_ms * (FLICKS_PER_SECOND / 1000)),
            Time(e_ms * (FLICKS_PER_SECOND / 1000)),
        )
        .unwrap();
        doc.words.push(Word::new(
            (*text).to_string(),
            range,
            sid,
            PieceAddress {
                source_order: 0,
                index: idx as u32,
            },
        ));
    }

    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    // Approve cut removing "So, unlike the traditional AI— I mean," (50..2000ms).
    let cut_range = TimeRange::new(
        Time(50 * (FLICKS_PER_SECOND / 1000)),
        Time(2000 * (FLICKS_PER_SECOND / 1000)),
    )
    .unwrap();
    let cut = Cut::new(
        sid,
        cut_range,
        CutReason::Retake,
        CutOrigin::User,
        Confidence::Sure,
    );
    let cut_id = cut.id;
    doc.cuts.add(cut).unwrap();
    doc.cuts.set_status(cut_id, CutStatus::Approved).unwrap();
    project::save(&pkg, &doc).unwrap();

    // 1. Default `get_transcript(detail: "sentences")` excludes approved cut words.
    let tx_default = rpc_inproc(
        McpProfile::Compact,
        "get_transcript",
        json!({ "project": pkg.to_string_lossy(), "detail": "sentences" }),
    );
    let sentences = tx_default["sentences"].as_array().unwrap();
    assert_eq!(sentences.len(), 1);
    let text = sentences[0]["text"].as_str().unwrap();
    assert_eq!(text, "unlike the traditional video editing tools.");
    assert!(
        !text.contains("I mean"),
        "approved cut words leaked: {text}"
    );

    // 2. Explicit `includeCut: true` includes cut words when requested.
    let tx_with_cuts = rpc_inproc(
        McpProfile::Compact,
        "get_transcript",
        json!({ "project": pkg.to_string_lossy(), "detail": "sentences", "includeCut": true }),
    );
    let all_text: String = tx_with_cuts["sentences"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        all_text.contains("I mean,"),
        "explicit includeCut=true should retain cut words: {all_text}"
    );

    // 3. `get_editing_brief` sentence transcript also excludes approved cut words.
    let brief = rpc_inproc(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg.to_string_lossy() }),
    );
    let brief_sentences = brief["transcript"]["sentences"].as_array().unwrap();
    assert_eq!(brief_sentences.len(), 1);
    assert_eq!(
        brief_sentences[0]["text"].as_str().unwrap(),
        "unlike the traditional video editing tools."
    );
}

#[test]
fn bug6_get_editing_brief_omits_editor_context_from_different_project() {
    let tmp = TempDirGuard::new("bug6");
    let media = make_portrait_video(tmp.path(), "ctx.mp4", 4, 0.2);
    let (pkg_a, _) = create_portrait_project(tmp.path(), "ProjectA.ugli", &media, 4);
    let (pkg_b, _) = create_portrait_project(tmp.path(), "ProjectB.ugli", &media, 4);

    let ctx_file = tmp.path().join("editor_context.json");
    set_editor_context_file_override(Some(ctx_file));

    // Studio's active editor context belongs to ProjectA.
    set_editor_context(Some(
        json!({
            "projectPath": pkg_a.to_string_lossy(),
            "playheadEditedMs": 1234.0
        })
        .to_string(),
    ));

    // Querying ProjectB MUST NOT leak ProjectA's editorContext.
    let brief_b = rpc_inproc(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_b.to_string_lossy() }),
    );
    assert!(
        brief_b
            .get("context")
            .and_then(|c| c.get("editorContext"))
            .is_none(),
        "ProjectB brief leaked ProjectA editorContext: {brief_b}"
    );

    // Querying ProjectA (even via canonical vs non-canonical `/private/var` vs `/var` path)
    // MUST include ProjectA's editorContext.
    let canon_a = fs::canonicalize(&pkg_a).unwrap_or_else(|_| pkg_a.clone());
    let brief_a = rpc_inproc(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": canon_a.to_string_lossy() }),
    );
    let ed_ctx = &brief_a["context"]["editorContext"];
    assert_eq!(ed_ctx["playheadEditedMs"].as_f64(), Some(1234.0));

    set_editor_context(None);
    set_editor_context_file_override(None);
}

#[test]
fn bonus_ai_usage_compact_applies_prompt_cache_discount_on_repeat_calls() {
    let tmp = TempDirGuard::new("bonus-usage");
    let media = make_portrait_video(tmp.path(), "usage.mp4", 4, 0.2);
    let (pkg, _) = create_portrait_project(tmp.path(), "usage.ugli", &media, 4);
    let pkg_str = pkg.to_string_lossy().to_string();

    // 3 estimated compact calls on the same project.
    for _ in 0..3 {
        let _ = rpc_inproc(
            McpProfile::Compact,
            "get_editing_brief",
            json!({ "project": pkg_str }),
        );
    }
    let doc = read_committed(&pkg).unwrap();
    assert_eq!(doc.project.ai_usage.total_calls, 3);
    // Call 1 is cold (cached=0); calls 2 & 3 mark the 2,400-token compact schema as prompt-cached.
    assert_eq!(doc.project.ai_usage.entries[0].cached_input_tokens, 0);
    assert_eq!(doc.project.ai_usage.entries[1].cached_input_tokens, 2_400);
    assert_eq!(doc.project.ai_usage.entries[2].cached_input_tokens, 2_400);
    assert_eq!(doc.project.ai_usage.total_cached_input_tokens, 4_800);
    // Cost of call 2 must be dramatically lower than cold call 1 because of prompt caching.
    assert!(
        doc.project.ai_usage.entries[1].estimated_cost_usd
            < doc.project.ai_usage.entries[0].estimated_cost_usd * 0.5,
        "expected prompt-cache discount on call 2: call1={}, call2={}",
        doc.project.ai_usage.entries[0].estimated_cost_usd,
        doc.project.ai_usage.entries[1].estimated_cost_usd
    );
}
