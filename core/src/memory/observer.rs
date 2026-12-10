//! Passive Studio / Export-Diff Learning Observer (`ai_baseline -> final_export`).
//! Pure, sub-millisecond parameter delta extraction that emits weighted `ObservationInput`s
//! without duplicating media or polluting global memory when `"Just for this video"` is set.
use super::learning::{ObservationInput, record_observation};
use super::model::{
    EditingDnaError, LearnedRule, MotionPlacement, ProjectStyleContext, SilenceMode,
    StructuredPreferences,
};
use super::resolver::match_builtin_playbook;
use super::store::EditingDnaStore;
use crate::audio::library::AudioClipKind;
use crate::model::{audio_mix::AudioEndMode, cut::CutStatus, transition::TransitionKind};
use crate::project::Document;
use crate::settings::memory::FeedbackSignalKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const EXPORT_SHIPPED_WEIGHT: f32 = 3.0;
pub const MID_EDIT_TWEAK_WEIGHT: f32 = 1.0;

/// Lightweight parameter snapshot captured when an AI pass commits a revision
/// (zero media duplication, ~400 bytes in `project.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBaselineSnapshot {
    pub revision: u64,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub music_present: bool,
    #[serde(default)]
    pub music_muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_ducking_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_end_mode: Option<AudioEndMode>,
    #[serde(default)]
    pub captions_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_max_words: Option<u8>,
    #[serde(default)]
    pub active_word_highlight: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_color_hex: Option<String>,
    #[serde(default)]
    pub transition_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dominant_transition_kind: Option<TransitionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_transition_ms: Option<u32>,
    #[serde(default)]
    pub zoom_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom_scale_range: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_intensity: Option<f32>,
    #[serde(default)]
    pub voice_polish_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_target_lufs: Option<f64>,
    #[serde(default)]
    pub motion_graphic_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_motion_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_cut_ids: Vec<String>,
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

fn extract_music_state(
    doc: &Document,
) -> (bool, bool, Option<f64>, Option<f64>, Option<AudioEndMode>) {
    let music_clips: Vec<_> = doc
        .project
        .audio_clips
        .iter()
        .filter(|c| c.kind == AudioClipKind::Music)
        .collect();
    if !music_clips.is_empty() {
        let all_muted = music_clips.iter().all(|c| c.muted);
        let active: Vec<_> = music_clips.iter().copied().filter(|c| !c.muted).collect();
        let sample = if active.is_empty() {
            &music_clips
        } else {
            &active
        };
        let gain = median_f64(sample.iter().map(|c| c.gain_db).collect());
        let duck = median_f64(sample.iter().map(|c| c.ducking_db).collect());
        let end_mode = sample.first().map(|c| c.end_mode);
        return (true, all_muted, gain, duck, end_mode);
    }
    if let Some(ref mt) = doc.project.music_track {
        return (
            true,
            mt.muted,
            Some(mt.base_gain_db),
            Some(mt.ducking_db),
            Some(AudioEndMode::Fade),
        );
    }
    (false, false, None, None, None)
}

fn dominant_transition(doc: &Document) -> (usize, Option<TransitionKind>, Option<u32>) {
    let count = doc.project.transitions.len();
    if count == 0 {
        return (0, None, None);
    }
    let mut freq: BTreeMap<String, (usize, TransitionKind)> = BTreeMap::new();
    for t in &doc.project.transitions {
        let entry = freq.entry(t.kind.id().to_string()).or_insert((0, t.kind));
        entry.0 += 1;
    }
    let dom = freq.into_values().max_by_key(|(n, _)| *n).map(|(_, k)| k);
    let dur = median_f64(
        doc.project
            .transitions
            .iter()
            .map(|t| f64::from(t.duration_ms))
            .collect(),
    )
    .map(|v| v.round() as u32);
    (count, dom, dur)
}

