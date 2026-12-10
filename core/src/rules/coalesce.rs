//! Smart cleanup around automatic cuts so silence islands never flash between
//! adjacent cuts (for example a Retake immediately followed by a Pause or dead air).
use super::{Rules, speech_edges};
use crate::{
    audio::silence::{SilenceMap, WINDOW_FLICKS},
    cutlist::CutList,
    model::{
        CutId,
        cut::{CutReason, CutStatus},
        source::Source,
        word::Word,
    },
    time::{FLICKS_PER_SECOND as FPS, Time, TimeRange},
};
use std::collections::HashSet;

/// Kept islands shorter than 120 ms stranded between two adjacent cuts produce
/// audible micro-stutters (e.g., a 0.1s `"It's"` sliver) and are absorbed cleanly
/// when neither bounding cut is protected/frozen.
pub const MIN_KEPT_ISLAND_FLICKS: i64 = FPS * 120 / 1000;
/// Maximum duration of a single isolated word fragment eligible for micro-island
/// absorption so legitimate full words are never swallowed.
const MAX_MICRO_FRAGMENT_WORD_FLICKS: i64 = FPS * 150 / 1000;

/// Returns true if `gap` is a tiny (`<= 120 ms`) micro-stutter island containing
/// at most one tiny orphaned word sliver (`<= 150 ms`) and no sustained speech.
fn is_absorbable_micro_island(
    gap: TimeRange,
    kept_speech: &[TimeRange],
    audio: Option<&SilenceMap>,
) -> bool {
    if gap.duration().0 > MIN_KEPT_ISLAND_FLICKS {
        return false;
    }
    if has_sustained_speech(gap, audio) {
        return false;
    }
    let overlapping: Vec<&TimeRange> = kept_speech.iter().filter(|w| w.overlaps(gap)).collect();
    if overlapping.is_empty() {
        return true;
    }
    overlapping.len() == 1 && overlapping[0].duration().0 <= MAX_MICRO_FRAGMENT_WORD_FLICKS
}

