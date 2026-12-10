//! Deterministic local suggestions. No AI claims, inferred words or optimistic edits.
pub mod coalesce;
pub mod edges;
pub mod reapply;
pub mod retakes;
pub mod speech_edges;
use crate::{
    audio::silence::SilenceMap,
    model::{
        cut::{Confidence, Cut, CutOrigin, CutReason},
        source::Source,
        word::Word,
    },
    time::{FLICKS_PER_SECOND as FPS, Time, TimeRange},
};

#[derive(Clone, Debug)]
pub struct Rules {
    pub pause_threshold: Time,
    pub pause_left: Time,
    pub safety_gap: Time,
    pub minimum_cut: Time,
    pub fillers: Vec<String>,
    pub keep: Vec<(String, bool)>,
}
impl Default for Rules {
    fn default() -> Self {
        Self {
            pause_threshold: Time(FPS / 2),
            pause_left: Time(FPS / 4),
            safety_gap: Time(FPS / 10),
            minimum_cut: Time(FPS * 15 / 100),
            fillers: ["um", "uh", "erm", "er", "ah", "hmm"]
                .map(str::to_owned)
                .into(),
            keep: vec![],
        }
    }
}
pub fn pauses(source: &Source, silence: &SilenceMap, rules: &Rules) -> Vec<Cut> {
    pauses_with_words(source, silence, rules, &[])
}

/// Removes or trims proposed pause cuts that overlap active silent-demo screen activity
/// (e.g., silent UI walkthroughs, scrolling, clicking, or on-screen text changes).
pub fn protect_silent_demo_pauses(
    cuts: Vec<Cut>,
    screen_index: &crate::media::screen_index::ScreenEventIndex,
    rules: &Rules,
    min_motion: f32,
) -> Vec<Cut> {
    let protected = screen_index.active_visual_ranges(min_motion);
    if protected.is_empty() {
        return cuts;
    }
    let mut out = Vec::with_capacity(cuts.len());
    for cut in cuts {
        if cut.reason != CutReason::Pause {
            out.push(cut);
            continue;
        }
        let mut remaining = vec![cut.range];
        for busy in &protected {
            let mut next = Vec::new();
            for span in remaining {
                if !span.overlaps(*busy) {
                    next.push(span);
                    continue;
                }
                if span.start() < busy.start()
                    && let Ok(left) = TimeRange::new(span.start(), busy.start())
                {
                    next.push(left);
                }
                if busy.end() < span.end()
                    && let Ok(right) = TimeRange::new(busy.end(), span.end())
                {
                    next.push(right);
                }
            }
            remaining = next;
        }
        for span in remaining {
            if span.duration() < rules.minimum_cut {
                continue;
            }
            let mut kept = cut.clone();
            kept.id = crate::model::CutId::new();
            kept.range = span;
            out.push(kept);
        }
    }
    out
}

