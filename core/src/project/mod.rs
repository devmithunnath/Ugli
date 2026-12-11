//! Versioned, crash-consistent project packages. Media and undo are never stored.
//! Immutable generations plus one atomic CURRENT rename commit every component
//! together, without platform-specific unsafe directory exchange operations.
pub mod catalog;
pub mod relink;

use crate::{
    cutlist::CutList,
    model::{
        SourceId,
        piece::{Piece, PieceAddress},
        project::Project,
        word::{Sentence, Word},
    },
    transcribe::WordTiming,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const VERSION: u32 = 1;
// A v1 reader opens a generation carrying authored text read-only.
const TIMED_TEXT_PROJECT_VERSION: u32 = 3;
const CAPTION_VISUALS_VERSION: u32 = 2;
const TRANSCRIPT_VERSIONS_VERSION: u32 = 2;
const FREEFORM_CROP_VERSION: u32 = 5;
const CLIP_ANIMATIONS_VERSION: u32 = 4;
const RECORDING_LAYOUT_VERSION: u32 = 2;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const NTFS_IO_RETRY_ATTEMPTS: usize = 5;
const NTFS_IO_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(5);

/// Classifies transient Windows NTFS sharing/rename/lock conflicts (`ERROR_ACCESS_DENIED = 5`,
/// `ERROR_SHARING_VIOLATION = 32`, `ERROR_LOCK_VIOLATION = 33`) that occur when a lock-free
/// reader inspects `CURRENT` while a writer atomically swaps `.CURRENT-<uuid>.tmp -> CURRENT`.
pub fn is_transient_ntfs_conflict(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

fn rename_with_ntfs_retry(from: &Path, to: &Path) -> Result<(), ProjectError> {
    for attempt in 0..NTFS_IO_RETRY_ATTEMPTS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS && is_transient_ntfs_conflict(&err) =>
            {
                std::thread::sleep(NTFS_IO_RETRY_BACKOFF);
            }
            Err(_) => return Err(ProjectError::Write),
        }
    }
    Err(ProjectError::Write)
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("The project location is unavailable or isn't an Ugli package.")]
    Location,
    #[error("This project is read-only. Its original package has not been changed.")]
    ReadOnly,
    #[error("The project component {0} could not be read. The original is preserved.")]
    Component(String),
    #[error("Invalid project state: {0}")]
    Validation(String),
    #[error("Another editor changed this project. Reload it or save a copy.")]
    ExternalEdit,
    #[error("The project could not be saved. Your current edit is still open.")]
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PieceWords {
    pub address: PieceAddress,
    pub words: Vec<WordTiming>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub source_id: SourceId,
    pub complete: bool,
    pub ready_through_flicks: i64,
    pub pieces: Vec<Piece>,
    pub results: Vec<PieceWords>,
}
#[derive(Clone, Debug)]
pub struct Document {
    pub project: Project,
    pub words: Vec<Word>,
    pub versions: crate::transcribe::versions::Versions,
    pub sentences: Vec<Sentence>,
    pub cuts: CutList,
    pub checkpoints: Vec<Checkpoint>,
    /// Reserved persisted local conversation. No provider keys or undo history.
    pub conversation: Value,
    pub captions: crate::captions::Captions,
}
impl Document {
    pub fn empty(project: Project) -> Self {
        Self {
            cuts: CutList::new(project.sources()).expect("valid project"),
            project,
            words: vec![],
            versions: Default::default(),
            sentences: vec![],
            checkpoints: vec![],
            captions: Default::default(),
            conversation: json!({"messages": []}),
        }
    }
    pub fn validate(&self) -> Result<(), ProjectError> {
        let invalid = |part: &str| ProjectError::Component(part.into());
        if !self.captions.visuals.valid() {
            return Err(invalid("captions.json"));
        }
        self.project
            .validate()
            .map_err(|e| ProjectError::Validation(e.to_string()))?;
        self.cuts
            .validate_sources(self.project.sources())
            .map_err(|e| ProjectError::Validation(format!("cuts.json: {e}")))?;
        let sources: BTreeMap<_, _> = self.project.sources().iter().map(|s| (s.id, s)).collect();
        for (id, history) in &self.versions {
            let source = sources.get(id).ok_or_else(|| invalid("transcript.json"))?;
            let mut names = BTreeSet::from([history.active.id.as_str()]);
            for version in &history.previous {
                if !names.insert(&version.name.id)
                    || version.words.iter().any(|w| {
                        w.source_id != *id
                            || w.range.end() > source.duration
                            || w.text.trim().is_empty()
                    })
                    || version
                        .words
                        .windows(2)
                        .any(|w| w[0].range.end() > w[1].range.start())
                {
                    return Err(invalid("transcript.json"));
                }
            }
        }
        let mut last = None;
        for word in &self.words {
            let s = sources
                .get(&word.source_id)
                .ok_or_else(|| invalid("transcript.json"))?;
            let order = (s.order, word.range.start());
            if word.range.end() > s.duration
                || word.piece.source_order != s.order
                || last.is_some_and(|(o, end)| {
                    o > s.order || (o == s.order && end > word.range.start())
                })
            {
                return Err(invalid("transcript.json"));
            }
            last = Some((order.0, word.range.end()));
        }
        let mut word_cursor = 0;
        for (index, sentence) in self.sentences.iter().enumerate() {
            let checked = Sentence::from_words(
                (index + 1) as u32,
                &self.words,
                sentence.word_start,
                sentence.word_end,
            )
            .map_err(|_| invalid("transcript.json"))?;
            if &checked != sentence || sentence.word_start != word_cursor {
                return Err(invalid("transcript.json"));
            }
            word_cursor = sentence.word_end;
        }
        if word_cursor != self.words.len() {
            return Err(invalid("transcript.json"));
        }
        let mut seen = BTreeSet::new();
        for run in &self.checkpoints {
            let s = sources
                .get(&run.source_id)
                .ok_or_else(|| invalid("project.json"))?;
            if !seen.insert(run.source_id)
                || run.ready_through_flicks < 0
                || run.ready_through_flicks > s.duration.0
            {
                return Err(invalid("project.json"));
            }
            let mut addresses = BTreeSet::new();
            for piece in &run.pieces {
                if piece.source_id != s.id
                    || piece.address.source_order != s.order
                    || piece.padded.end() > s.duration
                    || !addresses.insert(piece.address)
                {
                    return Err(invalid("project.json"));
                }
            }
            let mut results = BTreeSet::new();
            for result in &run.results {
                if !addresses.contains(&result.address) || !results.insert(result.address) {
                    return Err(invalid("project.json"));
                }
                let piece = run
                    .pieces
                    .iter()
                    .find(|p| p.address == result.address)
                    .expect("checked piece");
                for word in &result.words {
                    if word.start_flicks < piece.padded.start().0
                        || word.end_flicks <= word.start_flicks
                        || word.end_flicks > piece.padded.end().0
                    {
                        return Err(invalid("project.json"));
                    }
                }
            }
            if run.complete && results != addresses {
                return Err(invalid("project.json"));
            }
        }
        if !self.conversation.is_object() {
            return Err(invalid("conversation.json"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct Loaded {
    pub document: Document,
    pub read_only: bool,
    pub warning: Option<String>,
    pub preserved: Option<PathBuf>,
}
#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    format_version: u32,
    data: T,
}
#[derive(Serialize, Deserialize)]
struct ProjectData {
    project: Project,
    checkpoints: Vec<Checkpoint>,
}
#[derive(Serialize, Deserialize)]
struct TranscriptData {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    versions: crate::transcribe::versions::Versions,
    words: Vec<Word>,
    sentences: Vec<Sentence>,
}
pub(crate) fn transcript_fits(
    transcript: &crate::transcribe::sentences::Transcript,
    versions: &crate::transcribe::versions::Versions,
) -> bool {
    let data = TranscriptData {
        words: transcript.words.clone(),
        sentences: transcript.sentences.clone(),
        versions: versions.clone(),
    };
    serde_json::to_vec(&Envelope {
        format_version: VERSION,
        data,
    })
    .is_ok_and(|v| (v.len() as u64) < MAX_FILE)
}
#[derive(Serialize, Deserialize)]
struct Pointer {
    format_version: u32,
    generation: String,
    previous: Option<String>,
}

fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}
fn checked_id(id: &str) -> Result<&str, ProjectError> {
    uuid::Uuid::parse_str(id).map_err(|_| ProjectError::Location)?;
    if id.len() != 36 {
        return Err(ProjectError::Location);
    }
    Ok(id)
}
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, ProjectError> {
    let invalid = || {
        ProjectError::Component(
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
        )
    };
    for attempt in 0..NTFS_IO_RETRY_ATTEMPTS {
        match fs::symlink_metadata(path) {
            Ok(m) => {
                if !m.is_file() || m.file_type().is_symlink() || m.len() > MAX_FILE {
                    return Err(invalid());
                }
            }
            Err(err)
                if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS && is_transient_ntfs_conflict(&err) =>
            {
                std::thread::sleep(NTFS_IO_RETRY_BACKOFF);
                continue;
            }
            Err(_) => return Err(invalid()),
        }
        match File::open(path) {
            Ok(f) => {
                if f.metadata().map_err(|_| invalid())?.len() > MAX_FILE {
                    return Err(invalid());
                }
                let mut bytes = Vec::new();
                f.take(MAX_FILE + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| invalid())?;
                if bytes.len() as u64 > MAX_FILE {
                    return Err(invalid());
                }
                return serde_json::from_slice(&bytes).map_err(|_| invalid());
            }
            Err(err)
                if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS && is_transient_ntfs_conflict(&err) =>
            {
                std::thread::sleep(NTFS_IO_RETRY_BACKOFF);
            }
            Err(_) => return Err(invalid()),
        }
    }
    Err(invalid())
}
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), ProjectError> {
    let bytes = serde_json::to_vec(value).map_err(|_| ProjectError::Write)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(ProjectError::Write);
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|_| ProjectError::Write)?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| ProjectError::Write)
}
fn sync_dir(path: &Path) -> Result<(), ProjectError> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|f| f.sync_all())
            .map_err(|_| ProjectError::Write)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
