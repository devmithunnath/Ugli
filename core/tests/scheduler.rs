use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    task::Poll,
    time::Duration,
};
use ugli_core::{model::piece::PieceAddress, pipeline::scheduler::*};

fn address(index: u32) -> PieceAddress {
    PieceAddress {
        source_order: index / 10,
        index: index % 10,
    }
}
struct Active(Arc<AtomicUsize>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
fn jobs(count: u32, active: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) -> Vec<StageJob<u32>> {
    let caller = std::thread::current().id();
    (0..count)
        .rev()
        .map(|index| {
            let active = active.clone();
            let peak = peak.clone();
            StageJob::new(address(index), async move {
                assert_ne!(std::thread::current().id(), caller);
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                let _guard = Active(active);
                peak.fetch_max(current, Ordering::SeqCst);
                let mut polls = 0;
                futures_util::future::poll_fn(move |cx| {
                    polls += 1;
                    if polls < 3 {
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    } else {
                        Poll::Ready(index)
                    }
                })
                .await
            })
        })
        .collect()
}
fn collect<T>(events: mpsc::Receiver<StageEvent<T>>) -> Vec<StageEvent<T>> {
    let mut output = Vec::new();
    loop {
        let event = events
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must finish");
        let done = matches!(
            event,
            StageEvent::Finished | StageEvent::Cancelled | StageEvent::Failed { .. }
        );
        output.push(event);
        if done {
            return output;
        }
    }
}

#[test]
fn single_slot_runs_address_order_and_parallel_stages_keep_independent_limits() {
    for (stage, limit) in [
        (Stage::Transcription, 1),
        (Stage::Transcription, 2),
        (Stage::Analysis, 4),
    ] {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let limits = StageLimits {
            transcription: if stage == Stage::Transcription {
                limit
            } else {
                1
            },
            analysis: if stage == Stage::Analysis { limit } else { 1 },
            ..Default::default()
        };
        let (run, events) =
            spawn_stage(stage, limits, jobs(30, active.clone(), peak.clone())).unwrap();
        let events = collect(events);
        run.wait().unwrap();
        let started: Vec<_> = events
            .iter()
            .filter_map(|e| {
                if let StageEvent::Started { address } = e {
                    Some(*address)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(started, (0..30).map(address).collect::<Vec<_>>());
        assert_eq!(peak.load(Ordering::SeqCst), limit);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        let completed: Vec<_> = events
            .iter()
            .filter_map(|e| {
                if let StageEvent::Completed { result, .. } = e {
                    Some(*result)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(completed.len(), 30);
        if limit == 1 {
            assert_eq!(completed, (0..30).collect::<Vec<_>>());
        }
        assert!(matches!(events.last(), Some(StageEvent::Finished)));
    }
}

struct Dropped(Arc<AtomicBool>);
impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
#[test]
fn cancellation_drops_inflight_future_and_never_starts_remaining_jobs() {
    let dropped = Arc::new(AtomicBool::new(false));
    let guard = Dropped(dropped.clone());
    let (started, actual_start) = mpsc::channel();
    let tasks = vec![
        StageJob::new(address(0), async move {
            let _guard = guard;
            started.send(()).unwrap();
            futures_util::future::pending::<u32>().await
        }),
        StageJob::new(address(1), async { 1 }),
    ];
    let (run, events) = spawn_stage(
        Stage::Transcription,
        StageLimits {
            transcription: 1,
            ..Default::default()
        },
        tasks,
    )
    .unwrap();
    actual_start.recv_timeout(Duration::from_secs(2)).unwrap();
    let before = std::time::Instant::now();
    run.cancel();
    let events = collect(events);
    run.wait().unwrap();
    assert!(before.elapsed() < Duration::from_secs(2));
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StageEvent::Started { .. }))
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, StageEvent::Completed { .. }))
    );
    assert!(matches!(events.last(), Some(StageEvent::Cancelled)));
}

#[test]
fn errors_are_results_and_panics_fail_the_stage_instead_of_hanging() {
    let jobs = vec![
        StageJob::new(address(1), async { Ok(1) }),
        StageJob::new(address(0), async { Err("typed failure") }),
    ];
    let (run, events) = spawn_stage(Stage::Transcription, StageLimits::default(), jobs).unwrap();
    let events = collect(events);
    run.wait().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StageEvent::Completed { .. }))
            .count(),
        2
    );
    assert!(matches!(events.last(), Some(StageEvent::Finished)));
    let task: StageJob<u32> =
        StageJob::new(address(0), async { panic!("intentional worker test") });
    let (run, events) =
        spawn_stage(Stage::Transcription, StageLimits::default(), vec![task]).unwrap();
    let events = collect(events);
    run.wait().unwrap();
    assert!(matches!(
        events.last(),
        Some(StageEvent::Failed {
            error: SchedulerError::WorkerFailed
        })
    ));
}