pub fn pauses_with_words_and_screen_events(
    source: &Source,
    silence: &SilenceMap,
    rules: &Rules,
    words: &[Word],
    screen_index: Option<&crate::media::screen_index::ScreenEventIndex>,
) -> Vec<Cut> {
    let cuts = pauses_with_words(source, silence, rules, words);
    match screen_index {
        Some(index) => protect_silent_demo_pauses(
            cuts,
            index,
            rules,
            crate::media::screen_index::DEFAULT_SILENT_DEMO_MIN_MOTION,
        ),
        None => cuts,
    }
}
pub fn pauses_with_words(
    source: &Source,
    silence: &SilenceMap,
    rules: &Rules,
    words: &[Word],
) -> Vec<Cut> {
    // Acoustic room-tone detection can include softly spoken words. Only the
    // portions outside timed speech are eligible, with unified padding so
    // safety_gap and pause_left never double-stack into excessive silent gaps.
    let refined = speech_edges::refine(words, source.id, silence);
    let mut speech: Vec<_> = refined
        .iter()
        .filter(|w| w.source_id == source.id)
        .collect();
    speech.sort_by_key(|w| w.range.start());
    let has_words = !speech.is_empty();
    let mut gaps: Vec<(TimeRange, bool, bool)> = Vec::new();
    let mut cursor = Time::ZERO;
    let mut prev_was_word = false;
    for word in speech {
        if let Ok(gap) = TimeRange::new(cursor, word.range.start()) {
            gaps.push((gap, prev_was_word, true));
        }
        if word.range.end() > cursor {
            cursor = word.range.end().min(source.duration);
        }
        prev_was_word = true;
    }
    if let Ok(gap) = TimeRange::new(cursor, source.duration) {
        gaps.push((gap, prev_was_word, false));
    }
    let word_side_pad = (rules.pause_left.0 / 2).max(rules.safety_gap.0.max(0));
    silence
        .ranges
        .iter()
        .flat_map(|s| {
            gaps.iter().filter_map(move |&(g, left_word, right_word)| {
                let seg = TimeRange::new(s.start().max(g.start()), s.end().min(g.end())).ok()?;
                Some((seg, left_word, right_word))
            })
        })
        .filter_map(|(s, left_word, right_word)| {
            // A recording can contain audible material beyond the transcriber's first or last word.
            let at_edge = (!left_word && s.start() == Time::ZERO)
                || (!right_word && s.end() == source.duration);
            let threshold = if has_words && at_edge {
                rules.pause_threshold.min(Time(FPS * 30 / 100))
            } else {
                rules.pause_threshold
            };
            (s.duration() > threshold).then_some((s, left_word, right_word, threshold))
        })
        .filter_map(|(s, left_word, right_word, threshold)| {
            if rules.pause_left < Time::ZERO {
                return None;
            }
            let left_pad = if !has_words {
                rules.pause_left.0 / 2
            } else if left_word {
                word_side_pad
            } else {
                0
            };
            let right_pad = if !has_words {
                rules.pause_left.0 / 2
            } else if right_word {
                word_side_pad
            } else {
                0
            };
            let retained = TimeRange::new(
                s.start().checked_add(Time(left_pad)).ok()?,
                s.end().checked_sub(Time(right_pad)).ok()?,
            )
            .ok()?;
            let mut range = edges::clean(source, retained, true, rules, Some(silence), &refined)?;
            // Guard normal spoken words (< 600ms, e.g. sentence-initial "Want", "Before") against
            // pause-cut intrusion (`LITE-34`), while leaving >= 600ms stretched ASR words governed
            // by `speech_edges::refine` (18 dB edge / 24 dB internal contrast + 40ms cushion).
            let mut clamped_start = range.start();
            let mut clamped_end = range.end();
            for raw_word in words.iter().filter(|w| w.source_id == source.id) {
                let ws = raw_word.range.start();
                let we = raw_word.range.end();
                if clamped_end <= ws || clamped_start >= we {
                    continue;
                }
                let word_dur = (we.0 - ws.0).max(1);
                if word_dur >= FPS * 6 / 10 {
                    continue;
                }
                if clamped_start < ws && clamped_end > ws {
                    clamped_end = clamped_end.min(ws.floor_to_frame(source.frame_rate).ok()?);
                } else if clamped_end > we && clamped_start < we {
                    clamped_start = clamped_start.max(we.ceil_to_frame(source.frame_rate).ok()?);
                } else {
                    return None;
                }
                if clamped_end <= clamped_start {
                    return None;
                }
            }
            range = TimeRange::new(clamped_start, clamped_end).ok()?;
            if range.duration() < rules.minimum_cut {
                return None;
            }
            let mut cut = Cut::new(
                source.id,
                range,
                CutReason::Pause,
                CutOrigin::Rule,
                Confidence::Sure,
            );
            cut.note = Some(format!(
                "{:.2}s silence exceeds {:.2}s. At least {:.2}s of natural pause stays in.",
                s.duration().as_seconds_f64(),
                threshold.as_seconds_f64(),
                rules.pause_left.as_seconds_f64()
            ));
            cut.activate_default();
            Some(cut)
        })
        .collect()
}
pub fn fillers(source: &Source, words: &[Word], rules: &Rules) -> Vec<Cut> {
    fillers_with_audio(source, words, rules, None)
}
pub fn fillers_with_audio(
    source: &Source,
    all_words: &[Word],
    rules: &Rules,
    audio: Option<&SilenceMap>,
) -> Vec<Cut> {
    let words: Vec<(usize, &Word)> = all_words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.source_id == source.id)
        .collect();
    let has_loudness = audio.is_some_and(|m| !m.loudness_dbfs.is_empty());
    words
        .iter()
        .enumerate()
        .filter_map(|(index, &(global_idx, word))| {
            let sentence_start = index == 0
                || words[index - 1].1.text.ends_with(['.', '!', '?'])
                || word.range.start().0 - words[index - 1].1.range.end().0 > FPS * 7 / 10;
            if !rules.fillers.contains(&word.norm)
                || rules
                    .keep
                    .iter()
                    .any(|(text, only_start)| text == &word.norm && (!only_start || sentence_start))
            {
                return None;
            }
            let range = if has_loudness {
                speech_edges::acoustic_word_cut_range(
                    source, all_words, global_idx, global_idx, audio,
                )?
            } else {
                edges::clean(source, word.range, false, rules, audio, all_words)?
            };
            let mut cut = Cut::new(
                source.id,
                range,
                CutReason::Filler,
                CutOrigin::Rule,
                Confidence::Sure,
            );
            cut.note = Some(format!(
                "Recognized filler “{}”. Safety margins preserve the word edges.",
                word.text
            ));
            cut.activate_default();
            Some(cut)
        })
        .collect()
}

