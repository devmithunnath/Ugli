mod common;
use serde_json::json;
use std::path::Path;
use ugli_core::{
    model::project::{Project, ProjectCanvas},
    project::Document,
    time::FLICKS_PER_SECOND,
    tools::{self, ToolContext},
};

fn ctx(cache: &Path) -> ToolContext<'_> {
    ToolContext {
        cache_root: Some(cache),
        ..Default::default()
    }
}

#[test]
fn portrait_9x16_templates_are_strictly_gated_off_landscape_16x9_projects() {
    let cache = std::env::temp_dir().join(format!("ugli-gate-{}", uuid::Uuid::now_v7()));
    let c = ctx(&cache);

    // 1. Landscape 16:9 project -> list_video_templates returns 0 9:16 templates and plan/apply/compose reject cleanly
    let mut p16 = Project::with_canvas(
        "Landscape Demo".into(),
        "natural".into(),
        ProjectCanvas::Landscape16x9,
    );
    p16.add_source(common::source(0, 12 * FLICKS_PER_SECOND))
        .unwrap();
    let mut doc16 = Document::empty(p16);

    let list16 =
        tools::execute_with_context(&mut doc16, 0, "list_video_templates", &json!({}), &c).unwrap();
    assert_eq!(list16.payload["isPortrait9x16"], false);
    assert_eq!(list16.payload["projectAspectRatio"], "16:9");
    assert_eq!(list16.payload["count"].as_u64().unwrap(), 0);

    let plan_err = tools::execute_with_context(
        &mut doc16,
        0,
        "plan_video_template",
        &json!({ "templateId": "before_after" }),
        &c,
    )
    .unwrap_err();
    assert!(
        plan_err.message.contains("9:16 portrait"),
        "expected 9:16 canvas mismatch error, got: {plan_err:?}"
    );

    let compose_err = tools::execute_with_context(
        &mut doc16,
        0,
        "compose_video_templates",
        &json!({ "blocks": [{ "templateId": "before_after" }] }),
        &c,
    )
    .unwrap_err();
    assert!(compose_err.message.contains("9:16 portrait"));
    assert!(doc16.project.applied_templates.is_empty());

    // 2. Switch project canvas to Vertical9x16 -> 9:16 templates become available immediately!
    doc16.project.set_canvas(ProjectCanvas::Vertical9x16);
    let list9 =
        tools::execute_with_context(&mut doc16, 0, "list_video_templates", &json!({}), &c).unwrap();
    assert_eq!(list9.payload["isPortrait9x16"], true);
    assert_eq!(list9.payload["projectAspectRatio"], "9:16");
    assert!(list9.payload["count"].as_u64().unwrap() >= 16);
    let listed = list9.payload["templates"].as_array().unwrap();
    // First 21 (13 curated + 8 native portrait styles) are non-legacy; last 3 are deprioritized legacy templates
    assert_eq!(listed.len(), 24);
    assert!(listed[..21].iter().all(|t| t["isLegacy"] == false));
    assert!(listed[21..].iter().all(|t| t["isLegacy"] == true));
}

