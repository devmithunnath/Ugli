//! Plan an atomic cut transaction from validated sentence decisions. The state writer
//! must call with its latest snapshot and commit in that same serialized turn.
use super::{
    provider::AiError,
    validation::{DroppedDecisions, ValidatedAnalysis},
};
use crate::{
    audio::silence::SilenceMap,
    cutlist::{CutError, CutList},
    history::{CutDelta, Transaction},
    model::{
        cut::{Cut, CutOrigin, RetainedContext},
        piece::Piece,
        source::Source,
        word::{Sentence, Word},
    },
    rules::{Rules, edges},
};
use std::fmt;

pub struct AnalysisPlan {
    pub cuts: CutList,
    pub transaction: Transaction,
    pub dropped: DroppedDecisions,
    pub too_short: usize,
    pub history_protected: usize,
}
impl fmt::Debug for AnalysisPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalysisPlan")
            .field("changes", &self.transaction.changes().len())
            .field("dropped", &self.dropped)
            .field("too_short", &self.too_short)
            .field("history_protected", &self.history_protected)
            .finish()
    }
}
#[derive(Debug, thiserror::Error)]
pub enum MappingError {
    #[error(transparent)]
    Response(#[from] AiError),
    #[error("The current cut list or cleanup settings are inconsistent.")]
    InvalidState,
}
impl From<CutError> for MappingError {
    fn from(_: CutError) -> Self {
        Self::InvalidState
    }
}

/// History reservations include both applied and redoable target/ranges. An incoming
/// decision may not overwrite them, even while a review action is temporarily undone.
/// AIC-05 must append this transaction to the Initial processing aggregate, not record
/// a separate history step for each streamed piece. No provider calls occur here.
#[allow(clippy::too_many_arguments)]
pub fn plan_cuts<'a>(
    answer: &ValidatedAnalysis,
    source: &Source,
    piece: &Piece,
    sentences: &[Sentence],
    words: &[Word],
    current: &CutList,
    rules: &Rules,
    audio: Option<&SilenceMap>,
    reservations: impl IntoIterator<Item = &'a Cut>,
) -> Result<AnalysisPlan, MappingError> {
    current.validate()?;
    if rules.safety_gap < crate::time::Time::ZERO || rules.minimum_cut <= crate::time::Time::ZERO {
        return Err(MappingError::InvalidState);
    }
    let validated = answer.revalidate(source, piece, sentences, words, current)?;
    let reservations: Vec<_> = reservations
        .into_iter()
        .filter(|c| c.source_id == source.id)
        .collect();
    let mut candidate = current.clone();
    let mut too_short = 0;
    let mut history_protected = 0;
    let scope: std::collections::BTreeMap<_, _> = validated
        .context
        .sentences
        .iter()
        .map(|s| (s.sentence.number, s))
        .collect();
    let mut decisions = validated.decisions.clone();
    decisions.sort_by_key(|d| d.sentence());
    for decision in decisions {
        let sentence = &scope[&decision.sentence()].sentence;
        if reservations
            .iter()
            .any(|c| c.range.overlaps(sentence.range))
        {
            history_protected += 1;
            continue;
        }
        let Some(range) = edges::clean(source, sentence.range, false, rules, audio, words) else {
            too_short += 1;
            continue;
        };
        // A merge can reach a reserved range beyond the incoming sentence itself.
        if candidate.find_by_range(source.id, range).iter().any(|old| {
            reservations
                .iter()
                .any(|r| r.id == old.id || r.range.overlaps(old.range))
        }) {
            history_protected += 1;
            continue;
        }
        let mut cut = Cut::new(
            source.id,
            range,
            decision.reason().cut_reason(),
            CutOrigin::Ai,
            decision.confidence(),
        );
        cut.note = decision.note().map(str::to_owned);
        cut.prompt_version = Some(decision.prompt_version().into());
        cut.retained_context = decision.kept_sentence().map(|n| RetainedContext {
            source_id: source.id,
            range: scope[&n].sentence.range,
        });
        candidate.add(cut)?;
    }
    // Merging may absorb a previously retained counterpart via an existing rule cut.
    // Remove that now-inaccurate reference from changed records before publishing.
    let mut corrections = vec![];
    for cut in candidate.all() {
        if current.get(cut.id) == Some(cut) {
            continue;
        }
        if let Some(reference) = &cut.retained_context
            && candidate
                .find_by_range(reference.source_id, reference.range)
                .iter()
                .any(|c| c.proposes_removal())
        {
            let mut after = cut.clone();
            after.retained_context = None;
            corrections.push(CutDelta {
                before: Some(cut.clone()),
                after: Some(after),
            });
        }
    }
    Transaction::new("Validate retained context", corrections)?.apply(&mut candidate, false)?;
    candidate.validate()?;
    let transaction = Transaction::between(
        format!(
            "AI analysis · piece {}.{}",
            u64::from(piece.address.source_order) + 1,
            u64::from(piece.address.index) + 1
        ),
        current,
        &candidate,
    )?;
    Ok(AnalysisPlan {
        cuts: candidate,
        transaction,
        dropped: validated.dropped,
        too_short,
        history_protected,
    })
}
