//! Unified Local Rust/DSP Physics Engine (Ugli 0.7.0 Split-Brain Architecture).
//!
//! Deterministic, sub-second audio/video physics runs strictly in local Rust/DSP —
//! never delegated to slow, imprecise LLM guesswork:
//! 1. Acoustic speech-edge snapping & silence coalescing
//! 2. Residual dead-air gap cleanup
//! 3. Cut-seam loudness/word-clipping auto-repair
//! 4. Click-cluster zoom trajectory solving
//! 5. Smart camera/screen layout solving
//! 6. Broadcast voice polish & LUFS loudness targeting
//! 7. Visual overlap, PIP occlusion, contrast & safe-margin geometry solving
use crate::{
    model::audio_mix::VoicePolishSettings,
    project::Document,
    rules::coalesce::absorb_adjacent_silence,
    tools::{self, ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec, verify},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Instant;

/// Controls which deterministic local DSP passes execute inside [`run_physics_pass`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicsOptions {
    /// Coalesce adjacent unprotected cuts and absorb surrounding wordless silence.
    #[serde(default = "default_true")]
    pub snap_and_coalesce_cuts: bool,
    /// Trim leftover residual silence gaps above `max_residual_ms` down to `keep_margin_ms`.
    #[serde(default = "default_true")]
    pub cleanup_residual_gaps: bool,
    /// Max residual silence allowed before trimming (ms).
    #[serde(default = "default_max_residual_ms")]
    pub max_residual_ms: i64,
    /// Breathing room kept around speech during residual gap cleanup (ms).
    #[serde(default = "default_keep_margin_ms")]
    pub keep_margin_ms: i64,
    /// Audit and auto-repair clipped words and hot acoustic splice edges.
    #[serde(default = "default_true")]
    pub repair_cut_seams: bool,
    /// Acoustic search radius in ms when repairing hot cut splices.
    #[serde(default = "default_snap_window_ms")]
    pub snap_window_ms: i64,
    /// Generate smooth click-cluster zoom trajectories from mouse telemetry.
    #[serde(default)]
    pub solve_zoom_trajectories: bool,
    /// Generate non-occluding camera/screen layouts from mouse telemetry.
    #[serde(default)]
    pub solve_auto_layouts: bool,
    /// Enable broadcast studio voice polish & LUFS loudness normalization.
    #[serde(default)]
    pub apply_voice_polish: bool,
    /// Target loudness in LUFS (`-24.0..=-10.0`, default `-14.0` YouTube / `-16.0` Podcast).
    #[serde(default = "default_target_lufs")]
    pub voice_polish_target_lufs: f64,
    /// Repair PIP occlusion, unsafe 16:9/9:16 text margins, low-contrast text, and overlapping titles.
    #[serde(default = "default_true")]
    pub solve_overlap_geometry: bool,
    /// Optional source UUID filter (`None` applies to all non-excluded sources).
    #[serde(default)]
    pub source_id: Option<String>,
}

fn default_true() -> bool {
    true
}
fn default_max_residual_ms() -> i64 {
    450
}
fn default_keep_margin_ms() -> i64 {
    120
}
fn default_snap_window_ms() -> i64 {
    80
}
fn default_target_lufs() -> f64 {
    -14.0
}

impl Default for PhysicsOptions {
    fn default() -> Self {
        Self::post_director()
    }
}

impl PhysicsOptions {
    /// Automatic post-Director physics enforcement: tightens acoustic cut seams,
    /// residual dead air, and visual overlap/margin geometry without adding unrequested
    /// creative layers (zooms, layouts, or voice polish).
    pub fn post_director() -> Self {
        Self {
            snap_and_coalesce_cuts: true,
            cleanup_residual_gaps: true,
            max_residual_ms: default_max_residual_ms(),
            keep_margin_ms: default_keep_margin_ms(),
            repair_cut_seams: true,
            snap_window_ms: default_snap_window_ms(),
            solve_zoom_trajectories: false,
            solve_auto_layouts: false,
            apply_voice_polish: false,
            voice_polish_target_lufs: default_target_lufs(),
            solve_overlap_geometry: true,
            source_id: None,
        }
    }

