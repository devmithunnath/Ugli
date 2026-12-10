use super::*;
use crate::ai::mock::{MockProvider, MockStep};
use futures_executor::block_on;
use futures_util::{future::poll_fn, task::noop_waker};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn request() -> AiRequest {
    AiRequest {
        model: "offline-test".into(),
        system: "Synthetic".into(),
        messages: vec![AiMessage {
            role: MessageRole::User,
            text: "Synthetic transcript".into(),
        }],
        json_schema: None,
        max_output_tokens: 100,
    }
}
fn key() -> SecretString {
    SecretString::from("synthetic-only".to_owned())
}
fn response() -> AiResponse {
    AiResponse {
        text: "{}".into(),
        input_tokens: 3,
        output_tokens: 2,
    }
}
#[derive(Default)]
struct ImmediateRuntime(Mutex<Vec<Duration>>);
#[async_trait]
impl RetryRuntime for ImmediateRuntime {
    async fn wait(&self, delay: Duration) {
        self.0.lock().unwrap().push(delay);
    }
    fn jitter_permille(&self) -> u16 {
        1000
    }
}
fn scripted(errors: Vec<AiError>, success: bool) -> Arc<MockProvider> {
    let mut steps: Vec<_> = errors
        .into_iter()
        .map(|error| MockStep::Complete {
            expected: request(),
            result: Err(error),
        })
        .collect();
    if success {
        steps.push(MockStep::Complete {
            expected: request(),
            result: Ok(response()),
        });
    }
    Arc::new(MockProvider::new(ProviderId::Anthropic, steps))
}
#[test]
fn two_rate_limits_then_success_honors_retry_after_and_reports_sanitized_progress() {
    let mock = scripted(
        vec![
            AiError::RateLimited {
                retry_after: Some(Duration::from_secs(3)),
            },
            AiError::RateLimited { retry_after: None },
        ],
        true,
    );
    let runtime = Arc::new(ImmediateRuntime::default());
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let provider = LimitedProvider::new(mock.clone(), Arc::new(ProviderLimits::default()))
        .with_runtime(runtime.clone())
        .with_observer(Arc::new(move |e| sink.lock().unwrap().push(e)));
    assert_eq!(
        block_on(provider.complete(request(), key())).unwrap(),
        response()
    );
    assert_eq!(
        *runtime.0.lock().unwrap(),
        [Duration::from_secs(3), Duration::from_secs(2)]
    );
    assert_eq!(mock.invocations().len(), 3);
    assert_eq!(mock.mismatches(), 0);
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 8);
    assert!(
        matches!(events[2],RetryEvent::Waiting{next_attempt:2,delay,..} if delay==Duration::from_secs(3))
    );
    assert!(!format!("{events:?}").contains("Synthetic"));
}
#[test]
fn transport_retries_stop_at_four_and_non_retryable_failures_return_immediately() {
    let mock = scripted(vec![AiError::Network; 4], false);
    let runtime = Arc::new(ImmediateRuntime::default());
    let provider = LimitedProvider::new(mock.clone(), Arc::new(ProviderLimits::default()))
        .with_runtime(runtime.clone());
    assert_eq!(
        block_on(provider.complete(request(), key())),
        Err(AiError::Network)
    );
    assert_eq!(mock.invocations().len(), 4);
    assert_eq!(
        *runtime.0.lock().unwrap(),
        [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4)
        ]
    );
    for error in [
        AiError::Auth,
        AiError::InsufficientCredit,
        AiError::Cancelled,
        AiError::InvalidResponse(ResponseProblem::InvalidJson),
        AiError::Server { status: 400 },
        AiError::RateLimited {
            retry_after: Some(Duration::MAX),
        },
    ] {
        let mock = scripted(vec![error.clone()], false);
        let runtime = Arc::new(ImmediateRuntime::default());
        let provider = LimitedProvider::new(mock.clone(), Arc::new(ProviderLimits::default()))
            .with_runtime(runtime.clone());
        assert_eq!(block_on(provider.complete(request(), key())), Err(error));
        assert_eq!(mock.invocations().len(), 1);
        assert!(runtime.0.lock().unwrap().is_empty());
    }
}
#[test]
fn jitter_stays_in_bounds_and_provider_retry_after_is_never_shortened() {
    for retry in 1..=3 {
        for jitter in [0, 800, 1000, 1200, u16::MAX] {
            let delay = retry_delay(&AiError::Server { status: 503 }, retry, jitter).unwrap();
            let base = 1u64 << (retry - 1);
            assert!(
                delay >= Duration::from_millis(base * 800)
                    && delay <= Duration::from_millis(base * 1200)
            );
            assert_eq!(
                retry_delay(
                    &AiError::RateLimited {
                        retry_after: Some(Duration::from_secs(10))
                    },
                    retry,
                    jitter
                ),
                Some(Duration::from_secs(10))
            );
        }
    }
    assert!(retry_delay(&AiError::Network, 0, 1000).is_none());
    assert!(retry_delay(&AiError::Network, 4, 1000).is_none());
    let runtime = SystemRetryRuntime;
    for _ in 0..50 {
        assert!((800..=1200).contains(&runtime.jitter_permille()));
    }
    block_on(runtime.wait(Duration::ZERO));
}

