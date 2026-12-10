//! Deterministic offline adapter for unit tests and the `test-support` feature.
//! Scripts contain synthetic content only. Credentials are checked for presence, never retained.
use super::provider::*;
use async_trait::async_trait;
use secrecy::ExposeSecret;
use std::{collections::VecDeque, sync::Mutex};

#[derive(Clone, Debug)]
pub enum MockStep {
    Complete {
        expected: AiRequest,
        result: Result<AiResponse, AiError>,
    },
    Models(Result<Vec<String>, AiError>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Complete,
    ListModels,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub operation: Operation,
    pub credential_supplied: bool,
    pub message_count: usize,
}

#[derive(Default)]
struct State {
    steps: VecDeque<MockStep>,
    calls: Vec<Invocation>,
    mismatches: usize,
}

pub struct MockProvider {
    id: ProviderId,
    state: Mutex<State>,
}

impl MockProvider {
    pub fn new(id: ProviderId, steps: impl IntoIterator<Item = MockStep>) -> Self {
        Self {
            id,
            state: Mutex::new(State {
                steps: steps.into_iter().collect(),
                ..State::default()
            }),
        }
    }
    pub fn invocations(&self) -> Vec<Invocation> {
        self.state.lock().unwrap().calls.clone()
    }
    pub fn remaining(&self) -> usize {
        self.state.lock().unwrap().steps.len()
    }
    pub fn mismatches(&self) -> usize {
        self.state.lock().unwrap().mismatches
    }