    /// Full local DSP polish pass: acoustic seams, click zooms, smart layouts,
    /// broadcast voice polish, and visual overlap geometry.
    pub fn full_polish() -> Self {
        Self {
            solve_zoom_trajectories: true,
            solve_auto_layouts: true,
            apply_voice_polish: true,
            ..Self::post_director()
        }
    }
}

/// Deterministic summary of every physical adjustment made by [`run_physics_pass`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicsPassReport {
    pub mutated: bool,
    pub elapsed_ms: u64,
    pub cuts_coalesced: usize,
    pub gaps_cleaned: usize,
    pub seams_repaired: usize,
    pub zooms_added: usize,
    pub layouts_added: usize,
    pub voice_polish_applied: bool,
    pub overlaps_repaired: usize,
    pub remaining_seam_issues: usize,
    pub remaining_visual_issues: usize,
    pub summary_pills: Vec<String>,
}

/// Canonical tool definition for invoking Ugli's local Rust/DSP physics engine.
pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "run_dsp_physics_pass".into(),
        description: "Run Ugli's deterministic sub-second Rust/DSP physics pass: acoustic speech-edge snapping & silence coalescing, residual gap cleanup, cut-seam repair, optional click-cluster zoom trajectories, smart layouts, broadcast voice polish (LUFS), and visual overlap/safe-margin geometry repair.".into(),
        read_only: false,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": { "type": "string", "description": "Optional source UUID filter" },
                "snapAndCoalesceCuts": { "type": "boolean", "description": "Coalesce adjacent unprotected cuts & absorb silence (default true)" },
                "cleanupResidualGaps": { "type": "boolean", "description": "Trim leftover dead-air gaps (default true)" },
                "maxResidualMs": { "type": "integer", "description": "Maximum allowed residual silence in ms (default 450)" },
                "keepMarginMs": { "type": "integer", "description": "Breathing room left around speech in ms (default 120)" },
                "repairCutSeams": { "type": "boolean", "description": "Audit and auto-repair clipped words & hot audio splices (default true)" },
                "snapWindowMs": { "type": "integer", "description": "Acoustic snap search radius in ms (default 80)" },
                "solveZoomTrajectories": { "type": "boolean", "description": "Generate click-cluster auto-zooms from mouse telemetry (default false)" },
                "solveAutoLayouts": { "type": "boolean", "description": "Generate non-occluding camera/screen layouts from telemetry (default false)" },
                "applyVoicePolish": { "type": "boolean", "description": "Enable broadcast studio voice polish & LUFS targeting (default false)" },
                "voicePolishTargetLufs": { "type": "number", "description": "Target integrated loudness in LUFS (-24.0..=-10.0, default -14.0)" },
                "solveOverlapGeometry": { "type": "boolean", "description": "Repair PIP occlusion, unsafe text margins, low contrast & overlapping titles (default true)" }
            },
            "additionalProperties": false
        }),
    }
}