/// Match a configured phrase as timed words. Ambiguous phrases need acoustic
/// separation or a hesitational opener pause, preserving ordinary uses inside a sentence.
pub fn configured_fillers(
    source: &Source,
    words: &[Word],
    rules: &Rules,
    audio: &SilenceMap,
    ambiguous: &[String],
) -> Vec<Cut> {
    let mut result = vec![];
    let mut index = 0;
    let has_loudness = !audio.loudness_dbfs.is_empty();
    let mut expanded_fillers = rules.fillers.clone();
    // If core English hesitations ('um'/'uh') are enabled, also catch common ASR spelling variants.
    if expanded_fillers
        .iter()
        .any(|f| matches!(f.to_lowercase().as_str(), "um" | "uh"))
    {
        for variant in ["umm", "uhh", "erm", "er", "ah", "hmm"] {
            if !expanded_fillers
                .iter()
                .any(|f| f.eq_ignore_ascii_case(variant))
            {
                expanded_fillers.push(variant.to_owned());
            }
        }
    }
    let phrases: Vec<_> = expanded_fillers
        .iter()
        .map(|s| {
            (
                s.to_lowercase(),
                s.split_whitespace()
                    .map(str::to_lowercase)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let ambiguous_lower: Vec<String> = ambiguous.iter().map(|s| s.to_lowercase()).collect();

    // Refine ASR boundaries acoustically when 10ms loudness data is available so stretched
    // word timestamps don't hide real silent pauses before/after words like "So,".
    let refined_ranges: Vec<TimeRange> = if has_loudness {
        words
            .iter()
            .map(|w| {
                if w.source_id != source.id {
                    return w.range;
                }
                let parts = speech_edges::refine(std::slice::from_ref(w), source.id, audio);
                let s = parts
                    .iter()
                    .map(|p| p.range.start())
                    .min()
                    .unwrap_or(w.range.start());
                let e = parts
                    .iter()
                    .map(|p| p.range.end())
                    .max()
                    .unwrap_or(w.range.end());
                TimeRange::new(s, e).unwrap_or(w.range)
            })
            .collect()
    } else {
        words.iter().map(|w| w.range).collect()
    };

    while index < words.len() {
        let Some((phrase, parts)) = phrases
            .iter()
            .filter(|(_, p)| {
                !p.is_empty()
                    && words.get(index..index + p.len()).is_some_and(|span| {
                        span.iter()
                            .zip(p)
                            .all(|(w, key)| w.source_id == source.id && w.norm == *key)
                            && span.windows(2).all(|pair| {
                                pair[1].range.start().0 - pair[0].range.end().0 <= FPS / 2
                            })
                    })
            })
            .max_by_key(|(_, p)| p.len())
        else {
            index += 1;
            continue;
        };
        let end = index + parts.len();
        let first = &words[index];
        let last = &words[end - 1];
        let first_range = refined_ranges[index];
        let last_range = refined_ranges[end - 1];
        let prev_idx = (0..index).rev().find(|&i| words[i].source_id == source.id);
        let next_idx = (end..words.len()).find(|&i| words[i].source_id == source.id);

        let gap_before = prev_idx.map_or(FPS, |pi| {
            first_range
                .start()
                .0
                .saturating_sub(refined_ranges[pi].end().0)
                .max(0)
        });
        let gap_after = next_idx.map_or(FPS, |ni| {
            refined_ranges[ni]
                .start()
                .0
                .saturating_sub(last_range.end().0)
                .max(0)
        });
        let prev_ended_sentence = prev_idx.is_none_or(|pi| {
            words[pi]
                .text
                .trim_end()
                .ends_with(['.', '!', '?', '—', ';'])
        });
        let punctuated_pause_after = last
            .text
            .trim_end()
            .ends_with([',', '.', '!', '?', '—', '-', ';', ':']);

        let isolated_both = gap_before >= FPS / 5 && gap_after >= FPS / 5;
        let hesitational_opener =
            (prev_idx.is_none() || gap_before >= FPS / 4 || prev_ended_sentence)
                && (punctuated_pause_after || gap_after >= FPS * 12 / 100);
        let separated_before = prev_idx.is_none() || gap_before >= FPS / 3;
        let ambiguous_ok =
            !ambiguous_lower.contains(phrase) || isolated_both || hesitational_opener;

        let protected = rules
            .keep
            .iter()
            .any(|(term, start_only)| parts.contains(term) && (!start_only || separated_before));
        let cleaned = if has_loudness {
            speech_edges::acoustic_word_cut_range(source, words, index, end - 1, Some(audio))
        } else {
            TimeRange::new(first.range.start(), last.range.end())
                .ok()
                .and_then(|r| edges::clean(source, r, false, rules, Some(audio), words))
        };
        if !protected
            && ambiguous_ok
            && let Some(range) = cleaned
            && range.duration() >= rules.minimum_cut
        {
            let mut cut = Cut::new(
                source.id,
                range,
                CutReason::Filler,
                CutOrigin::Rule,
                Confidence::Sure,
            );
            cut.note = Some(format!("Recognized filler “{phrase}”."));
            cut.activate_default();
            result.push(cut);
        }
        index = end;
    }
    result
}
