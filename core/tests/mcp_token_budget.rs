//! Batch T4: Local Token-Budget & A/B Quality Parity Test Suite
//!
//! Enforces strict local token budgets AND zero-regression A/B quality parity between
//! `--profile compact` and `--profile full`, plus live `ugli-mcp --profile compact`
//! binary handshake + `UGLI_MCP_STATS=1` telemetry verification.
#[path = "common/encoding.rs"]
mod encoding;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile},
    cutlist::kept::RenderedTimelineClock,
    model::{
        SourceId,
        audio_mix::resolve_audio_clips,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::{self, Document, read_committed},
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    transcribe::sentences,
};

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ugli-t4-budget-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg_bin() -> PathBuf {
    ugli_core::media::locate::MediaTools::locate(std::path::Path::new(""), None)
        .unwrap()
        .ffmpeg
}

fn generate_test_mp4(dir: &Path, duration_secs: i64) -> PathBuf {
    let mp4 = dir.join(format!("fixture_{duration_secs}s.mp4"));
    let status = Command::new(ffmpeg_bin())
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size=540x960:rate=30:duration={duration_secs}"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:sample_rate=48000:duration={duration_secs}"),
            "-af",
            "volume=0.45",
            "-c:v",
            &encoding::fixture_encoder(),
            "-b:v",
            "1800k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ])
        .arg(&mp4)
        .status()
        .expect("ffmpeg generate test mp4");
    assert!(status.success());
    mp4
}

fn create_fixture(
    dir: &Path,
    pkg_name: &str,
    mp4: &Path,
    secs: i64,
    word_count: usize,
) -> (PathBuf, String) {
    let pkg = dir.join(format!("{pkg_name}.ugli"));
    let mut p = Project::new(format!("Budget {pkg_name}"), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(secs * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: mp4.to_path_buf(),
        file_fingerprint: Fingerprint {
            size_bytes: std::fs::metadata(mp4).map(|m| m.len()).unwrap_or(200_000),
            modified_at: chrono::Utc::now(),
            duration,
        },
        duration,
        frame_rate: FrameRate::new(30, 1).unwrap(),
        width: 540,
        height: 960,
        display_width: 540,
        display_height: 960,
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
    let vocab = [
        "Ship",
        "fast",
        "clean",
        "native",
        "video",
        "edits",
        "inside",
        "Ugli.",
        "Um",
        "every",
        "layer",
        "stays",
        "editable",
        "and",
        "undoable.",
    ];
    let step_ms = ((secs * 1000) / (word_count.max(1) as i64)).max(250);
    let mut raw_words = Vec::with_capacity(word_count);
    for i in 0..word_count {
        let s = (i as i64) * step_ms + 100;
        let e = s + (step_ms * 7 / 10).max(120);
        raw_words.push(Word::new(
            vocab[i % vocab.len()].into(),
            TimeRange::new(
                Time(s * (FLICKS_PER_SECOND / 1000)),
                Time(e * (FLICKS_PER_SECOND / 1000)),
            )
            .unwrap(),
            sid,
            PieceAddress {
                source_order: 0,
                index: i as u32,
            },
        ));
    }
    let built = sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&pkg, &doc).unwrap();
    (pkg, sid.as_uuid().to_string())
}

fn call_measured(profile: McpProfile, name: &str, args: Value, io_bytes: &mut usize) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    });
    *io_bytes += serde_json::to_string(&req).unwrap().len();
    let resp = handle_jsonrpc_with_profile(req, profile).unwrap();
    *io_bytes += serde_json::to_string(&resp).unwrap().len();
    assert_ne!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "tool {name} failed in {:?}: {resp}",
        profile
    );
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(txt).unwrap()
}