/// Run the requested deterministic Rust/DSP physics stages atomically against `doc`.
///
/// Validates the complete resulting document before committing; on error, `doc` is unchanged.
pub fn run_physics_pass(
    doc: &mut Document,
    current_revision: u64,
    options: &PhysicsOptions,
    ctx: &ToolContext<'_>,
) -> ToolResult<PhysicsPassReport> {
    let started = Instant::now();
    let before_conversation = doc.conversation.clone();
    let mut working = doc.clone();
    let mut rev = current_revision;
    let mut report = PhysicsPassReport::default();

    // 1. Acoustic speech-edge silence coalescing on unprotected cuts
    if options.snap_and_coalesce_cuts {
        let rules = ctx.rules.clone().unwrap_or_default();
        for source in doc.project.sources() {
            let sid = source.id.as_uuid().to_string();
            if options.source_id.as_deref().is_some_and(|f| f != sid) {
                continue;
            }
            if working.cuts.excluded_sources().contains(&source.id) {
                continue;
            }
            let before: Vec<_> = working
                .cuts
                .for_source(source.id)
                .iter()
                .map(|c| (c.id, c.range, c.status))
                .collect();
            if before.is_empty() {
                continue;
            }
            let silence = verify::load_silence_for_source(&working, source.id, ctx);
            absorb_adjacent_silence(
                source,
                &mut working.cuts,
                &working.words,
                silence.as_deref(),
                &rules,
            );
            let after: Vec<_> = working
                .cuts
                .for_source(source.id)
                .iter()
                .map(|c| (c.id, c.range, c.status))
                .collect();
            if before != after {
                let changed = before
                    .iter()
                    .filter(|b| !after.contains(b))
                    .count()
                    .max(after.iter().filter(|a| !before.contains(a)).count())
                    .max(1);
                report.cuts_coalesced += changed;
                report.mutated = true;
            }
        }
    }

    // 2. Residual dead-air gap cleanup
    if options.cleanup_residual_gaps {
        let mut args = json!({
            "maxResidualMs": options.max_residual_ms,
            "keepMarginMs": options.keep_margin_ms,
        });
        if let Some(sid) = options.source_id.as_deref() {
            args["sourceId"] = json!(sid);
        }
        if let Ok(outcome) =
            tools::execute_with_context(&mut working, rev, "cleanup_residual_gaps", &args, ctx)
        {
            report.gaps_cleaned = outcome.payload["addedCuts"].as_u64().unwrap_or(0) as usize;
            if outcome.mutated {
                rev += 1;
                report.mutated = true;
            }
        }
    }

    // 3. Cut-seam acoustic splice & clipped-word auto-repair
    if options.repair_cut_seams {
        let mut args = json!({
            "autoRepair": true,
            "snapWindowMs": options.snap_window_ms,
        });
        if let Some(sid) = options.source_id.as_deref() {
            args["sourceId"] = json!(sid);
        }
        if let Ok(outcome) =
            tools::execute_with_context(&mut working, rev, "verify_cut_seams", &args, ctx)
        {
            report.seams_repaired = outcome.payload["repairedCount"].as_u64().unwrap_or(0) as usize;
            report.remaining_seam_issues =
                outcome.payload["remainingIssues"].as_u64().unwrap_or(0) as usize;
            if outcome.mutated {
                rev += 1;
                report.mutated = true;
            }
        }
    }

    // 4. Click-cluster zoom trajectory solver
    if options.solve_zoom_trajectories {
        let mut args = json!({});
        if let Some(sid) = options.source_id.as_deref() {
            args["sourceId"] = json!(sid);
        }
        if let Ok(outcome) =
            tools::execute_with_context(&mut working, rev, "generate_auto_zooms", &args, ctx)
        {
            report.zooms_added = outcome.payload["createdCount"].as_u64().unwrap_or(0) as usize;
            if outcome.mutated {
                rev += 1;
                report.mutated = true;
            }
        }
    }

    // 5. Smart camera/screen layout solver
    if options.solve_auto_layouts {
        let mut args = json!({});
        if let Some(sid) = options.source_id.as_deref() {
            args["sourceId"] = json!(sid);
        }
        if let Ok(outcome) =
            tools::execute_with_context(&mut working, rev, "generate_auto_layouts", &args, ctx)
            && outcome.mutated
        {
            report.layouts_added = outcome.payload["sectionCount"].as_u64().unwrap_or(0) as usize;
            rev += 1;
            report.mutated = true;
        }
    }

    // 6. Broadcast voice polish & LUFS targeting
    if options.apply_voice_polish {
        let target_lufs = if options.voice_polish_target_lufs.is_finite() {
            options.voice_polish_target_lufs.clamp(-24.0, -10.0)
        } else {
            -14.0
        };
        let desired = VoicePolishSettings {
            enabled: true,
            noise_reduction: 0.35,
            voice_isolation: true,
            target_lufs,
            true_peak_dbtp: -1.0,
            ..Default::default()
        };
        if working.project.voice_polish != desired {
            working.project.voice_polish = desired;
            report.voice_polish_applied = true;
            report.mutated = true;
        }
    }

    // 7. Visual overlap, PIP occlusion, contrast & safe-margin geometry solver
    if options.solve_overlap_geometry {
        let mut args = json!({ "autoRepair": true });
        if let Some(sid) = options.source_id.as_deref() {
            args["sourceId"] = json!(sid);
        }
        if let Ok(outcome) =
            tools::execute_with_context(&mut working, rev, "verify_visual_composition", &args, ctx)
        {
            report.overlaps_repaired =
                outcome.payload["repairedCount"].as_u64().unwrap_or(0) as usize;
            report.remaining_visual_issues =
                outcome.payload["remainingIssues"].as_u64().unwrap_or(0) as usize;
            if outcome.mutated {
                report.mutated = true;
            }
        }
    }

    if report.mutated {
        // Restore baseline conversation metadata so internal sub-pass tool calls never inject
        // duplicate intermediate `revisionHistory` snapshots; the outer tool transaction records
        // one clean atomic revision transition.
        working.conversation = before_conversation;
        working
            .validate()
            .map_err(|e| ToolError::invalid(format!("DSP physics pass validation failed: {e}")))?;
        working.captions.agent_revision = working.captions.agent_revision.saturating_add(1);
        *doc = working;
    }

    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report.summary_pills = build_summary_pills(&report, options);
    Ok(report)
}