fn zoom_summary(doc: &Document) -> (usize, Option<[f32; 2]>) {
    let count = doc.project.zoom_sections.len();
    if count == 0 {
        return (0, None);
    }
    let mut mins = Vec::with_capacity(count);
    let mut maxs = Vec::with_capacity(count);
    for z in &doc.project.zoom_sections {
        let a = z.start_scale.unwrap_or(z.scale);
        let b = z.end_scale.unwrap_or(z.scale);
        mins.push(a.min(b));
        maxs.push(a.max(b));
    }
    let lo = median_f64(mins).unwrap_or(1.0).clamp(1.0, 3.0) as f32;
    let hi = median_f64(maxs)
        .unwrap_or(f64::from(lo))
        .clamp(f64::from(lo), 3.0) as f32;
    (count, Some([lo, hi]))
}

fn motion_graphic_summary(doc: &Document) -> (usize, Option<f64>) {
    let count = doc.project.animations.len();
    if count == 0 {
        return (0, None);
    }
    let ys: Vec<f64> = doc
        .project
        .animations
        .iter()
        .filter_map(|anim| {
            let layer_ys: Vec<f64> = anim
                .scene
                .layers
                .iter()
                .flat_map(|l| l.keys.iter().map(|k| k.y))
                .collect();
            median_f64(layer_ys)
        })
        .collect();
    (count, median_f64(ys))
}

