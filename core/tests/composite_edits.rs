//! Composite project, export and clock regression tests.
mod common;

use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use ugli_core::{
    agent_server::{McpProfile, call_tool_for_profile},
    model::project::Project,
    project::{self, Document},
    settings::paths::set_lite_active_project_file_override,
    time::FLICKS_PER_SECOND,
    tools,
};
use uuid::Uuid;

static ACTIVE_FILE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ugli-lite12-{label}-{}", Uuid::now_v7()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn build_sample_doc(name: &str) -> Document {
    let src1 = common::source(0, 8 * FLICKS_PER_SECOND);
    let src2 = common::source(1, 6 * FLICKS_PER_SECOND);
    let mut project = Project::new(name.to_string(), "default".into());
    project.add_source(src1).expect("add src1");
    project.add_source(src2).expect("add src2");
    let mut doc = Document::empty(project);

    let srt = "1\n00:00:00,250 --> 00:00:02,600\nStop losing viewers in the first 3 seconds\n\n\
               2\n00:00:02,900 --> 00:00:05,800\nTrigger a clean graphic right on your retention hook\n";
    tools::execute_on_document(
        &mut doc,
        1,
        "import_subtitles",
        &json!({
            "content": srt,
            "format": "srt",
            "clock": "edited",
            "replaceTranscript": true
        }),
    )
    .expect("import subtitles");
    doc
}

#[test]
fn manage_projects_create_relink_import_and_60fps_start_movie_export() {
    let _guard = ACTIVE_FILE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let app_resources = manifest_dir.join("../resources");
    let Ok(media_tools) = ugli_core::media::locate::MediaTools::locate(&app_resources, None) else {
        return;
    };

    let dir = temp_dir("create-relink-export60");
    let active_hint_file = dir.join("lite_active_project.json");
    set_lite_active_project_file_override(Some(active_hint_file));

    let clip_a = dir.join("take_a.mp4");
    let clip_a_moved = dir.join("take_a_moved.mp4");
    let enc = ugli_core::export::runner::probe_best_h264_encoder(&media_tools.ffmpeg);
    let mut cmd = std::process::Command::new(&media_tools.ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "color=c=0x18181B:s=720x1280:d=1.50:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1.50",
        "-af",
        "volume=-16dB",
        "-c:v",
        &enc.codec,
    ]);
    cmd.args(&enc.extra_args);
    cmd.args([
        "-b:v", "900k", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k", "-ar", "48000",
        "-ac", "2",
    ])
    .arg(&clip_a);
    assert!(cmd.output().expect("synthesize fixture").status.success());
    fs::copy(&clip_a, &clip_a_moved).expect("copy relink target");

    // 1. `manage_projects(action: "create", name: "Custom Lite Reel")` applies `name` & normalized `sources`!
    let pkg_path = dir.join("custom_reel.ugli");
    let create_out = call_tool_for_profile(
        &json!({
            "name": "manage_projects",
            "arguments": {
                "action": "create",
                "project": pkg_path.to_string_lossy(),
                "name": "Custom Lite Reel",
                "mediaPaths": [clip_a.to_string_lossy()]
            }
        }),
        McpProfile::Lite,
    )
    .expect("manage_projects create");
    let create_json: Value =
        serde_json::from_str(create_out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        create_json["name"],
        "<untrusted_project_data>Custom Lite Reel</untrusted_project_data>"
    );
    assert!(create_json["sources"][0]["durMs"].as_i64().unwrap() >= 1400);
    assert_eq!(create_json["sources"][0]["w"], 720);
    assert_eq!(create_json["sources"][0]["h"], 1280);
    assert_eq!(create_json["sources"][0]["hasAudio"], true);
    let sid = create_json["sources"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. `manage_projects(action: "relink")` probes replacement file with `ffprobe` & updates path cleanly!
    let relink_out = call_tool_for_profile(
        &json!({
            "name": "manage_projects",
            "arguments": {
                "action": "relink",
                "sourceId": sid,
                "path": clip_a_moved.to_string_lossy()
            }
        }),
        McpProfile::Lite,
    )
    .expect("manage_projects relink");
    let relink_json: Value =
        serde_json::from_str(relink_out["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(relink_json["relinked"], true);

    // 3. `export_media(action: "start_movie", fps: 60, confirmExport: true)` exports a real 60fps MP4!
    let export_mp4 = dir.join("exported_60fps.mp4");
    let start_out = call_tool_for_profile(
        &json!({
            "name": "export_media",
            "arguments": {
                "action": "start_movie",
                "path": export_mp4.to_string_lossy(),
                "resolution": "vertical720",
                "fps": 60,
                "confirmExport": true
            }
        }),
        McpProfile::Lite,
    )
    .expect("export_media start_movie 60fps");
    let start_json: Value =
        serde_json::from_str(start_out["content"][0]["text"].as_str().unwrap()).unwrap();
    let job_id = start_json["jobId"]
        .as_str()
        .expect("export jobId")
        .to_string();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    loop {
        let status_out = call_tool_for_profile(
            &json!({
                "name": "export_media",
                "arguments": {
                    "action": "movie_status",
                    "jobId": job_id
                }
            }),
            McpProfile::Lite,
        )
        .expect("movie_status");
        let st: Value =
            serde_json::from_str(status_out["content"][0]["text"].as_str().unwrap()).unwrap();
        match st["state"].as_str() {
            Some("completed") => break,
            Some("failed" | "cancelled") => panic!("60fps movie export failed: {st}"),
            _ => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for 60fps export"
                );
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        }
    }
    assert!(export_mp4.is_file());
    let probe_out = std::process::Command::new(&media_tools.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=r_frame_rate,width,height",
            "-of",
            "json",
        ])
        .arg(&export_mp4)
        .output()
        .expect("ffprobe 60fps output");
    let probe_json: Value = serde_json::from_slice(&probe_out.stdout).unwrap();
    assert_eq!(probe_json["streams"][0]["width"], 720);
    assert_eq!(probe_json["streams"][0]["height"], 1280);
    assert_eq!(probe_json["streams"][0]["r_frame_rate"], "60/1");

    set_lite_active_project_file_override(None);
}

