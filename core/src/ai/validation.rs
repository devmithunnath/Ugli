//! Advisory validation and one bounded format repair. No project mutation or implicit retries.
use super::{
    cut_analysis::{PieceAnalysis, SentenceRole, protection},
    provider::{
        AiError, AiMessage, AiProvider, AiRequest, AiResponse, MessageRole, ResponseProblem,
        SecretString,
    },
    schemas::{AnalysisDecision, AnalysisReason, parse_cut_analysis},
};
use crate::{
    cutlist::CutList,
    model::{
        piece::Piece,
        source::Source,
        word::{Sentence, Word},
    },
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DroppedDecisions {
    pub unknown: usize,
    pub context: usize,
    pub protected: usize,
    pub duplicate: usize,
    pub invalid_reference: usize,
}

/// The validated response remains bound to the exact request snapshot. A later mapper
/// must recheck the current transcript and protections immediately before atomic commit.
#[derive(Clone, Debug)]
pub struct ValidatedAnalysis {
    pub(crate) context: PieceAnalysis,
    pub(crate) decisions: Vec<AnalysisDecision>,
    pub dropped: DroppedDecisions,
}
impl ValidatedAnalysis {
    pub fn decisions(&self) -> &[AnalysisDecision] {
        &self.decisions
    }
    /// Recheck after waiting on a provider; cuts may have been restored, locked or resized.
    /// On a changed transcript, return an error rather than reinterpret old sentence numbers.
    pub fn revalidate(
        &self,
        source: &Source,
        piece: &Piece,
        sentences: &[Sentence],
        words: &[Word],
        cuts: &CutList,
    ) -> Result<Self, AiError> {
        if !self
            .context
            .matches_transcript(source, piece, sentences, words)
            || cuts.source_duration(source.id) != Some(source.duration)
        {
            return Err(AiError::InvalidResponse(ResponseProblem::StaleContext));
        }
        let mut result = self.clone();
        result.decisions.retain(|decision| {
            let sentence = &result
                .context
                .sentences
                .iter()
                .find(|s| s.sentence.number == decision.sentence())
                .expect("validated number")
                .sentence;
            if protection(cuts, sentence).is_some() {
                result.dropped.protected += 1;
                false
            } else {
                true
            }
        });
        // A retained counterpart must still be intact, including at its edges.
        for decision in &mut result.decisions {
            if let Some(number) = decision.kept_sentence() {
                let sentence = &result
                    .context
                    .sentences
                    .iter()
                    .find(|s| s.sentence.number == number)
                    .expect("validated reference")
                    .sentence;
                if cuts
                    .find_by_range(source.id, sentence.range)
                    .iter()
                    .any(|c| c.proposes_removal())
                {
                    decision.clear_kept_sentence();
                    result.dropped.invalid_reference += 1;
                }
            }
        }
        Ok(result)
    }
}

/// Shape validation rejects the whole response; semantic validation drops individual
/// out-of-scope/protected/duplicate proposals and records counts, never response text.
pub fn validate_answer(context: &PieceAnalysis, text: &str) -> Result<ValidatedAnalysis, AiError> {
    let parsed = parse_cut_analysis(text)?;
    let scope: BTreeMap<_, _> = context
        .sentences
        .iter()
        .map(|s| (s.sentence.number, s))
        .collect();
    let mut dropped = DroppedDecisions::default();
    let mut seen = BTreeSet::new();
    let mut decisions = Vec::new();
    for decision in parsed {
        let Some(sentence) = scope.get(&decision.sentence()) else {
            dropped.unknown += 1;
            continue;
        };
        if sentence.role != SentenceRole::Decide {
            dropped.context += 1;
            continue;
        }
        if sentence.state.is_some() {
            dropped.protected += 1;
            continue;
        }
        if !seen.insert(decision.sentence()) {
            dropped.duplicate += 1;
            continue;
        }
        decisions.push(decision);
    }
    for decision in &mut decisions {
        if let Some(number) = decision.kept_sentence()
            && (number == decision.sentence()
                || !scope.contains_key(&number)
                || seen.contains(&number)
                || decision.reason() == AnalysisReason::OffTopic)
        {
            // Missing/invalid comparison context doesn't authorize cutting anything else.
            decision.clear_kept_sentence();
            dropped.invalid_reference += 1;
        }
    }
    Ok(ValidatedAnalysis {
        context: context.clone(),
        decisions,
        dropped,
    })
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct AnalysisUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}
impl AnalysisUsage {
    fn add(&mut self, response: &AiResponse) {
        self.input_tokens += u64::from(response.input_tokens);
        self.output_tokens += u64::from(response.output_tokens);
    }
}
#[derive(Debug)]
pub struct AnalysisResult {
    pub validated: ValidatedAnalysis,
    pub usage: AnalysisUsage,
    pub attempts: u8,
}
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct AnalysisFailure {
    pub error: AiError,
    pub usage: AnalysisUsage,
    pub attempts: u8,
}

/// The malformed answer is deliberately NOT copied into the next request. Re-answer
/// from the same original bounded input, with a fixed format reminder; no new scope.
pub fn repair_request(context: &PieceAnalysis) -> Result<AiRequest, AiError> {
    let mut request = context.request().clone();
    request.messages.push(AiMessage { role:MessageRole::User,text:
        "Return only one valid JSON object matching the provided cut_analysis_v1 schema for the original request. No Markdown, commentary or extra fields. Decide only on eligible decide sentences; preserve all protected sentences. If no cuts are appropriate, return {\"decisions\":[]}.".into() });
    request.validate()?;
    Ok(request)
}

/// Caller owns consent, remaining budget, provider concurrency and cancellation scope.
/// A successful format repair is still advisory and requires current-state validation.
pub async fn analyze_piece(
    provider: &dyn AiProvider,
    context: &PieceAnalysis,
    key: &SecretString,
) -> Result<AnalysisResult, AnalysisFailure> {
    let mut usage = AnalysisUsage::default();
    let mut request = context.request().clone();
    for attempt in 1..=2 {
        let response = provider
            .complete(request, key.clone())
            .await
            .map_err(|error| AnalysisFailure {
                error,
                usage,
                attempts: attempt,
            })?;
        usage.add(&response);
        let result = response
            .validate()
            .and_then(|()| validate_answer(context, &response.text));
        match result {
            Ok(validated) => {
                return Ok(AnalysisResult {
                    validated,
                    usage,
                    attempts: attempt,
                });
            }
            Err(error) => {
                let repairable = matches!(
                    error,
                    AiError::InvalidResponse(
                        ResponseProblem::InvalidJson
                            | ResponseProblem::UnexpectedShape
                            | ResponseProblem::MissingContent
                    )
                );
                if attempt == 2 || !repairable {
                    return Err(AnalysisFailure {
                        error,
                        usage,
                        attempts: attempt,
                    });
                }
                request = repair_request(context).map_err(|error| AnalysisFailure {
                    error,
                    usage,
                    attempts: attempt,
                })?;
            }
        }
    }
    unreachable!("bounded attempts always return")
}

#[cfg(test)]
#[path = "validation_tests.rs"]
mod tests;
