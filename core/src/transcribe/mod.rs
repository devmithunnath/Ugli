//! Host-neutral async speech boundary. Results always use source time, never
//! piece-relative time; the Swift adapter adds the requested offset exactly once.
pub mod headless;
pub mod installation;
pub mod parakeet;
pub mod regional;
pub mod sentences;
pub mod stitch;
pub mod versions;
pub mod whisper;
use futures_util::future::{AbortHandle, AbortRegistration, Abortable};
use std::{
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct TranscribeRequest {
    pub audio_path: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
    pub locale: String,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct WordTiming {
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub speaker: Option<u8>,
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = None))]
    pub confidence_permille: Option<u16>,
    pub text: String,
    pub start_flicks: i64,
    pub end_flicks: i64,
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "ffi", derive(uniffi::Error))]
pub enum TranscribeError {
    #[error("The local speech engine hasn't been registered.")]
    NotRegistered,
    #[error("The local speech engine is already registered.")]
    AlreadyRegistered,
    #[error("Activate the offline speech model before transcribing.")]
    ModelMissing,
    #[error("This transcription language isn't supported.")]
    UnsupportedLocale,
    #[error("The prepared audio couldn't be read.")]
    AudioUnreadable,
    #[error("The requested transcription range is invalid.")]
    InvalidRange,
    #[error("Transcription returned invalid word timing.")]
    InvalidResult,
    #[error("Transcription was cancelled.")]
    Cancelled,
    #[error("Transcription failed. Try this section again.")]
    Other,
}

#[cfg(feature = "ffi")]
impl From<uniffi::UnexpectedUniFFICallbackError> for TranscribeError {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Self {
        // A host bug or unrecognized Swift error must not panic Rust or expose
        // a provider message, local audio path or other private diagnostic.
        Self::Other
    }
}

#[cfg_attr(feature = "ffi", uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait Transcriber: Send + Sync {
    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError>;
    fn engine_id(&self) -> String;
}

/// A single-use job token. UniFFI does not propagate Swift Task cancellation;
/// callers explicitly cancel this token, including before the first async poll.
#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct TranscriptionCancellation {
    handle: AbortHandle,
    registration: Mutex<Option<AbortRegistration>>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl TranscriptionCancellation {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new() -> Arc<Self> {
        let (handle, registration) = AbortHandle::new_pair();
        Arc::new(Self {
            handle,
            registration: Mutex::new(Some(registration)),
        })
    }
    pub fn cancel(&self) {
        self.handle.abort();
    }
}

#[derive(Default)]
pub struct TranscriptionHost(OnceLock<Arc<dyn Transcriber>>);
impl TranscriptionHost {
    /// Registration is immutable for a session, so active jobs cannot silently
    /// switch engines. Retain the callback for the host/session lifetime.
    pub fn register(&self, transcriber: Arc<dyn Transcriber>) -> Result<(), TranscribeError> {
        self.0
            .set(transcriber)
            .map_err(|_| TranscribeError::AlreadyRegistered)
    }
    pub fn engine_id(&self) -> Option<String> {
        self.0.get().map(|host| host.engine_id())
    }
    pub async fn transcribe(
        &self,
        request: TranscribeRequest,
        cancellation: &TranscriptionCancellation,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        if cancellation.handle.is_aborted() {
            return Err(TranscribeError::Cancelled);
        }
        if request.start_flicks < 0 || request.end_flicks <= request.start_flicks {
            return Err(TranscribeError::InvalidRange);
        }
        if !Path::new(&request.audio_path).is_absolute() {
            return Err(TranscribeError::AudioUnreadable);
        }
        if !crate::settings::setup_languages().iter().any(|l| {
            l.code == request.locale || l.locale.as_deref() == Some(request.locale.as_str())
        }) {
            return Err(TranscribeError::UnsupportedLocale);
        }
        let host = self.0.get().ok_or(TranscribeError::NotRegistered)?;
        let start = request.start_flicks;
        let end = request.end_flicks;
        let registration = cancellation
            .registration
            .lock()
            .map_err(|_| TranscribeError::Other)?
            .take()
            .ok_or(TranscribeError::Other)?;
        // Aborting wakes this future and drops the foreign callback future. Its
        // UniFFI drop hook cancels the Swift Task and releases its FFI handle.
        let words = Abortable::new(host.transcribe(request), registration)
            .await
            .map_err(|_| TranscribeError::Cancelled)??;
        let mut previous = start;
        for word in &words {
            if word.text.trim().is_empty()
                || word.start_flicks < previous
                || word.end_flicks <= word.start_flicks
                || word.end_flicks > end
            {
                return Err(TranscribeError::InvalidResult);
            }
            previous = word.end_flicks;
        }
        Ok(words)
    }
}
