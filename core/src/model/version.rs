//! Non-destructive multi-version sequences sharing one `.ugli` project's media (AGT-07).
use super::{
    ModelError, SourceId, animation::ClipAnimation, audio_mix::AudioMixSettings, cut::Cut,
    project::ProjectCanvas, recording_layout::RecordingPictureEdits, timed_text::TimedText,
    zoom::ZoomSection,
};
use crate::time::Time;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_SEQUENCE_VERSIONS: usize = 24;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceVersion {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub canvas: ProjectCanvas,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<Cut>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_sources: Vec<SourceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_splits: Vec<(SourceId, Time)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recording_layouts: Vec<RecordingPictureEdits>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zoom_sections: Vec<ZoomSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timed_texts: Vec<TimedText>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub animations: Vec<ClipAnimation>,
    #[serde(default, skip_serializing_if = "AudioMixSettings::is_default")]
    pub audio_mix: AudioMixSettings,
    /// Older versions shared these attributes with the live sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<SequencePresentation>,
}

impl SequenceVersion {
    pub fn validate(&self, sources: &[super::source::Source]) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.name.trim().is_empty() {
            return Err(ModelError::Invalid("version id and name must be non-empty"));
        }
        self.audio_mix.validate()?;
        if let Some(p) = &self.presentation {
            p.cursor_style.validate()?;
            p.voice_polish.validate()?;
            if let Some(track) = &p.music_track {
                track.validate()?;
            }
            for overlay in &p.media_overlays {
                overlay.validate(sources)?;
            }
            for mask in &p.redaction_masks {
                mask.validate(sources)?;
            }
            for grade in &p.color_grades {
                grade.validate(sources)?;
            }
            for clip in &p.audio_clips {
                clip.validate()?;
            }
            for tr in &p.transitions {
                tr.validate()?;
            }
            if let Some(ref tpl) = p.applied_template {
                tpl.validate()?;
            }
            for block in &p.applied_templates {
                block.validate()?;
            }
            super::sequence::validate_sequence_instances(&p.sequence_instances, sources)?;
            for f in &p.freeze_frames {
                f.validate(sources)?;
            }
            for s in &p.slate_clips {
                s.validate()?;
            }
            for sp in &p.speed_segments {
                sp.validate(sources)?;
            }
            for ct in &p.clip_transforms {
                ct.validate(sources)?;
            }
            for rt in &p.reframe_tracks {
                rt.validate(sources)?;
            }
            for stack in &p.clip_vfx_stacks {
                stack.validate(sources)?;
            }
            let mut gfx_ids = std::collections::BTreeSet::new();
            for g in &p.graphic_assets {
                g.validate(sources)?;
                if !gfx_ids.insert(&g.id) {
                    return Err(ModelError::Invalid("duplicate version graphic asset id"));
                }
            }
            for o in &p.media_overlays {
                if let Some(ref gid) = o.graphic_asset_id
                    && !gfx_ids.contains(gid)
                {
                    return Err(ModelError::Invalid(
                        "version media overlay references unknown graphicAssetId",
                    ));
                }
            }
            for (id, framing) in &p.framing {
                if !sources.iter().any(|source| source.id == *id) {
                    return Err(ModelError::Invalid("unknown version framing source"));
                }
                framing.validate()?;
            }
            if !p.captions.rules.valid() || !p.captions.style.valid() || !p.captions.visuals.valid()
            {
                return Err(ModelError::Invalid("invalid version caption presentation"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequencePresentation {
    pub media_overlays: Vec<super::overlay::MediaOverlay>,
    pub redaction_masks: Vec<super::overlay::RedactionMask>,
    pub color_grades: Vec<super::color::ColorGrade>,
    pub cursor_style: super::zoom::CursorStyle,
    pub voice_polish: super::audio_mix::VoicePolishSettings,
    pub music_track: Option<super::audio_mix::MusicTrack>,
    pub framing: BTreeMap<SourceId, super::source::SourceFraming>,
    pub captions: SequenceCaptions,
    /// Optional backward-compatible fields added in T2/T4 for full child-version isolation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_clips: Vec<super::audio_mix::AudioTrackClip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<super::transition::ClipTransition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_template: Option<super::templates::AppliedTemplateRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_templates: Vec<super::templates::AppliedTemplateBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_instances: Vec<super::sequence::SequenceInstance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freeze_frames: Vec<super::slate::FreezeFrameHold>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slate_clips: Vec<super::slate::SlateClip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub speed_segments: Vec<super::speed::ClipSpeedSegment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_transforms: Vec<super::transform::V1ClipTransform>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reframe_tracks: Vec<crate::media::face_onnx::SourceReframeTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_vfx_stacks: Vec<super::vfx::ClipVfxStack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphic_assets: Vec<super::graphic::GraphicAsset>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceCaptions {
    pub enabled: bool,
    pub language: String,
    pub hide_fillers: bool,
    pub fix_names: bool,
    pub rules: crate::captions::Rules,
    pub style: crate::captions::Style,
    pub visuals: crate::captions::appearance::Visuals,
    pub edits: crate::captions::TrackEdits,
    pub translations: BTreeMap<String, BTreeMap<String, crate::captions::Translation>>,
}
