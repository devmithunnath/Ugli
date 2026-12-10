//! Refine ASR timing protection where independently quiet audio overlaps a
//! stretched word. Wholly quiet recognized words stay completely protected.
use crate::{
    audio::silence::{SilenceMap, WINDOW_FLICKS},
    model::{SourceId, word::Word},
    time::{FLICKS_PER_SECOND as S, Time, TimeRange},
};

/// Margin kept around detected audible onset/offset so soft leading/trailing
/// consonants (h, s, f, t) are never clipped when trimming stretched ASR bounds.
const CONSONANT_CUSHION_WINDOWS: usize = 4; // 40ms

fn is_audible_edge(levels: &[f32], index: usize, threshold_db: f32) -> bool {
    let v = levels[index];
    if !v.is_finite() || v <= threshold_db {
        return false;
    }
    let start = index.saturating_sub(2);
    let end = (index + 2).min(levels.len() - 1);
    (start..=end)
        .filter(|&i| levels[i].is_finite() && levels[i] > threshold_db)
        .count()
        >= 2
}

pub fn refine(words: &[Word], source: SourceId, map: &SilenceMap) -> Vec<Word> {
    words
        .iter()
        .flat_map(|word| {
            let unchanged = || vec![word.clone()];
            if word.source_id != source || word.range.duration().0 < S * 3 / 10 {
                return unchanged();
            }
            let first = (word.range.start().0 / WINDOW_FLICKS).max(0) as usize;
            let last = (word.range.end().0 / WINDOW_FLICKS).max(0) as usize;
            let Some(levels) = map.loudness_dbfs.get(first..last) else {
                return unchanged();
            };
            if levels.is_empty() {
                return unchanged();
            }
            let audible_count = levels
                .iter()
                .filter(|db| db.is_finite() && **db > map.speech_level_dbfs - 14.0)
                .count();
            if audible_count < 3 {
                // Wholly quiet recognized word stays completely protected.
                return unchanged();
            }
            let peak = levels
                .iter()
                .copied()
                .filter(|db| db.is_finite())
                .fold(f32::NEG_INFINITY, f32::max);
            if !peak.is_finite() {
                return unchanged();
            }

            // 1. Trim stretched leading and trailing dead silence on word edges
            // (e.g. Apple SpeechAnalyzer stretching a word start 0.5-1.5s into preceding silence).
            let edge_quiet_db = (peak - 18.0).min(map.speech_level_dbfs - 16.0);
            let mut trimmed_start = word.range.start();
            let mut trimmed_end = word.range.end();
            if let (Some(first_loud), Some(last_loud)) = (
                (0..levels.len()).find(|&i| is_audible_edge(levels, i, edge_quiet_db)),
                (0..levels.len())
                    .rev()
                    .find(|&i| is_audible_edge(levels, i, edge_quiet_db)),
            ) {
                let lead_cut = first_loud.saturating_sub(CONSONANT_CUSHION_WINDOWS);
                let lead_time = Time((first + lead_cut) as i64 * WINDOW_FLICKS);
                let lead_overlaps_silence = map
                    .ranges
                    .iter()
                    .any(|q| q.start() < lead_time && q.end() > word.range.start());
                if (lead_cut >= 8 || (lead_cut >= 5 && lead_overlaps_silence))
                    && lead_time > trimmed_start
                    && lead_time < trimmed_end
                {
                    trimmed_start = lead_time;
                }

                let trail_keep = (last_loud + 1 + CONSONANT_CUSHION_WINDOWS).min(levels.len());
                let trail_cut = levels.len().saturating_sub(trail_keep);
                let trail_time = Time((first + trail_keep) as i64 * WINDOW_FLICKS);
                let trail_overlaps_silence = map
                    .ranges
                    .iter()
                    .any(|q| q.start() < word.range.end() && q.end() > trail_time);
                if (trail_cut >= 8 || (trail_cut >= 5 && trail_overlaps_silence))
                    && trail_time > trimmed_start
                    && trail_time < trimmed_end
                {
                    trimmed_end = trail_time;
                }
            }

            let Ok(base_range) = TimeRange::new(trimmed_start, trimmed_end) else {
                return unchanged();
            };
            let mut protected = vec![base_range];

            // 2. Preserve strict internal-silence release for very long stretched words (>= 1.0s)
            // only when strong acoustic contrast (>= 24 dB below peak) is present.
            if word.range.duration().0 >= S
                && levels
                    .iter()
                    .filter(|db| db.is_finite() && **db > map.speech_level_dbfs - 10.0)
                    .count()
                    >= 10
            {
                for quiet in &map.ranges {
                    let start = quiet.start().max(base_range.start());
                    let end = quiet.end().min(base_range.end());
                    if end.0 - start.0 < S / 2 {
                        continue;
                    }
                    let a = (start.0 / WINDOW_FLICKS) as usize;
                    let b = (end.0 / WINDOW_FLICKS) as usize;
                    let Some(segment) = map.loudness_dbfs.get(a..b) else {
                        continue;
                    };
                    // A room-tone candidate alone is insufficient. Require at least
                    // 95% of its windows 24dB below audible content in this same word.
                    if segment.is_empty()
                        || segment
                            .iter()
                            .filter(|db| db.is_finite() && **db <= peak - 24.0)
                            .count()
                            * 100
                            < segment.len() * 95
                    {
                        continue;
                    }
                    protected = protected
                        .into_iter()
                        .flat_map(|range| {
                            if end <= range.start() || start >= range.end() {
                                return vec![range];
                            }
                            let mut parts = vec![];
                            if let Ok(left) =
                                TimeRange::new(range.start(), start.max(range.start()))
                            {
                                parts.push(left);
                            }
                            if let Ok(right) = TimeRange::new(end.min(range.end()), range.end()) {
                                parts.push(right);
                            }
                            parts
                        })
                        .collect();
                }
            }
            if protected.is_empty() {
                return unchanged();
            }
            protected
                .into_iter()
                .map(|range| {
                    let mut result = word.clone();
                    result.range = TimeRange::new(Time(range.start().0), Time(range.end().0))
                        .expect("positive protection");
                    result
                })
                .collect()
        })
        .collect()
}

