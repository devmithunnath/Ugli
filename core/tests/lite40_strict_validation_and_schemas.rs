//! Integration & regression tests for `LITE-40` (`Ugli Core 1.1.0`):
//! - `#10`: Strict allowed-key and hex-color validation on shorthand Lite normalizers
//!   (`upsert_timed_text`, `upsert_timed_text.style`, `set_caption_style`, `trim_clip_edge`)
//!   with zero silent field drops and atomic rollback.
//! - `#32`: `Document::validate()` and `ProjectError::Validation` surface exact domain
//!   `ModelError` reasons instead of generic `"project.json could not be read"`.
//! - `#33`: `undo_redo` exposes `targetRevision` in its schema and supports `targetRevision`
//!   across `undo`, `redo`, `diff`, and `revert_domain`.
//! - `#34`: `captions_and_translate` exposes `ops` and `lines` in its schema and accepts
//!   both `lines: [{ id, text }]` and `ops: [{ kind: "text", id, text }]` across `edit` & `translate`.

mod common;

use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Mutex};
use ugli_core::{
    agent_server::{McpProfile, call_tool_for_profile, lite::lite_model_tools},
    model::{
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        timed_text::TimedText,
        word::{Sentence, Word},
    },
    project::{self, Document, ProjectError},
    settings::paths::set_lite_active_project_file_override,
    time::FLICKS_PER_SECOND,
};
use uuid::Uuid;

static ACTIVE_LOCK: Mutex<()> = Mutex::new(());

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

fn call_lite_json(name: &str, arguments: Value) -> Result<Value, String> {
    let resp = call_tool_for_profile(
        &json!({
            "name": name,
            "arguments": arguments,
        }),
        McpProfile::Lite,
    )?;
    let txt = resp["content"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("missing text content in {resp}"))?;
    serde_json::from_str(txt).map_err(|e| format!("invalid json `{txt}`: {e}"))
}

fn build_fixture_package(root: &std::path::Path, name: &str) -> PathBuf {
    let pkg = root.join(format!("{name}.ugli"));
    let src = common::source(0, 12 * FLICKS_PER_SECOND);
    let mut proj = Project::new(name.into(), "natural".into());
    proj.canvas = ProjectCanvas::Vertical9x16;
    proj.add_source(src.clone()).unwrap();
    let mut doc = Document::empty(proj);
    let addr = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let w0 = Word::new(
        "Look".into(),
        common::range(0, FLICKS_PER_SECOND / 2),
        src.id,
        addr,
    );
    let w1 = Word::new(
        "directly".into(),
        common::range(FLICKS_PER_SECOND / 2, FLICKS_PER_SECOND),
        src.id,
        addr,
    );
    let w2 = Word::new(
        "here.".into(),
        common::range(FLICKS_PER_SECOND, 2 * FLICKS_PER_SECOND),
        src.id,
        addr,
    );
    doc.words = vec![w0, w1, w2];
    doc.sentences = vec![Sentence::from_words(1, &doc.words, 0, 3).unwrap()];
    doc.captions.language = "en".into();
    project::save(&pkg, &doc).expect("save fixture package");
    pkg
}

