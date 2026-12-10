use super::recording_layout::{MAX_LAYOUT_PRESETS, RecordingPictureEdits, SavedLayoutPreset};
use super::{
    ModelError, ProjectId, SourceId,
    source::{Source, SourceFraming},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum ProjectCanvas {
    /// Legacy pre-D44 package: follows the first included source until changed.
    #[default]
    Legacy,
    /// Upload default before the first usable video resolves the canvas.
    MatchFirstVideo,
    /// Explicit 16:9 Landscape project canvas.
    Landscape16x9,
    /// Explicit 9:16 Vertical project canvas (Reels, Shorts, TikTok).
    Vertical9x16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ProjectData")]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub format_version: u32,
    pub rulebook_id: String,
    #[serde(default)]
    pub canvas: ProjectCanvas,
    /// Back-to-front draw order, also preserved across source reordering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timed_texts: Vec<super::timed_text::TimedText>,
    sources: Vec<Source>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub animations: Vec<super::animation::ClipAnimation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recording_layouts: Vec<RecordingPictureEdits>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout_presets: Vec<SavedLayoutPreset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zoom_sections: Vec<super::zoom::ZoomSection>,
    #[serde(default, skip_serializing_if = "super::zoom::CursorStyle::is_default")]
    pub cursor_style: super::zoom::CursorStyle,
    #[serde(
        default,
        skip_serializing_if = "super::audio_mix::AudioMixSettings::is_default"
    )]
    pub audio_mix: super::audio_mix::AudioMixSettings,
    #[serde(
        default,
        skip_serializing_if = "super::audio_mix::VoicePolishSettings::is_default"
    )]
    pub voice_polish: super::audio_mix::VoicePolishSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_track: Option<super::audio_mix::MusicTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_clips: Vec<super::audio_mix::AudioTrackClip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_version_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<super::version::SequenceVersion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_overlays: Vec<super::overlay::MediaOverlay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redaction_masks: Vec<super::overlay::RedactionMask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub color_grades: Vec<super::color::ColorGrade>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<super::transition::ClipTransition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_template: Option<super::templates::AppliedTemplateRecord>,
    /// Composable multi-template stack (Hooks, Bodies, Closings, Looks, Audio, Full Reels).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_templates: Vec<super::templates::AppliedTemplateBlock>,
    /// Optional occurrence-aware sequence order (empty = legacy chronological source order).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_instances: Vec<super::sequence::SequenceInstance>,
    /// Native non-destructive freeze-frame holds (Batch 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freeze_frames: Vec<super::slate::FreezeFrameHold>,
    /// Native branded intro/outro slate clips (Batch 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slate_clips: Vec<super::slate::SlateClip>,
    /// Non-destructive speed ramp segments (Batch 10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub speed_segments: Vec<super::speed::ClipSpeedSegment>,
    /// Freeform V1 clip spatial & opacity transforms (`LITE-10`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_transforms: Vec<super::transform::V1ClipTransform>,
    /// Dynamic `YuNet` ONNX `9:16` speaker-pan reframing tracks (`LITE-06`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reframe_tracks: Vec<crate::media::face_onnx::SourceReframeTrack>,
    /// Native LGPL pixel VFX stacks (`GFX-09`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_vfx_stacks: Vec<super::vfx::ClipVfxStack>,
    /// Reusable parameterized & custom motion-graphics asset definitions (`GFX-03`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphic_assets: Vec<super::graphic::GraphicAsset>,
    /// Cumulative AI token & cost ledger persisted across saves, versions, and undo (Batch T5).
    #[serde(default)]
    pub ai_usage: super::ai_usage::ProjectAiUsageLedger,
    /// Optional per-project Editing DNA override ("Just for this video", never leaks globally).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_style_override: Option<crate::memory::ProjectStyleOverride>,
    /// Lightweight AI baseline snapshot captured after AI passes for passive export-diff learning (M2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_baseline: Option<crate::memory::AiBaselineSnapshot>,
    pub ai_cost_total_usd: f64,
}
#[derive(Deserialize)]
struct ProjectData {
    id: ProjectId,
    name: String,
    created_at: DateTime<Utc>,
    format_version: u32,
    rulebook_id: String,
    #[serde(default)]
    canvas: ProjectCanvas,
    #[serde(default)]
    timed_texts: Vec<super::timed_text::TimedText>,
    sources: Vec<Source>,
    #[serde(default)]
    animations: Vec<super::animation::ClipAnimation>,
    #[serde(default)]
    recording_layouts: Vec<RecordingPictureEdits>,
    #[serde(default)]
    layout_presets: Vec<SavedLayoutPreset>,
    #[serde(default)]
    zoom_sections: Vec<super::zoom::ZoomSection>,
    #[serde(default)]
    cursor_style: super::zoom::CursorStyle,
    #[serde(default)]
    audio_mix: super::audio_mix::AudioMixSettings,
    #[serde(default)]
    voice_polish: super::audio_mix::VoicePolishSettings,
    #[serde(default)]
    music_track: Option<super::audio_mix::MusicTrack>,
    #[serde(default)]
    audio_clips: Vec<super::audio_mix::AudioTrackClip>,
    #[serde(default)]
    active_version_id: Option<String>,
    #[serde(default)]
    versions: Vec<super::version::SequenceVersion>,
    #[serde(default)]
    media_overlays: Vec<super::overlay::MediaOverlay>,
    #[serde(default)]
    redaction_masks: Vec<super::overlay::RedactionMask>,
    #[serde(default)]
    color_grades: Vec<super::color::ColorGrade>,
    #[serde(default)]
    transitions: Vec<super::transition::ClipTransition>,
    #[serde(default)]
    applied_template: Option<super::templates::AppliedTemplateRecord>,
    #[serde(default)]
    applied_templates: Vec<super::templates::AppliedTemplateBlock>,
    #[serde(default)]
    sequence_instances: Vec<super::sequence::SequenceInstance>,
    #[serde(default)]
    freeze_frames: Vec<super::slate::FreezeFrameHold>,
    #[serde(default)]
    slate_clips: Vec<super::slate::SlateClip>,
    #[serde(default)]
    speed_segments: Vec<super::speed::ClipSpeedSegment>,
    #[serde(default)]
    clip_transforms: Vec<super::transform::V1ClipTransform>,
    #[serde(default)]
    reframe_tracks: Vec<crate::media::face_onnx::SourceReframeTrack>,
    #[serde(default)]
    clip_vfx_stacks: Vec<super::vfx::ClipVfxStack>,
    #[serde(default)]
    graphic_assets: Vec<super::graphic::GraphicAsset>,
    #[serde(default)]
    ai_usage: super::ai_usage::ProjectAiUsageLedger,
    #[serde(default)]
    project_style_override: Option<crate::memory::ProjectStyleOverride>,
    #[serde(default)]
    ai_baseline: Option<crate::memory::AiBaselineSnapshot>,
    #[serde(default)]
    ai_cost_total_usd: f64,
}
impl TryFrom<ProjectData> for Project {
    type Error = ModelError;
    fn try_from(data: ProjectData) -> Result<Self, Self::Error> {
        let result = Self {
            id: data.id,
            name: data.name,
            created_at: data.created_at,
            format_version: data.format_version,
            rulebook_id: data.rulebook_id,
            canvas: data.canvas,
            timed_texts: data.timed_texts,
            sources: data.sources,
            animations: data.animations,
            recording_layouts: data.recording_layouts,
            layout_presets: data.layout_presets,
            zoom_sections: data.zoom_sections,
            cursor_style: data.cursor_style,
            audio_mix: data.audio_mix,
            voice_polish: data.voice_polish,
            music_track: data.music_track,
            audio_clips: data.audio_clips,
            active_version_id: data.active_version_id,
            versions: data.versions,
            media_overlays: data.media_overlays,
            redaction_masks: data.redaction_masks,
            color_grades: data.color_grades,
            transitions: data.transitions,
            applied_template: data.applied_template,
            applied_templates: data.applied_templates,
            sequence_instances: data.sequence_instances,
            freeze_frames: data.freeze_frames,
            slate_clips: data.slate_clips,
            speed_segments: data.speed_segments,
            clip_transforms: data.clip_transforms,
            reframe_tracks: data.reframe_tracks,
            clip_vfx_stacks: data.clip_vfx_stacks,
            graphic_assets: data.graphic_assets,
            ai_cost_total_usd: data.ai_cost_total_usd.max(data.ai_usage.estimated_cost_usd),
            ai_usage: data.ai_usage,
            project_style_override: data.project_style_override,
            ai_baseline: data.ai_baseline,
        };
        result.validate()?;
        Ok(result)
    }
}
impl Project {
    /// A change to captions or analysis alone should never invalidate encoded playback media.
    pub(crate) fn playback_effects_key(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        if self.zoom_sections.is_empty()
            && self.redaction_masks.is_empty()
            && self.media_overlays.is_empty()
            && self.color_grades.is_empty()
            && !self.cursor_style.enabled
            && self.audio_mix == Default::default()
            && !self.voice_polish.is_active()
            && self.music_track.as_ref().is_none_or(|m| m.muted)
            && self.audio_clips.iter().all(|c| c.muted)
            && self.freeze_frames.is_empty()
            && self.slate_clips.is_empty()
            && self.speed_segments.is_empty()
            && self.clip_transforms.is_empty()
            && self.reframe_tracks.is_empty()
            && self.clip_vfx_stacks.is_empty()
            && self.graphic_assets.is_empty()
        {
            return None;
        }
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(
                (
                    &self.zoom_sections,
                    &self.redaction_masks,
                    &self.media_overlays,
                    &self.color_grades,
                    &self.cursor_style,
                    &self.audio_mix,
                    &self.voice_polish,
                    &self.music_track,
                ),
                (
                    &self.audio_clips,
                    &self.freeze_frames,
                    &self.slate_clips,
                    &self.speed_segments,
                    &self.clip_transforms,
                    &self.reframe_tracks,
                    &self.clip_vfx_stacks,
                    &self.graphic_assets,
                ),
            ),
        )
        .expect("validated effects");
        Some(format!("{:x}", digest.finalize()))
    }
    pub fn new(name: String, rulebook_id: String) -> Self {
        Self::with_canvas(name, rulebook_id, ProjectCanvas::Legacy)
    }
    pub fn with_canvas(name: String, rulebook_id: String, canvas: ProjectCanvas) -> Self {
        Self {
            id: ProjectId::new(),
            name,
            created_at: Utc::now(),
            format_version: 1,
            rulebook_id,
            canvas,
            sources: vec![],
            animations: vec![],
            timed_texts: vec![],
            recording_layouts: vec![],
            layout_presets: vec![],
            zoom_sections: vec![],
            cursor_style: Default::default(),
            audio_mix: Default::default(),
            voice_polish: Default::default(),
            music_track: None,
            audio_clips: vec![],
            active_version_id: None,
            versions: vec![],
            media_overlays: vec![],
            redaction_masks: vec![],
            color_grades: vec![],
            transitions: vec![],
            applied_template: None,
            applied_templates: vec![],
            sequence_instances: vec![],
            freeze_frames: vec![],
            slate_clips: vec![],
            speed_segments: vec![],
            clip_transforms: vec![],
            reframe_tracks: vec![],
            clip_vfx_stacks: vec![],
            graphic_assets: vec![],
            ai_usage: super::ai_usage::ProjectAiUsageLedger::default(),
            project_style_override: None,
            ai_baseline: None,
            ai_cost_total_usd: 0.0,
        }
    }
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }
    pub fn picture_edits(&self, id: SourceId) -> RecordingPictureEdits {
        let key = id.as_uuid().to_string();
        self.recording_layouts
            .iter()
            .find(|x| x.source_id == key)
            .cloned()
            .unwrap_or_else(|| RecordingPictureEdits::empty(key))
    }
    pub fn replace_picture_edits(&mut self, edits: RecordingPictureEdits) {
        self.recording_layouts
            .retain(|x| x.source_id != edits.source_id);
        if !edits.is_empty() {
            self.recording_layouts.push(edits);
        }
    }
    pub fn set_canvas(&mut self, canvas: ProjectCanvas) {
        self.canvas = canvas;
    }
    /// Returns true when the project is effectively edited in 9:16 portrait orientation.
    pub fn is_portrait_9x16(&self) -> bool {
        match self.canvas {
            ProjectCanvas::Vertical9x16 => true,
            ProjectCanvas::Landscape16x9 => false,
            ProjectCanvas::MatchFirstVideo | ProjectCanvas::Legacy => self
                .sources
                .first()
                .is_some_and(|s| s.display_height > s.display_width),
        }
    }
    pub fn effective_aspect_label(&self) -> &'static str {
        if self.is_portrait_9x16() {
            "9:16"
        } else {
            "16:9"
        }
    }
    pub fn set_source_framing(
        &mut self,
        id: SourceId,
        framing: SourceFraming,
    ) -> Result<SourceFraming, ModelError> {
        framing.validate()?;
        let source = self
            .sources
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(ModelError::Invalid("unknown source"))?;
        let previous = source.framing.clone();
        source.framing = framing;
        let sid_str = id.as_uuid().to_string();
        self.reframe_tracks.retain(|rt| rt.source_id != sid_str);
        Ok(previous)
    }
    /// Resolve `MatchFirstVideo` once from the first usable source's upright display geometry.
    pub fn resolve_canvas_if_matching(&mut self, first: &Source) {
        if self.canvas != ProjectCanvas::MatchFirstVideo {
            return;
        }
        let (w, h) = first.effective_display_size();
        self.canvas = if h > w {
            ProjectCanvas::Vertical9x16
        } else {
            ProjectCanvas::Landscape16x9
        };
    }
    pub(crate) fn extend_source(&mut self, id: SourceId, duration: crate::time::Time) {
        let source = self
            .sources
            .iter_mut()
            .find(|s| s.id == id)
            .expect("known source");
        debug_assert!(duration > source.duration);
        source.duration = duration;
        source.file_fingerprint.duration = duration;
    }
    pub fn add_source(&mut self, mut source: Source) -> Result<(), ModelError> {
        source.validate()?;
        if self.sources.iter().any(|s| s.id == source.id) {
            return Err(ModelError::Invalid("duplicate source ID"));
        }
        source.order = u32::try_from(self.sources.len())
            .map_err(|_| ModelError::Invalid("too many sources"))?;
        if self.sources.is_empty() {
            self.resolve_canvas_if_matching(&source);
        }
        self.sources.push(source);
        Ok(())
    }

    /// Atomically replace the ordered `sources` list from a validated revision snapshot.
    pub(crate) fn restore_sources(&mut self, mut sources: Vec<Source>) -> Result<(), ModelError> {
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for (idx, source) in sources.iter_mut().enumerate() {
            source.order =
                u32::try_from(idx).map_err(|_| ModelError::Invalid("too many sources"))?;
            source.validate()?;
            if !ids.insert(source.id) || !paths.insert(source.path.clone()) {
                return Err(ModelError::Invalid("duplicate source in snapshot"));
            }
        }
        self.sources = sources;
        Ok(())
    }

    /// Materializes `sequence_instances` from the current chronological kept ranges when empty
    /// so Ugli Core projects maintain a single magnetic Edited Sequence Clock from import #1.
    pub fn ensure_sequence_instances(&mut self, cuts: &crate::cutlist::CutList) {
        if !self.sequence_instances.is_empty() || self.sources.is_empty() {
            return;
        }
        let Ok(kept) = crate::cutlist::kept::kept_ranges(&self.sources, cuts) else {
            return;
        };
        let mut instances = Vec::with_capacity(kept.len());
        for seg in kept {
            if instances.len() >= super::sequence::MAX_SEQUENCE_INSTANCES {
                break;
            }
            instances.push(super::sequence::SequenceInstance {
                id: format!("seq-{}", uuid::Uuid::now_v7()),
                source_id: seg.source_id,
                start_flicks: seg.range.start().0,
                end_flicks: seg.range.end().0,
                role: None,
                label: None,
            });
        }
        if super::sequence::validate_sequence_instances(&instances, &self.sources).is_ok() {
            self.sequence_instances = instances;
        }
    }

    /// Compare-and-replace after off-thread media validation; preserve edit identity, timing, and framing.
    pub fn relink_source(
        &mut self,
        expected: &Source,
        mut replacement: Source,
    ) -> Result<(), ModelError> {
        replacement.validate()?;
        if expected.id != replacement.id
            || expected.order != replacement.order
            || expected.duration != replacement.duration
            || expected.frame_rate != replacement.frame_rate
            || self
                .sources
                .iter()
                .any(|s| s.id != expected.id && s.path == replacement.path)
        {
            return Err(ModelError::Invalid(
                "replacement identity or timing mismatch",
            ));
        }
        let current = self
            .sources
            .iter_mut()
            .find(|s| s.id == expected.id)
            .ok_or(ModelError::Invalid("unknown source"))?;
        if current != expected {
            return Err(ModelError::Invalid("source changed during relink"));
        }
        replacement.framing = current.framing.clone();
        *current = replacement;
        Ok(())
    }

    /// A complete permutation; callers serialize this against active source jobs.
    pub fn reorder_sources(&mut self, order: &[SourceId]) -> Result<(), ModelError> {
        let expected: BTreeSet<_> = self.sources.iter().map(|s| s.id).collect();
        if order.len() != self.sources.len()
            || order.iter().copied().collect::<BTreeSet<_>>() != expected
        {
            return Err(ModelError::Invalid(
                "source order must be a complete permutation",
            ));
        }
        let mut reordered = Vec::with_capacity(order.len());
        for (index, id) in order.iter().enumerate() {
            let mut source = self
                .sources
                .iter()
                .find(|s| &s.id == id)
                .cloned()
                .ok_or(ModelError::Invalid("unknown source"))?;
            source.order =
                u32::try_from(index).map_err(|_| ModelError::Invalid("too many sources"))?;
            reordered.push(source);
        }
        self.sources = reordered;
        Ok(())
    }
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.format_version != 1 {
            return Err(ModelError::Invalid("unsupported project format"));
        }
        if !self.ai_cost_total_usd.is_finite() || self.ai_cost_total_usd < 0.0 {
            return Err(ModelError::Invalid("invalid estimated cost"));
        }
        super::animation::validate_project(&self.animations, &self.sources)?;
        let mut ids = BTreeSet::new();
        let mut text_ids = BTreeSet::new();
        for item in &self.timed_texts {
            item.validate(&self.sources)?;
            if !text_ids.insert(&item.id) {
                return Err(ModelError::Invalid("duplicate timed text ID"));
            }
        }
        for (index, source) in self.sources.iter().enumerate() {
            source.validate()?;
            if source.order as usize != index || !ids.insert(source.id) {
                return Err(ModelError::Invalid(
                    "source IDs and orders must be unique and ordered from zero",
                ));
            }
        }
        let mut edited = BTreeSet::new();
        for layout in &self.recording_layouts {
            let source = self
                .sources
                .iter()
                .find(|s| s.id.as_uuid().to_string() == layout.source_id)
                .ok_or(ModelError::Invalid("unknown recording layout source"))?;
            if !edited.insert(source.id) {
                return Err(ModelError::Invalid("duplicate recording layout"));
            }
            layout.validate(source.duration.0)?;
        }
        if self.layout_presets.len() > MAX_LAYOUT_PRESETS {
            return Err(ModelError::Invalid("too many saved layout presets"));
        }
        let mut preset_ids = BTreeSet::new();
        for preset in &self.layout_presets {
            preset.validate()?;
            if !preset_ids.insert(&preset.id) {
                return Err(ModelError::Invalid("duplicate layout preset ID"));
            }
        }
        self.cursor_style.validate()?;
        self.audio_mix.validate()?;
        self.voice_polish.validate()?;
        if let Some(music) = &self.music_track {
            music.validate()?;
        }
        if self.audio_clips.len() > super::audio_mix::MAX_AUDIO_CLIPS {
            return Err(ModelError::Invalid("too many audio clips"));
        }
        let mut audio_clip_ids = BTreeSet::new();
        for clip in &self.audio_clips {
            clip.validate()?;
            if !audio_clip_ids.insert(&clip.id) {
                return Err(ModelError::Invalid("duplicate audio clip ID"));
            }
        }
        if self.versions.len() > super::version::MAX_SEQUENCE_VERSIONS {
            return Err(ModelError::Invalid("too many sequence versions"));
        }
        let mut version_ids = BTreeSet::new();
        for v in &self.versions {
            v.validate(&self.sources)?;
            if !version_ids.insert(&v.id) {
                return Err(ModelError::Invalid("duplicate sequence version ID"));
            }
        }
        if let Some(active) = &self.active_version_id
            && !self.versions.is_empty()
            && !version_ids.contains(active)
        {
            return Err(ModelError::Invalid("active version ID not found"));
        }
        if self.zoom_sections.len() > super::zoom::MAX_ZOOM_SECTIONS {
            return Err(ModelError::Invalid("too many zoom sections"));
        }
        let mut zoom_ids = BTreeSet::new();
        for z in &self.zoom_sections {
            let source = self
                .sources
                .iter()
                .find(|s| s.id.as_uuid().to_string() == z.source_id)
                .ok_or(ModelError::Invalid("unknown zoom section source"))?;
            if !zoom_ids.insert(&z.id) {
                return Err(ModelError::Invalid("duplicate zoom section ID"));
            }
            z.validate(source.duration.0)?;
        }
        if self.media_overlays.len() > super::overlay::MAX_MEDIA_OVERLAYS {
            return Err(ModelError::Invalid("too many media overlays"));
        }
        let mut ovl_ids = BTreeSet::new();
        for o in &self.media_overlays {
            o.validate(&self.sources)?;
            if !ovl_ids.insert(&o.id) {
                return Err(ModelError::Invalid("duplicate media overlay ID"));
            }
        }
        if self.redaction_masks.len() > super::overlay::MAX_REDACTION_MASKS {
            return Err(ModelError::Invalid("too many redaction masks"));
        }
        let mut mask_ids = BTreeSet::new();
        for m in &self.redaction_masks {
            m.validate(&self.sources)?;
            if !mask_ids.insert(&m.id) {
                return Err(ModelError::Invalid("duplicate redaction mask ID"));
            }
        }
        let mut grade_sources = BTreeSet::new();
        for g in &self.color_grades {
            g.validate(&self.sources)?;
            if !grade_sources.insert(&g.source_id) {
                return Err(ModelError::Invalid("duplicate color grade for source"));
            }
        }
        if self.transitions.len() > super::transition::MAX_TRANSITIONS {
            return Err(ModelError::Invalid("too many transitions"));
        }
        let mut tr_ids = BTreeSet::new();
        let mut tr_seams = BTreeSet::new();
        for tr in &self.transitions {
            tr.validate()?;
            if !tr_ids.insert(&tr.id) || !tr_seams.insert(tr.seam_index) {
                return Err(ModelError::Invalid("duplicate transition ID or seam index"));
            }
        }
        if let Some(ref tpl) = self.applied_template {
            tpl.validate()?;
        }
        let mut block_ids = BTreeSet::new();
        for block in &self.applied_templates {
            block.validate()?;
            if !block_ids.insert(&block.block_id) {
                return Err(ModelError::Invalid("duplicate applied template block ID"));
            }
        }
        super::sequence::validate_sequence_instances(&self.sequence_instances, &self.sources)?;
        if self.freeze_frames.len() > super::slate::MAX_FREEZE_FRAMES {
            return Err(ModelError::Invalid("too many freeze frames"));
        }
        let mut freeze_ids = BTreeSet::new();
        for f in &self.freeze_frames {
            f.validate(&self.sources)?;
            if !freeze_ids.insert(&f.id) {
                return Err(ModelError::Invalid("duplicate freeze frame ID"));
            }
        }
        if self.slate_clips.len() > super::slate::MAX_SLATE_CLIPS {
            return Err(ModelError::Invalid("too many slate clips"));
        }
        let mut slate_ids = BTreeSet::new();
        for s in &self.slate_clips {
            s.validate()?;
            if !slate_ids.insert(&s.id) {
                return Err(ModelError::Invalid("duplicate slate clip ID"));
            }
        }
        if self.speed_segments.len() > super::speed::MAX_SPEED_SEGMENTS {
            return Err(ModelError::Invalid("too many speed segments"));
        }
        let mut speed_ids = BTreeSet::new();
        for sp in &self.speed_segments {
            sp.validate(&self.sources)?;
            if !speed_ids.insert(&sp.id) {
                return Err(ModelError::Invalid("duplicate speed segment ID"));
            }
        }
        if self.clip_transforms.len() > super::transform::MAX_CLIP_TRANSFORMS {
            return Err(ModelError::Invalid("too many clip transforms"));
        }
        let mut transform_keys = BTreeSet::new();
        for ct in &self.clip_transforms {
            ct.validate(&self.sources)?;
            if !transform_keys.insert((&ct.source_id, ct.instance_id.as_deref())) {
                return Err(ModelError::Invalid("duplicate clip transform target"));
            }
        }
        if self.reframe_tracks.len() > crate::media::face_onnx::MAX_REFRAME_TRACKS {
            return Err(ModelError::Invalid("too many reframe tracks"));
        }
        let mut reframe_sources = BTreeSet::new();
        for rt in &self.reframe_tracks {
            rt.validate(&self.sources)?;
            if !reframe_sources.insert(&rt.source_id) {
                return Err(ModelError::Invalid("duplicate reframe track source"));
            }
        }
        if self.clip_vfx_stacks.len() > super::vfx::MAX_CLIP_VFX_STACKS {
            return Err(ModelError::Invalid("too many clip vfx stacks"));
        }
        let mut vfx_ids = BTreeSet::new();
        for stack in &self.clip_vfx_stacks {
            stack.validate(&self.sources)?;
            if !vfx_ids.insert(&stack.id) {
                return Err(ModelError::Invalid("duplicate clip vfx stack id"));
            }
        }
        if self.graphic_assets.len() > super::graphic::MAX_GRAPHIC_ASSETS {
            return Err(ModelError::Invalid("too many graphic assets"));
        }
        let mut gfx_ids = BTreeSet::new();
        for g in &self.graphic_assets {
            g.validate(&self.sources)?;
            if !gfx_ids.insert(&g.id) {
                return Err(ModelError::Invalid("duplicate graphic asset id"));
            }
        }
        for o in &self.media_overlays {
            if let Some(ref gid) = o.graphic_asset_id
                && !gfx_ids.contains(gid)
            {
                return Err(ModelError::Invalid(
                    "media overlay references unknown graphicAssetId",
                ));
            }
        }
        if let Some(ref style_override) = self.project_style_override {
            style_override
                .validate()
                .map_err(|_| ModelError::Invalid("invalid project style override"))?;
        }
        Ok(())
    }
}
