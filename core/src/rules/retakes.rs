//! Conservative adjacent transcript restarts, entirely local and reviewable.
use super::{Rules, edges};
use crate::{
    audio::silence::SilenceMap,
    model::{
        cut::{Confidence, Cut, CutOrigin, CutReason, RetainedContext},
        source::Source,
        word::{Sentence, Word},
    },
    time::{FLICKS_PER_SECOND as S, Time, TimeRange},
};

// Bound work and avoid treating a later return to the same topic as a restart.
const MAX_WORDS: usize = 80;
const MAX_GAP: Time = Time(S * 8);
const MAX_INTRA_PHRASE: usize = 16;
const RESTART_PAUSE_FLICKS: i64 = S * 15 / 100; // 150ms

pub fn kept_take_available(cut: &Cut, current: &crate::cutlist::CutList) -> bool {
    cut.retained_context.as_ref().is_some_and(|kept| {
        !current.all().any(|old| {
            old.source_id == kept.source_id
                && old.proposes_removal()
                && old.range.overlaps(kept.range)
        })
    })
}

fn exact_match(a: &[Word], b: &[Word]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| !x.norm.is_empty() && x.norm == y.norm)
}

fn repeated_sentence(earlier: &[Word], later: &[Word]) -> bool {
    // Local transcript equality cannot prove that a changed or expanded take
    // means the same thing. Preserve it, including inserted negation/numbers.
    (3..=MAX_WORDS).contains(&earlier.len()) && exact_match(earlier, later)
}

fn inflection_match(a: &str, b: &str) -> bool {
    if a == b {
        return !a.is_empty();
    }
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    if short.len() < 4
        || !short.bytes().all(|c| c.is_ascii_alphabetic())
        || !long.bytes().all(|c| c.is_ascii_alphabetic())
    {
        return false;
    }
    if let Some(rest) = long.strip_prefix(short) {
        return matches!(rest, "s" | "es" | "d" | "ed" | "ing");
    }
    false
}