fn build_summary_pills(report: &PhysicsPassReport, options: &PhysicsOptions) -> Vec<String> {
    let mut pills = Vec::new();
    let acoustic_fixes = report.cuts_coalesced + report.gaps_cleaned + report.seams_repaired;
    if acoustic_fixes > 0 {
        pills.push(if acoustic_fixes == 1 {
            "Snapped 1 seam".into()
        } else {
            format!("Snapped {acoustic_fixes} seams")
        });
    }
    if report.zooms_added > 0 {
        pills.push(if report.zooms_added == 1 {
            "1 auto zoom".into()
        } else {
            format!("{} auto zooms", report.zooms_added)
        });
    }
    if report.layouts_added > 0 {
        pills.push(format!("{} smart layouts", report.layouts_added));
    }
    if report.voice_polish_applied {
        pills.push(format!(
            "Voice polish ({:.0} LUFS)",
            options.voice_polish_target_lufs.clamp(-24.0, -10.0)
        ));
    }
    if report.overlaps_repaired > 0 {
        pills.push(if report.overlaps_repaired == 1 {
            "Fixed 1 overlap".into()
        } else {
            format!("Fixed {} overlaps", report.overlaps_repaired)
        });
    }
    if pills.is_empty() && report.remaining_seam_issues == 0 && report.remaining_visual_issues == 0
    {
        pills.push("DSP verified".into());
    }
    pills
}

