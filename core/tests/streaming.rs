use std::{sync::mpsc, time::Duration};
use ugli_core::{
    model::piece::PieceAddress,
    pipeline::{scheduler::*, stream::*},
};

fn address(index: u32) -> PieceAddress {
    PieceAddress {
        source_order: 0,
        index,
    }
}
fn job(index: u32) -> StageJob<u32> {
    StageJob::new(address(index), async move { index })
}
fn results(events: mpsc::Receiver<StageEvent<u32>>) -> Vec<u32> {
    let mut output = vec![];
    loop {
        match events.recv_timeout(Duration::from_secs(3)).unwrap() {
            StageEvent::Completed { result, .. } => output.push(result),
            StageEvent::Finished => break,
            StageEvent::Started { .. } => (),
            _ => panic!("unexpected termination"),
        }
    }
    output.sort();
    output
}

#[test]
fn empty_open_input_waits_and_delayed_submission_matches_batch() {
    let limits = StageLimits {
        transcription: 1,
        ..Default::default()
    };
    let (batch, events) =
        spawn_stage(Stage::Transcription, limits, (0..4).map(job).collect()).unwrap();
    let expected = results(events);
    batch.wait().unwrap();
    let (stream, input, events) = spawn_stream(Stage::Transcription, limits).unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let mut actual = vec![];
    for index in 0..4 {
        input.submit_piece(job(index)).unwrap();
        assert!(
            matches!(events.recv_timeout(Duration::from_secs(2)).unwrap(), StageEvent::Started { address: a } if a == address(index))
        );
        match events.recv_timeout(Duration::from_secs(2)).unwrap() {
            StageEvent::Completed { result, .. } => actual.push(result),
            _ => panic!("expected result"),
        }
        // Completion is not end-of-input; a later source can still arrive.
        assert!(matches!(
            events.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }
    input.end_of_input();
    assert_eq!(input.submit_piece(job(8)), Err(SchedulerError::InputClosed));
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        StageEvent::Finished
    ));
    stream.wait().unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn duplicate_rejected_after_completion_and_drop_seals_input() {
    let (run, input, events) = spawn_stream(Stage::Transcription, StageLimits::default()).unwrap();
    input.submit_piece(job(0)).unwrap();
    events.recv_timeout(Duration::from_secs(2)).unwrap();
    events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        input.submit_piece(job(0)),
        Err(SchedulerError::DuplicateAddress)
    );
    drop(input);
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        StageEvent::Finished
    ));
    run.wait().unwrap();
}

#[test]
fn cancelled_empty_stream_wakes_without_waiting_for_more_input() {
    let (run, input, events) =
        spawn_stream::<u32>(Stage::Transcription, StageLimits::default()).unwrap();
    run.cancel();
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        StageEvent::Cancelled
    ));
    run.wait().unwrap();
    assert_eq!(input.submit_piece(job(0)), Err(SchedulerError::InputClosed));
}
