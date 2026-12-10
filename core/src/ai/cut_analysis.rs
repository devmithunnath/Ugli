//! Bounded transcript requests. Construction does not authorize a provider call or an edit.
use super::{
    provider::{AiError, AiMessage, AiRequest, MAX_INPUT_BYTES, MessageRole},
    schemas::{CUT_ANALYSIS_PROMPT, CUT_ANALYSIS_SCHEMA, MAX_DECISIONS},
};
use crate::{
    cutlist::CutList,
    model::{
        cut::CutStatus,
        piece::Piece,
        source::Source,
        word::{Sentence, Word, validate_sentence_numbers},
    },
    rulebook::Rulebook,
    time::Time,
};
use serde::Serialize;
use std::fmt;

pub const CONTEXT_SENTENCES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SentenceRole {
    Context,
    Decide,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedState {
    Locked,
    KeptByUser,
    UserEdited,
    Accepted,
}

#[derive(Clone)]
pub(crate) struct ScopedSentence {
    pub sentence: Sentence,
    pub words: Vec<Word>,
    pub role: SentenceRole,
    pub state: Option<ProtectedState>,
}

/// Immutable request and the exact transcript snapshot it describes. Keep together until
/// validation/commit; global sentence numbers can change when more transcription arrives.
#[derive(Clone)]
pub struct PieceAnalysis {
    request: AiRequest,
    pub(crate) source: Source,
    pub(crate) piece: Piece,
    pub(crate) sentences: Vec<ScopedSentence>,
}
impl PieceAnalysis {
    pub fn request(&self) -> &AiRequest {
        &self.request
    }
    pub fn decide_count(&self) -> usize {
        self.sentences
            .iter()
            .filter(|s| s.role == SentenceRole::Decide)
            .count()
    }
    pub fn protected_count(&self) -> usize {
        self.sentences.iter().filter(|s| s.state.is_some()).count()
    }
    /// Recheck at commit: later transcription/reordering must not reinterpret old numbers.
    /// Piece processing status may advance, but identity/ownership and referenced text may not.
    pub fn matches_transcript(
        &self,
        source: &Source,
        piece: &Piece,
        sentences: &[Sentence],
        words: &[Word],
    ) -> bool {
        source == &self.source
            && piece.address == self.piece.address
            && piece.source_id == self.piece.source_id
            && piece.owned == self.piece.owned
            && piece.padded == self.piece.padded
            && validate_sentence_numbers(sentences).is_ok()
            && self.sentences.iter().all(|scoped| {
                sentences
                    .get(scoped.sentence.number as usize - 1)
                    .is_some_and(|s| {
                        s == &scoped.sentence
                            && words.get(s.word_start..s.word_end) == Some(scoped.words.as_slice())
                    })
            })
    }
}
impl fmt::Debug for PieceAnalysis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PieceAnalysis")
            .field("request", &self.request)
            .field("sentence_count", &self.sentences.len())
            .field("decide_count", &self.decide_count())
            .finish()
    }
}
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnalysisBuildError {
    #[error("The transcript snapshot is inconsistent. Prepare this section again.")]
    Transcript,
    #[error("The rulebook contains an invalid setting.")]
    Rulebook,
    #[error("This transcript section exceeds the AI request limit.")]
    TooLarge,
    #[error(transparent)]
    Request(#[from] AiError),
}

#[derive(Serialize)]
struct WireRulebook<'a> {
    rules: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_length_seconds: Option<f64>,
}
#[derive(Serialize)]
struct WireSentence {
    n: u32,
    role: SentenceRole,
    text: String,
    pause_before_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<ProtectedState>,
}
#[derive(Serialize)]
struct WireRequest<'a> {
    rulebook: WireRulebook<'a>,
    sentences: Vec<WireSentence>,
}

pub(crate) fn protection(cuts: &CutList, sentence: &Sentence) -> Option<ProtectedState> {
    let overlaps = cuts.find_by_range(sentence.source_id, sentence.range);
    if overlaps.iter().any(|c| c.locked) {
        Some(ProtectedState::Locked)
    } else if overlaps.iter().any(|c| c.status == CutStatus::Undone) {
        Some(ProtectedState::KeptByUser)
    } else if overlaps.iter().any(|c| c.user_edited) {
        Some(ProtectedState::UserEdited)
    } else if overlaps.iter().any(|c| c.status == CutStatus::Approved) {
        Some(ProtectedState::Accepted)
    } else {
        None
    }
}

