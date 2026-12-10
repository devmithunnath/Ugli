//! Live Studio editor context (`get_editor_context`), revision diffing (`diff_revisions`),
//! and selective domain rollback (`revert_domain`) for Phase 2 Batch 7.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    captions::Captions,
    cutlist::{CutList, kept::RenderedTimelineClock},
    memory::ProjectStyleOverride,
    model::{
        SourceId,
        animation::ClipAnimation,
        audio_mix::{AudioMixSettings, AudioTrackClip, MusicTrack, VoicePolishSettings},
        color::ColorGrade,
        graphic::GraphicAsset,
        overlay::{MediaOverlay, RedactionMask},
        project::ProjectCanvas,
        recording_layout::RecordingPictureEdits,
        sequence::SequenceInstance,
        slate::{FreezeFrameHold, SlateClip},
        source::Source,
        speed::ClipSpeedSegment,
        templates::{AppliedTemplateBlock, AppliedTemplateRecord},
        timed_text::TimedText,
        transform::V1ClipTransform,
        transition::ClipTransition,
        vfx::ClipVfxStack,
        zoom::{CursorStyle, ZoomSection},
    },
    project::Document,
    settings::agents::{EditorContextSnapshot, read_editor_context_for_project},
    time::FLICKS_PER_SECOND,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const MAX_REVISION_SNAPSHOTS: usize = 32;

