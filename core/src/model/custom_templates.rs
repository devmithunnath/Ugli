//! User-saved & Agent-learned declarative custom templates + hybrid reference video analyzer.
//!
//! Custom templates are stored atomically as validated JSON specs under
//! `~/Library/Application Support/Ugli/CustomTemplates/<id>.json` (or `$UGLI_CUSTOM_TEMPLATES_DIR`)
//! and seamlessly join Ugli's built-in template catalog, Studio sidebar, planner, and MCP tools.
use super::{
    project::ProjectCanvas,
    templates::{
        AspectRatioScope, DeclarativeColorAdjustments, DeclarativeSfxCue,
        DeclarativeTemplateRecipe, RecipeSlotSpec, TemplateCategory, TemplateSlotKind,
        VideoTemplate, is_retired_video_template_id, normalize_template_id,
    },
    transition::TransitionKind,
};
use crate::tools::ToolContext;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

pub const MAX_CUSTOM_TEMPLATES: usize = 64;

static CUSTOM_DIR_OVERRIDE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// Safe test/runtime override for the custom templates storage directory.
pub fn set_custom_templates_dir_override(dir: Option<PathBuf>) {
    let lock = CUSTOM_DIR_OVERRIDE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = dir;
    }
}

/// Default directory for persisted user/agent-saved custom templates.
pub fn custom_templates_dir() -> Option<PathBuf> {
    if let Some(lock) = CUSTOM_DIR_OVERRIDE.get()
        && let Ok(guard) = lock.lock()
        && let Some(ref p) = *guard
    {
        return Some(p.clone());
    }
    if let Ok(raw) = std::env::var("UGLI_CUSTOM_TEMPLATES_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Ugli")
            .join("CustomTemplates"),
    )
}

pub fn validate_custom_template_id(raw: &str) -> Result<String, String> {
    let id = normalize_template_id(raw);
    if !(3..=48).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        || !id.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(
            "templateId must be 3..=48 lowercase alphanumeric, `_`, or `-` chars starting with a letter or digit."
                .into(),
        );
    }
    if is_retired_video_template_id(&id) {
        return Err(format!(
            "templateId `{id}` is permanently retired and cannot be reused."
        ));
    }
    Ok(id)
}

/// Load all valid persisted custom templates from disk (never panics on missing dir or corrupt file).
pub fn load_custom_templates() -> Vec<VideoTemplate> {
    let Some(dir) = custom_templates_dir() else {
        return vec![];
    };
    load_custom_templates_from_dir(&dir)
}

pub fn load_custom_templates_from_dir(dir: &Path) -> Vec<VideoTemplate> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut tpl) = serde_json::from_str::<VideoTemplate>(&raw) else {
            continue;
        };
        if tpl.declarative.is_none() || is_retired_video_template_id(&tpl.id) {
            continue;
        }
        tpl.is_custom = true;
        tpl.is_legacy = false;
        out.push(tpl);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Persist a validated declarative custom template atomically to disk.