fn lock(package: &Path) -> Result<File, ProjectError> {
    let path = package.join(".lock");
    if path.symlink_metadata().is_ok() && !regular(&path) {
        return Err(ProjectError::Location);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| ProjectError::Location)?;
    file.lock().map_err(|_| ProjectError::Location)?;
    Ok(file)
}
fn read_generation(package: &Path, id: &str, newer: &mut bool) -> Result<Document, ProjectError> {
    let dir = package.join("snapshots").join(checked_id(id)?);
    if !directory(&dir) {
        return Err(ProjectError::Location);
    }
    fn part<T: DeserializeOwned>(
        dir: &Path,
        name: &str,
        newer: &mut bool,
    ) -> Result<T, ProjectError> {
        let mut value: Value = read_json(&dir.join(name))?;
        let version = value
            .get("format_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| ProjectError::Component(name.into()))?;
        // Version 0 is the documented prototype envelope; domain schema is the
        // same; only the version marker changes. Never rewrite on open.
        let supported = match name {
            "captions.json" => CAPTION_VISUALS_VERSION,
            "transcript.json" => TRANSCRIPT_VERSIONS_VERSION,
            "project.json" => FREEFORM_CROP_VERSION,
            _ => VERSION,
        };
        *newer |= version > u64::from(supported);
        if name == "project.json"
            && let Some(project) = value.get_mut("data").and_then(|d| d.get_mut("project"))
        {
            *newer |= project
                .get("format_version")
                .and_then(Value::as_u64)
                .is_some_and(|v| v > 1);
            project["format_version"] = json!(1);
        }
        serde_json::from_value(
            value
                .get("data")
                .cloned()
                .ok_or_else(|| ProjectError::Component(name.into()))?,
        )
        .map_err(|_| ProjectError::Component(name.into()))
    }
    let project: ProjectData = part(&dir, "project.json", newer)?;
    let transcript: TranscriptData = part(&dir, "transcript.json", newer)?;
    let cuts: CutList = part(&dir, "cuts.json", newer)?;
    let conversation = if dir.join("conversation.json").exists() {
        part(&dir, "conversation.json", newer)?
    } else {
        return Err(ProjectError::Component("conversation.json".into()));
    };
    let _: Value = part(&dir, "meta.json", newer)?;
    let mut document = Document {
        project: project.project,
        checkpoints: project.checkpoints,
        versions: transcript.versions,
        words: transcript.words,
        sentences: transcript.sentences,
        cuts,
        conversation,
        captions: if dir
            .join("captions.json")
            .try_exists()
            .map_err(|_| ProjectError::Location)?
        {
            part(&dir, "captions.json", newer)?
        } else {
            Default::default()
        },
    };
    if !*newer
        && (!document.captions.legacy_passages.is_empty()
            || !document.captions.legacy_cut_reviews.is_empty())
    {
        crate::captions::planner::ensure_conversation_schema(&mut document);
    }
    document.validate()?;
    Ok(document)
}
fn pointer(package: &Path) -> Result<Pointer, ProjectError> {
    let current_path = package.join("CURRENT");
    let invalid = || ProjectError::Component("CURRENT".into());
    let has_committed_snapshots = fs::read_dir(package.join("snapshots"))
        .ok()
        .is_some_and(|mut it| it.any(|e| e.is_ok_and(|d| d.path().is_dir())));

    let mut last_err = None;
    for attempt in 0..NTFS_IO_RETRY_ATTEMPTS {
        match fs::symlink_metadata(&current_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_FILE {
                    return Err(invalid());
                }
            }
            Err(err) => {
                if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS
                    && (is_transient_ntfs_conflict(&err)
                        || (has_committed_snapshots && err.kind() == std::io::ErrorKind::NotFound))
                {
                    last_err = Some(err);
                    std::thread::sleep(NTFS_IO_RETRY_BACKOFF);
                    continue;
                }
                return Err(invalid());
            }
        }
        match File::open(&current_path) {
            Ok(f) => {
                let mut bytes = Vec::new();
                if f.take(MAX_FILE + 1).read_to_end(&mut bytes).is_err()
                    || bytes.len() as u64 > MAX_FILE
                {
                    return Err(invalid());
                }
                let p: Pointer = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                checked_id(&p.generation)?;
                if let Some(id) = &p.previous {
                    checked_id(id)?;
                }
                return Ok(p);
            }
            Err(err)
                if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS
                    && (is_transient_ntfs_conflict(&err)
                        || (has_committed_snapshots
                            && err.kind() == std::io::ErrorKind::NotFound)) =>
            {
                last_err = Some(err);
                std::thread::sleep(NTFS_IO_RETRY_BACKOFF);
            }
            Err(_) => return Err(invalid()),
        }
    }
    let _ = last_err;
    Err(invalid())
}
fn merge_ai_usage_sidecar(package: &Path, doc: &mut Document) {
    let sidecar_path = package.join("ai_usage.json");
    let Ok(bytes) = fs::read(&sidecar_path) else {
        return;
    };
    let Ok(sidecar) =
        serde_json::from_slice::<crate::model::ai_usage::ProjectAiUsageLedger>(&bytes)
    else {
        return;
    };
    if !sidecar.estimated_cost_usd.is_finite() || sidecar.estimated_cost_usd < 0.0 {
        return;
    }
    if sidecar.total_calls > doc.project.ai_usage.total_calls
        || (sidecar.total_calls == doc.project.ai_usage.total_calls
            && sidecar.total_tokens >= doc.project.ai_usage.total_tokens)
    {
        doc.project.ai_usage = sidecar;
        doc.project.ai_cost_total_usd = doc
            .project
            .ai_cost_total_usd
            .max(doc.project.ai_usage.estimated_cost_usd);
    }
}

