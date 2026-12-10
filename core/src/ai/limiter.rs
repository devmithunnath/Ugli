//! Shared provider caps and bounded transport retries. No credential is retained in a field.
use super::provider::*;
use async_trait::async_trait;
use secrecy::ExposeSecret;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::Duration,
};

pub const DEFAULT_CONCURRENCY: usize = 4;
pub const MAX_CONCURRENCY: usize = 16;
pub const MAX_RETRIES: u8 = 3;
const MAX_AUTO_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Simultaneous AI requests must be a whole number from 1 to 16.")]
pub struct InvalidConcurrency;

struct Waiter {
    id: u64,
    waker: Waker,
}
struct PermitState {
    active: usize,
    limit: usize,
    next_id: u64,
    queue: VecDeque<Waiter>,
}
struct Semaphore(Mutex<PermitState>);
impl Semaphore {
    fn new() -> Self {
        Self(Mutex::new(PermitState {
            active: 0,
            limit: DEFAULT_CONCURRENCY,
            next_id: 0,
            queue: VecDeque::new(),
        }))
    }
    fn acquire(self: &Arc<Self>) -> Acquire {
        Acquire {
            semaphore: self.clone(),
            id: None,
        }
    }
    fn set_limit(&self, limit: usize) {
        let wakes = {
            let mut s = self.0.lock().expect("provider permits");
            s.limit = limit;
            s.queue
                .iter()
                .take(limit.saturating_sub(s.active))
                .map(|w| w.waker.clone())
                .collect::<Vec<_>>()
        };
        for w in wakes {
            w.wake();
        }
    }
    fn wake_next(&self) {
        let wake = {
            let s = self.0.lock().expect("provider permits");
            (s.active < s.limit)
                .then(|| s.queue.front().map(|w| w.waker.clone()))
                .flatten()
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }
}
struct Acquire {
    semaphore: Arc<Semaphore>,
    id: Option<u64>,
}
struct Permit(Arc<Semaphore>);
impl Future for Acquire {
    type Output = Permit;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Permit> {
        let semaphore = self.semaphore.clone();
        let mut s = semaphore.0.lock().expect("provider permits");
        if self.id.is_none() {
            if s.active < s.limit && s.queue.is_empty() {
                s.active += 1;
                return Poll::Ready(Permit(semaphore.clone()));
            }
            let id = s.next_id;
            s.next_id = s.next_id.wrapping_add(1);
            s.queue.push_back(Waiter {
                id,
                waker: cx.waker().clone(),
            });
            self.id = Some(id);
        }
        let id = self.id.expect("registered waiter");
        if s.active < s.limit && s.queue.front().is_some_and(|w| w.id == id) {
            s.queue.pop_front();
            s.active += 1;
            self.id = None;
            drop(s);
            semaphore.wake_next();
            Poll::Ready(Permit(semaphore))
        } else {
            if let Some(waiter) = s.queue.iter_mut().find(|w| w.id == id) {
                waiter.waker = cx.waker().clone();
            }
            Poll::Pending
        }
    }
}
impl Drop for Acquire {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.semaphore
                .0
                .lock()
                .expect("provider permits")
                .queue
                .retain(|w| w.id != id);
            self.semaphore.wake_next();
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        {
            let mut s = self.0.0.lock().expect("provider permits");
            debug_assert!(s.active > 0);
            s.active -= 1;
        }
        self.0.wake_next();
    }
}

