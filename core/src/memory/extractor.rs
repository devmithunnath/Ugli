//! Zero-token deterministic Reference Style Extractor (`extract_style_profile`).
//! Analyzes 1..=5 finished `.ugli` projects locally in Rust to produce a ready-to-save
//! `StylePlaybook` with measurable metrics, human-readable summary, and confidence breakdown.
use super::model::{
    EditingDnaError, GLOBAL_DEFAULT_PLAYBOOK_ID, SfxIntensity, SilenceMode, StructuredPreferences,
    StylePlaybook, is_builtin_playbook_id, sanitize_text, slugify_name,
};
use crate::audio::library::AudioClipKind;
use crate::cutlist::kept::kept_ranges_for_project;
use crate::model::{
    audio_mix::AudioEndMode,
    transition::{MAX_TRANSITION_MS, MIN_TRANSITION_MS, TransitionKind},
};
use crate::project::{Document, load as load_project};
use crate::time::FLICKS_PER_SECOND;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const MIN_EXTRACTOR_PROJECTS: usize = 1;
pub const MAX_EXTRACTOR_PROJECTS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedStyleMetrics {
    pub projects_analyzed: usize,
    pub total_edited_duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_kept_clip_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_kept_clip_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_kept_pause_ms: Option<u32>,
    pub transitions_observed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zooms_per_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfx_per_min: Option<f64>,
    pub captions_enabled_ratio: f32,
    pub voice_polish_enabled_ratio: f32,
    pub music_enabled_ratio: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedStyleReport {
    pub playbook: StylePlaybook,
    pub metrics: ExtractedStyleMetrics,
    pub summary: String,
    pub confidence_breakdown: BTreeMap<String, f32>,
}

fn median_f64(mut vals: Vec<f64>) -> Option<f64> {
    vals.retain(|v| v.is_finite());
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        Some((vals[mid - 1] + vals[mid]) * 0.5)
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn modal_string(items: &[String]) -> Option<(String, f32)> {
    if items.is_empty() {
        return None;
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for item in items {
        *counts.entry(item.as_str()).or_default() += 1;
    }
    let (best, count) = counts.into_iter().max_by_key(|(_, c)| *c)?;
    Some((best.to_string(), count as f32 / items.len() as f32))
}

fn domain_confidence(sample_projects: usize, total_projects: usize, consistency: f32) -> f32 {
    if sample_projects == 0 || total_projects == 0 {
        return 0.0;
    }
    let coverage = sample_projects as f32 / total_projects as f32;
    let volume_factor = match total_projects {
        1 => 0.72,
        2 => 0.85,
        3 => 0.93,
        _ => 0.98,
    };
    (coverage * volume_factor * consistency.clamp(0.4, 1.0)).clamp(0.1, 0.98)
}

/// Extract deterministic editing DNA from 1..=5 finished `.ugli` project paths (0 LLM tokens).
pub fn extract_style_profile(
    project_paths: &[&Path],
    playbook_name: Option<&str>,
) -> Result<ExtractedStyleReport, EditingDnaError> {
    if !(MIN_EXTRACTOR_PROJECTS..=MAX_EXTRACTOR_PROJECTS).contains(&project_paths.len()) {
        return Err(EditingDnaError::invalid(
            "projects",
            format!(
                "provide between {MIN_EXTRACTOR_PROJECTS} and {MAX_EXTRACTOR_PROJECTS} finished .ugli projects"
            ),
        ));
    }

    let mut docs = Vec::with_capacity(project_paths.len());
    for path in project_paths {
        let loaded = load_project(path).map_err(|e| {
            EditingDnaError::invalid(
                "projects",
                format!("could not open `{}`: {e}", path.display()),
            )
        })?;
        docs.push(loaded.document);
    }
    let refs: Vec<&Document> = docs.iter().collect();
    extract_style_profile_from_documents(&refs, playbook_name)
}

/// Pure zero-token style analyzer operating directly on loaded `Document`s.
pub fn extract_style_profile_from_documents(
    docs: &[&Document],
    playbook_name: Option<&str>,
) -> Result<ExtractedStyleReport, EditingDnaError> {
    if !(MIN_EXTRACTOR_PROJECTS..=MAX_EXTRACTOR_PROJECTS).contains(&docs.len()) {
        return Err(EditingDnaError::invalid(
            "projects",
            format!(
                "provide between {MIN_EXTRACTOR_PROJECTS} and {MAX_EXTRACTOR_PROJECTS} documents"
            ),
        ));
    }

    let n = docs.len();
    let mut prefs = StructuredPreferences::default();
    let mut confidence_breakdown = BTreeMap::new();

    let mut kept_clip_secs = Vec::<f64>::new();
    let mut kept_pause_ms = Vec::<f64>::new();
    let mut total_edited_sec = 0.0_f64;

    let mut transition_freq: BTreeMap<String, (usize, TransitionKind)> = BTreeMap::new();
    let mut transition_durations = Vec::<f64>::new();
    let mut j_cut_leads = Vec::<f64>::new();
    let mut projects_with_transitions = 0usize;

    let mut total_zooms = 0usize;
    let mut zoom_mins = Vec::<f64>::new();
    let mut zoom_maxs = Vec::<f64>::new();
    let mut drift_zooms = 0usize;
    let mut projects_with_zooms = 0usize;

    let mut captions_on_count = 0usize;
    let mut caption_presets = Vec::<String>::new();
    let mut caption_positions = Vec::<String>::new();
    let mut caption_max_words = Vec::<f64>::new();
    let mut caption_highlight_on = 0usize;
    let mut caption_highlight_colors = Vec::<String>::new();
    let mut caption_highlight_styles = Vec::<String>::new();

    let mut color_presets = Vec::<String>::new();
    let mut color_intensities = Vec::<f64>::new();
    let mut projects_with_color = 0usize;

    let mut voice_polish_on = 0usize;
    let mut voice_lufs = Vec::<f64>::new();

    let mut music_on = 0usize;
    let mut music_gains = Vec::<f64>::new();
    let mut music_ducks = Vec::<f64>::new();
    let mut music_end_modes = Vec::<String>::new();
    let mut total_sfx = 0usize;

    for doc in docs {
        // 1. Pacing: kept clips and kept inter-sentence pauses.
        if let Ok(kept) = kept_ranges_for_project(&doc.project, &doc.cuts) {
            for seg in &kept {
                let sec = seg.range.duration().0 as f64 / FLICKS_PER_SECOND as f64;
                if sec > 0.05 {
                    kept_clip_secs.push(sec);
                    total_edited_sec += sec;
                }
            }
            // Inter-sentence pauses inside the same source that were NOT cut out.
            for win in doc.sentences.windows(2) {
                let a = &win[0];
                let b = &win[1];
                if a.source_id == b.source_id && b.range.start() > a.range.end() {
                    let gap_start = a.range.end();
                    let gap_end = b.range.start();
                    let kept_gap = kept.iter().any(|k| {
                        k.source_id == a.source_id
                            && k.range.start() <= gap_start
                            && k.range.end() >= gap_end
                    });
                    if kept_gap {
                        let ms =
                            (gap_end.0 - gap_start.0) as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
                        if (100.0..=5_000.0).contains(&ms) {
                            kept_pause_ms.push(ms);
                        }
                    }
                }
            }
        }

        // 2. Transitions & J-cuts.
        if !doc.project.transitions.is_empty() {
            projects_with_transitions += 1;
            for tr in &doc.project.transitions {
                let entry = transition_freq
                    .entry(tr.kind.id().to_string())
                    .or_insert((0, tr.kind));
                entry.0 += 1;
                transition_durations.push(f64::from(tr.duration_ms));
                if tr.audio_lead_in_ms > 0 {
                    j_cut_leads.push(f64::from(tr.audio_lead_in_ms));
                }
            }
        }

        // 3. Zooms & continuous drift.
        if !doc.project.zoom_sections.is_empty() {
            projects_with_zooms += 1;
            total_zooms += doc.project.zoom_sections.len();
            for z in &doc.project.zoom_sections {
                let a = z.start_scale.unwrap_or(z.scale);
                let b = z.end_scale.unwrap_or(z.scale);
                zoom_mins.push(a.min(b));
                zoom_maxs.push(a.max(b));
                if z.start_scale.is_some() && z.end_scale.is_some() && (a - b).abs() >= 0.02 {
                    drift_zooms += 1;
                }
            }
        }

        // 4. Captions.
        if doc.captions.enabled {
            captions_on_count += 1;
            let st = &doc.captions.style;
            caption_presets.push(st.preset.clone());
            caption_positions.push(st.position.clone());
            if let Some(w) = st.max_words_per_cue {
                caption_max_words.push(f64::from(w));
            }
            if st.active_word_highlight {
                caption_highlight_on += 1;
                caption_highlight_colors.push(st.highlight_color.clone());
                caption_highlight_styles.push(st.highlight_style.clone());
            }
        }

        // 5. Color & Look.
        let mut had_color = false;
        for g in &doc.project.color_grades {
            if let Some(ref pid) = g.preset_id {
                color_presets.push(pid.clone());
                had_color = true;
            }
            color_intensities.push(g.intensity);
        }
        if had_color {
            projects_with_color += 1;
        }

        // 6. Voice Polish.
        if doc.project.voice_polish.enabled {
            voice_polish_on += 1;
            voice_lufs.push(doc.project.voice_polish.target_lufs);
        }

        // 7. Music & SFX.
        let mut proj_has_music = false;
        for clip in &doc.project.audio_clips {
            if clip.muted {
                continue;
            }
            match clip.kind {
                AudioClipKind::Music => {
                    proj_has_music = true;
                    music_gains.push(clip.gain_db);
                    music_ducks.push(clip.ducking_db);
                    music_end_modes.push(match clip.end_mode {
                        AudioEndMode::Fade => "fade".into(),
                        AudioEndMode::MusicalSting => "musical_sting".into(),
                    });
                }
                AudioClipKind::Sfx => {
                    total_sfx += 1;
                }
            }
        }
        if !proj_has_music
            && let Some(ref mt) = doc.project.music_track
            && !mt.muted
        {
            proj_has_music = true;
            music_gains.push(mt.base_gain_db);
            music_ducks.push(mt.ducking_db);
            music_end_modes.push("fade".into());
        }
        if proj_has_music {
            music_on += 1;
        }
    }

    // Aggregate pacing.
    let median_kept_clip_sec = median_f64(kept_clip_secs.clone()).map(round2);
    let mean_kept_clip_sec = if kept_clip_secs.is_empty() {
        None
    } else {
        Some(round2(
            kept_clip_secs.iter().sum::<f64>() / kept_clip_secs.len() as f64,
        ))
    };
    if let Some(med_clip) = median_kept_clip_sec {
        prefs.target_cut_cadence_sec = Some((med_clip as f32).clamp(1.0, 60.0));
        confidence_breakdown.insert("pacing".into(), domain_confidence(n, n, 0.9));
    }
    let median_kept_pause_ms =
        median_f64(kept_pause_ms).map(|ms| ms.round().clamp(100.0, 5000.0) as u32);
    if let Some(pause_ms) = median_kept_pause_ms {
        prefs.min_pause_keep_ms = Some(pause_ms);
        prefs.silence_mode = Some(if pause_ms <= 350 {
            SilenceMode::Faster
        } else if pause_ms <= 650 {
            SilenceMode::Fast
        } else {
            SilenceMode::Natural
        });
    }

    // Aggregate transitions.
    if !transition_freq.is_empty() {
        let mut sorted: Vec<(usize, TransitionKind)> = transition_freq.into_values().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.0));
        prefs.preferred_transitions = Some(sorted.into_iter().take(3).map(|(_, k)| k).collect());
        if let Some(med_dur) = median_f64(transition_durations) {
            prefs.default_transition_ms =
                Some((med_dur.round() as u32).clamp(MIN_TRANSITION_MS, MAX_TRANSITION_MS));
        }
        if let Some(med_j) = median_f64(j_cut_leads) {
            prefs.j_cut_lead_in_ms = Some((med_j.round() as u32).clamp(0, 2000));
        }
        confidence_breakdown.insert(
            "transitions".into(),
            domain_confidence(projects_with_transitions, n, 0.88),
        );
    }

    // Aggregate zooms.
    let total_minutes = (total_edited_sec / 60.0).max(0.0);
    let zooms_per_min = if total_minutes > 0.05 {
        Some(round2(total_zooms as f64 / total_minutes))
    } else {
        None
    };
    if total_zooms > 0 {
        prefs.enable_auto_zooms = Some(true);
        let lo = median_f64(zoom_mins).unwrap_or(1.0).clamp(1.0, 3.0);
        let hi = median_f64(zoom_maxs).unwrap_or(lo).clamp(lo, 3.0);
        prefs.zoom_scale_range = Some([round2(lo) as f32, round2(hi) as f32]);
        prefs.prefer_continuous_drift = Some(drift_zooms * 2 >= total_zooms);
        confidence_breakdown.insert(
            "zooms".into(),
            domain_confidence(projects_with_zooms, n, 0.9),
        );
    }

    // Aggregate captions.
    let captions_ratio = captions_on_count as f32 / n as f32;
    prefs.captions_enabled = Some(captions_ratio >= 0.5);
    if captions_on_count > 0 {
        let mut cap_consistency = 1.0_f32;
        if let Some((preset, ratio)) = modal_string(&caption_presets) {
            prefs.caption_preset = Some(preset);
            cap_consistency = cap_consistency.min(ratio);
        }
        if let Some((pos, ratio)) = modal_string(&caption_positions) {
            prefs.preferred_caption_position = Some(pos);
            cap_consistency = cap_consistency.min(ratio);
        }
        if let Some(med_words) = median_f64(caption_max_words) {
            prefs.caption_max_words = Some((med_words.round() as u8).clamp(2, 5));
        }
        let hl_on = caption_highlight_on * 2 >= captions_on_count;
        prefs.active_word_highlight = Some(hl_on);
        if hl_on {
            if let Some((hex, _)) = modal_string(&caption_highlight_colors) {
                prefs.highlight_color_hex = Some(hex);
            }
            if let Some((style, _)) = modal_string(&caption_highlight_styles) {
                prefs.highlight_style = Some(style);
            }
        }
        confidence_breakdown.insert(
            "captions".into(),
            domain_confidence(captions_on_count, n, cap_consistency),
        );
    }

    // Aggregate color.
    if let Some((preset, ratio)) = modal_string(&color_presets) {
        prefs.preferred_color_preset = Some(preset);
        if let Some(med_int) = median_f64(color_intensities) {
            prefs.filter_intensity = Some(round2(med_int.clamp(0.0, 1.0)) as f32);
        }
        confidence_breakdown.insert(
            "color".into(),
            domain_confidence(projects_with_color, n, ratio),
        );
    }

    // Aggregate voice polish.
    let vp_ratio = voice_polish_on as f32 / n as f32;
    prefs.voice_polish_enabled = Some(vp_ratio >= 0.5);
    if let Some(med_lufs) = median_f64(voice_lufs) {
        prefs.voice_target_lufs = Some(round1(med_lufs.clamp(-24.0, -10.0)));
        confidence_breakdown.insert(
            "voicePolish".into(),
            domain_confidence(voice_polish_on, n, 0.92),
        );
    }

    // Aggregate music & SFX.
    let music_ratio = music_on as f32 / n as f32;
    prefs.music_enabled = Some(music_ratio >= 0.5);
    if let Some(med_gain) = median_f64(music_gains) {
        prefs.default_music_gain_db = Some(round1(med_gain.clamp(-60.0, 18.0)));
    }
    if let Some(med_duck) = median_f64(music_ducks) {
        prefs.default_music_ducking_db = Some(round1(med_duck.clamp(-30.0, 0.0)));
    }
    if let Some((mode, _)) = modal_string(&music_end_modes) {
        prefs.music_end_mode = Some(if mode == "musical_sting" {
            AudioEndMode::MusicalSting
        } else {
            AudioEndMode::Fade
        });
    }
    let sfx_per_min = if total_minutes > 0.05 {
        Some(round2(total_sfx as f64 / total_minutes))
    } else if total_sfx > 0 {
        Some(total_sfx as f64)
    } else {
        Some(0.0)
    };
    if let Some(rate) = sfx_per_min {
        prefs.sfx_intensity = Some(if rate < 0.05 {
            SfxIntensity::None
        } else if rate <= 2.5 {
            SfxIntensity::Subtle
        } else {
            SfxIntensity::Punchy
        });
    }
    if music_on > 0 || total_sfx > 0 {
        confidence_breakdown.insert(
            "audio".into(),
            domain_confidence(music_on.max(usize::from(total_sfx > 0)), n, 0.9),
        );
    }

    prefs.validate()?;

    let raw_name = playbook_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if n == 1 {
                format!("{} Style", docs[0].project.name.trim())
            } else {
                format!("Extracted Style ({n} Projects)")
            }
        });
    let clean_name = sanitize_text("playbookName", &raw_name, 80)?;
    let mut slug = slugify_name(&clean_name);
    if is_builtin_playbook_id(&slug) {
        slug = format!("extracted_{slug}");
    }

    let now = Utc::now();
    let playbook = StylePlaybook {
        id: slug,
        name: clean_name,
        description: format!(
            "Extracted locally (0 LLM tokens) from {n} finished Ugli project{}.",
            if n == 1 { "" } else { "s" }
        ),
        is_builtin: false,
        parent_playbook_id: Some(GLOBAL_DEFAULT_PLAYBOOK_ID.to_string()),
        preferences: prefs.clone(),
        pinned_notes: Vec::new(),
        created_at: now,
        updated_at: now,
    };

    // Build concise human-readable summary.
    let mut highlights = Vec::new();
    if let Some(cadence) = median_kept_clip_sec {
        highlights.push(format!("~{cadence:.1}s median clip pacing"));
    }
    if let Some(g) = prefs.default_music_gain_db {
        highlights.push(format!("music {g:.1} dB"));
    }
    if let Some(w) = prefs.caption_max_words {
        highlights.push(format!("{w}-word captions"));
    }
    if let Some(ref cp) = prefs.preferred_color_preset {
        highlights.push(format!("`{cp}` look"));
    }
    if let Some(lufs) = prefs.voice_target_lufs {
        highlights.push(format!("voice {lufs:.1} LUFS"));
    }
    let summary = if highlights.is_empty() {
        format!("Analyzed {n} project(s) with baseline Ugli defaults.")
    } else {
        format!("Extracted from {n} project(s): {}.", highlights.join(", "))
    };

    let metrics = ExtractedStyleMetrics {
        projects_analyzed: n,
        total_edited_duration_sec: round2(total_edited_sec),
        median_kept_clip_sec,
        mean_kept_clip_sec,
        median_kept_pause_ms,
        transitions_observed: transition_durations_count(docs),
        zooms_per_min,
        sfx_per_min,
        captions_enabled_ratio: captions_ratio,
        voice_polish_enabled_ratio: vp_ratio,
        music_enabled_ratio: music_ratio,
    };

    Ok(ExtractedStyleReport {
        playbook,
        metrics,
        summary,
        confidence_breakdown,
    })
}

fn transition_durations_count(docs: &[&Document]) -> usize {
    docs.iter().map(|d| d.project.transitions.len()).sum()
}
