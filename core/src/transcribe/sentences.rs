use crate::{
    model::{
        SourceId,
        source::Source,
        word::{Sentence, Word},
    },
    time::{FLICKS_PER_SECOND, TimeRange},
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    /// Sentence indices refer to this globally source-ordered list.
    pub words: Vec<Word>,
    pub sentences: Vec<Sentence>,
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SentenceError {
    #[error("The transcript source order is invalid.")]
    InvalidSources,
    #[error("The transcript contains invalid words or timing.")]
    InvalidWords,
    #[error("The transcript has too many sentences.")]
    TooManySentences,
}

/// Rebuild after result arrival or source reorder. Unready source ranges break
/// sentences so progressive results never imply continuous text across a gap.
/// The state writer emits SentencesRenumbered when this projection changes.
pub fn build(
    sources: &[Source],
    words: &[Word],
    unready: &[(SourceId, TimeRange)],
) -> Result<Transcript, SentenceError> {
    let mut source_map = HashMap::new();
    let mut orders = HashSet::new();
    for source in sources {
        source
            .validate()
            .map_err(|_| SentenceError::InvalidSources)?;
        if source_map
            .insert(source.id, (source.order, source.duration))
            .is_some()
            || !orders.insert(source.order)
        {
            return Err(SentenceError::InvalidSources);
        }
    }
    let mut gaps: HashMap<SourceId, Vec<TimeRange>> = HashMap::new();
    for &(source_id, range) in unready {
        let (_, duration) = source_map
            .get(&source_id)
            .ok_or(SentenceError::InvalidSources)?;
        if range.end() > *duration {
            return Err(SentenceError::InvalidWords);
        }
        gaps.entry(source_id).or_default().push(range);
    }
    for ranges in gaps.values_mut() {
        ranges.sort_by_key(|range| range.start());
    }
    let mut words = words.to_vec();
    for word in &mut words {
        let &(order, duration) = source_map
            .get(&word.source_id)
            .ok_or(SentenceError::InvalidSources)?;
        if word.text.trim().is_empty() || word.range.end() > duration {
            return Err(SentenceError::InvalidWords);
        }
        word.piece.source_order = order;
    }
    words.sort_by_key(|word| {
        (
            word.piece.source_order,
            word.range.start(),
            word.range.end(),
        )
    });
    if words.windows(2).any(|pair| {
        pair[0].source_id == pair[1].source_id && pair[0].range.end() > pair[1].range.start()
    }) {
        return Err(SentenceError::InvalidWords);
    }
    let mut sentences = Vec::new();
    let mut start = 0;
    for index in 0..words.len() {
        let current = &words[index];
        let next = words.get(index + 1);
        let end = next.is_none_or(|next| {
            current.source_id != next.source_id
                || terminal_punctuation(&current.text)
                || (index - start + 1 > 25
                    && next.range.start().0 - current.range.end().0 > FLICKS_PER_SECOND * 7 / 10)
                || gaps.get(&current.source_id).is_some_and(|ranges| {
                    ranges.iter().any(|range| {
                        range.start() < next.range.start() && range.end() > current.range.end()
                    })
                })
        });
        if end {
            let number =
                u32::try_from(sentences.len() + 1).map_err(|_| SentenceError::TooManySentences)?;
            sentences.push(
                Sentence::from_words(number, &words, start, index + 1)
                    .map_err(|_| SentenceError::InvalidWords)?,
            );
            start = index + 1;
        }
    }
    Ok(Transcript { words, sentences })
}

fn terminal_punctuation(text: &str) -> bool {
    text.trim_end()
        .trim_end_matches(['"', '\'', '”', '’', ')', ']', '}'])
        .ends_with(['.', '?', '!'])
}