#[test]
fn rejects_invalid_limits_duplicate_jobs_and_overfilled_queue_before_launch() {
    for limits in [
        StageLimits {
            transcription: 0,
            ..Default::default()
        },
        StageLimits {
            analysis: 65,
            ..Default::default()
        },
        StageLimits {
            max_queued: 0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            spawn_stage::<()>(Stage::Transcription, limits, vec![]),
            Err(SchedulerError::InvalidLimits)
        ));
    }
    let duplicate = vec![
        StageJob::new(address(0), async {}),
        StageJob::new(address(0), async {}),
    ];
    assert!(matches!(
        spawn_stage(Stage::Transcription, StageLimits::default(), duplicate),
        Err(SchedulerError::DuplicateAddress)
    ));
    let tasks = vec![
        StageJob::new(address(0), async {}),
        StageJob::new(address(1), async {}),
    ];
    assert!(matches!(
        spawn_stage(
            Stage::Transcription,
            StageLimits {
                max_queued: 1,
                ..Default::default()
            },
            tasks
        ),
        Err(SchedulerError::QueueFull)
    ));
    let (run, events) =
        spawn_stage::<()>(Stage::Transcription, StageLimits::default(), vec![]).unwrap();
    assert!(matches!(collect(events).last(), Some(StageEvent::Finished)));
    run.wait().unwrap();
}

#[test]
fn transcription_and_analysis_can_be_active_together_without_sharing_permits() {
    let release = Arc::new(AtomicBool::new(false));
    let wakers: Arc<Vec<futures_util::task::AtomicWaker>> = Arc::new(
        (0..5)
            .map(|_| futures_util::task::AtomicWaker::new())
            .collect(),
    );
    let (started, starts) = mpsc::channel();
    let make_jobs = |offset: usize, count: usize| {
        (0..count)
            .map(|index| {
                let release = release.clone();
                let wakers = wakers.clone();
                let started = started.clone();
                StageJob::new(address(index as u32), async move {
                    started.send(offset + index).unwrap();
                    futures_util::future::poll_fn(move |cx| {
                        wakers[offset + index].register(cx.waker());
                        if release.load(Ordering::SeqCst) {
                            Poll::Ready(())
                        } else {
                            Poll::Pending
                        }
                    })
                    .await;
                })
            })
            .collect()
    };
    let limits = StageLimits {
        transcription: 2,
        analysis: 3,
        ..Default::default()
    };
    let (speech, speech_events) =
        spawn_stage(Stage::Transcription, limits, make_jobs(0, 2)).unwrap();
    let (analysis, analysis_events) =
        spawn_stage(Stage::Analysis, limits, make_jobs(2, 3)).unwrap();
    let mut active: Vec<_> = (0..5)
        .map(|_| starts.recv_timeout(Duration::from_secs(2)).unwrap())
        .collect();
    active.sort();
    assert_eq!(active, vec![0, 1, 2, 3, 4]);
    release.store(true, Ordering::SeqCst);
    for waker in wakers.iter() {
        waker.wake();
    }
    assert!(matches!(
        collect(speech_events).last(),
        Some(StageEvent::Finished)
    ));
    assert!(matches!(
        collect(analysis_events).last(),
        Some(StageEvent::Finished)
    ));
    speech.wait().unwrap();
    analysis.wait().unwrap();
}