pub const SUPPORTED_DOMAINS: &[&str] = &[
    "cuts",
    "transitions",
    "animations",
    "timedTexts",
    "zooms",
    "audioClips",
    "colorGrades",
    "voicePolish",
    "captions",
    "freezeFrames",
    "slateClips",
    "mediaOverlays",
    "redactionMasks",
    "sequenceInstances",
    "speedSegments",
    "clipTransforms",
    "reframeTracks",
    "clipVfxStacks",
    "graphicAssets",
    "recordingLayouts",
    "audioMix",
    "canvas",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoRedoState {
    pub can_undo: bool,
    pub can_redo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_label: Option<String>,
    pub cursor_index: usize,
    pub history_len: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionDomainSnapshot {
    pub revision: u64,
    #[serde(default)]
    pub label: String,
    pub cuts: CutList,
    #[serde(default)]
    pub transitions: Vec<ClipTransition>,
    #[serde(default)]
    pub animations: Vec<ClipAnimation>,
    #[serde(default)]
    pub timed_texts: Vec<TimedText>,
    #[serde(default)]
    pub zoom_sections: Vec<ZoomSection>,
    #[serde(default)]
    pub audio_clips: Vec<AudioTrackClip>,
    #[serde(default)]
    pub color_grades: Vec<ColorGrade>,
    #[serde(default)]
    pub voice_polish: VoicePolishSettings,
    #[serde(default)]
    pub music_track: Option<MusicTrack>,
    #[serde(default)]
    pub freeze_frames: Vec<FreezeFrameHold>,
    #[serde(default)]
    pub slate_clips: Vec<SlateClip>,
    pub captions: Captions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<ProjectCanvas>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Source>>,
    #[serde(default)]
    pub recording_layouts: Vec<RecordingPictureEdits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mix: Option<AudioMixSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_style: Option<CursorStyle>,
    #[serde(default)]
    pub media_overlays: Vec<MediaOverlay>,
    #[serde(default)]
    pub redaction_masks: Vec<RedactionMask>,
    #[serde(default)]
    pub sequence_instances: Vec<SequenceInstance>,
    #[serde(default)]
    pub speed_segments: Vec<ClipSpeedSegment>,
    #[serde(default)]
    pub clip_transforms: Vec<V1ClipTransform>,
    #[serde(default)]
    pub reframe_tracks: Vec<crate::media::face_onnx::SourceReframeTrack>,
    #[serde(default)]
    pub clip_vfx_stacks: Vec<ClipVfxStack>,
    #[serde(default)]
    pub graphic_assets: Vec<GraphicAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_template: Option<Option<AppliedTemplateRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_templates: Option<Vec<AppliedTemplateBlock>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_style_override: Option<Option<ProjectStyleOverride>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_media: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<crate::model::word::Word>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentences: Option<Vec<crate::model::word::Sentence>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoints: Option<Vec<crate::project::Checkpoint>>,
}

impl RevisionDomainSnapshot {
    pub fn capture(doc: &Document, revision: u64, label: impl Into<String>) -> Self {
        Self {
            revision,
            label: label.into(),
            cuts: doc.cuts.clone(),
            transitions: doc.project.transitions.clone(),
            animations: doc.project.animations.clone(),
            timed_texts: doc.project.timed_texts.clone(),
            zoom_sections: doc.project.zoom_sections.clone(),
            audio_clips: doc.project.audio_clips.clone(),
            color_grades: doc.project.color_grades.clone(),
            voice_polish: doc.project.voice_polish.clone(),
            music_track: doc.project.music_track.clone(),
            freeze_frames: doc.project.freeze_frames.clone(),
            slate_clips: doc.project.slate_clips.clone(),
            captions: doc.captions.clone(),
            canvas: Some(doc.project.canvas),
            sources: Some(doc.project.sources().to_vec()),
            recording_layouts: doc.project.recording_layouts.clone(),
            audio_mix: Some(doc.project.audio_mix.clone()),
            cursor_style: Some(doc.project.cursor_style.clone()),
            media_overlays: doc.project.media_overlays.clone(),
            redaction_masks: doc.project.redaction_masks.clone(),
            sequence_instances: doc.project.sequence_instances.clone(),
            speed_segments: doc.project.speed_segments.clone(),
            clip_transforms: doc.project.clip_transforms.clone(),
            reframe_tracks: doc.project.reframe_tracks.clone(),
            clip_vfx_stacks: doc.project.clip_vfx_stacks.clone(),
            graphic_assets: doc.project.graphic_assets.clone(),
            applied_template: Some(doc.project.applied_template.clone()),
            applied_templates: Some(doc.project.applied_templates.clone()),
            project_style_override: Some(doc.project.project_style_override.clone()),
            imported_media: doc
                .conversation
                .get("importedMedia")
                .cloned()
                .or(Some(Value::Null)),
            words: Some(doc.words.clone()),
            sentences: Some(doc.sentences.clone()),
            checkpoints: Some(doc.checkpoints.clone()),
        }
    }

    /// Compares domain state against `doc` (ignoring monotonic `agent_revision` and labels).
    fn matches_document(&self, doc: &Document) -> bool {
        let mut lhs_cap = self.captions.clone();
        let mut rhs_cap = doc.captions.clone();
        lhs_cap.agent_revision = 0;
        rhs_cap.agent_revision = 0;

        self.cuts == doc.cuts
            && self.transitions == doc.project.transitions
            && self.animations == doc.project.animations
            && self.timed_texts == doc.project.timed_texts
            && self.zoom_sections == doc.project.zoom_sections
            && self.audio_clips == doc.project.audio_clips
            && self.color_grades == doc.project.color_grades
            && self.voice_polish == doc.project.voice_polish
            && self.music_track == doc.project.music_track
            && self.freeze_frames == doc.project.freeze_frames
            && self.slate_clips == doc.project.slate_clips
            && lhs_cap == rhs_cap
            && self.canvas.is_none_or(|c| c == doc.project.canvas)
            && self
                .sources
                .as_ref()
                .is_none_or(|s| s.as_slice() == doc.project.sources())
            && self.recording_layouts == doc.project.recording_layouts
            && self
                .audio_mix
                .as_ref()
                .is_none_or(|m| m == &doc.project.audio_mix)
            && self
                .cursor_style
                .as_ref()
                .is_none_or(|c| c == &doc.project.cursor_style)
            && self.media_overlays == doc.project.media_overlays
            && self.redaction_masks == doc.project.redaction_masks
            && self.sequence_instances == doc.project.sequence_instances
            && self.speed_segments == doc.project.speed_segments
            && self.clip_transforms == doc.project.clip_transforms
            && self.reframe_tracks == doc.project.reframe_tracks
            && self.clip_vfx_stacks == doc.project.clip_vfx_stacks
            && self.graphic_assets == doc.project.graphic_assets
            && self
                .applied_template
                .as_ref()
                .is_none_or(|t| t == &doc.project.applied_template)
            && self
                .applied_templates
                .as_ref()
                .is_none_or(|t| t == &doc.project.applied_templates)
            && self
                .project_style_override
                .as_ref()
                .is_none_or(|o| o == &doc.project.project_style_override)
            && self.words.as_ref().is_none_or(|w| w == &doc.words)
            && self.sentences.as_ref().is_none_or(|s| s == &doc.sentences)
            && self
                .checkpoints
                .as_ref()
                .is_none_or(|c| c == &doc.checkpoints)
            && self.imported_media.as_ref().is_none_or(|m| {
                let doc_media = doc
                    .conversation
                    .get("importedMedia")
                    .unwrap_or(&Value::Null);
                m == doc_media
            })
    }

    /// Applies the full domain snapshot onto `working` while preserving monotonic `agent_revision`.
    pub(crate) fn apply_full(&self, working: &mut Document) -> ToolResult<()> {
        if let (Some(w), Some(s)) = (&self.words, &self.sentences) {
            working.words = w.clone();
            working.sentences = s.clone();
        }
        if let Some(ref cp) = self.checkpoints {
            working.checkpoints = cp.clone();
        }
        if let Some(ref snap_sources) = self.sources {
            let referenced_ids: BTreeSet<SourceId> = working
                .words
                .iter()
                .map(|w| w.source_id)
                .chain(working.checkpoints.iter().map(|c| c.source_id))
                .chain(working.versions.keys().copied())
                .collect();
            let snap_ids: BTreeSet<SourceId> = snap_sources.iter().map(|s| s.id).collect();
            if referenced_ids.is_subset(&snap_ids) {
                working
                    .project
                    .restore_sources(snap_sources.clone())
                    .map_err(|e| {
                        ToolError::conflict(format!("Could not restore sources snapshot: {e}"))
                    })?;
                if !working.words.is_empty() || !working.checkpoints.is_empty() {
                    let order_map: HashMap<SourceId, u32> = working
                        .project
                        .sources()
                        .iter()
                        .map(|s| (s.id, s.order))
                        .collect();
                    for cp in &mut working.checkpoints {
                        if let Some(&ord) = order_map.get(&cp.source_id) {
                            for p in &mut cp.pieces {
                                p.address.source_order = ord;
                            }
                            for r in &mut cp.results {
                                r.address.source_order = ord;
                            }
                        }
                    }
                    let mut word_order_changed = false;
                    for word in &mut working.words {
                        if let Some(&ord) = order_map.get(&word.source_id)
                            && word.piece.source_order != ord
                        {
                            word.piece.source_order = ord;
                            word_order_changed = true;
                        }
                    }
                    if !working.words.is_empty()
                        && (word_order_changed || self.sentences.is_none())
                        && let Ok(rebuilt) = crate::transcribe::sentences::build(
                            working.project.sources(),
                            &working.words,
                            &[],
                        )
                    {
                        working.words = rebuilt.words;
                        working.sentences = rebuilt.sentences;
                    }
                }
            } else {
                for src in snap_sources {
                    let _ = working
                        .project
                        .set_source_framing(src.id, src.framing.clone());
                }
            }
        }
        working.cuts = self.cuts.clone();
        for s in working.project.sources() {
            let _ = working.cuts.add_source(s);
        }
        working.project.transitions = self.transitions.clone();
        working.project.animations = self.animations.clone();
        working.project.timed_texts = self.timed_texts.clone();
        working.project.zoom_sections = self.zoom_sections.clone();
        working.project.audio_clips = self.audio_clips.clone();
        working.project.color_grades = self.color_grades.clone();
        working.project.voice_polish = self.voice_polish.clone();
        working.project.music_track = self.music_track.clone();
        working.project.freeze_frames = self.freeze_frames.clone();
        working.project.slate_clips = self.slate_clips.clone();
        working.project.recording_layouts = self.recording_layouts.clone();
        working.project.media_overlays = self.media_overlays.clone();
        working.project.redaction_masks = self.redaction_masks.clone();
        working.project.sequence_instances = self.sequence_instances.clone();
        working.project.speed_segments = self.speed_segments.clone();
        working.project.clip_transforms = self.clip_transforms.clone();
        working.project.reframe_tracks = self.reframe_tracks.clone();
        working.project.clip_vfx_stacks = self.clip_vfx_stacks.clone();
        working.project.graphic_assets = self.graphic_assets.clone();
        if let Some(canvas) = self.canvas {
            working.project.canvas = canvas;
        }
        if let Some(ref mix) = self.audio_mix {
            working.project.audio_mix = mix.clone();
        }
        if let Some(ref cursor) = self.cursor_style {
            working.project.cursor_style = cursor.clone();
        }
        if let Some(ref tpl) = self.applied_template {
            working.project.applied_template = tpl.clone();
        }
        if let Some(ref tpls) = self.applied_templates {
            working.project.applied_templates = tpls.clone();
        }
        if let Some(ref ov) = self.project_style_override {
            working.project.project_style_override = ov.clone();
        }
        if let Some(ref media_val) = self.imported_media
            && let Some(obj) = working.conversation.as_object_mut()
        {
            if media_val.is_null() {
                obj.remove("importedMedia");
            } else {
                obj.insert("importedMedia".into(), media_val.clone());
            }
        }
        let keep_agent_rev = working.captions.agent_revision;
        working.captions = self.captions.clone();
        working.captions.agent_revision = keep_agent_rev;
        Ok(())
    }
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "get_editor_context".into(),
            description: "Inspect the host-provided playhead, active version, selected element/range, and every clip, transition, animation, timed text, zoom, and A2 audio clip visible at the playhead to resolve natural-language feedback ('fix this graphic', 'make the music quieter here').".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "atEditedMs": {
                        "type": "number",
                        "minimum": 0,
                        "description": "Optional edited-timeline probe override in ms (defaults to Studio's live playhead)."
                    }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "diff_revisions".into(),
            description: "Compare two recorded project revisions and return concise domain-grouped diffs (cuts, transitions, animations, timedTexts, zooms, audioClips, colorGrades, voicePolish, captions).".into(),
            read_only: true,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["fromRevision"],
                "properties": {
                    "fromRevision": { "type": "integer", "minimum": 0 },
                    "toRevision": { "type": "integer", "minimum": 0, "description": "Optional target revision (defaults to current revision)." }
                },
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "revert_domain".into(),
            description: "Selectively restore ONLY the specified editing domains (cuts, transitions, animations, timedTexts, zooms, audioClips, colorGrades, voicePolish, captions, freezeFrames, slateClips) from a targetRevision while keeping all other edits intact as one undoable revision.".into(),
            read_only: false,
            destructive: false,
            input_schema: json!({
                "type": "object",
                "required": ["targetRevision", "domains"],
                "properties": {
                    "targetRevision": { "type": "integer", "minimum": 0 },
                    "domains": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "string",
                            "enum": SUPPORTED_DOMAINS
                        }
                    },
                    "expectedRevision": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }),
        },
    ]
}

