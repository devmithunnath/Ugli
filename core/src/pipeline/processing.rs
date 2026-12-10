//! The imported-media local transcription path. Workers only send immutable
//! results; the engine's state writer validates run identity before committing.
use super::{
    planner::{PlannerOptions, plan_source},
    scheduler::*,
    stream::spawn_stream,
};
use crate::{
    api::dto::PieceRecord,
    audio::{
        cache::ProjectCache,
        extract::{Cancellation, ExtractOptions},
        peaks::Peaks,
        silence::{self, SilenceOptions},
    },
    media::locate::MediaTools,
    model::{
        ProjectId,
        piece::{Piece, PieceAddress},
        source::Source,
    },
    transcribe::{
        TranscribeError, TranscribeRequest, TranscriptionCancellation, TranscriptionHost,
        WordTiming,
    },
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum SourceProcessingPhase {
    Waiting,
    Preparing,
    Transcribing,
    Transcribed,
    NeedsAttention,
    Cancelling,
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SourceProcessingRecord {
    pub source_id: String,
    pub run_id: String,
    pub phase: SourceProcessingPhase,
    /// Transcription progress only. Cut analysis has its own future progress.
    pub fraction: Option<f32>,
    pub ready_through_flicks: i64,
    pub pieces: Vec<PieceRecord>,
    pub message: Option<String>,
}

pub(crate) struct ProcessingJob {
    pub run_id: String,
    pub language: String,
    pub source: Source,
    pub project_id: ProjectId,
    pub caches: PathBuf,
    pub cancel: Cancellation,
    pub completed: BTreeSet<PieceAddress>,
}
pub(crate) enum ProcessingUpdate {
    Preparing,
    Prepared(Vec<Piece>, Arc<Peaks>, Arc<silence::SilenceMap>),
    Started(PieceAddress),
    Completed(PieceAddress, Result<Vec<WordTiming>, TranscribeError>),
    Failed(String),
    Finished { cancelled: bool },
}

pub(crate) fn process(
    job: &ProcessingJob,
    resources: &str,
    host: Arc<TranscriptionHost>,
    mut emit: impl FnMut(ProcessingUpdate),
) {
    if job.cancel.is_cancelled() {
        emit(ProcessingUpdate::Finished { cancelled: true });
        return;
    }
    emit(ProcessingUpdate::Preparing);
    let prepared = (|| {
        let tools =
            MediaTools::locate(std::path::Path::new(resources), None).map_err(|e| e.to_string())?;
        let cache = ProjectCache::new(&job.caches, job.project_id).map_err(|e| e.to_string())?;
        let audio = tools
            .extract_audio(&job.source, &cache, ExtractOptions::default(), &job.cancel)
            .map_err(|e| e.to_string())?;
        let silence = silence::detect(&audio.path, SilenceOptions::default(), &job.cancel)
            .map_err(|e| e.to_string())?
            .clamped_to(job.source.duration);
        let paths = cache
            .source(job.source.id, &job.source.file_fingerprint)
            .map_err(|e| e.to_string())?;
        let peaks = Peaks::load_or_generate(&audio.path, &paths.peaks, &job.cancel)
            .map_err(|_| "Waveform preparation failed. Try this recording again.".to_string())?;
        let pieces = plan_source(&job.source, &silence.ranges, PlannerOptions::default())
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((audio.path, pieces, Arc::new(peaks), Arc::new(silence)))
    })();
    let (audio, pieces, peaks, silences) = match prepared {
        Ok(value) => value,
        Err(message) => {
            if !job.cancel.is_cancelled() {
                emit(ProcessingUpdate::Failed(message));
            }
            emit(ProcessingUpdate::Finished {
                cancelled: job.cancel.is_cancelled(),
            });
            return;
        }
    };
    emit(ProcessingUpdate::Prepared(pieces.clone(), peaks, silences));
    let pool = spawn_stream(Stage::Transcription, StageLimits::default());
    let (run, input, events) = match pool {
        Ok(value) => value,
        Err(e) => {
            emit(ProcessingUpdate::Failed(e.to_string()));
            emit(ProcessingUpdate::Finished { cancelled: false });
            return;
        }
    };
    let jobs = pieces
        .into_iter()
        .filter(|p| !job.completed.contains(&p.address))
        .map(|piece| {
            let request = TranscribeRequest {
                audio_path: audio.to_string_lossy().into_owned(),
                start_flicks: piece.padded.start().0,
                end_flicks: piece.padded.end().0,
                locale: job.language.clone(),
            };
            let host = host.clone();
            StageJob::new(piece.address, async move {
                let mut result = host
                    .transcribe(request.clone(), &TranscriptionCancellation::new())
                    .await;
                if result.as_ref().is_err_and(|e| {
                    !matches!(
                        e,
                        TranscribeError::Cancelled
                            | TranscribeError::ModelMissing
                            | TranscribeError::UnsupportedLocale
                    )
                }) {
                    result = host
                        .transcribe(request, &TranscriptionCancellation::new())
                        .await;
                }
                result
            })
        })
        .collect();
    if let Err(error) = input.submit_batch(jobs) {
        run.cancel();
        emit(ProcessingUpdate::Failed(error.to_string()));
        emit(ProcessingUpdate::Finished { cancelled: false });
        return;
    }
    input.end_of_input();
    loop {
        if job.cancel.is_cancelled() {
            run.cancel();
        }
        match events.recv_timeout(Duration::from_millis(20)) {
            Ok(StageEvent::Started { address }) => emit(ProcessingUpdate::Started(address)),
            Ok(StageEvent::Completed { address, result }) => {
                emit(ProcessingUpdate::Completed(address, result))
            }
            Ok(StageEvent::Finished | StageEvent::Cancelled) => break,
            Ok(StageEvent::Failed { error }) => {
                emit(ProcessingUpdate::Failed(error.to_string()));
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                emit(ProcessingUpdate::Failed(
                    "Transcription stopped unexpectedly. Try this source again.".into(),
                ));
                break;
            }
        }
    }
    let _ = run.wait();
    emit(ProcessingUpdate::Finished {
        cancelled: job.cancel.is_cancelled(),
    });
}