#[test]
fn shorthand_normalizers_reject_unknown_keys_and_bad_hex_atomically() {
    let _guard = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDirGuard::new("lite40-strict-keys");
    set_lite_active_project_file_override(Some(tmp.0.join("active.json")));
    let pkg = build_fixture_package(&tmp.0, "StrictKeys");

    let before_rev = project::read_committed(&pkg)
        .unwrap()
        .captions
        .agent_revision;

    // 1. Typo on top-level `upsert_timed_text` (`fontSzie`)
    let err1 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "upsert_timed_text",
                    "text": "HOOK",
                    "fontSzie": 72
                }
            ]
        }),
    )
    .expect_err("must reject fontSzie typo");
    assert!(
        err1.contains("Unknown argument `fontSzie` for `upsert_timed_text`"),
        "unexpected error: {err1}"
    );

    // 2. Typo inside nested `upsert_timed_text.style` (`aligment`)
    let err2 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "upsert_timed_text",
                    "text": "HOOK",
                    "style": { "aligment": "center" }
                }
            ]
        }),
    )
    .expect_err("must reject nested style typo");
    assert!(
        err2.contains("Unknown argument `aligment` for `upsert_timed_text.style`"),
        "unexpected error: {err2}"
    );

    // 3. Invalid hex color strings on `upsert_timed_text` (incl. multi-byte UTF-8 boundary & trailing non-hex)
    for bad_hex in ["not-a-color", "#FF550éa", "#FF5500ZZ"] {
        let err3 = call_lite_json(
            "apply_project_edits",
            json!({
                "project": pkg.to_string_lossy(),
                "operations": [
                    {
                        "op": "upsert_timed_text",
                        "text": "HOOK",
                        "colorHex": bad_hex
                    }
                ]
            }),
        )
        .expect_err("must reject invalid colorHex without panic");
        assert!(
            err3.contains("Invalid `colorHex`"),
            "unexpected error for `{bad_hex}`: {err3}"
        );
    }

    // 3b. Unknown `chromeStyle` on `upsert_timed_text`
    let err_chrome = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "upsert_timed_text",
                    "text": "HOOK",
                    "chromeStyle": "Bogus Chrome"
                }
            ]
        }),
    )
    .expect_err("must reject unknown chromeStyle");
    assert!(
        err_chrome.contains("Invalid timed_text `chromeStyle`"),
        "unexpected error: {err_chrome}"
    );

    // 4. Typo & invalid enum/hex values on shorthand `set_caption_style`
    let err4 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "set_caption_style",
                    "preset_id": "cap.pop_bounce"
                }
            ]
        }),
    )
    .expect_err("must reject set_caption_style typo");
    assert!(
        err4.contains("Unknown argument `preset_id` for `set_caption_style`"),
        "unexpected error: {err4}"
    );

    let err_grp = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "set_caption_style",
                    "groupMode": "bogus_mode"
                }
            ]
        }),
    )
    .expect_err("must reject invalid groupMode");
    assert!(
        err_grp.contains("Invalid caption `groupMode`"),
        "unexpected error: {err_grp}"
    );

    let err_phex = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "set_caption_style",
                    "primaryHex": "#FF550éa"
                }
            ]
        }),
    )
    .expect_err("must reject invalid primaryHex");
    assert!(
        err_phex.contains("Invalid `primaryHex`"),
        "unexpected error: {err_phex}"
    );

    // 5. Typo on shorthand `trim_clip_edge` (`targteMs`)
    let err5 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                {
                    "op": "trim_clip_edge",
                    "clipIndex": 0,
                    "targteMs": 500
                }
            ]
        }),
    )
    .expect_err("must reject trim_clip_edge typo");
    assert!(
        err5.contains("Unknown argument `targteMs` for `trim_clip_edge`"),
        "unexpected error: {err5}"
    );

    // Verify atomic rollback: zero mutations committed across all rejected calls!
    let after = project::read_committed(&pkg).unwrap();
    assert_eq!(after.captions.agent_revision, before_rev);
    assert!(after.project.timed_texts.is_empty());

    // Verify all 4 canonical `chromeStyle` presets & `anchorWordId` alias succeed when valid!
    let first_word_id = after.words[0].word_id();
    for (preset, expected_bg) in [
        ("Pulp Sticker", 0xFF5500u32),
        ("Glass Pill", 0x0E1012u32),
        ("Neon Impact", 0xFACC15u32),
        ("Warm Paper", 0xFBE8C2u32),
    ] {
        call_lite_json(
            "apply_project_edits",
            json!({
                "project": pkg.to_string_lossy(),
                "operations": [
                    {
                        "op": "upsert_timed_text",
                        "id": "chrome_probe",
                        "text": "PRESET",
                        "chromeStyle": preset,
                        "anchorWordId": first_word_id
                    }
                ]
            }),
        )
        .unwrap_or_else(|e| panic!("chromeStyle `{preset}` failed: {e}"));
        let committed = project::read_committed(&pkg).unwrap();
        assert_eq!(
            committed.project.timed_texts[0].style.background_rgb,
            expected_bg
        );
        assert_eq!(
            committed.project.timed_texts[0].anchored_word_id.as_deref(),
            Some(first_word_id.as_str())
        );
    }
}