fn load_history(doc: &Document) -> Vec<RevisionDomainSnapshot> {
    doc.conversation
        .get("revisionHistory")
        .and_then(|v| serde_json::from_value::<Vec<RevisionDomainSnapshot>>(v.clone()).ok())
        .unwrap_or_default()
}

fn load_cursor_index(doc: &Document, history_len: usize) -> usize {
    if history_len == 0 {
        return 0;
    }
    doc.conversation
        .get("revisionCursor")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .map(|idx| idx.min(history_len - 1))
        .unwrap_or(history_len - 1)
}

fn save_history_and_cursor(
    doc: &mut Document,
    mut entries: Vec<RevisionDomainSnapshot>,
    mut cursor: usize,
) {
    if entries.len() > MAX_REVISION_SNAPSHOTS {
        let excess = entries.len() - MAX_REVISION_SNAPSHOTS;
        entries.drain(..excess);
        cursor = cursor.saturating_sub(excess);
    }
    if !entries.is_empty() {
        cursor = cursor.min(entries.len() - 1);
    } else {
        cursor = 0;
    }
    if !doc.conversation.is_object() {
        doc.conversation = json!({});
    }
    if let Some(obj) = doc.conversation.as_object_mut() {
        obj.insert("revisionHistory".into(), json!(entries));
        obj.insert("revisionCursor".into(), json!(cursor));
    }
}

