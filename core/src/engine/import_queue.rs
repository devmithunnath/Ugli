//! The project writer owns admission and ordering. The Mac reports setup and editing state.
use super::*;

#[derive(Clone)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ImportQueueSettings {
    pub caches_directory: String,
    pub speech_ready: bool,
    pub rules_ready: bool,
    pub project_busy: bool,
    pub unavailable_sources: Vec<String>,
    pub recording_sources: Vec<String>,
}

impl ImportQueueSettings {
    fn ready(&self) -> bool {
        self.speech_ready && self.rules_ready && !self.project_busy
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    pub fn configure_import_queue(&self, settings: ImportQueueSettings) -> Result<(), EngineError> {
        if self.access.read_only {
            return Ok(());
        }
        if !Path::new(&settings.caches_directory).is_absolute() {
            return Err(EngineError::InvalidSource);
        }
        self.commands
            .send(Command::ConfigureImports(settings))
            .map_err(|_| EngineError::Unavailable)
    }
    pub fn retry_import(&self, source_id: String) -> Result<(), EngineError> {
        if self.access.read_only {
            return Err(EngineError::ReadOnly);
        }
        let (reply, answer) = mpsc::sync_channel(1);
        self.commands
            .send(Command::RetryImport(source_id, reply))
            .map_err(|_| EngineError::Unavailable)?;
        answer.recv().map_err(|_| EngineError::Unavailable)?
    }
}

impl State {
    pub(super) fn retry_import(
        &mut self,
        source_id: &str,
        jobs: &mpsc::SyncSender<ProcessingJob>,
    ) -> Result<(), EngineError> {
        let settings = self.import_queue.as_ref().ok_or(EngineError::Busy)?;
        if !settings.ready() {
            return Err(EngineError::Busy);
        }
        if settings
            .unavailable_sources
            .iter()
            .chain(&settings.recording_sources)
            .any(|id| id == source_id)
        {
            return Err(EngineError::InvalidSource);
        }
        self.start_processing(source_id, PathBuf::from(&settings.caches_directory), jobs)
    }

    pub(super) fn enqueue_new_imports(&mut self, jobs: &mpsc::SyncSender<ProcessingJob>) {
        let Some(settings) = &self.import_queue else {
            return;
        };
        if !settings.ready() {
            return;
        }
        let excluded: std::collections::HashSet<&str> = settings
            .unavailable_sources
            .iter()
            .chain(&settings.recording_sources)
            .map(String::as_str)
            .collect();
        let transcribed: std::collections::HashSet<_> = self
            .transcript
            .words
            .iter()
            .map(|word| word.source_id)
            .collect();
        let caches = PathBuf::from(&settings.caches_directory);
        let candidates: Vec<_> = self
            .project
            .sources()
            .iter()
            .filter(|s| !self.processing.contains_key(&s.id) && !transcribed.contains(&s.id))
            .map(|s| s.id.as_uuid().to_string())
            .filter(|id| !excluded.contains(id.as_str()))
            .collect();
        for id in candidates {
            // Completion or a readiness change retries admission after a full channel.
            if self.start_processing(&id, caches.clone(), jobs).is_err() {
                break;
            }
        }
    }
}