#[test]
fn document_validate_surfaces_exact_domain_model_error_reason() {
    let src = common::source(0, 10 * FLICKS_PER_SECOND);
    let mut proj = Project::new("ValidationReason".into(), "natural".into());
    proj.add_source(src.clone()).unwrap();
    let mut doc = Document::empty(proj);
    // Insert a TimedText referencing a nonexistent sourceId to trigger a domain ModelError
    doc.project.timed_texts.push(TimedText {
        id: Uuid::now_v7().to_string(),
        source_id: Uuid::now_v7().to_string(),
        start_flicks: 0,
        end_flicks: FLICKS_PER_SECOND,
        text: "Orphan".into(),
        ..TimedText::default()
    });
    let err = doc.validate().expect_err("orphan timed_text must fail");
    let msg = err.to_string();
    assert!(
        matches!(err, ProjectError::Validation(_)),
        "expected ProjectError::Validation, got {err:?}"
    );
    assert!(
        !msg.contains("could not be read"),
        "domain validation error must not masquerade as unreadable project.json: {msg}"
    );
    assert!(
        msg.contains("Invalid project state:"),
        "expected detailed validation prefix, got: {msg}"
    );
}

#[test]
fn undo_redo_target_revision_and_captions_and_translate_lines_and_ops_work_end_to_end() {
    let _guard = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDirGuard::new("lite40-undo-captions");
    set_lite_active_project_file_override(Some(tmp.0.join("active.json")));
    let pkg = build_fixture_package(&tmp.0, "UndoAndCaptions");

    // 1. Verify schema exposure and <= 20.5 KB 16-tool schema budget!
    let tools = lite_model_tools();
    let schema_bytes = serde_json::to_vec(&tools).unwrap().len();
    assert!(
        schema_bytes <= 20_500,
        "16-tool schema exceeded 20.5 KB budget: {schema_bytes} bytes"
    );
    let cap_tool = tools
        .iter()
        .find(|t| t["name"] == "captions_and_translate")
        .unwrap();
    assert!(cap_tool["inputSchema"]["properties"]["ops"].is_object());
    assert!(cap_tool["inputSchema"]["properties"]["lines"].is_object());

    let undo_tool = tools.iter().find(|t| t["name"] == "undo_redo").unwrap();
    assert!(undo_tool["inputSchema"]["properties"]["targetRevision"].is_object());

    // 2. Test `captions_and_translate` `get` -> `edit` with `lines: [{ id, text }]` -> `translate` with `lines`
    let cues_resp = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "get"
        }),
    )
    .expect("captions get");
    let cue_id = cues_resp["rows"][0]["id"]
        .as_str()
        .expect("cue id")
        .to_owned();

    // Edit using `lines: [{ id, text }]` (the exact call shape Claude tried in #34!)
    let edit_resp = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "edit",
            "lines": [
                { "id": cue_id, "text": "Look straight here." }
            ]
        }),
    )
    .expect("captions edit via lines");
    assert_eq!(edit_resp["saved"], true);

    let after_edit = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "get"
        }),
    )
    .expect("captions get after edit");
    assert_eq!(after_edit["rows"][0]["lines"][0], "Look straight here.");

    // Translate to Spanish using `lines: [{ id, text }]` without `sourceHash`
    let tr_resp = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "translate",
            "language": "es",
            "lines": [
                { "id": cue_id, "text": "Mira justo aquí." }
            ]
        }),
    )
    .expect("captions translate via lines");
    assert_eq!(tr_resp["saved"], true);

    let es_get = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "get",
            "language": "es"
        }),
    )
    .expect("captions get es");
    assert_eq!(es_get["rows"][0]["lines"][0], "Mira justo aquí.");

    // 3. Test `undo_redo` with `targetRevision` across `undo`, `redo`, `diff`, and `revert_domain`!
    let base_rev = project::read_committed(&pkg)
        .unwrap()
        .captions
        .agent_revision;

    let r1 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                { "op": "upsert_timed_text", "id": "t1", "text": "FIRST", "startMs": 0, "endMs": 1500 }
            ]
        }),
    )
    .expect("add t1")["revision"]
        .as_u64()
        .unwrap();

    let r2 = call_lite_json(
        "apply_project_edits",
        json!({
            "project": pkg.to_string_lossy(),
            "operations": [
                { "op": "upsert_timed_text", "id": "t2", "text": "SECOND", "startMs": 1500, "endMs": 3000 },
                { "op": "set_caption_style", "presetId": "cap.pop_bounce" }
            ]
        }),
    )
    .expect("add t2 + style")["revision"]
        .as_u64()
        .unwrap();
    assert!(r2 > r1 && r1 > base_rev);

    // Jump straight back to `base_rev` in one `undo_redo(action: "undo", targetRevision: base_rev)` call!
    let undo_jump = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "undo",
            "targetRevision": base_rev
        }),
    )
    .expect("undo to targetRevision");
    assert_eq!(undo_jump["restoredRevision"], base_rev);
    assert!(
        project::read_committed(&pkg)
            .unwrap()
            .project
            .timed_texts
            .is_empty()
    );

    // Jump forward to `r2` via `undo_redo(action: "redo", targetRevision: r2)`!
    let redo_jump = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "redo",
            "targetRevision": r2
        }),
    )
    .expect("redo to targetRevision");
    assert_eq!(redo_jump["restoredRevision"], r2);
    assert_eq!(
        project::read_committed(&pkg)
            .unwrap()
            .project
            .timed_texts
            .len(),
        2
    );

    // Diff from `targetRevision: base_rev`
    let diff_resp = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "diff",
            "targetRevision": base_rev
        }),
    )
    .expect("diff from targetRevision");
    let changed_doms = diff_resp["changedDomains"].as_array().unwrap();
    assert!(changed_doms.iter().any(|d| d == "timedTexts"));

    // Selectively revert ONLY `timedTexts` back to `r1` while keeping `captions` (`cap.pop_bounce`) intact!
    let rev_dom = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "revert_domain",
            "targetRevision": r1,
            "domains": ["timedTexts"]
        }),
    )
    .expect("revert_domain to r1");
    assert_eq!(rev_dom["mutated"], true);
    let doc_after = project::read_committed(&pkg).unwrap();
    assert_eq!(doc_after.project.timed_texts.len(), 1);
    assert_eq!(doc_after.project.timed_texts[0].text, "FIRST");
    assert_eq!(
        doc_after.captions.style.viral_preset.as_deref(),
        Some("cap.pop_bounce")
    );

    // 4. Verify `captions_and_translate(action: "edit")` records into `revisionHistory` so
    // `undo_redo(targetRevision)` undoes and redoes caption edits cleanly, and rejects stale `expectedRevision`!
    let before_cap_rev = doc_after.captions.agent_revision;
    call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "edit",
            "lines": [
                { "id": cue_id, "text": "Updated caption at rev tip." }
            ]
        }),
    )
    .expect("second caption edit");
    let after_cap_rev = project::read_committed(&pkg)
        .unwrap()
        .captions
        .agent_revision;
    assert_eq!(after_cap_rev, before_cap_rev + 1);

    // Stale `expectedRevision` on no-op `targetRevision == after_cap_rev` must fail!
    let stale_err = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "undo",
            "targetRevision": after_cap_rev,
            "expectedRevision": 999
        }),
    )
    .expect_err("stale expectedRevision on targetRevision no-op must error");
    assert!(
        stale_err.contains("999"),
        "expected stale expectedRevision error, got: {stale_err}"
    );

    // Undo caption edit back to `before_cap_rev`
    let undo_cap = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "undo",
            "targetRevision": before_cap_rev
        }),
    )
    .expect("undo caption edit");
    assert_eq!(undo_cap["restoredRevision"], before_cap_rev);
    let get_undone = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "get"
        }),
    )
    .expect("get after undo caption edit");
    assert_eq!(get_undone["rows"][0]["lines"][0], "Look straight here.");

    // Redo caption edit forward to `after_cap_rev`
    let redo_cap = call_lite_json(
        "undo_redo",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "redo",
            "targetRevision": after_cap_rev
        }),
    )
    .expect("redo caption edit");
    assert_eq!(redo_cap["restoredRevision"], after_cap_rev);
    let get_redone = call_lite_json(
        "captions_and_translate",
        json!({
            "project": pkg.to_string_lossy(),
            "action": "get"
        }),
    )
    .expect("get after redo caption edit");
    assert_eq!(
        get_redone["rows"][0]["lines"][0],
        "Updated caption at rev tip."
    );
}