#[test]
fn enforce_token_budgets_and_ab_quality_parity() {
    let tmp = TempDirGuard::new();
    let mp4_6s = generate_test_mp4(tmp.path(), 6);

    // 1. Schema budget: tools/list compact vs full.
    let full_tools = handle_jsonrpc_with_profile(
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        McpProfile::Full,
    )
    .unwrap();
    let compact_tools = handle_jsonrpc_with_profile(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        McpProfile::Compact,
    )
    .unwrap();
    let full_schema_bytes = serde_json::to_string(&full_tools["result"]).unwrap().len();
    let compact_schema_bytes = serde_json::to_string(&compact_tools["result"])
        .unwrap()
        .len();
    let compact_tool_count = compact_tools["result"]["tools"].as_array().unwrap().len();
    assert!(compact_tool_count <= 18);
    assert!(compact_schema_bytes <= 18 * 1024);

    // 2. 30s get_editing_brief budget (<= 5 KB).
    let (pkg_30s, _) = create_fixture(tmp.path(), "brief30s", &mp4_6s, 30, 75);
    let mut brief_io = 0usize;
    let brief_30s = call_measured(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_30s.to_string_lossy() }),
        &mut brief_io,
    );
    let brief_30s_bytes = serde_json::to_string(&brief_30s).unwrap().len();
    assert!(brief_30s_bytes <= 5 * 1024, "30s brief={brief_30s_bytes} B");

    // 3. 3min (~450 words) sentences transcript budget (<= 8 KB).
    let (pkg_3m, _) = create_fixture(tmp.path(), "tx3m", &mp4_6s, 180, 450);
    let mut tx_full_io = 0usize;
    let tx_full = call_measured(
        McpProfile::Full,
        "get_cut_transcript",
        json!({ "project": pkg_3m.to_string_lossy(), "limit": 500 }),
        &mut tx_full_io,
    );
    let tx_full_bytes = serde_json::to_string(&tx_full).unwrap().len();
    let mut tx_sent_io = 0usize;
    let tx_sent = call_measured(
        McpProfile::Compact,
        "get_transcript",
        json!({ "project": pkg_3m.to_string_lossy(), "detail": "sentences" }),
        &mut tx_sent_io,
    );
    let tx_sent_bytes = serde_json::to_string(&tx_sent).unwrap().len();
    assert!(tx_sent_bytes <= 8 * 1024, "3m sentences={tx_sent_bytes} B");

    // 4. Full A/B Quality Parity on clean clones of the real 6s 9:16 MP4!
    let (pkg_full, src_full) = create_fixture(tmp.path(), "ab_full", &mp4_6s, 6, 15);
    let (pkg_compact, src_compact) = create_fixture(tmp.path(), "ab_compact", &mp4_6s, 6, 15);
    let p_full = pkg_full.to_string_lossy().to_string();
    let p_compact = pkg_compact.to_string_lossy().to_string();

    // --- Run A: Legacy --profile full multi-call workflow ---
    let mut full_io = 0usize;
    let mut full_calls = 0usize;
    call_measured(
        McpProfile::Full,
        "get_project_summary",
        json!({ "project": p_full }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "get_cut_transcript",
        json!({ "project": p_full }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "list_transitions",
        json!({ "project": p_full }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "list_audio_clips",
        json!({ "project": p_full }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "split_clip",
        json!({ "project": p_full, "sourceId": src_full, "atMs": 2500.0 }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "set_transition",
        json!({ "project": p_full, "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "audioLeadInMs": 200, "label": "seam0" }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "apply_animation_template",
        json!({ "project": p_full, "template": "hook_title_card", "sourceId": src_full, "startMs": 150, "endMs": 2100, "title": "UGLI 0.20", "label": "hook" }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "add_zoom",
        json!({ "project": p_full, "sourceId": src_full, "startMs": 2600.0, "endMs": 5400.0, "scale": 1.14, "startScale": 1.0, "endScale": 1.14, "focusX": 0.5, "focusY": 0.38, "label": "drift" }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "apply_filter_preset",
        json!({ "project": p_full, "presetId": "warm_film", "scope": "all", "intensity": 0.65 }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "set_captions_enabled",
        json!({ "project": p_full, "enabled": true }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "set_voice_polish",
        json!({ "project": p_full, "enabled": true, "voiceIsolation": true, "targetLufs": -14.0, "truePeakDbtp": -1.0 }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "add_audio_clip",
        json!({ "project": p_full, "libraryId": "upbeat_creator", "startMs": 0, "endMs": 5500, "gainDb": -22.0, "duckingDb": -10.0, "endMode": "musical_sting", "label": "bed" }),
        &mut full_io,
    );
    full_calls += 1;
    call_measured(
        McpProfile::Full,
        "add_audio_clip",
        json!({ "project": p_full, "libraryId": "sfx_whoosh_soft", "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -100 }, "gainDb": -10.0, "label": "whoosh" }),
        &mut full_io,
    );
    full_calls += 1;
    let full_seams = call_measured(
        McpProfile::Full,
        "verify_cut_seams",
        json!({ "project": p_full }),
        &mut full_io,
    );
    full_calls += 1;
    let full_vis = call_measured(
        McpProfile::Full,
        "verify_visual_composition",
        json!({ "project": p_full, "platform": "reels" }),
        &mut full_io,
    );
    full_calls += 1;
    let full_mix = call_measured(
        McpProfile::Full,
        "verify_audio_mix",
        json!({ "project": p_full, "autoRepair": true }),
        &mut full_io,
    );
    full_calls += 1;

    // --- Run B: Token-efficient --profile compact 4-call workflow ---
    let mut compact_io = 0usize;
    let mut compact_calls = 0usize;
    call_measured(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": p_compact }),
        &mut compact_io,
    );
    compact_calls += 1;
    call_measured(
        McpProfile::Compact,
        "apply_project_edits",
        json!({
            "project": p_compact,
            "operations": [
                { "op": "split_clip", "sourceId": src_compact, "atMs": 2500.0 },
                { "op": "set_transition", "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "audioLeadInMs": 200, "label": "seam0" },
                { "op": "add_animation_preset", "template": "hook_title_card", "title": "UGLI 0.20", "startMs": 150, "endMs": 2100, "label": "hook" },
                { "op": "add_zoom", "startMs": 2600.0, "endMs": 5400.0, "startScale": 1.0, "endScale": 1.14, "focus": "auto_face", "label": "drift" },
                { "op": "apply_filter_preset", "presetId": "warm_film", "scope": "all", "intensity": 0.65 },
                { "op": "set_captions_enabled", "enabled": true },
                { "op": "set_voice_polish", "enabled": true, "voiceIsolation": true, "targetLufs": -14.0, "truePeakDbtp": -1.0 },
                { "op": "add_audio_clip", "libraryId": "upbeat_creator", "startMs": 0, "endMs": 5500, "gainDb": -22.0, "duckingDb": -10.0, "endMode": "musical_sting", "label": "bed" },
                { "op": "add_audio_clip", "libraryId": "sfx_whoosh_soft", "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -100 }, "gainDb": -10.0, "label": "whoosh" }
            ]
        }),
        &mut compact_io,
    );
    compact_calls += 1;
    let compact_qa = call_measured(
        McpProfile::Compact,
        "run_qa_and_physics",
        json!({ "project": p_compact, "platform": "reels", "autoRepair": true }),
        &mut compact_io,
    );
    compact_calls += 1;
    call_measured(
        McpProfile::Compact,
        "inspect_visuals",
        json!({ "project": p_compact, "mode": "change_keyframes", "clock": "source", "focusRangeMs": [0, 5000] }),
        &mut compact_io,
    );
    compact_calls += 1;

    assert!(compact_calls <= 4);
    assert!(
        compact_io <= 15 * 1024,
        "4-call E2E combined JSON I/O must be <= 15 KB, got {} bytes",
        compact_io
    );

    // --- Strict A/B State & Output Quality Assertions ---
    let doc_full = read_committed(&pkg_full).unwrap();
    let doc_compact = read_committed(&pkg_compact).unwrap();
    let clk_full = RenderedTimelineClock::build(&doc_full.project, &doc_full.cuts).unwrap();
    let clk_compact =
        RenderedTimelineClock::build(&doc_compact.project, &doc_compact.cuts).unwrap();

    assert!((clk_full.rendered_duration_ms - clk_compact.rendered_duration_ms).abs() < 0.01);
    assert_eq!(
        doc_full.project.transitions.len(),
        doc_compact.project.transitions.len()
    );
    assert_eq!(
        doc_full.project.animations.len(),
        doc_compact.project.animations.len()
    );
    assert_eq!(
        doc_full.project.zoom_sections.len(),
        doc_compact.project.zoom_sections.len()
    );
    assert_eq!(
        doc_full.project.color_grades.len(),
        doc_compact.project.color_grades.len()
    );
    assert_eq!(doc_full.captions.enabled, doc_compact.captions.enabled);
    assert_eq!(
        doc_full.project.voice_polish,
        doc_compact.project.voice_polish
    );

    let aud_full = resolve_audio_clips(&doc_full.project, &doc_full.cuts);
    let aud_compact = resolve_audio_clips(&doc_compact.project, &doc_compact.cuts);
    assert_eq!(aud_full.len(), aud_compact.len());
    for (a, b) in aud_full.iter().zip(aud_compact.iter()) {
        assert!((a.resolved_start_ms - b.resolved_start_ms).abs() < 0.1);
        assert!((a.resolved_end_ms - b.resolved_end_ms).abs() < 0.1);
    }

    assert_eq!(
        full_seams["passed"].as_bool().unwrap_or(true),
        compact_qa["seams"]["passed"].as_bool().unwrap()
    );
    assert_eq!(
        full_vis["passed"].as_bool().unwrap_or(true),
        compact_qa["visuals"]["passed"].as_bool().unwrap()
    );
    assert_eq!(
        full_mix["passed"].as_bool().unwrap(),
        compact_qa["audioMix"]["passed"].as_bool().unwrap()
    );
    assert_eq!(compact_qa["status"].as_str(), Some("passed"));

    // Verify rendered quick preview MP4 health on BOTH A and B!
    let mut tmp_io = 0usize;
    let mp4_a = call_measured(
        McpProfile::Full,
        "render_quick_preview",
        json!({ "project": p_full }),
        &mut tmp_io,
    );
    let mp4_b = call_measured(
        McpProfile::Compact,
        "inspect_visuals",
        json!({ "project": p_compact, "mode": "quick_preview" }),
        &mut tmp_io,
    );
    let ver_a = call_measured(
        McpProfile::Full,
        "verify_export_file",
        json!({ "project": p_full, "filePath": mp4_a["path"] }),
        &mut tmp_io,
    );
    let ver_b = call_measured(
        McpProfile::Compact,
        "export_media",
        json!({ "project": p_compact, "action": "verify", "filePath": mp4_b["path"] }),
        &mut tmp_io,
    );
    assert_eq!(ver_a["status"].as_str(), Some("passed"));
    assert_eq!(ver_b["status"].as_str(), Some("passed"));

    // Print clean comparison table!
    let total_full_turn_tok = (full_schema_bytes * full_calls + full_io) / 4;
    let total_compact_turn_tok = (compact_schema_bytes * compact_calls + compact_io) / 4;
    let e2e_savings_pct =
        (1.0 - (total_compact_turn_tok as f64 / total_full_turn_tok as f64)) * 100.0;
    println!("\n=== Ugli MCP Token Budget & A/B Parity Report ===");
    println!("| Metric | --profile full | --profile compact | Savings |");
    println!("|---|---:|---:|---:|");
    println!(
        "| tools/list schema | {} B (~{} tok, {} tools) | {} B (~{} tok, {} tools) | -{:.1}% |",
        full_schema_bytes,
        full_schema_bytes / 4,
        full_tools["result"]["tools"].as_array().unwrap().len(),
        compact_schema_bytes,
        compact_schema_bytes / 4,
        compact_tool_count,
        (1.0 - compact_schema_bytes as f64 / full_schema_bytes as f64) * 100.0
    );
    println!(
        "| 3min transcript (450w) | {} B (~{} tok) | {} B (~{} tok, sentences) | -{:.1}% |",
        tx_full_bytes,
        tx_full_bytes / 4,
        tx_sent_bytes,
        tx_sent_bytes / 4,
        (1.0 - tx_sent_bytes as f64 / tx_full_bytes as f64) * 100.0
    );
    println!(
        "| 30s bootstrap brief | multi-call | {} B (~{} tok, 1 call) | <= 5 KB |",
        brief_30s_bytes,
        brief_30s_bytes / 4
    );
    println!(
        "| E2E polish calls & JSON I/O | {} calls, {} B | {} calls, {} B | -{:.1}% I/O |",
        full_calls,
        full_io,
        compact_calls,
        compact_io,
        (1.0 - compact_io as f64 / full_io as f64) * 100.0
    );
    println!(
        "| Cumulative schema+I/O tokens | ~{} tok | ~{} tok | -{:.1}% |",
        total_full_turn_tok, total_compact_turn_tok, e2e_savings_pct
    );
}

#[test]
fn live_ugli_mcp_binary_compact_handshake_and_stats_telemetry() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_ugli-mcp"));
    let mut child = Command::new(&bin)
        .args(["--profile", "compact"])
        .env("UGLI_MCP_STATS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ugli-mcp --profile compact");

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_catalog","arguments":{"kind":"filters"}}})
        )
        .unwrap();
        stdin.flush().unwrap();
    }
    drop(child.stdin.take());

    let stdout = child.stdout.take().unwrap();
    let lines: Vec<Value> = BufReader::new(stdout)
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 15);
    assert_ne!(lines[2]["result"]["isError"].as_bool(), Some(true));

    let stderr_str = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr_str.contains("\"ugliMcpStats\":true")
            && stderr_str.contains("\"profile\":\"compact\""),
        "expected UGLI_MCP_STATS JSON log on stderr, got: {stderr_str}"
    );
}
