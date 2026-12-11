//! Project state has one writer. Media I/O runs on a separate bounded worker.
//! Foreign methods enqueue commands; snapshots and notifications are projections.
mod caption_jobs;
mod clip_versions;
use crate::{
    api::dto::{CutRecord, PieceRecord, ProjectRecord, SentenceRecord, SourceRecord, WordRecord},
    audio::{
        extract::Cancellation,
        peaks::{PeakPair, Peaks},
    },
    cutlist::CutList,
    events::CutChange,
    events::{EngineEvent, EngineListener, EventEmitter, HistoryInfo, RevisionKind},
    media::{
        locate::MediaTools,
        probe::{ProbeError, ProbedMedia},
    },
    model::{
        CutId,
        cut::{Cut, CutStatus},
    },
    model::{
        SourceId,
        piece::{Piece, PieceAddress, PieceStatus},
        project::Project,
    },
    pipeline::processing::{
        self, ProcessingJob, ProcessingUpdate, SourceProcessingPhase, SourceProcessingRecord,
    },
    transcribe::{
        TranscribeError, TranscribeRequest, Transcriber, TranscriptionCancellation,
        TranscriptionHost, WordTiming,
    },
    transcribe::{sentences, stitch::stitch_pieces},
};
#[cfg(target_os = "macos")]
pub use clip_versions::ClipTranscriptionRetry;
pub use clip_versions::{ClipCandidate, ClipTranscriptView, SavedClipVersion};
pub mod animations;
mod import_queue;
#[cfg(target_os = "macos")]
mod visual_work;
#[cfg(target_os = "macos")]
pub use visual_work::{VideoOcrProvider, VisualWorkSettings};
#[cfg(target_os = "macos")]
mod project_speech;
pub use caption_jobs::{CaptionJob, CaptionJobInfo};
pub use import_queue::ImportQueueSettings;
#[cfg(target_os = "macos")]
pub use project_speech::ProjectSpeechRoute;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum EngineError {
    #[error("Import is busy. Wait for the current files, then try again.")]
    Busy,
    #[error("Choose between 1 and 128 local video files at a time.")]
    InvalidImport,
    #[error("The project couldn't respond. Reopen Ugli and try again.")]
    Unavailable,
    #[error("This source is unavailable for processing.")]
    InvalidSource,
    #[error("This cut cannot be changed. Unlock it first or select another cut.")]
    InvalidCut,
    #[error("Cuts changed. Review the updated selection before accepting it.")]
    StaleReview,
    #[error("{message}")]
    Caption { message: String },
    #[error("{message}")]
    Animation { message: String },
    #[error("The project is read-only.")]
    ReadOnly,
    #[error("{message}")]
    TimedText { message: String },
    #[error("The project couldn't be opened or saved. Its original files are unchanged.")]
    ProjectFile,
    #[error("{message}")]
    Relink { message: String },
    #[error("{message}")]
    Rulebook { message: String },
    #[error("{message}")]
    Tool { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PendingImport {
    pub id: String,
    pub filenames: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ImportIssue {
    pub filename: String,
    pub message: String,
    pub existing_source_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ImportReport {
    pub id: String,
    pub added: u32,
    pub issues: Vec<ImportIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct EngineIdentity {
    pub project_id: String,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct EngineSnapshot {
    pub identity: EngineIdentity,
    pub project: ProjectRecord,
    pub sources: Vec<SourceRecord>,
    pub pending_imports: Vec<PendingImport>,
    pub recent_imports: Vec<ImportReport>,
    pub processing: Vec<SourceProcessingRecord>,
    pub waveform_sources: Vec<String>,
    pub cuts: Vec<CutRecord>,
    pub kept: Vec<crate::api::dto::KeptRecord>,
    pub kept_splits: Vec<crate::api::dto::KeptSplitRecord>,
    pub excluded_sources: Vec<String>,
    pub history: HistoryInfo,
    pub words: Vec<WordRecord>,
    pub sentences: Vec<SentenceRecord>,
    pub sequence: u64,
    pub revision: u64,
}

struct ImportJob {
    batch: PendingImport,
    paths: Vec<PathBuf>,
}
struct ImportResult {
    batch: PendingImport,
    results: Vec<(String, Result<ProbedMedia, String>)>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ProjectAccess {
    pub read_only: bool,
    pub warning: Option<String>,
    pub preserved_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct RulebookAccess {
    pub rulebook: crate::rulebook::Rulebook,
    pub warning: Option<String>,
    pub preserved_path: Option<String>,
}

enum BladeTarget {
    Cut(String),
    Kept(String),
}

enum Command {
    EditText {
        expected: Box<Option<crate::model::timed_text::TimedText>>,
        replacement: Box<Option<crate::model::timed_text::TimedText>>,
        order: crate::model::timed_text::TextStackOrder,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    SetRecordingLayout(
        SourceId,
        Option<Vec<crate::model::recording_layout::PictureRange>>,
        Option<Box<crate::model::recording_layout::PictureLayout>>,
        u64,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    SyncAgent {
        doc: Box<crate::project::Document>,
        at: u64,
        reply: mpsc::SyncSender<Result<u64, EngineError>>,
    },
    ExecuteTool {
        name: String,
        args: serde_json::Value,
        resources: PathBuf,
        reply: mpsc::SyncSender<Result<serde_json::Value, EngineError>>,
    },
    CommitAgentTurn {
        doc: Box<crate::project::Document>,
        expected_revision: u64,
        undo_label: String,
        mutated: bool,
        reply: mpsc::SyncSender<Result<u64, EngineError>>,
    },
    AgentContextSnapshot {
        reply: mpsc::SyncSender<Box<AgentContextData>>,
    },
    CaptionJob {
        window: Box<crate::captions::jobs::Window>,
        window_index: u32,
        window_total: u32,
        call_delta: u32,
        answer: serde_json::Value,
        engine: String,
        grant: Option<String>,
        frozen: std::collections::HashSet<CutId>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    ResolvePassageChoice {
        passage_id: String,
        option_id: String,
        expected_revision: u64,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    PassagePreview {
        passage_id: String,
        option_id: String,
        expected_revision: u64,
        reply: mpsc::SyncSender<Result<Vec<crate::api::dto::KeptRecord>, EngineError>>,
    },
    SetProtectionCleanup {
        protection_id: String,
        allow_cleanup: bool,
        expected_revision: u64,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    ConfigureRulebook {
        store: Box<crate::rulebook::RulebookStore>,
        book: Box<crate::rulebook::Rulebook>,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    GetRulebook(mpsc::SyncSender<crate::rulebook::Rulebook>),
    SaveRulebook {
        book: Box<crate::rulebook::Rulebook>,
        reply: mpsc::SyncSender<Result<crate::rulebook::Rulebook, EngineError>>,
    },
    ResetCuts(mpsc::SyncSender<Result<(), EngineError>>),
    SetTakeIncluded(SourceId, bool, mpsc::SyncSender<Result<(), EngineError>>),
    SetCanvas(
        crate::model::project::ProjectCanvas,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    SetAnimation(
        crate::model::animation::ClipScope,
        Option<crate::model::animation::ClipAnimation>,
        u64,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    SetSourceFraming(
        SourceId,
        crate::model::source::SourceFraming,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    ReorderSources(Vec<SourceId>, mpsc::SyncSender<Result<(), EngineError>>),
    ResetReview(mpsc::SyncSender<Result<(), EngineError>>),
    Caption(
        crate::captions::edit::Operation,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    ClipVersion(
        Box<clip_versions::Selection>,
        mpsc::SyncSender<Result<(), EngineError>>,
    ),
    Document(mpsc::SyncSender<(crate::project::Document, u64)>),
    Relink {
        expected: Box<crate::model::source::Source>,
        replacement: Box<crate::model::source::Source>,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    CacheReady {
        source: Box<crate::model::source::Source>,
        peaks: Arc<Peaks>,
        silences: Arc<crate::audio::silence::SilenceMap>,
        cache_root: Option<PathBuf>,
    },
    Import(ImportJob, mpsc::SyncSender<Result<(), EngineError>>),
    Imported(ImportResult),
    Snapshot(mpsc::SyncSender<EngineSnapshot>),
    Kept(mpsc::SyncSender<Vec<crate::api::dto::KeptRecord>>),
    ConfigureImports(ImportQueueSettings),
    RetryImport(String, mpsc::SyncSender<Result<(), EngineError>>),
    Process {
        source_id: String,
        caches: PathBuf,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    Cancel {
        source_id: String,
    },
    Processed {
        source_id: SourceId,
        run_id: String,
        update: ProcessingUpdate,
    },
    Review {
        id: String,
        status: Option<CutStatus>,
        locked: Option<bool>,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    ApproveCuts {
        ids: Vec<String>,
        expected_revision: u64,
        reply: mpsc::SyncSender<Result<u32, EngineError>>,
    },
    SetCutsStatus {
        ids: Vec<String>,
        status: CutStatus,
        expected_revision: u64,
        reply: mpsc::SyncSender<Result<u32, EngineError>>,
    },
    ManualRanges {
        ranges: Vec<crate::api::dto::KeptRecord>,
        note: Option<String>,
        revision: Option<u64>,
        reply: mpsc::SyncSender<Result<Vec<CutRecord>, EngineError>>,
    },
    Blade {
        target: BladeTarget,
        at: i64,
        revision: Option<u64>,
        reply: mpsc::SyncSender<Result<Vec<CutRecord>, EngineError>>,
    },
    Resize {
        id: String,
        start: i64,
        end: i64,
        tolerance: i64,
        reply: mpsc::SyncSender<Result<CutRecord, EngineError>>,
    },
    TrimKeptClipEdge {
        source_id: String,
        clip_start: i64,
        clip_end: i64,
        trim_start: bool,
        target: i64,
        revision: u64,
        reply: mpsc::SyncSender<Result<crate::api::dto::KeptRecord, EngineError>>,
    },
    History {
        redo: bool,
        revision: Option<u64>,
        reply: mpsc::SyncSender<Result<(), EngineError>>,
    },
    Shutdown,
}

type Waveforms = Arc<RwLock<BTreeMap<String, Arc<Peaks>>>>;

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct Engine {
    #[cfg(target_os = "macos")]
    project_speech: std::sync::OnceLock<Arc<project_speech::ProjectSpeech>>,
    caption_projection: std::sync::Mutex<crate::captions::Projection>,
    commands: mpsc::Sender<Command>,
    identity: EngineIdentity,
    access: ProjectAccess,
    resources: String,
    save_lock: std::sync::Mutex<u64>,
    #[cfg(target_os = "macos")]
    visual_work: visual_work::VisualWork,
    #[cfg(target_os = "macos")]
    visual_lock: std::sync::Mutex<()>,
    transcription: Arc<TranscriptionHost>,
    waveforms: Waveforms,
}

fn annotate_review_signatures(
    doc: &mut crate::project::Document,
    active_rules: Option<&crate::rules::Rules>,
) {
    let cur_r_sig = crate::captions::planner::rules_signature(active_rules);
    let mut t_sigs = std::collections::HashMap::new();
    for src in doc.project.sources() {
        t_sigs.insert(
            src.id.as_uuid().to_string(),
            crate::captions::planner::transcript_signature(doc, src.id),
        );
    }
    if let Some(reviews_obj) = doc.conversation["reviews"].as_object_mut() {
        for (sid_str, rev_val) in reviews_obj.iter_mut() {
            if let Some(rmap) = rev_val.as_object_mut() {
                let t_ok = t_sigs.get(sid_str).is_some_and(|cur_t| {
                    rmap.get("transcriptSig").and_then(|v| v.as_str()) == Some(cur_t.as_str())
                });
                let r_ok =
                    rmap.get("rulesSig").and_then(|v| v.as_str()) == Some(cur_r_sig.as_str());
                rmap.insert("signaturesMatch".into(), serde_json::json!(t_ok && r_ok));
            }
        }
    }
}

pub(crate) struct AgentContextData {
    pub(crate) doc: crate::project::Document,
    pub(crate) revision: u64,
    pub(crate) waveforms: std::collections::BTreeMap<String, Arc<crate::audio::peaks::Peaks>>,
    pub(crate) silences:
        std::collections::BTreeMap<SourceId, Arc<crate::audio::silence::SilenceMap>>,
    pub(crate) cache_root: Option<PathBuf>,
    pub(crate) rulebook: crate::rulebook::Rulebook,
}

impl Engine {
    pub(crate) fn agent_context_snapshot(&self) -> Result<AgentContextData, EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::AgentContextSnapshot { reply })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv()
            .map(|b| *b)
            .map_err(|_| EngineError::Unavailable)
    }
    pub(crate) fn resources_path(&self) -> PathBuf {
        PathBuf::from(&self.resources)
    }
    pub fn commit_agent_turn(
        &self,
        doc: crate::project::Document,
        expected_revision: u64,
        undo_label: String,
        mutated: bool,
    ) -> Result<u64, EngineError> {
        if mutated && self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::CommitAgentTurn {
                doc: Box::new(doc),
                expected_revision,
                undo_label,
                mutated,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new(resources_directory: String, listener: Arc<dyn EngineListener>) -> Arc<Self> {
        Self::from_loaded(
            resources_directory,
            listener,
            crate::project::Loaded {
                document: crate::project::Document::empty(Project::new(
                    "Untitled project".into(),
                    crate::rulebook::DEFAULT_ID.into(),
                )),
                read_only: false,
                warning: None,
                preserved: None,
            },
        )
    }

    /// A movie worker opens an immutable snapshot without running interactive open-time repairs.
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn open_render_snapshot(
        resources_directory: String,
        package: String,
        listener: Arc<dyn EngineListener>,
    ) -> Result<Arc<Self>, EngineError> {
        let document = crate::project::read_committed(Path::new(&package))
            .map_err(|_| EngineError::ProjectFile)?;
        Ok(Self::from_loaded(
            resources_directory,
            listener,
            crate::project::Loaded {
                document,
                read_only: true,
                warning: None,
                preserved: None,
            },
        ))
    }
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn open_project(
        resources_directory: String,
        package: String,
        listener: Arc<dyn EngineListener>,
    ) -> Result<Arc<Self>, EngineError> {
        let mut loaded =
            crate::project::load(Path::new(&package)).map_err(|_| EngineError::ProjectFile)?;
        if !loaded.read_only
            && let Ok(tools) = MediaTools::locate(Path::new(&resources_directory), None)
        {
            let doc = &mut loaded.document;
            for source in doc.project.sources().to_vec() {
                if !source.has_audio || !crate::project::relink::available(&source) {
                    continue;
                }
                let Ok(media) = tools.probe(&source.path, source.order) else {
                    continue;
                };
                let new_end = media.source.duration;
                if new_end <= source.duration
                    || media.source.frame_rate != source.frame_rate
                    || media.source.file_fingerprint.modified_at
                        != source.file_fingerprint.modified_at
                    || media.source.file_fingerprint.size_bytes
                        != source.file_fingerprint.size_bytes
                {
                    continue;
                }
                doc.project.extend_source(source.id, new_end);
                doc.cuts.extend_source(source.id, new_end);
                // Preserve the explicit restart state for a repaired source. An
                // absent checkpoint is reserved for media that has never run.
                if let Some(checkpoint) = doc
                    .checkpoints
                    .iter_mut()
                    .find(|c| c.source_id == source.id)
                {
                    checkpoint.complete = false;
                    checkpoint.ready_through_flicks = 0;
                    checkpoint.pieces.clear();
                    checkpoint.results.clear();
                }
                let sid_str = source.id.as_uuid().to_string();
                if let Some(reviews) = doc
                    .conversation
                    .get_mut("reviews")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    reviews.remove(&sid_str);
                }
                if let Some(protections) = doc
                    .conversation
                    .get_mut("protections")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    protections.retain(|p| {
                        p["sourceId"].as_str() != Some(sid_str.as_str())
                            || p["userExplicit"].as_bool() == Some(true)
                    });
                }
                loaded.warning.get_or_insert_with(|| {
                    "Additional audio was found after the last video frame. Resume transcription to review the full recording.".into()
                });
            }
        }
        Ok(Self::from_loaded(resources_directory, listener, loaded))
    }
    /// Configure before processing starts. Hosts call off the main thread and
    /// show recovery feedback / Finder reveal from the returned access record.
    pub fn configure_rulebook(&self, directory: String) -> Result<RulebookAccess, EngineError> {
        let store = crate::rulebook::RulebookStore::new(PathBuf::from(directory));
        let loaded = store.load_default().map_err(rulebook_error)?;
        let result = RulebookAccess {
            rulebook: loaded.rulebook.clone(),
            warning: loaded.recovered_backup.as_ref().map(|_| "The rulebook couldn't be read. Default settings were restored and the original was backed up.".into()),
            preserved_path: loaded.recovered_backup.map(|p| p.to_string_lossy().into_owned()),
        };
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ConfigureRulebook {
                store: Box::new(store),
                book: Box::new(loaded.rulebook),
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)??;
        Ok(result)
    }
    pub fn active_rulebook(&self) -> Result<crate::rulebook::Rulebook, EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::GetRulebook(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)
    }
    pub fn save_rulebook(
        &self,
        book: crate::rulebook::Rulebook,
    ) -> Result<crate::rulebook::Rulebook, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SaveRulebook {
                book: Box::new(book),
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Clear review decisions and saved trims as one Rust history transaction.
    pub fn reset_review(&self) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ResetReview(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Explicit full-project reset, distinct from protected rule reapplication.
    pub fn reset_cuts(&self) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ResetCuts(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| EngineError::Unavailable)?
    }
    pub fn project_access(&self) -> ProjectAccess {
        self.access.clone()
    }
    pub fn prepare_movie_render_plan(
        &self,
        expected_revision: u64,
    ) -> Result<Arc<crate::export::movie::MovieRenderPlan>, EngineError> {
        let state = self.agent_context_snapshot()?;
        let document = state.doc;
        if state.revision != expected_revision {
            return Err(EngineError::StaleReview);
        }
        let cache = state.cache_root.or_else(crate::tools::default_cache_root);
        let mut telemetry = std::collections::HashMap::new();
        for source in document.project.sources() {
            let id = source.id.as_uuid().to_string();
            if (document.project.cursor_style.enabled
                || document
                    .project
                    .zoom_sections
                    .iter()
                    .any(|z| z.source_id == id && z.follow_cursor))
                && let Some(track) = crate::recording::telemetry::load_source_telemetry(
                    document.project.id,
                    source,
                    cache.as_deref(),
                )
            {
                telemetry.insert(id, track);
            }
        }
        let speech_spans = crate::export::movie::audio::compute_edited_speech_spans(&document);
        let has_active_a2_audio = document
            .project
            .audio_clips
            .iter()
            .any(|clip| !clip.muted && clip.end_flicks > clip.start_flicks);
        Ok(Arc::new(crate::export::movie::MovieRenderPlan {
            facts: Some(crate::export::movie::FrozenMovie::new(
                &document,
                state.revision,
            )),
            telemetry,
            cursor: document.project.cursor_style,
            masks: document.project.redaction_masks,
            overlays: document.project.media_overlays,
            grades: document.project.color_grades,
            zooms: document.project.zoom_sections,
            transitions: document.project.transitions,
            audio_mix: document.project.audio_mix,
            voice: document.project.voice_polish,
            music: document.project.music_track,
            has_active_a2_audio,
            speech_spans,
            speed_segments: document.project.speed_segments,
            clip_transforms: document.project.clip_transforms,
            reframe_tracks: document.project.reframe_tracks,
            clip_vfx_stacks: document.project.clip_vfx_stacks,
            graphic_assets: document.project.graphic_assets,
        }))
    }
    /// Edited-timeline speech spans used for AVFoundation preview A2 music ducking parity.
    pub fn edited_speech_spans(
        &self,
    ) -> Result<Vec<crate::export::movie::audio::SpeechSpanSec>, EngineError> {
        let (doc, _) = self.document()?;
        Ok(crate::export::movie::audio::compute_edited_speech_spans(
            &doc,
        ))
    }
    /// Validate the local draft and the exact surviving interval before any provider image is rendered.
    pub fn check_animation_sample(
        &self,
        expected_revision: u64,
        scope: crate::api::dto::KeptRecord,
        relative: i64,
        modules_json: String,
    ) -> Result<(), EngineError> {
        let (doc, revision) = self.document()?;
        if revision != expected_revision {
            return Err(EngineError::StaleReview);
        }
        let invalid = || EngineError::Animation {
            message: "Choose a frame inside the selected kept clip.".into(),
        };
        let clock = crate::cutlist::mapping::TimelineMap::new(doc.project.sources(), &doc.cuts)
            .map_err(|_| invalid())?;
        if scope.start_flicks < 0
            || scope.end_flicks <= scope.start_flicks
            || relative < 0
            || relative >= scope.end_flicks - scope.start_flicks
            || !clock.selectable().iter().any(|s| {
                s.source_id == scope.source_id
                    && s.start <= scope.start_flicks
                    && scope.end_flicks <= s.end
            })
        {
            return Err(invalid());
        }
        let modules: Vec<crate::model::animation::ClipAnimation> =
            serde_json::from_str(&modules_json).map_err(|_| invalid())?;
        crate::model::animation::validate_project(&modules, doc.project.sources())
            .map_err(|_| invalid())
    }
    /// Called off the UI thread. Snapshot is coherent; disk I/O never blocks the state actor.
    pub fn save_project(&self, package: String) -> Result<u64, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let mut saved = self
            .save_lock
            .lock()
            .map_err(|_| EngineError::Unavailable)?;
        let (document, revision) = self.document()?;
        crate::project::save(Path::new(&package), &document).map_err(|err|match err{
            crate::project::ProjectError::ExternalEdit=>EngineError::Caption{message:"An agent changed this project. Save your local edits as a copy, then reopen the original.".into()},_=>EngineError::ProjectFile})?;
        *saved = revision;
        Ok(revision)
    }
    pub fn saved_project_revision(&self) -> u64 {
        *self.save_lock.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn refresh_saved_project(&self, package: String) -> Result<u64, EngineError> {
        self.sync_project_from_disk(package, None)
    }
    pub fn prepare_fcpxml(
        &self,
    ) -> Result<Arc<crate::export::PreparedExport>, crate::export::ExportError> {
        let (document, revision) = self
            .document()
            .map_err(|_| crate::export::ExportError::InvalidEdit)?;
        crate::export::prepare(&document, revision, Path::new(&self.resources))
    }
    /// Checked off the UI/state actor. Changed fingerprints require explicit relinking too.
    pub fn unavailable_sources(&self) -> Result<Vec<String>, EngineError> {
        let (document, _) = self.document()?;
        Ok(document
            .project
            .sources()
            .iter()
            .filter(|s| !crate::project::relink::available(s))
            .map(|s| s.id.as_uuid().to_string())
            .collect())
    }
    pub fn relink_source(&self, source_id: String, path: String) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (document, _) = self.document()?;
        let expected = document
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .cloned()
            .ok_or(EngineError::InvalidSource)?;
        let replacement =
            crate::project::relink::locate(&expected, Path::new(&path), Path::new(&self.resources))
                .map_err(|message| EngineError::Relink { message })?;
        SourceRecord::try_from(&replacement).map_err(|_| EngineError::InvalidSource)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Relink {
                expected: Box::new(expected),
                replacement: Box::new(replacement),
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Rebuild only disposable media caches; never calls transcription or adds cuts.
    pub fn prepare_waveform(
        &self,
        source_id: String,
        caches_directory: String,
    ) -> Result<(), EngineError> {
        let (document, _) = self.document()?;
        let source = document
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .ok_or(EngineError::InvalidSource)?;
        let tools = MediaTools::locate(Path::new(&self.resources), None)
            .map_err(|_| EngineError::InvalidSource)?;
        let cache = crate::audio::cache::ProjectCache::new(
            Path::new(&caches_directory),
            document.project.id,
        )
        .map_err(|_| EngineError::InvalidSource)?;
        let cancel = Cancellation::default();
        let audio = tools
            .extract_audio(
                source,
                &cache,
                crate::audio::extract::ExtractOptions::default(),
                &cancel,
            )
            .map_err(|_| EngineError::InvalidSource)?;
        let paths = cache
            .source(source.id, &source.file_fingerprint)
            .map_err(|_| EngineError::InvalidSource)?;
        let peaks = Arc::new(
            Peaks::load_or_generate(&audio.path, &paths.peaks, &cancel)
                .map_err(|_| EngineError::InvalidSource)?,
        );
        let silences = crate::audio::silence::detect(
            &audio.path,
            crate::audio::silence::SilenceOptions::default(),
            &cancel,
        )
        .map_err(|_| EngineError::InvalidSource)?
        .clamped_to(source.duration);
        let _ = silences.write_cached(&paths.silence);
        let silences = Arc::new(silences);
        self.commands
            .send(Command::CacheReady {
                source: Box::new(source.clone()),
                peaks,
                silences,
                cache_root: Some(PathBuf::from(&caches_directory)),
            })
            .map_err(|_| EngineError::Unavailable)
    }

    pub fn register_transcriber(
        &self,
        transcriber: Arc<dyn Transcriber>,
    ) -> Result<(), TranscribeError> {
        self.transcription.register(transcriber)
    }

    pub fn transcriber_engine_id(&self) -> Option<String> {
        self.transcription.engine_id()
    }

    /// Worker API: no project state lock or state-writer wait spans the foreign
    /// async call. PIPE workers commit results through their run/revision checks.
    pub async fn transcribe_range(
        &self,
        request: TranscribeRequest,
        cancellation: Arc<TranscriptionCancellation>,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        self.transcription.transcribe(request, &cancellation).await
    }

    pub fn identity(&self) -> EngineIdentity {
        self.identity.clone()
    }

    /// No media I/O occurs here. Only the short state-writer acknowledgement waits.
    pub fn add_sources(&self, paths: Vec<String>) -> Result<String, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        if paths.is_empty() || paths.len() > 128 {
            return Err(EngineError::InvalidImport);
        }
        let paths: Vec<_> = paths.into_iter().map(PathBuf::from).collect();
        if paths.iter().any(|p| !p.is_absolute()) {
            return Err(EngineError::InvalidImport);
        }
        let batch = PendingImport {
            id: uuid::Uuid::now_v7().to_string(),
            filenames: paths.iter().map(|p| filename(p)).collect(),
        };
        let id = batch.id.clone();
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Import(ImportJob { batch, paths }, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)??;
        Ok(id)
    }

    /// Idempotent for active/completed sources. A stopped/failed source resumes
    /// unfinished sections only; already committed words survive the new run.
    pub fn start_processing(
        &self,
        source_id: String,
        caches_directory: String,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let caches = PathBuf::from(caches_directory);
        if !caches.is_absolute() {
            return Err(EngineError::InvalidSource);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Process {
                source_id,
                caches,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    pub fn cancel_processing(&self, source_id: String) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        self.commands
            .send(Command::Cancel { source_id })
            .map_err(|_| EngineError::Unavailable)
    }

    /// Bounded in-memory envelope query; never waits behind transcription or disk I/O.
    pub fn peaks(
        &self,
        source_id: String,
        start_flicks: i64,
        end_flicks: i64,
        buckets: u32,
    ) -> Result<Vec<PeakPair>, EngineError> {
        let range = crate::time::TimeRange::new(
            crate::time::Time(start_flicks),
            crate::time::Time(end_flicks),
        )
        .map_err(|_| EngineError::InvalidSource)?;
        let peaks = self
            .waveforms
            .read()
            .map_err(|_| EngineError::Unavailable)?
            .get(&source_id)
            .cloned()
            .ok_or(EngineError::InvalidSource)?;
        peaks
            .query(range, buckets)
            .map_err(|_| EngineError::InvalidSource)
    }

    /// True RMS amplitudes from the Rust PCM cache; no synthetic waveform data.
    pub fn waveform_rms(
        &self,
        source_id: String,
        start_flicks: i64,
        end_flicks: i64,
        buckets: u32,
    ) -> Result<Vec<f32>, EngineError> {
        let range = crate::time::TimeRange::new(
            crate::time::Time(start_flicks),
            crate::time::Time(end_flicks),
        )
        .map_err(|_| EngineError::InvalidSource)?;
        let peaks = self
            .waveforms
            .read()
            .map_err(|_| EngineError::Unavailable)?
            .get(&source_id)
            .cloned()
            .ok_or(EngineError::InvalidSource)?;
        peaks
            .query_rms(range, buckets)
            .map_err(|_| EngineError::InvalidSource)
    }

    /// Audio-derived RMS with one bounded, recording-wide visual gain. Query more
    /// buckets on zoom to reveal actual detail instead of stretching cached bars.
    pub fn waveform_display_rms(
        &self,
        source_id: String,
        start_flicks: i64,
        end_flicks: i64,
        buckets: u32,
    ) -> Result<Vec<f32>, EngineError> {
        let range = crate::time::TimeRange::new(
            crate::time::Time(start_flicks),
            crate::time::Time(end_flicks),
        )
        .map_err(|_| EngineError::InvalidSource)?;
        let peaks = self
            .waveforms
            .read()
            .map_err(|_| EngineError::Unavailable)?
            .get(&source_id)
            .cloned()
            .ok_or(EngineError::InvalidSource)?;
        peaks
            .query_display_rms(range, buckets)
            .map_err(|_| EngineError::InvalidSource)
    }

    pub fn set_take_included(&self, source_id: String, included: bool) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let id = uuid::Uuid::parse_str(&source_id)
            .ok()
            .and_then(|id| SourceId::try_from(id).ok())
            .ok_or(EngineError::InvalidSource)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetTakeIncluded(id, included, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn edit_timed_text(
        &self,
        expected: Option<crate::model::timed_text::TimedText>,
        replacement: Option<crate::model::timed_text::TimedText>,
        order: crate::model::timed_text::TextStackOrder,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::EditText {
                expected: Box::new(expected),
                replacement: Box::new(replacement),
                order,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn set_project_canvas(
        &self,
        canvas: crate::model::project::ProjectCanvas,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetCanvas(canvas, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn set_recording_layout(
        &self,
        source_id: String,
        ranges: Option<Vec<crate::model::recording_layout::PictureRange>>,
        layout: Option<crate::model::recording_layout::PictureLayout>,
        expected_revision: u64,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let id = uuid::Uuid::parse_str(&source_id)
            .ok()
            .and_then(|id| SourceId::try_from(id).ok())
            .ok_or(EngineError::InvalidSource)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetRecordingLayout(
                id,
                ranges,
                layout.map(Box::new),
                expected_revision,
                reply,
            ))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn set_source_framing(
        &self,
        source_id: String,
        framing: crate::model::source::SourceFraming,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        framing.validate().map_err(|_| EngineError::InvalidSource)?;
        let id = uuid::Uuid::parse_str(&source_id)
            .ok()
            .and_then(|id| SourceId::try_from(id).ok())
            .ok_or(EngineError::InvalidSource)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetSourceFraming(id, framing, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn reorder_sources(&self, source_ids: Vec<String>) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let ids: Vec<SourceId> = source_ids
            .iter()
            .map(|s| {
                uuid::Uuid::parse_str(s)
                    .ok()
                    .and_then(|id| SourceId::try_from(id).ok())
                    .ok_or(EngineError::InvalidSource)
            })
            .collect::<Result<_, _>>()?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ReorderSources(ids, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn review_cut(
        &self,
        id: String,
        status: Option<CutStatus>,
        locked: Option<bool>,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Review {
                id,
                status,
                locked,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Accept exactly the reviewed snapshot, atomically. Never includes later suggestions.
    pub fn approve_cuts(
        &self,
        ids: Vec<String>,
        expected_revision: u64,
    ) -> Result<u32, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ApproveCuts {
                ids,
                expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Atomically set the status of a reviewed snapshot of unlocked cuts in one undo step.
    pub fn set_cuts_status(
        &self,
        ids: Vec<String>,
        status: CutStatus,
        expected_revision: u64,
    ) -> Result<u32, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetCutsStatus {
                ids,
                status,
                expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Add an approved manual cut (`CutOrigin::User`), trimming unlocked overlapping cuts atomically.
    pub fn add_manual_cut(
        &self,
        source_id: String,
        start_flicks: i64,
        end_flicks: i64,
        note: Option<String>,
    ) -> Result<CutRecord, EngineError> {
        let range = crate::api::dto::KeptRecord {
            source_id,
            start_flicks,
            end_flicks,
            instance_id: None,
        };
        self.manual_ranges_request(vec![range], note, None)?
            .pop()
            .ok_or(EngineError::InvalidCut)
    }
    /// Apply all visible portions of a single gesture in one reviewed revision.
    pub fn add_manual_ranges(
        &self,
        ranges: Vec<crate::api::dto::KeptRecord>,
        note: Option<String>,
        expected_revision: u64,
    ) -> Result<Vec<CutRecord>, EngineError> {
        self.manual_ranges_request(ranges, note, Some(expected_revision))
    }
    pub fn split_cut(&self, id: String, at_flicks: i64) -> Result<Vec<CutRecord>, EngineError> {
        self.blade_request(BladeTarget::Cut(id), at_flicks, None)
    }
    pub fn split_reviewed_cut(
        &self,
        id: String,
        at_flicks: i64,
        expected_revision: u64,
    ) -> Result<Vec<CutRecord>, EngineError> {
        self.blade_request(BladeTarget::Cut(id), at_flicks, Some(expected_revision))
    }
    pub fn split_kept_clip(
        &self,
        source_id: String,
        at_flicks: i64,
        expected_revision: u64,
    ) -> Result<(), EngineError> {
        self.blade_request(
            BladeTarget::Kept(source_id),
            at_flicks,
            Some(expected_revision),
        )
        .map(|_| ())
    }
    /// One committed resize gesture. Returns the actual snapped cut, never a draft.
    pub fn resize_cut(
        &self,
        id: String,
        start_flicks: i64,
        end_flicks: i64,
        snap_tolerance_flicks: i64,
    ) -> Result<CutRecord, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Resize {
                id,
                start: start_flicks,
                end: end_flicks,
                tolerance: snap_tolerance_flicks,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    /// Atomically trim a kept clip's left (in-point) or right (out-point) edge in one undo step.
    /// Enforces source bounds, non-overlap with adjacent clips/locked cuts, and minimum duration.
    pub fn trim_kept_clip_edge(
        &self,
        source_id: String,
        clip_start_flicks: i64,
        clip_end_flicks: i64,
        trim_start: bool,
        target_flicks: i64,
        expected_revision: u64,
    ) -> Result<crate::api::dto::KeptRecord, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::TrimKeptClipEdge {
                source_id,
                clip_start: clip_start_flicks,
                clip_end: clip_end_flicks,
                trim_start,
                target: target_flicks,
                revision: expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    pub fn sync_agent_changes(
        &self,
        package: String,
        saved_revision: u64,
    ) -> Result<u64, EngineError> {
        self.sync_project_from_disk(package, Some(saved_revision))
    }
    pub fn list_tools_json(&self) -> String {
        let specs: Vec<_> = crate::tools::registry_specs()
            .into_iter()
            .map(|s| s.to_mcp_json())
            .collect();
        serde_json::json!({ "tools": specs }).to_string()
    }
    pub fn execute_tool_json(
        &self,
        name: String,
        args_json: String,
    ) -> Result<String, EngineError> {
        if self.access.read_only
            && crate::tools::registry_specs()
                .iter()
                .find(|s| s.name == name)
                .is_some_and(|s| !s.read_only)
        {
            return Err(EngineError::ReadOnly);
        }
        let args: serde_json::Value =
            serde_json::from_str(&args_json).map_err(|_| EngineError::Tool {
                message: "Tool arguments must be valid JSON.".into(),
            })?;
        if matches!(
            name.as_str(),
            "get_clip_frame"
                | "get_clip_preview"
                | "get_storyboard"
                | "list_video_templates"
                | "get_video_template"
                | "plan_video_template"
                | "render_template_preview"
        ) {
            let mut snapshot = self.agent_context_snapshot()?;
            let resources = self.resources_path();
            let cache = crate::tools::default_cache_root();
            let ctx = crate::tools::ToolContext {
                resources: Some(&resources),
                cache_root: snapshot.cache_root.as_deref().or(cache.as_deref()),
                ..Default::default()
            };
            return crate::tools::execute_with_context(
                &mut snapshot.doc,
                snapshot.revision,
                &name,
                &args,
                &ctx,
            )
            .map(|out| out.payload.to_string())
            .map_err(|e| EngineError::Tool { message: e.message });
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ExecuteTool {
                name,
                args,
                resources: PathBuf::from(&self.resources),
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        let value = response.recv().map_err(|_| EngineError::Unavailable)??;
        Ok(value.to_string())
    }
    /// Persists an on-device screen activity & OCR index for `source_id` into `ProjectCache`.
    pub fn save_screen_events_json(
        &self,
        source_id: String,
        caches_directory: String,
        index_json: String,
    ) -> Result<(), EngineError> {
        let (doc, _) = self.document()?;
        let source = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .ok_or(EngineError::InvalidSource)?;
        let index: crate::media::screen_index::ScreenEventIndex = serde_json::from_str(&index_json)
            .map_err(|_| EngineError::Tool {
                message: "Invalid screen event index JSON.".into(),
            })?;
        let cache =
            crate::audio::cache::ProjectCache::new(Path::new(&caches_directory), doc.project.id)
                .map_err(|_| EngineError::InvalidSource)?;
        let paths = cache
            .source(source.id, &source.file_fingerprint)
            .map_err(|_| EngineError::InvalidSource)?;
        index
            .write_cached(&paths.screen_events)
            .map_err(|_| EngineError::Tool {
                message: "Could not persist screen event index.".into(),
            })
    }
    /// Computes (or loads from cache) the in-process Rust `VisualIndex` (HSV+Sobel
    /// ShotBoundary + 64-bit DCT pHash deduplication) for `source_id`, returning its JSON.
    pub fn analyze_source_visual_index(
        &self,
        source_id: String,
        caches_directory: String,
        sample_interval_ms: u32,
    ) -> Result<String, EngineError> {
        let (doc, _) = self.document()?;
        let source = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .ok_or(EngineError::InvalidSource)?;
        let cache =
            crate::audio::cache::ProjectCache::new(Path::new(&caches_directory), doc.project.id)
                .map_err(|_| EngineError::InvalidSource)?;
        let paths = cache
            .source(source.id, &source.file_fingerprint)
            .map_err(|_| EngineError::InvalidSource)?;
        if let Ok(cached) =
            crate::media::visual_index::VisualIndex::read_cached(&paths.visual_index)
            && cached.sample_interval_ms == sample_interval_ms.clamp(250, 5_000)
        {
            return serde_json::to_string(&cached).map_err(|_| EngineError::Tool {
                message: "Could not serialize cached visual index.".into(),
            });
        }
        let tools = crate::media::locate::MediaTools::locate(Path::new(&self.resources), None)
            .map_err(|_| EngineError::Tool {
                message: "Bundled FFmpeg media tools are unavailable.".into(),
            })?;
        let index = crate::media::visual_index::analyze_media_visual_index(
            &tools,
            source_id,
            &source.path,
            source.duration,
            sample_interval_ms,
        )
        .map_err(|e| EngineError::Tool {
            message: format!("Visual indexing failed: {e}"),
        })?;
        let _ = index.write_cached(&paths.visual_index);
        serde_json::to_string(&index).map_err(|_| EngineError::Tool {
            message: "Could not serialize visual index.".into(),
        })
    }
    /// Runs a sub-millisecond SQLite FTS5 multimodal search across speech, on-screen OCR,
    /// visual shot boundaries, and mouse telemetry for the open project, returning JSON.
    pub fn search_project_moments_json(
        &self,
        query: String,
        caches_directory: String,
        limit: u32,
    ) -> Result<String, EngineError> {
        let (mut doc, rev) = self.document()?;
        let cache_root = PathBuf::from(caches_directory);
        let ctx = crate::tools::ToolContext {
            cache_root: Some(cache_root.as_path()),
            resources: Some(Path::new(&self.resources)),
            ..crate::tools::ToolContext::default()
        };
        let args = serde_json::json!({
            "query": query,
            "limit": limit.clamp(1, 50),
        });
        let outcome = crate::tools::execute_with_context(
            &mut doc,
            rev,
            "search_project_moments",
            &args,
            &ctx,
        )
        .map_err(|e| EngineError::Tool { message: e.message })?;
        Ok(outcome.payload.to_string())
    }
    /// Persists synchronized mouse/click/window telemetry for `source_id` into `ProjectCache`.
    pub fn save_mouse_telemetry_json(
        &self,
        source_id: String,
        caches_directory: String,
        telemetry_json: String,
    ) -> Result<(), EngineError> {
        let (doc, _) = self.document()?;
        let source = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .ok_or(EngineError::InvalidSource)?;
        let track: crate::recording::telemetry::MouseTelemetryTrack =
            serde_json::from_str(&telemetry_json).map_err(|_| EngineError::Tool {
                message: "Invalid mouse telemetry JSON.".into(),
            })?;
        let path = crate::recording::telemetry::cached_telemetry_path(
            doc.project.id,
            source,
            Path::new(&caches_directory),
        )
        .ok_or(EngineError::InvalidSource)?;
        track.write_cached(&path).map_err(|_| EngineError::Tool {
            message: "Could not persist mouse telemetry.".into(),
        })
    }
    pub fn caption_view_json(&self) -> Result<String, EngineError> {
        let (mut doc, revision) = self.document()?;
        crate::captions::planner::ensure_conversation_schema(&mut doc);
        let active_rules = self.active_rulebook().ok().and_then(|b| b.rules().ok());
        annotate_review_signatures(&mut doc, active_rules.as_ref());
        let cues = self
            .caption_projection
            .lock()
            .map_err(|_| EngineError::Unavailable)?
            .cues(&doc);
        let (lost, fingerprint) = doc.captions.orphaned_edits(&doc.words);
        Ok(serde_json::json!({
            "projectId": self.identity.project_id,
            "sessionId": self.identity.session_id,
            "revision": revision,
            "track": doc.captions,
            "conversation": doc.conversation,
            "cues": cues,
            "versionSources": doc.versions.keys().map(|id|id.as_uuid().to_string()).collect::<Vec<_>>(),
            "unmatched": lost,
            "unmatchedKey": fingerprint
        })
        .to_string())
    }
    pub fn conversation_json(&self) -> Result<String, EngineError> {
        let (mut doc, revision) = self.document()?;
        crate::captions::planner::ensure_conversation_schema(&mut doc);
        let active_rules = self.active_rulebook().ok().and_then(|b| b.rules().ok());
        annotate_review_signatures(&mut doc, active_rules.as_ref());
        Ok(serde_json::json!({
            "projectId": self.identity.project_id,
            "sessionId": self.identity.session_id,
            "revision": revision,
            "conversation": doc.conversation
        })
        .to_string())
    }
    pub fn resolve_passage_choice(
        &self,
        passage_id: String,
        option_id: String,
        expected_revision: u64,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ResolvePassageChoice {
                passage_id,
                option_id,
                expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn passage_preview(
        &self,
        passage_id: String,
        option_id: String,
        expected_revision: u64,
    ) -> Result<Vec<crate::api::dto::KeptRecord>, EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::PassagePreview {
                passage_id,
                option_id,
                expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn set_protection_cleanup(
        &self,
        protection_id: String,
        allow_cleanup: bool,
        expected_revision: u64,
    ) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SetProtectionCleanup {
                protection_id,
                allow_cleanup,
                expected_revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn edit_caption(&self, operation: String) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let op = serde_json::from_str(&operation).map_err(|_| EngineError::Caption {
            message: "Invalid caption operation.".into(),
        })?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Caption(op, reply))
            .map_err(|_| EngineError::Unavailable)?;
        response.recv().map_err(|_| EngineError::Unavailable)?
    }
    pub fn undo_review(&self, redo: bool) -> Result<(), EngineError> {
        self.request_history(redo, None)
    }
    /// Undo the displayed bulk receipt only while it is the latest transaction.
    pub fn undo_caption_style(&self, expected_revision: u64) -> Result<(), EngineError> {
        self.request_history(false, Some(expected_revision))
    }
    pub fn kept_ranges(&self) -> Result<Vec<crate::api::dto::KeptRecord>, EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Kept(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)
    }
    pub fn snapshot(&self) -> Result<EngineSnapshot, EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Snapshot(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)
    }
    /// Run passive export-diff learning (`ai_baseline -> current/exported`) against the global
    /// Editing DNA store and return an `ExportLearningReceipt` JSON payload for Studio's suggestion pill.
    pub fn observe_export_learning(
        &self,
        directory: Option<String>,
    ) -> Result<String, EngineError> {
        let (doc, _) = self.document()?;
        let dir_path = directory
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new);
        let store =
            crate::memory::EditingDnaStore::open(dir_path).map_err(|e| EngineError::Tool {
                message: e.to_string(),
            })?;
        let receipt = crate::memory::observe_project_export_diff(&store, &doc, false, true)
            .map_err(|e| EngineError::Tool {
                message: e.to_string(),
            })?;
        serde_json::to_string(&receipt).map_err(|e| EngineError::Tool {
            message: e.to_string(),
        })
    }
    /// Resolve `EffectiveEditingStyle` JSON for the currently open project (auto-matched playbook + overrides).
    pub fn resolved_editing_style_json(
        &self,
        directory: Option<String>,
    ) -> Result<String, EngineError> {
        let (doc, _) = self.document()?;
        let dir_path = directory
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new);
        let effective = crate::memory::resolve_document_effective_style(&doc, dir_path);
        serde_json::to_string(&effective).map_err(|e| EngineError::Tool {
            message: e.to_string(),
        })
    }
    /// Run the zero-token style extractor directly on the currently open project in Studio.
    pub fn extract_style_from_open_project_json(
        &self,
        playbook_name: Option<String>,
    ) -> Result<String, EngineError> {
        let (doc, _) = self.document()?;
        let report =
            crate::memory::extract_style_profile_from_documents(&[&doc], playbook_name.as_deref())
                .map_err(|e| EngineError::Tool {
                    message: e.to_string(),
                })?;
        serde_json::to_string(&report).map_err(|e| EngineError::Tool {
            message: e.to_string(),
        })
    }
}

impl Engine {
    fn request_history(&self, redo: bool, revision: Option<u64>) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::History {
                redo,
                revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    fn document(&self) -> Result<(crate::project::Document, u64), EngineError> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Document(reply))
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)
    }
    fn sync_project_from_disk(
        &self,
        package: String,
        expected: Option<u64>,
    ) -> Result<u64, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let mut saved = self
            .save_lock
            .lock()
            .map_err(|_| EngineError::Unavailable)?;
        if expected.is_some_and(|rev| rev != *saved) {
            return Err(EngineError::StaleReview);
        }
        let doc = crate::project::read_committed(Path::new(&package))
            .map_err(|_| EngineError::ProjectFile)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::SyncAgent {
                doc: Box::new(doc),
                at: *saved,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        let revision = response.recv().map_err(|_| EngineError::Unavailable)??;
        *saved = revision;
        Ok(revision)
    }
    fn from_loaded(
        resources_directory: String,
        listener: Arc<dyn EngineListener>,
        loaded: crate::project::Loaded,
    ) -> Arc<Self> {
        let project = loaded.document.project.clone();
        let access = ProjectAccess {
            read_only: loaded.read_only,
            warning: loaded.warning,
            preserved_path: loaded.preserved.map(|p| p.to_string_lossy().into_owned()),
        };
        let resources = resources_directory.clone();
        let identity = EngineIdentity {
            project_id: project.id.as_uuid().to_string(),
            session_id: uuid::Uuid::now_v7().to_string(),
        };
        let (commands, receiver) = mpsc::channel();
        let (imports, jobs) = mpsc::sync_channel::<ImportJob>(8);
        let transcription = Arc::new(TranscriptionHost::default());
        let pipeline_host = transcription.clone();
        let pipeline_commands = commands.clone();
        let pipeline_resources = resources_directory.clone();
        let (processing, processing_jobs) = mpsc::sync_channel::<ProcessingJob>(128);
        std::thread::spawn(move || {
            while let Ok(job) = processing_jobs.recv() {
                processing::process(&job, &pipeline_resources, pipeline_host.clone(), |update| {
                    let _ = pipeline_commands.send(Command::Processed {
                        source_id: job.source.id,
                        run_id: job.run_id.clone(),
                        update,
                    });
                });
            }
        });
        let worker_commands = commands.clone();
        std::thread::spawn(move || {
            while let Ok(job) = jobs.recv() {
                let result = inspect(job, Path::new(&resources_directory));
                if worker_commands.send(Command::Imported(result)).is_err() {
                    break;
                }
            }
        });
        let state_identity = identity.clone();
        let waveforms = Waveforms::default();
        let state_waveforms = waveforms.clone();
        #[cfg(target_os = "macos")]
        let (visual_work, visual_wakes) = visual_work::VisualWork::new();
        #[cfg(target_os = "macos")]
        let writer_visual = visual_work.clone();
        std::thread::spawn(move || {
            let mut state = State::new(project, state_identity, listener, state_waveforms);
            #[cfg(target_os = "macos")]
            {
                state.visual_work = Some(writer_visual);
            }
            state.restore_document(loaded.document);
            state.run(receiver, imports, processing)
        });
        let engine = Arc::new(Self {
            #[cfg(target_os = "macos")]
            visual_work,
            #[cfg(target_os = "macos")]
            visual_lock: Default::default(),
            #[cfg(target_os = "macos")]
            project_speech: Default::default(),
            caption_projection: Default::default(),
            commands,
            identity,
            access,
            resources,
            save_lock: std::sync::Mutex::new(0),
            transcription,
            waveforms,
        });
        #[cfg(target_os = "macos")]
        {
            let weak = Arc::downgrade(&engine);
            std::thread::spawn(move || Engine::visual_worker(weak, visual_wakes));
        }
        engine
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
    }
}

fn filename(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn inspect(job: ImportJob, resources: &Path) -> ImportResult {
    let tools = MediaTools::locate(resources, None);
    let supported: Vec<_> = job
        .paths
        .iter()
        .filter(|p| supported_extension(p))
        .cloned()
        .collect();
    let mut probed = match tools {
        Ok(tools) => tools.probe_batch(&supported).into_iter(),
        Err(_) => supported
            .iter()
            .map(|_| Err(ProbeError::ToolUnavailable))
            .collect::<Vec<_>>()
            .into_iter(),
    };
    let results = job.paths.into_iter().map(|path| {
        let name = filename(&path);
        let result = if !supported_extension(&path) {
            Err("This file isn't supported. Choose an MP4 or MOV video.".into())
        } else {
            probed.next().unwrap_or(Err(ProbeError::Unreadable)).map_err(|e| e.to_string()).and_then(|media| {
                if !media.source.has_audio { Err("This video has no audio track, so it can't be transcribed.".into()) }
                else if !["h264", "hevc", "prores"].contains(&media.video_codec.as_str()) {
                    Err("This video codec isn't supported. Choose H.264, HEVC or ProRes in MP4 or MOV.".into())
                } else { Ok(media) }
            })
        };
        (name, result)
    }).collect();
    ImportResult {
        batch: job.batch,
        results,
    }
}

fn supported_extension(path: &Path) -> bool {
    path.extension().and_then(|x| x.to_str()).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "mp4" | "mov" | "m4v" | "webm" | "mkv"
        )
    })
}

impl Engine {
    fn manual_ranges_request(
        &self,
        ranges: Vec<crate::api::dto::KeptRecord>,
        note: Option<String>,
        revision: Option<u64>,
    ) -> Result<Vec<CutRecord>, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::ManualRanges {
                ranges,
                note,
                revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
    fn blade_request(
        &self,
        target: BladeTarget,
        at: i64,
        revision: Option<u64>,
    ) -> Result<Vec<CutRecord>, EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Blade {
                target,
                at,
                revision,
                reply,
            })
            .map_err(|_| EngineError::Unavailable)?;
        response
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| EngineError::Unavailable)?
    }
}

const MIN_EDIT_FLICKS: i64 = 35_280_000; // 50 ms
fn parse_source_id(raw: &str) -> Result<SourceId, EngineError> {
    SourceId::try_from(uuid::Uuid::parse_str(raw).map_err(|_| EngineError::InvalidSource)?)
        .map_err(|_| EngineError::InvalidSource)
}

struct State {
    #[cfg(target_os = "macos")]
    visual_work: Option<visual_work::VisualWork>,
    project: Project,
    identity: EngineIdentity,
    events: EventEmitter,
    pending: Vec<PendingImport>,
    reports: Vec<ImportReport>,
    processing: BTreeMap<SourceId, LocalRun>,
    transcript: sentences::Transcript,
    versions: crate::transcribe::versions::Versions,
    conversation: serde_json::Value,
    captions: crate::captions::Captions,
    cuts: CutList,
    silences: BTreeMap<SourceId, Arc<crate::audio::silence::SilenceMap>>,
    history: crate::history::HistoryStack,
    rulebook: crate::rulebook::Rulebook,
    rulebook_store: Option<Box<crate::rulebook::RulebookStore>>,
    waveforms: Waveforms,
    cache_root: Option<PathBuf>,
    import_queue: Option<ImportQueueSettings>,
}

struct LocalRun {
    record: SourceProcessingRecord,
    cancel: Cancellation,
    pieces: Vec<Piece>,
    results: BTreeMap<PieceAddress, Vec<WordTiming>>,
}

impl State {
    fn document(&self) -> crate::project::Document {
        crate::project::Document {
            project: self.project.clone(),
            words: self.transcript.words.clone(),
            versions: self.versions.clone(),
            sentences: self.transcript.sentences.clone(),
            cuts: self.cuts.clone(),
            conversation: self.conversation.clone(),
            captions: self.captions.clone(),
            checkpoints: self
                .processing
                .iter()
                .map(|(source_id, run)| crate::project::Checkpoint {
                    source_id: *source_id,
                    complete: run.record.phase == SourceProcessingPhase::Transcribed,
                    ready_through_flicks: run.record.ready_through_flicks,
                    pieces: run.pieces.clone(),
                    results: run
                        .results
                        .iter()
                        .map(|(address, words)| crate::project::PieceWords {
                            address: *address,
                            words: words.clone(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
    fn restore_document(&mut self, mut document: crate::project::Document) {
        if document.conversation.get("questions").is_some()
            || document.conversation.get("protectedSpans").is_some()
            || document.conversation.get("passages").is_some()
            || document.conversation.get("protections").is_some()
            || !document.captions.legacy_passages.is_empty()
            || !document.captions.legacy_cut_reviews.is_empty()
        {
            crate::captions::planner::ensure_conversation_schema(&mut document);
        }
        self.versions = document.versions;
        self.cuts = document.cuts;
        self.transcript = sentences::Transcript {
            words: document.words,
            sentences: document.sentences,
        };
        self.conversation = document.conversation;
        self.captions = document.captions;
        for checkpoint in document.checkpoints {
            let has_failed_piece = checkpoint
                .pieces
                .iter()
                .any(|p| matches!(p.status(), PieceStatus::Failed { .. }));
            let record = SourceProcessingRecord {
                source_id: checkpoint.source_id.as_uuid().to_string(),
                run_id: uuid::Uuid::now_v7().to_string(),
                phase: if has_failed_piece {
                    SourceProcessingPhase::NeedsAttention
                } else if checkpoint.complete {
                    SourceProcessingPhase::Transcribed
                } else {
                    SourceProcessingPhase::Stopped
                },
                fraction: checkpoint.complete.then_some(1.0),
                ready_through_flicks: checkpoint.ready_through_flicks,
                pieces: checkpoint.pieces.iter().map(PieceRecord::from).collect(),
                message: has_failed_piece.then(|| {
                    "Retake review is waiting for a complete transcript. Retry the failed section."
                        .into()
                }),
            };
            self.processing.insert(
                checkpoint.source_id,
                LocalRun {
                    record,
                    cancel: Cancellation::default(),
                    pieces: checkpoint.pieces,
                    results: checkpoint
                        .results
                        .into_iter()
                        .map(|r| (r.address, r.words))
                        .collect(),
                },
            );
        }
        // A source with no persisted run has never started. The host may enqueue
        // it when speech setup completes. Explicitly stopped runs have checkpoints.
    }

    fn start_processing(
        &mut self,
        source_id: &str,
        caches: PathBuf,
        jobs: &mpsc::SyncSender<ProcessingJob>,
    ) -> Result<(), EngineError> {
        let source = self
            .project
            .sources()
            .iter()
            .find(|s| s.id.as_uuid().to_string() == source_id)
            .ok_or(EngineError::InvalidSource)?
            .clone();
        if self.processing.get(&source.id).is_some_and(|r| {
            !matches!(
                r.record.phase,
                SourceProcessingPhase::Stopped | SourceProcessingPhase::NeedsAttention
            )
        }) {
            return Ok(());
        }
        let run_id = uuid::Uuid::now_v7().to_string();
        let cancel = Cancellation::default();
        let completed = self
            .processing
            .get(&source.id)
            .map(|r| r.results.keys().copied().collect())
            .unwrap_or_default();
        jobs.try_send(ProcessingJob {
            language: crate::settings::language(&self.captions.language)
                .and_then(|l| l.locale.clone())
                .unwrap_or_else(|| self.captions.language.clone()),
            run_id: run_id.clone(),
            source: source.clone(),
            project_id: self.project.id,
            caches,
            cancel: cancel.clone(),
            completed,
        })
        .map_err(|_| EngineError::Busy)?;
        let old = self.processing.remove(&source.id);
        let record = SourceProcessingRecord {
            source_id: source_id.into(),
            run_id,
            phase: SourceProcessingPhase::Waiting,
            fraction: old.as_ref().and_then(|r| r.record.fraction),
            ready_through_flicks: old.as_ref().map_or(0, |r| r.record.ready_through_flicks),
            pieces: old
                .as_ref()
                .map_or_else(Vec::new, |r| r.record.pieces.clone()),
            message: None,
        };
        self.processing.insert(
            source.id,
            LocalRun {
                record: record.clone(),
                cancel,
                pieces: old.as_ref().map_or_else(Vec::new, |r| r.pieces.clone()),
                results: old.map_or_else(BTreeMap::new, |r| r.results),
            },
        );
        self.publish(vec![EngineEvent::ProcessingChanged { state: record }], true);
        Ok(())
    }

    fn cancel_processing(&mut self, source_id: &str) {
        let Some(run) = self
            .processing
            .values_mut()
            .find(|r| r.record.source_id == source_id)
        else {
            return;
        };
        if matches!(
            run.record.phase,
            SourceProcessingPhase::Transcribed
                | SourceProcessingPhase::NeedsAttention
                | SourceProcessingPhase::Stopped
                | SourceProcessingPhase::Cancelling
        ) {
            return;
        }
        run.cancel.cancel();
        // Queued sources need not wait behind another recording to acknowledge cancellation.
        let waiting = run.record.phase == SourceProcessingPhase::Waiting;
        run.record.phase = if waiting {
            SourceProcessingPhase::Stopped
        } else {
            SourceProcessingPhase::Cancelling
        };
        let state = run.record.clone();
        self.publish(vec![EngineEvent::ProcessingChanged { state }], true);
    }

    fn rebuild_transcript(&self) -> Result<sentences::Transcript, TranscribeError> {
        let mut inputs = vec![];
        let mut unready = vec![];
        for source in self.project.sources() {
            if let Some(run) = self.processing.get(&source.id) {
                for piece in &run.pieces {
                    if let Some(words) = run.results.get(&piece.address) {
                        inputs.push((piece, words.as_slice()));
                    } else {
                        unready.push((source.id, piece.owned));
                    }
                }
            } else {
                unready.push((
                    source.id,
                    crate::time::TimeRange::new(crate::time::Time::ZERO, source.duration)
                        .expect("source duration"),
                ));
            }
        }
        let words = stitch_pieces(&inputs)?;
        sentences::build(self.project.sources(), &words, &unready)
            .map_err(|_| TranscribeError::InvalidResult)
    }

    fn commit_processing(&mut self, source_id: SourceId, run_id: &str, update: ProcessingUpdate) {
        let Some(run) = self.processing.get_mut(&source_id) else {
            return;
        };
        if run.record.run_id != run_id {
            return;
        }
        // Cancellation wins over a result already queued by the foreign engine.
        if run.cancel.is_cancelled() && !matches!(update, ProcessingUpdate::Finished { .. }) {
            return;
        }
        let mut completed = None;
        let mut finished = None;
        let mut waveform_ready = false;
        let mut proposals = vec![];
        match update {
            ProcessingUpdate::Preparing => run.record.phase = SourceProcessingPhase::Preparing,
            ProcessingUpdate::Prepared(mut pieces, peaks, silences) => {
                // Wait for timed words before turning acoustic quiet candidates
                // into cuts. Otherwise soft speech can be removed before ASR
                // has had a chance to protect it.
                self.silences.insert(source_id, silences);
                self.waveforms
                    .write()
                    .expect("waveforms")
                    .insert(source_id.as_uuid().to_string(), peaks);
                waveform_ready = true;
                for piece in &mut pieces {
                    if run.results.contains_key(&piece.address) {
                        let _ = piece.transition(PieceStatus::Transcribing, false);
                        let _ = piece.transition(PieceStatus::Done, false);
                    }
                }
                run.pieces = pieces;
                run.record.phase = SourceProcessingPhase::Transcribing;
                run.record.fraction = Some(0.0);
            }
            ProcessingUpdate::Started(address) => {
                if let Some(piece) = run.pieces.iter_mut().find(|p| p.address == address) {
                    let _ = piece.transition(PieceStatus::Transcribing, false);
                }
            }
            ProcessingUpdate::Completed(address, result) => {
                if let Some(piece) = run.pieces.iter_mut().find(|p| p.address == address) {
                    match result {
                        Ok(words) => {
                            run.results.insert(address, words);
                            completed = Some(address);
                        }
                        Err(error) => {
                            let _ = piece.transition(
                                PieceStatus::Failed {
                                    reason: error.to_string(),
                                },
                                false,
                            );
                        }
                    }
                }
            }
            ProcessingUpdate::Failed(message) => run.record.message = Some(message),
            ProcessingUpdate::Finished { cancelled } => {
                run.record.phase = if cancelled || run.cancel.is_cancelled() {
                    SourceProcessingPhase::Stopped
                } else if run.record.message.is_some()
                    || run.pieces.iter().any(|p| p.status() != &PieceStatus::Done)
                {
                    run.record.message.get_or_insert_with(|| {
                        "Retake review is waiting for a complete transcript. Retry the failed section.".into()
                    });
                    SourceProcessingPhase::NeedsAttention
                } else {
                    SourceProcessingPhase::Transcribed
                };
                finished = Some(matches!(run.record.phase, SourceProcessingPhase::Stopped));
            }
        }
        let mut events = vec![];
        if waveform_ready {
            events.push(EngineEvent::WaveformReady {
                source_id: source_id.as_uuid().to_string(),
            });
        }
        if let Some(address) = completed {
            let transcript = self.rebuild_transcript();
            let run = self.processing.get_mut(&source_id).expect("run exists");
            let piece = run
                .pieces
                .iter_mut()
                .find(|p| p.address == address)
                .expect("submitted piece");
            match transcript {
                Ok(transcript) => {
                    let _ = piece.transition(PieceStatus::Done, false);
                    let mut transcript = transcript;
                    crate::captions::reconcile_words(&self.transcript.words, &mut transcript.words);
                    self.transcript = transcript;
                    if let Some(source) = self.project.sources().iter().find(|s| s.id == source_id)
                    {
                        let ready = run
                            .pieces
                            .iter()
                            .take_while(|p| p.status() == &PieceStatus::Done)
                            .last()
                            .map_or(crate::time::Time::ZERO, |p| p.owned.end());
                        if let Some(silence) = self.silences.get(&source.id) {
                            proposals.extend(
                                pause_proposals(
                                    source,
                                    silence,
                                    &self.rulebook,
                                    &self.transcript.words,
                                )
                                .into_iter()
                                .filter(|cut| cut.range.end() <= ready),
                            );
                        }
                        proposals.extend(crate::rules::fillers_with_audio(
                            source,
                            &self.transcript.words,
                            &self.rulebook.rules().expect("validated rulebook"),
                            self.silences.get(&source.id).map(Arc::as_ref),
                        ));
                    }
                    events.push(EngineEvent::TranscriptChanged {
                        words: self.word_records(),
                        sentences: self
                            .transcript
                            .sentences
                            .iter()
                            .map(SentenceRecord::from)
                            .collect(),
                    });
                }
                Err(error) => {
                    run.results.remove(&address);
                    let _ = piece.transition(
                        PieceStatus::Failed {
                            reason: error.to_string(),
                        },
                        false,
                    );
                }
            }
        }
        if finished == Some(false)
            && self
                .processing
                .get(&source_id)
                .is_some_and(|run| run.record.phase == SourceProcessingPhase::Transcribed)
            && let Some(source) = self.project.sources().iter().find(|s| s.id == source_id)
        {
            proposals.extend(crate::rules::retakes::suggest(
                source,
                &self.transcript.words,
                &self.transcript.sentences,
                &self.rulebook.rules().expect("validated rulebook"),
                self.silences.get(&source_id).map(Arc::as_ref),
            ));
        }
        events.extend(self.add_proposals(proposals));
        let run = self.processing.get_mut(&source_id).expect("run exists");
        let total: i64 = run.pieces.iter().map(|p| p.owned.duration().0).sum();
        if total > 0 {
            let done: i64 = run
                .pieces
                .iter()
                .filter(|p| p.status() == &PieceStatus::Done)
                .map(|p| p.owned.duration().0)
                .sum();
            run.record.fraction = Some(done as f32 / total as f32);
            run.record.ready_through_flicks = run
                .pieces
                .iter()
                .take_while(|p| p.status() == &PieceStatus::Done)
                .last()
                .map_or(0, |p| p.owned.end().0);
        }
        run.record.pieces = run.pieces.iter().map(PieceRecord::from).collect();
        events.push(EngineEvent::ProcessingChanged {
            state: run.record.clone(),
        });
        if let Some(cancelled) = finished {
            events.push(EngineEvent::ProcessingFinished {
                run_id: run_id.into(),
                cancelled,
            });
        }
        self.publish(events, true);
    }
}
impl State {
    fn new(
        project: Project,
        identity: EngineIdentity,
        listener: Arc<dyn EngineListener>,
        waveforms: Waveforms,
    ) -> Self {
        let events = EventEmitter::new(
            identity.project_id.clone(),
            identity.session_id.clone(),
            0,
            listener,
        );
        Self {
            project,
            identity,
            events,
            pending: vec![],
            reports: vec![],
            processing: BTreeMap::new(),
            cuts: CutList::new(&[]).expect("empty cuts"),
            silences: BTreeMap::new(),
            history: crate::history::HistoryStack::default(),
            rulebook: crate::rulebook::Rulebook::default(),
            rulebook_store: None,
            waveforms,
            cache_root: None,
            import_queue: None,
            #[cfg(target_os = "macos")]
            visual_work: None,
            versions: Default::default(),
            captions: Default::default(),
            conversation: serde_json::json!({"messages":[]}),
            transcript: sentences::Transcript {
                words: vec![],
                sentences: vec![],
            },
        }
    }
    fn sources(&self) -> Vec<SourceRecord> {
        self.project
            .sources()
            .iter()
            .map(|s| SourceRecord::try_from(s).expect("validated import source"))
            .collect()
    }
    fn publish(&mut self, events: Vec<EngineEvent>, changed: bool) {
        #[cfg(target_os = "macos")]
        if let Some(work) = &self.visual_work
            && events
                .iter()
                .any(|e| matches!(e, EngineEvent::SourcesChanged { .. }))
        {
            work.wake();
        }
        let revision = self.events.position().1 + u64::from(changed);
        self.events
            .publish(
                revision,
                RevisionKind::Notification,
                events,
                self.history_info(),
            )
            .expect("single writer revision");
    }
    fn run(
        mut self,
        commands: mpsc::Receiver<Command>,
        imports: mpsc::SyncSender<ImportJob>,
        processing: mpsc::SyncSender<ProcessingJob>,
    ) {
        while let Ok(command) = commands.recv() {
            match command {
                Command::ConfigureRulebook { store, book, reply } => {
                    let result = if self.rulebook_store.is_some() || self.processing_active() {
                        Err(EngineError::Busy)
                    } else {
                        self.rulebook = *book;
                        self.rulebook_store = Some(store);
                        Ok(())
                    };
                    let _ = reply.send(result);
                }
                Command::GetRulebook(reply) => {
                    let _ = reply.send(self.rulebook.clone());
                }
                Command::ResetReview(reply) => {
                    let _ = reply.send(self.reset_review());
                }
                Command::ResetCuts(reply) => {
                    let _ = reply.send(self.reset_cuts());
                }
                Command::SaveRulebook { book, reply } => {
                    let _ = reply.send(self.save_rules(*book));
                }
                Command::SyncAgent { doc, at, reply } => {
                    let result = (|| {
                        let rev = self.events.position().1;
                        if doc.project.id != self.project.id {
                            return Err(EngineError::InvalidSource);
                        }
                        if doc.captions.agent_revision <= self.captions.agent_revision {
                            return Ok(at);
                        }
                        if at != rev {
                            return Err(EngineError::StaleReview);
                        }
                        let mut tx = crate::history::Transaction::between(
                            "Agent edits",
                            &self.cuts,
                            &doc.cuts,
                        )
                        .map_err(|_| EngineError::InvalidCut)?;
                        let project_changed = doc.project != self.project;
                        let sources_changed = doc.project.sources() != self.project.sources();
                        if project_changed {
                            tx.project_snapshot =
                                Some(Box::new((self.project.clone(), doc.project.clone())));
                        }
                        if doc.captions != self.captions {
                            tx.captions =
                                Some(Box::new((self.captions.clone(), doc.captions.clone())));
                        }
                        if doc.conversation != self.conversation {
                            tx.conversation = Some(Box::new((
                                self.conversation.clone(),
                                doc.conversation.clone(),
                            )));
                        }
                        let changes = transaction_events(&tx, false);
                        self.history.record(tx);
                        self.project = doc.project;
                        self.captions = doc.captions;
                        self.cuts = doc.cuts;
                        self.conversation = doc.conversation;
                        self.publish_multi_domain(
                            changes,
                            project_changed,
                            sources_changed,
                            RevisionKind::UserTransaction,
                        );
                        Ok(self.events.position().1)
                    })();
                    let _ = reply.send(result);
                }
                Command::ExecuteTool {
                    name,
                    args,
                    resources,
                    reply,
                } => {
                    let result = (|| {
                        if name == "undo" || name == "redo" {
                            let redo = name == "redo";
                            self.history(redo)?;
                            let rev = self.events.position().1;
                            let summary = self.history_info();
                            return Ok(serde_json::json!({
                                "revision": rev,
                                "action": name,
                                "canUndo": summary.can_undo,
                                "canRedo": summary.can_redo,
                                "undoLabel": summary.undo_label,
                                "redoLabel": summary.redo_label,
                            }));
                        }
                        let rev = self.events.position().1;
                        let mut doc = self.document();
                        let wf_guard = self.waveforms.read().expect("waveforms");
                        let fallback_cache = crate::tools::default_cache_root();
                        let ctx = crate::tools::ToolContext {
                            waveforms: Some(&wf_guard),
                            silences: Some(&self.silences),
                            cache_root: self.cache_root.as_deref().or(fallback_cache.as_deref()),
                            resources: Some(resources.as_path()),
                            project_path: None,
                            speech_models_dir: None,
                            rules: self.rulebook.rules().ok(),
                        };
                        let outcome =
                            crate::tools::execute_with_context(&mut doc, rev, &name, &args, &ctx)
                                .map_err(|err| {
                                if err.code == "stale_revision" {
                                    EngineError::StaleReview
                                } else {
                                    EngineError::Tool {
                                        message: err.message,
                                    }
                                }
                            })?;
                        drop(wf_guard);
                        if outcome.mutated {
                            let mut tx = crate::history::Transaction::between(
                                &outcome.undo_label,
                                &self.cuts,
                                &doc.cuts,
                            )
                            .map_err(|_| EngineError::InvalidCut)?;
                            let project_changed = doc.project != self.project;
                            let sources_changed = doc.project.sources() != self.project.sources();
                            if project_changed {
                                tx.project_snapshot =
                                    Some(Box::new((self.project.clone(), doc.project.clone())));
                            }
                            if doc.captions != self.captions {
                                tx.captions =
                                    Some(Box::new((self.captions.clone(), doc.captions.clone())));
                            }
                            if doc.conversation != self.conversation {
                                tx.conversation = Some(Box::new((
                                    self.conversation.clone(),
                                    doc.conversation.clone(),
                                )));
                            }
                            let changes = transaction_events(&tx, false);
                            self.history.record(tx);
                            self.project = doc.project;
                            self.captions = doc.captions;
                            self.cuts = doc.cuts;
                            self.conversation = doc.conversation;
                            if doc.words != self.transcript.words
                                || doc.sentences != self.transcript.sentences
                            {
                                self.transcript = sentences::Transcript {
                                    words: doc.words,
                                    sentences: doc.sentences,
                                };
                            }
                            self.publish_multi_domain(
                                changes,
                                project_changed,
                                sources_changed,
                                RevisionKind::UserTransaction,
                            );
                        }
                        Ok(outcome.payload)
                    })();
                    let _ = reply.send(result);
                }
                Command::CommitAgentTurn {
                    doc,
                    expected_revision,
                    undo_label,
                    mutated,
                    reply,
                } => {
                    let result = (|| {
                        let rev = self.events.position().1;
                        if doc.project.id != self.project.id {
                            return Err(EngineError::InvalidSource);
                        }
                        if mutated {
                            if expected_revision != rev {
                                return Err(EngineError::StaleReview);
                            }
                            let mut tx = crate::history::Transaction::between(
                                &undo_label,
                                &self.cuts,
                                &doc.cuts,
                            )
                            .map_err(|_| EngineError::InvalidCut)?;
                            let project_changed = doc.project != self.project;
                            let sources_changed = doc.project.sources() != self.project.sources();
                            if project_changed {
                                tx.project_snapshot =
                                    Some(Box::new((self.project.clone(), doc.project.clone())));
                            }
                            if doc.captions != self.captions {
                                tx.captions =
                                    Some(Box::new((self.captions.clone(), doc.captions.clone())));
                            }
                            if doc.conversation != self.conversation {
                                tx.conversation = Some(Box::new((
                                    self.conversation.clone(),
                                    doc.conversation.clone(),
                                )));
                            }
                            let changes = transaction_events(&tx, false);
                            self.history.record(tx);
                            self.project = doc.project;
                            self.captions = doc.captions;
                            self.cuts = doc.cuts;
                            self.conversation = doc.conversation;
                            if doc.words != self.transcript.words
                                || doc.sentences != self.transcript.sentences
                            {
                                self.transcript = sentences::Transcript {
                                    words: doc.words,
                                    sentences: doc.sentences,
                                };
                            }
                            self.publish_multi_domain(
                                changes,
                                project_changed,
                                sources_changed,
                                RevisionKind::UserTransaction,
                            );
                            Ok(self.events.position().1)
                        } else {
                            self.conversation = doc.conversation;
                            self.publish_multi_domain(
                                vec![],
                                false,
                                false,
                                RevisionKind::UserTransaction,
                            );
                            Ok(self.events.position().1)
                        }
                    })();
                    let _ = reply.send(result);
                }
                Command::AgentContextSnapshot { reply } => {
                    let rev = self.events.position().1;
                    let doc = self.document();
                    let waveforms = self.waveforms.read().expect("waveforms").clone();
                    let silences = self.silences.clone();
                    let cache_root = self.cache_root.clone();
                    let rulebook = self.rulebook.clone();
                    let _ = reply.send(Box::new(AgentContextData {
                        doc,
                        revision: rev,
                        waveforms,
                        silences,
                        cache_root,
                        rulebook,
                    }));
                }
                Command::CaptionJob {
                    window,
                    window_index,
                    window_total,
                    call_delta,
                    answer,
                    engine,
                    grant,
                    frozen,
                    cancelled,
                    reply,
                } => {
                    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                        let _ = reply.send(Err(EngineError::Caption {
                            message: "Cancelled.".into(),
                        }));
                        continue;
                    }
                    if window.job == crate::captions::jobs::Job::AgentPrompt {
                        if let Some(expected_pid) = window.data["originProjectId"].as_str()
                            && expected_pid != self.project.id.as_uuid().to_string()
                        {
                            let _ = reply.send(Err(EngineError::StaleReview));
                            continue;
                        }
                        if let Some(expected_rev) = window.data["originRevision"].as_u64()
                            && self.events.position().1 != expected_rev
                        {
                            let _ = reply.send(Err(EngineError::StaleReview));
                            continue;
                        }
                    }
                    let mut doc = self.document();
                    let active_rules = self.rulebook.rules().ok();
                    let result = crate::captions::jobs::apply_with_context(
                        &mut doc,
                        &window,
                        &answer,
                        &engine,
                        &frozen,
                        &self.silences,
                        active_rules.as_ref(),
                    )
                    .map_err(|m| {
                        if m.starts_with("Stale chat reply")
                            || m.starts_with("Project changed since chat prompt")
                        {
                            EngineError::StaleReview
                        } else {
                            EngineError::Caption { message: m.into() }
                        }
                    })
                    .and_then(|()| {
                        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                            return Err(EngineError::Caption {
                                message: "Cancelled.".into(),
                            });
                        }
                        if window.job == crate::captions::jobs::Job::CutReview
                            && window.data["partialScope"].as_bool() != Some(true)
                            && let Some(sid_str) = window.data["sourceId"].as_str()
                            && let Some(src) = doc
                                .project
                                .sources()
                                .iter()
                                .find(|s| s.id.as_uuid().to_string() == sid_str)
                                .cloned()
                        {
                            let t_sig =
                                crate::captions::planner::transcript_signature(&doc, src.id);
                            let r_sig =
                                crate::captions::planner::rules_signature(active_rules.as_ref());
                            crate::captions::planner::ensure_conversation_schema(&mut doc);
                            let total_w = window_total.max(window_index + 1);
                            let mut completed_set: std::collections::BTreeSet<u32> = doc
                                .conversation["reviews"]
                                .get(sid_str)
                                .filter(|r| {
                                    r["transcriptSig"].as_str() == Some(t_sig.as_str())
                                        && r["rulesSig"].as_str() == Some(r_sig.as_str())
                                        && r["provider"].as_str() == Some(engine.as_str())
                                })
                                .and_then(|r| {
                                    r.get("completedWindowIndices")
                                        .and_then(|arr| arr.as_array())
                                        .map(|arr| {
                                            arr.iter()
                                                .filter_map(|v| v.as_u64().map(|n| n as u32))
                                                .collect::<std::collections::BTreeSet<u32>>()
                                        })
                                })
                                .unwrap_or_default();
                            completed_set.insert(window_index);
                            let valid_completed =
                                completed_set.iter().filter(|&&idx| idx < total_w).count() as u32;
                            let prev_calls = doc.conversation["reviews"]
                                .get(sid_str)
                                .filter(|r| {
                                    r["transcriptSig"].as_str() == Some(t_sig.as_str())
                                        && r["rulesSig"].as_str() == Some(r_sig.as_str())
                                        && r["provider"].as_str() == Some(engine.as_str())
                                })
                                .and_then(|r| r["providerCallCount"].as_u64())
                                .unwrap_or(0) as u32;
                            doc.conversation["reviews"][sid_str] = serde_json::json!({
                                "transcriptSig": t_sig,
                                "rulesSig": r_sig,
                                "completedWindows": valid_completed,
                                "completedWindowIndices": completed_set,
                                "totalWindows": total_w,
                                "provider": engine,
                                "providerCallCount": prev_calls.saturating_add(call_delta),
                                "signaturesMatch": true
                            });
                        }
                        if let Some(key) = grant {
                            doc.captions.consent.insert(key);
                        }
                        let mut tx = crate::history::Transaction::between(
                            format!("Apply {}", window.job.name()),
                            &self.cuts,
                            &doc.cuts,
                        )
                        .map_err(|_| EngineError::InvalidCut)?;
                        if doc.captions != self.captions {
                            tx.captions =
                                Some(Box::new((self.captions.clone(), doc.captions.clone())));
                        }
                        if doc.conversation != self.conversation {
                            tx.conversation = Some(Box::new((
                                self.conversation.clone(),
                                doc.conversation.clone(),
                            )));
                        }
                        let changes = transaction_events(&tx, false);
                        if tx.captions.is_some() || tx.conversation.is_some() || !changes.is_empty()
                        {
                            self.history.record(tx);
                            self.cuts = doc.cuts;
                            self.captions = doc.captions;
                            self.conversation = doc.conversation;
                            self.publish_cut_changes(changes, RevisionKind::UserTransaction);
                        }
                        Ok(())
                    });
                    let _ = reply.send(result);
                }
                Command::ResolvePassageChoice {
                    passage_id,
                    option_id,
                    expected_revision,
                    reply,
                } => {
                    let result = (|| {
                        if self.events.position().1 != expected_revision {
                            return Err(EngineError::StaleReview);
                        }
                        let mut doc = self.document();
                        let prior_choice = doc
                            .conversation
                            .get("passages")
                            .and_then(|p| p.get(&passage_id))
                            .and_then(|p| p.get("choice"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("pending")
                            .to_owned();
                        let prior_decided = doc
                            .conversation
                            .get("passages")
                            .and_then(|p| p.get(&passage_id))
                            .and_then(|p| p.get("userDecided"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        let active_rules = self.rulebook.rules().ok();
                        crate::captions::planner::resolve_passage_choice(
                            &mut doc,
                            &passage_id,
                            &option_id,
                            &self.silences,
                            active_rules.as_ref(),
                        )
                        .map_err(|m| EngineError::Caption { message: m.into() })?;
                        let after_choice = doc
                            .conversation
                            .get("passages")
                            .and_then(|p| p.get(&passage_id))
                            .and_then(|p| p.get("choice"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("pending")
                            .to_owned();
                        if !prior_decided || prior_choice != after_choice {
                            crate::captions::planner::record_passage_choice_messages(
                                &mut doc,
                                &passage_id,
                                prior_decided && prior_choice != "pending",
                            );
                        }
                        let mut tx = crate::history::Transaction::between(
                            "Confirm retake choice",
                            &self.cuts,
                            &doc.cuts,
                        )
                        .map_err(|_| EngineError::InvalidCut)?;
                        if doc.conversation != self.conversation {
                            tx.conversation = Some(Box::new((
                                self.conversation.clone(),
                                doc.conversation.clone(),
                            )));
                        }
                        let changes = transaction_events(&tx, false);
                        if tx.conversation.is_some() || !changes.is_empty() {
                            self.history.record(tx);
                            self.cuts = doc.cuts;
                            self.conversation = doc.conversation;
                            self.publish_cut_changes(changes, RevisionKind::UserTransaction);
                        }
                        Ok(())
                    })();
                    let _ = reply.send(result);
                }
                Command::PassagePreview {
                    passage_id,
                    option_id,
                    expected_revision,
                    reply,
                } => {
                    let result = (|| {
                        if self.events.position().1 != expected_revision {
                            return Err(EngineError::StaleReview);
                        }
                        let doc = self.document();
                        let active_rules = self.rulebook.rules().ok();
                        let (ranges, _) = crate::captions::planner::passage_preview_ranges(
                            &doc,
                            &passage_id,
                            &option_id,
                            &self.silences,
                            active_rules.as_ref(),
                        )
                        .map_err(|m| EngineError::Caption { message: m.into() })?;
                        Ok(ranges)
                    })();
                    let _ = reply.send(result);
                }
                Command::SetProtectionCleanup {
                    protection_id,
                    allow_cleanup,
                    expected_revision,
                    reply,
                } => {
                    let result = (|| {
                        if self.events.position().1 != expected_revision {
                            return Err(EngineError::StaleReview);
                        }
                        let mut doc = self.document();
                        let rules = self.rulebook.rules().ok();
                        crate::captions::planner::set_protection_cleanup(
                            &mut doc,
                            &protection_id,
                            allow_cleanup,
                            &self.silences,
                            rules.as_ref(),
                        )
                        .map_err(|m| EngineError::Caption { message: m.into() })?;
                        crate::captions::planner::record_demo_cleanup_messages(
                            &mut doc,
                            &protection_id,
                            allow_cleanup,
                        );
                        if doc.conversation != self.conversation || doc.cuts != self.cuts {
                            let mut tx = crate::history::Transaction::between(
                                "Update demo cleanup lock",
                                &self.cuts,
                                &doc.cuts,
                            )
                            .map_err(|_| EngineError::InvalidCut)?;
                            tx.conversation = Some(Box::new((
                                self.conversation.clone(),
                                doc.conversation.clone(),
                            )));
                            let changes = transaction_events(&tx, false);
                            self.cuts = doc.cuts;
                            self.conversation = doc.conversation;
                            self.history.record(tx);
                            self.publish_cut_changes(changes, RevisionKind::UserTransaction);
                        }
                        Ok(())
                    })();
                    let _ = reply.send(result);
                }
                Command::Caption(op, reply) => {
                    if let crate::captions::edit::Operation::Visual { revision, .. } = &op
                        && *revision != self.events.position().1
                    {
                        let _ = reply.send(Err(EngineError::Caption {
                            message: "The edit changed. Review the current captions and try again."
                                .into(),
                        }));
                        continue;
                    }
                    let result = crate::captions::edit::apply(&self.document(), op)
                        .map(|(next, label)| {
                            if self.captions != next {
                                self.history.record(crate::history::Transaction::caption(
                                    label,
                                    self.captions.clone(),
                                    next.clone(),
                                ));
                                self.captions = next;
                                self.publish_cut_changes(vec![], RevisionKind::UserTransaction);
                            }
                        })
                        .map_err(|msg| EngineError::Caption {
                            message: msg.into(),
                        });
                    let _ = reply.send(result);
                }
                Command::ClipVersion(selection, reply) => {
                    let _ = reply
                        .send(self.switch_clip_version(*selection, RevisionKind::UserTransaction));
                }
                Command::Document(reply) => {
                    let _ = reply.send((self.document(), self.events.position().1));
                }
                Command::Relink {
                    expected,
                    replacement,
                    reply,
                } => {
                    let active = self.processing.get(&expected.id).is_some_and(|r| {
                        matches!(
                            r.record.phase,
                            SourceProcessingPhase::Waiting
                                | SourceProcessingPhase::Preparing
                                | SourceProcessingPhase::Transcribing
                                | SourceProcessingPhase::Cancelling
                        )
                    });
                    let result = if active {
                        Err(EngineError::Busy)
                    } else {
                        self.project.relink_source(&expected, *replacement).map_err(|_| EngineError::Relink {
                            message: "The recording changed or is already linked elsewhere. Choose another file.".into()
                        })
                    };
                    if result.is_ok() {
                        self.silences.remove(&expected.id);
                        self.waveforms
                            .write()
                            .expect("waveforms")
                            .remove(&expected.id.as_uuid().to_string());
                        self.publish(
                            vec![EngineEvent::SourcesChanged {
                                sources: self.sources(),
                            }],
                            true,
                        );
                    }
                    let _ = reply.send(result);
                }
                Command::CacheReady {
                    source,
                    peaks,
                    silences,
                    cache_root,
                } => {
                    if let Some(root) = cache_root {
                        self.cache_root = Some(root);
                    }
                    // A relink can finish while an older cache job is still running.
                    if !self.project.sources().contains(source.as_ref()) {
                        continue;
                    }
                    self.silences.insert(source.id, silences.clone());
                    let source_id = source.id.as_uuid().to_string();
                    self.waveforms
                        .write()
                        .expect("waveforms")
                        .insert(source_id.clone(), peaks);
                    let mut events = vec![EngineEvent::WaveformReady { source_id }];
                    if !self.cuts.for_source(source.id).is_empty()
                        && let Ok(rules) = self.rulebook.rules()
                    {
                        let before = self.cut_records();
                        crate::rules::coalesce::absorb_adjacent_silence(
                            source.as_ref(),
                            &mut self.cuts,
                            &self.transcript.words,
                            Some(silences.as_ref()),
                            &rules,
                        );
                        crate::captions::planner::enforce_document_obligations_for_source(
                            &self.conversation,
                            source.as_ref(),
                            &self.transcript.words,
                            Some(silences.as_ref()),
                            &mut self.cuts,
                            &std::collections::HashSet::new(),
                        );
                        let after = self.cut_records();
                        let mut changes: Vec<_> = before
                            .iter()
                            .filter(|old| !after.iter().any(|c| c.id == old.id))
                            .map(|old| CutChange::Removed { id: old.id.clone() })
                            .collect();
                        changes.extend(after.into_iter().filter_map(|cut| {
                            match before.iter().find(|old| old.id == cut.id) {
                                None => Some(CutChange::Added { cut }),
                                Some(old) if old != &cut => Some(CutChange::Updated { cut }),
                                _ => None,
                            }
                        }));
                        if !changes.is_empty() {
                            events.push(EngineEvent::CutsChanged { changes });
                        }
                    }
                    self.publish(events, false);
                }
                Command::Import(job, reply) => {
                    let batch = job.batch.clone();
                    let accepted = imports.try_send(job).map_err(|_| EngineError::Busy);
                    if accepted.is_ok() {
                        self.pending.push(batch.clone());
                        self.publish(vec![EngineEvent::ImportStarted { batch }], false);
                    }
                    let _ = reply.send(accepted);
                }
                Command::Imported(result) => {
                    self.commit_import(result);
                    self.enqueue_new_imports(&processing);
                }
                Command::RetryImport(id, reply) => {
                    let _ = reply.send(self.retry_import(&id, &processing));
                }
                Command::ConfigureImports(settings) => {
                    self.import_queue = Some(settings);
                    self.enqueue_new_imports(&processing);
                }
                Command::Kept(reply) => {
                    let _ = reply.send(
                        crate::cutlist::kept::kept_ranges_for_project(&self.project, &self.cuts)
                            .expect("valid cuts")
                            .into_iter()
                            .map(|r| crate::api::dto::KeptRecord {
                                source_id: r.source_id.as_uuid().to_string(),
                                start_flicks: r.range.start().0,
                                end_flicks: r.range.end().0,
                                instance_id: r.instance_id,
                            })
                            .collect(),
                    );
                }
                Command::Snapshot(reply) => {
                    let (sequence, revision) = self.events.position();
                    let _ = reply.send(EngineSnapshot {
                        identity: self.identity.clone(),
                        project: ProjectRecord::from_project_cuts_and_words(
                            &self.project,
                            &self.cuts,
                            &self.transcript.words,
                        ),
                        sources: self.sources(),
                        pending_imports: self.pending.clone(),
                        recent_imports: self.reports.clone(),
                        processing: self.processing.values().map(|r| r.record.clone()).collect(),
                        waveform_sources: self
                            .waveforms
                            .read()
                            .expect("waveforms")
                            .keys()
                            .cloned()
                            .collect(),
                        cuts: self.cut_records(),
                        kept: self.kept_records(),
                        kept_splits: self.kept_split_records(),
                        excluded_sources: self.excluded_source_ids(),
                        history: self.history_info(),
                        words: self.word_records(),
                        sentences: self
                            .transcript
                            .sentences
                            .iter()
                            .map(SentenceRecord::from)
                            .collect(),
                        sequence,
                        revision,
                    });
                }
                Command::Process {
                    source_id,
                    caches,
                    reply,
                } => {
                    let _ = reply.send(self.start_processing(&source_id, caches, &processing));
                }
                Command::Cancel { source_id } => self.cancel_processing(&source_id),
                Command::Processed {
                    source_id,
                    run_id,
                    update,
                } => {
                    let freed_slot = matches!(update, ProcessingUpdate::Finished { .. });
                    self.commit_processing(source_id, &run_id, update);
                    if freed_slot {
                        self.enqueue_new_imports(&processing);
                    }
                }
                Command::SetTakeIncluded(id, included, reply) => {
                    let result = self
                        .cuts
                        .set_source_included(id, included)
                        .map_err(|_| EngineError::InvalidSource);
                    if matches!(result, Ok(true)) {
                        self.history
                            .record(crate::history::Transaction::take_inclusion(id, included));
                        self.publish_cut_changes(vec![], RevisionKind::UserTransaction);
                    }
                    let _ = reply.send(result.map(|_| ()));
                }
                Command::EditText {
                    expected,
                    replacement,
                    order,
                    reply,
                } => {
                    let change = crate::model::timed_text::TextChange::prepare(
                        &self.project,
                        *expected,
                        *replacement,
                        order,
                    );
                    let result = change
                        .map(|delta| {
                            if delta.before == delta.after {
                                return;
                            }
                            let name = match (&delta.before, &delta.after) {
                                (None, _) => "Add text",
                                (_, None) => "Delete text",
                                _ => "Edit text",
                            };
                            delta.apply(&mut self.project.timed_texts, false);
                            let mut tx = crate::history::Transaction::new(name, vec![])
                                .expect("text edit name");
                            tx.timed_text = Some(Box::new(delta));
                            self.history.record(tx);
                            self.publish_project_edit(RevisionKind::UserTransaction);
                        })
                        .map_err(|e| EngineError::TimedText {
                            message: e.to_string(),
                        });
                    let _ = reply.send(result);
                }
                Command::SetCanvas(canvas, reply) => {
                    let before = self.project.canvas;
                    if before != canvas {
                        self.project.set_canvas(canvas);
                        self.history
                            .record(crate::history::Transaction::project_canvas(before, canvas));
                        self.events
                            .publish(
                                self.events.position().1 + 1,
                                RevisionKind::UserTransaction,
                                vec![EngineEvent::ProjectChanged {
                                    project: ProjectRecord::from_project_cuts_and_words(
                                        &self.project,
                                        &self.cuts,
                                        &self.transcript.words,
                                    ),
                                }],
                                self.history_info(),
                            )
                            .expect("canvas revision");
                    }
                    let _ = reply.send(Ok(()));
                }
                Command::SetAnimation(scope, next, revision, reply) => {
                    let _ = reply.send(self.set_animation(scope, next, revision));
                }
                Command::SetRecordingLayout(id, ranges, layout, revision, reply) => {
                    let result = (|| {
                        if revision != self.events.position().1 {
                            return Err(EngineError::StaleReview);
                        }
                        let duration = self
                            .project
                            .sources()
                            .iter()
                            .find(|s| s.id == id)
                            .ok_or(EngineError::InvalidSource)?
                            .duration
                            .0;
                        let before = self.project.picture_edits(id);
                        let after = before
                            .edited(ranges, layout.map(|x| *x), duration)
                            .map_err(|_| EngineError::InvalidSource)?;
                        if before != after {
                            self.project.replace_picture_edits(after.clone());
                            let mut tx =
                                crate::history::Transaction::new("Change recording layout", vec![])
                                    .expect("static label");
                            tx.picture = Some(Box::new((before, after)));
                            self.history.record(tx);
                            self.publish_project_edit(RevisionKind::UserTransaction);
                        }
                        Ok(())
                    })();
                    let _ = reply.send(result);
                }
                Command::SetSourceFraming(id, framing, reply) => {
                    let result = self
                        .project
                        .set_source_framing(id, framing.clone())
                        .map_err(|_| EngineError::InvalidSource);
                    if let Ok(before) = &result
                        && before != &framing
                    {
                        self.history
                            .record(crate::history::Transaction::source_framing(
                                id,
                                before.clone(),
                                framing,
                            ));
                        self.events
                            .publish(
                                self.events.position().1 + 1,
                                RevisionKind::UserTransaction,
                                vec![EngineEvent::SourcesChanged {
                                    sources: self.sources(),
                                }],
                                self.history_info(),
                            )
                            .expect("framing revision");
                    }
                    let _ = reply.send(result.map(|_| ()));
                }
                Command::ReorderSources(order, reply) => {
                    let result = self
                        .project
                        .reorder_sources(&order)
                        .map_err(|_| EngineError::InvalidSource);
                    if result.is_ok() {
                        self.events
                            .publish(
                                self.events.position().1 + 1,
                                RevisionKind::UserTransaction,
                                vec![
                                    EngineEvent::ProjectChanged {
                                        project: ProjectRecord::from_project_cuts_and_words(
                                            &self.project,
                                            &self.cuts,
                                            &self.transcript.words,
                                        ),
                                    },
                                    EngineEvent::SourcesChanged {
                                        sources: self.sources(),
                                    },
                                    self.kept_event(),
                                ],
                                self.history_info(),
                            )
                            .expect("reorder revision");
                    }
                    let _ = reply.send(result);
                }
                Command::Review {
                    id,
                    status,
                    locked,
                    reply,
                } => {
                    let _ = reply.send(self.review(&id, status, locked));
                }
                Command::ApproveCuts {
                    ids,
                    expected_revision,
                    reply,
                } => {
                    let _ = reply.send(self.approve_cuts(ids, expected_revision));
                }
                Command::SetCutsStatus {
                    ids,
                    status,
                    expected_revision,
                    reply,
                } => {
                    let _ = reply.send(self.set_cuts_status(ids, status, expected_revision));
                }
                Command::ManualRanges {
                    ranges,
                    note,
                    revision,
                    reply,
                } => {
                    let result = self
                        .check_edit_revision(revision)
                        .and_then(|()| self.manual_ranges(ranges, note));
                    let _ = reply.send(result);
                }
                Command::Blade {
                    target,
                    at,
                    revision,
                    reply,
                } => {
                    let result = self
                        .check_edit_revision(revision)
                        .and_then(|()| match target {
                            BladeTarget::Cut(id) => self.split_cut(&id, at),
                            BladeTarget::Kept(source) => {
                                self.split_kept(&source, at).map(|()| vec![])
                            }
                        });
                    let _ = reply.send(result);
                }
                Command::Resize {
                    id,
                    start,
                    end,
                    tolerance,
                    reply,
                } => {
                    let _ = reply.send(self.resize(&id, start, end, tolerance));
                }
                Command::TrimKeptClipEdge {
                    source_id,
                    clip_start,
                    clip_end,
                    trim_start,
                    target,
                    revision,
                    reply,
                } => {
                    let result = self.check_edit_revision(Some(revision)).and_then(|()| {
                        self.trim_kept_clip_edge(
                            &source_id, clip_start, clip_end, trim_start, target,
                        )
                    });
                    let _ = reply.send(result);
                }
                Command::History {
                    redo,
                    revision,
                    reply,
                } => {
                    let result = if revision.is_some_and(|r| r != self.events.position().1) {
                        Err(EngineError::Caption {
                            message: "The edit changed. Review the current captions and try again."
                                .into(),
                        })
                    } else {
                        self.history(redo)
                    };
                    let _ = reply.send(result);
                }
                Command::Shutdown => {
                    for run in self.processing.values() {
                        run.cancel.cancel();
                    }
                    break;
                }
            }
        }
    }
    fn commit_import(&mut self, result: ImportResult) {
        let canvas_before = self.project.canvas;
        let mut report = ImportReport {
            id: result.batch.id.clone(),
            added: 0,
            issues: vec![],
        };
        for (filename, media) in result.results {
            let mut existing_source_id = None;
            let result = media.and_then(|media| {
                if let Some(existing) = self
                    .project
                    .sources()
                    .iter()
                    .find(|s| s.path == media.source.path)
                {
                    existing_source_id = Some(existing.id.as_uuid().to_string());
                    return Err("This video is already in this project.".into());
                }
                SourceRecord::try_from(&media.source)
                    .map_err(|_| "This file couldn't be read.".to_string())?;
                self.cuts
                    .add_source(&media.source)
                    .map_err(|_| "This file could not be added.".to_string())?;
                self.project
                    .add_source(media.source)
                    .map_err(|_| "This file couldn't be added.".to_string())
            });
            match result {
                Ok(()) => report.added += 1,
                Err(message) => report.issues.push(ImportIssue {
                    filename,
                    message,
                    existing_source_id,
                }),
            }
        }
        self.pending.retain(|batch| batch.id != report.id);
        self.reports.push(report.clone());
        if self.reports.len() > 32 {
            self.reports.remove(0);
        }
        let changed = report.added > 0;
        let mut events = vec![];
        if self.project.canvas != canvas_before {
            events.push(EngineEvent::ProjectChanged {
                project: ProjectRecord::from_project_cuts_and_words(
                    &self.project,
                    &self.cuts,
                    &self.transcript.words,
                ),
            });
        }
        if changed {
            events.push(EngineEvent::SourcesChanged {
                sources: self.sources(),
            });
        }
        events.push(self.kept_event());
        events.push(EngineEvent::ImportFinished { report });
        self.publish(events, changed);
    }
}

impl State {
    fn processing_active(&self) -> bool {
        self.processing.values().any(|r| {
            matches!(
                r.record.phase,
                SourceProcessingPhase::Waiting
                    | SourceProcessingPhase::Preparing
                    | SourceProcessingPhase::Transcribing
                    | SourceProcessingPhase::Cancelling
            )
        })
    }
    fn save_rules(
        &mut self,
        book: crate::rulebook::Rulebook,
    ) -> Result<crate::rulebook::Rulebook, EngineError> {
        let book = book.normalized().map_err(rulebook_error)?;
        if book.id != self.rulebook.id {
            return Err(rulebook_error(crate::rulebook::RulebookError::Invalid));
        }
        if self.processing_active() {
            return Err(EngineError::Busy);
        }
        let store = self
            .rulebook_store
            .as_ref()
            .ok_or_else(|| EngineError::Rulebook {
                message: "Rulebook storage is not ready. Reopen Ugli and try again.".into(),
            })?;
        let local_rules_unchanged = book.tightness == self.rulebook.tightness
            && book.pause_threshold_flicks == self.rulebook.pause_threshold_flicks
            && book.filler_words == self.rulebook.filler_words
            && book.keep_words == self.rulebook.keep_words;
        if local_rules_unchanged {
            store.save(&book).map_err(rulebook_error)?;
            let identity_changed = self.project.rulebook_id != book.id;
            self.rulebook = book.clone();
            self.project.rulebook_id = book.id.clone();
            if identity_changed {
                self.publish(vec![], true);
            }
            return Ok(book);
        }
        let rules = book.rules().map_err(rulebook_error)?;
        let proposals = self.rule_proposals(&book)?;
        let (mut candidate, _) = crate::rules::reapply::plan(
            &self.cuts,
            self.project.sources(),
            proposals,
            rules.minimum_cut,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        for source in self.project.sources() {
            crate::rules::coalesce::absorb_adjacent_silence(
                source,
                &mut candidate,
                &self.transcript.words,
                self.silences.get(&source.id).map(Arc::as_ref),
                &rules,
            );
            crate::captions::planner::enforce_document_obligations_for_source(
                &self.conversation,
                source,
                &self.transcript.words,
                self.silences.get(&source.id).map(Arc::as_ref),
                &mut candidate,
                &std::collections::HashSet::new(),
            );
        }
        let transaction =
            crate::history::Transaction::between("Rulebook change", &self.cuts, &candidate)
                .map_err(|_| EngineError::InvalidCut)?;
        // The candidate is complete and valid before touching durable preferences.
        // This small local JSON write is serialized with the cut commit. Media
        // extraction/transcription remain outside the state actor.
        store.save(&book).map_err(rulebook_error)?;
        let identity_changed = self.project.rulebook_id != book.id;
        self.rulebook = book.clone();
        self.project.rulebook_id = book.id.clone();
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        if !changes.is_empty() {
            self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        } else if identity_changed {
            self.publish(vec![], true);
        }
        Ok(book)
    }
    fn rule_proposals(&self, book: &crate::rulebook::Rulebook) -> Result<Vec<Cut>, EngineError> {
        let mut proposals = vec![];
        let rules = book.rules().map_err(rulebook_error)?;
        for source in self.project.sources().iter().filter(|s| s.has_audio) {
            let silence = self.silences.get(&source.id).ok_or_else(|| EngineError::Rulebook { message: "Wait for the recording waveforms to load, or locate missing media, before updating the rulebook.".into() })?;
            proposals.extend(pause_proposals(
                source,
                silence,
                book,
                &self.transcript.words,
            ));
            proposals.extend(crate::rules::fillers_with_audio(
                source,
                &self.transcript.words,
                &rules,
                Some(silence),
            ));
            if self
                .processing
                .get(&source.id)
                .is_some_and(|run| run.record.phase == SourceProcessingPhase::Transcribed)
            {
                proposals.extend(crate::rules::retakes::suggest(
                    source,
                    &self.transcript.words,
                    &self.transcript.sentences,
                    &rules,
                    Some(silence),
                ));
            }
        }
        Ok(proposals)
    }
    fn reset_review(&mut self) -> Result<(), EngineError> {
        let mut changes = Vec::new();
        for source in self.project.sources() {
            let cuts = self.cuts.for_source(source.id);
            let reset_range = |cut: &Cut| {
                if cut.locked {
                    cut.range
                } else {
                    cut.detector_range.unwrap_or(cut.range)
                }
            };
            // Reserve each neighbor's occupied interval. In a shared free gap, allow
            // compatible baselines to expand. For conflicting legacy baselines the
            // existing left edge of the gap is the deterministic dividing point.
            let boundaries: Vec<_> = cuts
                .windows(2)
                .map(|pair| {
                    let (left, right) = (&pair[0], &pair[1]);
                    let left_end = reset_range(left).end();
                    if left_end > reset_range(right).start() {
                        left.range.end()
                    } else {
                        left_end.clamp(left.range.end(), right.range.start())
                    }
                })
                .collect();
            let mut lower = crate::time::Time::ZERO;
            for (cut, upper) in cuts
                .iter()
                .zip(boundaries.into_iter().chain([source.duration]))
            {
                if !cut.locked {
                    let mut after = cut.clone();
                    after.status = CutStatus::Proposed;
                    after.auto_approved = false;
                    if let Some(original) = after.detector_range.take() {
                        after.range = crate::time::TimeRange::new(
                            original.start().max(lower),
                            original.end().min(upper),
                        )
                        .ok()
                        .filter(|range| range.duration().0 >= MIN_EDIT_FLICKS)
                        .unwrap_or(cut.range);
                        after.user_edited = false;
                    }
                    if after != *cut {
                        changes.push(crate::history::CutDelta {
                            before: Some(cut.clone()),
                            after: Some(after),
                        });
                    }
                }
                lower = upper;
            }
        }
        let mut candidate = self.cuts.clone();
        candidate
            .restore_batch(&changes)
            .map_err(|_| EngineError::InvalidCut)?;
        let transaction =
            crate::history::Transaction::between("Reset review", &self.cuts, &candidate)
                .map_err(|_| EngineError::InvalidCut)?;
        let events = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        if !events.is_empty() {
            self.publish_cut_changes(events, RevisionKind::UserTransaction);
        }
        Ok(())
    }
    fn reset_cuts(&mut self) -> Result<(), EngineError> {
        if self.processing_active() || !self.pending.is_empty() {
            return Err(EngineError::Busy);
        }
        if self.project.sources().iter().any(|source| {
            !self
                .processing
                .get(&source.id)
                .is_some_and(|run| run.record.phase == SourceProcessingPhase::Transcribed)
        }) {
            return Err(EngineError::Rulebook {
                message: "Finish transcription for every recording before starting over.".into(),
            });
        }
        let proposals = self.rule_proposals(&self.rulebook)?;
        let mut empty =
            CutList::new(self.project.sources()).map_err(|_| EngineError::InvalidCut)?;
        for id in self.cuts.excluded_sources() {
            empty
                .set_source_included(*id, false)
                .map_err(|_| EngineError::InvalidSource)?;
        }
        let rules = self.rulebook.rules().map_err(rulebook_error)?;
        let (mut candidate, _) = crate::rules::reapply::plan(
            &empty,
            self.project.sources(),
            proposals,
            rules.minimum_cut,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        let mut next_conv = self.conversation.clone();
        if let Some(obj) = next_conv.as_object_mut()
            && (obj.contains_key("passages")
                || obj.contains_key("protections")
                || obj.contains_key("reviews"))
        {
            obj.insert("passages".into(), serde_json::json!({}));
            obj.insert("protections".into(), serde_json::json!([]));
            obj.insert("reviews".into(), serde_json::json!({}));
            obj.insert("conflicts".into(), serde_json::json!([]));
            crate::captions::planner::sync_questions_projection(&mut next_conv);
        }
        for source in self.project.sources() {
            crate::rules::coalesce::absorb_adjacent_silence(
                source,
                &mut candidate,
                &self.transcript.words,
                self.silences.get(&source.id).map(Arc::as_ref),
                &rules,
            );
        }
        let mut transaction = crate::history::Transaction::between(
            "Start over with current rules",
            &self.cuts,
            &candidate,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        if next_conv != self.conversation {
            transaction.conversation =
                Some(Box::new((self.conversation.clone(), next_conv.clone())));
        }
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.conversation = next_conv;
        self.history.record(transaction);
        if !changes.is_empty() {
            self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        }
        Ok(())
    }
    fn excluded_source_ids(&self) -> Vec<String> {
        self.cuts
            .excluded_sources()
            .iter()
            .map(|id| id.as_uuid().to_string())
            .collect()
    }
    fn kept_records(&self) -> Vec<crate::api::dto::KeptRecord> {
        crate::cutlist::kept::kept_ranges_for_project(&self.project, &self.cuts)
            .expect("valid cuts")
            .into_iter()
            .map(|r| crate::api::dto::KeptRecord {
                source_id: r.source_id.as_uuid().to_string(),
                start_flicks: r.range.start().0,
                end_flicks: r.range.end().0,
                instance_id: r.instance_id,
            })
            .collect()
    }
    fn kept_split_records(&self) -> Vec<crate::api::dto::KeptSplitRecord> {
        self.cuts
            .kept_splits()
            .iter()
            .map(|(source, at)| crate::api::dto::KeptSplitRecord {
                source_id: source.as_uuid().to_string(),
                at_flicks: at.0,
            })
            .collect()
    }
    fn kept_event(&self) -> EngineEvent {
        EngineEvent::KeptChanged {
            splits: self.kept_split_records(),
            ranges: self.kept_records(),
            excluded_sources: self.excluded_source_ids(),
        }
    }
    fn cut_records(&self) -> Vec<CutRecord> {
        self.project
            .sources()
            .iter()
            .flat_map(|s| self.cuts.for_source(s.id))
            .map(CutRecord::from)
            .collect()
    }
    fn history_info(&self) -> HistoryInfo {
        HistoryInfo {
            can_undo: self.history.undo_target().is_some(),
            can_redo: self.history.redo_target().is_some(),
            undo_label: self.history.undo_target().map(|e| e.label.clone()),
            redo_label: self.history.redo_target().map(|e| e.label.clone()),
            latest_transaction_id: self.history.undo_target().map(|e| e.id.clone()),
            initial_processing_active: self.processing.values().any(|r| {
                matches!(
                    r.record.phase,
                    SourceProcessingPhase::Waiting
                        | SourceProcessingPhase::Preparing
                        | SourceProcessingPhase::Transcribing
                )
            }),
            ..Default::default()
        }
    }
    fn add_proposals(&mut self, proposals: Vec<Cut>) -> Vec<EngineEvent> {
        let before = self.cut_records();
        let mut touched_sources = std::collections::BTreeSet::new();
        for cut in proposals {
            if cut.reason == crate::model::cut::CutReason::Retake
                && cut.origin == crate::model::cut::CutOrigin::Rule
                && !crate::rules::retakes::kept_take_available(&cut, &self.cuts)
            {
                continue;
            }
            // Retain identities and reserve every undo/redo target against later
            // automatic proposals. Initial processing never clears user history.
            if self
                .cuts
                .for_source(cut.source_id)
                .iter()
                .any(|old| old.reason == cut.reason && old.range == cut.range)
                || self.history.reservations().any(|record| {
                    record.source_id == cut.source_id && record.range.overlaps(cut.range)
                })
            {
                continue;
            }
            let sid = cut.source_id;
            if self.cuts.add(cut).is_ok() {
                touched_sources.insert(sid);
            }
        }
        if !touched_sources.is_empty()
            && let Ok(rules) = self.rulebook.rules()
        {
            for sid in touched_sources {
                if let Some(source) = self.project.sources().iter().find(|s| s.id == sid) {
                    crate::rules::coalesce::absorb_adjacent_silence(
                        source,
                        &mut self.cuts,
                        &self.transcript.words,
                        self.silences.get(&sid).map(Arc::as_ref),
                        &rules,
                    );
                }
            }
        }
        let after = self.cut_records();
        let mut changes: Vec<_> = before
            .iter()
            .filter(|old| !after.iter().any(|c| c.id == old.id))
            .map(|old| CutChange::Removed { id: old.id.clone() })
            .collect();
        changes.extend(after.into_iter().filter_map(|cut| {
            match before.iter().find(|old| old.id == cut.id) {
                None => Some(CutChange::Added { cut }),
                Some(old) if old != &cut => Some(CutChange::Updated { cut }),
                _ => None,
            }
        }));
        if changes.is_empty() {
            vec![]
        } else {
            vec![EngineEvent::CutsChanged { changes }, self.kept_event()]
        }
    }
    fn review(
        &mut self,
        id: &str,
        status: Option<CutStatus>,
        locked: Option<bool>,
    ) -> Result<(), EngineError> {
        if status.is_some() == locked.is_some() {
            return Err(EngineError::InvalidCut);
        }
        let id = CutId::try_from(uuid::Uuid::parse_str(id).map_err(|_| EngineError::InvalidCut)?)
            .map_err(|_| EngineError::InvalidCut)?;
        let before = self.cuts.get(id).cloned().ok_or(EngineError::InvalidCut)?;
        let label = if let Some(status) = status {
            if status == before.status {
                return Ok(());
            }
            self.cuts
                .set_status(id, status)
                .map_err(|_| EngineError::InvalidCut)?;
            match status {
                CutStatus::Approved => "Accept cut",
                CutStatus::Undone => "Restore footage",
                CutStatus::Proposed => "Suggest cut",
            }
        } else {
            let locked = locked.unwrap();
            if locked == before.locked {
                return Ok(());
            }
            self.cuts
                .set_locked(id, locked)
                .map_err(|_| EngineError::InvalidCut)?;
            if locked { "Lock cut" } else { "Unlock cut" }
        };
        let after = self.cuts.get(id).cloned().ok_or(EngineError::InvalidCut)?;
        self.history.record(
            crate::history::Transaction::new(
                label,
                vec![crate::history::CutDelta {
                    before: Some(before),
                    after: Some(after.clone()),
                }],
            )
            .expect("valid review delta"),
        );
        self.publish_review(&after, RevisionKind::UserTransaction);
        Ok(())
    }
    fn approve_cuts(
        &mut self,
        ids: Vec<String>,
        expected_revision: u64,
    ) -> Result<u32, EngineError> {
        if expected_revision != self.events.position().1 {
            return Err(EngineError::StaleReview);
        }
        let ids: std::collections::BTreeSet<_> = ids
            .into_iter()
            .map(|id| {
                CutId::try_from(uuid::Uuid::parse_str(&id).map_err(|_| EngineError::InvalidCut)?)
                    .map_err(|_| EngineError::InvalidCut)
            })
            .collect::<Result<_, _>>()?;
        let mut candidate = self.cuts.clone();
        let mut count = 0;
        for id in ids {
            let cut = candidate.get(id).ok_or(EngineError::InvalidCut)?;
            if cut.status != CutStatus::Proposed || cut.locked || cut.needs_individual_approval() {
                continue;
            }
            candidate
                .set_status(id, CutStatus::Approved)
                .map_err(|_| EngineError::InvalidCut)?;
            count += 1;
        }
        if count == 0 {
            return Ok(0);
        }
        let transaction = crate::history::Transaction::between(
            format!("Accept {count} cuts"),
            &self.cuts,
            &candidate,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        Ok(count)
    }
    fn set_cuts_status(
        &mut self,
        ids: Vec<String>,
        status: CutStatus,
        expected_revision: u64,
    ) -> Result<u32, EngineError> {
        if expected_revision != self.events.position().1 {
            return Err(EngineError::StaleReview);
        }
        let ids: std::collections::BTreeSet<_> = ids
            .into_iter()
            .map(|id| {
                CutId::try_from(uuid::Uuid::parse_str(&id).map_err(|_| EngineError::InvalidCut)?)
                    .map_err(|_| EngineError::InvalidCut)
            })
            .collect::<Result<_, _>>()?;
        let mut candidate = self.cuts.clone();
        let mut count = 0;
        for id in ids {
            let cut = candidate.get(id).ok_or(EngineError::InvalidCut)?;
            if cut.locked
                || cut.status == status
                || (status == CutStatus::Approved && cut.needs_individual_approval())
            {
                continue;
            }
            candidate
                .set_status(id, status)
                .map_err(|_| EngineError::InvalidCut)?;
            count += 1;
        }
        if count == 0 {
            return Ok(0);
        }
        let verb = match status {
            CutStatus::Approved => "Cut",
            CutStatus::Undone => "Keep",
            CutStatus::Proposed => "Reset",
        };
        let transaction = crate::history::Transaction::between(
            format!("{verb} {count} cuts"),
            &self.cuts,
            &candidate,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        Ok(count)
    }
    fn check_edit_revision(&self, revision: Option<u64>) -> Result<(), EngineError> {
        if revision.is_some_and(|r| r != self.events.position().1) {
            return Err(EngineError::StaleReview);
        }
        Ok(())
    }
    fn split_kept(&mut self, source: &str, at: i64) -> Result<(), EngineError> {
        use crate::time::Time;
        let id = parse_source_id(source)?;
        let span = crate::cutlist::kept::kept_ranges(self.project.sources(), &self.cuts)
            .map_err(|_| EngineError::InvalidCut)?
            .into_iter()
            .find(|r| r.source_id == id && r.range.start().0 < at && at < r.range.end().0)
            .ok_or(EngineError::InvalidCut)?;
        let (low, high) = (span.range.start(), span.range.end());
        let markers = self.cuts.kept_splits();
        let left = markers
            .range((id, low)..=(id, Time(at)))
            .next_back()
            .map_or(low, |(_, t)| *t);
        let right = markers
            .range((id, Time(at))..=(id, high))
            .next()
            .map_or(high, |(_, t)| *t);
        if at - left.0 < MIN_EDIT_FLICKS || right.0 - at < MIN_EDIT_FLICKS {
            return Err(EngineError::InvalidCut);
        }
        let tx = crate::history::Transaction::kept_split(id, Time(at));
        tx.apply(&mut self.cuts, false)
            .map_err(|_| EngineError::InvalidCut)?;
        self.history.record(tx);
        self.publish_cut_changes(vec![], RevisionKind::UserTransaction);
        Ok(())
    }
    #[cfg(test)]
    fn add_manual_cut(
        &mut self,
        source_id: &str,
        start: i64,
        end: i64,
        note: Option<String>,
    ) -> Result<CutRecord, EngineError> {
        let r = crate::api::dto::KeptRecord {
            source_id: source_id.to_owned(),
            start_flicks: start,
            end_flicks: end,
            instance_id: None,
        };
        self.manual_ranges(vec![r], note)?
            .pop()
            .ok_or(EngineError::InvalidCut)
    }
    fn manual_ranges(
        &mut self,
        ranges: Vec<crate::api::dto::KeptRecord>,
        note: Option<String>,
    ) -> Result<Vec<CutRecord>, EngineError> {
        if ranges.is_empty() {
            return Err(EngineError::InvalidCut);
        }
        let mut candidate = self.cuts.clone();
        let mut last_end = std::collections::BTreeMap::new();
        let mut created = Vec::with_capacity(ranges.len());
        for r in ranges {
            let source = parse_source_id(&r.source_id)?;
            let duration = candidate
                .source_duration(source)
                .ok_or(EngineError::InvalidSource)?
                .0;
            let start = r.start_flicks.clamp(0, duration);
            let end = r.end_flicks.clamp(0, duration);
            if end - start < MIN_EDIT_FLICKS
                || last_end
                    .insert(source, end)
                    .is_some_and(|prior| prior > start)
            {
                return Err(EngineError::InvalidCut);
            }
            created.push(Self::insert_manual_range(
                &mut candidate,
                source,
                start,
                end,
                note.clone(),
            )?);
        }
        let transaction =
            crate::history::Transaction::between("Manual cut", &self.cuts, &candidate)
                .map_err(|_| EngineError::InvalidCut)?;
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        Ok(created)
    }
    fn insert_manual_range(
        candidate: &mut CutList,
        source_id: SourceId,
        clamped_start: i64,
        clamped_end: i64,
        note: Option<String>,
    ) -> Result<CutRecord, EngineError> {
        use crate::time::{Time, TimeRange};
        let new_range = TimeRange::new(Time(clamped_start), Time(clamped_end))
            .map_err(|_| EngineError::InvalidCut)?;
        let overlapping: Vec<Cut> = candidate
            .for_source(source_id)
            .iter()
            .filter(|c| c.range.overlaps(new_range))
            .cloned()
            .collect();
        if overlapping.iter().any(|c| c.locked) {
            return Err(EngineError::InvalidCut);
        }
        let mut deltas = Vec::new();
        for old in overlapping {
            let has_left = clamped_start - old.range.start().0 >= MIN_EDIT_FLICKS;
            let has_right = old.range.end().0 - clamped_end >= MIN_EDIT_FLICKS;
            let left = has_left.then(|| {
                TimeRange::new(old.range.start(), Time(clamped_start))
                    .expect("nonempty left fragment")
            });
            let right = has_right.then(|| {
                TimeRange::new(Time(clamped_end), old.range.end()).expect("nonempty right fragment")
            });
            let mut pieces = left.into_iter().chain(right);
            deltas.push(crate::history::CutDelta {
                before: Some(old.clone()),
                after: pieces.next().map(|range| old.fragment(range, old.id)),
            });
            for range in pieces {
                deltas.push(crate::history::CutDelta {
                    before: None,
                    after: Some(old.fragment(range, CutId::new())),
                });
            }
        }
        let mut cut = Cut::new(
            source_id,
            new_range,
            crate::model::cut::CutReason::Pause,
            crate::model::cut::CutOrigin::User,
            crate::model::cut::Confidence::Sure,
        );
        cut.status = CutStatus::Approved;
        cut.user_edited = true;
        cut.note = note.or_else(|| Some("Manual cut".into()));
        let record = CutRecord::from(&cut);
        deltas.push(crate::history::CutDelta {
            before: None,
            after: Some(cut),
        });
        candidate
            .restore_batch(&deltas)
            .map_err(|_| EngineError::InvalidCut)?;
        Ok(record)
    }
    fn split_cut(&mut self, id: &str, at: i64) -> Result<Vec<CutRecord>, EngineError> {
        use crate::time::{Time, TimeRange};

        let id = CutId::try_from(uuid::Uuid::parse_str(id).map_err(|_| EngineError::InvalidCut)?)
            .map_err(|_| EngineError::InvalidCut)?;
        let before = self.cuts.get(id).cloned().ok_or(EngineError::InvalidCut)?;
        if before.locked {
            return Err(EngineError::InvalidCut);
        }
        if at <= before.range.start().0
            || at >= before.range.end().0
            || at - before.range.start().0 < MIN_EDIT_FLICKS
            || before.range.end().0 - at < MIN_EDIT_FLICKS
        {
            return Err(EngineError::InvalidCut);
        }
        let left = before.fragment(
            TimeRange::new(before.range.start(), Time(at)).map_err(|_| EngineError::InvalidCut)?,
            before.id,
        );
        let right = before.fragment(
            TimeRange::new(Time(at), before.range.end()).map_err(|_| EngineError::InvalidCut)?,
            CutId::new(),
        );
        let records = vec![CutRecord::from(&left), CutRecord::from(&right)];
        let mut candidate = self.cuts.clone();
        candidate
            .restore_batch(&[
                crate::history::CutDelta {
                    before: Some(before),
                    after: Some(left),
                },
                crate::history::CutDelta {
                    before: None,
                    after: Some(right),
                },
            ])
            .map_err(|_| EngineError::InvalidCut)?;
        let transaction = crate::history::Transaction::between("Split cut", &self.cuts, &candidate)
            .map_err(|_| EngineError::InvalidCut)?;
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        self.publish_cut_changes(changes, RevisionKind::UserTransaction);
        Ok(records)
    }
    fn resize(
        &mut self,
        id: &str,
        start: i64,
        end: i64,
        tolerance: i64,
    ) -> Result<CutRecord, EngineError> {
        use crate::time::Time;
        let id = CutId::try_from(uuid::Uuid::parse_str(id).map_err(|_| EngineError::InvalidCut)?)
            .map_err(|_| EngineError::InvalidCut)?;
        let before = self.cuts.get(id).cloned().ok_or(EngineError::InvalidCut)?;
        let source = self
            .project
            .sources()
            .iter()
            .find(|s| s.id == before.source_id)
            .ok_or(EngineError::InvalidSource)?;
        let anchors = self
            .transcript
            .words
            .iter()
            .filter(|w| w.source_id == source.id)
            .map(|w| w.range)
            .chain(
                self.silences
                    .get(&source.id)
                    .into_iter()
                    .flat_map(|map| map.ranges.iter())
                    .copied(),
            )
            .flat_map(|r| [r.start(), r.end()]);
        let range = crate::cutlist::resize::resolve(
            &self.cuts,
            id,
            source,
            (Time(start), Time(end)),
            Time(tolerance),
            anchors,
        )
        .map_err(|_| EngineError::InvalidCut)?;
        if range == before.range {
            return Ok(CutRecord::from(&before));
        }
        self.cuts
            .set_range(id, range)
            .map_err(|_| EngineError::InvalidCut)?;
        let after = self.cuts.get(id).cloned().ok_or(EngineError::InvalidCut)?;
        self.history.record(
            crate::history::Transaction::new(
                "Resize cut",
                vec![crate::history::CutDelta {
                    before: Some(before),
                    after: Some(after.clone()),
                }],
            )
            .expect("valid resize delta"),
        );
        self.publish_review(&after, RevisionKind::UserTransaction);
        Ok(CutRecord::from(&after))
    }
    fn trim_kept_clip_edge(
        &mut self,
        source_id_str: &str,
        clip_start: i64,
        clip_end: i64,
        trim_start: bool,
        requested_target: i64,
    ) -> Result<crate::api::dto::KeptRecord, EngineError> {
        let (candidate, record) = crate::cutlist::trim::trim(
            &self.project,
            &self.cuts,
            parse_source_id(source_id_str)?,
            (clip_start, clip_end),
            trim_start,
            requested_target,
            crate::model::cut::CutOrigin::User,
        )?;
        let Some(candidate) = candidate else {
            return Ok(record);
        };
        let label = if trim_start {
            "Trim clip start"
        } else {
            "Trim clip end"
        };
        let transaction = crate::history::Transaction::between(label, &self.cuts, &candidate)
            .map_err(|_| EngineError::InvalidCut)?;
        let changes = transaction_events(&transaction, false);
        self.cuts = candidate;
        self.history.record(transaction);
        self.publish_cut_changes(changes, RevisionKind::UserTransaction);

        Ok(record)
    }
    fn publish_project_edit(&mut self, kind: RevisionKind) {
        self.events
            .publish(
                self.events.position().1 + 1,
                kind,
                vec![EngineEvent::ProjectChanged {
                    project: ProjectRecord::from_project_cuts_and_words(
                        &self.project,
                        &self.cuts,
                        &self.transcript.words,
                    ),
                }],
                self.history_info(),
            )
            .expect("project edit revision");
    }

    fn history(&mut self, redo: bool) -> Result<(), EngineError> {
        let edit = self
            .history
            .travel(&mut self.cuts, redo)
            .map_err(|_| EngineError::InvalidCut)?;
        let kind = if redo {
            RevisionKind::Redo
        } else {
            RevisionKind::Undo
        };
        if let Some((id, before, after)) = edit.clip_version {
            return self.switch_clip_version(
                clip_versions::Selection::restore(id, if redo { after } else { before }),
                kind,
            );
        }
        if let Some(delta) = &edit.animation {
            delta.apply(&mut self.project, redo);
            self.publish_animations(kind);
            return Ok(());
        }
        if let Some(change) = edit.picture {
            let (before, after) = *change;
            self.project
                .replace_picture_edits(if redo { after } else { before });
            self.publish_project_edit(kind);
            return Ok(());
        }
        if let Some((before, after)) = edit.canvas {
            self.project.set_canvas(if redo { after } else { before });
            self.events
                .publish(
                    self.events.position().1 + 1,
                    kind,
                    vec![EngineEvent::ProjectChanged {
                        project: ProjectRecord::from_project_cuts_and_words(
                            &self.project,
                            &self.cuts,
                            &self.transcript.words,
                        ),
                    }],
                    self.history_info(),
                )
                .expect("canvas history revision");
            return Ok(());
        }
        if let Some(delta) = &edit.timed_text {
            delta.apply(&mut self.project.timed_texts, !redo);
            self.publish_project_edit(kind);
            return Ok(());
        }
        if let Some((id, before, after)) = &edit.source_framing {
            let target = if redo { after.clone() } else { before.clone() };
            let _ = self.project.set_source_framing(*id, target);
            self.events
                .publish(
                    self.events.position().1 + 1,
                    kind,
                    vec![EngineEvent::SourcesChanged {
                        sources: self.sources(),
                    }],
                    self.history_info(),
                )
                .expect("framing history revision");
            return Ok(());
        }
        if let Some(pair) = &edit.captions {
            let version = self.captions.agent_revision;
            self.captions = if redo { pair.1.clone() } else { pair.0.clone() };
            self.captions.agent_revision = version.max(self.captions.agent_revision);
        }
        if let Some(pair) = &edit.conversation {
            self.conversation = if redo { pair.1.clone() } else { pair.0.clone() };
        }
        let mut project_changed = false;
        let mut sources_changed = false;
        if let Some(pair) = &edit.project_snapshot {
            let saved_usage = self.project.ai_usage.clone();
            let saved_cost = self.project.ai_cost_total_usd;
            let mut target = if redo { pair.1.clone() } else { pair.0.clone() };
            target.ai_usage = saved_usage;
            target.ai_cost_total_usd = saved_cost.max(target.ai_usage.estimated_cost_usd);
            sources_changed = target.sources() != self.project.sources();
            project_changed = target != self.project;
            self.project = target;
        }
        let changes = transaction_events(&edit, !redo);
        if project_changed || sources_changed {
            self.publish_multi_domain(changes, project_changed, sources_changed, kind);
        } else {
            self.publish_cut_changes(changes, kind);
        }
        Ok(())
    }
    fn publish_review(&mut self, cut: &Cut, kind: RevisionKind) {
        self.publish_cut_changes(
            vec![CutChange::Updated {
                cut: CutRecord::from(cut),
            }],
            kind,
        );
    }
    fn word_records(&self) -> Vec<WordRecord> {
        self.transcript
            .words
            .iter()
            .map(|w| {
                let mut record = WordRecord::from(w);
                record.text = crate::captions::edit::corrected(&self.captions, w).into();
                record
            })
            .collect()
    }
    fn publish_multi_domain(
        &mut self,
        changes: Vec<CutChange>,
        project_changed: bool,
        sources_changed: bool,
        kind: RevisionKind,
    ) {
        let mut events = Vec::new();
        if project_changed {
            events.push(EngineEvent::ProjectChanged {
                project: ProjectRecord::from_project_cuts_and_words(
                    &self.project,
                    &self.cuts,
                    &self.transcript.words,
                ),
            });
        }
        if sources_changed {
            events.push(EngineEvent::SourcesChanged {
                sources: self.sources(),
            });
        }
        events.push(EngineEvent::CutsChanged {
            changes: changes.clone(),
        });
        events.push(self.kept_event());
        if changes.is_empty() {
            events.push(EngineEvent::TranscriptChanged {
                words: self.word_records(),
                sentences: self
                    .transcript
                    .sentences
                    .iter()
                    .map(SentenceRecord::from)
                    .collect(),
            });
        }
        self.events
            .publish(
                self.events.position().1 + 1,
                kind,
                events,
                self.history_info(),
            )
            .expect("multi-domain revision");
    }

    fn publish_cut_changes(&mut self, changes: Vec<CutChange>, kind: RevisionKind) {
        let mut events = vec![
            EngineEvent::CutsChanged {
                changes: changes.clone(),
            },
            self.kept_event(),
        ];
        if changes.is_empty() {
            events.push(EngineEvent::TranscriptChanged {
                words: self.word_records(),
                sentences: self
                    .transcript
                    .sentences
                    .iter()
                    .map(SentenceRecord::from)
                    .collect(),
            });
        }
        self.events
            .publish(
                self.events.position().1 + 1,
                kind,
                events,
                self.history_info(),
            )
            .expect("review revision");
    }
}

fn rulebook_error(error: crate::rulebook::RulebookError) -> EngineError {
    EngineError::Rulebook {
        message: error.to_string(),
    }
}
fn pause_proposals(
    source: &crate::model::source::Source,
    silence: &crate::audio::silence::SilenceMap,
    book: &crate::rulebook::Rulebook,
    words: &[crate::model::word::Word],
) -> Vec<Cut> {
    crate::rules::pauses_with_words(
        source,
        silence,
        &book.rules().expect("validated rulebook"),
        words,
    )
}
fn transaction_events(edit: &crate::history::Transaction, reverse: bool) -> Vec<CutChange> {
    edit.changes()
        .iter()
        .map(|c| {
            let delta = if reverse { c.reversed() } else { c.clone() };
            match (delta.before, delta.after) {
                (None, Some(cut)) => CutChange::Added {
                    cut: CutRecord::from(&cut),
                },
                (Some(_), Some(cut)) => CutChange::Updated {
                    cut: CutRecord::from(&cut),
                },
                (Some(cut), None) => CutChange::Removed {
                    id: cut.id.as_uuid().to_string(),
                },
                (None, None) => unreachable!("validated transaction"),
            }
        })
        .collect()
}

#[cfg(test)]
mod review_tests {
    use super::*;
    use crate::{
        model::{
            cut::{Confidence, CutOrigin, CutReason},
            source::{Fingerprint, Source},
        },
        time::{FLICKS_PER_SECOND as FPS, FrameRate, Time, TimeRange},
    };
    struct Sink;
    impl EngineListener for Sink {
        fn on_event(&self, _: crate::events::EngineEventBatch) {}
    }
    #[test]
    fn bulk_accept_is_atomic_scoped_guarded_and_one_undo_step() {
        let project = Project::new("Bulk".into(), "normal".into());
        let identity = EngineIdentity {
            project_id: project.id.as_uuid().to_string(),
            session_id: "bulk".into(),
        };
        let mut state = State::new(project, identity, Arc::new(Sink), Waveforms::default());
        let mut proposals = vec![];
        for order in 0..2 {
            let source = Source {
                id: SourceId::new(),
                order,
                path: format!("/{order}.mov").into(),
                file_fingerprint: Fingerprint {
                    size_bytes: 100,
                    modified_at: chrono::Utc::now(),
                    duration: Time(10 * FPS),
                },
                duration: Time(10 * FPS),
                frame_rate: FrameRate::new(24, 1).unwrap(),
                width: 640,
                height: 360,
                display_width: 640,
                display_height: 360,
                rotation_degrees: 0,
                mirrored: false,
                pixel_aspect_num: 1,
                pixel_aspect_den: 1,
                is_hdr: false,
                orientation_warning: None,
                framing: Default::default(),
                has_audio: true,
                creation_time: None,
                variable_frame_rate: false,
            };
            state.cuts.add_source(&source).unwrap();
            state.project.add_source(source.clone()).unwrap();
            for i in 0..4 {
                proposals.push(Cut::new(
                    source.id,
                    TimeRange::new(Time(i * 2 * FPS), Time((i * 2 + 1) * FPS)).unwrap(),
                    if i == 3 {
                        CutReason::Filler
                    } else {
                        CutReason::Pause
                    },
                    CutOrigin::Rule,
                    Confidence::Unsure,
                ));
            }
        }
        state.add_proposals(proposals.clone());
        state
            .review(&proposals[0].id.as_uuid().to_string(), None, Some(true))
            .unwrap();
        state
            .review(
                &proposals[1].id.as_uuid().to_string(),
                Some(CutStatus::Undone),
                None,
            )
            .unwrap();
        state
            .review(
                &proposals[2].id.as_uuid().to_string(),
                Some(CutStatus::Approved),
                None,
            )
            .unwrap();
        let before = state.cuts.clone();
        let kept = state.kept_records();
        let revision = state.events.position().1;
        let pauses: Vec<_> = proposals
            .iter()
            .filter(|c| c.reason == CutReason::Pause)
            .map(|c| c.id.as_uuid().to_string())
            .collect();
        let mut bad = pauses.clone();
        bad.push(CutId::new().as_uuid().to_string());
        assert_eq!(
            state.approve_cuts(bad, revision),
            Err(EngineError::InvalidCut)
        );
        assert_eq!(state.events.position().1, revision);
        assert_eq!(
            state.approve_cuts(pauses.clone(), revision - 1),
            Err(EngineError::StaleReview)
        );
        assert_eq!(
            state.cuts.all().cloned().collect::<Vec<_>>(),
            before.all().cloned().collect::<Vec<_>>()
        );
        let mut duplicate = pauses.clone();
        duplicate.extend(pauses);
        assert_eq!(state.approve_cuts(duplicate, revision).unwrap(), 3);
        assert_eq!(state.events.position().1, revision + 1);
        assert_ne!(
            state.kept_records(),
            kept,
            "Only explicit approvals remove footage"
        );
        assert_eq!(
            state
                .kept_records()
                .iter()
                .map(|r| r.end_flicks - r.start_flicks)
                .sum::<i64>(),
            16 * FPS
        );
        for c in &proposals[..4] {
            assert_eq!(state.cuts.get(c.id), before.get(c.id));
        }
        assert_eq!(
            state.cuts.get(proposals[7].id).unwrap().status,
            CutStatus::Proposed
        );
        assert_eq!(
            state.history_info().undo_label.as_deref(),
            Some("Accept 3 cuts")
        );
        let trimmed = proposals[4].id;
        let before_trim = state.cuts.get(trimmed).unwrap().range;
        state
            .resize(&trimmed.as_uuid().to_string(), FPS / 5, FPS * 4 / 5, 0)
            .unwrap();
        let reviewed_and_trimmed = state.cuts.clone();
        let disk: CutList =
            serde_json::from_str(&serde_json::to_string(&state.cuts).unwrap()).unwrap();
        assert_eq!(disk.get(trimmed).unwrap().detector_range, Some(before_trim));
        state.reset_review().unwrap();
        assert!(
            state
                .cuts
                .all()
                .all(|cut| cut.status == CutStatus::Proposed)
        );
        assert_eq!(state.cuts.get(trimmed).unwrap().range, before_trim);
        assert_eq!(
            state
                .kept_records()
                .iter()
                .map(|r| r.end_flicks - r.start_flicks)
                .sum::<i64>(),
            20 * FPS
        );
        state.history(false).unwrap();
        assert_eq!(state.cuts, reviewed_and_trimmed);
        state.history(true).unwrap();
        assert!(
            state
                .cuts
                .all()
                .all(|cut| cut.status == CutStatus::Proposed)
        );
        state.history(false).unwrap();
        state.history(false).unwrap(); // Undo the trim; continue the original bulk atomicity checks.
        let after = state.cuts.all().cloned().collect::<Vec<_>>();
        state.history(false).unwrap();
        assert_eq!(
            state.cuts.all().cloned().collect::<Vec<_>>(),
            before.all().cloned().collect::<Vec<_>>()
        );
        let revision = state.events.position().1;
        assert_eq!(state.approve_cuts(vec![], revision).unwrap(), 0);
        assert_eq!(state.events.position().1, revision);
        assert!(state.history_info().can_redo);
        state.history(true).unwrap();
        assert_eq!(state.cuts.all().cloned().collect::<Vec<_>>(), after);
        // Locked/restored/already-approved IDs are skipped even when explicitly supplied.
        assert_eq!(
            state
                .approve_cuts(
                    proposals[..3]
                        .iter()
                        .map(|c| c.id.as_uuid().to_string())
                        .collect(),
                    state.events.position().1
                )
                .unwrap(),
            0
        );
    }
    #[test]
    fn review_is_authoritative_and_survives_progressive_results_undo_and_redo() {
        let project = Project::new("Test".into(), "normal".into());
        let identity = EngineIdentity {
            project_id: project.id.as_uuid().to_string(),
            session_id: "test".into(),
        };
        let mut state = State::new(project, identity, Arc::new(Sink), Waveforms::default());
        let source = Source {
            id: SourceId::new(),
            order: 0,
            path: std::env::temp_dir().join("test.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 100,
                modified_at: chrono::Utc::now(),
                duration: Time(10 * FPS),
            },
            duration: Time(10 * FPS),
            frame_rate: FrameRate::new(24, 1).unwrap(),
            width: 640,
            height: 360,
            display_width: 640,
            display_height: 360,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        };
        state.cuts.add_source(&source).unwrap();
        state.project.add_source(source.clone()).unwrap();
        let proposal = Cut::new(
            source.id,
            TimeRange::new(Time(FPS), Time(3 * FPS)).unwrap(),
            CutReason::Pause,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        let id = proposal.id;
        state.add_proposals(vec![proposal.clone()]);
        state
            .review(&id.as_uuid().to_string(), Some(CutStatus::Undone), None)
            .unwrap();
        let mut retry = proposal.clone();
        retry.id = CutId::new();
        retry.range = TimeRange::new(Time(FPS), Time(4 * FPS)).unwrap();
        state.add_proposals(vec![retry.clone()]);
        assert_eq!(state.cuts.get(id).unwrap().status, CutStatus::Undone);
        state.history(false).unwrap();
        assert_eq!(state.cuts.get(id).unwrap().status, CutStatus::Proposed);
        assert!(state.history_info().can_redo);
        state.add_proposals(vec![retry]);
        assert_eq!(state.cuts.get(id).unwrap().range, proposal.range);
        assert!(state.history_info().can_redo);
        state.history(true).unwrap();
        assert_eq!(state.cuts.get(id).unwrap().status, CutStatus::Undone);
        assert!(!state.history_info().can_redo);
        state
            .review(&id.as_uuid().to_string(), None, Some(true))
            .unwrap();
        assert_eq!(
            state.review(&id.as_uuid().to_string(), Some(CutStatus::Approved), None),
            Err(EngineError::InvalidCut)
        );
        state.history(false).unwrap();
        assert!(!state.cuts.get(id).unwrap().locked);
        assert_eq!(state.cuts.for_source(source.id).len(), 1);
        let before_resize = state.cuts.get(id).unwrap().clone();
        let revision = state.events.position().1;
        let resized = state
            .resize(&id.as_uuid().to_string(), FPS, 5 * FPS, 0)
            .unwrap();
        assert_eq!(resized.end_flicks, 5 * FPS);
        assert!(resized.user_edited);
        assert_eq!(
            state.history_info().undo_label.as_deref(),
            Some("Resize cut")
        );
        assert_eq!(state.events.position().1, revision + 1);
        state.history(false).unwrap();
        assert_eq!(state.cuts.get(id).unwrap(), &before_resize);
        let mut intrusion = proposal.clone();
        intrusion.id = CutId::new();
        intrusion.range = TimeRange::new(Time(4 * FPS), Time(6 * FPS)).unwrap();
        state.add_proposals(vec![intrusion]);
        assert_eq!(
            state.cuts.for_source(source.id).len(),
            1,
            "Redo expansion is reserved against new analysis"
        );
        state.history(true).unwrap();
        assert_eq!(state.cuts.get(id).unwrap().range.end(), Time(5 * FPS));
        assert!(state.cuts.get(id).unwrap().user_edited);
        let revision = state.events.position().1;
        let history_len = state.history.undo_len();
        state
            .resize(&id.as_uuid().to_string(), FPS, 5 * FPS, 0)
            .unwrap();
        assert_eq!(
            state.events.position().1,
            revision,
            "No-op resize creates no revision"
        );
        assert_eq!(state.history.undo_len(), history_len);
        let before_invalid = state.cuts.clone();
        assert_eq!(
            state.resize(&id.as_uuid().to_string(), 5 * FPS, FPS, 0),
            Err(EngineError::InvalidCut)
        );
        assert_eq!(state.cuts, before_invalid);
        assert_eq!(state.events.position().1, revision);
        state.silences.insert(
            source.id,
            Arc::new(crate::audio::silence::SilenceMap {
                duration: source.duration,
                loudness_dbfs: vec![],
                vad_speech_prob: Vec::new(),
                speech_level_dbfs: 0.0,
                ranges: vec![TimeRange::new(Time(2 * FPS), Time(4 * FPS)).unwrap()],
            }),
        );
        let snapped = state
            .resize(
                &id.as_uuid().to_string(),
                2 * FPS + FPS / 100,
                4 * FPS - FPS / 100,
                FPS / 50,
            )
            .unwrap();
        assert_eq!(
            (snapped.start_flicks, snapped.end_flicks),
            (2 * FPS, 4 * FPS)
        );
        // The same state actor can undo a multi-cut action atomically without
        // replacing unrelated results arriving after the action was committed.
        let second = Cut::new(
            source.id,
            TimeRange::new(Time(6 * FPS), Time(7 * FPS)).unwrap(),
            CutReason::Filler,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        state.add_proposals(vec![second.clone()]);
        let before_group = state.cuts.clone();
        state.cuts.set_status(id, CutStatus::Approved).unwrap();
        state
            .cuts
            .set_status(second.id, CutStatus::Approved)
            .unwrap();
        let transaction =
            crate::history::Transaction::between("Accept all pauses", &before_group, &state.cuts)
                .unwrap();
        assert_eq!(transaction.changes().len(), 2);
        state.history.record(transaction);
        let later = Cut::new(
            source.id,
            TimeRange::new(Time(8 * FPS), Time(9 * FPS)).unwrap(),
            CutReason::Filler,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        state.add_proposals(vec![later.clone()]);
        let revision = state.events.position().1;
        state.history(false).unwrap();
        assert_eq!(state.events.position().1, revision + 1);
        assert_eq!(state.cuts.get(id), before_group.get(id));
        assert_eq!(state.cuts.get(second.id), before_group.get(second.id));
        assert_eq!(state.cuts.get(later.id), Some(&later));
        assert_eq!(
            state.history_info().redo_label.as_deref(),
            Some("Accept all pauses")
        );
        state.history(true).unwrap();
        assert_eq!(state.cuts.get(id).unwrap().status, CutStatus::Approved);
        assert_eq!(
            state.cuts.get(second.id).unwrap().status,
            CutStatus::Approved
        );
        assert_eq!(state.cuts.get(later.id), Some(&later));
    }

    pub(super) fn editor_fixture() -> (State, Source) {
        let project = Project::new("Test".into(), "normal".into());
        let identity = EngineIdentity {
            project_id: project.id.as_uuid().to_string(),
            session_id: "test".into(),
        };
        let mut state = State::new(project, identity, Arc::new(Sink), Waveforms::default());
        let source = Source {
            id: SourceId::new(),
            order: 0,
            path: std::env::temp_dir().join("test.mov"),
            file_fingerprint: Fingerprint {
                size_bytes: 100,
                modified_at: chrono::Utc::now(),
                duration: Time(12 * FPS),
            },
            duration: Time(12 * FPS),
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        };
        state.cuts.add_source(&source).unwrap();
        state.project.add_source(source.clone()).unwrap();

        (state, source)
    }

    #[test]
    fn ranges_preserve_splices_and_roll_back_on_a_later_lock() {
        use crate::api::dto::KeptRecord;
        let (mut state, first) = editor_fixture();
        let mut second = first.clone();
        second.id = SourceId::new();
        second.order = 1;
        second.path = std::env::temp_dir().join("take2.mov");
        state.cuts.add_source(&second).unwrap();
        state.project.add_source(second.clone()).unwrap();
        let span = |s: &Source, a, b| KeptRecord {
            source_id: s.id.as_uuid().to_string(),
            start_flicks: a * FPS,
            end_flicks: b * FPS,
            instance_id: None,
        };
        let gap = state
            .manual_ranges(vec![span(&first, 2, 4)], None)
            .unwrap()
            .remove(0);
        let base = state.cut_records();
        let saved = state
            .manual_ranges(
                vec![span(&first, 1, 2), span(&first, 4, 5), span(&second, 0, 1)],
                None,
            )
            .unwrap();
        assert_eq!(saved.len(), 3);
        assert!(state.cut_records().contains(&gap));
        let edited = state.cut_records();
        state.history(false).unwrap();
        assert_eq!(state.cut_records(), base);
        state.history(true).unwrap();
        assert_eq!(state.cut_records(), edited);
        state.review(&saved[2].id, None, Some(true)).unwrap();
        let before = state.cuts.clone();
        let rev = state.events.position().1;
        assert!(
            state
                .manual_ranges(vec![span(&first, 8, 9), span(&second, 0, 1)], None)
                .is_err()
        );
        assert_eq!(state.cuts, before);
        assert_eq!(state.events.position().1, rev);
        assert!(matches!(
            state.check_edit_revision(Some(rev - 1)),
            Err(EngineError::StaleReview)
        ));
    }

    #[test]
    fn kept_blade_is_independent_from_suggestions_and_survives_serialization() {
        let (mut state, src) = editor_fixture();
        let source = src.id.as_uuid().to_string();
        let cut = state.add_manual_cut(&source, FPS, 4 * FPS, None).unwrap();
        state
            .review(&cut.id, Some(CutStatus::Undone), None)
            .unwrap();
        let before = state.cut_records();
        let kept = state.kept_records();
        state.split_kept(&source, 2 * FPS).unwrap();
        assert_eq!(state.cut_records(), before);
        assert_eq!(state.kept_records(), kept);
        assert!(state.split_kept(&source, 2 * FPS + 1).is_err());
        let after = state.cuts.clone();
        state.history(false).unwrap();
        assert!(state.cuts.kept_splits().is_empty());
        assert_eq!(state.cut_records(), before);
        state.history(true).unwrap();
        assert_eq!(state.cuts, after);
        let bytes = serde_json::to_vec(&state.cuts).unwrap();
        assert_eq!(serde_json::from_slice::<CutList>(&bytes).unwrap(), after);
        state.cuts.set_source_included(src.id, false).unwrap();
        assert!(state.kept_records().is_empty());
        assert!(state.split_kept(&source, 5 * FPS).is_err());
        state.cuts.set_source_included(src.id, true).unwrap();
        assert_eq!(state.cuts, after);
    }

    #[test]
    fn reset_respects_fragments_locks_and_individual_ai_decisions() {
        use crate::model::cut::{Confidence, CutOrigin, CutReason};
        let (mut state, src) = editor_fixture();
        let make = |a, b, origin| {
            Cut::new(
                src.id,
                TimeRange::new(Time(a * FPS), Time(b * FPS)).unwrap(),
                CutReason::Retake,
                origin,
                Confidence::Unsure,
            )
        };
        let original = make(1, 6, CutOrigin::Rule);
        let ai = make(7, 8, CutOrigin::Ai);
        state
            .cuts
            .restore_batch(
                &[original.clone(), ai.clone()].map(|cut| crate::history::CutDelta {
                    before: None,
                    after: Some(cut),
                }),
            )
            .unwrap();
        let id = original.id.as_uuid().to_string();
        let aid = ai.id.as_uuid().to_string();
        state.resize(&id, 2 * FPS, 5 * FPS, 0).unwrap();
        state.split_cut(&id, 3 * FPS).unwrap();
        state.reset_review().unwrap();
        let records = state.cuts.for_source(src.id);
        assert_eq!(
            records[0].range,
            TimeRange::new(Time(FPS), Time(3 * FPS)).unwrap()
        );
        assert_eq!(
            records[1].range,
            TimeRange::new(Time(3 * FPS), Time(6 * FPS)).unwrap()
        );
        state.history(false).unwrap();
        state.history(false).unwrap();
        state
            .add_manual_cut(&src.id.as_uuid().to_string(), 3 * FPS, 4 * FPS, None)
            .unwrap();
        state.reset_review().unwrap();
        state.cuts.validate().unwrap();
        state.review(&id, Some(CutStatus::Approved), None).unwrap();
        state.review(&id, None, Some(true)).unwrap();
        let protected = state.cuts.get(original.id).unwrap().clone();
        state.reset_review().unwrap();
        assert_eq!(state.cuts.get(original.id), Some(&protected));
        let revision = state.events.position().1;
        assert_eq!(
            state
                .set_cuts_status(vec![aid.clone()], CutStatus::Approved, revision)
                .unwrap(),
            0
        );
        state.review(&aid, Some(CutStatus::Approved), None).unwrap();
        assert_eq!(state.cuts.get(ai.id).unwrap().status, CutStatus::Approved);
    }

    #[test]
    fn legacy_reset_keeps_a_valid_fragment_when_its_detector_remainder_is_too_short() {
        use crate::model::cut::{Confidence, CutOrigin, CutReason};
        let (mut state, source) = editor_fixture();
        let mut clipped = Cut::new(
            source.id,
            TimeRange::new(Time(FPS), Time(2 * FPS)).unwrap(),
            CutReason::Pause,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        let mut neighbor = clipped.clone();
        neighbor.id = CutId::new();
        neighbor.range = TimeRange::new(Time(2 * FPS), Time(3 * FPS)).unwrap();
        neighbor.locked = true;
        clipped.detector_range =
            Some(TimeRange::new(Time(2 * FPS - FPS / 50), Time(3 * FPS)).unwrap());
        state
            .cuts
            .restore_batch(
                &[clipped.clone(), neighbor].map(|c| crate::history::CutDelta {
                    before: None,
                    after: Some(c),
                }),
            )
            .unwrap();
        state.reset_review().unwrap();
        assert_eq!(state.cuts.get(clipped.id).unwrap().range, clipped.range);
    }

    #[test]
    fn manual_cut_split_and_batch_status_are_atomic_and_undoable() {
        use crate::model::cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus};
        use crate::time::{Time, TimeRange};

        const FPS: i64 = 705_600_000;
        let (mut state, source) = editor_fixture();

        // 1. Add manual cut on empty footage -> immediately Approved with CutOrigin::User
        let manual = state
            .add_manual_cut(
                &source.id.as_uuid().to_string(),
                2 * FPS,
                5 * FPS,
                Some("Manual trim".into()),
            )
            .unwrap();
        assert_eq!(manual.origin, CutOrigin::User);
        assert_eq!(manual.status, CutStatus::Approved);
        assert_eq!(manual.start_flicks, 2 * FPS);
        assert_eq!(manual.end_flicks, 5 * FPS);

        // 2. Split that cut at 3.5s -> two independent cuts, undoable in one step
        let halves = state.split_cut(&manual.id, 3 * FPS + FPS / 2).unwrap();
        assert_eq!(halves.len(), 2);
        assert_eq!(halves[0].end_flicks, 3 * FPS + FPS / 2);
        assert_eq!(halves[1].start_flicks, 3 * FPS + FPS / 2);
        assert_eq!(state.cuts.for_source(source.id).len(), 2);

        // Undo restores the unsplit cut
        state.history(false).unwrap();
        assert_eq!(state.cuts.for_source(source.id).len(), 1);

        // Redo brings back both halves
        state.history(true).unwrap();
        assert_eq!(state.cuts.for_source(source.id).len(), 2);

        // 3. Batch toggle both halves to Undone (Kept), then back to Approved
        let rev = state.events.position().1;
        let ids: Vec<String> = halves.iter().map(|c| c.id.clone()).collect();
        // Stale revision rejected
        assert!(matches!(
            state.set_cuts_status(ids.clone(), CutStatus::Undone, rev + 99),
            Err(EngineError::StaleReview)
        ));
        let changed = state
            .set_cuts_status(ids.clone(), CutStatus::Undone, rev)
            .unwrap();
        assert_eq!(changed, 2);
        assert!(
            state
                .cuts
                .for_source(source.id)
                .iter()
                .all(|c| c.status == CutStatus::Undone)
        );

        // 4. Overlapping manual cut trims unlocked existing cuts, rejects locked ones
        let locked_cut = Cut::new(
            source.id,
            TimeRange::new(Time(8 * FPS), Time(10 * FPS)).unwrap(),
            CutReason::Retake,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        let locked_id = locked_cut.id;
        state.cuts.add(locked_cut).unwrap();
        state.cuts.set_locked(locked_id, true).unwrap();
        assert!(matches!(
            state.add_manual_cut(&source.id.as_uuid().to_string(), 7 * FPS, 9 * FPS, None),
            Err(EngineError::InvalidCut)
        ));
        // Trimming over the unlocked halves at 3.0..4.0 succeeds cleanly
        let trimmed = state
            .add_manual_cut(&source.id.as_uuid().to_string(), 3 * FPS, 4 * FPS, None)
            .unwrap();
        assert_eq!(trimmed.start_flicks, 3 * FPS);
        assert_eq!(trimmed.end_flicks, 4 * FPS);
        // No overlapping ranges remain
        assert!(state.cuts.validate().is_ok());
    }

    #[test]
    fn trim_kept_clip_edge_enforces_bounds_min_duration_restore_and_undo() {
        use crate::model::cut::{Confidence, Cut, CutOrigin, CutReason, CutStatus};
        use crate::time::{Time, TimeRange};

        const FPS: i64 = 705_600_000;
        let (mut state, source) = editor_fixture();
        let sid = source.id.as_uuid().to_string();

        // Add an approved rule pause cut 2s..4s so we have two kept clips: [0..2s] and [4..12s].
        let mut pause = Cut::new(
            source.id,
            TimeRange::new(Time(2 * FPS), Time(4 * FPS)).unwrap(),
            CutReason::Pause,
            CutOrigin::Rule,
            Confidence::Sure,
        );
        pause.activate_default();
        let pause_id = pause.id;
        state.cuts.add(pause).unwrap();

        // 1. Left-edge inward trim on Clip 2 (4..12s -> 5..12s)
        let r1 = state
            .trim_kept_clip_edge(&sid, 4 * FPS, 12 * FPS, true, 5 * FPS)
            .unwrap();
        assert_eq!((r1.start_flicks, r1.end_flicks), (5 * FPS, 12 * FPS));
        assert_eq!(
            state.history_info().undo_label.as_deref(),
            Some("Trim clip start")
        );

        // 2. Repeated inward trim extends the adjacent User trim cut seamlessly (5..12s -> 6..12s)
        let r2 = state
            .trim_kept_clip_edge(&sid, 5 * FPS, 12 * FPS, true, 6 * FPS)
            .unwrap();
        assert_eq!((r2.start_flicks, r2.end_flicks), (6 * FPS, 12 * FPS));
        assert_eq!(
            state
                .cuts
                .for_source(source.id)
                .iter()
                .filter(|c| c.origin == CutOrigin::User)
                .count(),
            1
        );

        // 3. Minimum duration constraint: trying to drag left edge past 11.9s (12s - 0.1s) clamps to 11.9s
        let r3 = state
            .trim_kept_clip_edge(&sid, 6 * FPS, 12 * FPS, true, 12 * FPS)
            .unwrap();
        assert_eq!(r3.start_flicks, 12 * FPS - FPS / 10);
        assert_eq!(r3.end_flicks - r3.start_flicks, FPS / 10);

        // Undo back to [6..12s]
        state.history(false).unwrap();

        // 4. Outward left-edge drag past prev clip (requesting 0s) clamps at prev_clip_end = 2s,
        // removes the User cut [4..6s], and marks the Rule pause [2..4s] Undone (recoverable).
        let r4 = state
            .trim_kept_clip_edge(&sid, 6 * FPS, 12 * FPS, true, 0)
            .unwrap();
        assert_eq!((r4.start_flicks, r4.end_flicks), (2 * FPS, 12 * FPS));
        assert_eq!(state.cuts.get(pause_id).unwrap().status, CutStatus::Undone);
        assert!(
            state
                .cuts
                .for_source(source.id)
                .iter()
                .all(|c| c.origin != CutOrigin::User)
        );

        // Undo restores [6..12s] and the approved Rule pause + User trim cleanly in one step!
        state.history(false).unwrap();
        assert_eq!(
            state.cuts.get(pause_id).unwrap().status,
            CutStatus::Approved
        );
        assert!(state.cuts.validate().is_ok());

        // 5. Right-edge inward trim on Clip 1 (0..2s -> 0..1.5s) & outward clamp at next clip (6s)
        let r5 = state
            .trim_kept_clip_edge(&sid, 0, 2 * FPS, false, FPS + FPS / 2)
            .unwrap();
        assert_eq!((r5.start_flicks, r5.end_flicks), (0, FPS + FPS / 2));

        // 6. Split [0..1.5s] at 0.75s -> Clip A [0..0.75s], Clip B [0.75..1.5s]:
        //    Clip A right edge cannot extend past 0.75s (next clip), Clip B left edge cannot extend past 0.75s!
        state.split_kept(&sid, FPS * 3 / 4).unwrap();
        let r6 = state
            .trim_kept_clip_edge(&sid, 0, FPS * 3 / 4, false, 2 * FPS)
            .unwrap();
        assert_eq!((r6.start_flicks, r6.end_flicks), (0, FPS * 3 / 4));
        let r7 = state
            .trim_kept_clip_edge(&sid, FPS * 3 / 4, FPS + FPS / 2, true, 0)
            .unwrap();
        assert_eq!(
            (r7.start_flicks, r7.end_flicks),
            (FPS * 3 / 4, FPS + FPS / 2)
        );

        // 7. Right-edge trim past source duration clamps to source.duration (12s)
        let r8 = state
            .trim_kept_clip_edge(&sid, 6 * FPS, 12 * FPS, false, 15 * FPS)
            .unwrap();
        assert_eq!((r8.start_flicks, r8.end_flicks), (6 * FPS, 12 * FPS));
        assert!(state.cuts.validate().is_ok());

        // 8. Locked approved cut blocks outward trim past the locked boundary
        state.cuts.set_locked(pause_id, true).unwrap();
        let r9 = state
            .trim_kept_clip_edge(&sid, 6 * FPS, 12 * FPS, true, 0)
            .unwrap();
        assert_eq!((r9.start_flicks, r9.end_flicks), (4 * FPS, 12 * FPS));
        assert_eq!(
            state.cuts.get(pause_id).unwrap().status,
            CutStatus::Approved
        );
        assert!(state.cuts.validate().is_ok());
    }
}