#[derive(Default)]
struct Activity {
    active: AtomicUsize,
    peak: AtomicUsize,
    started: AtomicUsize,
    release: AtomicBool,
}
struct Active<'a>(&'a Activity);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}
struct HoldingProvider {
    id: ProviderId,
    activity: Arc<Activity>,
}
impl HoldingProvider {
    async fn hold(&self) {
        let count = self.activity.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.activity.peak.fetch_max(count, Ordering::SeqCst);
        self.activity.started.fetch_add(1, Ordering::SeqCst);
        let _active = Active(&self.activity);
        poll_fn(|_| {
            if self.activity.release.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}
#[async_trait]
impl AiProvider for HoldingProvider {
    fn id(&self) -> ProviderId {
        self.id
    }
    async fn complete(&self, _: AiRequest, _: SecretString) -> Result<AiResponse, AiError> {
        self.hold().await;
        Ok(response())
    }
    async fn list_models(&self, _: SecretString) -> Result<Vec<String>, AiError> {
        self.hold().await;
        Ok(vec!["test-model".into()])
    }
}
fn poll<T>(future: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    future.poll(&mut Context::from_waker(&noop_waker()))
}

#[test]
fn same_provider_wrappers_and_model_calls_share_cap_other_providers_are_independent() {
    let limits = Arc::new(ProviderLimits::default());
    let activity = Arc::new(Activity::default());
    let inner = Arc::new(HoldingProvider {
        id: ProviderId::Anthropic,
        activity: activity.clone(),
    });
    let a = LimitedProvider::new(inner.clone(), limits.clone());
    let b = LimitedProvider::new(inner, limits.clone());
    let mut calls: Vec<_> = (0..12)
        .map(|i| {
            Box::pin(if i % 2 == 0 {
                a.complete(request(), key())
            } else {
                b.complete(request(), key())
            })
        })
        .collect();
    for call in &mut calls {
        assert!(poll(call.as_mut()).is_pending());
    }
    let mut models = Box::pin(a.list_models(key()));
    assert!(poll(models.as_mut()).is_pending());
    assert_eq!(activity.active.load(Ordering::SeqCst), 4);
    assert_eq!(activity.peak.load(Ordering::SeqCst), 4);
    let other_activity = Arc::new(Activity::default());
    let other = LimitedProvider::new(
        Arc::new(HoldingProvider {
            id: ProviderId::OpenAi,
            activity: other_activity.clone(),
        }),
        limits.clone(),
    );
    let mut other_call = Box::pin(other.complete(request(), key()));
    assert!(poll(other_call.as_mut()).is_pending());
    assert_eq!(other_activity.active.load(Ordering::SeqCst), 1);
    activity.release.store(true, Ordering::SeqCst);
    for call in &mut calls {
        assert!(poll(call.as_mut()).is_ready());
    }
    assert!(poll(models.as_mut()).is_ready());
    assert_eq!(activity.peak.load(Ordering::SeqCst), 4);
    assert_eq!(activity.active.load(Ordering::SeqCst), 0);
    assert_eq!(activity.started.load(Ordering::SeqCst), 13);
}

#[test]
fn cancelled_active_and_queued_calls_release_slots_without_deadlocking_successors() {
    let limits = Arc::new(ProviderLimits::default());
    limits.set(ProviderId::Anthropic, 1).unwrap();
    let activity = Arc::new(Activity::default());
    let provider = LimitedProvider::new(
        Arc::new(HoldingProvider {
            id: ProviderId::Anthropic,
            activity: activity.clone(),
        }),
        limits,
    );
    let mut first = Box::pin(provider.complete(request(), key()));
    let mut second = Box::pin(provider.complete(request(), key()));
    let mut third = Box::pin(provider.complete(request(), key()));
    assert!(poll(first.as_mut()).is_pending());
    assert!(poll(second.as_mut()).is_pending());
    assert!(poll(third.as_mut()).is_pending());
    drop(second);
    drop(first);
    assert_eq!(activity.active.load(Ordering::SeqCst), 0);
    assert!(poll(third.as_mut()).is_pending());
    assert_eq!(activity.started.load(Ordering::SeqCst), 2);
    drop(third);
    assert_eq!(activity.active.load(Ordering::SeqCst), 0);
    assert_eq!(activity.peak.load(Ordering::SeqCst), 1);
}

#[test]
fn changing_limits_affects_new_admission_without_killing_active_work() {
    let limits = Arc::new(ProviderLimits::default());
    let activity = Arc::new(Activity::default());
    let provider = LimitedProvider::new(
        Arc::new(HoldingProvider {
            id: ProviderId::Anthropic,
            activity: activity.clone(),
        }),
        limits.clone(),
    );
    let mut calls: Vec<_> = (0..6)
        .map(|_| Box::pin(provider.complete(request(), key())))
        .collect();
    for c in &mut calls {
        assert!(poll(c.as_mut()).is_pending());
    }
    limits.set(ProviderId::Anthropic, 2).unwrap();
    for c in &mut calls {
        assert!(poll(c.as_mut()).is_pending());
    }
    assert_eq!(activity.active.load(Ordering::SeqCst), 4);
    limits.set(ProviderId::Anthropic, 5).unwrap();
    for c in &mut calls {
        assert!(poll(c.as_mut()).is_pending());
    }
    assert_eq!(activity.active.load(Ordering::SeqCst), 5);
    assert!(limits.set(ProviderId::Anthropic, 0).is_err());
    assert!(limits.set(ProviderId::Anthropic, 17).is_err());
    assert_eq!(limits.get(ProviderId::Anthropic), 5);
    drop(calls);
    assert_eq!(activity.active.load(Ordering::SeqCst), 0);
}

struct PendingRuntime {
    entered: AtomicBool,
}
#[async_trait]
impl RetryRuntime for PendingRuntime {
    async fn wait(&self, _: Duration) {
        self.entered.store(true, Ordering::SeqCst);
        std::future::pending::<()>().await;
    }
    fn jitter_permille(&self) -> u16 {
        1000
    }
}
#[test]
fn dropping_backoff_stops_retry_and_the_wait_does_not_hold_a_network_permit() {
    let mock = scripted(vec![AiError::Network], true);
    let runtime = Arc::new(PendingRuntime {
        entered: AtomicBool::new(false),
    });
    let limits = Arc::new(ProviderLimits::default());
    limits.set(ProviderId::Anthropic, 1).unwrap();
    let provider = LimitedProvider::new(mock.clone(), limits.clone()).with_runtime(runtime.clone());
    let mut call = Box::pin(provider.complete(request(), key()));
    assert!(poll(call.as_mut()).is_pending());
    assert!(runtime.entered.load(Ordering::SeqCst));
    assert_eq!(
        limits.gates[&ProviderId::Anthropic]
            .0
            .lock()
            .unwrap()
            .active,
        0
    );
    drop(call);
    assert_eq!(mock.invocations().len(), 1);
    assert_eq!(mock.remaining(), 1);
}

struct TimedProvider(Arc<Activity>);
#[async_trait]
impl AiProvider for TimedProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }
    async fn complete(&self, _: AiRequest, _: SecretString) -> Result<AiResponse, AiError> {
        let n = self.0.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.peak.fetch_max(n, Ordering::SeqCst);
        let _active = Active(&self.0);
        futures_timer::Delay::new(Duration::from_millis(5)).await;
        Ok(response())
    }
    async fn list_models(&self, _: SecretString) -> Result<Vec<String>, AiError> {
        Ok(vec![])
    }
}
#[test]
fn shared_cap_and_waiter_wakeups_hold_across_real_executor_threads() {
    let limits = Arc::new(ProviderLimits::default());
    limits.set(ProviderId::Anthropic, 3).unwrap();
    let activity = Arc::new(Activity::default());
    let inner = Arc::new(TimedProvider(activity.clone()));
    let (tx, rx) = std::sync::mpsc::channel();
    let mut threads = vec![];
    for _ in 0..20 {
        let provider = LimitedProvider::new(inner.clone(), limits.clone());
        let tx = tx.clone();
        threads.push(std::thread::spawn(move || {
            tx.send(block_on(provider.complete(request(), key())))
                .unwrap();
        }));
    }
    drop(tx);
    for _ in 0..20 {
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(activity.peak.load(Ordering::SeqCst) <= 3);
    assert_eq!(activity.active.load(Ordering::SeqCst), 0);
}