/// Compute a clean, acoustically snapped cut range for a contiguous span of words
/// `words[from_idx..=to_idx]` on `source` so short fillers (e.g. `"um"`, `"so"`) are
/// removed completely—including early onsets or trailing vowels that ASR timestamps
/// stopped short of—while strictly protecting adjacent kept words.
pub fn acoustic_word_cut_range(
    source: &crate::model::source::Source,
    words: &[Word],
    from_idx: usize,
    to_idx: usize,
    audio: Option<&SilenceMap>,
) -> Option<TimeRange> {
    if from_idx > to_idx || to_idx >= words.len() {
        return None;
    }
    let first_word = &words[from_idx];
    let last_word = &words[to_idx];
    if first_word.source_id != source.id || last_word.source_id != source.id {
        return None;
    }
    let raw_start = first_word.range.start();
    let raw_end = last_word.range.end().min(source.duration);
    if raw_end <= raw_start {
        return None;
    }

    let prev_word = words[..from_idx]
        .iter()
        .rev()
        .find(|w| w.source_id == source.id);
    let next_word = words[to_idx + 1..]
        .iter()
        .find(|w| w.source_id == source.id);

    let map = audio.filter(|m| !m.loudness_dbfs.is_empty());

    let prev_kept_end = match (prev_word, map) {
        (Some(prev), Some(m)) => refine(std::slice::from_ref(prev), source.id, m)
            .into_iter()
            .map(|w| w.range.end())
            .max()
            .unwrap_or(prev.range.end()),
        (Some(prev), None) => prev.range.end(),
        (None, _) => Time::ZERO,
    };
    let next_kept_start = match (next_word, map) {
        (Some(next), Some(m)) => refine(std::slice::from_ref(next), source.id, m)
            .into_iter()
            .map(|w| w.range.start())
            .min()
            .unwrap_or(next.range.start()),
        (Some(next), None) => next.range.start(),
        (None, _) => source.duration,
    };

    // Keep up to 50ms of consonant breathing room on adjacent kept words (or half the gap if tightly packed).
    let max_neighbor_pad = S * 50 / 1000;
    let left_guard = if prev_word.is_some() {
        let gap = raw_start.0.saturating_sub(prev_kept_end.0).max(0);
        Time(prev_kept_end.0 + (gap / 2).min(max_neighbor_pad)).min(raw_start)
    } else {
        Time::ZERO
    };
    let right_guard = if next_word.is_some() {
        let gap = next_kept_start.0.saturating_sub(raw_end.0).max(0);
        Time(
            next_kept_start
                .0
                .saturating_sub((gap / 2).min(max_neighbor_pad)),
        )
        .max(raw_end)
        .min(source.duration)
    } else {
        source.duration
    };

    let Some(map) = map else {
        return TimeRange::new(raw_start, raw_end).ok();
    };

    let levels = &map.loudness_dbfs;
    let len = levels.len();
    let word_first = ((raw_start.0 / WINDOW_FLICKS).max(0) as usize).min(len.saturating_sub(1));
    let word_last = (((raw_end.0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(0) as usize).min(len);
    let left_guard_win = ((left_guard.0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(0) as usize;
    let right_guard_win = ((right_guard.0 / WINDOW_FLICKS).max(0) as usize).min(len);

    let word_peak = levels
        .get(word_first..word_last)
        .into_iter()
        .flatten()
        .copied()
        .filter(|db| db.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    // Treat soft fricatives ('s', 'f') and trailing vowel decays ('oo', 'mm') as part of the removed word.
    let quiet_db = if word_peak.is_finite() {
        (word_peak - 20.0).min(map.speech_level_dbfs - 15.0)
    } else {
        map.speech_level_dbfs - 15.0
    };
    let is_audible = |idx: usize| -> bool {
        levels
            .get(idx)
            .is_some_and(|db| db.is_finite() && *db > quiet_db)
    };

    // 1. Scan backward up to 250ms to include any early onset (e.g. 's' in 'so') ASR missed.
    let min_back_win = word_first.saturating_sub(25).max(left_guard_win);
    let mut start_win = word_first;
    while start_win > min_back_win {
        let prev = start_win - 1;
        if is_audible(prev) || (prev > min_back_win && is_audible(prev - 1)) {
            start_win = prev;
        } else {
            break;
        }
    }
    // Step into a quiet valley up to 30ms before onset so the cut edge doesn't click on a consonant.
    let valley_low = start_win.saturating_sub(3).max(left_guard_win);
    let mut best_start = start_win;
    let mut best_start_db = levels.get(start_win).copied().unwrap_or(0.0);
    for idx in (valley_low..=start_win).rev() {
        if let Some(&db) = levels.get(idx)
            && db.is_finite()
            && db < best_start_db
        {
            best_start_db = db;
            best_start = idx;
        }
    }

    // 2. Scan forward up to 400ms to include any spoken tail (e.g. '-oo' in 'so', '-mm' in 'um')
    //    that Whisper/Apple ASR cut off early, stopping as soon as 20ms of quiet room tone appears.
    let max_fwd_win = (word_last + 40).min(right_guard_win);
    let mut end_win = word_last;
    while end_win < max_fwd_win {
        if is_audible(end_win)
            || (end_win + 1 < max_fwd_win && is_audible(end_win + 1))
            || (end_win + 2 < max_fwd_win && end_win < word_last + 15 && is_audible(end_win + 2))
        {
            end_win += 1;
        } else {
            break;
        }
    }
    // Step into a quiet valley up to 30ms after offset so the tail fades completely out.
    let valley_high = (end_win + 3).min(right_guard_win);
    let mut best_end = end_win;
    let mut best_end_db = levels
        .get(end_win.saturating_sub(1))
        .copied()
        .unwrap_or(0.0);
    for idx in end_win..=valley_high {
        let probe = idx.min(len.saturating_sub(1));
        if let Some(&db) = levels.get(probe)
            && db.is_finite()
            && db < best_end_db
        {
            best_end_db = db;
            best_end = idx;
        }
    }

    let raw_cut_start = Time((best_start as i64) * WINDOW_FLICKS).clamp(left_guard, raw_start);
    let raw_cut_end = Time((best_end as i64) * WINDOW_FLICKS).clamp(raw_end, right_guard);

    // Prefer outward frame alignment within neighbor guards so frame quantization never re-exposes the filler.
    let start_aligned = raw_cut_start
        .floor_to_frame(source.frame_rate)
        .ok()
        .filter(|&t| t >= left_guard)
        .or_else(|| {
            raw_cut_start
                .ceil_to_frame(source.frame_rate)
                .ok()
                .filter(|&t| t < raw_cut_end)
        })
        .unwrap_or(raw_cut_start);
    let end_aligned = raw_cut_end
        .ceil_to_frame(source.frame_rate)
        .ok()
        .filter(|&t| t <= right_guard)
        .or_else(|| {
            raw_cut_end
                .floor_to_frame(source.frame_rate)
                .ok()
                .filter(|&t| t > start_aligned)
        })
        .unwrap_or(raw_cut_end);

    let frame_flicks = source.frame_rate.frame_duration().0;
    let range = TimeRange::new(start_aligned, end_aligned).ok()?;
    if range.duration().0 >= frame_flicks {
        Some(range)
    } else {
        TimeRange::new(raw_start, raw_end)
            .ok()
            .filter(|r| r.duration().0 >= frame_flicks)
    }
}

/// Tightens stretched ASR word boundaries in place against the 10ms loudness envelope
/// so Whisper words that absorbed leading/trailing dead air shrink back to real spoken
/// onset/offset (while keeping a 40ms consonant cushion on both sides).
pub fn tighten_words_in_place(words: &mut [Word], source: SourceId, map: &SilenceMap) {
    if map.loudness_dbfs.is_empty() {
        return;
    }
    for word in words.iter_mut() {
        if word.source_id != source {
            continue;
        }
        let refined = refine(std::slice::from_ref(word), source, map);
        let Some(first) = refined.first() else {
            continue;
        };
        let Some(last) = refined.last() else {
            continue;
        };
        if let Ok(tight) = TimeRange::new(first.range.start(), last.range.end()) {
            word.range = tight;
        }
    }
}