/// Inspect live stateless Undo/Redo availability and labels for the active `.ugli` document.
pub fn undo_redo_state(doc: &Document) -> UndoRedoState {
    let history = load_history(doc);
    let len = history.len();
    let cursor = load_cursor_index(doc, len);
    let can_undo = len >= 2 && cursor > 0;
    let can_redo = len >= 2 && cursor + 1 < len;
    let undo_label = can_undo.then(|| history[cursor].label.clone());
    let redo_label = can_redo.then(|| history[cursor + 1].label.clone());
    UndoRedoState {
        can_undo,
        can_redo,
        undo_label,
        redo_label,
        cursor_index: cursor,
        history_len: len,
    }
}

/// Automatically record pre- and post-mutation domain snapshots in `doc.conversation["revisionHistory"]`
/// and advance `revisionCursor` (truncating any undone redo tail on new forward edits).
pub(crate) fn record_revision_transition(
    before: &Document,
    after: &mut Document,
    before_revision: u64,
    after_revision: u64,
    label: &str,
) {
    let mut history = load_history(after);
    let cursor_source = if history.is_empty() {
        history = load_history(before);
        before
    } else {
        after as &Document
    };
    if !history.is_empty() {
        let cursor = load_cursor_index(cursor_source, history.len());
        history.truncate(cursor + 1);
    }
    if history.is_empty() {
        history.push(RevisionDomainSnapshot::capture(
            before,
            before_revision,
            "Baseline",
        ));
    } else if let Some(tip) = history.last()
        && !tip.matches_document(before)
    {
        history.push(RevisionDomainSnapshot::capture(
            before,
            before_revision,
            "Baseline",
        ));
    }
    history.push(RevisionDomainSnapshot::capture(
        after,
        after_revision,
        label,
    ));
    let new_cursor = history.len().saturating_sub(1);
    save_history_and_cursor(after, history, new_cursor);
}

/// Computes how many stateless `undo` or `redo` steps are required to move from the
/// current `revisionCursor` to `target_revision`. Returns `Ok(0)` when already at `target_revision`.
pub(crate) fn steps_to_target_revision(
    doc: &Document,
    action: &str,
    target_revision: u64,
) -> Result<u64, String> {
    let history = load_history(doc);
    if history.is_empty() {
        if doc.captions.agent_revision == target_revision {
            return Ok(0);
        }
        return Err(format!(
            "Revision {target_revision} is not in the retained revision history (current revision: {}).",
            doc.captions.agent_revision
        ));
    }
    let cursor = load_cursor_index(doc, history.len());
    let has_unrecorded_tip = !history[cursor].matches_document(doc);
    if !has_unrecorded_tip && history[cursor].revision == target_revision {
        return Ok(0);
    }
    if has_unrecorded_tip && doc.captions.agent_revision == target_revision {
        return Ok(0);
    }
    match action {
        "undo" => {
            if has_unrecorded_tip && history[cursor].revision == target_revision {
                return Ok(1);
            }
            if let Some(idx) = (0..cursor)
                .rev()
                .find(|&i| history[i].revision == target_revision)
            {
                return Ok((cursor - idx) as u64 + u64::from(has_unrecorded_tip));
            }
            if !has_unrecorded_tip
                && ((cursor + 1)..history.len()).any(|i| history[i].revision == target_revision)
            {
                return Err(format!(
                    "Revision {target_revision} is ahead of the current undo cursor (rev {}); use `action: \"redo\"`.",
                    history[cursor].revision
                ));
            }
            Err(format!(
                "Revision {target_revision} is not in the retained revision history (current revision: {}).",
                doc.captions.agent_revision
            ))
        }
        "redo" => {
            if !has_unrecorded_tip
                && let Some(idx) =
                    ((cursor + 1)..history.len()).find(|&i| history[i].revision == target_revision)
            {
                return Ok((idx - cursor) as u64);
            }
            if (0..=cursor).any(|i| history[i].revision == target_revision) {
                return Err(format!(
                    "Revision {target_revision} is behind the current undo cursor (rev {}); use `action: \"undo\"`.",
                    if has_unrecorded_tip {
                        doc.captions.agent_revision
                    } else {
                        history[cursor].revision
                    }
                ));
            }
            Err(format!(
                "Revision {target_revision} is not in the retained revision history (current revision: {}).",
                doc.captions.agent_revision
            ))
        }
        other => Err(format!("Unsupported undo/redo step action `{other}`.")),
    }
}

/// Stateless `undo` across `doc.conversation["revisionHistory"]` + `revisionCursor`.
pub(crate) fn execute_stateless_undo(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project is at revision {current_revision}, not expected revision {expected}."
        )));
    }
    let mut history = load_history(doc);
    let mut cursor = load_cursor_index(doc, history.len());
    if !history.is_empty() && !history[cursor].matches_document(doc) {
        history.truncate(cursor + 1);
        history.push(RevisionDomainSnapshot::capture(
            doc,
            current_revision,
            "External edit",
        ));
        cursor = history.len() - 1;
    }
    if history.len() < 2 || cursor == 0 {
        return Err(ToolError::conflict("Nothing to undo."));
    }
    let undone_label = history[cursor].label.clone();
    let target_cursor = cursor - 1;
    let restored_rev = history[target_cursor].revision;

    let mut working = doc.clone();
    history[target_cursor].apply_full(&mut working)?;
    save_history_and_cursor(&mut working, history, target_cursor);
    working
        .validate()
        .map_err(|e| ToolError::conflict(format!("Undo produced invalid project state: {e}")))?;
    let state = undo_redo_state(&working);
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "action": "undo",
            "undoneLabel": undone_label,
            "restoredRevision": restored_rev,
            "canUndo": state.can_undo,
            "canRedo": state.can_redo,
            "undoLabel": state.undo_label,
            "redoLabel": state.redo_label,
        }),
        mutated: true,
        undo_label: format!("Undo: {undone_label}"),
    })
}

