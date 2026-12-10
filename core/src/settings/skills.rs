//! Built-in and custom reusable editing skills library (AGT-06).
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

pub const MAX_CUSTOM_SKILLS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditingSkill {
    pub id: String,
    /// Slash command without leading slash (e.g. `clean`, `teaser`, `polish`, `captions`).
    pub slash_command: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    #[serde(default)]
    pub built_in: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_tools: Vec<String>,
}

impl EditingSkill {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.id.trim().is_empty() || self.name.trim().is_empty() {
            return Err("skill id and name must be non-empty");
        }
        let cmd = self.slash_command.trim();
        if !(2..=24).contains(&cmd.len())
            || !cmd
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err("slashCommand must be 2..=24 lowercase alphanumeric, `-`, or `_` chars");
        }
        if self.instructions.trim().is_empty() {
            return Err("skill instructions must be non-empty");
        }
        Ok(())
    }
}

/// Built-in creator editing workflows shipped with Ugli.
pub fn builtin_skills() -> Vec<EditingSkill> {
    vec![
        EditingSkill {
            id: "builtin-clean".into(),
            slash_command: "clean".into(),
            name: "Clean Walkthrough".into(),
            description: "Remove dead pauses, fillers, and retakes while keeping active UI demos intact.".into(),
            instructions: "Run auto cleanup for pauses and fillers, protect silent UI demos using screen events, run residual gap cleanup, and verify cut seams with bounded auto-repair.".into(),
            built_in: true,
            suggested_tools: vec![
                "get_screen_events".into(),
                "run_auto_cleanup".into(),
                "cleanup_residual_gaps".into(),
                "verify_cut_seams".into(),
            ],
        },
        EditingSkill {
            id: "builtin-teaser".into(),
            slash_command: "teaser".into(),
            name: "Launch Teaser".into(),
            description: "Tighten into a punchy 45–60 second launch highlight with crisp hook and captions.".into(),
            instructions: "Inspect transcript for the strongest hook and core payoff, trim meandering setup toward ~45-60s, enable captions, and verify cut seams and visual composition.".into(),
            built_in: true,
            suggested_tools: vec![
                "get_cut_transcript".into(),
                "apply_project_edits".into(),
                "set_captions_enabled".into(),
                "verify_cut_seams".into(),
                "verify_visual_composition".into(),
            ],
        },
        EditingSkill {
            id: "builtin-polish".into(),
            slash_command: "polish".into(),
            name: "Auto Polish Demo".into(),
            description: "Clean pauses, add smooth click zooms, switch non-occluding camera layouts, and verify quality.".into(),
            instructions: "Run auto cleanup, generate automatic click zooms (preserving manual zooms), generate automatic camera/screen layouts avoiding click occlusion, then verify cut seams and visual composition.".into(),
            built_in: true,
            suggested_tools: vec![
                "run_auto_cleanup".into(),
                "generate_auto_zooms".into(),
                "generate_auto_layouts".into(),
                "verify_cut_seams".into(),
                "verify_visual_composition".into(),
            ],
        },
        EditingSkill {
            id: "builtin-captions".into(),
            slash_command: "captions".into(),
            name: "Caption & Translate Polish".into(),
            description: "Turn on styled captions, apply custom spellings, and verify safe margins.".into(),
            instructions: "Check glossary terms, enable captions with readable contrast and safe margins for the current canvas (16:9 or 9:16), and verify visual composition.".into(),
            built_in: true,
            suggested_tools: vec![
                "list_glossary".into(),
                "set_captions_enabled".into(),
                "set_caption_style".into(),
                "verify_visual_composition".into(),
            ],
        },
        // Wave 1 Skills
        EditingSkill {
            id: "builtin-viral-hooks".into(),
            slash_command: "hooks".into(),
            name: "Viral 9:16 Visual Hooks".into(),
            description: "Craft a scroll-stopping 2–5s visual hook (B&W→color snap, word pop, swipe-down, prop lean-in, or hand-wipe reveal).".into(),
            instructions: "Verify 9:16 portrait canvas, inspect opening 0–5s frames, pick the best matching Hook block from list_video_templates(slotKind: \"hook\"), compose it with punchy upper-third text and transition SFX, and verify safe margins.".into(),
            built_in: true,
            suggested_tools: vec![
                "list_video_templates".into(),
                "compose_video_templates".into(),
                "list_audio_library".into(),
                "add_audio_clip".into(),
                "verify_visual_composition".into(),
            ],
        },
        EditingSkill {
            id: "builtin-sound-design".into(),
            slash_command: "sfx".into(),
            name: "Autonomous Sound Design".into(),
            description: "Layer CC0 transition whooshes, risers, flashes, camera clicks, text ticks, and metal hits onto cuts and titles.".into(),
            instructions: "Inspect kept clip boundaries, transitions, and timed texts, call list_audio_library(kind: \"sfx\"), align whooshes across seams, risers before drops, and clicks/hits on exact frames without clipping speech, then verify audio levels and cut seams.".into(),
            built_in: true,
            suggested_tools: vec![
                "list_audio_library".into(),
                "list_transitions".into(),
                "list_timed_text".into(),
                "add_audio_clip".into(),
                "get_audio_levels".into(),
            ],
        },
        EditingSkill {
            id: "builtin-editorial-qa".into(),
            slash_command: "qa".into(),
            name: "Editorial Broadcast QA".into(),
            description: "Run closed-loop DSP physics, cut-seam repair, safe-zone visual audit, and audio mix verification before export.".into(),
            instructions: "Run run_dsp_physics_pass, verify_cut_seams, verify_visual_composition, and get_audio_levels. Repair any mid-word clips, stray black frames, safe-zone caption overlaps, or clipped peaks before delivering.".into(),
            built_in: true,
            suggested_tools: vec![
                "run_dsp_physics_pass".into(),
                "verify_cut_seams".into(),
                "verify_visual_composition".into(),
                "get_audio_levels".into(),
                "verify_export_file".into(),
            ],
        },
        // Wave 2 Skills
        EditingSkill {
            id: "builtin-style-clone".into(),
            slash_command: "style-clone".into(),
            name: "Clone Reference Video Edit".into(),
            description: "Analyze a user-shared reference clip, replicate its pacing/typography/look/SFX on project footage, and save it as a custom Ugli template.".into(),
            instructions: "Run analyze_reference_video on the creator's reference clip, inspect extracted keyframes, synthesize a clean DeclarativeTemplateRecipe with matching typography/color/SFX, save it via save_custom_template if requested, compose it onto the project, and verify seams and visuals.".into(),
            built_in: true,
            suggested_tools: vec![
                "analyze_reference_video".into(),
                "save_custom_template".into(),
                "compose_video_templates".into(),
                "list_audio_library".into(),
                "verify_visual_composition".into(),
            ],
        },
        EditingSkill {
            id: "builtin-motion-graphics".into(),
            slash_command: "motion".into(),
            name: "Motion Graphics Overlays".into(),
            description: "Layer animated titles, graphic templates, or transparent custom motion graphics onto Ugli's editable V2 MediaOverlay track.".into(),
            instructions: "Use apply_text_template / apply_animation_template for native kinetic titles or add_media_overlay for transparent custom motion graphic assets, sync matching SFX (sfx_shine/sfx_pop/sfx_digital_text), and verify safe margins.".into(),
            built_in: true,
            suggested_tools: vec![
                "list_animation_templates".into(),
                "apply_animation_template".into(),
                "add_media_overlay".into(),
                "add_audio_clip".into(),
                "verify_visual_composition".into(),
            ],
        },
        EditingSkill {
            id: "builtin-retention-doctor".into(),
            slash_command: "retention".into(),
            name: "Retention Audit & A/B Hooks".into(),
            description: "Audit pacing dips, static stretches, and safe zones, then spawn 2–3 non-destructive A/B hook versions.".into(),
            instructions: "Inspect storyboard, visual changes, silences, and transcript to flag retention dips >3.5s, then create 2–3 isolated A/B child versions with distinct 9:16 Hook blocks so the creator can compare and pick the strongest opener.".into(),
            built_in: true,
            suggested_tools: vec![
                "get_storyboard".into(),
                "list_visual_changes".into(),
                "get_silences".into(),
                "create_version".into(),
                "compose_video_templates".into(),
            ],
        },
        EditingSkill {
            id: "builtin-color-look".into(),
            slash_command: "color".into(),
            name: "Frame-Aware Color & Look".into(),
            description: "Inspect actual frames, match exposure/white-balance across clips, and apply cohesive non-destructive cinema looks.".into(),
            instructions: "Inspect frames from every source with get_clip_frame, match mismatched exposure/temperature via set_clip_filters, then layer dark_gym_cinema, teal_orange_letterbox, or apply_filter_preset while preserving natural skin tones.".into(),
            built_in: true,
            suggested_tools: vec![
                "get_clip_frame".into(),
                "list_filter_presets".into(),
                "set_clip_filters".into(),
                "apply_filter_preset".into(),
                "compose_video_templates".into(),
            ],
        },
        EditingSkill {
            id: "builtin-broll-visuals".into(),
            slash_command: "broll".into(),
            name: "Visual Proof & B-Roll Director".into(),
            description: "Layer cursor zooms, 5-panel Bento collages, and contextual V2 cutaways driven by transcript claims.".into(),
            instructions: "Mine concrete metrics and UI demos from transcript and mouse/screen events, add smooth punch-in zooms, 5-panel bento_vibe_grid layouts, or V2 MediaOverlay cutaways with clean corner radius and zero face occlusion.".into(),
            built_in: true,
            suggested_tools: vec![
                "get_cut_transcript".into(),
                "get_mouse_events".into(),
                "add_zoom".into(),
                "add_media_overlay".into(),
                "compose_video_templates".into(),
            ],
        },
        EditingSkill {
            id: "builtin-repurpose".into(),
            slash_command: "repurpose".into(),
            name: "Multi-Platform Repurpose Factory".into(),
            description: "Mine 3–5 standalone viral clips from a long recording into isolated child versions with 9:16 hooks and translated captions.".into(),
            instructions: "Call search_project_moments and get_cut_transcript to find 3–5 self-contained 15–55s highlights, create a child version per clip, switch to Vertical9x16 for Reels/Shorts, compose hooks + captions, and translate via fc_captions_translate if requested.".into(),
            built_in: true,
            suggested_tools: vec![
                "search_project_moments".into(),
                "create_version".into(),
                "set_project_canvas".into(),
                "compose_video_templates".into(),
                "fc_captions_translate".into(),
            ],
        },
        EditingSkill {
            id: "builtin-launch-demo".into(),
            slash_command: "launch-demo".into(),
            name: "Product Launch Film Director".into(),
            description: "Turn a raw screen recording into a crisp Apple/Linear-style launch demo with click zooms, layouts, kinetic titles, and SFX.".into(),
            instructions: "Clean fillers while protecting UI demos, style cursor, generate auto-zooms and non-occluding layouts, polish voice, layer tactile transition SFX and clean studio music bed, and verify seams and visuals.".into(),
            built_in: true,
            suggested_tools: vec![
                "run_auto_cleanup".into(),
                "set_cursor_style".into(),
                "generate_auto_zooms".into(),
                "generate_auto_layouts".into(),
                "set_voice_polish".into(),
                "add_audio_clip".into(),
            ],
        },
    ]
}

