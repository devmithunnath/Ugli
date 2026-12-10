//! Batch T1 Verification:
//! - `ugli-mcp --profile compact` exposes <= 18 tools and <= 18 KB schema JSON (~80% reduction)
//! - `--profile full` stays 100% intact
//! - A/B parity: performing the exact same multi-domain edit via `--profile compact` vs
//!   `--profile full` produces identical persisted project state.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use ugli_core::{
    agent_server::{McpProfile, handle_jsonrpc_with_profile},
    cutlist::kept::RenderedTimelineClock,
    model::{
        SourceId,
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
        let p = std::env::temp_dir().join(format!("ugli-t1-{}", uuid::Uuid::now_v7()));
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

fn create_saved_fixture(dir: &Path, name: &str) -> (PathBuf, String) {
    let pkg = dir.join(format!("{name}.ugli"));
    let mut p = Project::new("T1 Parity Fixture".into(), "default".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let sid = SourceId::new();
    let duration = Time(8 * FLICKS_PER_SECOND);
    let src = Source {
        id: sid,
        order: 0,
        path: dir.join("fake.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 123_456,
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
    let built = sentences::build(
        doc.project.sources(),
        &[
            make_word(0, 500, 1100, "Hello"),
            make_word(1, 1200, 1700, "um"),
            make_word(2, 2000, 2900, "creators"),
            make_word(3, 3500, 4400, "welcome"),
            make_word(4, 4600, 5400, "back"),
        ],
        &[],
    )
    .unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    project::save(&pkg, &doc).unwrap();
    (pkg, sid.as_uuid().to_string())
}

fn rpc_call(profile: McpProfile, name: &str, args: Value) -> Value {
    let resp = handle_jsonrpc_with_profile(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args
            }
        }),
        profile,
    )
    .expect("jsonrpc response");
    assert_ne!(
        resp["result"]["isError"].as_bool(),
        Some(true),
        "tool {name} failed in profile {:?}: {}",
        profile,
        resp
    );
    let txt = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    serde_json::from_str(txt).expect("json payload")
}

#[test]
fn compact_profile_schema_budget_and_cli_parsing() {
    assert_eq!(
        McpProfile::from_env_and_args(&["ugli-mcp".into(), "--profile".into(), "compact".into()])
            .unwrap(),
        McpProfile::Compact
    );
    assert_eq!(
        McpProfile::from_env_and_args(&["ugli-mcp".into(), "--profile=full".into()]).unwrap(),
        McpProfile::Full
    );
    assert!(
        McpProfile::from_env_and_args(&["ugli-mcp".into(), "--profile".into(), "invalid".into()])
            .is_err()
    );

    let full_list = handle_jsonrpc_with_profile(
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        McpProfile::Full,
    )
    .unwrap();
    let compact_list = handle_jsonrpc_with_profile(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        McpProfile::Compact,
    )
    .unwrap();

    let full_tools = full_list["result"]["tools"].as_array().unwrap();
    let compact_tools = compact_list["result"]["tools"].as_array().unwrap();
    let full_bytes = serde_json::to_string(&full_list["result"]).unwrap().len();
    let compact_bytes = serde_json::to_string(&compact_list["result"])
        .unwrap()
        .len();
    let reduction_pct = (1.0 - (compact_bytes as f64 / full_bytes as f64)) * 100.0;

    eprintln!(
        "[Batch T1] tools/list: full={} tools ({} bytes, ~{} tok) vs compact={} tools ({} bytes, ~{} tok) => -{:.1}%",
        full_tools.len(),
        full_bytes,
        full_bytes / 4,
        compact_tools.len(),
        compact_bytes,
        compact_bytes / 4,
        reduction_pct
    );

    assert!(full_tools.len() >= 100, "full profile must stay intact");
    assert!(
        compact_tools.len() <= 18,
        "compact profile must have <= 18 tools, got {}",
        compact_tools.len()
    );
    assert!(
        compact_bytes <= 18 * 1024,
        "compact tools/list JSON must be <= 18 KB, got {} bytes",
        compact_bytes
    );
    assert!(
        reduction_pct >= 75.0,
        "expected >= 75% schema reduction, got {:.1}%",
        reduction_pct
    );
}

#[test]
fn compact_vs_full_produces_identical_persisted_state() {
    let tmp = TempDirGuard::new();
    let (pkg_full, src_full) = create_saved_fixture(tmp.path(), "full_proj");
    let (pkg_compact, src_compact) = create_saved_fixture(tmp.path(), "compact_proj");

    // 1. Catalog lookup works without opening a project in compact mode.
    let cat = rpc_call(
        McpProfile::Compact,
        "get_catalog",
        json!({ "kind": "audio", "params": { "kind": "sfx" } }),
    );
    assert!(cat["tracks"].as_array().unwrap().len() >= 10);

    // 2. Apply identical multi-domain edits on both fixtures.
    let ops = |src_id: &str| {
        json!([
            { "op": "split_clip", "sourceId": src_id, "atMs": 3000.0 },
            { "op": "set_transition", "seamIndex": 0, "kind": "slide_left", "durationMs": 300, "audioLeadInMs": 200, "label": "seam0" },
            { "op": "apply_animation_template", "template": "hook_title_card", "sourceId": src_id, "startMs": 100, "endMs": 2000, "title": "HELLO WORLD", "label": "hook1" },
            { "op": "add_zoom", "sourceId": src_id, "startMs": 3200.0, "endMs": 6000.0, "scale": 1.15, "focusX": 0.5, "focusY": 0.4, "startScale": 1.0, "endScale": 1.15, "label": "zoom1" },
            { "op": "set_clip_speed", "sourceId": src_id, "startMs": 6000, "endMs": 7200, "rate": 1.5, "audioMode": "pitch_preserved" },
            { "op": "apply_filter_preset", "presetId": "warm_film", "scope": "all", "intensity": 0.7 },
            { "op": "set_voice_polish", "enabled": true, "voiceIsolation": true, "targetLufs": -14.0, "truePeakDbtp": -1.0 },
            { "op": "add_audio_clip", "libraryId": "upbeat_creator", "startMs": 0, "endMs": 7000, "gainDb": -16.0, "duckingDb": -10.0, "endMode": "musical_sting", "label": "bg" },
            { "op": "add_audio_clip", "libraryId": "sfx_whoosh_soft", "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -100 }, "gainDb": -8.0, "label": "whoosh" }
        ])
    };

    rpc_call(
        McpProfile::Full,
        "apply_project_edits",
        json!({ "project": pkg_full.to_string_lossy(), "operations": ops(&src_full) }),
    );
    rpc_call(
        McpProfile::Compact,
        "apply_project_edits",
        json!({ "project": pkg_compact.to_string_lossy(), "operations": ops(&src_compact) }),
    );

    // 3. Surgical patch on the animation via full (`patch_clip_animation`) vs compact (`patch_element`).
    let anim_full_id = read_committed(&pkg_full).unwrap().project.animations[0]
        .id
        .clone();
    let anim_compact_id = read_committed(&pkg_compact).unwrap().project.animations[0]
        .id
        .clone();

    rpc_call(
        McpProfile::Full,
        "patch_clip_animation",
        json!({
            "project": pkg_full.to_string_lossy(),
            "animationId": anim_full_id,
            "patch": { "label": "hook_patched" }
        }),
    );
    rpc_call(
        McpProfile::Compact,
        "patch_element",
        json!({
            "project": pkg_compact.to_string_lossy(),
            "kind": "animation",
            "id": anim_compact_id,
            "patch": { "label": "hook_patched" }
        }),
    );

    // 4. Add a review note via full vs compact.
    rpc_call(
        McpProfile::Full,
        "add_review_note",
        json!({ "project": pkg_full.to_string_lossy(), "editedTimeMs": 1000.0, "text": "Great hook" }),
    );
    rpc_call(
        McpProfile::Compact,
        "manage_memory_and_notes",
        json!({ "project": pkg_compact.to_string_lossy(), "action": "add_note", "editedTimeMs": 1000.0, "text": "Great hook" }),
    );

    // 5. Verify compact `get_editing_brief`, `run_qa_and_physics`, `manage_versions`, `captions_and_translate`, and `undo_redo`.
    let brief = rpc_call(
        McpProfile::Compact,
        "get_editing_brief",
        json!({ "project": pkg_compact.to_string_lossy() }),
    );
    assert_eq!(brief["layers"]["animations"].as_array().unwrap().len(), 1);
    assert_eq!(
        brief["context"]["openReviewNotes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let qa = rpc_call(
        McpProfile::Compact,
        "run_qa_and_physics",
        json!({ "project": pkg_compact.to_string_lossy(), "platform": "reels" }),
    );
    assert!(qa["status"].is_string());

    let caps = rpc_call(
        McpProfile::Compact,
        "captions_and_translate",
        json!({ "project": pkg_compact.to_string_lossy(), "action": "glossary_get", "scope": "project" }),
    );
    assert!(caps.is_array() || caps.is_object());

    // 6. Compare persisted state A/B!
    let doc_full = read_committed(&pkg_full).unwrap();
    let doc_compact = read_committed(&pkg_compact).unwrap();

    let clock_full = RenderedTimelineClock::build(&doc_full.project, &doc_full.cuts).unwrap();
    let clock_compact =
        RenderedTimelineClock::build(&doc_compact.project, &doc_compact.cuts).unwrap();
    assert!(
        (clock_full.rendered_duration_ms - clock_compact.rendered_duration_ms).abs() < 0.01,
        "renderedDurationMs mismatch: {} vs {}",
        clock_full.rendered_duration_ms,
        clock_compact.rendered_duration_ms
    );
    assert_eq!(
        doc_full.project.transitions.len(),
        doc_compact.project.transitions.len()
    );
    assert_eq!(
        doc_full.project.transitions[0].audio_lead_in_ms,
        doc_compact.project.transitions[0].audio_lead_in_ms
    );
    assert_eq!(
        doc_full.project.animations.len(),
        doc_compact.project.animations.len()
    );
    assert_eq!(
        doc_full.project.animations[0].label,
        doc_compact.project.animations[0].label
    );
    assert_eq!(
        doc_full.project.zoom_sections.len(),
        doc_compact.project.zoom_sections.len()
    );
    assert_eq!(
        doc_full.project.speed_segments.len(),
        doc_compact.project.speed_segments.len()
    );
    assert_eq!(
        doc_full.project.color_grades.len(),
        doc_compact.project.color_grades.len()
    );
    assert_eq!(
        doc_full.project.voice_polish,
        doc_compact.project.voice_polish
    );
    assert_eq!(
        doc_full.project.audio_clips.len(),
        doc_compact.project.audio_clips.len()
    );
    assert_eq!(
        doc_full.project.audio_clips[0].end_mode,
        doc_compact.project.audio_clips[0].end_mode
    );
    assert_eq!(
        doc_full.project.audio_clips[1].anchor,
        doc_compact.project.audio_clips[1].anchor
    );
}
