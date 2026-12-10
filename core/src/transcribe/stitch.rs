use super::{TranscribeError, WordTiming};
use crate::{
    model::{piece::Piece, word::Word},
    time::{Time, TimeRange},
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Ownership uses half-open ranges. A word exactly centered on a join belongs
/// to the right-hand piece. Context words are validated before being filtered.
pub fn stitch_piece(piece: &Piece, timings: &[WordTiming]) -> Result<Vec<Word>, TranscribeError> {
    if !piece.padded.contains_range(piece.owned) {
        return Err(TranscribeError::InvalidResult);
    }
    let mut previous = piece.padded.start();
    let mut words = Vec::new();
    for timing in timings {
        let range = TimeRange::new(Time(timing.start_flicks), Time(timing.end_flicks))
            .map_err(|_| TranscribeError::InvalidResult)?;
        if timing.text.trim().is_empty()
            || !piece.padded.contains_range(range)
            || range.start() < previous
        {
            return Err(TranscribeError::InvalidResult);
        }
        previous = range.end();
        let midpoint = Time(range.start().0 + range.duration().0 / 2);
        if piece.owned.contains(midpoint) {
            words.push(
                Word::new(timing.text.clone(), range, piece.source_id, piece.address)
                    .with_recognition(timing.speaker, timing.confidence_permille),
            );
        }
    }
    Ok(words)
}

/// Pure rebuild from the latest completed result per piece. Arrival order does
/// not affect output; missing/unready pieces may leave gaps. A caller replaces
/// a piece's previous result before rebuilding rather than appending retries.
pub fn stitch_pieces(results: &[(&Piece, &[WordTiming])]) -> Result<Vec<Word>, TranscribeError> {
    let mut ordered = results.to_vec();
    ordered.sort_by_key(|(piece, _)| piece.address);
    let mut addresses = HashSet::new();
    let mut source_orders = HashMap::new();
    let mut sources = BTreeMap::new();
    let mut previous_piece: Option<&Piece> = None;
    let mut words: Vec<Word> = Vec::new();
    for (piece, timings) in ordered {
        if !addresses.insert(piece.address)
            || source_orders
                .insert(piece.source_id, piece.address.source_order)
                .is_some_and(|old| old != piece.address.source_order)
            || sources
                .insert(piece.address.source_order, piece.source_id)
                .is_some_and(|old| old != piece.source_id)
            || previous_piece.is_some_and(|old| {
                old.source_id == piece.source_id && old.owned.end() > piece.owned.start()
            })
        {
            return Err(TranscribeError::InvalidResult);
        }
        let mut incoming = stitch_piece(piece, timings)?;
        if let (Some(last), Some(first)) = (words.last_mut(), incoming.first_mut())
            && last.source_id == first.source_id
            && last.range.end() > first.range.start()
        {
            let overlap = last.range.end().0 - first.range.start().0;
            let shorter = last.range.duration().0.min(first.range.duration().0);
            let intersection = last.range.end().min(first.range.end()).0
                - last.range.start().max(first.range.start()).0;
            if !last.norm.is_empty()
                && last.norm == first.norm
                && intersection >= shorter / 3
                && (last.speaker == first.speaker
                    || last.speaker.is_none()
                    || first.speaker.is_none())
            {
                // Both padded windows recognized the same boundary token straddling the join.
                let mut end = last.range.end().max(first.range.end());
                incoming.remove(0);
                if let Some(next) = incoming.first() {
                    end = end.min(next.range.start());
                }
                last.range = TimeRange::new(last.range.start(), end)
                    .map_err(|_| TranscribeError::InvalidResult)?;
            } else {
                // Preserve the original right start for small jitter. For larger
                // disagreements split the shared interval at the ownership boundary.
                let split = if overlap <= crate::time::FLICKS_PER_SECOND * 80 / 1000
                    && overlap <= shorter / 3
                {
                    first.range.start()
                } else {
                    piece
                        .owned
                        .start()
                        .clamp(first.range.start(), last.range.end())
                };
                last.range = TimeRange::new(last.range.start(), split)
                    .map_err(|_| TranscribeError::InvalidResult)?;
                first.range = TimeRange::new(split, first.range.end())
                    .map_err(|_| TranscribeError::InvalidResult)?;
            }
        }
        words.extend(incoming);
        previous_piece = Some(piece);
    }
    Ok(words)
}
