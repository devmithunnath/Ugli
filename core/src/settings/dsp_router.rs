//! Deterministic sub-second Local DSP Fast-Path Router (Ugli 0.7.0 Split-Brain Architecture).
//!
//! Purely physical/mechanical editing requests ("remove fillers and pauses", "polish voice",
//! "add auto zooms", "fix cut seams", "turn on captions") bypass the external LLM completely
//! and execute deterministically in local Rust/DSP (<100ms, 0 LLM tokens, works offline).
//!
//! Any request involving creative or editorial judgment (retakes, hooks, shorts, titles,
//! conditional rules, timestamps, selection scopes, attachments, or questions) ALWAYS returns
//! `None` so it routes cleanly to the LLM Creative Director.
use super::agent_loop::{
    AgentRunConfig, AgentStepTrace, AgentTurnOutcome, AgentTurnReceipt, plain_english_step_label,
};
use crate::{
    physics::{PhysicsOptions, run_physics_pass},
    project::Document,
    tools::{self, ToolContext},
};
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub enum LocalDspAction {
    AutoCleanup {
        pace_mode: &'static str,
        include_pauses: bool,
        include_fillers: bool,
    },
    Physics(PhysicsOptions),
    SetCaptionsEnabled(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalDspPlan {
    pub actions: Vec<LocalDspAction>,
    pub undo_label: String,
}

const CREATIVE_OR_CONDITIONAL_CUES: &[&str] = &[
    "retake",
    "take 1",
    "take 2",
    "take one",
    "take two",
    "best",
    "hook",
    "short",
    "shorts",
    "reel",
    "tiktok",
    "title",
    "lower third",
    "lower-third",
    "text",
    "write",
    "rewrite",
    "script",
    "summarize",
    "summary",
    "translate",
    "chapter",
    "topic",
    "story",
    "intro",
    "outro",
    "b-roll",
    "broll",
    "overlay",
    "blur",
    "mask",
    "redact",
    "music",
    "song",
    "sfx",
    "sound effect",
    "sound effects",
    "audio track",
    "a2",
    "color",
    "filter",
    "filters",
    "lut",
    "grade",
    "transition",
    "transitions",
    "dissolve",
    "wipe",
    "slide",
    "version",
    "style",
    "font",
    "size",
    "export",
    "fcpxml",
    "srt",
    "vtt",
    "glossary",
    "spell",
    "pronounce",
    "animation",
    "animate",
    "template",
    "templates",
    "orion",
    "viral",
    "callout",
    "cursor",
    "aspect",
    "vertical",
    "portrait",
    "landscape",
    "square",
    "9:16",
    "16:9",
    "because",
    "except",
    "only when",
    "instead",
    "rather",
    "unless",
    "don't",
    "dont",
    "do not",
    "keep",
    "undo",
    "redo",
    "restore",
    "after",
    "before",
    "between",
    "second",
    "minute",
    "clip",
    "section",
    "where",
    "when",
    "mention",
    "about",
    "why",
    "how",
    "what",
    "explain",
    "funnier",
    "dramatic",
    "engaging",
];

fn contains_token_or_phrase(haystack: &str, needle: &str) -> bool {
    if needle.contains(' ') || needle.contains(':') || needle.contains('-') {
        return haystack.contains(needle);
    }
    haystack
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .any(|tok| tok == needle)
}

#[derive(Default)]
struct ClauseFlags {
    cleanup_fillers: bool,
    cleanup_pauses: bool,
    pace_mode: Option<&'static str>,
    auto_zooms: bool,
    auto_layouts: bool,
    voice_polish: bool,
    voice_lufs: Option<f64>,
    physics_qa: bool,
    captions: Option<bool>,
}

fn match_mechanical_clause(clause: &str, flags: &mut ClauseFlags) -> bool {
    let c = clause.trim();
    if c.is_empty() {
        return true;
    }

    // 1. Captions toggle
    if contains_token_or_phrase(c, "caption")
        || contains_token_or_phrase(c, "captions")
        || contains_token_or_phrase(c, "subtitle")
        || contains_token_or_phrase(c, "subtitles")
    {
        let on = contains_token_or_phrase(c, "on")
            || contains_token_or_phrase(c, "enable")
            || contains_token_or_phrase(c, "show")
            || contains_token_or_phrase(c, "add");
        let off = contains_token_or_phrase(c, "off")
            || contains_token_or_phrase(c, "disable")
            || contains_token_or_phrase(c, "hide")
            || contains_token_or_phrase(c, "remove");
        if on ^ off {
            flags.captions = Some(on);
            return true;
        }
        return false;
    }

    // 2. Auto-zooms on clicks
    if c.contains("auto zoom")
        || c.contains("auto-zoom")
        || c.contains("autozoom")
        || c.contains("zoom on click")
        || c.contains("click zoom")
        || (contains_token_or_phrase(c, "zooms")
            && (contains_token_or_phrase(c, "add")
                || contains_token_or_phrase(c, "generate")
                || contains_token_or_phrase(c, "auto")))
    {
        flags.auto_zooms = true;
        return true;
    }

    // 3. Auto / smart layouts
    if c.contains("auto layout")
        || c.contains("auto-layout")
        || c.contains("smart layout")
        || c.contains("auto switch layout")
    {
        flags.auto_layouts = true;
        return true;
    }

    // 4. Broadcast voice polish / loudness normalization
    if c.contains("polish voice")
        || c.contains("voice polish")
        || c.contains("broadcast voice")
        || c.contains("studio voice")
        || c.contains("normalize loudness")
        || c.contains("normalize audio")
        || c.contains("podcast loudness")
        || c.contains("clean audio")
        || c.contains("clean up audio")
        || c.contains("cleanup audio")
    {
        flags.voice_polish = true;
        if contains_token_or_phrase(c, "podcast") || c.contains("-16") {
            flags.voice_lufs = Some(-16.0);
        }
        return true;
    }

    // 5. Cut-seam & visual overlap / safe-margin physics QA
    if c.contains("cut seam")
        || c.contains("seams")
        || c.contains("seam")
        || c.contains("overlap")
        || c.contains("safe margin")
        || c.contains("dsp pass")
        || c.contains("physics pass")
        || c.contains("verify composition")
        || c.contains("smooth cut")
        || c.contains("smooth joins")
    {
        flags.physics_qa = true;
        return true;
    }

    // 6. Filler words, pauses/silences/dead air, or combined auto-cleanup
    let mentions_fillers = contains_token_or_phrase(c, "filler")
        || contains_token_or_phrase(c, "fillers")
        || contains_token_or_phrase(c, "um")
        || contains_token_or_phrase(c, "ums")
        || contains_token_or_phrase(c, "uh")
        || contains_token_or_phrase(c, "uhs");
    let mentions_pauses = contains_token_or_phrase(c, "pause")
        || contains_token_or_phrase(c, "pauses")
        || contains_token_or_phrase(c, "silence")
        || contains_token_or_phrase(c, "silences")
        || c.contains("dead air")
        || contains_token_or_phrase(c, "gaps")
        || contains_token_or_phrase(c, "pacing")
        || contains_token_or_phrase(c, "pace");
    let mentions_auto_cleanup = c.contains("auto cleanup")
        || c.contains("auto-cleanup")
        || c.contains("auto clean")
        || c == "cleanup"
        || c == "clean up"
        || c == "clean up video"
        || c == "clean up the video"
        || c == "clean this video"
        || c == "clean video";

    if mentions_fillers || mentions_pauses || mentions_auto_cleanup {
        let has_action_verb = mentions_auto_cleanup
            || contains_token_or_phrase(c, "remove")
            || contains_token_or_phrase(c, "cut")
            || contains_token_or_phrase(c, "clean")
            || contains_token_or_phrase(c, "cleanup")
            || contains_token_or_phrase(c, "trim")
            || contains_token_or_phrase(c, "strip")
            || contains_token_or_phrase(c, "delete")
            || contains_token_or_phrase(c, "tighten")
            || contains_token_or_phrase(c, "faster")
            || contains_token_or_phrase(c, "tighter")
            || contains_token_or_phrase(c, "snappier")
            || contains_token_or_phrase(c, "reduce")
            || contains_token_or_phrase(c, "shorten")
            || c.split_whitespace().count() <= 3; // e.g. "pauses", "filler words", "dead air"
        if !has_action_verb {
            return false;
        }
        if mentions_auto_cleanup {
            flags.cleanup_fillers = true;
            flags.cleanup_pauses = true;
            flags.pace_mode.get_or_insert("fast");
        }
        if mentions_fillers {
            flags.cleanup_fillers = true;
        }
        if mentions_pauses {
            flags.cleanup_pauses = true;
            if contains_token_or_phrase(c, "faster")
                || contains_token_or_phrase(c, "tighter")
                || contains_token_or_phrase(c, "tighten")
                || contains_token_or_phrase(c, "snappier")
                || contains_token_or_phrase(c, "tight")
            {
                flags.pace_mode = Some("faster");
            } else if contains_token_or_phrase(c, "fast") || contains_token_or_phrase(c, "quick") {
                flags.pace_mode.get_or_insert("fast");
            } else {
                flags.pace_mode.get_or_insert("natural");
            }
        }
        return true;
    }

    false
}

/// Strictly classify unambiguous mechanical/DSP prompts that can run locally with 0 LLM tokens.
/// Returns `None` whenever editorial judgment, creative direction, scope, or attachments apply.
pub fn classify_local_dsp_intent(prompt: &str, cfg: &AgentRunConfig) -> Option<LocalDspPlan> {
    if cfg.scope.is_some() || !cfg.attachments.is_empty() {
        return None;
    }
    let trimmed = prompt.trim();
    if trimmed.is_empty()
        || trimmed.len() > 140
        || trimmed.contains('?')
        || trimmed.split_whitespace().count() > 22
    {
        return None;
    }

    let norm = trimmed
        .to_lowercase()
        .replace(['.', '!'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    // Hard creative/editorial/conditional exclusion guard.
    for cue in CREATIVE_OR_CONDITIONAL_CUES {
        if contains_token_or_phrase(&norm, cue) {
            return None;
        }
    }

    // Preserve common paired filler idioms before clause splitting on " and ".
    let prepared = norm
        .replace("um and uh", "um_uh")
        .replace("ums and uhs", "ums_uhs")
        .replace("uh and um", "uh_um")
        .replace("please ", "")
        .replace("can you ", "")
        .replace("could you ", "");

    let raw_clauses: Vec<String> = prepared
        .replace(" and then ", " | ")
        .replace(" then ", " | ")
        .replace(" also ", " | ")
        .replace(" and ", " | ")
        .replace([',', ';', '&', '+'], " | ")
        .split('|')
        .map(|s| {
            s.replace("um_uh", "um uh")
                .replace("ums_uhs", "ums uhs")
                .replace("uh_um", "uh um")
                .trim()
                .to_owned()
        })
        .filter(|s| !s.is_empty())
        .collect();

    if raw_clauses.is_empty() {
        return None;
    }

    let mut flags = ClauseFlags::default();
    for clause in &raw_clauses {
        if !match_mechanical_clause(clause, &mut flags) {
            return None;
        }
    }

    let mut actions = Vec::new();
    let mut labels = Vec::new();

    if flags.cleanup_fillers || flags.cleanup_pauses {
        let pace_mode = flags.pace_mode.unwrap_or("fast");
        actions.push(LocalDspAction::AutoCleanup {
            pace_mode,
            include_pauses: flags.cleanup_pauses,
            include_fillers: flags.cleanup_fillers,
        });
        match (flags.cleanup_fillers, flags.cleanup_pauses) {
            (true, true) => labels.push("Clean fillers & pauses"),
            (true, false) => labels.push("Remove filler words"),
            (false, true) => labels.push("Tighten pauses"),
            (false, false) => {}
        }
    }

    let needs_physics = flags.cleanup_fillers
        || flags.cleanup_pauses
        || flags.auto_zooms
        || flags.auto_layouts
        || flags.voice_polish
        || flags.physics_qa;
    if needs_physics {
        let opts = PhysicsOptions {
            snap_and_coalesce_cuts: flags.cleanup_fillers
                || flags.cleanup_pauses
                || flags.physics_qa,
            cleanup_residual_gaps: flags.cleanup_pauses || flags.physics_qa,
            repair_cut_seams: flags.cleanup_fillers || flags.cleanup_pauses || flags.physics_qa,
            solve_zoom_trajectories: flags.auto_zooms,
            solve_auto_layouts: flags.auto_layouts,
            apply_voice_polish: flags.voice_polish,
            voice_polish_target_lufs: flags.voice_lufs.unwrap_or(-14.0),
            solve_overlap_geometry: true,
            ..PhysicsOptions::post_director()
        };
        actions.push(LocalDspAction::Physics(opts));
        if flags.auto_zooms {
            labels.push("Add auto zooms");
        }
        if flags.auto_layouts {
            labels.push("Add smart layouts");
        }
        if flags.voice_polish {
            labels.push("Polish voice");
        }
        if flags.physics_qa && labels.is_empty() {
            labels.push("Verify seams & layout");
        }
    }

    if let Some(enabled) = flags.captions {
        actions.push(LocalDspAction::SetCaptionsEnabled(enabled));
        labels.push(if enabled {
            "Turn on captions"
        } else {
            "Turn off captions"
        });
    }

    if actions.is_empty() {
        return None;
    }

    let undo_label = if labels.is_empty() {
        "Local DSP edit".into()
    } else {
        labels.join(" + ").chars().take(64).collect()
    };

    Some(LocalDspPlan {
        actions,
        undo_label,
    })
}

/// Attempt to fulfill `user_prompt` entirely in local Rust/DSP with 0 LLM tokens.
/// Returns `None` if the prompt should be handled by the LLM Creative Director.
pub fn try_execute_local_dsp(
    working_doc: &mut Document,
    start_revision: u64,
    user_prompt: &str,
    cfg: &AgentRunConfig,
    ctx: &ToolContext<'_>,
) -> Option<Result<AgentTurnOutcome, String>> {
    let plan = classify_local_dsp_intent(user_prompt, cfg)?;
    let started = Instant::now();
    let mut rev = start_revision;
    let mut any_mutated = false;
    let mut total_mutating_ops = 0usize;
    let mut steps = Vec::new();
    let mut summary_pills = Vec::new();
    let mut reply_parts = Vec::new();

    for action in &plan.actions {
        match action {
            LocalDspAction::AutoCleanup {
                pace_mode,
                include_pauses,
                include_fillers,
            } => {
                let args = json!({
                    "paceMode": pace_mode,
                    "includePauses": include_pauses,
                    "includeFillers": include_fillers,
                    "includeRetakes": false,
                    "approve": true,
                });
                match tools::execute_with_context(working_doc, rev, "run_auto_cleanup", &args, ctx)
                {
                    Ok(outcome) => {
                        let added = outcome.payload["addedCuts"].as_u64().unwrap_or(0) as usize;
                        if outcome.mutated {
                            any_mutated = true;
                            rev = rev.saturating_add(1);
                            total_mutating_ops += added.max(1);
                        }
                        steps.push(AgentStepTrace {
                            id: Uuid::now_v7().to_string(),
                            label: plain_english_step_label(
                                "run_auto_cleanup",
                                &args,
                                Some(&outcome.payload),
                            ),
                            tool_name: "run_auto_cleanup".into(),
                            mutated: outcome.mutated,
                            ok: true,
                        });
                        if added > 0 {
                            let pill = if added == 1 {
                                "1 cut applied".into()
                            } else {
                                format!("{added} cuts applied")
                            };
                            summary_pills.push(pill);
                            reply_parts.push(format!(
                                "removed {added} {}",
                                if added == 1 {
                                    "pause or filler"
                                } else {
                                    "pauses & fillers"
                                }
                            ));
                        } else {
                            reply_parts.push("checked pauses & fillers (none left to cut)".into());
                        }
                    }
                    Err(e) => return Some(Err(e.message)),
                }
            }
            LocalDspAction::Physics(opts) => match run_physics_pass(working_doc, rev, opts, ctx) {
                Ok(report) => {
                    if report.mutated {
                        any_mutated = true;
                        rev = rev.saturating_add(1);
                        let ops = report.cuts_coalesced
                            + report.gaps_cleaned
                            + report.seams_repaired
                            + report.zooms_added
                            + report.layouts_added
                            + usize::from(report.voice_polish_applied)
                            + report.overlaps_repaired;
                        total_mutating_ops += ops.max(1);
                    }
                    steps.push(AgentStepTrace {
                        id: Uuid::now_v7().to_string(),
                        label: if report.mutated {
                            format!(
                                "Ran local DSP physics ({})",
                                report.summary_pills.join(", ")
                            )
                        } else {
                            "Verified acoustic seams & layout geometry".into()
                        },
                        tool_name: "run_dsp_physics_pass".into(),
                        mutated: report.mutated,
                        ok: true,
                    });
                    for pill in report.summary_pills {
                        if !summary_pills.contains(&pill) && summary_pills.len() < 5 {
                            summary_pills.push(pill);
                        }
                    }
                    if report.zooms_added > 0 {
                        reply_parts.push(format!("added {} auto zooms", report.zooms_added));
                    }
                    if report.layouts_added > 0 {
                        reply_parts.push(format!("built {} smart layouts", report.layouts_added));
                    }
                    if report.voice_polish_applied {
                        reply_parts.push(format!(
                            "enabled broadcast voice polish ({:.0} LUFS)",
                            opts.voice_polish_target_lufs.clamp(-24.0, -10.0)
                        ));
                    }
                    let seam_fixes =
                        report.cuts_coalesced + report.gaps_cleaned + report.seams_repaired;
                    if seam_fixes > 0 {
                        reply_parts.push(format!("snapped {seam_fixes} acoustic cut seams"));
                    }
                    if report.overlaps_repaired > 0 {
                        reply_parts.push(format!(
                            "repaired {} layout/text overlaps",
                            report.overlaps_repaired
                        ));
                    }
                }
                Err(e) => return Some(Err(e.message)),
            },
            LocalDspAction::SetCaptionsEnabled(enabled) => {
                let args = json!({ "enabled": enabled });
                match tools::execute_with_context(
                    working_doc,
                    rev,
                    "set_captions_enabled",
                    &args,
                    ctx,
                ) {
                    Ok(outcome) => {
                        if outcome.mutated {
                            any_mutated = true;
                            rev = rev.saturating_add(1);
                            total_mutating_ops += 1;
                        }
                        steps.push(AgentStepTrace {
                            id: Uuid::now_v7().to_string(),
                            label: plain_english_step_label(
                                "set_captions_enabled",
                                &args,
                                Some(&outcome.payload),
                            ),
                            tool_name: "set_captions_enabled".into(),
                            mutated: outcome.mutated,
                            ok: true,
                        });
                        let label = if *enabled {
                            "Captions on"
                        } else {
                            "Captions off"
                        };
                        summary_pills.push(label.into());
                        reply_parts.push(if *enabled {
                            "turned captions on".into()
                        } else {
                            "turned captions off".into()
                        });
                    }
                    Err(e) => return Some(Err(e.message)),
                }
            }
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let reply = if reply_parts.is_empty() {
        "Done — verified locally with Ugli DSP (nothing needed changing).".into()
    } else if any_mutated {
        format!(
            "Done locally in {:.0}ms — {}. You can undo everything in one click.",
            elapsed_ms.max(1),
            reply_parts.join(", ")
        )
    } else {
        format!(
            "Checked locally in {:.0}ms — {} (timeline already clean).",
            elapsed_ms.max(1),
            reply_parts.join(", ")
        )
    };

    let receipt = AgentTurnReceipt::local_dsp(elapsed_ms, steps.len());
    Some(Ok(AgentTurnOutcome {
        reply,
        undo_label: plan.undo_label,
        turns: 0,
        mutated: any_mutated,
        applied_operations: total_mutating_ops,
        steps,
        summary_pills,
        animation_ref: None,
        receipt,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::agent_loop::{AgentAttachment, AgentAttachmentKind, AgentScopeContext};

    #[test]
    fn classifies_unambiguous_mechanical_dsp_requests_locally() {
        let cfg = AgentRunConfig::default();

        let fillers = classify_local_dsp_intent("remove filler words", &cfg).unwrap();
        assert!(matches!(
            fillers.actions[0],
            LocalDspAction::AutoCleanup {
                include_fillers: true,
                include_pauses: false,
                ..
            }
        ));

        let both =
            classify_local_dsp_intent("remove um and uh, tighten pauses, and polish voice", &cfg)
                .unwrap();
        assert!(matches!(
            both.actions[0],
            LocalDspAction::AutoCleanup {
                include_fillers: true,
                include_pauses: true,
                pace_mode: "faster",
            }
        ));
        assert!(matches!(
            both.actions[1],
            LocalDspAction::Physics(PhysicsOptions {
                apply_voice_polish: true,
                ..
            })
        ));

        let zooms = classify_local_dsp_intent("add auto zooms and smart layouts", &cfg).unwrap();
        assert!(matches!(
            zooms.actions[0],
            LocalDspAction::Physics(PhysicsOptions {
                solve_zoom_trajectories: true,
                solve_auto_layouts: true,
                ..
            })
        ));

        let podcast = classify_local_dsp_intent("polish voice for podcast loudness", &cfg).unwrap();
        assert!(matches!(
            podcast.actions[0],
            LocalDspAction::Physics(PhysicsOptions {
                apply_voice_polish: true,
                voice_polish_target_lufs,
                ..
            }) if (voice_polish_target_lufs - (-16.0)).abs() < 1e-6
        ));

        let caps = classify_local_dsp_intent("turn on captions", &cfg).unwrap();
        assert_eq!(caps.actions, vec![LocalDspAction::SetCaptionsEnabled(true)]);
    }

    #[test]
    fn routes_all_creative_editorial_conditional_and_scoped_prompts_to_llm_director() {
        let cfg = AgentRunConfig::default();
        let director_prompts = [
            "cut this down to a 60 second short with a strong hook",
            "keep take 2 and remove take 1",
            "remove fillers and add chapter titles for each step",
            "remove pauses except when I'm showing the pricing page",
            "turn on captions and make them yellow bold",
            "switch to 9:16 vertical and add a title",
            "remove fillers and make the intro funnier",
            "why are there so many pauses?",
            "add background music and color grade it warmer",
            "blur my email address at 0:15",
            "remove pauses after 0:30",
        ];
        for p in director_prompts {
            assert!(
                classify_local_dsp_intent(p, &cfg).is_none(),
                "expected LLM Director routing for creative prompt: `{p}`"
            );
        }

        // Active selection scope forces LLM Director even for short mechanical text.
        let scoped = AgentRunConfig {
            scope: Some(AgentScopeContext {
                label: "Intro".into(),
                source_id: None,
                start_ms: Some(0),
                end_ms: Some(5000),
                word_ids: Vec::new(),
            }),
            ..AgentRunConfig::default()
        };
        assert!(classify_local_dsp_intent("remove pauses", &scoped).is_none());

        // Attached brief/script forces LLM Director.
        let attached = AgentRunConfig {
            attachments: vec![AgentAttachment {
                id: "1".into(),
                kind: AgentAttachmentKind::Brief,
                name: "brief.md".into(),
                text_content: Some("Keep it tight".into()),
                mime_type: None,
                file_path: None,
            }],
            ..AgentRunConfig::default()
        };
        assert!(classify_local_dsp_intent("remove fillers", &attached).is_none());
    }
}
