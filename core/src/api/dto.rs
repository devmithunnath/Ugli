//! Read projections only: IDs are strings, times are i64 flicks, dates are RFC 3339.
//! Mutable domain records and validated TimeRange/UUID internals stay in Rust.
use crate::model::{
    ModelError,
    cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus},
    piece::{Piece, PieceStatus},
    project::{Project, ProjectCanvas},
    source::{Source, SourceFraming},
    word::{Sentence, Word},
};

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub format_version: u32,
    pub rulebook_id: String,
    pub canvas: ProjectCanvas,
    pub recording_layouts: Vec<crate::model::recording_layout::RecordingPictureEdits>,
    pub source_ids: Vec<String>,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub animations_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub zoom_sections_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "{}"))]
    pub cursor_style_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub layout_presets_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "{}"))]
    pub audio_mix_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "null"))]
    pub music_track_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub audio_clips_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub versions_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub active_version_id: Option<String>,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub media_overlays_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub redaction_masks_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub color_grades_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub transitions_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "null"))]
    pub applied_template_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub applied_templates_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub sequence_instances_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub freeze_frames_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub slate_clips_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "[]"))]
    pub speed_segments_json: String,
    pub timed_texts: Vec<crate::model::timed_text::TimedText>,
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub playback_effects_key: Option<String>,
    #[cfg_attr(feature = "ffi", uniffi(default = "{}"))]
    pub ai_usage_json: String,
    #[cfg_attr(feature = "ffi", uniffi(default = "null"))]
    pub project_style_override_json: String,
    pub ai_cost_total_usd: f64,
}
impl ProjectRecord {
    /// Build a `ProjectRecord` whose `audio_clips_json` reflects live resolved anchor timings
    /// against `cuts` and `transitions` so Studio, live preview, and movie export stay locked.
    pub fn from_project_and_cuts(project: &Project, cuts: &crate::cutlist::CutList) -> Self {
        Self::from_project_cuts_and_words(project, cuts, &[])
    }

    /// Build a `ProjectRecord` whose `audio_clips_json` reflects live resolved anchor timings
    /// across `cuts`, `transitions`, and `words` (preserving `SpokenWord`, `CaptionCue`, and word-anchored `TimedText` SFX).
    pub fn from_project_cuts_and_words(
        project: &Project,
        cuts: &crate::cutlist::CutList,
        words: &[crate::model::word::Word],
    ) -> Self {
        let mut record = Self::from(project);
        let resolved = crate::model::audio_mix::resolved_audio_clips_for_playback_with_words(
            project, cuts, words,
        );
        record.audio_clips_json =
            serde_json::to_string(&resolved).expect("validated resolved audio clips");
        record
    }
}