/// Match an immediate clause restart like "I just want, I just wanted..." or
/// "The problem that I was seeing, the problems that I was seeing" where the
/// clause is immediately restarted with either an exact repeat, a final-word
/// stem completion, or a single inflectional change (singular/plural/tense).
fn clause_restart(earlier: &[Word], later: &[Word]) -> bool {
    let k = earlier.len();
    if k < 2 || k != later.len() {
        return false;
    }
    if exact_match(earlier, later) {
        if k >= 3 {
            return true;
        }
        // Require a comma or brief pause for 2-word exact repeats to avoid
        // cutting emphatic double words like "very very" or "so so".
        let last = &earlier[k - 1];
        let next = &later[0];
        let has_comma = last.text.ends_with(',') || last.text.ends_with(';');
        let has_gap =
            next.range.start().0.saturating_sub(last.range.end().0) >= RESTART_PAUSE_FLICKS;
        return has_comma || has_gap;
    }
    if k < 3 {
        return false;
    }
    let last = &earlier[k - 1];
    let next = &later[0];
    let boundary = last.text.ends_with(',')
        || last.text.ends_with(';')
        || next.range.start().0.saturating_sub(last.range.end().0) >= RESTART_PAUSE_FLICKS;
    if !boundary {
        return false;
    }
    let prefix_ok = exact_match(&earlier[..k - 1], &later[..k - 1]);
    let stem_a = &earlier[k - 1].norm;
    let stem_b = &later[k - 1].norm;
    if prefix_ok && stem_a.len() >= 3 && stem_b.len() > stem_a.len() && stem_b.starts_with(stem_a) {
        return true;
    }
    if k >= 4 {
        let mut diffs = 0usize;
        for (x, y) in earlier.iter().zip(later.iter()) {
            if x.norm.is_empty() || y.norm.is_empty() {
                return false;
            }
            if x.norm != y.norm {
                if !inflection_match(&x.norm, &y.norm) {
                    return false;
                }
                diffs += 1;
                if diffs > 1 {
                    return false;
                }
            }
        }
        return diffs == 1;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn build_cut(
    source: &Source,
    words: &[Word],
    old_start_idx: usize,
    old_range: TimeRange,
    next_start: Time,
    kept_range: TimeRange,
    rules: &Rules,
    audio: Option<&SilenceMap>,
    note: String,
) -> Option<Cut> {
    let previous_end = words
        .get(old_start_idx.wrapping_sub(1))
        .filter(|w| w.source_id == source.id)
        .map_or(Time::ZERO, |w| w.range.end());
    // Reserve margins outside this take when there is room. Adjacent ASR
    // tokens often share a boundary: don't require invented whitespace, and
    // never cross the next take's timestamp to obtain a clean cut.
    let start = Time(
        old_range
            .start()
            .0
            .saturating_sub(rules.safety_gap.0)
            .max(0),
    )
    .max(previous_end);
    let end = Time(next_start.0.saturating_sub(rules.safety_gap.0)).max(old_range.end());
    let raw = TimeRange::new(start, end).ok()?;
    let range = edges::clean(source, raw, true, rules, audio, words)?;
    let frame = source.frame_rate.frame_duration().0;
    if range.start().0 > old_range.start().0.saturating_add(frame)
        || range.end().0.saturating_add(frame) < old_range.end().0
    {
        return None;
    }
    let mut cut = Cut::new(
        source.id,
        range,
        CutReason::Retake,
        CutOrigin::Rule,
        Confidence::Unsure,
    );
    cut.retained_context = Some(RetainedContext {
        source_id: source.id,
        range: kept_range,
    });
    cut.note = Some(note);
    cut.activate_default();
    Some(cut)
}

pub fn suggest(
    source: &Source,
    words: &[Word],
    sentences: &[Sentence],
    rules: &Rules,
    audio: Option<&SilenceMap>,
) -> Vec<Cut> {
    let local: Vec<_> = sentences
        .iter()
        .filter(|s| s.source_id == source.id)
        .collect();
    let mut targets = vec![None; local.len()];
    let mut trailing_dups: Vec<(usize, usize, usize)> = Vec::new(); // (sent_idx, old_word_start, target_sent_idx)

    for (i, pair) in local.windows(2).enumerate() {
        let [a, b] = pair else { unreachable!() };
        if a.word_end != b.word_start
            || b.range.start() < a.range.end()
            || b.range.start().0 - a.range.end().0 > MAX_GAP.0
        {
            continue;
        }
        let (Some(old), Some(new)) = (
            words.get(a.word_start..a.word_end),
            words.get(b.word_start..b.word_end),
        ) else {
            continue;
        };
        if old.iter().chain(new).any(|w| w.source_id != source.id) {
            continue;
        }
        if repeated_sentence(old, new) {
            targets[i] = Some(i + 1);
        } else if (3..=MAX_WORDS).contains(&new.len())
            && old.len() > new.len()
            && exact_match(&old[old.len() - new.len()..], new)
        {
            // Sentence A ends with the exact clause repeated as Sentence B
            // (common when ASR joins a first take onto the prior line with a comma).
            trailing_dups.push((i, a.word_end - new.len(), i + 1));
        }
    }
    // In a chain of three attempts, every removed attempt references the final
    // surviving one, not another candidate that will itself be removed.
    for i in (0..targets.len()).rev() {
        if let Some(next) = targets[i] {
            targets[i] = Some(targets[next].unwrap_or(next));
        }
    }

    let mut cuts = Vec::new();
    let mut cut_word_ranges: Vec<(usize, usize)> = Vec::new();

    // 1. Whole-sentence consecutive repeats.
    for (i, target) in targets.iter().enumerate() {
        let Some(target) = *target else { continue };
        let old = local[i];
        let next = local[i + 1];
        let kept = local[target];
        let note = format!(
            "Consecutive transcript restart. Later take at {:.1}–{:.1}s is kept. Review delivery before accepting.",
            kept.range.start().as_seconds_f64(),
            kept.range.end().as_seconds_f64()
        );
        if let Some(cut) = build_cut(
            source,
            words,
            old.word_start,
            old.range,
            next.range.start(),
            kept.range,
            rules,
            audio,
            note,
        ) {
            cut_word_ranges.push((old.word_start, old.word_end));
            cuts.push(cut);
        }
    }

    // 2. Trailing-clause duplicates across adjacent sentence boundaries.
    for (sent_idx, old_start, next_idx) in trailing_dups {
        if targets[sent_idx].is_some() {
            continue;
        }
        let a = local[sent_idx];
        let final_target = targets[next_idx].unwrap_or(next_idx);
        let kept = local[final_target];
        let next = local[next_idx];
        let Ok(old_range) = TimeRange::new(
            words[old_start].range.start(),
            words[a.word_end - 1].range.end(),
        ) else {
            continue;
        };
        let note = format!(
            "Repeated clause before retake. Later take at {:.1}–{:.1}s is kept. Review delivery before accepting.",
            kept.range.start().as_seconds_f64(),
            kept.range.end().as_seconds_f64()
        );
        if let Some(cut) = build_cut(
            source,
            words,
            old_start,
            old_range,
            next.range.start(),
            kept.range,
            rules,
            audio,
            note,
        ) {
            cut_word_ranges.push((old_start, a.word_end));
            cuts.push(cut);
        }
    }

    // 3. Intra-sentence immediate phrase repeats and false starts
    //    (e.g., "Hi, I just want, I just wanted..." or unpunctuated repeats).
    for (i, sent) in local.iter().enumerate() {
        if targets[i].is_some() {
            continue;
        }
        let Some(slice) = words.get(sent.word_start..sent.word_end) else {
            continue;
        };
        if slice.len() < 4 || slice.iter().any(|w| w.source_id != source.id) {
            continue;
        }
        let mut p = 0;
        while p + 4 <= slice.len() {
            let max_k = MAX_INTRA_PHRASE.min((slice.len() - p) / 2);
            let mut matched = None;
            for k in (2..=max_k).rev() {
                let earlier = &slice[p..p + k];
                let later = &slice[p + k..p + 2 * k];
                if later[0]
                    .range
                    .start()
                    .0
                    .saturating_sub(earlier[k - 1].range.end().0)
                    > MAX_GAP.0
                {
                    continue;
                }
                if clause_restart(earlier, later) {
                    matched = Some(k);
                    break;
                }
            }
            if let Some(k) = matched {
                let abs_start = sent.word_start + p;
                let abs_end = abs_start + k;
                let overlaps_existing = cut_word_ranges
                    .iter()
                    .any(|&(s, e)| abs_start < e && abs_end > s);
                if !overlaps_existing {
                    let old_range = TimeRange::new(
                        words[abs_start].range.start(),
                        words[abs_end - 1].range.end(),
                    );
                    let kept_range = TimeRange::new(
                        words[abs_end].range.start(),
                        words[abs_end + k - 1].range.end(),
                    );
                    if let (Ok(old_range), Ok(kept_range)) = (old_range, kept_range) {
                        let note = format!(
                            "Repeated phrase restart. Continuation at {:.1}–{:.1}s is kept.",
                            kept_range.start().as_seconds_f64(),
                            kept_range.end().as_seconds_f64()
                        );
                        if let Some(cut) = build_cut(
                            source,
                            words,
                            abs_start,
                            old_range,
                            words[abs_end].range.start(),
                            kept_range,
                            rules,
                            audio,
                            note,
                        ) {
                            cut_word_ranges.push((abs_start, abs_end));
                            cuts.push(cut);
                        }
                    }
                }
                p += k;
            } else {
                p += 1;
            }
        }
    }

    cuts.sort_by_key(|c| c.range.start());
    cuts
}