fn load_locked(package: &Path) -> Result<Loaded, ProjectError> {
    let p = pointer(package)?;
    let mut newer = p.format_version > VERSION;

    match read_generation(package, &p.generation, &mut newer) {
        Ok(mut document) => {
            merge_ai_usage_sidecar(package, &mut document);
            Ok(Loaded {
                document,
                read_only: newer,
                warning: newer
                    .then(|| "This project was saved by a newer Ugli. Update to edit it.".into()),
                preserved: None,
            })
        }
        Err(error) => {
            // Keep damaged generation untouched; recovery uses only an entire
            // previously committed generation, never mixed transcript/cut state.
            if let Some(previous) = p.previous {
                let mut prior_newer = false;
                if let Ok(document) = read_generation(package, &previous, &mut prior_newer) {
                    return Ok(Loaded {
                        document,
                        read_only: true,
                        warning: Some(format!(
                            "{error} Showing the previous saved version read-only."
                        )),
                        preserved: Some(package.join("snapshots").join(p.generation)),
                    });
                }
            }
            Err(error)
        }
    }
}
/// Read the immutable generation named by CURRENT without repairing it.
/// Retries only when a concurrent writer commits and prunes an older generation mid-read.
pub fn read_committed(package: &Path) -> Result<Document, ProjectError> {
    if !directory(package) || !directory(&package.join("snapshots")) {
        return Err(ProjectError::Location);
    }
    let mut current = pointer(package)?;
    for attempt in 0..NTFS_IO_RETRY_ATTEMPTS {
        let mut newer = current.format_version > VERSION;
        match read_generation(package, &current.generation, &mut newer) {
            Ok(mut doc) => {
                let latest = pointer(package)?;
                if latest.generation != current.generation
                    && latest.previous.as_ref() != Some(&current.generation)
                {
                    current = latest;
                    continue;
                }
                merge_ai_usage_sidecar(package, &mut doc);
                return Ok(doc);
            }
            Err(err) if attempt + 1 < NTFS_IO_RETRY_ATTEMPTS => {
                let latest = pointer(package)?;
                if latest.generation == current.generation {
                    return Err(err);
                }
                current = latest;
            }
            Err(err) => return Err(err),
        }
    }
    Err(ProjectError::Location)
}
pub fn load(package: &Path) -> Result<Loaded, ProjectError> {
    if !directory(package) || !directory(&package.join("snapshots")) {
        return Err(ProjectError::Location);
    }
    let _lock = lock(package)?;
    load_locked(package)
}
pub fn save(package: &Path, document: &Document) -> Result<(), ProjectError> {
    document.validate()?;
    if !package.is_absolute()
        || !package
            .extension()
            .is_some_and(|s| s == "roughcut" || s == "ugli")
    {
        return Err(ProjectError::Location);
    }
    if !package.exists() {
        fs::create_dir(package).map_err(|_| ProjectError::Location)?;
    }
    if !directory(package) {
        return Err(ProjectError::Location);
    }
    let _lock = lock(package)?;
    save_locked(package, document)
}
/// Validate and commit the entire agent batch under the same package lock as the editor.
pub(crate) fn agent_transaction(
    package: &Path,
    edit: impl FnOnce(&mut Document) -> Result<Value, String>,
) -> Result<Value, String> {
    if !directory(package) || !directory(&package.join("snapshots")) {
        return Err("Invalid project package.".into());
    }
    let _lock = lock(package).map_err(|_| "Project is busy.".to_owned())?;
    let current = pointer(package).map_err(|e| format!("Invalid project: {e}"))?;
    let mut newer = current.format_version > VERSION;
    let mut doc = read_generation(package, &current.generation, &mut newer)
        .map_err(|e| format!("Invalid project data: {e}"))?;
    if newer {
        return Err("This project requires a newer Ugli.".into());
    }
    merge_ai_usage_sidecar(package, &mut doc);
    let before_agent_revision = doc.captions.agent_revision;
    let before_project = doc.project.clone();
    let before = doc.captions.clone();
    let previous = doc.cuts.clone();
    let before_words = doc.words.clone();
    let before_sentences = doc.sentences.clone();
    let before_checkpoints = doc.checkpoints.clone();
    let before_conversation = doc.conversation.clone();
    let result = edit(&mut doc)?;
    // Normalize any inner helper pre-increments (e.g. physics/zoom/template passes) so one
    // mutating MCP transaction advances `agent_revision` by strictly +1 and never creates
    // phantom empty-diff revisions.
    doc.captions.agent_revision = before_agent_revision;
    if before_project != doc.project
        || before != doc.captions
        || previous != doc.cuts
        || before_words != doc.words
        || before_sentences != doc.sentences
        || before_checkpoints != doc.checkpoints
        || before_conversation != doc.conversation
    {
        doc.captions.agent_revision = before_agent_revision
            .checked_add(1)
            .ok_or_else(|| "Too many revisions.".to_owned())?;
        doc.validate()
            .map_err(|e| format!("Invalid agent edit: {e}"))?;
        save_locked(package, &doc)
            .map_err(|e| format!("Project update could not be saved: {e}"))?;
    }
    Ok(result)
}

