//! An open stage queue: an empty queue waits for input until explicitly sealed.
//! Batch scheduling uses this exact worker and admission path.
use super::scheduler::*;
use crate::model::piece::PieceAddress;
use futures_util::{
    FutureExt, StreamExt,
    future::{AbortHandle, Abortable, poll_fn},
    stream::FuturesUnordered,
    task::AtomicWaker,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, mpsc},
    task::Poll,
    thread,
};

struct Queue<T> {
    pending: BTreeMap<PieceAddress, StageJob<T>>,
    seen: BTreeSet<PieceAddress>,
    closed: bool,
}
struct Shared<T> {
    queue: Mutex<Queue<T>>,
    wake: AtomicWaker,
    capacity: usize,
}

/// Single producer owner. Submission is bounded and never waits for a worker.
/// Addresses already admitted cannot be resubmitted, even after completion.
pub struct StageInput<T>(Arc<Shared<T>>);
impl<T: Send + 'static> StageInput<T> {
    pub fn submit_piece(&self, job: StageJob<T>) -> Result<(), SchedulerError> {
        self.submit_batch(vec![job])
    }

    /// Atomic admission preserves lowest-address order for a known batch.
    /// Streaming chooses the lowest currently available address; it cannot
    /// predict addresses which a producer has not submitted yet.
    pub fn submit_batch(&self, jobs: Vec<StageJob<T>>) -> Result<(), SchedulerError> {
        let mut queue = self.0.queue.lock().expect("stage queue");
        if queue.closed {
            return Err(SchedulerError::InputClosed);
        }
        if jobs.len() > self.0.capacity.saturating_sub(queue.pending.len()) {
            return Err(SchedulerError::QueueFull);
        }
        let mut incoming = BTreeSet::new();
        if jobs
            .iter()
            .any(|job| queue.seen.contains(&job.address) || !incoming.insert(job.address))
        {
            return Err(SchedulerError::DuplicateAddress);
        }
        for job in jobs {
            queue.seen.insert(job.address);
            queue.pending.insert(job.address, job);
        }
        drop(queue);
        self.0.wake.wake();
        Ok(())
    }

    pub fn end_of_input(&self) {
        self.0.queue.lock().expect("stage queue").closed = true;
        self.0.wake.wake();
    }
}
impl<T> Drop for StageInput<T> {
    fn drop(&mut self) {
        self.0.queue.lock().expect("stage queue").closed = true;
        self.0.wake.wake();
    }
}

pub type StreamStage<T> = (StageRun, StageInput<T>, mpsc::Receiver<StageEvent<T>>);

pub fn spawn_stream<T: Send + 'static>(
    stage: Stage,
    limits: StageLimits,
) -> Result<StreamStage<T>, SchedulerError> {
    spawn_with_jobs(stage, limits, vec![])
}

pub(super) fn spawn_with_jobs<T: Send + 'static>(
    stage: Stage,
    limits: StageLimits,
    initial: Vec<StageJob<T>>,
) -> Result<StreamStage<T>, SchedulerError> {
    if !(1..=64).contains(&limits.transcription)
        || !(1..=64).contains(&limits.analysis)
        || limits.max_queued == 0
    {
        return Err(SchedulerError::InvalidLimits);
    }
    let input = StageInput(Arc::new(Shared {
        queue: Mutex::new(Queue {
            pending: BTreeMap::new(),
            seen: BTreeSet::new(),
            closed: false,
        }),
        wake: AtomicWaker::new(),
        capacity: limits.max_queued,
    }));
    input.submit_batch(initial)?;
    let shared = input.0.clone();
    let concurrency = match stage {
        Stage::Transcription => limits.transcription,
        Stage::Analysis => limits.analysis,
    };
    let (sender, events) = mpsc::channel();
    let (abort, registration) = AbortHandle::new_pair();
    let worker = thread::Builder::new()
        .name(format!("Ugli {stage:?}"))
        .spawn(move || {
            let result = futures_executor::block_on(
                AssertUnwindSafe(Abortable::new(
                    run(&shared, concurrency, &sender),
                    registration,
                ))
                .catch_unwind(),
            );
            // Reject input and release queued work after every terminal path.
            let mut queue = shared.queue.lock().expect("stage queue");
            queue.closed = true;
            queue.pending.clear();
            drop(queue);
            let terminal = match result {
                Ok(Ok(())) => StageEvent::Finished,
                Ok(Err(_)) => StageEvent::Cancelled,
                Err(_) => StageEvent::Failed {
                    error: SchedulerError::WorkerFailed,
                },
            };
            let _ = sender.send(terminal);
        })
        .map_err(|_| SchedulerError::WorkerUnavailable)?;
    Ok((
        StageRun {
            abort,
            worker: Some(worker),
        },
        input,
        events,
    ))
}

async fn run<T: Send + 'static>(
    shared: &Shared<T>,
    concurrency: usize,
    sender: &mpsc::Sender<StageEvent<T>>,
) {
    let mut running = FuturesUnordered::new();
    loop {
        let next = poll_fn(|cx| {
            // Register before inspecting the queue to avoid losing a wakeup.
            shared.wake.register(cx.waker());
            while running.len() < concurrency {
                let job = shared
                    .queue
                    .lock()
                    .expect("stage queue")
                    .pending
                    .pop_first();
                let Some((address, job)) = job else { break };
                if sender.send(StageEvent::Started { address }).is_err() {
                    return Poll::Ready(None);
                }
                running.push(async move { (address, job.work.await) });
            }
            if let Poll::Ready(Some(result)) = running.poll_next_unpin(cx) {
                return Poll::Ready(Some(result));
            }
            let queue = shared.queue.lock().expect("stage queue");
            if queue.closed && queue.pending.is_empty() && running.is_empty() {
                Poll::Ready(None)
            } else {
                Poll::Pending
            }
        })
        .await;
        let Some((address, result)) = next else {
            return;
        };
        if sender
            .send(StageEvent::Completed { address, result })
            .is_err()
        {
            return;
        }
    }
}
