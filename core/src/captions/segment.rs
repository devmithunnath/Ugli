//! Project the canonical transcript into source-time lanes and edit-time output.
use super::{Captions, Term};
use crate::{model::cut::CutReason, project::Document};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordView {
    pub id: String,
    pub text: String,
    pub start: f64,
    pub end: f64,
    pub speaker: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_start: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_end: Option<f64>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cue {
    pub id: String,
    pub source: String,
    pub start: f64,
    pub end: f64,
    pub edit_start: f64,
    pub edit_end: f64,
    pub lines: Vec<String>,
    pub words: Vec<WordView>,
    pub removed: bool,
    pub partial: bool,
    pub edited: bool,
    pub by: Option<String>,
    pub fast: bool,
    pub long: bool,
    pub cps: f64,
}
fn sentence(s: &str) -> bool {
    s.trim_end_matches(['"', '”', '»'])
        .ends_with(['.', '!', '?', '。', '！', '？'])
}
fn safe_break(words: &[WordView], i: usize, terms: &[Term]) -> bool {
    let left = &words[i - 1].text;
    let right = &words[i].text;
    if left.chars().last().is_some_and(char::is_numeric)
        && [
            "ms", "s", "sec", "kg", "g", "mg", "m", "km", "cm", "mm", "mph", "hz", "khz", "mb",
            "gb", "%", "°c", "°f",
        ]
        .contains(&right.to_lowercase().trim_end_matches(['.', ',']))
    {
        return false;
    }
    for term in terms {
        let phrase: Vec<_> = term.text.split_whitespace().collect();
        for offset in 1..phrase.len().min(i + 1) {
            let start = i - offset;
            if let Some(slice) = words.get(start..start + phrase.len())
                && slice
                    .iter()
                    .zip(&phrase)
                    .all(|(w, t)| w.text.eq_ignore_ascii_case(t))
            {
                return false;
            }
        }
    }
    true
}
fn rank(words: &[WordView], i: usize) -> u8 {
    if sentence(&words[i - 1].text) {
        0
    } else if words[i - 1]
        .text
        .ends_with([',', ':', ';', '、', '،', '；', '：', '؛'])
    {
        1
    } else if [
        "and",
        "or",
        "but",
        "for",
        "in",
        "with",
        "to",
        "y",
        "o",
        "pero",
        "para",
        "de",
        "و",
        "أو",
        "لكن",
        "في",
        "مع",
        "そして",
        "しかし",
        "でも",
        "また",
        "和",
        "但是",
    ]
    .contains(&words[i].text.to_lowercase().as_str())
    {
        2
    } else {
        3
    }
}
fn joined(words: &[WordView], sep: &str) -> String {
    words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(sep)
}
fn line_layout(
    words: &[WordView],
    limit: usize,
    lines: usize,
    sep: &str,
    terms: &[Term],
) -> Option<Vec<String>> {
    let full = joined(words, sep);
    if full.chars().count() <= limit || words.len() == 1 {
        return Some(vec![full]);
    }
    if lines < 2 {
        return None;
    }
    let mut best = None;
    for i in 1..words.len() {
        if !safe_break(words, i, terms) {
            continue;
        }
        let a = joined(&words[..i], sep);
        let b = joined(&words[i..], sep);
        let (x, y) = (a.chars().count(), b.chars().count());
        if x <= limit && y <= limit {
            let score = (x.abs_diff(y), x > y, rank(words, i));
            if best.as_ref().is_none_or(|(old, _)| score < *old) {
                best = Some((score, vec![a, b]));
            }
        }
    }
    best.map(|(_, v)| v)
}
struct Boundary {
    /// All words read while choosing this break, including glossary lookahead.
    context: Vec<WordView>,
    count: usize,
    reached_end: bool,
}
#[derive(Default)]
pub struct Projection {
    policy: String,
    boundaries: HashMap<String, Boundary>,
    pub rebuilt: usize,
}
impl Projection {
    pub fn cues(&mut self, document: &Document) -> Vec<Cue> {
        let p = &document.captions;
        let policy = serde_json::to_string(&(
            &p.language,
            &p.rules,
            &p.style.max_words_per_cue,
            &p.glossary,
            &p.edits.split_after,
            &p.edits.merges,
        ))
        .expect("serializable caption preferences");
        let mut prior = std::mem::take(&mut self.boundaries);
        if self.policy != policy {
            prior.clear();
            self.policy = policy;
        }
        self.rebuilt = 0;
        project(document, self, &mut prior)
    }
    fn group(
        &mut self,
        words: Vec<WordView>,
        prefs: &Captions,
        limit: usize,
        sep: &str,
        prior: &mut HashMap<String, Boundary>,
    ) -> Vec<Vec<WordView>> {
        let mut result = Vec::new();
        let mut start = 0;
        let lookahead = prefs
            .glossary
            .iter()
            .map(|t| t.text.split_whitespace().count().saturating_sub(1))
            .max()
            .unwrap_or(0);
        while start < words.len() {
            let id = &words[start].id;
            if let Some(cached) = prior.remove(id)
                && words[start..].starts_with(&cached.context)
                && (!cached.reached_end || words.len() - start == cached.context.len())
            {
                let stop = start + cached.count;
                result.push(words[start..stop].to_vec());
                self.boundaries.insert(id.clone(), cached);
                start = stop;
                continue;
            }
            self.rebuilt += 1;
            let mut stop = start + 1;
            let mut inspected = stop;
            while stop < words.len() {
                inspected = stop + 1;
                let prev = &words[stop - 1];
                let next = &words[stop];
                let forced_merge = prefs
                    .edits
                    .merges
                    .iter()
                    .any(|m| m.contains(&prev.id) && m.contains(&next.id));
                if !forced_merge
                    && (prefs.edits.split_after.contains(&prev.id)
                        || prev.speaker != next.speaker
                        || next.start - prev.end > 1.5
                        || (sentence(&prev.text)
                            && (prefs.style.max_words_per_cue.is_some()
                                || prefs.style.viral_preset.is_some()
                                || prev.end - words[start].start >= 2.))
                        || prefs.style.max_words_per_cue.is_some_and(|cap| {
                            let cap_u = usize::from(cap);
                            stop - start >= cap_u
                                || (cap_u >= 3
                                    && stop - start + 1 == cap_u
                                    && !sentence(&next.text)
                                    && words
                                        .get(stop + 1)
                                        .is_some_and(|w_after| sentence(&w_after.text)))
                        }))
                {
                    break;
                }
                let slice = &words[start..=stop];
                if !forced_merge
                    && (next.end - words[start].start > prefs.rules.max_sec
                        || line_layout(slice, limit, prefs.rules.max_lines, sep, &prefs.glossary)
                            .is_none())
                {
                    let earliest = start + (stop - start) / 2;
                    if let Some(i) = ((earliest.max(start + 1))..=stop)
                        .filter(|i| safe_break(&words[start..], *i - start, &prefs.glossary))
                        .min_by_key(|i| (rank(&words, *i), std::cmp::Reverse(*i)))
                    {
                        stop = i;
                    } else {
                        while stop < words.len()
                            && !safe_break(&words[start..], stop - start, &prefs.glossary)
                        {
                            stop += 1;
                        }
                    }
                    break;
                }
                stop += 1;
            }
            let examined = inspected
                .max(stop)
                .saturating_add(lookahead)
                .min(words.len());
            self.boundaries.insert(
                id.clone(),
                Boundary {
                    context: words[start..examined].to_vec(),
                    count: stop - start,
                    reached_end: examined == words.len(),
                },
            );
            result.push(words[start..stop].to_vec());
            start = stop;
        }
        result
    }
}
/// Timing is evaluated after the neighbours are known. Preserve manual and hard breaks.
fn fit_reading_time(
    parts: Vec<Vec<WordView>>,
    prefs: &Captions,
    limit: usize,
    sep: &str,
    ceil: f64,
) -> Vec<Vec<WordView>> {
    let mut result: Vec<Vec<WordView>> = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let first = &part[0];
        let next = parts
            .get(index + 1)
            .map_or(ceil, |words| (words[0].start - 0.08).min(ceil));
        let available = (next - first.start).min(prefs.rules.max_sec);
        if available < prefs.rules.min_sec
            && let Some(prev) = result.last_mut()
        {
            let last = prev.last().unwrap();
            let boundary = last.speaker != first.speaker
                || first.start - last.end > 1.5
                || prefs.edits.split_after.contains(&last.id)
                || sentence(&last.text) && last.end - prev[0].start >= 2.;
            let exceeds_word_cap = prefs
                .style
                .max_words_per_cue
                .is_some_and(|cap| prev.len() + part.len() > usize::from(cap));
            if !boundary
                && !exceeds_word_cap
                && part.last().unwrap().end - prev[0].start <= prefs.rules.max_sec
            {
                let combined: Vec<_> = prev.iter().chain(part).cloned().collect();
                if line_layout(
                    &combined,
                    limit,
                    prefs.rules.max_lines,
                    sep,
                    &prefs.glossary,
                )
                .is_some()
                {
                    *prev = combined;
                    continue;
                }
            }
        }
        let chars = joined(part, sep).chars().count() as f64;
        let manual = prefs.edits.text.iter().any(|e| e.words.contains(&first.id))
            || prefs.edits.merges.iter().any(|m| m.contains(&first.id));
        if !manual && available > 0.0 && chars / available > prefs.rules.max_cps && part.len() > 1 {
            // A gap inside the phrase can pay for the first half. Split only if doing so
            // actually reduces the worst reading speed after reserving the 80 ms gap.
            let mut best = None;
            for i in 1..part.len() {
                if !safe_break(part, i, &prefs.glossary) {
                    continue;
                }
                let left = part[i].start - 0.08 - first.start;
                let right = (next - part[i].start).min(prefs.rules.max_sec);
                if left < prefs.rules.min_sec || right < prefs.rules.min_sec {
                    continue;
                }
                let peak = (joined(&part[..i], sep).chars().count() as f64 / left)
                    .max(joined(&part[i..], sep).chars().count() as f64 / right);
                if peak < chars / available && best.is_none_or(|(_, rate)| peak < rate) {
                    best = Some((i, peak));
                }
            }
            if let Some((i, _)) = best {
                result.push(part[..i].to_vec());
                result.push(part[i..].to_vec());
                continue;
            }
        }
        result.push(part.clone());
    }
    result
}
pub fn cues(document: &Document) -> Vec<Cue> {
    Projection::default().cues(document)
}
fn project(
    document: &Document,
    projection: &mut Projection,
    prior: &mut HashMap<String, Boundary>,
) -> Vec<Cue> {
    let p = &document.captions;
    let cjk = ["zh", "ja", "ko"].contains(&p.language.split('-').next().unwrap_or(""));
    let sep = if cjk { "" } else { " " };
    let limit = if cjk { 16 } else { p.rules.max_chars_per_line };
    let mut result = Vec::new();
    let mut edit_offset = 0.;
    let post_xfade_clock = if !document.project.transitions.is_empty()
        || !document.project.freeze_frames.is_empty()
        || !document.project.sequence_instances.is_empty()
    {
        crate::cutlist::kept::RenderedTimelineClock::build(&document.project, &document.cuts).ok()
    } else {
        None
    };
    let body_start_ms = post_xfade_clock
        .as_ref()
        .map_or(0.0, |clk| clk.video_body_start_ms(&document.project));
    let mut by_source: HashMap<_, Vec<_>> = HashMap::new();
    for w in &document.words {
        by_source.entry(w.source_id).or_default().push(w);
    }
    for source in document.project.sources() {
        let included = !document.cuts.excluded_sources().contains(&source.id);
        let cuts = document.cuts.for_source(source.id);
        let mut removed: Vec<(f64, f64)> = Vec::new();
        for c in cuts.iter().filter(|c| c.removes_footage()) {
            let (a, b) = (
                c.range.start().as_seconds_f64(),
                c.range.end().as_seconds_f64(),
            );
            if let Some(last) = removed.last_mut()
                && a <= last.1
            {
                last.1 = last.1.max(b);
            } else {
                removed.push((a, b));
            }
        }
        let duration = source.duration.as_seconds_f64();
        let sid_str = source.id.as_uuid().to_string();
        let speed_segs = &document.project.speed_segments;
        let map_src_sec = |t: f64| -> f64 {
            crate::model::speed::source_sec_to_speed_adjusted_kept_sec(
                &sid_str, t, &removed, speed_segs,
            )
        };
        let mut runs = Vec::<(usize, bool, Vec<WordView>)>::new();
        let mut speakers = HashSet::new();
        let mut cut_ids = HashSet::new();
        for w in by_source.remove(&source.id).unwrap_or_default() {
            let (a, b) = (
                w.range.start().as_seconds_f64(),
                w.range.end().as_seconds_f64(),
            );
            let ri = removed.partition_point(|(_, e)| *e <= a);
            let word_dur = (b - a).max(0.0);
            let mut covered = 0.0_f64;
            for &(s, e) in removed.get(ri..).unwrap_or(&[]) {
                if s >= b {
                    break;
                }
                covered += (e.min(b) - s.max(a)).max(0.0);
            }
            let non_pause_covered: f64 = cuts
                .iter()
                .filter(|c| {
                    c.removes_footage()
                        && c.reason != CutReason::Pause
                        && c.range.start() < w.range.end()
                        && c.range.end() > w.range.start()
                })
                .map(|c| {
                    let cs = c.range.start().as_seconds_f64();
                    let ce = c.range.end().as_seconds_f64();
                    (ce.min(b) - cs.max(a)).max(0.0)
                })
                .sum();
            let uncut = (word_dur - covered).max(0.0);
            let gone = if word_dur > 1e-6 {
                non_pause_covered > word_dur * 0.5 || (covered > word_dur * 0.5 && uncut < 0.22)
            } else {
                removed.get(ri).is_some_and(|(s, _)| *s < b)
            };
            // For a kept word whose edge or stretched dead-air prefix was trimmed by an adjacent
            // cut, pick the kept span overlapping `[a, b]` with the largest overlap duration and
            // clamp its edges into that span so it stays grouped with neighboring kept words
            // (`LITE-34`).
            let (run_ri, eff_a, eff_b) = if gone {
                (ri, a, b)
            } else {
                let mut best = (ri, a, b, -1.0_f64);
                let last_ri = removed.partition_point(|(s, _)| *s < b).min(removed.len());
                for cand_ri in ri..=last_ri {
                    let kept_floor = if cand_ri == 0 {
                        0.0
                    } else {
                        removed[cand_ri - 1].1
                    };
                    let kept_ceil = removed.get(cand_ri).map_or(duration, |c| c.0);
                    let overlap = (b.min(kept_ceil) - a.max(kept_floor)).max(0.0);
                    if overlap > best.3 {
                        let ca = a.max(kept_floor).min(kept_ceil);
                        let cb = b.min(kept_ceil).max(ca);
                        best = (cand_ri, ca, cb, overlap);
                    }
                }
                (best.0, best.1, best.2)
            };
            let id = w.word_id();
            if gone {
                cut_ids.insert(id.clone());
            }
            let filler = w.filler
                || cuts.iter().any(|c| {
                    c.reason == CutReason::Filler
                        && c.range.start() < w.range.end()
                        && c.range.end() > w.range.start()
                });
            if p.hide_fillers && filler {
                continue;
            }
            if let Some(s) = w.speaker {
                speakers.insert(s);
            }
            if runs
                .last()
                .is_none_or(|(r, g, _)| *r != run_ri || *g != gone)
            {
                runs.push((run_ri, gone, Vec::new()));
            }
            runs.last_mut().unwrap().2.push(WordView {
                id: id.clone(),
                text: p
                    .edits
                    .corrections
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| w.text.clone()),
                start: eff_a,
                end: eff_b,
                speaker: w.speaker,
                edit_start: None,
                edit_end: None,
            });
        }
        for (ri, gone, words) in runs {
            let (floor, ceil) = if gone {
                removed[ri]
            } else {
                (
                    if ri == 0 { 0. } else { removed[ri - 1].1 },
                    removed.get(ri).map_or(duration, |c| c.0),
                )
            };
            let parts = fit_reading_time(
                projection.group(words, p, limit, sep, prior),
                p,
                limit,
                sep,
                ceil,
            );
            let inter_gap = if p.style.max_words_per_cue == Some(1) {
                0.0
            } else {
                0.08
            };
            let min_hold = if p.style.max_words_per_cue == Some(1) {
                0.04
            } else {
                p.rules.min_sec
            };
            let mut previous_end = floor - inter_gap;
            for (i, words) in parts.iter().enumerate() {
                let first = &words[0];
                let last = words.last().unwrap();
                let id = format!("c-{}", first.id);
                let ids: HashSet<_> = words.iter().map(|w| &w.id).collect();
                let edit = p.edits.text.iter().rev().find(|e| {
                    let is_user = e.by.is_empty() || e.by == "user";
                    if !is_user {
                        // AI line-break edits must only apply when all anchor words still
                        // survive in this cue; otherwise cut words would reappear in captions.
                        return !e.words.is_empty()
                            && e.words
                                .iter()
                                .all(|id| !cut_ids.contains(id) && ids.contains(id));
                    }
                    e.words
                        .iter()
                        .find(|id| !cut_ids.contains(*id))
                        .is_some_and(|id| ids.contains(id))
                });
                let mut lines = edit
                    .map(|e| e.text.lines().map(str::to_owned).collect())
                    .unwrap_or_else(|| {
                        line_layout(words, limit, p.rules.max_lines, sep, &p.glossary)
                            .unwrap_or_else(|| vec![joined(words, sep)])
                    });
                if speakers.len() == 2 && first.speaker.is_some() && edit.is_none() {
                    lines.iter_mut().for_each(|s| s.insert_str(0, "– "));
                }
                let next = parts
                    .get(i + 1)
                    .map_or(ceil, |n| (n[0].start - inter_gap).min(ceil));
                let delta = p.edits.timing.get(&id).copied().unwrap_or_default();
                let start = (first.start + delta[0])
                    .max(floor)
                    .max(previous_end + inter_gap)
                    .min(ceil);
                let chars = lines.iter().map(|s| s.chars().count()).sum::<usize>();
                let natural = if p.style.max_words_per_cue == Some(1) {
                    last.end.max(start + min_hold).min(start + p.rules.max_sec)
                } else {
                    last.end
                        .max(start + min_hold)
                        .max(start + chars as f64 / p.rules.max_cps)
                        .min(start + p.rules.max_sec)
                };
                let end = (natural + delta[1]).min(next).max(start).min(ceil);
                if end <= start {
                    continue;
                }
                previous_end = end;
                let cps = chars as f64 / (end - start);
                let map_edit_sec = |t_sec: f64, mid_sec: f64| -> f64 {
                    if let Some(ref clk) = post_xfade_clock
                        && document.project.sequence_instances.is_empty()
                    {
                        ((clk.source_to_rendered_for_span(source.id, t_sec, mid_sec)
                            - body_start_ms)
                            / 1000.0)
                            .max(0.0)
                    } else {
                        edit_offset + map_src_sec(t_sec)
                    }
                };
                let cue_mid_sec = 0.5 * (start + end);
                let raw_cue_edit_start = if included {
                    map_edit_sec(start, (start + 0.0005).min(cue_mid_sec))
                } else {
                    edit_offset
                };
                let raw_cue_edit_end = if included {
                    map_edit_sec(end, (end - 0.0005).max(cue_mid_sec)).max(raw_cue_edit_start)
                } else {
                    edit_offset
                };
                result.push(Cue {
                    id,
                    source: source.id.as_uuid().to_string(),
                    start,
                    end,
                    edit_start: raw_cue_edit_start,
                    edit_end: raw_cue_edit_end,
                    long: lines.iter().any(|s| s.chars().count() > limit),
                    lines,
                    words: words
                        .iter()
                        .cloned()
                        .map(|mut word| {
                            if included && !gone {
                                let w_mid = 0.5 * (word.start + word.end);
                                let ws = map_edit_sec(word.start, w_mid);
                                let we = map_edit_sec(word.end, w_mid).max(ws);
                                word.edit_start = Some(ws);
                                word.edit_end = Some(we);
                            }
                            word
                        })
                        .collect(),
                    removed: gone || !included,
                    partial: edit.is_some_and(|e| e.words.iter().any(|w| cut_ids.contains(w))),
                    by: edit.map(|e| e.by.clone()),
                    edited: edit.is_some() || delta != [0., 0.],
                    fast: cps > p.rules.max_cps + 1e-6 || end - start + 1e-6 < p.rules.min_sec,
                    cps,
                });
            }
        }
        if included {
            edit_offset += map_src_sec(duration);
        }
    }
    // Occurrence-aware caption remapping (T4): when a project uses `sequence_instances`,
    // project every surviving source cue (including user text corrections & glossary fixes)
    // onto each matching occurrence in sequence order on the post-`xfade` `RenderedTimelineClock`
    // so repeated source intervals and transitions align accurately with spoken voice.
    if !document.project.sequence_instances.is_empty()
        && let Some(ref clk) = post_xfade_clock
    {
        let mut remapped: Vec<Cue> = Vec::new();
        let ticks = crate::time::FLICKS_PER_SECOND as f64;
        let seg_offset_sec = |sid: &str, s0_sec: f64, t_sec: f64| -> f64 {
            if t_sec <= s0_sec {
                return 0.0;
            }
            if document
                .project
                .speed_segments
                .iter()
                .any(|s| s.source_id == sid)
            {
                let f0 = (s0_sec * ticks).round() as i64;
                let f1 = (t_sec * ticks).round() as i64;
                crate::model::speed::speed_adjusted_duration_ms(
                    sid,
                    f0,
                    f1,
                    &document.project.speed_segments,
                ) / 1000.0
            } else {
                t_sec - s0_sec
            }
        };
        let playable_segs: Vec<_> = clk
            .segments
            .iter()
            .filter(|s| s.source_end_flicks > s.source_start_flicks)
            .collect();
        for (occ_idx, seg) in playable_segs.iter().enumerate() {
            let sid = seg.source_id.as_uuid().to_string();
            let seg_start = seg.source_start_flicks as f64 / ticks;
            let seg_end = seg.source_end_flicks as f64 / ticks;
            let edit_cursor = ((seg.rendered_start_ms - body_start_ms) / 1000.0).max(0.0);
            for cue in result.iter().filter(|c| !c.removed && c.source == sid) {
                let lo = cue.start.max(seg_start);
                let hi = cue.end.min(seg_end);
                if hi <= lo + 1e-4 {
                    continue;
                }
                let clipped = lo > cue.start + 1e-4 || hi < cue.end - 1e-4;
                let mut occ_cue = cue.clone();
                if occ_idx > 0 {
                    occ_cue.id = format!("{}@{}", cue.id, occ_idx);
                }
                if !cue.words.is_empty() && clipped {
                    let at_cue_end = seg_end >= cue.end - 1e-4;
                    let surviving_words: Vec<_> = cue
                        .words
                        .iter()
                        .filter(|w| {
                            let mid = 0.5 * (w.start + w.end);
                            mid >= seg_start - 1e-4
                                && (if at_cue_end {
                                    mid <= seg_end + 1e-4
                                } else {
                                    mid < seg_end - 1e-4
                                })
                        })
                        .cloned()
                        .map(|mut w| {
                            let wlo = w.start.max(seg_start);
                            let whi = w.end.min(seg_end).max(wlo);
                            w.edit_start = Some(edit_cursor + seg_offset_sec(&sid, seg_start, wlo));
                            w.edit_end = Some(edit_cursor + seg_offset_sec(&sid, seg_start, whi));
                            w
                        })
                        .collect();
                    if surviving_words.is_empty() {
                        continue;
                    }
                    if surviving_words.len() < cue.words.len() {
                        occ_cue.lines = line_layout(
                            &surviving_words,
                            limit,
                            p.rules.max_lines,
                            sep,
                            &p.glossary,
                        )
                        .unwrap_or_else(|| vec![joined(&surviving_words, sep)]);
                    }
                    occ_cue.start = surviving_words
                        .first()
                        .map(|w| w.start.max(seg_start))
                        .unwrap_or(lo);
                    occ_cue.end = surviving_words
                        .last()
                        .map(|w| w.end.min(seg_end))
                        .unwrap_or(hi)
                        .max(occ_cue.start + 1e-4);
                    occ_cue.edit_start =
                        edit_cursor + seg_offset_sec(&sid, seg_start, occ_cue.start);
                    occ_cue.edit_end = edit_cursor + seg_offset_sec(&sid, seg_start, occ_cue.end);
                    occ_cue.words = surviving_words;
                } else {
                    occ_cue.start = lo;
                    occ_cue.end = hi;
                    occ_cue.edit_start = edit_cursor + seg_offset_sec(&sid, seg_start, lo);
                    occ_cue.edit_end = edit_cursor + seg_offset_sec(&sid, seg_start, hi);
                    occ_cue.words = cue
                        .words
                        .iter()
                        .filter(|w| w.end > seg_start + 1e-4 && w.start < seg_end - 1e-4)
                        .cloned()
                        .map(|mut w| {
                            let wlo = w.start.max(seg_start);
                            let whi = w.end.min(seg_end);
                            w.edit_start = Some(edit_cursor + seg_offset_sec(&sid, seg_start, wlo));
                            w.edit_end = Some(edit_cursor + seg_offset_sec(&sid, seg_start, whi));
                            w
                        })
                        .collect();
                }
                remapped.push(occ_cue);
            }
        }
        result = remapped;
    }

    // Enforce strictly non-overlapping edited-time spans across kept runs and sources
    // so exported ASS/SRT/VTT subtitles can never double-render at cut or transition boundaries.
    let mut prev_kept_idx: Option<usize> = None;
    for i in 0..result.len() {
        if result[i].removed {
            continue;
        }
        if let Some(prev) = prev_kept_idx
            && result[prev].edit_end > result[i].edit_start
        {
            let clamped_end = result[i].edit_start.max(result[prev].edit_start);
            result[prev].edit_end = clamped_end;
            for w in &mut result[prev].words {
                if let Some(we) = w.edit_end.as_mut()
                    && *we > clamped_end
                {
                    *we = clamped_end;
                }
                if let Some(ws) = w.edit_start.as_mut()
                    && *ws > clamped_end
                {
                    *ws = clamped_end;
                }
            }
        }
        prev_kept_idx = Some(i);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn word(index: usize, text: &str) -> WordView {
        WordView {
            id: format!("w{index}"),
            text: text.into(),
            start: index as f64 * 0.5,
            end: index as f64 * 0.5 + 0.4,
            speaker: None,
            edit_start: None,
            edit_end: None,
        }
    }
    #[test]
    fn multilingual_boundaries_balance_and_protected_phrases() {
        for (code, tokens, conj) in [
            ("en", ["read", "the", "book.", "again"], "and"),
            ("es", ["lee", "el", "libro.", "otra"], "pero"),
            ("ja", ["今日", "は", "晴れ。", "明日"], "しかし"),
            ("ar", ["اقرأ", "هذا", "الكتاب.", "الآن"], "لكن"),
        ] {
            let words: Vec<_> = tokens.iter().enumerate().map(|(i, t)| word(i, t)).collect();
            assert_eq!(rank(&words, 3), 0);
            let mut pause = words.clone();
            pause[1].text.push(if code == "ar" {
                '،'
            } else if code == "ja" {
                '、'
            } else {
                ','
            });
            assert_eq!(rank(&pause, 2), 1);
            pause[1].text = tokens[1].into();
            pause[2].text = conj.into();
            assert_eq!(rank(&pause, 2), 2);
            let protected = Term {
                text: format!("{} {}", tokens[0], tokens[1]),
                alias: String::new(),
                preserve: true,
            };
            assert!(!safe_break(&words, 1, &[protected]));
            assert!(!safe_break(&[word(0, "25"), word(1, "kg")], 1, &[]));
            let sep = if code == "ja" { "" } else { " " };
            let repeated: Vec<_> = (0..4).map(|i| word(i, tokens[0])).collect();
            let limit = tokens[0].chars().count() * 2 + sep.len();
            let balanced = line_layout(&repeated, limit, 2, sep, &[]).unwrap();
            assert_eq!(balanced.len(), 2);
            assert_eq!(balanced[0], balanced[1]);
            let mut prefs = Captions {
                language: code.into(),
                ..Captions::default()
            };
            let mut cache = Projection::default();
            let mut old = HashMap::new();
            let mut speakers = words.clone();
            speakers[2].speaker = Some(2);
            assert_eq!(cache.group(speakers, &prefs, 42, sep, &mut old)[0].len(), 2);
            let mut silence = words.clone();
            for w in &mut silence[2..] {
                w.start += 2.;
                w.end += 2.;
            }
            assert_eq!(cache.group(silence, &prefs, 42, sep, &mut old)[0].len(), 2);
            let mut sentence = words.clone();
            sentence[2].end = 2.2;
            sentence[3].start = 2.4;
            sentence[3].end = 2.8;
            assert_eq!(cache.group(sentence, &prefs, 42, sep, &mut old)[0].len(), 3);
            prefs.rules.max_sec = 1.1;
            let bounded = cache.group(words, &prefs, 42, sep, &mut old);
            assert!(
                bounded
                    .iter()
                    .all(|w| w.last().unwrap().end - w[0].start <= 1.1)
            );
        }
    }
}