#[test]
fn compose_hook_body_closing_and_look_then_swap_hook_and_remove_look() {
    let cache = std::env::temp_dir().join(format!("ugli-compose-{}", uuid::Uuid::now_v7()));
    let c = ctx(&cache);

    let mut p = Project::with_canvas(
        "9:16 Composable Reel".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    p.add_source(common::source(0, 15 * FLICKS_PER_SECOND))
        .unwrap();
    p.add_source(common::source(1, 15 * FLICKS_PER_SECOND))
        .unwrap();
    let mut doc = Document::empty(p);

    // Compose Hook + Body + Closing + Look in one atomic call
    let composed = tools::execute_with_context(
        &mut doc,
        0,
        "compose_video_templates",
        &json!({
            "blocks": [
                { "templateId": "bw_to_color_snap", "hookTitle": "WATCH THIS" },
                { "templateId": "beat_sync_strobe" },
                { "templateId": "stat_reveal_card" },
                { "templateId": "dark_gym_cinema" }
            ]
        }),
        &c,
    )
    .unwrap();
    assert!(composed.mutated);
    assert_eq!(doc.project.applied_templates.len(), 4);
    assert!(!doc.project.timed_texts.is_empty());
    assert!(!doc.project.color_grades.is_empty());
    assert!(
        doc.project
            .audio_clips
            .iter()
            .any(|a| a.library_id.as_deref() == Some("sfx_camera_click"))
    );
    assert!(
        doc.project
            .audio_clips
            .iter()
            .any(|a| a.library_id.as_deref() == Some("sfx_metal_hit"))
    );

    // Swap just the Hook block -> Body, Closing, and Look remain intact!
    let hook_block_id = doc.project.applied_templates[0].block_id.clone();
    let look_block_id = doc.project.applied_templates[3].block_id.clone();
    let swapped = tools::execute_with_context(
        &mut doc,
        1,
        "swap_template_block",
        &json!({
            "blockId": hook_block_id,
            "newTemplateId": "gesture_word_pop",
            "hookTitle": "STOP SCROLLING"
        }),
        &c,
    )
    .unwrap();
    assert!(swapped.mutated);
    assert_eq!(doc.project.applied_templates.len(), 4);
    assert!(
        doc.project
            .applied_templates
            .iter()
            .any(|b| b.template_id == "gesture_word_pop")
    );
    assert!(
        !doc.project
            .applied_templates
            .iter()
            .any(|b| b.template_id == "bw_to_color_snap")
    );
    assert!(
        doc.project
            .applied_templates
            .iter()
            .any(|b| b.template_id == "beat_sync_strobe")
    );

    // Remove just the Look block -> grades removed, Hook/Body/Closing remain!
    let removed = tools::execute_with_context(
        &mut doc,
        2,
        "remove_template_block",
        &json!({ "blockId": look_block_id }),
        &c,
    )
    .unwrap();
    assert!(removed.mutated);
    assert_eq!(doc.project.applied_templates.len(), 3);
    assert!(doc.project.color_grades.is_empty());

    // Bento 5-panel grid template creates 5 rounded MediaOverlay cards
    let mut bento_p = Project::with_canvas(
        "Bento Collage".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    bento_p
        .add_source(common::source(0, 10 * FLICKS_PER_SECOND))
        .unwrap();
    let mut bento_doc = Document::empty(bento_p);
    tools::execute_with_context(
        &mut bento_doc,
        0,
        "apply_video_template",
        &json!({ "templateId": "bento_vibe_grid" }),
        &c,
    )
    .unwrap();
    assert_eq!(bento_doc.project.media_overlays.len(), 5);
}

#[test]
fn standalone_hook_and_closing_preserve_full_recording_and_never_duplicate_split_captions() {
    use ugli_core::{
        captions::cues as build_cues,
        cutlist::kept::kept_ranges_for_project,
        model::{
            piece::PieceAddress,
            word::{Sentence, Word},
        },
        time::{Time, TimeRange},
    };

    let cache = std::env::temp_dir().join(format!("ugli-hook-preserve-{}", uuid::Uuid::now_v7()));
    let c = ctx(&cache);

    let mut p = Project::with_canvas(
        "24s Recording".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    let src = common::source(0, 24 * FLICKS_PER_SECOND);
    let sid = src.id;
    let sid_str = sid.as_uuid().to_string();
    p.add_source(src).unwrap();
    let mut doc = Document::empty(p);
    doc.captions.enabled = true;

    // Add a sentence "Hello, this is Mithun." spanning the 1.40s bw_to_color_snap boundary
    let piece = PieceAddress {
        source_order: 0,
        index: 0,
    };
    let word_specs = [
        ("Hello,", 700_i64, 1_100_i64),
        ("this", 1_100, 1_350),
        ("is", 1_450, 1_750),
        ("Mithun.", 1_750, 2_250),
    ];
    for (text, ms0, ms1) in word_specs {
        doc.words.push(Word::new(
            text.into(),
            TimeRange::new(
                Time(ms0 * (FLICKS_PER_SECOND / 1000)),
                Time(ms1 * (FLICKS_PER_SECOND / 1000)),
            )
            .unwrap(),
            sid,
            piece,
        ));
    }
    let sentence = Sentence::from_words(1, &doc.words, 0, doc.words.len()).unwrap();
    doc.sentences.push(sentence);

    // Add 6.3s of approved silence cuts (0..700ms, 2250..2850ms, 10000..15000ms)
    for (rev, (ms0, ms1)) in [(0_i64, 700_i64), (2_250, 2_850), (10_000, 15_000)]
        .into_iter()
        .enumerate()
    {
        tools::execute_with_context(
            &mut doc,
            rev as u64,
            "cut_by_time",
            &json!({
                "sourceId": sid_str,
                "startMs": ms0,
                "endMs": ms1,
                "reason": "pause",
                "approve": true
            }),
            &c,
        )
        .unwrap();
    }

    // 1. Apply standalone Hook (`bw_to_color_snap`) -> MUST preserve full ~17.7s edited timeline!
    let applied = tools::execute_with_context(
        &mut doc,
        3,
        "apply_video_template",
        &json!({ "templateId": "bw_to_color_snap" }),
        &c,
    )
    .unwrap();
    assert!(applied.mutated);

    let kept = kept_ranges_for_project(&doc.project, &doc.cuts).unwrap();
    let edited_sec: f64 = kept
        .iter()
        .map(|k| k.range.duration().0 as f64 / FLICKS_PER_SECOND as f64)
        .sum();
    assert!(
        edited_sec > 17.0 && edited_sec < 18.2,
        "Expected full ~17.7s edited recording preserved after Hook, got {edited_sec:.2}s (instances={:?})",
        doc.project.sequence_instances
    );
    assert!(
        doc.project
            .sequence_instances
            .iter()
            .any(|i| i.role.as_deref() == Some("body_continuation")
                && i.end_flicks == 24 * FLICKS_PER_SECOND),
        "Expected body_continuation covering remainder through 24s"
    );

    // Captions split at the 1.40s Hook seam MUST NOT duplicate the full sentence text across both clips
    let built_cues = build_cues(&doc);
    let non_empty_cues: Vec<String> = built_cues
        .iter()
        .filter(|c| !c.removed)
        .map(|c| c.lines.join(" "))
        .collect();
    assert!(
        !non_empty_cues.is_empty(),
        "Expected surviving cues across Hook split"
    );
    assert_eq!(
        non_empty_cues
            .iter()
            .filter(|t| t.as_str() == "Hello, this is Mithun.")
            .count(),
        0,
        "Split caption must not repeat full sentence text verbatim on both sides: {non_empty_cues:?}"
    );
    let joined_words = non_empty_cues.join(" ");
    assert_eq!(joined_words, "Hello, this is Mithun.");

    // 2. Swap Hook -> `gesture_word_pop` -> full ~17.7s recording stays intact
    let hook_block_id = doc.project.applied_templates[0].block_id.clone();
    tools::execute_with_context(
        &mut doc,
        1,
        "swap_template_block",
        &json!({
            "blockId": hook_block_id,
            "newTemplateId": "gesture_word_pop",
            "hookTitle": "WATCH THIS"
        }),
        &c,
    )
    .unwrap();
    let kept_after_swap = kept_ranges_for_project(&doc.project, &doc.cuts).unwrap();
    let edited_after_swap: f64 = kept_after_swap
        .iter()
        .map(|k| k.range.duration().0 as f64 / FLICKS_PER_SECOND as f64)
        .sum();
    assert!(
        edited_after_swap > 17.0,
        "Swapping Hook must preserve full recording, got {edited_after_swap:.2}s"
    );

    // 3. Remove Hook -> returns cleanly to chronological mode with full ~17.7s recording
    let swapped_id = doc.project.applied_templates[0].block_id.clone();
    tools::execute_with_context(
        &mut doc,
        2,
        "remove_template_block",
        &json!({ "blockId": swapped_id }),
        &c,
    )
    .unwrap();
    assert!(doc.project.sequence_instances.is_empty());

    // 4. Standalone Closing (`stat_reveal_card`) preserves recording prefix before the closing card
    let mut p_close = Project::with_canvas(
        "24s Closing".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    p_close
        .add_source(common::source(0, 24 * FLICKS_PER_SECOND))
        .unwrap();
    let mut doc_close = Document::empty(p_close);
    tools::execute_with_context(
        &mut doc_close,
        0,
        "apply_video_template",
        &json!({ "templateId": "stat_reveal_card" }),
        &c,
    )
    .unwrap();
    let kept_close = kept_ranges_for_project(&doc_close.project, &doc_close.cuts).unwrap();
    let edited_close: f64 = kept_close
        .iter()
        .map(|k| k.range.duration().0 as f64 / FLICKS_PER_SECOND as f64)
        .sum();
    assert!(
        (edited_close - 24.0).abs() < 0.25,
        "Standalone Closing must preserve full 24s recording, got {edited_close:.2}s"
    );

    // 5. Composing Hook + Look (no Body/FullReel) also preserves full 24s recording
    let mut p_hl = Project::with_canvas(
        "24s Hook+Look".into(),
        "natural".into(),
        ProjectCanvas::Vertical9x16,
    );
    p_hl.add_source(common::source(0, 24 * FLICKS_PER_SECOND))
        .unwrap();
    let mut doc_hl = Document::empty(p_hl);
    tools::execute_with_context(
        &mut doc_hl,
        0,
        "compose_video_templates",
        &json!({
            "blocks": [
                { "templateId": "bw_to_color_snap" },
                { "templateId": "dark_gym_cinema" }
            ]
        }),
        &c,
    )
    .unwrap();
    let kept_hl = kept_ranges_for_project(&doc_hl.project, &doc_hl.cuts).unwrap();
    let edited_hl: f64 = kept_hl
        .iter()
        .map(|k| k.range.duration().0 as f64 / FLICKS_PER_SECOND as f64)
        .sum();
    assert!(
        (edited_hl - 24.0).abs() < 0.25,
        "Hook + Look compose must preserve full 24s recording, got {edited_hl:.2}s"
    );
}