impl AiBaselineSnapshot {
    /// Capture a lightweight parameter baseline from the current `Document`.
    pub fn capture(doc: &Document, revision: u64) -> Self {
        let (music_present, music_muted, music_gain_db, music_ducking_db, music_end_mode) =
            extract_music_state(doc);
        let (transition_count, dominant_transition_kind, median_transition_ms) =
            dominant_transition(doc);
        let (zoom_count, zoom_scale_range) = zoom_summary(doc);
        let (motion_graphic_count, median_motion_y) = motion_graphic_summary(doc);

        let color_preset = doc
            .project
            .color_grades
            .iter()
            .find_map(|g| g.preset_id.clone());
        let color_intensity = median_f64(
            doc.project
                .color_grades
                .iter()
                .map(|g| g.intensity)
                .collect(),
        )
        .map(|v| v as f32);

        let approved_cut_ids: Vec<String> = doc
            .cuts
            .all()
            .filter(|c| c.status == CutStatus::Approved)
            .map(|c| c.id.as_uuid().to_string())
            .take(512)
            .collect();

        Self {
            revision,
            captured_at: Utc::now(),
            music_present,
            music_muted,
            music_gain_db,
            music_ducking_db,
            music_end_mode,
            captions_enabled: doc.captions.enabled,
            caption_preset: Some(doc.captions.style.preset.clone()),
            caption_position: Some(doc.captions.style.position.clone()),
            caption_max_words: doc.captions.style.max_words_per_cue,
            active_word_highlight: doc.captions.style.active_word_highlight,
            highlight_color_hex: Some(doc.captions.style.highlight_color.clone()),
            transition_count,
            dominant_transition_kind,
            median_transition_ms,
            zoom_count,
            zoom_scale_range,
            color_preset,
            color_intensity,
            voice_polish_enabled: doc.project.voice_polish.enabled,
            voice_target_lufs: doc
                .project
                .voice_polish
                .enabled
                .then_some(doc.project.voice_polish.target_lufs),
            motion_graphic_count,
            median_motion_y,
            approved_cut_ids,
        }
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Pure, sub-millisecond delta analyzer comparing an AI baseline snapshot against the creator's
/// current/exported `Document`. Returns weighted `ObservationInput`s scoped to the active playbook.
pub fn analyze_export_diff(
    baseline: &AiBaselineSnapshot,
    current_doc: &Document,
    context: &ProjectStyleContext,
    weight: f32,
    observed_at: Option<DateTime<Utc>>,
) -> Vec<ObservationInput> {
    if current_doc
        .project
        .project_style_override
        .as_ref()
        .is_some_and(|ov| ov.exclude_from_learning)
    {
        return Vec::new();
    }

    let scope_id = current_doc
        .project
        .project_style_override
        .as_ref()
        .and_then(|ov| ov.playbook_id.clone())
        .unwrap_or_else(|| match_builtin_playbook(context).to_string());
    let project_id = context
        .project_id
        .or(Some(current_doc.project.id.as_uuid()));

    let mut signals = Vec::new();

    // 1. Music: muted/removed, gainDb, duckingDb, endMode.
    let (cur_music_present, cur_music_muted, cur_gain, cur_duck, cur_end_mode) =
        extract_music_state(current_doc);
    if baseline.music_present && !baseline.music_muted && (!cur_music_present || cur_music_muted) {
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "music_enabled".into(),
            summary: "Prefer videos without background music".into(),
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some("false".into()),
            preferences: StructuredPreferences {
                music_enabled: Some(false),
                ..Default::default()
            },
            observed_at,
        });
    } else if cur_music_present && !cur_music_muted {
        if let (Some(b_gain), Some(c_gain)) = (baseline.music_gain_db, cur_gain)
            && (c_gain - b_gain).abs() >= 1.5
        {
            let g = round1(c_gain);
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::AudioAdjusted,
                scope_playbook_id: scope_id.clone(),
                preference_key: "default_music_gain_db".into(),
                summary: format!("Keep music level around {g:.1} dB"),
                project_id,
                weight,
                numeric_value: Some(g),
                categorical_value: None,
                preferences: StructuredPreferences {
                    default_music_gain_db: Some(g),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if let (Some(b_duck), Some(c_duck)) = (baseline.music_ducking_db, cur_duck)
            && (c_duck - b_duck).abs() >= 1.5
        {
            let d = round1(c_duck);
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::AudioAdjusted,
                scope_playbook_id: scope_id.clone(),
                preference_key: "default_music_ducking_db".into(),
                summary: format!("Duck music by {d:.1} dB under speech"),
                project_id,
                weight,
                numeric_value: Some(d),
                categorical_value: None,
                preferences: StructuredPreferences {
                    default_music_ducking_db: Some(d),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if let (Some(b_mode), Some(c_mode)) = (baseline.music_end_mode, cur_end_mode)
            && b_mode != c_mode
        {
            let mode_str = match c_mode {
                AudioEndMode::Fade => "fade",
                AudioEndMode::MusicalSting => "musical_sting",
            };
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::AudioAdjusted,
                scope_playbook_id: scope_id.clone(),
                preference_key: "music_end_mode".into(),
                summary: if c_mode == AudioEndMode::MusicalSting {
                    "End music beds with a beat-aligned musical sting".into()
                } else {
                    "Fade music beds smoothly at the end".into()
                },
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some(mode_str.into()),
                preferences: StructuredPreferences {
                    music_end_mode: Some(c_mode),
                    ..Default::default()
                },
                observed_at,
            });
        }
    }

    // 2. Captions: enabled toggle, preset, position, max_words, highlight color.
    if baseline.captions_enabled != current_doc.captions.enabled {
        let on = current_doc.captions.enabled;
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::CaptionStyled,
            scope_playbook_id: scope_id.clone(),
            preference_key: "captions_enabled".into(),
            summary: if on {
                "Enable captions by default".into()
            } else {
                "Keep captions off by default".into()
            },
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some(on.to_string()),
            preferences: StructuredPreferences {
                captions_enabled: Some(on),
                ..Default::default()
            },
            observed_at,
        });
    }
    if current_doc.captions.enabled {
        let st = &current_doc.captions.style;
        if baseline.caption_preset.as_deref() != Some(st.preset.as_str()) {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::CaptionStyled,
                scope_playbook_id: scope_id.clone(),
                preference_key: "caption_preset".into(),
                summary: format!("Use `{}` caption style", st.preset),
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some(st.preset.clone()),
                preferences: StructuredPreferences {
                    caption_preset: Some(st.preset.clone()),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if baseline.caption_position.as_deref() != Some(st.position.as_str()) {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::CaptionStyled,
                scope_playbook_id: scope_id.clone(),
                preference_key: "preferred_caption_position".into(),
                summary: format!("Place captions at the {}", st.position),
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some(st.position.clone()),
                preferences: StructuredPreferences {
                    preferred_caption_position: Some(st.position.clone()),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if baseline.caption_max_words != st.max_words_per_cue
            && let Some(words) = st.max_words_per_cue
        {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::CaptionStyled,
                scope_playbook_id: scope_id.clone(),
                preference_key: "caption_max_words".into(),
                summary: format!("Chunk kinetic captions to {words} words per cue"),
                project_id,
                weight,
                numeric_value: Some(f64::from(words)),
                categorical_value: None,
                preferences: StructuredPreferences {
                    caption_max_words: Some(words),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if baseline.highlight_color_hex.as_deref() != Some(st.highlight_color.as_str())
            && st.active_word_highlight
        {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::CaptionStyled,
                scope_playbook_id: scope_id.clone(),
                preference_key: "highlight_color_hex".into(),
                summary: format!("Highlight active caption words with {}", st.highlight_color),
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some(st.highlight_color.clone()),
                preferences: StructuredPreferences {
                    active_word_highlight: Some(true),
                    highlight_color_hex: Some(st.highlight_color.clone()),
                    ..Default::default()
                },
                observed_at,
            });
        }
    }

    // 3. Transitions: removed vs adjusted kind/duration.
    let (cur_tr_count, cur_tr_kind, cur_tr_ms) = dominant_transition(current_doc);
    if baseline.transition_count > 0 && cur_tr_count == 0 {
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::General,
            scope_playbook_id: scope_id.clone(),
            preference_key: "preferred_transitions".into(),
            summary: "Prefer clean hard cuts without transitions".into(),
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some("none".into()),
            preferences: StructuredPreferences {
                preferred_transitions: Some(Vec::new()),
                ..Default::default()
            },
            observed_at,
        });
    } else if let Some(kind) = cur_tr_kind {
        if baseline.dominant_transition_kind != Some(kind) {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::General,
                scope_playbook_id: scope_id.clone(),
                preference_key: "preferred_transitions".into(),
                summary: format!("Prefer {} clip transitions", kind.display_name()),
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some(kind.id().into()),
                preferences: StructuredPreferences {
                    preferred_transitions: Some(vec![kind]),
                    ..Default::default()
                },
                observed_at,
            });
        }
        if let (Some(b_ms), Some(c_ms)) = (baseline.median_transition_ms, cur_tr_ms)
            && (i64::from(c_ms) - i64::from(b_ms)).abs() >= 60
        {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::General,
                scope_playbook_id: scope_id.clone(),
                preference_key: "default_transition_ms".into(),
                summary: format!("Use {c_ms} ms transition duration"),
                project_id,
                weight,
                numeric_value: Some(f64::from(c_ms)),
                categorical_value: None,
                preferences: StructuredPreferences {
                    default_transition_ms: Some(c_ms),
                    ..Default::default()
                },
                observed_at,
            });
        }
    }

    // 4. Zooms: removed or scale adjusted.
    let (cur_zoom_count, cur_zoom_range) = zoom_summary(current_doc);
    if baseline.zoom_count > 0 && cur_zoom_count == 0 {
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::ZoomAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "enable_auto_zooms".into(),
            summary: "Skip automatic zoom punch-ins".into(),
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some("false".into()),
            preferences: StructuredPreferences {
                enable_auto_zooms: Some(false),
                ..Default::default()
            },
            observed_at,
        });
    } else if let (Some([b_lo, b_hi]), Some([c_lo, c_hi])) =
        (baseline.zoom_scale_range, cur_zoom_range)
        && ((c_hi - b_hi).abs() >= 0.08 || (c_lo - b_lo).abs() >= 0.08)
    {
        let lo = round2(f64::from(c_lo)) as f32;
        let hi = round2(f64::from(c_hi)) as f32;
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::ZoomAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "zoom_scale_range".into(),
            summary: format!("Keep zoom scale around {lo:.2}x–{hi:.2}x"),
            project_id,
            weight,
            numeric_value: Some(f64::from(hi)),
            categorical_value: None,
            preferences: StructuredPreferences {
                enable_auto_zooms: Some(true),
                zoom_scale_range: Some([lo, hi]),
                ..Default::default()
            },
            observed_at,
        });
    }

    // 5. Color Grades: preset or intensity changed.
    let cur_color_preset = current_doc
        .project
        .color_grades
        .iter()
        .find_map(|g| g.preset_id.clone());
    if cur_color_preset.is_some() && cur_color_preset != baseline.color_preset {
        let preset = cur_color_preset.clone().unwrap();
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::ColorGraded,
            scope_playbook_id: scope_id.clone(),
            preference_key: "preferred_color_preset".into(),
            summary: format!("Use `{preset}` look preset"),
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some(preset.clone()),
            preferences: StructuredPreferences {
                preferred_color_preset: Some(preset),
                ..Default::default()
            },
            observed_at,
        });
    }
    let cur_color_intensity = median_f64(
        current_doc
            .project
            .color_grades
            .iter()
            .map(|g| g.intensity)
            .collect(),
    )
    .map(|v| v as f32);
    if let (Some(b_int), Some(c_int)) = (baseline.color_intensity, cur_color_intensity)
        && (c_int - b_int).abs() >= 0.12
    {
        let v = round2(f64::from(c_int)) as f32;
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::ColorGraded,
            scope_playbook_id: scope_id.clone(),
            preference_key: "filter_intensity".into(),
            summary: format!("Keep filter intensity around {:.0}%", v * 100.0),
            project_id,
            weight,
            numeric_value: Some(f64::from(v)),
            categorical_value: None,
            preferences: StructuredPreferences {
                filter_intensity: Some(v),
                ..Default::default()
            },
            observed_at,
        });
    }

    // 6. Voice Polish: enabled or target LUFS changed.
    let vp = &current_doc.project.voice_polish;
    if baseline.voice_polish_enabled != vp.enabled {
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "voice_polish_enabled".into(),
            summary: if vp.enabled {
                "Enable voice polish by default".into()
            } else {
                "Keep voice polish disabled by default".into()
            },
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some(vp.enabled.to_string()),
            preferences: StructuredPreferences {
                voice_polish_enabled: Some(vp.enabled),
                ..Default::default()
            },
            observed_at,
        });
    } else if vp.enabled
        && let Some(b_lufs) = baseline.voice_target_lufs
        && (vp.target_lufs - b_lufs).abs() >= 1.0
    {
        let lufs = round1(vp.target_lufs);
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::AudioAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "voice_target_lufs".into(),
            summary: format!("Normalize voice loudness to {lufs:.1} LUFS"),
            project_id,
            weight,
            numeric_value: Some(lufs),
            categorical_value: None,
            preferences: StructuredPreferences {
                voice_target_lufs: Some(lufs),
                ..Default::default()
            },
            observed_at,
        });
    }

    // 7. Motion graphics: vertical placement shift.
    let (_, cur_motion_y) = motion_graphic_summary(current_doc);
    if let (Some(b_y), Some(c_y)) = (baseline.median_motion_y, cur_motion_y)
        && (c_y - b_y).abs() >= 0.10
    {
        let placement = if c_y < 0.35 {
            MotionPlacement::Top
        } else if c_y > 0.65 {
            MotionPlacement::Bottom
        } else {
            MotionPlacement::Center
        };
        let label = match placement {
            MotionPlacement::Top => "top",
            MotionPlacement::Center => "center",
            MotionPlacement::Bottom => "bottom",
            MotionPlacement::Auto => "auto",
        };
        signals.push(ObservationInput {
            kind: FeedbackSignalKind::GraphicAdjusted,
            scope_playbook_id: scope_id.clone(),
            preference_key: "default_placement".into(),
            summary: format!("Place motion graphics in the {label} zone"),
            project_id,
            weight,
            numeric_value: None,
            categorical_value: Some(label.into()),
            preferences: StructuredPreferences {
                default_placement: Some(placement),
                ..Default::default()
            },
            observed_at,
        });
    }

    // 8. Cuts undone/restored since AI baseline.
    if !baseline.approved_cut_ids.is_empty() {
        let restored_count = baseline
            .approved_cut_ids
            .iter()
            .filter(|id| {
                current_doc
                    .cuts
                    .all()
                    .find(|c| c.id.as_uuid().to_string() == **id)
                    .is_none_or(|c| c.status != CutStatus::Approved)
            })
            .count();
        if restored_count >= 2 {
            signals.push(ObservationInput {
                kind: FeedbackSignalKind::CutUndone,
                scope_playbook_id: scope_id,
                preference_key: "silence_mode".into(),
                summary: "Use natural pacing (keep more breathing pauses)".into(),
                project_id,
                weight,
                numeric_value: None,
                categorical_value: Some("natural".into()),
                preferences: StructuredPreferences {
                    silence_mode: Some(SilenceMode::Natural),
                    ..Default::default()
                },
                observed_at,
            });
        }
    }

    signals
}