/// Resolve a leading `/command` in a creator prompt against built-in and custom skills.
/// Returns `(matched_skill, expanded_prompt)`.
pub fn resolve_slash_command<'a>(
    prompt: &str,
    skills: &'a [EditingSkill],
) -> Option<(&'a EditingSkill, String)> {
    let trimmed = prompt.trim();
    let rest = trimmed.strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let cmd = parts.next()?.trim().to_ascii_lowercase();
    let extra = parts.next().map(str::trim).unwrap_or("");
    let skill = skills.iter().find(|s| s.slash_command == cmd)?;
    let expanded = if extra.is_empty() {
        format!(
            "Apply the \"{}\" editing skill:\n{}",
            skill.name, skill.instructions
        )
    } else {
        format!(
            "Apply the \"{}\" editing skill:\n{}\n\nAdditional creator direction: {}",
            skill.name, skill.instructions, extra
        )
    };
    Some((skill, expanded))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CustomSkillsFile {
    #[serde(default)]
    pub skills: Vec<EditingSkill>,
}

impl CustomSkillsFile {
    pub fn load(path: &Path) -> io::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, data)?;
        fs::rename(&tmp, path)
    }

    pub fn all_skills(&self) -> Vec<EditingSkill> {
        let mut all = builtin_skills();
        all.extend(self.skills.iter().cloned());
        all
    }
}