/// One registry per engine, shared by initial analysis, chat and connection/model calls.
/// Cloned/wrapped providers MUST reuse this registry rather than create a cap per job.
pub struct ProviderLimits {
    gates: HashMap<ProviderId, Arc<Semaphore>>,
}
impl Default for ProviderLimits {
    fn default() -> Self {
        Self {
            gates: [
                ProviderId::Anthropic,
                ProviderId::OpenAi,
                ProviderId::OpenRouter,
            ]
            .into_iter()
            .map(|id| (id, Arc::new(Semaphore::new())))
            .collect(),
        }
    }
}
impl ProviderLimits {
    /// Existing calls finish normally; a lower cap blocks new admission until they drain.
    pub fn set(&self, provider: ProviderId, limit: usize) -> Result<(), InvalidConcurrency> {
        if !(1..=MAX_CONCURRENCY).contains(&limit) {
            return Err(InvalidConcurrency);
        }
        self.gates[&provider].set_limit(limit);
        Ok(())
    }
    pub fn get(&self, provider: ProviderId) -> usize {
        self.gates[&provider]
            .0
            .lock()
            .expect("provider permits")
            .limit
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryEvent {
    Queued {
        provider: ProviderId,
        attempt: u8,
    },
    Started {
        provider: ProviderId,
        attempt: u8,
    },
    Waiting {
        provider: ProviderId,
        next_attempt: u8,
        delay: Duration,
    },
}
pub type RetryObserver = Arc<dyn Fn(RetryEvent) + Send + Sync>;

#[async_trait]
pub trait RetryRuntime: Send + Sync {
    async fn wait(&self, delay: Duration);
    /// Random multiplier in thousandths, bounded again by the retry policy.
    fn jitter_permille(&self) -> u16;
}
pub struct SystemRetryRuntime;
#[async_trait]
impl RetryRuntime for SystemRetryRuntime {
    async fn wait(&self, delay: Duration) {
        futures_timer::Delay::new(delay).await;
    }
    fn jitter_permille(&self) -> u16 {
        800 + (uuid::Uuid::now_v7().as_u128() % 401) as u16
    }
}

/// Retry-After is a minimum, never shortened by jitter. Impractically distant
/// retry dates are surfaced for explicit recovery rather than waited on or retried early.
pub fn retry_delay(error: &AiError, retry: u8, jitter_permille: u16) -> Option<Duration> {
    if !(1..=MAX_RETRIES).contains(&retry) {
        return None;
    }
    let retry_after = match error {
        AiError::RateLimited { retry_after } => *retry_after,
        AiError::Network => None,
        AiError::Server { status } if (500..=599).contains(status) => None,
        _ => return None,
    };
    let delay =
        Duration::from_millis((1u64 << (retry - 1)) * u64::from(jitter_permille.clamp(800, 1200)))
            .max(retry_after.unwrap_or_default());
    (delay <= MAX_AUTO_WAIT).then_some(delay)
}

#[derive(Clone)]
pub struct LimitedProvider {
    provider: Arc<dyn AiProvider>,
    limits: Arc<ProviderLimits>,
    runtime: Arc<dyn RetryRuntime>,
    observer: RetryObserver,
}
impl LimitedProvider {
    pub fn new(provider: Arc<dyn AiProvider>, limits: Arc<ProviderLimits>) -> Self {
        Self {
            provider,
            limits,
            runtime: Arc::new(SystemRetryRuntime),
            observer: Arc::new(|_| {}),
        }
    }
    pub fn with_runtime(mut self, runtime: Arc<dyn RetryRuntime>) -> Self {
        self.runtime = runtime;
        self
    }
    /// A per-job observer can capture the caller's job identity without putting it in provider input.
    pub fn with_observer(mut self, observer: RetryObserver) -> Self {
        self.observer = observer;
        self
    }
    async fn run<T, F, Fut>(&self, mut operation: F) -> Result<T, AiError>
    where
        T: Send,
        F: FnMut() -> Fut + Send,
        Fut: Future<Output = Result<T, AiError>> + Send,
    {
        let provider = self.id();
        for attempt in 1..=MAX_RETRIES + 1 {
            (self.observer)(RetryEvent::Queued { provider, attempt });
            let permit = self.limits.gates[&provider].acquire().await;
            (self.observer)(RetryEvent::Started { provider, attempt });
            let result = operation().await;
            drop(permit); // A backoff wait never consumes network concurrency.
            match result {
                Ok(value) => return Ok(value),
                Err(error) => {
                    let Some(delay) = retry_delay(&error, attempt, self.runtime.jitter_permille())
                    else {
                        return Err(error);
                    };
                    (self.observer)(RetryEvent::Waiting {
                        provider,
                        next_attempt: attempt + 1,
                        delay,
                    });
                    self.runtime.wait(delay).await;
                }
            }
        }
        unreachable!("bounded attempts always return")
    }
}
#[async_trait]
impl AiProvider for LimitedProvider {
    fn id(&self) -> ProviderId {
        self.provider.id()
    }
    async fn complete(&self, request: AiRequest, key: SecretString) -> Result<AiResponse, AiError> {
        request.validate()?;
        if key.expose_secret().trim().is_empty() {
            return Err(AiError::Auth);
        }
        let response = self
            .run(|| self.provider.complete(request.clone(), key.clone()))
            .await?;
        response.validate()?;
        Ok(response)
    }
    async fn list_models(&self, key: SecretString) -> Result<Vec<String>, AiError> {
        if key.expose_secret().trim().is_empty() {
            return Err(AiError::Auth);
        }
        self.run(|| self.provider.list_models(key.clone())).await
    }
}

#[cfg(test)]
#[path = "limiter_tests.rs"]
mod tests;