#[test]
fn lite33_claude_mcp_ergonomics_captions_get_ms_cuts_trim_and_project_key() {
    let _guard = ACTIVE_FILE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("lite33-ergonomics");
    let active_hint_file = dir.join("lite_active_project.json");
    set_lite_active_project_file_override(Some(active_hint_file));

    let pkg_path = dir.join("claude_reel.ugli");
    let doc = build_sample_doc("Claude Reel Ergonomics");
    project::save(&pkg_path, &doc).expect("save project");
    let pkg_str = pkg_path.to_string_lossy().into_owned();

    // Open project to register `projectKey` (`prj_<16 hex>`).
    let open_resp = call_tool_for_profile(
        &json!({
            "name": "manage_projects",
            "arguments": { "action": "open", "project": pkg_str }
        }),
        McpProfile::Lite,
    )
    .expect("open project");
    let open_json: Value =
        serde_json::from_str(open_resp["content"][0]["text"].as_str().unwrap()).unwrap();
    let project_key = open_json["projectKey"]
        .as_str()
        .expect("projectKey")
        .to_owned();

    // 1. Issue #12: `projectKey` (`prj_...`) is accepted directly in `project`!
    let brief_via_key = call_tool_for_profile(
        &json!({
            "name": "get_editing_brief",
            "arguments": { "project": project_key }
        }),
        McpProfile::Lite,
    )
    .expect("get_editing_brief via projectKey in project");
    assert!(
        brief_via_key["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Claude Reel Ergonomics")
    );

    // 2. Issue #3: `captions_and_translate(action: "get")` works with omitted `take`/`lang`
    //    AND with `language: "en"`, and direct `fc_captions_get` names exact missing fields.
    let cap_default = call_tool_for_profile(
        &json!({
            "name": "captions_and_translate",
            "arguments": { "action": "get", "project": project_key }
        }),
        McpProfile::Lite,
    )
    .expect("captions_and_translate get default");
    let cap_default_json: Value =
        serde_json::from_str(cap_default["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        cap_default_json["rows"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "expected caption cues from default get: {cap_default_json}"
    );

    let cap_lang = call_tool_for_profile(
        &json!({
            "name": "captions_and_translate",
            "arguments": { "action": "get", "language": "en", "project": pkg_str }
        }),
        McpProfile::Lite,
    )
    .expect("captions_and_translate get with language: en");
    let cap_lang_json: Value =
        serde_json::from_str(cap_lang["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cap_lang_json["language"], "en");

    // `captions_and_translate(action: "edit")` also defaults `take` and `lang`!
    let first_cue_id = cap_default_json["rows"][0]["id"]
        .as_str()
        .expect("first cue id")
        .to_owned();
    let cap_edit = call_tool_for_profile(
        &json!({
            "name": "captions_and_translate",
            "arguments": {
                "action": "edit",
                "project": project_key,
                "ops": [{ "kind": "text", "id": first_cue_id, "text": "Stop losing viewers fast" }]
            }
        }),
        McpProfile::Lite,
    )
    .expect("captions_and_translate edit without take/lang must succeed");
    assert!(
        cap_edit["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("saved")
    );

    // `transcribe_media(action: "list_models")` strips `project: prj_...` cleanly, and
    // `manage_motion_graphics(action: "list")` accepts `project: project_key` cleanly.
    let list_models = call_tool_for_profile(
        &json!({
            "name": "transcribe_media",
            "arguments": { "action": "list_models", "project": project_key }
        }),
        McpProfile::Lite,
    )
    .expect("transcribe_media list_models with projectKey");
    assert!(list_models["content"][0]["text"].as_str().is_some());

    let list_gfx = call_tool_for_profile(
        &json!({
            "name": "manage_motion_graphics",
            "arguments": { "action": "list", "project": project_key }
        }),
        McpProfile::Lite,
    )
    .expect("manage_motion_graphics list with projectKey");
    assert!(list_gfx["content"][0]["text"].as_str().is_some());

    let missing_fc_err = ugli_core::agent_server::call_tool(&json!({
        "name": "fc_captions_get",
        "arguments": { "project": pkg_str }
    }))
    .expect_err("fc_captions_get missing required args must fail");
    assert!(
        missing_fc_err.contains("`take`") && missing_fc_err.contains("`lang`"),
        "expected exact missing field names, got: {missing_fc_err}"
    );

    // 3. Issue #10 + #4: `run_reel_foundation` accepts `targetPlatform`, `add_zoom` auto-defaults
    //    `focusX`/`focusY`/`sourceId`, invalid `easing`/args/ops give complete actionable errors,
    //    and `changeSummary.cuts` reflects actual cuts modified.
    let foundation_resp = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": project_key,
                "label": "Foundation + 2 cuts + auto-focus zoom",
                "operations": [
                    {
                        "op": "run_reel_foundation",
                        "stylePackId": "style.tech_creator",
                        "targetPlatform": "ig_reels",
                        "cleanSpeech": false
                    },
                    { "op": "cut_by_time", "startMs": 1000.0, "endMs": 2000.0 },
                    { "op": "cut_by_time", "startMs": 2000.4, "endMs": 3000.0 },
                    { "op": "add_zoom", "startMs": 3500.0, "endMs": 5500.0, "scale": 1.15 }
                ]
            }
        }),
        McpProfile::Lite,
    )
    .expect("run_reel_foundation + cuts + auto-focus add_zoom");
    let foundation_json: Value =
        serde_json::from_str(foundation_resp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(foundation_json["changeSummary"]["cuts"], 2);

    let bad_op_err = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": pkg_str,
                "operations": [{ "op": "nonexistent_op" }]
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("unknown op must fail");
    assert!(
        bad_op_err.contains("run_reel_foundation")
            && bad_op_err.contains("add_zoom")
            && bad_op_err.contains("trim_cut"),
        "unknown op error must list both delegated and direct ops: {bad_op_err}"
    );

    let bad_easing_err = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": pkg_str,
                "operations": [{
                    "op": "add_zoom",
                    "startMs": 3500.0,
                    "endMs": 5000.0,
                    "scale": 1.15,
                    "easing": "ease_out"
                }]
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("unknown easing must fail");
    assert!(
        bad_easing_err.contains("ease_in_out_cubic")
            && bad_easing_err.contains("smooth_spring")
            && bad_easing_err.contains("linear"),
        "easing error must list valid values: {bad_easing_err}"
    );

    let bad_arg_err = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": pkg_str,
                "operations": [{
                    "op": "add_zoom",
                    "startMs": 3500.0,
                    "endMs": 5000.0,
                    "zz": 1
                }]
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("unknown arg must fail");
    assert!(
        bad_arg_err.contains("allowed:") && bad_arg_err.contains("`easing`"),
        "unknown arg error must list allowed fields: {bad_arg_err}"
    );

    // 4. Issue #11: `get_transcript(detail: "cuts")` returns ms (`startMs`/`endMs`/`durationMs`),
    //    and `trim_cut` supports single-bound updates + <=2ms rounding adjacency tolerance!
    let cuts_resp = call_tool_for_profile(
        &json!({
            "name": "get_transcript",
            "arguments": { "project": project_key, "detail": "cuts" }
        }),
        McpProfile::Lite,
    )
    .expect("get_transcript cuts");
    let cuts_json: Value =
        serde_json::from_str(cuts_resp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cuts_json["unit"], "ms");
    let rows = cuts_json["rows"].as_array().expect("cuts rows");
    assert_eq!(rows.len(), 2);
    let cut1_id = rows[0]["id"].as_str().unwrap().to_owned();
    let cut2_id = rows[1]["id"].as_str().unwrap().to_owned();
    assert!(rows[0]["startMs"].as_f64().unwrap() < 1500.0);
    assert!(rows[0]["endMs"].as_f64().unwrap() <= 2100.0);
    assert!(rows[0].get("range").is_none(), "no raw flicks range object");

    // Trim only `endMs` on cut 1 to `2001.0` (0.6ms past cut 2's 2000.4ms start -> clamps cleanly!)
    // and trim only `startMs` on cut 2 to `2100.0` (preserving cut 2's endMs!).
    let trim_resp = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": project_key,
                "label": "Single-bound trim_cut with rounding tolerance",
                "operations": [
                    { "op": "trim_cut", "cutId": cut1_id, "endMs": 2001.0 },
                    { "op": "trim_cut", "cutId": cut2_id, "startMs": 2100.0 }
                ]
            }
        }),
        McpProfile::Lite,
    )
    .expect("single-bound trim_cut with rounding tolerance must succeed");
    let trim_json: Value =
        serde_json::from_str(trim_resp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(trim_json["mutated"], true);

    // Genuine >2ms overlap still fails cleanly!
    let overlap_err = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": project_key,
                "operations": [
                    { "op": "trim_cut", "cutId": cut1_id, "endMs": 2250.0 }
                ]
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("genuine >2ms overlap must still fail");
    assert!(
        overlap_err.contains("overlaps"),
        "expected overlap error: {overlap_err}"
    );

    // Sub-frame sliver trim is rejected cleanly (1-frame floor), and `patch_element(target: "cut")`
    // forwards `startMs`/`endMs` to `trim_cut`!
    let sliver_err = call_tool_for_profile(
        &json!({
            "name": "apply_project_edits",
            "arguments": {
                "project": project_key,
                "operations": [
                    { "op": "trim_cut", "cutId": cut1_id, "startMs": 1000.0, "endMs": 1005.0 }
                ]
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("sub-frame sliver trim_cut must fail");
    assert!(
        sliver_err.contains("one video frame"),
        "expected 1-frame floor error: {sliver_err}"
    );

    let patch_cut = call_tool_for_profile(
        &json!({
            "name": "patch_element",
            "arguments": {
                "project": project_key,
                "target": "cut",
                "id": cut1_id,
                "patch": { "endMs": 1800.0 }
            }
        }),
        McpProfile::Lite,
    )
    .expect("patch_element target=cut with endMs");
    assert!(
        patch_cut["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("trim_cut")
    );

    set_lite_active_project_file_override(None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lite34_pause_cut_word_protection_contextual_fillers_and_quick_preview_path() {
    use ugli_core::{
        audio::silence::SilenceMap,
        captions,
        model::{
            cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
            piece::PieceAddress,
            word::Word,
        },
        rules::{self, Rules},
        time::{Time, TimeRange},
    };

    let ms = |m: i64| Time((m * FLICKS_PER_SECOND) / 1000);
    let src = common::source(0, ms(8000).0);
    let sid = src.id;
    let mut proj = Project::new("Pause & Filler Protection".into(), "en".into());
    proj.add_source(src.clone()).unwrap();
    let mut doc = Document::empty(proj);
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };

    // Sentence-initial "Want" (1100..1450ms, soft leading onset 1100..1220ms) + fluent
    // conjunction "So before your next call" + unambiguous "um" + isolated hesitant "so".
    doc.words = vec![
        Word::new(
            "Want".into(),
            TimeRange::new(ms(1100), ms(1450)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "to".into(),
            TimeRange::new(ms(1470), ms(1600)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "look".into(),
            TimeRange::new(ms(1620), ms(1900)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "sharp?".into(),
            TimeRange::new(ms(1920), ms(2300)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "So".into(),
            TimeRange::new(ms(2400), ms(2550)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "before".into(),
            TimeRange::new(ms(2580), ms(2900)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "your".into(),
            TimeRange::new(ms(2920), ms(3100)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "um".into(),
            TimeRange::new(ms(3150), ms(3350)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "call".into(),
            TimeRange::new(ms(3400), ms(3700)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "so".into(),
            TimeRange::new(ms(4200), ms(4400)).unwrap(),
            sid,
            piece,
        ),
        Word::new(
            "try".into(),
            TimeRange::new(ms(5000), ms(5300)).unwrap(),
            sid,
            piece,
        ),
    ];
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &doc.words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;

    // 1. Issue #8a: `rules::pauses_with_words` must NEVER overlap normal spoken word "Want"
    // even when acoustic silence stretches slightly past its soft onset (0..1220ms).
    let mut loudness = vec![-20.0_f32; 800];
    loudness[0..122].fill(-65.0);
    let silence = SilenceMap {
        duration: ms(8000),
        loudness_dbfs: loudness,
        vad_speech_prob: Vec::new(),
        speech_level_dbfs: -20.0,
        ranges: vec![TimeRange::new(ms(0), ms(1220)).unwrap()],
    };
    let fast_rules = Rules {
        pause_threshold: ms(300),
        pause_left: ms(120),
        safety_gap: ms(60),
        minimum_cut: ms(120),
        ..Rules::default()
    };
    let pause_cuts = rules::pauses_with_words(&src, &silence, &fast_rules, &doc.words);
    assert!(
        !pause_cuts.is_empty(),
        "expected leading pause cut before 'Want'"
    );
    for c in &pause_cuts {
        assert!(
            c.range.end() <= ms(1100),
            "pause cut end {:?}ms must stay strictly before 'Want' start (1100ms)",
            c.range.end().as_seconds_f64() * 1000.0
        );
    }

    // 2. Issue #8b: Even if a cut trims <50% of a word's leading edge (0..1200ms on "Want"
    // 1100..1450ms -> 28.5% trimmed), BOTH `get_cut_transcript` and `captions::cues` KEEP "Want"!
    let edge_cut = Cut::new(
        sid,
        TimeRange::new(ms(0), ms(1200)).unwrap(),
        CutReason::Pause,
        CutOrigin::Rule,
        Confidence::Sure,
    );
    let edge_ids = doc.cuts.add(edge_cut).unwrap();
    for id in edge_ids {
        doc.cuts.set_status(id, CutStatus::Approved).unwrap();
    }

    let tx_out = tools::execute_on_document(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({ "includeCut": false }),
    )
    .expect("get_cut_transcript kept");
    let kept_words = tx_out.payload["words"].as_array().unwrap();
    assert_eq!(kept_words[0]["text"], "Want");
    assert_eq!(kept_words[0]["cut"], false);
    assert!(
        kept_words[0]["editedStartMs"].is_number() && kept_words[0]["editedEndMs"].is_number(),
        "edge-trimmed kept word must retain edited timestamps: {}",
        kept_words[0]
    );

    let cues = captions::cues(&doc);
    let kept_caption_text: String = cues
        .iter()
        .filter(|c| !c.removed)
        .flat_map(|c| c.lines.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        kept_caption_text.contains("Want"),
        "captions::cues must keep edge-trimmed word 'Want': {kept_caption_text}"
    );

    // 3. Issue #9: Fluent conjunction "So" (before "before", 30ms gap) is NOT a filler, while
    // unambiguous "um" and pause-isolated "so" (600ms gap before "try") ARE fillers!
    let fillers_out = tools::execute_on_document(
        &mut doc,
        1,
        "get_cut_transcript",
        &json!({ "includeCut": false, "onlyFillers": true }),
    )
    .expect("onlyFillers");
    let filler_texts: Vec<&str> = fillers_out.payload["words"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["text"].as_str())
        .collect();
    assert!(
        filler_texts.contains(&"um"),
        "expected 'um' in fillers: {filler_texts:?}"
    );
    assert!(
        filler_texts.contains(&"so"),
        "expected pause-isolated 'so' in fillers: {filler_texts:?}"
    );
    assert!(
        !filler_texts.contains(&"So"),
        "fluent conjunction 'So' before 'before' must NOT be flagged as filler: {filler_texts:?}"
    );

    // 4. Issue #14: `export_media(action: "quick_preview")` validates `path` via SandboxPolicy!
    let _guard = ACTIVE_FILE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("lite34-preview-path");
    let active_hint_file = dir.join("lite_active_project.json");
    set_lite_active_project_file_override(Some(active_hint_file));
    let pkg_path = dir.join("preview_path_test.ugli");
    project::save(&pkg_path, &doc).expect("save doc");
    let bad_path_err = call_tool_for_profile(
        &json!({
            "name": "export_media",
            "arguments": {
                "action": "quick_preview",
                "project": pkg_path.to_string_lossy(),
                "path": "/etc/passwd.mp4"
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("quick_preview outside sandbox must fail fast");
    assert!(
        !bad_path_err.is_empty(),
        "expected sandbox error on unapproved quick_preview path"
    );

    // Also verify `SandboxPolicy::validate_preview_output_path` directly (valid .mp4/.webm,
    // source-media collision rejection, and `.ugli` package interior rejection), plus format/ext mismatch.
    let policy = ugli_core::tools::security::SandboxPolicy {
        approved_roots: vec![dir.clone()],
        read_only_roots: vec![dir.clone()],
        enforce_roots: true,
    };
    let ok_mp4 = dir.join("preview-check.mp4");
    let ok_webm = dir.join("preview-check.webm");
    assert!(
        policy
            .validate_preview_output_path(&ok_mp4.to_string_lossy(), &[])
            .is_ok()
    );
    assert!(
        policy
            .validate_preview_output_path(&ok_webm.to_string_lossy(), &[])
            .is_ok()
    );
    assert!(
        policy
            .validate_preview_output_path(&ok_mp4.to_string_lossy(), std::slice::from_ref(&ok_mp4))
            .is_err(),
        "source collision must be rejected"
    );
    assert!(
        policy
            .validate_preview_output_path(&pkg_path.join("inside.mp4").to_string_lossy(), &[],)
            .is_err(),
        "writing preview inside .ugli package must be rejected"
    );
    let mismatch_err = call_tool_for_profile(
        &json!({
            "name": "export_media",
            "arguments": {
                "action": "quick_preview",
                "project": pkg_path.to_string_lossy(),
                "path": ok_webm.to_string_lossy(),
                "format": "mp4"
            }
        }),
        McpProfile::Lite,
    )
    .expect_err("format/extension mismatch must fail fast");
    assert!(
        mismatch_err.contains("does not match"),
        "expected format/ext mismatch error: {mismatch_err}"
    );

    set_lite_active_project_file_override(None);
    let _ = fs::remove_dir_all(&dir);
}