/// Stateless `redo` across `doc.conversation["revisionHistory"]` + `revisionCursor`.
pub(crate) fn execute_stateless_redo(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project is at revision {current_revision}, not expected revision {expected}."
        )));
    }
    let history = load_history(doc);
    let cursor = load_cursor_index(doc, history.len());
    if history.len() < 2 || cursor + 1 >= history.len() {
        return Err(ToolError::conflict("Nothing to redo."));
    }
    let target_cursor = cursor + 1;
    let redone_label = history[target_cursor].label.clone();
    let restored_rev = history[target_cursor].revision;

    let mut working = doc.clone();
    history[target_cursor].apply_full(&mut working)?;
    save_history_and_cursor(&mut working, history, target_cursor);
    working
        .validate()
        .map_err(|e| ToolError::conflict(format!("Redo produced invalid project state: {e}")))?;
    let state = undo_redo_state(&working);
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision + 1,
            "action": "redo",
            "redoneLabel": redone_label,
            "restoredRevision": restored_rev,
            "canUndo": state.can_undo,
            "canRedo": state.can_redo,
            "undoLabel": state.undo_label,
            "redoLabel": state.redo_label,
        }),
        mutated: true,
        undo_label: format!("Redo: {redone_label}"),
    })
}

pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    match name {
        "get_editor_context" => execute_get_editor_context(doc, current_revision, args, ctx),
        "diff_revisions" => execute_diff_revisions(doc, current_revision, args),
        "revert_domain" => execute_revert_domain(doc, current_revision, args),
        _ => Err(ToolError::not_found(format!(
            "Unknown context tool `{name}`."
        ))),
    }
}