impl From<&Project> for ProjectRecord {
    fn from(value: &Project) -> Self {
        Self {
            id: value.id.as_uuid().to_string(),
            name: value.name.clone(),
            created_at: value.created_at.to_rfc3339(),
            format_version: value.format_version,
            rulebook_id: value.rulebook_id.clone(),
            canvas: value.canvas,
            animations_json: serde_json::to_string(&value.animations)
                .expect("validated animation data"),
            zoom_sections_json: serde_json::to_string(&value.zoom_sections)
                .expect("validated zoom sections"),
            cursor_style_json: serde_json::to_string(&value.cursor_style)
                .expect("validated cursor style"),
            layout_presets_json: serde_json::to_string(&value.layout_presets)
                .expect("validated layout presets"),
            audio_mix_json: serde_json::to_string(&value.audio_mix).expect("validated audio mix"),
            music_track_json: serde_json::to_string(&value.music_track)
                .expect("validated music track"),
            audio_clips_json: serde_json::to_string(&value.audio_clips)
                .expect("validated audio clips"),
            versions_json: serde_json::to_string(&value.versions)
                .expect("validated sequence versions"),
            active_version_id: value.active_version_id.clone(),
            media_overlays_json: serde_json::to_string(&value.media_overlays)
                .expect("validated media overlays"),
            redaction_masks_json: serde_json::to_string(&value.redaction_masks)
                .expect("validated redaction masks"),
            color_grades_json: serde_json::to_string(&value.color_grades)
                .expect("validated color grades"),
            transitions_json: serde_json::to_string(&value.transitions)
                .expect("validated transitions"),
            applied_template_json: serde_json::to_string(&value.applied_template)
                .expect("validated applied template"),
            applied_templates_json: serde_json::to_string(&value.applied_templates)
                .expect("validated applied template blocks"),
            sequence_instances_json: serde_json::to_string(&value.sequence_instances)
                .expect("validated sequence instances"),
            freeze_frames_json: serde_json::to_string(&value.freeze_frames)
                .expect("validated freeze frames"),
            slate_clips_json: serde_json::to_string(&value.slate_clips)
                .expect("validated slate clips"),
            speed_segments_json: serde_json::to_string(&value.speed_segments)
                .expect("validated speed segments"),
            timed_texts: value.timed_texts.clone(),
            recording_layouts: value.recording_layouts.clone(),
            source_ids: value
                .sources()
                .iter()
                .map(|s| s.id.as_uuid().to_string())
                .collect(),
            playback_effects_key: value.playback_effects_key(),
            ai_usage_json: serde_json::to_string(&value.ai_usage).unwrap_or_else(|_| "{}".into()),
            project_style_override_json: serde_json::to_string(&value.project_style_override)
                .unwrap_or_else(|_| "null".into()),
            ai_cost_total_usd: value
                .ai_cost_total_usd
                .max(value.ai_usage.estimated_cost_usd),
        }
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn model_pricing_rates_json() -> String {
    serde_json::to_string(&crate::model::ai_usage::builtin_model_pricing())
        .unwrap_or_else(|_| "[]".into())
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SourceRecord {
    pub id: String,
    pub order: u32,
    pub path: String,
    pub fingerprint_size_bytes: u64,
    pub fingerprint_modified_at: String,
    pub fingerprint_duration_flicks: i64,
    pub duration_flicks: i64,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub width: u32,
    pub height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub rotation_degrees: u16,
    pub mirrored: bool,
    pub pixel_aspect_num: u32,
    pub pixel_aspect_den: u32,
    pub is_hdr: bool,
    pub orientation_warning: Option<String>,
    pub framing: SourceFraming,
    pub has_audio: bool,
    pub creation_time: Option<String>,
    pub variable_frame_rate: bool,
}
impl TryFrom<&Source> for SourceRecord {
    type Error = ModelError;
    fn try_from(value: &Source) -> Result<Self, Self::Error> {
        value.validate()?;
        Ok(Self {
            id: value.id.as_uuid().to_string(),
            order: value.order,
            path: value
                .path
                .to_str()
                .ok_or(ModelError::Invalid("source path is not UTF-8"))?
                .to_owned(),
            fingerprint_size_bytes: value.file_fingerprint.size_bytes,
            fingerprint_modified_at: value.file_fingerprint.modified_at.to_rfc3339(),
            fingerprint_duration_flicks: value.file_fingerprint.duration.0,
            duration_flicks: value.duration.0,
            frame_rate_num: value.frame_rate.numerator(),
            frame_rate_den: value.frame_rate.denominator(),
            width: value.width,
            height: value.height,
            display_width: value.display_width,
            display_height: value.display_height,
            rotation_degrees: value.rotation_degrees,
            mirrored: value.mirrored,
            pixel_aspect_num: value.pixel_aspect_num,
            pixel_aspect_den: value.pixel_aspect_den,
            is_hdr: value.is_hdr,
            orientation_warning: value.orientation_warning.clone(),
            framing: value.framing.clone(),
            has_audio: value.has_audio,
            creation_time: value.creation_time.map(|t| t.to_rfc3339()),
            variable_frame_rate: value.variable_frame_rate,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PieceRecord {
    pub source_id: String,
    pub source_order: u32,
    pub piece_index: u32,
    pub owned_start_flicks: i64,
    pub owned_end_flicks: i64,
    pub padded_start_flicks: i64,
    pub padded_end_flicks: i64,
    pub status: PieceStatus,
    pub attempts: u32,
}
impl From<&Piece> for PieceRecord {
    fn from(value: &Piece) -> Self {
        Self {
            source_id: value.source_id.as_uuid().to_string(),
            source_order: value.address.source_order,
            piece_index: value.address.index,
            owned_start_flicks: value.owned.start().0,
            owned_end_flicks: value.owned.end().0,
            padded_start_flicks: value.padded.start().0,
            padded_end_flicks: value.padded.end().0,
            status: value.status().clone(),
            attempts: value.attempts,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct WordRecord {
    pub text: String,
    pub norm: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub source_id: String,
    pub piece_source_order: u32,
    pub piece_index: u32,
}
impl From<&Word> for WordRecord {
    fn from(value: &Word) -> Self {
        Self {
            text: value.text.clone(),
            norm: value.norm.clone(),
            start_flicks: value.range.start().0,
            end_flicks: value.range.end().0,
            source_id: value.source_id.as_uuid().to_string(),
            piece_source_order: value.piece.source_order,
            piece_index: value.piece.index,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SentenceRecord {
    pub number: u32,
    pub source_id: String,
    pub word_start: u64,
    pub word_end: u64,
    pub start_flicks: i64,
    pub end_flicks: i64,
}
impl From<&Sentence> for SentenceRecord {
    fn from(value: &Sentence) -> Self {
        Self {
            number: value.number,
            source_id: value.source_id.as_uuid().to_string(),
            word_start: value.word_start as u64,
            word_end: value.word_end as u64,
            start_flicks: value.range.start().0,
            end_flicks: value.range.end().0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CutRecord {
    pub id: String,
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub reason: CutReason,
    pub origin: CutOrigin,
    pub confidence: Confidence,
    pub status: CutStatus,
    pub locked: bool,
    pub user_edited: bool,
    pub note: Option<String>,
    pub prompt_version: Option<String>,
    pub retained_context: Option<KeptRecord>,
}
impl From<&Cut> for CutRecord {
    fn from(value: &Cut) -> Self {
        Self {
            id: value.id.as_uuid().to_string(),
            source_id: value.source_id.as_uuid().to_string(),
            start_flicks: value.range.start().0,
            end_flicks: value.range.end().0,
            reason: value.reason,
            origin: value.origin,
            confidence: value.confidence,
            status: value.status,
            locked: value.locked,
            user_edited: value.user_edited,
            note: value.note.clone(),
            prompt_version: value.prompt_version.clone(),
            retained_context: value.retained_context.as_ref().map(|context| KeptRecord {
                source_id: context.source_id.as_uuid().to_string(),
                start_flicks: context.range.start().0,
                end_flicks: context.range.end().0,
                instance_id: None,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct KeptSplitRecord {
    pub source_id: String,
    pub at_flicks: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct KeptRecord {
    pub source_id: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub instance_id: Option<String>,
}