/// Receipt returned after running passive export-diff observation against `EditingDnaStore`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportLearningReceipt {
    pub skipped_excluded: bool,
    pub skipped_disabled: bool,
    pub signals_emitted: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_pending_suggestions: Vec<LearnedRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_promoted_rules: Vec<LearnedRule>,
}

/// Run passive export-diff learning against the global `EditingDnaStore` if the project has an
/// `ai_baseline`, is not excluded (`"Just for this video"`), and global learning is enabled.
pub fn observe_project_export_diff(
    store: &EditingDnaStore,
    doc: &Document,
    has_mouse_telemetry: bool,
    is_export_shipped: bool,
) -> Result<ExportLearningReceipt, EditingDnaError> {
    if doc
        .project
        .project_style_override
        .as_ref()
        .is_some_and(|ov| ov.exclude_from_learning)
    {
        return Ok(ExportLearningReceipt {
            skipped_excluded: true,
            ..Default::default()
        });
    }
    let Some(ref baseline) = doc.project.ai_baseline else {
        return Ok(ExportLearningReceipt::default());
    };

    let context = ProjectStyleContext::from_project(&doc.project, has_mouse_telemetry);
    let weight = if is_export_shipped {
        EXPORT_SHIPPED_WEIGHT
    } else {
        MID_EDIT_TWEAK_WEIGHT
    };
    let inputs = analyze_export_diff(baseline, doc, &context, weight, None);
    if inputs.is_empty() {
        return Ok(ExportLearningReceipt::default());
    }

    let (_, receipt) = store.transact(|dna| {
        if !dna.learning_enabled {
            return Ok(ExportLearningReceipt {
                skipped_disabled: true,
                ..Default::default()
            });
        }
        let existing_pending_ids: std::collections::BTreeSet<String> = dna
            .pending_suggestions()
            .into_iter()
            .map(|r| r.id.clone())
            .collect();

        let mut receipt = ExportLearningReceipt::default();
        for inp in inputs {
            let outcome = record_observation(dna, inp)?;
            if outcome.recorded {
                receipt.signals_emitted += 1;
            }
            if let Some(rule) = outcome.promoted_rule {
                if outcome.auto_promoted {
                    receipt.auto_promoted_rules.push(rule);
                } else if !existing_pending_ids.contains(&rule.id) {
                    receipt.new_pending_suggestions.push(rule);
                }
            }
        }
        Ok(receipt)
    })?;

    Ok(receipt)
}
