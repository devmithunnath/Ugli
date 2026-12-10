//! AIP-01: adapters own HTTP mapping; callers own consent, retries and cut validation.
//! Never put credentials in requests, project documents, telemetry or error messages.
use async_trait::async_trait;
pub use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};

pub const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Anthropic,
    OpenAi,
    OpenRouter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
}

/// Text only. System instructions are separate, not a role that transcript text can select.
#[derive(Clone, PartialEq, Eq)]
pub struct AiMessage {
    pub role: MessageRole,
    pub text: String,
}

#[derive(Clone, PartialEq)]
pub struct AiRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<AiMessage>,
    pub json_schema: Option<serde_json::Value>,
    pub max_output_tokens: u32,
}

impl AiRequest {
    /// Bounded, provider-independent checks; adapters must call before network I/O.
    /// Provider-specific model/context limits are still checked by each adapter.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.model.trim().is_empty()
            || self.model.len() > 256
            || self.model.chars().any(char::is_control)
            || self.model != self.model.trim()
        {
            return Err(AiError::InvalidRequest(RequestProblem::Model));
        }
        if self.messages.is_empty() || self.messages.len() > 128 {
            return Err(AiError::InvalidRequest(RequestProblem::Messages));
        }
        if self.max_output_tokens == 0 || self.max_output_tokens > 1_000_000 {
            return Err(AiError::InvalidRequest(RequestProblem::OutputLimit));
        }
        let size = self
            .messages
            .iter()
            .fold(self.system.len(), |size, message| {
                size.saturating_add(message.text.len())
            });
        if size > MAX_INPUT_BYTES {
            return Err(AiError::InvalidRequest(RequestProblem::InputSize));
        }
        if let Some(schema) = &self.json_schema
            && (!schema.is_object()
                || serde_json::to_vec(schema).map_or(true, |bytes| bytes.len() > 256 * 1024))
        {
            return Err(AiError::InvalidRequest(RequestProblem::Schema));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AiResponse {
    pub text: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
}
impl AiResponse {
    /// Check content size. Adapters separately reject malformed/truncated envelopes.
    /// JSON schema and sentence/range checks are a separate AIC-03 responsibility.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.text.trim().is_empty() {
            return Err(AiError::InvalidResponse(ResponseProblem::MissingContent));
        }
        if self.text.len() > MAX_RESPONSE_BYTES {
            return Err(AiError::InvalidResponse(ResponseProblem::TooLarge));
        }
        Ok(())
    }
    pub fn total_tokens(&self) -> u64 {
        u64::from(self.input_tokens) + u64::from(self.output_tokens)
    }
}

// Debug output is deliberately structural: request/response text can contain private transcripts.
impl fmt::Debug for AiMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiMessage")
            .field("role", &self.role)
            .field("text_bytes", &self.text.len())
            .finish()
    }
}
impl fmt::Debug for AiRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiRequest")
            .field("model_bytes", &self.model.len())
            .field("system_bytes", &self.system.len())
            .field("message_count", &self.messages.len())
            .field("has_schema", &self.json_schema.is_some())
            .field("max_output_tokens", &self.max_output_tokens)
            .finish()
    }
}
impl fmt::Debug for AiResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiResponse")
            .field("text_bytes", &self.text.len())
            .field("input_tokens", &self.input_tokens)
            .field("output_tokens", &self.output_tokens)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestProblem {
    Model,
    Messages,
    OutputLimit,
    InputSize,
    Schema,
}

/// Sanitized reason codes only. Never copy provider error bodies into these values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseProblem {
    MissingContent,
    InvalidJson,
    InvalidUsage,
    UnexpectedShape,
    TooLarge,
    Truncated,
    StaleContext,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AiError {
    #[error("The provider rejected the credential.")]
    Auth,
    #[error("The provider account has insufficient credit.")]
    InsufficientCredit,
    #[error("The provider is rate limited.")]
    RateLimited { retry_after: Option<Duration> },
    #[error("The provider returned a server error ({status}).")]
    Server { status: u16 },
    #[error("The provider could not be reached.")]
    Network,
    #[error("The AI request is invalid: {0:?}.")]
    InvalidRequest(RequestProblem),
    #[error("The AI response is invalid: {0:?}.")]
    InvalidResponse(ResponseProblem),
    #[error("The AI request was cancelled.")]
    Cancelled,
}

/// Implementations must not log keys, prompts, transcript, response bodies or authorization headers.
/// `complete` returns advisory text and usage, never mutates a project or commits cuts.
/// No implicit retries: the caller's bounded scheduler owns retry/cancellation policy.
/// Dropping a pending call must abandon its network operation; explicit cancellation maps to Cancelled.
#[async_trait]
pub trait AiProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    async fn complete(&self, request: AiRequest, key: SecretString) -> Result<AiResponse, AiError>;
    async fn list_models(&self, key: SecretString) -> Result<Vec<String>, AiError>;
}