pub fn save_custom_template(
    mut template: VideoTemplate,
    builtin_ids: &[&str],
) -> Result<(VideoTemplate, PathBuf), String> {
    let id = validate_custom_template_id(&template.id)?;
    if builtin_ids.contains(&id.as_str()) {
        return Err(format!(
            "templateId `{id}` collides with a built-in Ugli template. Choose a unique custom slug."
        ));
    }
    if template.name.trim().is_empty() {
        return Err("Custom template `name` must be non-empty.".into());
    }
    if template.declarative.is_none() {
        return Err("Custom template requires a `declarative` recipe specification.".into());
    }
    let dir = custom_templates_dir()
        .ok_or_else(|| "Could not determine Ugli CustomTemplates directory.".to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating CustomTemplates dir: {e}"))?;

    let existing = load_custom_templates_from_dir(&dir);
    let already_exists = existing.iter().any(|t| t.id == id);
    if !already_exists && existing.len() >= MAX_CUSTOM_TEMPLATES {
        return Err(format!(
            "Maximum of {MAX_CUSTOM_TEMPLATES} custom templates reached. Delete an unused custom template first."
        ));
    }

    template.id = id.clone();
    template.is_custom = true;
    template.is_legacy = false;
    template.is_beta = false;
    if template.recipe_version.trim().is_empty() {
        template.recipe_version = "1.0-custom".into();
    }
    if template.badge.trim().is_empty() {
        template.badge = template.slot_kind.label().into();
    }
    if template.required_roles.is_empty() {
        let dur_ms = template
            .declarative
            .as_ref()
            .map(|d| d.target_duration_ms.max(1000))
            .unwrap_or(3500);
        template.required_roles.push(RecipeSlotSpec {
            role: template.slot_kind.id().into(),
            title: format!("{} clip", template.slot_kind.label()),
            min_count: 1,
            max_count: 8,
            min_duration_ms: 800,
            max_duration_ms: dur_ms.max(8000),
            text_policy: "Learned typography & placement from reference.".into(),
            audio_policy: "Learned beat & SFX rhythm from reference.".into(),
            fallback: "Applies cleanly to available clips.".into(),
        });
    }
    if template.supported_render_capabilities.is_empty() {
        template.supported_render_capabilities = vec![
            "native_preview".into(),
            "native_mp4".into(),
            "mcp_mp4".into(),
            "composable_blocks".into(),
        ];
    }

    let target = dir.join(format!("{id}.json"));
    let tmp = dir.join(format!(".{id}-{}.tmp", Uuid::now_v7()));
    let encoded = serde_json::to_string_pretty(&template)
        .map_err(|e| format!("Failed serializing custom template: {e}"))?;
    fs::write(&tmp, encoded).map_err(|e| format!("Failed writing custom template: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing custom template: {e}")
    })?;
    Ok((template, target))
}

/// Delete a saved custom template by ID.
pub fn delete_custom_template(raw_id: &str) -> Result<String, String> {
    let id = validate_custom_template_id(raw_id)?;
    let dir = custom_templates_dir()
        .ok_or_else(|| "Could not determine Ugli CustomTemplates directory.".to_string())?;
    let target = dir.join(format!("{id}.json"));
    if !target.is_file() {
        return Err(format!("Custom template `{id}` not found."));
    }
    fs::remove_file(&target).map_err(|e| format!("Failed deleting custom template `{id}`: {e}"))?;
    Ok(id)
}

/// Structured telemetry returned by `analyze_reference_video` so Ugli's internal Agent or external MCP agents
/// can inspect exact cut timing, pacing cadence, blackout strobes, audio peaks, and keyframes of a user-shared
/// reference clip before applying customized edits and saving a reusable custom template.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceVideoAnalysis {
    pub video_path: String,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: String,
    pub is_portrait_9x16: bool,
    pub duration_sec: f64,
    pub detected_cuts_sec: Vec<f64>,
    pub shot_durations_ms: Vec<u32>,
    pub median_shot_duration_ms: u32,
    pub has_blackout_strobes: bool,
    pub has_bw_segment: bool,
    pub average_luma: f64,
    pub keyframe_paths: Vec<String>,
    pub suggested_slot_kind: TemplateSlotKind,
    pub suggested_declarative_recipe: DeclarativeTemplateRecipe,
    pub notes: Vec<String>,
}

fn find_tool_binary(name: &str, ctx: &ToolContext<'_>) -> Option<PathBuf> {
    let tools =
        crate::media::locate::MediaTools::locate(ctx.resources.unwrap_or(Path::new("")), None)
            .ok()?;
    match name {
        "ffmpeg" => Some(tools.ffmpeg),
        "ffprobe" => Some(tools.ffprobe),
        _ => None,
    }
}