/// Tool registry entrypoint for `run_dsp_physics_pass`.
pub fn execute_tool(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let options: PhysicsOptions = serde_json::from_value(args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid run_dsp_physics_pass arguments: {e}")))?;
    let report = run_physics_pass(doc, current_revision, &options, ctx)?;
    Ok(ToolOutcome {
        payload: json!({
            "revision": if report.mutated { current_revision + 1 } else { current_revision },
            "report": report,
        }),
        mutated: report.mutated,
        undo_label: "Run DSP physics pass".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::silence::{SilenceMap, WINDOW_FLICKS},
        model::{
            SourceId,
            cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
            piece::PieceAddress,
            project::{Project, ProjectCanvas},
            source::{Fingerprint, Source, SourceFraming},
            timed_text::{TextAlignment, TextFamily, TimedText, TimedTextStyle},
            word::Word,
        },
        time::{FLICKS_PER_SECOND as FPS, FrameRate, Time, TimeRange},
    };
    use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
    use uuid::Uuid;

    fn sample_doc() -> (Document, Source, SilenceMap) {
        let mut project = Project::new("Physics Test".into(), "default".into());
        project.canvas = ProjectCanvas::Vertical9x16;
        let duration = Time(10 * FPS);
        let sid = SourceId::new();
        let source = Source {
            id: sid,
            order: 0,
            path: PathBuf::from("/tmp/ugli-physics-demo.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 1_024_000,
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
            framing: SourceFraming::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        };
        project.add_source(source.clone()).unwrap();

        let mut doc = Document::empty(project);
        let actual_order = doc.project.sources()[0].order;
        let piece = PieceAddress {
            source_order: actual_order,
            index: 0,
        };
        // Spoken words at 1.0..1.8s and 4.0..4.8s
        doc.words.push(Word::new(
            "Hello".into(),
            TimeRange::new(Time(FPS), Time(FPS * 18 / 10)).unwrap(),
            sid,
            piece,
        ));
        doc.words.push(Word::new(
            "world".into(),
            TimeRange::new(Time(4 * FPS), Time(FPS * 48 / 10)).unwrap(),
            sid,
            piece,
        ));
        doc.sentences = vec![
            crate::model::word::Sentence::from_words(1, &doc.words, 0, doc.words.len()).unwrap(),
        ];

        // 10s loudness map: speech at -16 dBFS during 1.0..1.8s and 4.0..4.8s, silence (-58 dBFS) elsewhere
        let total_windows = ((10 * FPS) / WINDOW_FLICKS) as usize;
        let mut loudness = vec![-58.0_f32; total_windows];
        for (idx, db) in loudness.iter_mut().enumerate() {
            let t_ms = idx * 10;
            if (1000..1800).contains(&t_ms) || (4000..4800).contains(&t_ms) {
                *db = -16.0;
            }
        }
        let silence = SilenceMap {
            duration,
            ranges: vec![
                TimeRange::new(Time(0), Time(FPS)).unwrap(),
                TimeRange::new(Time(FPS * 18 / 10), Time(4 * FPS)).unwrap(),
                TimeRange::new(Time(FPS * 48 / 10), Time(10 * FPS)).unwrap(),
            ],
            speech_level_dbfs: -16.0,
            loudness_dbfs: loudness,
            vad_speech_prob: Vec::new(),
        };
        (doc, source, silence)
    }

    #[test]
    fn physics_pass_repairs_clipped_cut_seams_overlapping_titles_and_voice_polish_sub_second() {
        let (mut doc, source, silence) = sample_doc();
        let sid_str = source.id.as_uuid().to_string();

        // 1. Add a sloppy cut that clips the end of "Hello" (starts at 1.4s inside 1.0..1.8s)
        //    and clips the start of "world" (ends at 4.3s inside 4.0..4.8s).
        let sloppy_cut = Cut::new(
            source.id,
            TimeRange::new(Time(FPS * 14 / 10), Time(FPS * 43 / 10)).unwrap(),
            CutReason::Pause,
            CutOrigin::Ai,
            Confidence::Sure,
        );
        let sloppy_id = sloppy_cut.id;
        doc.cuts.add(sloppy_cut).unwrap();
        doc.cuts.set_status(sloppy_id, CutStatus::Approved).unwrap();

        // 2. Add two overlapping, out-of-safe-margin, low-contrast TimedText cards on 9:16 canvas.
        let low_contrast_style = TimedTextStyle {
            family: TextFamily::Sans,
            weight: 700,
            size: 48.0,
            foreground_rgb: 0x808080,
            alignment: TextAlignment::Center,
            background_opacity: 0.0,
            ..TimedTextStyle::default()
        };
        doc.project.timed_texts.push(TimedText {
            id: Uuid::now_v7().to_string(),
            source_id: sid_str.clone(),
            start_flicks: FPS,
            end_flicks: 3 * FPS,
            text: "Title A".into(),
            x: 0.01, // outside 9:16 min_x (0.06)
            y: 0.04, // outside 9:16 min_y (0.12)
            width: 0.80,
            style: low_contrast_style.clone(),
            instance_id: None,
            label: None,
            behind_subject: false,
            ..TimedText::default()
        });
        doc.project.timed_texts.push(TimedText {
            id: Uuid::now_v7().to_string(),
            source_id: sid_str,
            start_flicks: FPS,
            end_flicks: 3 * FPS,
            text: "Title B".into(),
            x: 0.10,
            y: 0.14, // collides after Title A clamps to 0.12!
            width: 0.70,
            style: low_contrast_style,
            instance_id: None,
            label: None,
            behind_subject: false,
            ..TimedText::default()
        });

        let mut silences = BTreeMap::new();
        silences.insert(source.id, Arc::new(silence));
        let ctx = ToolContext {
            silences: Some(&silences),
            ..ToolContext::default()
        };

        let opts = PhysicsOptions {
            apply_voice_polish: true,
            voice_polish_target_lufs: -16.0,
            ..PhysicsOptions::post_director()
        };

        let report = run_physics_pass(&mut doc, 1, &opts, &ctx).unwrap();
        assert!(report.mutated);
        assert!(
            report.elapsed_ms < 500,
            "expected sub-second DSP pass, took {}ms",
            report.elapsed_ms
        );
        assert!(report.seams_repaired >= 1, "expected cut seam repair");
        assert_eq!(report.remaining_seam_issues, 0);
        assert!(
            report.overlaps_repaired >= 3,
            "expected margin/contrast/overlap repairs, got {}",
            report.overlaps_repaired
        );
        assert_eq!(report.remaining_visual_issues, 0);
        assert!(report.voice_polish_applied);
        assert!(doc.project.voice_polish.enabled);
        assert_eq!(doc.project.voice_polish.target_lufs, -16.0);

        // Verify the repaired cut no longer clips "Hello" (1.0..1.8s) or "world" (4.0..4.8s).
        let cut = doc.cuts.get(sloppy_id).expect("repaired sloppy cut");
        assert!(cut.range.start() >= Time(FPS * 18 / 10));
        assert!(cut.range.end() <= Time(4 * FPS));

        // Verify overlapping titles were separated cleanly inside safe bounds.
        let t0 = &doc.project.timed_texts[0];
        let t1 = &doc.project.timed_texts[1];
        assert!(t0.x >= 0.06 && t0.y >= 0.12);
        assert!((t0.y - t1.y).abs() >= 0.08);
        assert!(t0.style.background_opacity >= 0.55);
    }

    #[test]
    fn canonical_tool_run_dsp_physics_pass_is_registered_and_executes() {
        let (mut doc, source, silence) = sample_doc();
        let mut silences = BTreeMap::new();
        silences.insert(source.id, Arc::new(silence));
        let ctx = ToolContext {
            silences: Some(&silences),
            ..ToolContext::default()
        };
        let outcome = tools::execute_with_context(
            &mut doc,
            4,
            "run_dsp_physics_pass",
            &json!({ "applyVoicePolish": true, "voicePolishTargetLufs": -14.0 }),
            &ctx,
        )
        .unwrap();
        assert!(outcome.mutated);
        assert_eq!(outcome.payload["revision"], 5);
        assert_eq!(outcome.payload["report"]["voicePolishApplied"], true);
    }
}
