use crate::model::{ProjectId, SourceId, source::Fingerprint};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CacheError {
    #[error("The app's cache location is unavailable.")]
    Unavailable,
    #[error("The cache contains an unexpected link or file. Choose a different cache location.")]
    UnsafeLocation,
    #[error("The source fingerprint is invalid.")]
    InvalidFingerprint,
}

/// The host supplies the system caches directory (not a media/project folder).
/// Construction performs no writes. Typed IDs prevent path traversal.
#[derive(Clone, Debug)]
pub struct ProjectCache {
    application: PathBuf,
    project: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceCachePaths {
    pub directory: PathBuf,
    pub audio: PathBuf,
    pub peaks: PathBuf,
    pub silence: PathBuf,
    pub screen_events: PathBuf,
    pub visual_index: PathBuf,
}

impl ProjectCache {
    pub fn new(system_caches: &Path, project_id: ProjectId) -> Result<Self, CacheError> {
        if !system_caches.is_absolute() || system_caches.parent().is_none() {
            return Err(CacheError::UnsafeLocation);
        }
        if matches!(fs::symlink_metadata(system_caches), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            fs::create_dir_all(system_caches).map_err(|_| CacheError::Unavailable)?;
        }
        let base = system_caches
            .canonicalize()
            .map_err(|_| CacheError::Unavailable)?;
        if !base.is_dir() {
            return Err(CacheError::Unavailable);
        }
        let application = base.join("Ugli");
        let project = application.join(project_id.as_uuid().to_string());
        Ok(Self {
            application,
            project,
        })
    }

    pub fn root(&self) -> &Path {
        &self.project
    }

    pub fn ensure(&self) -> Result<(), CacheError> {
        ensure_directory(&self.application)?;
        ensure_directory(&self.project)
    }

    /// Fingerprint changes select a new entry; stale analysis is never reused.
    /// Old generations are disposable and removed by clear, never beside media.
    pub fn source(
        &self,
        id: SourceId,
        fingerprint: &Fingerprint,
    ) -> Result<SourceCachePaths, CacheError> {
        if fingerprint.duration.0 <= 0 {
            return Err(CacheError::InvalidFingerprint);
        }
        let key = format!(
            "{}-{}-{}-{}",
            fingerprint.size_bytes,
            fingerprint.modified_at.timestamp(),
            fingerprint.modified_at.timestamp_subsec_nanos(),
            fingerprint.duration.0
        );
        self.ensure()?;
        let sources = self.project.join("sources");
        ensure_directory(&sources)?;
        let source = sources.join(id.as_uuid().to_string());
        ensure_directory(&source)?;
        let directory = source.join(key);
        ensure_directory(&directory)?;
        Ok(SourceCachePaths {
            audio: directory.join("audio.wav"),
            peaks: directory.join("peaks.bin"),
            silence: directory.join("silence.json"),
            screen_events: directory.join("screen_events.json"),
            visual_index: directory.join("visual_index.json"),
            directory,
        })
    }

    /// The scheduler must first stop workers for this project. Clear only derived
    /// files; no source path, project package or sibling project is accepted here.
    pub fn clear(&self) -> Result<(), CacheError> {
        if !existing_directory(&self.application)? || !existing_directory(&self.project)? {
            return Ok(());
        }
        fs::remove_dir_all(&self.project).map_err(|_| CacheError::Unavailable)
    }
}

fn existing_directory(path: &Path) -> Result<bool, CacheError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(CacheError::UnsafeLocation),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(CacheError::Unavailable),
    }
}
fn ensure_directory(path: &Path) -> Result<(), CacheError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if existing_directory(path)? {
                Ok(())
            } else {
                Err(CacheError::Unavailable)
            }
        }
        Err(_) => Err(CacheError::Unavailable),
    }
}