/// Record cumulative AI usage onto `<package>/ai_usage.json` sidecar without bumping
/// `agent_revision` or writing a new `snapshots/<uuid>` generation on read-only MCP calls.
pub(crate) fn record_usage_transaction(
    package: &Path,
    record: impl FnOnce(&mut crate::model::ai_usage::ProjectAiUsageLedger),
) {
    if !directory(package) || !directory(&package.join("snapshots")) {
        return;
    }
    let Ok(_lock) = lock(package) else {
        return;
    };
    let Ok(current) = pointer(package) else {
        return;
    };
    let mut newer = current.format_version > VERSION;
    let Ok(mut doc) = read_generation(package, &current.generation, &mut newer) else {
        return;
    };
    if newer {
        return;
    }
    merge_ai_usage_sidecar(package, &mut doc);
    record(&mut doc.project.ai_usage);
    if doc.project.ai_usage.estimated_cost_usd.is_finite() {
        let tmp = package.join(format!(".ai_usage-{}.tmp", uuid::Uuid::now_v7()));
        if write_json(&tmp, &doc.project.ai_usage).is_ok() {
            let _ = rename_with_ntfs_retry(&tmp, &package.join("ai_usage.json"));
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}
fn save_locked(package: &Path, document: &Document) -> Result<(), ProjectError> {
    let old = if package.join("CURRENT").exists() {
        let loaded = load_locked(package)?;
        if loaded.read_only || loaded.document.project.id != document.project.id {
            return Err(ProjectError::ReadOnly);
        }
        if loaded.document.captions.agent_revision > document.captions.agent_revision {
            return Err(ProjectError::ExternalEdit);
        }
        Some(pointer(package)?)
    } else {
        if fs::read_dir(package)
            .map_err(|_| ProjectError::Location)?
            .any(|p| p.is_ok_and(|p| p.file_name() != ".lock" && p.file_name() != "snapshots"))
        {
            return Err(ProjectError::Location);
        }
        None
    };
    let snapshots = package.join("snapshots");
    if !snapshots.exists() {
        fs::create_dir(&snapshots).map_err(|_| ProjectError::Write)?;
    }
    if !directory(&snapshots) {
        return Err(ProjectError::Location);
    }
    let id = uuid::Uuid::now_v7().to_string();
    let dir = snapshots.join(&id);
    fs::create_dir(&dir).map_err(|_| ProjectError::Write)?;
    let tmp = package.join(format!(".CURRENT-{id}.tmp"));
    let result = (|| {
        write_json(
            &dir.join("project.json"),
            &Envelope {
                format_version: if document
                    .project
                    .recording_layouts
                    .iter()
                    .any(|l| l.has_crop())
                {
                    FREEFORM_CROP_VERSION
                } else if !document.project.animations.is_empty() {
                    CLIP_ANIMATIONS_VERSION
                } else if !document.project.timed_texts.is_empty() {
                    TIMED_TEXT_PROJECT_VERSION
                } else if !document.project.recording_layouts.is_empty() {
                    RECORDING_LAYOUT_VERSION
                } else {
                    VERSION
                },
                data: ProjectData {
                    project: document.project.clone(),
                    checkpoints: document.checkpoints.clone(),
                },
            },
        )?;
        write_json(
            &dir.join("transcript.json"),
            &Envelope {
                format_version: if document.versions.is_empty() {
                    VERSION
                } else {
                    TRANSCRIPT_VERSIONS_VERSION
                },
                data: TranscriptData {
                    versions: document.versions.clone(),
                    words: document.words.clone(),
                    sentences: document.sentences.clone(),
                },
            },
        )?;
        write_json(
            &dir.join("cuts.json"),
            &Envelope {
                format_version: VERSION,
                data: &document.cuts,
            },
        )?;
        write_json(
            &dir.join("captions.json"),
            &Envelope {
                format_version: if document.captions.visuals.is_empty() {
                    VERSION
                } else {
                    CAPTION_VISUALS_VERSION
                },
                data: &document.captions,
            },
        )?;
        write_json(
            &dir.join("conversation.json"),
            &Envelope {
                format_version: VERSION,
                data: &document.conversation,
            },
        )?;
        write_json(
            &dir.join("meta.json"),
            &Envelope {
                format_version: VERSION,
                data: json!({"engine_version":crate::release_version(),"saved_at":chrono::Utc::now()}),
            },
        )?;
        sync_dir(&dir)?;
        sync_dir(&snapshots)?;
        write_json(
            &tmp,
            &Pointer {
                format_version: VERSION,
                generation: id.clone(),
                previous: old.as_ref().map(|p| p.generation.clone()),
            },
        )?;
        rename_with_ntfs_retry(&tmp, &package.join("CURRENT"))?;
        sync_dir(package)?;
        if let Some(parent) = package.parent() {
            sync_dir(parent)?;
        }
        Ok(())
    })();
    if result.is_ok() {
        let sidecar_path = package.join("ai_usage.json");
        if sidecar_path.exists() {
            let should_sync = fs::read(&sidecar_path)
                .ok()
                .and_then(|b| {
                    serde_json::from_slice::<crate::model::ai_usage::ProjectAiUsageLedger>(&b).ok()
                })
                .is_none_or(|existing| {
                    document.project.ai_usage.total_calls > existing.total_calls
                        || (document.project.ai_usage.total_calls == existing.total_calls
                            && document.project.ai_usage.total_tokens >= existing.total_tokens)
                });
            if should_sync {
                let usage_tmp = package.join(format!(".ai_usage-{id}.tmp"));
                if write_json(&usage_tmp, &document.project.ai_usage).is_ok() {
                    let _ = rename_with_ntfs_retry(&usage_tmp, &sidecar_path);
                } else {
                    let _ = fs::remove_file(&usage_tmp);
                }
            }
        }
        // Only prune the known superseded generation under the package lock.
        if let Some(id) = old.and_then(|p| p.previous) {
            let _ = fs::remove_dir_all(snapshots.join(id));
        }
    } else {
        let _ = fs::remove_file(tmp);
        // A rename may have committed even if directory fsync failed: retain
        // the new generation so a reported write failure cannot break reopen.
    }
    result
}