/// Run deterministic FFprobe + low-res RGB temporal analysis + keyframe extraction on a local reference clip.
pub fn analyze_reference_video(
    video_path: &Path,
    max_keyframes: usize,
    ctx: &ToolContext<'_>,
) -> Result<ReferenceVideoAnalysis, String> {
    if !video_path.is_file() {
        return Err(format!(
            "Reference video not found at `{}`.",
            video_path.display()
        ));
    }
    let ffmpeg = find_tool_binary("ffmpeg", ctx)
        .ok_or_else(|| "FFmpeg binary not available to analyze reference video.".to_string())?;
    let ffprobe = find_tool_binary("ffprobe", ctx);

    // 1. Probe dimensions & duration
    let mut width = 720u32;
    let mut height = 1280u32;
    let mut duration_sec = 8.0_f64;
    if let Some(probe) = ffprobe
        && let Ok(out) = Command::new(&probe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height:format=duration",
                "-of",
                "json",
            ])
            .arg(video_path)
            .output()
        && out.status.success()
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
    {
        if let Some(st) = val["streams"].as_array().and_then(|a| a.first()) {
            if let Some(w) = st["width"].as_u64() {
                width = w as u32;
            }
            if let Some(h) = st["height"].as_u64() {
                height = h as u32;
            }
        }
        if let Some(d) = val["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
        {
            duration_sec = d.clamp(0.5, 180.0);
        }
    }

    let is_portrait = height > width;
    let aspect_ratio = if is_portrait { "9:16" } else { "16:9" }.to_string();

    // 2. Sample 4 fps tiny 32x32 RGB frames to detect shot cuts, blackouts, and B&W segments accurately
    let sample_fps = 4.0_f64;
    let mut detected_cuts_sec: Vec<f64> = Vec::new();
    let mut blackout_frames = 0usize;
    let mut bw_frames = 0usize;
    let mut total_luma = 0.0_f64;
    let mut frame_count = 0usize;

    let sample_dur = duration_sec.min(45.0);
    if let Ok(out) = Command::new(&ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args([
            "-t",
            &format!("{sample_dur:.2}"),
            "-vf",
            "fps=4,scale=32:32",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()
        && out.status.success()
    {
        let frame_bytes = 32 * 32 * 3;
        let mut prev_frame: Option<&[u8]> = None;
        for (idx, frame) in out.stdout.chunks_exact(frame_bytes).enumerate() {
            frame_count += 1;
            let mut luma_sum = 0.0_f64;
            let mut chroma_sum = 0.0_f64;
            for px in frame.as_chunks::<3>().0 {
                let r = f64::from(px[0]);
                let g = f64::from(px[1]);
                let b = f64::from(px[2]);
                luma_sum += 0.299 * r + 0.587 * g + 0.114 * b;
                let max_c = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                chroma_sum += max_c - min_c;
            }
            let mean_luma = luma_sum / 1024.0;
            let mean_chroma = chroma_sum / 1024.0;
            total_luma += mean_luma;
            if mean_luma < 12.0 {
                blackout_frames += 1;
            }
            if mean_luma > 25.0 && mean_chroma < 10.0 {
                bw_frames += 1;
            }
            if let Some(prev) = prev_frame {
                let sad: f64 = prev
                    .iter()
                    .zip(frame.iter())
                    .map(|(&a, &b)| (f64::from(a) - f64::from(b)).abs())
                    .sum::<f64>()
                    / frame_bytes as f64;
                let t = idx as f64 / sample_fps;
                if sad > 28.0
                    && detected_cuts_sec
                        .last()
                        .is_none_or(|&last| t - last >= 0.35)
                {
                    detected_cuts_sec.push((t * 100.0).round() / 100.0);
                }
            }
            prev_frame = Some(frame);
        }
    }

    let average_luma = if frame_count > 0 {
        ((total_luma / frame_count as f64) * 10.0).round() / 10.0
    } else {
        128.0
    };
    let has_blackout_strobes =
        blackout_frames >= 2 && blackout_frames < frame_count.saturating_sub(2);
    let has_bw_segment = bw_frames >= 3 && bw_frames < frame_count.saturating_sub(3);

    // 3. Compute shot durations & median cadence
    let mut boundaries = vec![0.0_f64];
    boundaries.extend(detected_cuts_sec.iter().copied());
    boundaries.push(duration_sec);
    let mut shot_durations_ms: Vec<u32> = boundaries
        .windows(2)
        .filter_map(|w| {
            let ms = ((w[1] - w[0]) * 1000.0).round() as i64;
            (ms >= 150).then_some(ms as u32)
        })
        .collect();
    if shot_durations_ms.is_empty() {
        shot_durations_ms.push((duration_sec * 1000.0).round() as u32);
    }
    let mut sorted = shot_durations_ms.clone();
    sorted.sort_unstable();
    let median_shot_duration_ms = sorted[sorted.len() / 2];

    // 4. Extract evenly spaced visual keyframes for multimodal inspection by the agent
    let kf_count = max_keyframes.clamp(1, 12);
    let kf_dir = ctx
        .cache_root
        .map(|p| p.join("ugli-ref-keyframes"))
        .unwrap_or_else(|| std::env::temp_dir().join("ugli-ref-keyframes"))
        .join(Uuid::now_v7().to_string());
    let _ = fs::create_dir_all(&kf_dir);
    let mut keyframe_paths = Vec::new();
    for i in 0..kf_count {
        let frac = if kf_count == 1 {
            0.25
        } else {
            i as f64 / (kf_count - 1) as f64
        };
        let t = (duration_sec * frac).clamp(0.0, (duration_sec - 0.1).max(0.0));
        let out_jpg = kf_dir.join(format!("frame-{i:02}.jpg"));
        if let Ok(st) = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                &format!("{t:.2}"),
                "-i",
            ])
            .arg(video_path)
            .args(["-frames:v", "1", "-vf", "scale=360:-2", "-q:v", "4"])
            .arg(&out_jpg)
            .status()
            && st.success()
            && out_jpg.is_file()
        {
            keyframe_paths.push(out_jpg.to_string_lossy().into_owned());
        }
    }

    // 5. Synthesize a starter DeclarativeTemplateRecipe reflecting detected cadence, mood & transitions
    let suggested_slot_kind = if duration_sec <= 4.5 {
        TemplateSlotKind::Hook
    } else if detected_cuts_sec.len() >= 3 {
        TemplateSlotKind::Body
    } else {
        TemplateSlotKind::FullReel
    };

    let mut sfx_cues = Vec::new();
    if has_blackout_strobes {
        sfx_cues.push(DeclarativeSfxCue {
            library_id: "sfx_riser".into(),
            offset_fraction: 0.35,
            on_every_cut: false,
            gain_db: -8.0,
        });
        sfx_cues.push(DeclarativeSfxCue {
            library_id: "sfx_metal_hit".into(),
            offset_fraction: 0.65,
            on_every_cut: false,
            gain_db: -5.5,
        });
    } else if !detected_cuts_sec.is_empty() {
        sfx_cues.push(DeclarativeSfxCue {
            library_id: "sfx_whoosh".into(),
            offset_fraction: 0.0,
            on_every_cut: true,
            gain_db: -7.0,
        });
    }

    let color = if average_luma < 85.0 {
        Some(DeclarativeColorAdjustments {
            preset_id: Some("moody_noir".into()),
            intensity: 0.72,
            contrast: 0.15,
            ..Default::default()
        })
    } else {
        None
    };

    let suggested_declarative_recipe = DeclarativeTemplateRecipe {
        target_duration_ms: (duration_sec.min(18.0) * 1000.0).round() as u32,
        beat_slice_ms: (detected_cuts_sec.len() >= 2)
            .then_some(median_shot_duration_ms.clamp(250, 2500)),
        max_slices: (detected_cuts_sec.len() + 1).clamp(2, 10) as u8,
        blackout_strobe: has_blackout_strobes,
        transition_kind: if has_blackout_strobes {
            Some(TransitionKind::DipToBlack)
        } else if detected_cuts_sec.len() >= 2 {
            Some(TransitionKind::ZoomIn)
        } else {
            None
        },
        transition_ms: 180,
        bw_opener_ms: has_bw_segment.then_some(1400),
        color,
        sfx_cues,
        music_library_id: Some(if median_shot_duration_ms < 1200 {
            "upbeat_creator".into()
        } else {
            "lofi_drift".into()
        }),
        music_gain_db: -16.0,
        music_ducking_db: -10.0,
        ..Default::default()
    };

    let mut notes = vec![format!(
        "Detected {} cut(s), median shot {:.2}s, average luma {:.1}.",
        detected_cuts_sec.len(),
        median_shot_duration_ms as f64 / 1000.0,
        average_luma
    )];
    if has_blackout_strobes {
        notes.push(
            "Detected blackout strobe frames — mapped to DipToBlack + Riser/Metal Hit SFX.".into(),
        );
    }
    if has_bw_segment {
        notes.push("Detected B&W-to-color contrast shift — enabled bwOpenerMs.".into());
    }
    notes.push(
        "Inspect `keyframePaths` to capture typography colors, fonts, and hook copy, then save with `save_custom_template` or apply with `compose_video_templates`."
            .into(),
    );

    Ok(ReferenceVideoAnalysis {
        video_path: video_path.to_string_lossy().into_owned(),
        width,
        height,
        aspect_ratio,
        is_portrait_9x16: is_portrait,
        duration_sec: (duration_sec * 100.0).round() / 100.0,
        detected_cuts_sec,
        shot_durations_ms,
        median_shot_duration_ms,
        has_blackout_strobes,
        has_bw_segment,
        average_luma,
        keyframe_paths,
        suggested_slot_kind,
        suggested_declarative_recipe,
        notes,
    })
}

/// Convenience helper for converting a saved custom template input into a full `VideoTemplate`.
#[allow(clippy::too_many_arguments)]
pub fn build_custom_video_template(
    id: String,
    name: String,
    tagline: String,
    description: String,
    slot_kind: TemplateSlotKind,
    aspect_scope: AspectRatioScope,
    accent_hex: String,
    agent_directives: String,
    declarative: DeclarativeTemplateRecipe,
) -> VideoTemplate {
    let canvas = match aspect_scope {
        AspectRatioScope::Landscape16x9Only => ProjectCanvas::Landscape16x9,
        _ => ProjectCanvas::Vertical9x16,
    };
    let category = match aspect_scope {
        AspectRatioScope::Landscape16x9Only => TemplateCategory::Landscape16x9,
        _ => TemplateCategory::ViralReel9x16,
    };
    let dur_sec = (declarative.target_duration_ms / 1000).clamp(2, 60);
    VideoTemplate {
        id,
        name,
        recipe_version: "1.0-custom".into(),
        tagline,
        description,
        category,
        slot_kind,
        aspect_scope,
        is_legacy: false,
        is_custom: true,
        accent_hex,
        badge: format!("Custom · {}", slot_kind.label()),
        canvas,
        is_beta: false,
        default_duration_sec: dur_sec,
        min_duration_sec: 2,
        max_duration_sec: (dur_sec * 3).clamp(10, 60),
        required_roles: vec![],
        editable_controls: vec!["edit_hook_title".into(), "mute_music".into()],
        supported_render_capabilities: vec![
            "native_preview".into(),
            "native_mp4".into(),
            "mcp_mp4".into(),
            "composable_blocks".into(),
        ],
        filter_name: declarative
            .color
            .as_ref()
            .and_then(|c| c.preset_id.clone())
            .unwrap_or_else(|| "Custom".into()),
        transition_name: declarative
            .transition_kind
            .map(|k| k.display_name().to_string())
            .unwrap_or_else(|| "Hard cuts".into()),
        music_title: declarative
            .music_library_id
            .clone()
            .unwrap_or_else(|| "SFX / Voice-first".into()),
        caption_summary: if declarative.text_cues.is_empty() {
            "Clean visual".into()
        } else {
            format!("{} text cue(s)", declarative.text_cues.len())
        },
        zoom_summary: if declarative.zoom_scale.is_some() {
            "Punch-in zoom".into()
        } else {
            "Natural framing".into()
        },
        agent_creative_directives: agent_directives,
        declarative: Some(declarative),
    }
}