/// Returns true if `range` contains sustained loud untranscribed speech (>= 250ms
/// above `speech_level_dbfs - 8 dB`) when an audio map is available. Brief breaths,
/// exhales, or word-decay tails right after a deleted take return false so adjacent
/// cuts bridge cleanly without leaving dead-air flash frames.
fn has_sustained_speech(range: TimeRange, audio: Option<&SilenceMap>) -> bool {
    let Some(map) = audio else {
        return false;
    };
    if map.loudness_dbfs.is_empty() {
        return false;
    }
    let a = ((range.start().0 / WINDOW_FLICKS).max(0) as usize).saturating_add(5);
    let b =
        (((range.end().0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(0) as usize).saturating_sub(4);
    let len = map.loudness_dbfs.len();
    if a >= b || a >= len {
        return false;
    }
    let slice = &map.loudness_dbfs[a..b.min(len)];
    let has_vad = map.vad_speech_prob.len() == len
        && map.vad_speech_prob.iter().copied().fold(0.0f32, f32::max)
            >= crate::audio::vad::MIN_PEAK_PROB_FOR_HUMAN_SPEECH;
    let loud_threshold = map.speech_level_dbfs - 8.0;
    let loud_windows = slice
        .iter()
        .enumerate()
        .filter(|(offset, db)| {
            let loud = db.is_finite() && **db >= loud_threshold;
            if has_vad {
                loud && map.vad_speech_prob[a + *offset] >= 0.30
            } else {
                loud
            }
        })
        .count();
    loud_windows >= 25
}

/// Check whether `range` contains zero kept speech and is acoustically quiet
/// (used when extending a cut into standalone silence with no adjacent cut on the other side).
fn is_quiet_gap(
    range: TimeRange,
    audio: Option<&SilenceMap>,
    kept_speech: &[TimeRange],
    allow_leading_decay: bool,
    allow_trailing_onset: bool,
) -> bool {
    if kept_speech.iter().any(|w| w.overlaps(range)) {
        return false;
    }
    let Some(map) = audio else {
        return range.duration().0 <= FPS * 35 / 100;
    };
    if map.loudness_dbfs.is_empty() {
        return range.duration().0 <= FPS * 35 / 100
            || map.ranges.iter().any(|s| {
                s.start().0 <= range.start().0 + FPS / 4 && s.end().0 >= range.end().0 - FPS / 4
            });
    }
    let mut a = (range.start().0 / WINDOW_FLICKS).max(0) as usize;
    let mut b = ((range.end().0 + WINDOW_FLICKS - 1) / WINDOW_FLICKS).max(0) as usize;
    if allow_leading_decay {
        a = a.saturating_add(6); // ignore up to 60ms decay tail of the deleted word
    }
    if allow_trailing_onset {
        b = b.saturating_sub(5); // ignore up to 50ms onset right before a deleted word
    }
    let len = map.loudness_dbfs.len();
    if a >= b || a >= len {
        return true;
    }
    let slice = &map.loudness_dbfs[a..b.min(len)];
    if slice.is_empty() {
        return true;
    }
    let quiet_threshold = map.speech_level_dbfs - 14.0;
    let has_vad = map.vad_speech_prob.len() == len
        && map.vad_speech_prob.iter().copied().fold(0.0f32, f32::max)
            >= crate::audio::vad::MIN_PEAK_PROB_FOR_HUMAN_SPEECH;
    let quiet_windows = slice
        .iter()
        .enumerate()
        .filter(|(offset, db)| {
            if !db.is_finite() || **db < quiet_threshold {
                return true;
            }
            if has_vad {
                let p = map.vad_speech_prob[a + *offset];
                p < 0.20 && **db < map.speech_level_dbfs - 3.0
            } else {
                false
            }
        })
        .count();
    quiet_windows * 100 >= slice.len() * 85
}

fn refined_speech_ranges(
    source: &Source,
    words: &[Word],
    audio: Option<&SilenceMap>,
) -> Vec<TimeRange> {
    let mut ranges: Vec<TimeRange> = if let Some(map) = audio {
        speech_edges::refine(words, source.id, map)
            .into_iter()
            .filter(|w| w.source_id == source.id)
            .map(|w| w.range)
            .collect()
    } else {
        words
            .iter()
            .filter(|w| w.source_id == source.id)
            .map(|w| w.range)
            .collect()
    };
    ranges.sort_by_key(|r| r.start());
    ranges
}

/// Filter out words that are already substantially covered (>= 50%) by an active
/// non-Pause cut so a deleted word's trailing 30-80ms rounding tail never blocks
/// silence bridging between that cut and the next pause/cut.
fn kept_speech_ranges(all_speech: &[TimeRange], cuts: &CutList, source: &Source) -> Vec<TimeRange> {
    let active_cuts: Vec<TimeRange> = cuts
        .for_source(source.id)
        .iter()
        .filter(|c| c.status != CutStatus::Undone && c.reason != CutReason::Pause)
        .map(|c| c.range)
        .collect();
    all_speech
        .iter()
        .copied()
        .filter(|w| {
            let covered: i64 = active_cuts
                .iter()
                .filter_map(|c| {
                    let s = w.start().max(c.start());
                    let e = w.end().min(c.end());
                    (e > s).then_some(e.0 - s.0)
                })
                .sum();
            covered * 2 < w.duration().0
        })
        .collect()
}

/// Build an accurate post-coalesce cut note reflecting the true merged/expanded duration
/// instead of leaving a stale pre-coalesce duration string (e.g. `"0.50s pause"` on a 1.54s cut).
fn build_coalesced_note(
    reason: CutReason,
    existing_note: &str,
    old_range: TimeRange,
    new_range: TimeRange,
) -> Option<String> {
    let old_dur = old_range.duration().0;
    let new_dur = new_range.duration().0;
    if new_dur == old_dur {
        return None;
    }
    let new_sec = new_dur as f64 / FPS as f64;
    if reason == CutReason::Pause {
        return Some(format!("{new_sec:.2}s pause (coalesced adjacent silence)."));
    }
    let trimmed = existing_note.trim();
    let has_leading_dur = trimmed
        .split_once(' ')
        .and_then(|(tok, _)| tok.strip_suffix('s'))
        .is_some_and(|n| !n.is_empty() && n.parse::<f64>().is_ok());
    if !has_leading_dur && (new_dur - old_dur).abs() < FPS * 50 / 1000 {
        return None;
    }
    if trimmed.is_empty() {
        return Some(format!(
            "{new_sec:.2}s cut (coalesced with adjacent silence)."
        ));
    }
    let base = trimmed
        .split(" (expanded to ")
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches('.');
    Some(format!(
        "{base} (expanded to {new_sec:.2}s with adjacent silence)."
    ))
}

fn update_coalesced_cut(cuts: &mut CutList, id: CutId, new_range: TimeRange) {
    let Some(existing) = cuts.get(id).cloned() else {
        return;
    };
    if cuts.set_auto_range(id, new_range).is_ok()
        && let Some(note) = build_coalesced_note(
            existing.reason,
            existing.note.as_deref().unwrap_or(""),
            existing.range,
            new_range,
        )
    {
        let _ = cuts.set_auto_note(id, note);
    }
}

/// Absorb dead silence and orphaned unprotected Pause cuts adjacent to unprotected
/// Retake / Filler / OffTopic cuts, and merge adjacent unprotected cuts separated
/// only by wordless silence so playback never stutters through silent flash frames.
///
/// Never modifies any protected cut (locked, approved, undone, or user-edited).
pub fn absorb_adjacent_silence(
    source: &Source,
    cuts: &mut CutList,
    words: &[Word],
    audio: Option<&SilenceMap>,
    rules: &Rules,
) {
    let empty_frozen = HashSet::new();
    absorb_adjacent_silence_with_frozen(source, cuts, words, audio, rules, &empty_frozen);
}

/// Same as [`absorb_adjacent_silence`], additionally fencing `frozen` cut IDs so live
/// recording Stop / commit merges never enlarge, absorb, or move frozen suggestions (`P1-8`).
pub fn absorb_adjacent_silence_with_frozen(
    source: &Source,
    cuts: &mut CutList,
    words: &[Word],
    audio: Option<&SilenceMap>,
    rules: &Rules,
    frozen: &HashSet<CutId>,
) {
    // Without either timed words or an audio loudness map we cannot distinguish
    // wordless silence from speech, so never merge cuts blindly.
    if words.iter().all(|w| w.source_id != source.id) && audio.is_none() {
        return;
    }
    let is_immovable = |c: &crate::model::cut::Cut| c.is_protected() || frozen.contains(&c.id);
    let all_speech = refined_speech_ranges(source, words, audio);
    let kept_speech = kept_speech_ranges(&all_speech, cuts, source);
    let lead_margin = rules.safety_gap.0.clamp(0, FPS * 80 / 1000);
    let tail_margin = (rules.pause_left.0 / 2)
        .max(rules.safety_gap.0)
        .clamp(0, FPS * 120 / 1000);

    // Pass 1: Extend unprotected non-Pause cuts (Retake / Filler / OffTopic) cleanly
    // through trailing silence (and leading silence when adjacent to clip start, an
    // unprotected Pause cut, or excess dead air) while absorbing orphaned Pause cuts.
    let non_pause_ids: Vec<_> = cuts
        .for_source(source.id)
        .iter()
        .filter(|c| !is_immovable(c) && c.reason != CutReason::Pause)
        .map(|c| c.id)
        .collect();

    for id in non_pause_ids {
        let Some(cut) = cuts.get(id).cloned() else {
            continue;
        };
        if is_immovable(&cut) {
            continue;
        }

        // --- Trailing absorption (after cut.range.end()) ---
        let next_speech = kept_speech
            .iter()
            .find(|w| w.start() >= cut.range.end() && !w.overlaps(cut.range))
            .map(|w| w.start());
        let mut target_end = match next_speech {
            Some(next_start) => Time(next_start.0.saturating_sub(lead_margin))
                .floor_to_frame(source.frame_rate)
                .unwrap_or(cut.range.end()),
            None => source
                .duration
                .floor_to_frame(source.frame_rate)
                .unwrap_or(source.duration),
        };
        // Clamp to any blocking cut (protected/frozen cut or non-Pause cut) after cut.range.end().
        for other in cuts.for_source(source.id) {
            if other.id == id || other.range.start() < cut.range.end() {
                continue;
            }
            if is_immovable(other) || other.reason != CutReason::Pause {
                target_end = target_end.min(other.range.start());
            }
        }
        // Check for unprotected Pause cuts immediately following cut.range.end() (before next_speech / blockers).
        let absorbable_pauses: Vec<_> = cuts
            .for_source(source.id)
            .iter()
            .filter(|o| {
                o.id != id
                    && !is_immovable(o)
                    && o.reason == CutReason::Pause
                    && o.range.start() >= cut.range.end()
                    && next_speech.is_none_or(|ns| o.range.start() < ns)
                    && !cuts.for_source(source.id).iter().any(|b| {
                        b.id != id
                            && b.id != o.id
                            && (is_immovable(b) || b.reason != CutReason::Pause)
                            && b.range.start() >= cut.range.end()
                            && b.range.start() < o.range.end()
                    })
                    && !kept_speech
                        .iter()
                        .any(|w| w.start() >= cut.range.end() && w.start() < o.range.end())
            })
            .map(|o| (o.id, o.range))
            .collect();

        // If an adjacent unprotected Pause cut ends slightly further than target_end (e.g. Tight
        // preset pause_left/2 < lead_margin), extend final_end to include the full Pause cut
        // rather than aborting the merge and leaving a silent gap!
        let mut final_end = target_end;
        for &(_, prange) in &absorbable_pauses {
            if prange.end() > final_end && next_speech.is_none_or(|ns| prange.end() <= ns) {
                final_end = prange.end();
            }
        }

        if final_end > cut.range.end()
            && let Ok(gap) = TimeRange::new(cut.range.end(), final_end)
        {
            let allowed = if !absorbable_pauses.is_empty() {
                // Bridging into an already-detected Pause cut: allow unless sustained loud speech exists
                // in the tiny pre-pause gap.
                let pre_pause_ok = TimeRange::new(cut.range.end(), absorbable_pauses[0].1.start())
                    .map_or(true, |g| {
                        !kept_speech.iter().any(|w| w.overlaps(g))
                            && !has_sustained_speech(g, audio)
                    });
                let post_pause_ok = absorbable_pauses
                    .last()
                    .and_then(|&(_, pr)| TimeRange::new(pr.end(), final_end).ok())
                    .is_none_or(|g| is_quiet_gap(g, audio, &kept_speech, false, false));
                pre_pause_ok && post_pause_ok
            } else {
                is_quiet_gap(gap, audio, &kept_speech, true, false)
            };

            if allowed && let Ok(new_range) = TimeRange::new(cut.range.start(), final_end) {
                for &(pid, _) in &absorbable_pauses {
                    let _ = cuts.remove(pid);
                }
                update_coalesced_cut(cuts, id, new_range);
            }
        }

        // --- Leading absorption (before cut.range.start()) ---
        let Some(cut) = cuts.get(id).cloned() else {
            continue;
        };
        let prev_speech = kept_speech
            .iter()
            .rev()
            .find(|w| w.end() <= cut.range.start() && !w.overlaps(cut.range))
            .map(|w| w.end());
        let leading_pauses: Vec<_> = cuts
            .for_source(source.id)
            .iter()
            .filter(|o| {
                o.id != id
                    && !is_immovable(o)
                    && o.reason == CutReason::Pause
                    && o.range.end() <= cut.range.start()
                    && prev_speech.is_none_or(|pe| o.range.start() >= pe)
                    && !cuts.for_source(source.id).iter().any(|b| {
                        b.id != id
                            && b.id != o.id
                            && (is_immovable(b) || b.reason != CutReason::Pause)
                            && b.range.end() <= cut.range.start()
                            && b.range.end() > o.range.start()
                    })
                    && !kept_speech
                        .iter()
                        .any(|w| w.end() <= cut.range.start() && w.end() > o.range.start())
            })
            .map(|o| (o.id, o.range))
            .collect();

        let remaining_after = next_speech
            .map(|ns| ns.0.saturating_sub(cut.range.end().0).max(0))
            .unwrap_or(0);
        let candidate_start = match prev_speech {
            None => Some(Time::ZERO),
            Some(prev_end) => {
                let before_gap = cut.range.start().0.saturating_sub(prev_end.0).max(0);
                let excess_threshold = rules.pause_left.0.max(FPS * 200 / 1000);
                if !leading_pauses.is_empty() || before_gap + remaining_after > excess_threshold {
                    let mut start = Time(prev_end.0.saturating_add(tail_margin))
                        .ceil_to_frame(source.frame_rate)
                        .unwrap_or(cut.range.start());
                    if let Some(&(_, first_pause)) = leading_pauses.first() {
                        start = start.min(first_pause.start());
                    }
                    Some(start)
                } else {
                    None
                }
            }
        };

        if let Some(mut target_start) = candidate_start {
            for other in cuts.for_source(source.id) {
                if other.id == id || other.range.end() > cut.range.start() {
                    continue;
                }
                if is_immovable(other) || other.reason != CutReason::Pause {
                    target_start = target_start.max(other.range.end());
                }
            }
            if target_start < cut.range.start()
                && let Ok(gap) = TimeRange::new(target_start, cut.range.start())
            {
                let absorbable: Vec<_> = leading_pauses
                    .into_iter()
                    .filter(|&(_, pr)| pr.start() >= target_start)
                    .collect();
                let allowed = if !absorbable.is_empty() {
                    let post_pause_ok = absorbable
                        .last()
                        .and_then(|&(_, pr)| TimeRange::new(pr.end(), cut.range.start()).ok())
                        .is_none_or(|g| {
                            !kept_speech.iter().any(|w| w.overlaps(g))
                                && !has_sustained_speech(g, audio)
                        });
                    let pre_pause_ok = TimeRange::new(target_start, absorbable[0].1.start())
                        .map_or(true, |g| is_quiet_gap(g, audio, &kept_speech, false, false));
                    pre_pause_ok && post_pause_ok
                } else {
                    is_quiet_gap(gap, audio, &kept_speech, false, true)
                };
                if allowed && let Ok(new_range) = TimeRange::new(target_start, cut.range.end()) {
                    for &(pid, _) in &absorbable {
                        let _ = cuts.remove(pid);
                    }
                    update_coalesced_cut(cuts, id, new_range);
                }
            }
        }
    }

    // Pass 2: Bridge ANY remaining wordless silent islands (up to 1.5s) AND tiny
    // <= 120ms micro-stutter islands (e.g. a 0.1s `"It's"` sliver stranded between two
    // unprotected cuts) so playback never produces flash frames or micro-stutters.
    loop {
        let kept_now = kept_speech_ranges(&all_speech, cuts, source);
        let snapshot: Vec<_> = cuts.for_source(source.id).to_vec();
        let mut changed = false;
        for pair in snapshot.windows(2) {
            let (left, right) = (&pair[0], &pair[1]);
            if is_immovable(left) || is_immovable(right) {
                continue;
            }
            let Ok(gap) = TimeRange::new(left.range.end(), right.range.start()) else {
                continue;
            };
            let wordless_silent_gap = gap.duration().0 <= FPS * 15 / 10
                && !kept_now.iter().any(|w| w.overlaps(gap))
                && !has_sustained_speech(gap, audio);
            let micro_island_gap = is_absorbable_micro_island(gap, &kept_now, audio);
            if !wordless_silent_gap && !micro_island_gap {
                continue;
            }
            if right.reason == CutReason::Pause {
                if let Ok(merged) = TimeRange::new(left.range.start(), right.range.end()) {
                    let _ = cuts.remove(right.id);
                    update_coalesced_cut(cuts, left.id, merged);
                    changed = true;
                    break;
                }
            } else if left.reason == CutReason::Pause {
                if let Ok(merged) = TimeRange::new(left.range.start(), right.range.end()) {
                    let _ = cuts.remove(left.id);
                    update_coalesced_cut(cuts, right.id, merged);
                    changed = true;
                    break;
                }
            } else if let Ok(extended) = TimeRange::new(left.range.start(), right.range.start()) {
                update_coalesced_cut(cuts, left.id, extended);
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Coalesce newly added Agent cuts (`target_cut_ids`, e.g. filler or word removals) with
/// adjacent dead silence and unlocked adjacent Pause cuts so removing a filler word never
/// leaves a ~1s silence island or flash gap between a filler cut and a nearby silence cut.
///
/// Strictly preserves `locked` cuts, `Undone` (user-restored) cuts, all kept words, and
/// sustained untranscribed speech.
pub fn coalesce_agent_cuts(
    source: &Source,
    cuts: &mut CutList,
    words: &[Word],
    audio: Option<&SilenceMap>,
    rules: &Rules,
    target_cut_ids: &HashSet<CutId>,
) {
    if target_cut_ids.is_empty()
        || (words.iter().all(|w| w.source_id != source.id) && audio.is_none())
    {
        return;
    }
    let all_speech = refined_speech_ranges(source, words, audio);
    let kept_speech = kept_speech_ranges(&all_speech, cuts, source);
    let lead_margin = rules.safety_gap.0.clamp(FPS * 40 / 1000, FPS * 80 / 1000);
    let tail_margin = (rules.pause_left.0 / 2)
        .max(rules.safety_gap.0)
        .clamp(FPS * 60 / 1000, FPS * 120 / 1000);

    // An existing Pause cut may be absorbed into a newly added Approved Agent cut as long as
    // it is not locked and not Undone (explicitly restored by the user).
    let is_absorbable_pause = |c: &crate::model::cut::Cut| {
        c.reason == CutReason::Pause && !c.locked && c.status != CutStatus::Undone
    };
    let is_barrier =
        |c: &crate::model::cut::Cut| !target_cut_ids.contains(&c.id) && !is_absorbable_pause(c);

    let apply_merge =
        |cuts: &mut CutList, keep_id: CutId, new_range: TimeRange, remove_ids: &[CutId]| {
            let Some(existing) = cuts.get(keep_id).cloned() else {
                return;
            };
            let mut updated = existing.clone();
            updated.range = new_range;
            if let Some(note) = build_coalesced_note(
                existing.reason,
                existing.note.as_deref().unwrap_or(""),
                existing.range,
                new_range,
            ) {
                updated.note = Some(note);
            }
            let mut deltas = Vec::with_capacity(remove_ids.len() + 1);
            for &rid in remove_ids {
                if let Some(old) = cuts.get(rid).cloned() {
                    deltas.push(crate::history::CutDelta {
                        before: Some(old),
                        after: None,
                    });
                }
            }
            deltas.push(crate::history::CutDelta {
                before: Some(existing),
                after: Some(updated),
            });
            let _ = cuts.restore_batch(&deltas);
        };

    let ordered_targets: Vec<CutId> = cuts
        .for_source(source.id)
        .iter()
        .filter(|c| {
            target_cut_ids.contains(&c.id)
                && !c.locked
                && c.status == CutStatus::Approved
                && c.reason != CutReason::Pause
        })
        .map(|c| c.id)
        .collect();

    for id in ordered_targets {
        // --- 1. Trailing silence & adjacent Pause cut absorption ---
        let Some(cut) = cuts.get(id).cloned() else {
            continue;
        };
        let next_speech = kept_speech
            .iter()
            .find(|w| w.start() >= cut.range.end() && !w.overlaps(cut.range))
            .map(|w| w.start());
        let mut target_end = match next_speech {
            Some(next_start) => Time(next_start.0.saturating_sub(lead_margin))
                .floor_to_frame(source.frame_rate)
                .unwrap_or(cut.range.end()),
            None => source
                .duration
                .floor_to_frame(source.frame_rate)
                .unwrap_or(source.duration),
        };
        for other in cuts.for_source(source.id) {
            if other.id == id || other.range.start() < cut.range.end() {
                continue;
            }
            if is_barrier(other) || target_cut_ids.contains(&other.id) {
                target_end = target_end.min(other.range.start());
            }
        }
        let trailing_pauses: Vec<_> = cuts
            .for_source(source.id)
            .iter()
            .filter(|o| {
                o.id != id
                    && is_absorbable_pause(o)
                    && o.range.start() >= cut.range.end()
                    && next_speech.is_none_or(|ns| o.range.start() < ns)
                    && !cuts.for_source(source.id).iter().any(|b| {
                        b.id != id
                            && b.id != o.id
                            && (is_barrier(b) || target_cut_ids.contains(&b.id))
                            && b.range.start() >= cut.range.end()
                            && b.range.start() < o.range.end()
                    })
                    && !kept_speech
                        .iter()
                        .any(|w| w.start() >= cut.range.end() && w.start() < o.range.end())
            })
            .map(|o| (o.id, o.range))
            .collect();
        let mut final_end = target_end;
        for &(_, prange) in &trailing_pauses {
            if prange.end() > final_end && next_speech.is_none_or(|ns| prange.end() <= ns) {
                final_end = prange.end();
            }
        }
        if final_end > cut.range.end()
            && let Ok(gap) = TimeRange::new(cut.range.end(), final_end)
        {
            let allowed =
                if !trailing_pauses.is_empty() {
                    let pre_ok = TimeRange::new(cut.range.end(), trailing_pauses[0].1.start())
                        .map_or(true, |g| {
                            !kept_speech.iter().any(|w| w.overlaps(g))
                                && !has_sustained_speech(g, audio)
                        });
                    let post_ok = trailing_pauses
                        .last()
                        .and_then(|&(_, pr)| TimeRange::new(pr.end(), final_end).ok())
                        .is_none_or(|g| is_quiet_gap(g, audio, &kept_speech, false, false));
                    pre_ok && post_ok
                } else {
                    is_quiet_gap(gap, audio, &kept_speech, true, false)
                };
            if allowed && let Ok(new_range) = TimeRange::new(cut.range.start(), final_end) {
                let remove_ids: Vec<CutId> = trailing_pauses.iter().map(|&(pid, _)| pid).collect();
                apply_merge(cuts, id, new_range, &remove_ids);
            }
        }

        // --- 2. Leading silence & adjacent Pause cut absorption ---
        let Some(cut) = cuts.get(id).cloned() else {
            continue;
        };
        let prev_speech = kept_speech
            .iter()
            .rev()
            .find(|w| w.end() <= cut.range.start() && !w.overlaps(cut.range))
            .map(|w| w.end());
        let leading_pauses: Vec<_> = cuts
            .for_source(source.id)
            .iter()
            .filter(|o| {
                o.id != id
                    && is_absorbable_pause(o)
                    && o.range.end() <= cut.range.start()
                    && prev_speech.is_none_or(|pe| o.range.start() >= pe)
                    && !cuts.for_source(source.id).iter().any(|b| {
                        b.id != id
                            && b.id != o.id
                            && (is_barrier(b) || target_cut_ids.contains(&b.id))
                            && b.range.end() <= cut.range.start()
                            && b.range.end() > o.range.start()
                    })
                    && !kept_speech
                        .iter()
                        .any(|w| w.end() <= cut.range.start() && w.end() > o.range.start())
            })
            .map(|o| (o.id, o.range))
            .collect();

        let remaining_after = next_speech
            .map(|ns| ns.0.saturating_sub(cut.range.end().0).max(0))
            .unwrap_or(0);
        let candidate_start = match prev_speech {
            None => Some(Time::ZERO),
            Some(prev_end) => {
                let before_gap = cut.range.start().0.saturating_sub(prev_end.0).max(0);
                let total_remaining_pause = before_gap + remaining_after;
                let max_natural_pause = rules.pause_left.0.max(FPS * 250 / 1000);
                if !leading_pauses.is_empty() || total_remaining_pause > max_natural_pause {
                    let mut start = Time(prev_end.0.saturating_add(tail_margin))
                        .ceil_to_frame(source.frame_rate)
                        .unwrap_or(cut.range.start());
                    if let Some(&(_, first_pause)) = leading_pauses.first() {
                        start = start.min(first_pause.start());
                    }
                    Some(start)
                } else {
                    None
                }
            }
        };

        if let Some(mut target_start) = candidate_start {
            for other in cuts.for_source(source.id) {
                if other.id == id || other.range.end() > cut.range.start() {
                    continue;
                }
                if is_barrier(other) || target_cut_ids.contains(&other.id) {
                    target_start = target_start.max(other.range.end());
                }
            }
            if target_start < cut.range.start()
                && let Ok(gap) = TimeRange::new(target_start, cut.range.start())
            {
                let absorbable: Vec<_> = leading_pauses
                    .into_iter()
                    .filter(|&(_, pr)| pr.start() >= target_start)
                    .collect();
                let allowed = if !absorbable.is_empty() {
                    let post_ok = absorbable
                        .last()
                        .and_then(|&(_, pr)| TimeRange::new(pr.end(), cut.range.start()).ok())
                        .is_none_or(|g| {
                            !kept_speech.iter().any(|w| w.overlaps(g))
                                && !has_sustained_speech(g, audio)
                        });
                    let pre_ok = TimeRange::new(target_start, absorbable[0].1.start())
                        .map_or(true, |g| is_quiet_gap(g, audio, &kept_speech, false, false));
                    pre_ok && post_ok
                } else {
                    is_quiet_gap(gap, audio, &kept_speech, false, true)
                };
                if allowed && let Ok(new_range) = TimeRange::new(target_start, cut.range.end()) {
                    let remove_ids: Vec<CutId> = absorbable.iter().map(|&(pid, _)| pid).collect();
                    apply_merge(cuts, id, new_range, &remove_ids);
                }
            }
        }
    }

    // --- 3. Bridge consecutive Approved cuts involving any target cut separated only by wordless silence ---
    loop {
        let kept_now = kept_speech_ranges(&all_speech, cuts, source);
        let snapshot: Vec<_> = cuts.for_source(source.id).to_vec();
        let mut changed = false;
        for pair in snapshot.windows(2) {
            let (left, right) = (&pair[0], &pair[1]);
            let involves_target =
                target_cut_ids.contains(&left.id) || target_cut_ids.contains(&right.id);
            if !involves_target
                || left.locked
                || right.locked
                || left.status != CutStatus::Approved
                || right.status != CutStatus::Approved
            {
                continue;
            }
            let Ok(gap) = TimeRange::new(left.range.end(), right.range.start()) else {
                continue;
            };
            let wordless_silent_gap = gap.duration().0 <= FPS * 15 / 10
                && !kept_now.iter().any(|w| w.overlaps(gap))
                && !has_sustained_speech(gap, audio);
            let micro_island_gap = is_absorbable_micro_island(gap, &kept_now, audio);
            if !wordless_silent_gap && !micro_island_gap {
                continue;
            }
            if let Ok(merged) = TimeRange::new(left.range.start(), right.range.end()) {
                let (keep_id, remove_id) = if target_cut_ids.contains(&left.id) {
                    (left.id, right.id)
                } else {
                    (right.id, left.id)
                };
                apply_merge(cuts, keep_id, merged, &[remove_id]);
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{
            SourceId,
            cut::{Confidence, Cut, CutOrigin},
            piece::PieceAddress,
            source::Fingerprint,
            word::Word,
        },
        time::FrameRate,
    };
    use chrono::Utc;
    use std::path::PathBuf;

    fn test_source(secs: i64) -> Source {
        Source {
            id: SourceId::new(),
            order: 0,
            path: PathBuf::from("/tmp/clip.mp4"),
            duration: Time(secs * FPS),
            file_fingerprint: Fingerprint {
                size_bytes: 1024,
                modified_at: Utc::now(),
                duration: Time(secs * FPS),
            },
            frame_rate: FrameRate::new(30, 1).unwrap(),
            width: 1920,
            height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation_degrees: 0,
            mirrored: false,
            pixel_aspect_num: 1,
            pixel_aspect_den: 1,
            is_hdr: false,
            orientation_warning: None,
            framing: Default::default(),
            has_audio: true,
            creation_time: None,
            variable_frame_rate: false,
        }
    }

    fn word(source_id: SourceId, text: &str, start_ms: i64, end_ms: i64) -> Word {
        Word::new(
            text.into(),
            TimeRange::new(Time(start_ms * FPS / 1000), Time(end_ms * FPS / 1000)).unwrap(),
            source_id,
            PieceAddress {
                source_order: 0,
                index: 0,
            },
        )
    }

    fn cut(source_id: SourceId, reason: CutReason, start_ms: i64, end_ms: i64) -> Cut {
        Cut::new(
            source_id,
            TimeRange::new(Time(start_ms * FPS / 1000), Time(end_ms * FPS / 1000)).unwrap(),
            reason,
            CutOrigin::Rule,
            Confidence::Sure,
        )
    }

    #[test]
    fn absorbs_100ms_micro_stutter_island_between_adjacent_cuts() {
        let src = test_source(5);
        let words = vec![
            word(src.id, "Hello", 0, 500),
            word(src.id, "It's", 1500, 1600), // 100ms micro-fragment stranded between two cuts
            word(src.id, "world", 3000, 3600),
        ];
        let mut cuts = CutList::new(std::slice::from_ref(&src)).unwrap();
        cuts.add(cut(src.id, CutReason::Retake, 500, 1500)).unwrap();
        cuts.add(cut(src.id, CutReason::Pause, 1600, 2900)).unwrap();
        absorb_adjacent_silence(&src, &mut cuts, &words, None, &Rules::default());
        let after = cuts.for_source(src.id);
        assert_eq!(
            after.len(),
            1,
            "100ms micro-stutter island must be bridged into a single clean cut, got {:?}",
            after
        );
        assert_eq!(after[0].range.start(), Time(500 * FPS / 1000));
        assert!(after[0].range.end() >= Time(2900 * FPS / 1000));
    }

    #[test]
    fn preserves_real_250ms_kept_word_between_adjacent_cuts() {
        let src = test_source(5);
        let words = vec![
            word(src.id, "Hello", 0, 500),
            word(src.id, "yes", 1500, 1750), // 250ms real word > 120ms rule -> MUST BE KEPT
            word(src.id, "world", 3000, 3600),
        ];
        let mut cuts = CutList::new(std::slice::from_ref(&src)).unwrap();
        cuts.add(cut(src.id, CutReason::Retake, 500, 1500)).unwrap();
        cuts.add(cut(src.id, CutReason::Pause, 1750, 2900)).unwrap();
        absorb_adjacent_silence(&src, &mut cuts, &words, None, &Rules::default());
        assert_eq!(
            cuts.for_source(src.id).len(),
            2,
            "real 250ms kept word must never be swallowed by micro-island rule"
        );
    }

    #[test]
    fn coalescing_updates_cut_notes_with_true_expanded_duration() {
        let src = test_source(5);
        let words = vec![
            word(src.id, "Hello", 0, 500),
            word(src.id, "um", 700, 1000),
            word(src.id, "world", 3000, 3600),
        ];
        let mut cuts = CutList::new(std::slice::from_ref(&src)).unwrap();
        let mut filler = cut(src.id, CutReason::Filler, 700, 1000);
        filler.note = Some("Filler \"um\" (0.30s).".into());
        let mut pause = cut(src.id, CutReason::Pause, 1100, 2900);
        pause.note = Some("1.80s pause.".into());
        cuts.add(filler).unwrap();
        cuts.add(pause).unwrap();

        absorb_adjacent_silence(&src, &mut cuts, &words, None, &Rules::default());
        let after = cuts.for_source(src.id);
        assert_eq!(after.len(), 1);
        let actual_sec = format!("{:.2}s", after[0].range.duration().0 as f64 / FPS as f64);
        let note = after[0].note.as_deref().unwrap_or("");
        assert!(
            note.contains("expanded to ") && note.contains(&actual_sec),
            "coalesced filler note must reflect true expanded span duration ({actual_sec}), got: {:?}",
            after[0].note
        );
    }
}