/// One sentence belongs to the piece of its first stitched word, even across a join.
/// This avoids deciding twice or dropping a sentence whose tail crosses the piece edge.
/// Caller must wait for complete neighboring transcript coverage before building.
/// None means no owned sentences and therefore no paid request is necessary.
#[allow(clippy::too_many_arguments)]
pub fn build_piece_request(
    source: &Source,
    piece: &Piece,
    sentences: &[Sentence],
    words: &[Word],
    cuts: &CutList,
    rulebook: &Rulebook,
    model: &str,
    max_output_tokens: u32,
) -> Result<Option<PieceAnalysis>, AnalysisBuildError> {
    let bad = || AnalysisBuildError::Transcript;
    source.validate().map_err(|_| bad())?;
    validate_sentence_numbers(sentences).map_err(|_| bad())?;
    if piece.source_id != source.id
        || piece.address.source_order != source.order
        || !piece.padded.contains_range(piece.owned)
        || piece.padded.end() > source.duration
        || cuts.source_duration(source.id) != Some(source.duration)
        || sentences
            .windows(2)
            .any(|pair| pair[0].word_end > pair[1].word_start)
    {
        return Err(bad());
    }
    let book = rulebook
        .normalized()
        .map_err(|_| AnalysisBuildError::Rulebook)?;
    let local: Vec<_> = sentences
        .iter()
        .filter(|s| s.source_id == source.id)
        .collect();
    let mut owned = Vec::new();
    for (index, sentence) in local.iter().enumerate() {
        // Reconstruct, so malformed persisted indices/ranges cannot select unrelated text.
        let rebuilt = Sentence::from_words(
            sentence.number,
            words,
            sentence.word_start,
            sentence.word_end,
        )
        .map_err(|_| bad())?;
        if &rebuilt != *sentence
            || sentence.range.end() > source.duration
            || words[sentence.word_start..sentence.word_end]
                .iter()
                .any(|w| w.text.trim().is_empty() || w.piece.source_order != source.order)
            || index > 0 && local[index - 1].range.end() > sentence.range.start()
        {
            return Err(bad());
        }
        let first = &words[sentence.word_start];
        if first.piece == piece.address {
            let center = Time(first.range.start().0 + first.range.duration().0 / 2);
            if !piece.owned.contains(center) {
                return Err(bad());
            }
            owned.push(index);
        }
    }
    let Some(&start) = owned.first() else {
        return Ok(None);
    };
    let end = owned[owned.len() - 1] + 1;
    if end - start != owned.len() {
        return Err(bad());
    }
    if owned.len() > MAX_DECISIONS {
        return Err(AnalysisBuildError::TooLarge);
    }
    let from = start.saturating_sub(CONTEXT_SENTENCES);
    let to = end.saturating_add(CONTEXT_SENTENCES).min(local.len());
    let mut wire = Vec::with_capacity(to - from);
    let mut scoped = Vec::with_capacity(to - from);
    let mut text_bytes = book.ai_rules.len() + CUT_ANALYSIS_PROMPT.len();
    for index in from..to {
        let sentence = local[index];
        let selected = &words[sentence.word_start..sentence.word_end];
        text_bytes = selected.iter().fold(text_bytes, |n, w| {
            n.saturating_add(w.text.len()).saturating_add(1)
        });
        if text_bytes > MAX_INPUT_BYTES {
            return Err(AnalysisBuildError::TooLarge);
        }
        let role = if (start..end).contains(&index) {
            SentenceRole::Decide
        } else {
            SentenceRole::Context
        };
        let state = protection(cuts, sentence);
        let previous_end = if index == 0 {
            Time::ZERO
        } else {
            local[index - 1].range.end()
        };
        wire.push(WireSentence {
            n: sentence.number,
            role,
            text: selected
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            pause_before_s: Time(sentence.range.start().0 - previous_end.0).as_seconds_f64(),
            state,
        });
        scoped.push(ScopedSentence {
            sentence: sentence.clone(),
            words: selected.to_vec(),
            role,
            state,
        });
    }
    let payload = WireRequest {
        rulebook: WireRulebook {
            rules: &book.ai_rules,
            target_length_seconds: book.target_length_flicks.map(|v| Time(v).as_seconds_f64()),
        },
        sentences: wire,
    };
    let text = serde_json::to_string(&payload).map_err(|_| bad())?;
    let request = AiRequest {
        model: model.into(),
        system: CUT_ANALYSIS_PROMPT.into(),
        messages: vec![AiMessage {
            role: MessageRole::User,
            text,
        }],
        json_schema: Some(serde_json::from_str(CUT_ANALYSIS_SCHEMA).map_err(|_| bad())?),
        max_output_tokens,
    };
    request.validate()?;
    Ok(Some(PieceAnalysis {
        request,
        source: source.clone(),
        piece: piece.clone(),
        sentences: scoped,
    }))
}
