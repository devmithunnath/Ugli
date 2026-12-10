use serde_json::json;
use std::path::PathBuf;
use ugli_core::{
    captions,
    model::{
        SourceId,
        piece::PieceAddress,
        project::{Project, ProjectCanvas},
        source::{Fingerprint, Source},
        word::Word,
    },
    project::Document,
    time::{FLICKS_PER_SECOND, FrameRate, Time, TimeRange},
    tools::{self, ToolContext},
};

fn make_source(order: u32, secs: i64) -> Source {
    let duration = Time(secs * FLICKS_PER_SECOND);
    Source {
        id: SourceId::new(),
        order,
        path: PathBuf::from("/tmp/batch6-e2e-fixture.mp4"),
        file_fingerprint: Fingerprint {
            size_bytes: 2048,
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
fn batch6_end_to_end_batches_1_through_6_split_transition_anchored_sfx_motion_v2_kinetic_captions_and_outro_slate()
 {
    let mut p = Project::new("Batch 6 Full Native E2E".into(), "natural".into());
    p.canvas = ProjectCanvas::Vertical9x16;
    let src = make_source(0, 14);
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);

    // 10 spoken words across 10 seconds (would be 1-2 long blocks in default mode, but <=3 words/cue in kinetic mode!)
    let spoken = [
        ("Welcome", 500, 1000),
        ("to", 1050, 1300),
        ("native", 1350, 1850),
        ("editing", 1900, 2500),
        ("inside", 2600, 3100),
        ("Ugli", 3150, 3650),
        ("with", 4200, 4600),
        ("kinetic", 4650, 5200),
        ("captions", 5250, 5950),
        ("live!", 6000, 6700),
    ];
    let mut raw_words = Vec::new();
    for (idx, (text, a_ms, b_ms)) in spoken.iter().enumerate() {
        raw_words.push(
            Word::new(
                (*text).into(),
                TimeRange::new(
                    Time(*a_ms * FLICKS_PER_SECOND / 1000),
                    Time(*b_ms * FLICKS_PER_SECOND / 1000),
                )
                .unwrap(),
                sid,
                PieceAddress {
                    source_order: 0,
                    index: idx as u32,
                },
            )
            .with_recognition(None, Some(980)),
        );
    }
    let built =
        ugli_core::transcribe::sentences::build(doc.project.sources(), &raw_words, &[]).unwrap();
    doc.words = built.words;
    doc.sentences = built.sentences;
    let original_word_texts: Vec<String> = doc.words.iter().map(|w| w.text.clone()).collect();

    let ctx = ToolContext::default();
    let mut rev = 0u64;

    // Step 1 (Batch 3): Blade split at 6000ms -> Seam 0 (`seamKind: "split"`) + `zoom_in` (300ms)
    tools::execute_with_context(
        &mut doc,
        rev,
        "split_clip",
        &json!({ "sourceId": sid_str, "atMs": 6000 }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    tools::execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 0, "kind": "zoom_in", "durationMs": 300 }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    // Step 2 (Batch 4): Seam-anchored `sfx_whip_pan` locked to Seam 0 (`offsetMs: -100`)
    let whip = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_whip_pan",
            "anchor": { "kind": "seam", "seamIndex": 0, "offsetMs": -100 }
        }),
        &ctx,
    )
    .unwrap();
    assert_eq!(whip.payload["audioClip"]["resolvedStartMs"], 5600.0); // (6000 - 300) - 100
    rev += 1;

    // Step 3 (Batch 6): Enable kinetic 3-word captions with active word highlight in Pulp #FF5500!
    tools::execute_with_context(
        &mut doc,
        rev,
        "set_captions_enabled",
        &json!({ "enabled": true }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    tools::execute_with_context(
        &mut doc,
        rev,
        "set_caption_style",
        &json!({
            "style": {
                "preset": "bold",
                "position": "bottom",
                "maxWordsPerCue": 3,
                "activeWordHighlight": true,
                "highlightColor": "#FF5500",
                "highlightStyle": "scale_pop"
            }
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    // Verify non-destructive kinetic re-chunking: EVERY caption cue has <= 3 words, visual highlight enabled,
    // and underlying transcript words are 100% untouched!
    let cues = captions::cues(&doc);
    assert!(
        cues.len() >= 4,
        "10 words capped at 3 words/cue must produce >= 4 cues, got {}",
        cues.len()
    );
    for cue in &cues {
        assert!(
            cue.words.len() <= 3,
            "Kinetic caption cue `{}` exceeded maxWordsPerCue=3 ({} words)",
            cue.id,
            cue.words.len()
        );
    }
    assert_eq!(doc.captions.style.max_words_per_cue, Some(3));
    assert!(doc.captions.style.active_word_highlight);
    assert_eq!(doc.captions.style.highlight_color, "#FF5500");
    assert_eq!(doc.captions.style.highlight_style, "scale_pop");
    assert_eq!(
        doc.captions.visuals.style.as_ref().map(|a| a.highlight),
        Some(true)
    );
    assert_eq!(
        doc.words.iter().map(|w| w.text.clone()).collect::<Vec<_>>(),
        original_word_texts,
        "Kinetic caption chunking must never mutate the underlying transcript"
    );

    // Step 4 (Batch 5): Aspect- & caption-aware `apply_animation_template` (`9:16` auto -> top safe zone!)
    // + custom `MotionScene` v2 CTA card via bare `{ scope, title, layers }`
    tools::execute_with_context(
        &mut doc,
        rev,
        "apply_animation_template",
        &json!({
            "template": "lower_third",
            "sourceId": sid_str,
            "startMs": 500,
            "endMs": 4000,
            "title": "Mithun Nath",
            "subtitle": "Founder, Ugli",
            "placement": "auto"
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    tools::execute_with_context(
        &mut doc,
        rev,
        "set_clip_animation",
        &json!({
            "scope": { "source": sid_str, "start": 8 * FLICKS_PER_SECOND, "end": 12 * FLICKS_PER_SECOND },
            "title": "Outro CTA Card",
            "layers": [
                {
                    "name": "CTA Pill",
                    "kind": "pill",
                    "color": "#141416",
                    "border_color": "#FF5500",
                    "border_width": 2.0,
                    "corner_radius": 24.0,
                    "width": 0.76,
                    "height": 0.10,
                    "start": 0.0,
                    "end": 4.0,
                    "keys": [{"at": 0.0, "x": 0.5, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 0.94}]
                },
                {
                    "name": "CTA Label",
                    "kind": "text",
                    "text": "Download Ugli",
                    "color": "#FBE8C2",
                    "font_weight": 800,
                    "reveal": "wipe_right",
                    "width": 0.60,
                    "height": 0.05,
                    "start": 0.0,
                    "end": 4.0,
                    "keys": [{"at": 0.0, "x": 0.46, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
                },
                {
                    "name": "CTA Arrow",
                    "kind": "icon",
                    "icon_name": "arrow_right",
                    "color": "#FF5500",
                    "width": 0.06,
                    "height": 0.04,
                    "start": 0.0,
                    "end": 4.0,
                    "keys": [{"at": 0.0, "x": 0.80, "y": 0.14, "scale": 1.0, "rotation": 0.0, "opacity": 1.0}]
                }
            ]
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    // Step 5 (Batch 6): Add a 1.0s outro freeze-frame hold + 1.2s branded outro slate + transition onto slate + seam-anchored `sfx_chime`!
    let frz = tools::execute_with_context(
        &mut doc,
        rev,
        "add_freeze_frame",
        &json!({
            "sourceId": sid_str,
            "atMs": 13500,
            "durationMs": 1000,
            "position": "end"
        }),
        &ctx,
    )
    .unwrap();
    let frz_id = frz.payload["freezeFrame"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    rev += 1;

    let slate = tools::execute_with_context(
        &mut doc,
        rev,
        "add_slate_clip",
        &json!({
            "position": "end",
            "durationMs": 1200,
            "backgroundHex": "#141416",
            "gradientEndHex": "#1E1B24",
            "title": "UGLI",
            "subtitle": "Edit natively with AI",
            "accentHex": "#FF5500"
        }),
        &ctx,
    )
    .unwrap();
    let slate_id = slate.payload["slateClip"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    rev += 1;

    // Playable timeline now has 4 segments: Clip 0 (6s), Clip 1 (8s), Outro Freeze (1s), Outro Slate (1.2s) -> 3 seams!
    // Place a 250ms cross_dissolve on Seam 2 (entering Outro Slate) and anchor `sfx_chime` to Seam 2!
    tools::execute_with_context(
        &mut doc,
        rev,
        "set_transition",
        &json!({ "seamIndex": 2, "kind": "cross_dissolve", "durationMs": 250 }),
        &ctx,
    )
    .unwrap();
    rev += 1;

    let chime = tools::execute_with_context(
        &mut doc,
        rev,
        "add_audio_clip",
        &json!({
            "libraryId": "sfx_chime",
            "anchor": { "kind": "seam", "seamIndex": 2, "offsetMs": 0 }
        }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    // Seam 0 overlap = 300ms -> Clip0+Clip1 = 13700ms; + Outro Freeze 1000ms = 14700ms; Seam 2 overlap = 250ms -> xfadeOffset = 14450ms!
    assert_eq!(chime.payload["audioClip"]["resolvedStartMs"], 14450.0);

    // Verify summary durations: edited = 14000 + 1000 + 1200 = 16200ms; rendered = 16200 - (300 + 250) = 15650ms!
    let summary =
        tools::execute_with_context(&mut doc, rev, "get_project_summary", &json!({}), &ctx)
            .unwrap();
    assert_eq!(summary.payload["editedDurationMs"], 16200);
    assert_eq!(summary.payload["renderedDurationMs"], 15650);
    assert_eq!(summary.payload["counts"]["freezeFrames"], 1);
    assert_eq!(summary.payload["counts"]["slateClips"], 1);

    // Step 6: Closed-loop QA: BOTH verify_visual_composition AND verify_cut_seams pass with 0 findings!
    let qa_vis =
        tools::execute_with_context(&mut doc, rev, "verify_visual_composition", &json!({}), &ctx)
            .unwrap();
    assert_eq!(
        qa_vis.payload["remainingIssues"], 0,
        "Expected 0 visual issues across Batches 1-6: {}",
        qa_vis.payload["findings"]
    );
    let qa_seams =
        tools::execute_with_context(&mut doc, rev, "verify_cut_seams", &json!({}), &ctx).unwrap();
    assert_eq!(qa_seams.payload["remainingIssues"], 0);

    // Step 7: Verify update & delete for freeze_frame and slate_clip work cleanly
    tools::execute_with_context(
        &mut doc,
        rev,
        "update_freeze_frame",
        &json!({ "id": frz_id, "durationMs": 1500 }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    tools::execute_with_context(
        &mut doc,
        rev,
        "update_slate_clip",
        &json!({ "id": slate_id, "title": "SAMPLE TITLE" }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    assert_eq!(doc.project.freeze_frames[0].duration_ms, 1500);
    assert_eq!(
        doc.project.slate_clips[0].title.as_deref(),
        Some("SAMPLE TITLE")
    );

    tools::execute_with_context(
        &mut doc,
        rev,
        "delete_freeze_frame",
        &json!({ "id": frz_id }),
        &ctx,
    )
    .unwrap();
    rev += 1;
    tools::execute_with_context(
        &mut doc,
        rev,
        "delete_slate_clip",
        &json!({ "id": slate_id }),
        &ctx,
    )
    .unwrap();
    assert!(doc.project.freeze_frames.is_empty());
    assert!(doc.project.slate_clips.is_empty());
}
