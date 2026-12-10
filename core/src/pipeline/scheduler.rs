//! Async stage jobs polled on a dedicated worker, never on the state/UI writer.
use crate::model::piece::PieceAddress;
use futures_util::{
    FutureExt,
    future::{AbortHandle, BoxFuture},
};
use std::{future::Future, sync::mpsc, thread};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Transcription,
    Analysis,
}
#[derive(Clone, Copy, Debug)]
pub struct StageLimits {
    pub transcription: usize,
    pub analysis: usize,
    pub max_queued: usize,
}
impl Default for StageLimits {
    fn default() -> Self {
        Self {
            transcription: 2,
            analysis: 4,
            max_queued: 4096,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchedulerError {
    #[error("The processing concurrency settings aren't supported.")]
    InvalidLimits,
    #[error("The processing queue is full.")]
    QueueFull,
    #[error("The same processing section was submitted twice.")]
    DuplicateAddress,
    #[error("The processing worker couldn't start.")]
    WorkerUnavailable,
    #[error("The processing worker stopped unexpectedly.")]
    WorkerFailed,
    #[error("This processing input has already ended.")]
    InputClosed,
}

pub struct StageJob<T> {
    pub address: PieceAddress,
    pub(super) work: BoxFuture<'static, T>,
}
impl<T: Send + 'static> StageJob<T> {
    pub fn new(address: PieceAddress, work: impl Future<Output = T> + Send + 'static) -> Self {
        Self {
            address,
            work: work.boxed(),
        }
    }
}
#[derive(Debug)]
pub enum StageEvent<T> {
    /// Admission order is stable even when independent jobs finish out of order.
    Started {
        address: PieceAddress,
    },
    Completed {
        address: PieceAddress,
        result: T,
    },
    Finished,
    Cancelled,
    Failed {
        error: SchedulerError,
    },
}

/// Retain for the run lifetime. Dropping cancels; it never blocks a UI/state
/// thread joining a worker. A supervisor/test may explicitly wait after finish.
#[must_use]
pub struct StageRun {
    pub(super) abort: AbortHandle,
    pub(super) worker: Option<thread::JoinHandle<()>>,
}
impl StageRun {
    pub fn cancel(&self) {
        self.abort.abort();
    }
    pub fn wait(mut self) -> Result<(), SchedulerError> {
        self.worker
            .take()
            .expect("run owns worker")
            .join()
            .map_err(|_| SchedulerError::WorkerFailed)
    }
}
impl Drop for StageRun {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// One pool per stage has its own configured bound. Jobs must be cooperative
/// async work; blocking media preparation uses its separate cancellable worker.
/// The coordinator submits AI work only after consent and neighbor context are
/// ready. Merely owning a stage pool never authorizes an AI request.
pub fn spawn_stage<T: Send + 'static>(
    stage: Stage,
    limits: StageLimits,
    jobs: Vec<StageJob<T>>,
) -> Result<(StageRun, mpsc::Receiver<StageEvent<T>>), SchedulerError> {
    let (run, input, events) = super::stream::spawn_with_jobs(stage, limits, jobs)?;
    input.end_of_input();
    Ok((run, events))
}