fn execute_get_editor_context(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let live = read_editor_context_for_project(ctx.project_path);
    let snapshot: EditorContextSnapshot = live.clone().unwrap_or_default();
    let clock = RenderedTimelineClock::build(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not build timeline clock: {e}")))?;

    let playhead_edited_ms = args
        .get("atEditedMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(snapshot.playhead_edited_ms.max(0.0));

    // Resolve playhead to source clip + source ms using RenderedTimelineClock.
    let mut active_source_id = snapshot.active_source_id.clone();
    let mut playhead_source_ms = snapshot.playhead_source_ms;
    let mut visible_clips = Vec::new();
    let mut active_source_window: Option<(String, i64)> = None;

    for seg in &clock.segments {
        let in_seg = playhead_edited_ms >= seg.rendered_start_ms - 1.0
            && playhead_edited_ms <= seg.rendered_end_ms + 1.0;
        if in_seg {
            let offset_ms = (playhead_edited_ms - seg.rendered_start_ms).max(0.0);
            let src_start_ms = seg.source_start_flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64;
            let src_ms = src_start_ms + offset_ms;
            let sid_str = seg.source_id.as_uuid().to_string();
            if active_source_id.is_none() {
                active_source_id = Some(sid_str.clone());
            }
            if playhead_source_ms.is_none() {
                playhead_source_ms = Some((src_ms * 10.0).round() / 10.0);
            }
            let src_flicks = (src_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
            active_source_window = Some((sid_str.clone(), src_flicks));
            visible_clips.push(json!({
                "segmentIndex": seg.index,
                "sourceId": sid_str,
                "instanceId": seg.instance_id,
                "renderedStartMs": seg.rendered_start_ms.round(),
                "renderedEndMs": seg.rendered_end_ms.round(),
                "sourceStartMs": src_start_ms.round(),
            }));
        }
    }

    let probe_source = active_source_window.or_else(|| {
        let sid = active_source_id.clone().or_else(|| {
            doc.project
                .sources()
                .first()
                .map(|s| s.id.as_uuid().to_string())
        })?;
        let ms = playhead_source_ms.unwrap_or(playhead_edited_ms);
        let flicks = (ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
        Some((sid, flicks))
    });

    let mut visible_transitions = Vec::new();
    for seam in &clock.seams {
        if let Some(ref tr_id) = seam.transition_id
            && (playhead_edited_ms - seam.xfade_offset_ms).abs() <= 750.0
        {
            let label = doc
                .project
                .transitions
                .iter()
                .find(|t| t.id == *tr_id)
                .and_then(|t| t.label.clone());
            visible_transitions.push(json!({
                "id": tr_id,
                "label": label,
                "seamIndex": seam.seam_index,
                "kind": seam.kind,
                "seamMs": seam.xfade_offset_ms.round(),
            }));
        }
    }

    let mut visible_animations = Vec::new();
    let mut visible_timed_texts = Vec::new();
    let mut visible_zooms = Vec::new();

    if let Some((ref sid, src_flicks)) = probe_source {
        for anim in &doc.project.animations {
            if anim.scope.source.as_uuid().to_string() == *sid
                && src_flicks >= anim.scope.start
                && src_flicks <= anim.scope.end
            {
                visible_animations.push(json!({
                    "id": anim.stable_id(),
                    "label": anim.display_label(),
                    "title": anim.scene.title,
                    "sourceId": sid,
                    "startMs": anim.scope.start * 1000 / FLICKS_PER_SECOND,
                    "endMs": anim.scope.end * 1000 / FLICKS_PER_SECOND,
                    "layerCount": anim.scene.layers.len(),
                }));
            }
        }
        for txt in &doc.project.timed_texts {
            if !txt.is_sequence_clock()
                && txt.anchored_word_id.is_none()
                && txt.source_id == *sid
                && src_flicks >= txt.start_flicks
                && src_flicks <= txt.end_flicks
            {
                visible_timed_texts.push(json!({
                    "id": txt.id,
                    "label": txt.label.clone().unwrap_or_else(|| txt.text.clone()),
                    "text": txt.text,
                    "sourceId": sid,
                    "startMs": txt.start_flicks * 1000 / FLICKS_PER_SECOND,
                    "endMs": txt.end_flicks * 1000 / FLICKS_PER_SECOND,
                }));
            }
        }
        for z in &doc.project.zoom_sections {
            if z.source_id == *sid && src_flicks >= z.start_flicks && src_flicks <= z.end_flicks {
                visible_zooms.push(json!({
                    "id": z.id,
                    "label": z.label,
                    "scale": z.scale,
                    "focusX": z.focus_x,
                    "focusY": z.focus_y,
                    "startMs": z.start_flicks * 1000 / FLICKS_PER_SECOND,
                    "endMs": z.end_flicks * 1000 / FLICKS_PER_SECOND,
                }));
            }
        }
    }
    let edited_playhead_flicks =
        (playhead_edited_ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64;
    for txt in &doc.project.timed_texts {
        if txt.is_sequence_clock() || txt.anchored_word_id.is_some() {
            for (es, ee) in txt.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words)
            {
                if edited_playhead_flicks >= es && edited_playhead_flicks <= ee {
                    visible_timed_texts.push(json!({
                        "id": txt.id,
                        "label": txt.label.clone().unwrap_or_else(|| txt.text.clone()),
                        "text": txt.text,
                        "sourceId": txt.source_id,
                        "editedStartMs": es * 1000 / FLICKS_PER_SECOND,
                        "editedEndMs": ee * 1000 / FLICKS_PER_SECOND,
                    }));
                    break;
                }
            }
        }
    }

    let resolved_audio = crate::model::audio_mix::resolve_audio_clips_with_words(
        &doc.project,
        &doc.cuts,
        &doc.words,
    );
    let mut visible_audio = Vec::new();
    for clip in &resolved_audio {
        if clip.suppressed_orphan {
            continue;
        }
        let start_ms = clip.resolved_start_ms;
        let end_ms = clip.resolved_end_ms;
        if playhead_edited_ms >= start_ms - 50.0 && playhead_edited_ms <= end_ms + 50.0 {
            visible_audio.push(json!({
                "id": clip.clip.id,
                "label": clip.clip.label.clone().unwrap_or_else(|| clip.clip.title.clone()),
                "title": clip.clip.title,
                "kind": clip.clip.kind,
                "gainDb": clip.clip.gain_db,
                "startMs": start_ms.round(),
                "endMs": end_ms.round(),
            }));
        }
    }

    let active_version_id = snapshot
        .active_version_id
        .or_else(|| doc.project.active_version_id.clone())
        .unwrap_or_else(|| "main".into());

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "liveStudioConnected": live.is_some(),
            "activeVersionId": active_version_id,
            "playheadEditedMs": playhead_edited_ms,
            "playheadSourceMs": playhead_source_ms,
            "activeSourceId": active_source_id,
            "selectedElement": snapshot.selected_element,
            "selectedRange": snapshot.selected_range,
            "visibleElementsAtPlayhead": {
                "clips": visible_clips,
                "transitions": visible_transitions,
                "animations": visible_animations,
                "timedTexts": visible_timed_texts,
                "zooms": visible_zooms,
                "audioClips": visible_audio,
            },
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn find_snapshot(
    doc: &Document,
    current_revision: u64,
    target_rev: u64,
) -> ToolResult<RevisionDomainSnapshot> {
    if target_rev == current_revision {
        return Ok(RevisionDomainSnapshot::capture(
            doc,
            current_revision,
            "Current",
        ));
    }
    let history = load_history(doc);
    history
        .into_iter()
        .rev()
        .find(|s| s.revision == target_rev)
        .ok_or_else(|| {
            ToolError::not_found(format!(
                "Revision {target_rev} is not in the retained revision history (current revision: {current_revision})."
            ))
        })
}

fn diff_id_collection<T, F>(before: &[T], after: &[T], id_fn: F) -> Value
where
    T: PartialEq,
    F: Fn(&T) -> String,
{
    let b_map: BTreeMap<String, &T> = before.iter().map(|x| (id_fn(x), x)).collect();
    let a_map: BTreeMap<String, &T> = after.iter().map(|x| (id_fn(x), x)).collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    for (id, item) in &a_map {
        match b_map.get(id) {
            None => added.push(id.clone()),
            Some(prev) if prev != item => modified.push(id.clone()),
            _ => {}
        }
    }
    for id in b_map.keys() {
        if !a_map.contains_key(id) {
            removed.push(id.clone());
        }
    }
    json!({
        "changed": !added.is_empty() || !removed.is_empty() || !modified.is_empty(),
        "added": added,
        "removed": removed,
        "modified": modified,
    })
}

fn execute_diff_revisions(
    doc: &Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    let from_rev = args["fromRevision"]
        .as_u64()
        .ok_or_else(|| ToolError::invalid("Missing integer `fromRevision`."))?;
    let to_rev = args
        .get("toRevision")
        .and_then(Value::as_u64)
        .unwrap_or(current_revision);

    let from = find_snapshot(doc, current_revision, from_rev)?;
    let to = find_snapshot(doc, current_revision, to_rev)?;

    let before_cuts: Vec<_> = from.cuts.all().cloned().collect();
    let after_cuts: Vec<_> = to.cuts.all().cloned().collect();
    let cuts_diff = diff_id_collection(&before_cuts, &after_cuts, |c| c.id.as_uuid().to_string());
    let splits_changed = from.cuts.kept_splits() != to.cuts.kept_splits();

    let transitions_diff = diff_id_collection(&from.transitions, &to.transitions, |t| t.id.clone());
    let animations_diff = diff_id_collection(&from.animations, &to.animations, |a| a.stable_id());
    let timed_texts_diff = diff_id_collection(&from.timed_texts, &to.timed_texts, |t| t.id.clone());
    let zooms_diff = diff_id_collection(&from.zoom_sections, &to.zoom_sections, |z| z.id.clone());
    let audio_diff = diff_id_collection(&from.audio_clips, &to.audio_clips, |a| a.id.clone());
    let grades_diff = diff_id_collection(&from.color_grades, &to.color_grades, |g| {
        g.source_id.clone()
    });
    let freeze_diff = diff_id_collection(&from.freeze_frames, &to.freeze_frames, |f| f.id.clone());
    let slate_diff = diff_id_collection(&from.slate_clips, &to.slate_clips, |s| s.id.clone());
    let overlays_diff =
        diff_id_collection(&from.media_overlays, &to.media_overlays, |o| o.id.clone());
    let masks_diff =
        diff_id_collection(&from.redaction_masks, &to.redaction_masks, |m| m.id.clone());
    let seq_diff = diff_id_collection(&from.sequence_instances, &to.sequence_instances, |i| {
        i.id.clone()
    });
    let speed_diff = diff_id_collection(&from.speed_segments, &to.speed_segments, |s| s.id.clone());
    let transforms_diff = diff_id_collection(&from.clip_transforms, &to.clip_transforms, |t| {
        match &t.instance_id {
            Some(inst) => format!("{}:{inst}", t.source_id),
            None => t.source_id.clone(),
        }
    });
    let reframe_diff = diff_id_collection(&from.reframe_tracks, &to.reframe_tracks, |r| {
        r.source_id.clone()
    });
    let vfx_diff = diff_id_collection(&from.clip_vfx_stacks, &to.clip_vfx_stacks, |v| v.id.clone());
    let gfx_diff = diff_id_collection(&from.graphic_assets, &to.graphic_assets, |g| g.id.clone());
    let layouts_diff = diff_id_collection(&from.recording_layouts, &to.recording_layouts, |l| {
        l.source_id.clone()
    });

    let voice_changed = from.voice_polish != to.voice_polish;
    let mut from_cap = from.captions.clone();
    let mut to_cap = to.captions.clone();
    from_cap.agent_revision = 0;
    to_cap.agent_revision = 0;
    let transcript_changed = match (&from.words, &to.words, &from.sentences, &to.sentences) {
        (Some(fw), Some(tw), Some(fs), Some(ts)) => fw != tw || fs != ts,
        (None, None, None, None) => false,
        _ => true,
    };
    let captions_changed = from_cap != to_cap || transcript_changed;
    let audio_mix_changed = from.audio_mix != to.audio_mix;
    let canvas_changed = from.canvas != to.canvas;

    let mut changed_domains = Vec::new();
    if cuts_diff["changed"].as_bool() == Some(true) || splits_changed {
        changed_domains.push("cuts");
    }
    if transitions_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("transitions");
    }
    if animations_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("animations");
    }
    if timed_texts_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("timedTexts");
    }
    if zooms_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("zooms");
    }
    if audio_diff["changed"].as_bool() == Some(true) || from.music_track != to.music_track {
        changed_domains.push("audioClips");
    }
    if grades_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("colorGrades");
    }
    if voice_changed {
        changed_domains.push("voicePolish");
    }
    if captions_changed {
        changed_domains.push("captions");
    }
    if freeze_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("freezeFrames");
    }
    if slate_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("slateClips");
    }
    if overlays_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("mediaOverlays");
    }
    if masks_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("redactionMasks");
    }
    if seq_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("sequenceInstances");
    }
    if speed_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("speedSegments");
    }
    if transforms_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("clipTransforms");
    }
    if reframe_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("reframeTracks");
    }
    if vfx_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("clipVfxStacks");
    }
    if gfx_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("graphicAssets");
    }
    if layouts_diff["changed"].as_bool() == Some(true) {
        changed_domains.push("recordingLayouts");
    }
    if audio_mix_changed {
        changed_domains.push("audioMix");
    }
    if canvas_changed {
        changed_domains.push("canvas");
    }

    Ok(ToolOutcome {
        payload: json!({
            "fromRevision": from_rev,
            "toRevision": to_rev,
            "changedDomains": changed_domains,
            "domains": {
                "cuts": {
                    "changed": cuts_diff["changed"].as_bool().unwrap_or(false) || splits_changed,
                    "added": cuts_diff["added"],
                    "removed": cuts_diff["removed"],
                    "modified": cuts_diff["modified"],
                    "splitsChanged": splits_changed,
                },
                "transitions": transitions_diff,
                "animations": animations_diff,
                "timedTexts": timed_texts_diff,
                "zooms": zooms_diff,
                "audioClips": audio_diff,
                "colorGrades": grades_diff,
                "voicePolish": { "changed": voice_changed },
                "captions": { "changed": captions_changed },
                "freezeFrames": freeze_diff,
                "slateClips": slate_diff,
                "mediaOverlays": overlays_diff,
                "redactionMasks": masks_diff,
                "sequenceInstances": seq_diff,
                "speedSegments": speed_diff,
                "clipTransforms": transforms_diff,
                "reframeTracks": reframe_diff,
                "clipVfxStacks": vfx_diff,
                "graphicAssets": gfx_diff,
                "recordingLayouts": layouts_diff,
                "audioMix": { "changed": audio_mix_changed },
                "canvas": { "changed": canvas_changed },
            }
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_revert_domain(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Project is at revision {current_revision}, not expected revision {expected}."
        )));
    }
    let target_rev = args["targetRevision"]
        .as_u64()
        .ok_or_else(|| ToolError::invalid("Missing integer `targetRevision`."))?;
    let raw_domains = args["domains"]
        .as_array()
        .ok_or_else(|| ToolError::invalid("`domains` must be a non-empty string array."))?;
    let mut domains = BTreeSet::new();
    for item in raw_domains {
        let d = item
            .as_str()
            .ok_or_else(|| ToolError::invalid("Each domain entry must be a string."))?;
        if !SUPPORTED_DOMAINS.contains(&d) {
            return Err(ToolError::invalid(format!(
                "Unsupported domain `{d}`. Supported: {}",
                SUPPORTED_DOMAINS.join(", ")
            )));
        }
        domains.insert(d.to_string());
    }
    if domains.is_empty() {
        return Err(ToolError::invalid("Provide at least one domain to revert."));
    }

    let snapshot = find_snapshot(doc, current_revision, target_rev)?;
    let mut working = doc.clone();

    for domain in &domains {
        match domain.as_str() {
            "cuts" => working.cuts = snapshot.cuts.clone(),
            "transitions" => working.project.transitions = snapshot.transitions.clone(),
            "animations" => working.project.animations = snapshot.animations.clone(),
            "timedTexts" => working.project.timed_texts = snapshot.timed_texts.clone(),
            "zooms" => working.project.zoom_sections = snapshot.zoom_sections.clone(),
            "audioClips" => {
                working.project.audio_clips = snapshot.audio_clips.clone();
                working.project.music_track = snapshot.music_track.clone();
            }
            "colorGrades" => working.project.color_grades = snapshot.color_grades.clone(),
            "voicePolish" => working.project.voice_polish = snapshot.voice_polish.clone(),
            "captions" => {
                if let (Some(w), Some(s)) = (&snapshot.words, &snapshot.sentences) {
                    working.words = w.clone();
                    working.sentences = s.clone();
                }
                let keep_agent_rev = working.captions.agent_revision;
                working.captions = snapshot.captions.clone();
                working.captions.agent_revision = keep_agent_rev;
            }
            "freezeFrames" => working.project.freeze_frames = snapshot.freeze_frames.clone(),
            "slateClips" => working.project.slate_clips = snapshot.slate_clips.clone(),
            "mediaOverlays" => working.project.media_overlays = snapshot.media_overlays.clone(),
            "redactionMasks" => working.project.redaction_masks = snapshot.redaction_masks.clone(),
            "sequenceInstances" => {
                working.project.sequence_instances = snapshot.sequence_instances.clone()
            }
            "speedSegments" => working.project.speed_segments = snapshot.speed_segments.clone(),
            "clipTransforms" => working.project.clip_transforms = snapshot.clip_transforms.clone(),
            "reframeTracks" => working.project.reframe_tracks = snapshot.reframe_tracks.clone(),
            "clipVfxStacks" => working.project.clip_vfx_stacks = snapshot.clip_vfx_stacks.clone(),
            "graphicAssets" => working.project.graphic_assets = snapshot.graphic_assets.clone(),
            "recordingLayouts" => {
                working.project.recording_layouts = snapshot.recording_layouts.clone()
            }
            "audioMix" => {
                if let Some(ref mix) = snapshot.audio_mix {
                    working.project.audio_mix = mix.clone();
                }
            }
            "canvas" => {
                if let Some(c) = snapshot.canvas {
                    working.project.canvas = c;
                }
            }
            _ => {}
        }
    }

    working
        .validate()
        .map_err(|e| ToolError::conflict(format!("Domain revert produced invalid state: {e}")))?;

    let mutated = working.project != doc.project
        || working.cuts != doc.cuts
        || working.captions != doc.captions
        || working.words != doc.words
        || working.sentences != doc.sentences;
    let next_revision = if mutated {
        current_revision + 1
    } else {
        current_revision
    };
    let domain_list: Vec<String> = domains.into_iter().collect();
    *doc = working;

    Ok(ToolOutcome {
        payload: json!({
            "revision": next_revision,
            "mutated": mutated,
            "revertedFromRevision": target_rev,
            "revertedDomains": domain_list,
        }),
        mutated,
        undo_label: format!("Revert {} to rev {}", domain_list.join(", "), target_rev),
    })
}
