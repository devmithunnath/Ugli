use futures_executor::block_on;
use std::sync::{Arc, Mutex};
use ugli_core::{
    engine::Engine,
    events::{EngineEventBatch, EngineListener},
    transcribe::*,
};

struct Mock {
    result: Result<Vec<WordTiming>, TranscribeError>,
    requests: Mutex<Vec<TranscribeRequest>>,
}
#[async_trait::async_trait]
impl Transcriber for Mock {
    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        self.requests.lock().unwrap().push(request);
        self.result.clone()
    }
    fn engine_id(&self) -> String {
        "deterministic-test".into()
    }
}
struct Listener;
impl EngineListener for Listener {
    fn on_event(&self, _: EngineEventBatch) {}
}
fn request() -> TranscribeRequest {
    TranscribeRequest {
        audio_path: std::env::temp_dir()
            .join("generated.wav")
            .to_string_lossy()
            .into_owned(),
        start_flicks: 100,
        end_flicks: 500,
        locale: "en-US".into(),
    }
}
fn word(start: i64, end: i64) -> WordTiming {
    WordTiming {
        speaker: None,
        confidence_permille: None,
        text: "hello".into(),
        start_flicks: start,
        end_flicks: end,
    }
}
fn mock(result: Result<Vec<WordTiming>, TranscribeError>) -> Arc<Mock> {
    Arc::new(Mock {
        result,
        requests: Mutex::new(vec![]),
    })
}

#[test]
fn engine_registers_and_calls_mock_without_mutating_project_or_losing_request() {
    let engine = Engine::new("/unused".into(), Arc::new(Listener));
    assert_eq!(
        block_on(engine.transcribe_range(request(), TranscriptionCancellation::new())),
        Err(TranscribeError::NotRegistered)
    );
    let host = mock(Ok(vec![word(100, 250), word(300, 500)]));
    engine.register_transcriber(host.clone()).unwrap();
    assert_eq!(
        engine.transcriber_engine_id().as_deref(),
        Some("deterministic-test")
    );
    assert_eq!(
        engine.register_transcriber(host.clone()),
        Err(TranscribeError::AlreadyRegistered)
    );
    let before = engine.snapshot().unwrap();
    assert_eq!(
        block_on(engine.transcribe_range(request(), TranscriptionCancellation::new())).unwrap(),
        vec![word(100, 250), word(300, 500)]
    );
    assert_eq!(*host.requests.lock().unwrap(), vec![request()]);
    assert_eq!(engine.snapshot().unwrap(), before);
}

#[test]
fn invalid_requests_never_reach_host_and_invalid_source_times_never_escape() {
    let host = mock(Ok(vec![]));
    let registry = TranscriptionHost::default();
    registry.register(host.clone()).unwrap();
    let mut invalid = request();
    invalid.start_flicks = -1;
    assert_eq!(
        block_on(registry.transcribe(invalid, &TranscriptionCancellation::new())),
        Err(TranscribeError::InvalidRange)
    );
    let mut invalid = request();
    invalid.audio_path = "relative.wav".into();
    assert_eq!(
        block_on(registry.transcribe(invalid, &TranscriptionCancellation::new())),
        Err(TranscribeError::AudioUnreadable)
    );
    let mut invalid = request();
    invalid.locale = "unknown-locale".into();
    assert_eq!(
        block_on(registry.transcribe(invalid, &TranscriptionCancellation::new())),
        Err(TranscribeError::UnsupportedLocale)
    );
    assert!(host.requests.lock().unwrap().is_empty());
    for invalid in [
        vec![word(0, 200)],
        vec![word(100, 501)],
        vec![word(200, 200)],
        vec![word(300, 400), word(200, 250)],
        vec![word(100, 300), word(200, 400)],
    ] {
        let registry = TranscriptionHost::default();
        registry.register(mock(Ok(invalid))).unwrap();
        assert_eq!(
            block_on(registry.transcribe(request(), &TranscriptionCancellation::new())),
            Err(TranscribeError::InvalidResult)
        );
    }
}

#[test]
fn empty_speech_and_typed_errors_are_preserved() {
    for result in [
        Ok(vec![]),
        Err(TranscribeError::ModelMissing),
        Err(TranscribeError::Cancelled),
        Err(TranscribeError::Other),
    ] {
        let registry = TranscriptionHost::default();
        registry.register(mock(result.clone())).unwrap();
        assert_eq!(
            block_on(registry.transcribe(request(), &TranscriptionCancellation::new())),
            result
        );
    }
}

#[test]
fn cancellation_before_poll_never_calls_host_and_job_tokens_cannot_be_reused() {
    let host = mock(Ok(vec![]));
    let registry = TranscriptionHost::default();
    registry.register(host.clone()).unwrap();
    let cancelled = TranscriptionCancellation::new();
    cancelled.cancel();
    assert_eq!(
        block_on(registry.transcribe(request(), &cancelled)),
        Err(TranscribeError::Cancelled)
    );
    assert!(host.requests.lock().unwrap().is_empty());
    let single_use = TranscriptionCancellation::new();
    assert_eq!(
        block_on(registry.transcribe(request(), &single_use)),
        Ok(vec![])
    );
    assert_eq!(
        block_on(registry.transcribe(request(), &single_use)),
        Err(TranscribeError::Other)
    );
    assert_eq!(host.requests.lock().unwrap().len(), 1);
}
