use super::{ModelError, SourceId, piece::PieceAddress};
use crate::time::TimeRange;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u8>,
    #[serde(default)]
    pub filler: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_permille: Option<u16>,
    pub text: String,
    pub norm: String,
    pub range: TimeRange,
    pub source_id: SourceId,
    pub piece: PieceAddress,
}
impl Word {
    pub fn word_id(&self) -> String {
        self.id.clone().unwrap_or_else(|| {
            format!(
                "w{}-{}",
                self.source_id.as_uuid().simple(),
                self.range.start().0
            )
        })
    }
    pub fn with_recognition(mut self, speaker: Option<u8>, confidence: Option<u16>) -> Self {
        self.speaker = speaker;
        self.confidence_permille = confidence;
        self
    }
    pub fn new(text: String, range: TimeRange, source_id: SourceId, piece: PieceAddress) -> Self {
        let norm: String = text
            .chars()
            .flat_map(char::to_lowercase)
            .filter(|c| c.is_alphanumeric())
            .collect();
        Self {
            id: Some(format!(
                "w{}-{}-{:016x}",
                source_id.as_uuid().simple(),
                range.start().0,
                norm.bytes()
                    .fold(0xcbf29ce484222325_u64, |hash, b| (hash ^ u64::from(b))
                        .wrapping_mul(0x100000001b3))
            )),
            speaker: None,
            confidence_permille: None,
            filler: false,
            text,
            norm,
            range,
            source_id,
            piece,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sentence {
    pub number: u32,
    pub source_id: SourceId,
    pub word_start: usize,
    pub word_end: usize,
    pub range: TimeRange,
}
impl Sentence {
    pub fn from_words(
        number: u32,
        words: &[Word],
        word_start: usize,
        word_end: usize,
    ) -> Result<Self, ModelError> {
        let selected = words
            .get(word_start..word_end)
            .filter(|s| !s.is_empty())
            .ok_or(ModelError::Invalid("empty or invalid sentence word range"))?;
        let first = &selected[0];
        let last = &selected[selected.len() - 1];
        if number == 0
            || selected.iter().any(|w| w.source_id != first.source_id)
            || selected
                .windows(2)
                .any(|p| p[0].range.end() > p[1].range.start())
        {
            return Err(ModelError::Invalid(
                "sentence must be numbered, ordered and within one source",
            ));
        }
        let range = TimeRange::new(first.range.start(), last.range.end())
            .map_err(|_| ModelError::Invalid("invalid sentence range"))?;
        Ok(Self {
            number,
            source_id: first.source_id,
            word_start,
            word_end,
            range,
        })
    }
}
pub fn validate_sentence_numbers(sentences: &[Sentence]) -> Result<(), ModelError> {
    if sentences
        .iter()
        .enumerate()
        .any(|(index, sentence)| u32::try_from(index + 1).ok() != Some(sentence.number))
    {
        return Err(ModelError::Invalid(
            "sentence numbers must be continuous from one in source order",
        ));
    }
    Ok(())
}