    fn record(
        &self,
        operation: Operation,
        key: &SecretString,
        message_count: usize,
    ) -> Result<(), AiError> {
        let credential_supplied = !key.expose_secret().trim().is_empty();
        self.state.lock().unwrap().calls.push(Invocation {
            operation,
            credential_supplied,
            message_count,
        });
        if credential_supplied {
            Ok(())
        } else {
            Err(AiError::Auth)
        }
    }
    fn mismatch(state: &mut State) -> AiError {
        state.mismatches += 1;
        AiError::InvalidResponse(ResponseProblem::UnexpectedShape)
    }
}

#[async_trait]
impl AiProvider for MockProvider {
    fn id(&self) -> ProviderId {
        self.id
    }
    async fn complete(&self, request: AiRequest, key: SecretString) -> Result<AiResponse, AiError> {
        self.record(Operation::Complete, &key, request.messages.len())?;
        request.validate()?;
        let mut state = self.state.lock().unwrap();
        match state.steps.pop_front() {
            Some(MockStep::Complete { expected, result }) if expected == request => {
                let response = result?;
                response.validate()?;
                Ok(response)
            }
            _ => Err(Self::mismatch(&mut state)),
        }
    }
    async fn list_models(&self, key: SecretString) -> Result<Vec<String>, AiError> {
        self.record(Operation::ListModels, &key, 0)?;
        let mut state = self.state.lock().unwrap();
        match state.steps.pop_front() {
            Some(MockStep::Models(result)) => result,
            _ => Err(Self::mismatch(&mut state)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_executor::block_on;
    use std::{sync::Arc, time::Duration};

    fn request() -> AiRequest {
        AiRequest {
            model: "test-model".into(),
            system: "Private system instructions".into(),
            messages: vec![AiMessage {
                role: MessageRole::User,
                text: "Private generated transcript".into(),
            }],
            json_schema: Some(
                serde_json::json!({"type":"object","properties":{"cuts":{"type":"array"}}}),
            ),
            max_output_tokens: 100,
        }
    }
    fn response() -> AiResponse {
        AiResponse {
            text: "{\"cuts\":[]}".into(),
            input_tokens: 12,
            output_tokens: 4,
        }
    }
    fn key() -> SecretString {
        SecretString::from("synthetic-test-secret".to_owned())
    }

    #[test]
    fn modules_use_trait_objects_for_models_and_completion_without_network() {
        let mock = Arc::new(MockProvider::new(
            ProviderId::Anthropic,
            [
                MockStep::Models(Ok(vec!["test-model".into()])),
                MockStep::Complete {
                    expected: request(),
                    result: Ok(response()),
                },
            ],
        ));
        let provider: Arc<dyn AiProvider> = mock.clone();
        assert_eq!(provider.id(), ProviderId::Anthropic);
        assert_eq!(
            block_on(provider.list_models(key())).unwrap(),
            ["test-model"]
        );
        let answer = block_on(provider.complete(request(), key())).unwrap();
        assert_eq!(answer, response());
        assert_eq!(answer.total_tokens(), 16);
        assert_eq!(mock.remaining(), 0);
        assert_eq!(mock.mismatches(), 0);
        assert_eq!(
            mock.invocations(),
            [
                Invocation {
                    operation: Operation::ListModels,
                    credential_supplied: true,
                    message_count: 0
                },
                Invocation {
                    operation: Operation::Complete,
                    credential_supplied: true,
                    message_count: 1
                },
            ]
        );
    }

    #[test]
    fn failures_and_retry_after_are_preserved_without_automatic_retries() {
        for error in [
            AiError::Auth,
            AiError::InsufficientCredit,
            AiError::RateLimited {
                retry_after: Some(Duration::from_secs(12)),
            },
            AiError::RateLimited { retry_after: None },
            AiError::Server { status: 503 },
            AiError::Network,
            AiError::Cancelled,
            AiError::InvalidResponse(ResponseProblem::Truncated),
        ] {
            let mock = MockProvider::new(
                ProviderId::OpenAi,
                [MockStep::Complete {
                    expected: request(),
                    result: Err(error.clone()),
                }],
            );
            assert_eq!(block_on(mock.complete(request(), key())), Err(error));
            assert_eq!(mock.invocations().len(), 1);
            assert_eq!(mock.remaining(), 0);
        }
    }

    #[test]
    fn missing_credentials_and_bad_requests_do_not_consume_scripted_response() {
        let mock = MockProvider::new(
            ProviderId::OpenRouter,
            [MockStep::Complete {
                expected: request(),
                result: Ok(response()),
            }],
        );
        assert_eq!(
            block_on(mock.complete(request(), SecretString::from(" "))),
            Err(AiError::Auth)
        );
        let mut bad = request();
        bad.max_output_tokens = 0;
        assert_eq!(
            block_on(mock.complete(bad, key())),
            Err(AiError::InvalidRequest(RequestProblem::OutputLimit))
        );
        assert_eq!(mock.remaining(), 1);
        assert_eq!(
            block_on(mock.complete(request(), key())).unwrap(),
            response()
        );
        assert!(!mock.invocations()[0].credential_supplied);
    }

    #[test]
    fn mismatched_or_exhausted_scripts_fail_instead_of_inventing_answers() {
        let mock = MockProvider::new(
            ProviderId::OpenAi,
            [MockStep::Complete {
                expected: request(),
                result: Ok(response()),
            }],
        );
        let mut different = request();
        different.messages[0].text = "Another piece".into();
        assert_eq!(
            block_on(mock.complete(different, key())),
            Err(AiError::InvalidResponse(ResponseProblem::UnexpectedShape))
        );
        assert!(block_on(mock.list_models(key())).is_err());
        assert_eq!(mock.mismatches(), 2);
        let empty = AiResponse {
            text: "  ".into(),
            ..response()
        };
        let mock = MockProvider::new(
            ProviderId::Anthropic,
            [MockStep::Complete {
                expected: request(),
                result: Ok(empty),
            }],
        );
        assert_eq!(
            block_on(mock.complete(request(), key())),
            Err(AiError::InvalidResponse(ResponseProblem::MissingContent))
        );
    }

    #[test]
    fn debug_and_errors_never_include_keys_or_content() {
        let req = request();
        let answer = AiResponse {
            text: "Private response content".into(),
            ..response()
        };
        let rendered = format!(
            "{req:?} {:?} {answer:?} {:?} {:?}",
            req.messages[0],
            key(),
            AiError::InvalidResponse(ResponseProblem::InvalidJson)
        );
        for private in [
            "Private",
            "synthetic-test-secret",
            "test-model",
            "properties",
            "cuts",
        ] {
            assert!(!rendered.contains(private), "Debug leaked private content");
        }
        assert_eq!(
            AiResponse {
                text: "ok".into(),
                input_tokens: u32::MAX,
                output_tokens: u32::MAX
            }
            .total_tokens(),
            u64::from(u32::MAX) * 2
        );
    }

    #[test]
    fn requests_and_responses_have_bounded_shape_checks() {
        let mut req = request();
        req.model = "bad\nmodel".into();
        assert_eq!(
            req.validate(),
            Err(AiError::InvalidRequest(RequestProblem::Model))
        );
        req = request();
        req.messages.clear();
        assert_eq!(
            req.validate(),
            Err(AiError::InvalidRequest(RequestProblem::Messages))
        );
        req = request();
        req.messages[0].text = "a".repeat(MAX_INPUT_BYTES + 1);
        assert_eq!(
            req.validate(),
            Err(AiError::InvalidRequest(RequestProblem::InputSize))
        );
        req = request();
        req.json_schema = Some(serde_json::json!([]));
        assert_eq!(
            req.validate(),
            Err(AiError::InvalidRequest(RequestProblem::Schema))
        );
        let answer = AiResponse {
            text: "a".repeat(MAX_RESPONSE_BYTES + 1),
            ..response()
        };
        assert_eq!(
            answer.validate(),
            Err(AiError::InvalidResponse(ResponseProblem::TooLarge))
        );
    }
}
