//! Windowed, text-only AI jobs. Provider output is untrusted until the whole window passes validation.
use super::{
    Translation, cues,
    edit::{self, Correction, Operation},
    planner, source_hash,
};
use crate::{
    audio::silence::SilenceMap,
    model::{CutId, SourceId},
    project::Document,
    rules::Rules,
    settings::job_client::{self, Recipient},
    time::FLICKS_PER_SECOND,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

pub const MAX_CUT_REVIEW_WORDS: usize = 6_000;
pub const WINDOW_OVERLAP_WORDS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Job {
    CutReview,
    AgentPrompt,
    TranscriptCorrect,
    CaptionBreaks,
    Translate,
}

pub(crate) const PASSAGE_DECOMPOSE_NAME: &str = "passage_decompose";
pub(crate) const PASSAGE_DECOMPOSE_INSTRUCTION: &str = "Decompose each coarse multi-attempt span in `coarseSpans` into individual per-attempt `retakeCuts` entries. Set `parentRowIndex` to the parent's `rowIndex`, keep every child `from`..`to` strictly inside the parent's `from`..`to` discard range, and keep `keptFrom`..`keptTo` and `equivalentKeptFrom`..`equivalentKeptTo` inside the parent's `from`..`keptTo` passage envelope. Separate unfinished `fragment` false starts (`decision: \"auto_cut\"`) from any complete statement carrying a distinct claim absent from the keeper (`decision: \"ask_user\"`). Cite `equivalentKeptFrom`..`equivalentKeptTo` when a complete statement is paraphrased in the keeper.";

pub(crate) fn passage_decompose_schema() -> Value {
    let s = || json!({"type": "string"});
    let obj = |fields: &[(&str, Value)]| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<serde_json::Map<String, Value>>(),
            "required": fields.iter().map(|(k, _)| k).collect::<Vec<_>>()
        })
    };
    obj(&[(
        "retakeCuts",
        json!({
            "type": "array",
            "items": obj(&[
                ("parentRowIndex", json!({"type": "integer"})),
                ("from", s()),
                ("to", s()),
                ("keptFrom", s()),
                ("keptTo", s()),
                ("kind", json!({"type": "string", "enum": ["fragment", "retake", "filler"]})),
                ("decision", json!({"type": "string", "enum": ["auto_cut", "ask_user"]})),
                ("equivalentKeptFrom", s()),
                ("equivalentKeptTo", s()),
                ("reason", s()),
                ("question", s()),
                ("option1Label", s()),
                ("option2Label", s()),
            ])
        }),
    )])
}

impl Job {
    pub fn name(self) -> &'static str {
        match self {
            Self::CutReview => "cut_review",
            Self::AgentPrompt => "agent_prompt",
            Self::TranscriptCorrect => "transcript_correct",
            Self::CaptionBreaks => "caption_breaks",
            Self::Translate => "translate",
        }
    }

    pub fn instruction(self) -> &'static str {
        match self {
            Self::CutReview => {
                "You are a senior video editor cutting an unscripted creator recording into a natural, human-quality walkthrough. Read the ENTIRE `script` (and `sourceOutline` if present) from `#0` to the end BEFORE deciding anything. Words are tagged `#0`, `#1`, ... with `[MM:SS.s]` timestamps and `[pause X.Xs]` markers.\n\
                 1) `videoSummary` & `protectedSpans`:\n\
                 - `videoSummary`: 1-2 sentences describing what the video is about.\n\
                 - `protectedSpans` protects the spoken demonstration from retake cuts. Use the smallest demonstrated passage. Set `allowPauseFillerCleanup: true` for ordinary demos so dead air and fillers can be trimmed. Set it to false only for an intentionally timed performance or its replay. Identify the timing cue in `reason`.\n\
                 - Ordinary presenter narration stays eligible for normal cleanup, including a standalone recording made to test an editor, microphone or silence removal. A demo preset, a mention of testing, and a long [pause] marker do not establish that the pause is part of a performance. If the presenter is merely checking whether the edit removes gaps, return no protection for that passage. If the presenter demonstrates what a five-second wait sounds like, protect that example.\n\
                 - For a replay, start `from` on its very first replayed word or hesitation and set `includeLeadingSilence: true` when the presenter introduces playback or clicks Play immediately beforehand. Otherwise include adjacent silence only when the speaker explicitly introduces that silent interval. Keep intentional stumbles inside the protected example; review the surrounding setup and wrap-up normally.\n\
                 2) `retakeCuts` — Contextual Beat & Take-Group Reasoning (NOT verbatim matching):\n\
                 - Unscripted speakers rarely repeat failed takes word-for-word. Catch consecutive or nearby attempts trying to express the SAME communication beat even when wording changes:\n\
                   * Short unfinished starts (`<= 5` words), mid-word/clause cutoffs, ASR phonetic stumbles before an immediate correction, and meta-restarts ('sorry', 'let me try again', 'wait'): set `kind: \"fragment\"`, `decision: \"auto_cut\"`, and leave `equivalentKeptFrom: \"\"`, `equivalentKeptTo: \"\"` (plus empty `question`, `option1Label`, `option2Label`).\n\
                   * Longer superseded attempts or multi-attempt retry chains (`>= 6` words, `kind: \"retake\"` or `\"fragment\"`) where `keptFrom`..`keptTo` delivers the cleaner final take: set `decision: \"auto_cut\"` and, whenever wording differs from `keptFrom`..`keptTo`, set `equivalentKeptFrom`..`equivalentKeptTo` to the `#idx` clause in `keptFrom`..`keptTo` that replaces that point (empty `\"\"` if words already match).\n\
                 3) Mandatory Splice-Join Check (Zero Orphaned Prefixes):\n\
                 - Before outputting each `from`..`to`, read the surviving word right BEFORE `from` followed directly by `keptFrom` (or the surviving word right AFTER `to`). Include the ENTIRE abandoned/superseded clause from its first word so the splice reads like fluent speech without orphaned lead-ins or doubled transitions ('So, Okay, so').\n\
                 4) `decision: \"ask_user\"` — Preserving Distinct Claims & Substantive Alternative Takes:\n\
                 - CRITICAL: Never `auto_cut` a complete sentence if it states a distinct claim, selling point, negation, or numeric/scope qualification NOT carried by `keptFrom`..`keptTo` (whether 4 seconds or 40 seconds!), OR when two full-paragraph takes trade off detail vs. brevity. Set `decision: \"ask_user\"` (with `equivalentKeptFrom: \"\"`, `equivalentKeptTo: \"\"`), a concise `question` (do NOT ask about obvious unfinished stumbles), `option1Label` (e.g. 'Keep Version 2'), and `option2Label` (e.g. 'Keep Version 1').\n\
                 5) `fillerVerdicts`: Review `suggestions` (`#idx` endpoints) — mark `isFiller: true` ONLY for non-meaningful discourse fillers, `false` when grammatical (verbs/comparisons/qualifiers). Keep every `reason` <= 100 chars. If `validationFeedback` is present, fix every reported issue in `invalidDraft`."
            }
            Self::AgentPrompt => {
                "You are Ugli's interactive Prompt Agent. Fulfill ONLY the creator's `userPrompt` using exact `#idx` (or `s<clip>#<idx>`) word tags from `script`.\n\
                 - `operations`: `action` is `\"cut\"` (cut `#from`..`#to`), `\"restore\"` (restore `#from`..`#to` back into the video without altering outside words), `\"protect\"` (lock `#from`..`#to` as an intentional demo preserving pauses/fillers), or `\"allow_demo_cleanup\"` (allow normal pause/filler cleanup inside a protected demo). NEVER span a single `#from`..`#to` operation across an ellipsis (`…`) between retrieved transcript regions — emit a separate operation per visible region.\n\
                 - `resolutions`: Populate ONLY when the creator explicitly answers a pending question in `pendingQuestions` (`passageId` + `optionId` such as `\"keep_v2\"`, `\"keep_v1\"`, or `\"keep_both\"`). Leave `resolutions` empty on unrelated scoped edits!\n\
                 - `reply`: Concise plain-English confirmation of the exact change made."
            }
            Self::TranscriptCorrect => {
                "Fix names, casing and punctuation using glossary hints. Keep the same number of words, at most three per correction. Preserve timing."
            }
            Self::CaptionBreaks => {
                "Improve readable phrase boundaries. Give an empty string for absent newLineAfter or splitAfter. Obey the line and duration limits."
            }
            Self::Translate => {
                "Translate every supplied caption into the target language. Return exactly one nonempty line per caption ID. Preserve glossary terms marked preserve. Keep wording concise."
            }
        }
    }

    pub fn schema(self) -> Value {
        fn obj(fields: &[(&str, Value)]) -> Value {
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<serde_json::Map<String, Value>>(),
                "required": fields.iter().map(|(k, _)| k).collect::<Vec<_>>()
            })
        }
        fn arr(value: Value) -> Value {
            json!({"type": "array", "items": value})
        }
        let s = || json!({"type": "string"});
        let b = || json!({"type": "boolean"});
        let retake_item = || {
            obj(&[
                ("from", s()),
                ("to", s()),
                ("keptFrom", s()),
                ("keptTo", s()),
                (
                    "kind",
                    json!({"type": "string", "enum": ["fragment", "retake", "filler"]}),
                ),
                (
                    "decision",
                    json!({"type": "string", "enum": ["auto_cut", "ask_user"]}),
                ),
                ("equivalentKeptFrom", s()),
                ("equivalentKeptTo", s()),
                ("reason", s()),
                ("question", s()),
                ("option1Label", s()),
                ("option2Label", s()),
            ])
        };
        match self {
            Self::CutReview => obj(&[
                ("videoSummary", s()),
                (
                    "protectedSpans",
                    arr(obj(&[
                        ("from", s()),
                        ("to", s()),
                        ("includeLeadingSilence", b()),
                        ("includeTrailingSilence", b()),
                        ("allowPauseFillerCleanup", b()),
                        ("reason", s()),
                    ])),
                ),
                ("retakeCuts", arr(retake_item())),
                (
                    "fillerVerdicts",
                    arr(obj(&[
                        ("suggestionId", s()),
                        ("isFiller", b()),
                        ("reason", s()),
                    ])),
                ),
            ]),
            Self::AgentPrompt => obj(&[
                ("reply", s()),
                (
                    "operations",
                    arr(obj(&[
                        (
                            "action",
                            json!({"type": "string", "enum": ["cut", "restore", "protect", "allow_demo_cleanup"]}),
                        ),
                        ("from", s()),
                        ("to", s()),
                        ("reason", s()),
                    ])),
                ),
                (
                    "resolutions",
                    arr(obj(&[("passageId", s()), ("optionId", s())])),
                ),
            ]),
            Self::TranscriptCorrect => obj(&[
                (
                    "corrections",
                    arr(obj(&[("wordIds", arr(s())), ("text", s())])),
                ),
                (
                    "punctuation",
                    arr(obj(&[("wordId", s()), ("after", s()), ("capitalize", b())])),
                ),
            ]),
            Self::CaptionBreaks => obj(&[(
                "breaks",
                arr(obj(&[
                    ("segmentId", s()),
                    ("newLineAfter", s()),
                    ("splitAfter", s()),
                ])),
            )]),
            Self::Translate => obj(&[("lines", arr(obj(&[("id", s()), ("text", s())])))]),
        }
    }
}

#[derive(Clone)]
pub struct Window {
    pub replace_edited: Option<(String, Translation)>,
    pub job: Job,
    pub lang: String,
    pub data: Value,
}

/// Attaches the creator's live Rulebook `ai_rules`, `target_length_flicks`, and
/// `rulebookSig` onto `CutReview` and `AgentPrompt` windows.
pub fn attach_rulebook(window: &mut Window, book: &crate::rulebook::Rulebook) {
    if !matches!(window.job, Job::CutReview | Job::AgentPrompt) {
        return;
    }
    let Some(map) = window.data.as_object_mut() else {
        return;
    };
    map.insert(
        "rulebookSig".into(),
        json!(planner::rulebook_signature(book)),
    );
    let trimmed = book.ai_rules.trim();
    if !trimmed.is_empty() {
        map.insert("creatorRules".into(), json!(trimmed));
    }
    if let Some(flicks) = book.target_length_flicks
        && flicks > 0
    {
        let secs = (flicks as f64 / FLICKS_PER_SECOND as f64 * 10.0).round() / 10.0;
        map.insert("targetLengthSec".into(), json!(secs));
    }
}

/// Builds the full job instruction for `window`, appending live creator `ai_rules`,
/// `targetLengthSec`, and `directorBrief` directives when present.
pub fn instruction_with_window(window: &Window) -> String {
    let mut text = window.job.instruction().to_owned();
    if !matches!(window.job, Job::CutReview | Job::AgentPrompt) {
        return text;
    }
    if let Some(secs) = window.data["targetLengthSec"].as_f64()
        && secs > 0.0
    {
        text.push_str(&format!(
            "\n\nCREATOR TARGET LENGTH: Aim to tighten the edited video toward approximately {:.0} seconds when evaluating cuts and pacing.",
            secs
        ));
    }
    if let Some(brief) = window.data.get("directorBrief").and_then(Value::as_object) {
        let goal = brief
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let pace = brief.get("pace").and_then(Value::as_str).unwrap_or("fast");
        let clean_fillers = brief
            .get("cleanFillersAndPauses")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        text.push_str("\n\nCREATOR PRE-RECORD DIRECTOR BRIEF (steer cuts to match this vision):");
        if !goal.is_empty() {
            text.push_str(&format!("\n- Plan & expectations: {goal}"));
        }
        text.push_str(&format!(
            "\n- Pacing: {pace} ({})",
            match pace {
                "natural" => "preserve conversational rhythm; remove only clear retakes and dead air",
                "faster" => "aggressive high-retention pacing; tighten pauses, setup fluff, and weak transitions",
                _ => "crisp, energetic demo pacing; remove dead air, fillers, and false starts cleanly",
            }
        ));
        if !clean_fillers {
            text.push_str(
                "\n- Filler preference: Creator disabled automatic filler cleanup; only flag unmistakable retakes/false starts.",
            );
        }
    }
    if let Some(rules) = window.data["creatorRules"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        text.push_str("\n\nCREATOR ALWAYS-REMEMBER RULES (follow strictly):\n");
        text.push_str(rules);
    }
    text
}

fn build_source_outline(d: &Document, words: &[&crate::model::word::Word]) -> Vec<Value> {
    if words.is_empty() {
        return Vec::new();
    }
    let first_t = words[0].range.start().as_seconds_f64();
    let last_t = words.last().unwrap().range.end().as_seconds_f64();
    let bucket_span = ((last_t - first_t) / 20.0).max(60.0);
    let mut chapters = Vec::new();
    let mut bucket_start = first_t;
    let mut snippet = String::new();
    for w in words {
        let t = w.range.start().as_seconds_f64();
        if t - bucket_start >= bucket_span && !snippet.is_empty() {
            chapters.push(json!({
                "startSec": (bucket_start * 10.0).round() / 10.0,
                "endSec": (t * 10.0).round() / 10.0,
                "excerpt": snippet.chars().take(180).collect::<String>()
            }));
            bucket_start = t;
            snippet.clear();
        }
        if snippet.len() < 180 {
            if !snippet.is_empty() {
                snippet.push(' ');
            }
            snippet.push_str(edit::corrected(&d.captions, w));
        }
    }
    if !snippet.is_empty() {
        let end_t = words.last().unwrap().range.end().as_seconds_f64();
        chapters.push(json!({
            "startSec": (bucket_start * 10.0).round() / 10.0,
            "endSec": (end_t * 10.0).round() / 10.0,
            "excerpt": snippet.chars().take(180).collect::<String>()
        }));
    }
    chapters
}

fn build_cut_review_window_data(
    d: &Document,
    source_id: SourceId,
    slice: &[&crate::model::word::Word],
    core_start_local: usize,
    outline: Option<&[Value]>,
) -> Value {
    let mut script = String::new();
    let mut id_to_local = HashMap::with_capacity(slice.len());
    for (idx, w) in slice.iter().enumerate() {
        id_to_local.insert(w.word_id(), idx);
        let text = edit::corrected(&d.captions, w);
        let t = w.range.start().as_seconds_f64();
        let prev_gap = if idx == 0 {
            None
        } else {
            let gap = (w.range.start().0 - slice[idx - 1].range.end().0) as f64
                / FLICKS_PER_SECOND as f64;
            (gap >= 0.45).then_some(gap)
        };
        if idx == 0 || prev_gap.is_some() {
            if let Some(g) = prev_gap {
                script.push_str(&format!(" [pause {g:.1}s]\n"));
            }
            let mins = (t / 60.0).floor() as u64;
            let secs = t - (mins as f64 * 60.0);
            script.push_str(&format!("[{mins:02}:{secs:04.1}] "));
        } else {
            script.push(' ');
        }
        script.push_str(&format!("#{idx} {text}"));
    }
    let rows: Vec<_> = slice
        .iter()
        .enumerate()
        .map(|(idx, w)| {
            let text = edit::corrected(&d.captions, w);
            let t = (w.range.start().as_seconds_f64() * 100.0).round() / 100.0;
            let tag = format!("#{idx}");
            let gap_after = slice.get(idx + 1).and_then(|next| {
                let gap =
                    (next.range.start().0 - w.range.end().0) as f64 / FLICKS_PER_SECOND as f64;
                (gap >= 0.30).then(|| (gap * 100.0).round() / 100.0)
            });
            if let Some(gap) = gap_after {
                json!({"tag": tag, "id": w.word_id(), "text": text, "t": t, "gapAfter": gap})
            } else {
                json!({"tag": tag, "id": w.word_id(), "text": text, "t": t})
            }
        })
        .collect();
    // P2.1: Use `#local_idx` tags (never stripped UUIDs) for filler suggestion endpoints!
    let suggestions: Vec<_> = d
        .cuts
        .for_source(source_id)
        .iter()
        .filter(|c| {
            !c.is_protected()
                && matches!(
                    c.reason,
                    crate::model::cut::CutReason::Filler
                        | crate::model::cut::CutReason::PossibleFiller
                )
                && c.range.start() < slice.last().unwrap().range.end()
                && c.range.end() > slice[0].range.start()
        })
        .filter_map(|c| {
            let mut matching = slice.iter().filter(|w| w.range.overlaps(c.range));
            let first = matching.next()?;
            let last = matching.next_back().unwrap_or(first);
            let fi = *id_to_local.get(&first.word_id())?;
            let li = *id_to_local.get(&last.word_id())?;
            Some(json!({
                "id": c.id,
                "kind": c.reason,
                "from": format!("#{fi}"),
                "to": format!("#{li}"),
                "text": slice[fi..=li]
                    .iter()
                    .map(|w| edit::corrected(&d.captions, w))
                    .collect::<Vec<_>>()
                    .join(" ")
            }))
        })
        .collect();
    let mut payload = json!({
        "sourceId": source_id.as_uuid().to_string(),
        "language": d.captions.language,
        "coreStartLocal": core_start_local,
        "script": script,
        "words": rows,
        "suggestions": suggestions,
        "rulebook": d.project.rulebook_id
    });
    if let Some(ch) = outline {
        payload["sourceOutline"] = json!(ch);
    }
    payload
}

fn wire_input_tokens(job: Job, data: &Value) -> usize {
    let (system, payload) = job_client::build_prompt(job.name(), job.instruction(), data);
    let schema_str = job.schema().to_string();
    job_client::estimate_tokens(&system)
        + job_client::estimate_tokens(&payload)
        + job_client::estimate_tokens(&schema_str)
}

pub fn windows(
    d: &Document,
    job: Job,
    lang: &str,
    only: &[String],
) -> Result<Vec<Window>, &'static str> {
    windows_with_token_budget(d, job, lang, only, 128_000, 8_192)
}

pub(crate) fn windows_for_recipient(
    d: &Document,
    job: Job,
    lang: &str,
    only: &[String],
    recipient: &Recipient,
) -> Result<Vec<Window>, &'static str> {
    let (ctx_limit, output_reserve) = job_client::token_budget_for_recipient(recipient);
    windows_with_token_budget(d, job, lang, only, ctx_limit, output_reserve)
}

pub fn windows_with_token_budget(
    d: &Document,
    job: Job,
    lang: &str,
    only: &[String],
    total_context_tokens: usize,
    reserved_output_tokens: usize,
) -> Result<Vec<Window>, &'static str> {
    let mut out = vec![];
    let selected: HashSet<_> = only.iter().collect();
    if job == Job::Translate
        && (lang == d.captions.language
            || lang == "auto"
            || crate::settings::language(lang).is_none())
    {
        return Err("Choose a supported target language.");
    }
    let make = |data| Window {
        replace_edited: None,
        job,
        lang: lang.into(),
        data,
    };
    let max_input_tokens = total_context_tokens
        .saturating_sub(reserved_output_tokens)
        .max(2_048);

    if job == Job::CutReview {
        for source in d.project.sources() {
            let all_src_words: Vec<_> = d
                .words
                .iter()
                .filter(|w| w.source_id == source.id)
                .collect();
            let words: Vec<_> = all_src_words
                .iter()
                .copied()
                .filter(|w| selected.is_empty() || selected.contains(&w.word_id()))
                .collect();
            if words.is_empty() {
                continue;
            }
            let is_partial = words.len() < all_src_words.len();
            // Fast path: check if the entire slice/source (up to the 6,000-word secondary cap) fits in 1 window.
            if words.len() <= MAX_CUT_REVIEW_WORDS {
                let slice_outline = is_partial.then(|| build_source_outline(d, &all_src_words));
                let mut single =
                    build_cut_review_window_data(d, source.id, &words, 0, slice_outline.as_deref());
                if is_partial {
                    single["partialScope"] = json!(true);
                }
                if wire_input_tokens(job, &single) <= max_input_tokens {
                    out.push(make(single));
                    continue;
                }
            }
            // Multi-window path: attach whole-source chapter outline and binary-search / snap
            // each window end to a sentence or >=0.8s pause boundary within `max_input_tokens`.
            let raw_outline = build_source_outline(d, &words);
            let outline_tokens = job_client::estimate_tokens(&json!(raw_outline).to_string());
            let use_outline =
                (outline_tokens <= max_input_tokens / 5).then_some(raw_outline.as_slice());
            let mut i = 0usize;
            let mut prev_end = 0usize;
            while i < words.len() {
                let hard_upper = (i + MAX_CUT_REVIEW_WORDS).min(words.len());
                let core_start_local = prev_end.saturating_sub(i);
                let mut lo = (i + 64).min(hard_upper);
                let mut hi = hard_upper;
                let full_candidate = build_cut_review_window_data(
                    d,
                    source.id,
                    &words[i..hi],
                    core_start_local,
                    use_outline,
                );
                let chosen_end = if wire_input_tokens(job, &full_candidate) <= max_input_tokens {
                    hi
                } else {
                    let mut best = lo;
                    while lo <= hi {
                        let mid = usize::midpoint(lo, hi);
                        let cand = build_cut_review_window_data(
                            d,
                            source.id,
                            &words[i..mid],
                            core_start_local,
                            use_outline,
                        );
                        if wire_input_tokens(job, &cand) <= max_input_tokens {
                            best = mid;
                            lo = mid + 1;
                        } else {
                            if mid == 0 {
                                break;
                            }
                            hi = mid - 1;
                        }
                    }
                    // Snap back up to 80 words to the nearest sentence boundary or >=0.8s pause.
                    let min_snap = best.saturating_sub(80).max(i + 32).min(best);
                    let mut snapped = best;
                    for k in (min_snap..best).rev() {
                        let punct = words[k - 1].text.ends_with(['.', '!', '?']);
                        let gap = (words[k].range.start().0 - words[k - 1].range.end().0) as f64
                            / FLICKS_PER_SECOND as f64;
                        if punct || gap >= 0.80 {
                            snapped = k;
                            break;
                        }
                    }
                    snapped
                };
                let data = build_cut_review_window_data(
                    d,
                    source.id,
                    &words[i..chosen_end],
                    core_start_local,
                    use_outline,
                );
                out.push(make(data));
                if chosen_end >= words.len() {
                    break;
                }
                prev_end = chosen_end;
                let overlap = WINDOW_OVERLAP_WORDS.min((chosen_end - i) / 2);
                i = chosen_end.saturating_sub(overlap).max(i + 1);
            }
        }
    } else if job == Job::TranscriptCorrect {
        let max_words_per_window = if max_input_tokens >= 32_000 {
            4_500
        } else {
            1_500
        };
        for source in d.project.sources() {
            let words: Vec<_> = d
                .words
                .iter()
                .filter(|w| {
                    w.source_id == source.id
                        && (selected.is_empty() || selected.contains(&w.word_id()))
                })
                .collect();
            let mut i = 0;
            while i < words.len() {
                let end = (i + max_words_per_window).min(words.len());
                let rows: Vec<_> = words[i..end]
                    .iter()
                    .map(|w| json!({"id": w.word_id(), "text": edit::corrected(&d.captions, w)}))
                    .collect();
                out.push(make(json!({
                    "language": d.captions.language,
                    "words": rows,
                    "glossary": d.captions.glossary
                })));
                i = end;
            }
        }
    } else if matches!(job, Job::CaptionBreaks | Job::Translate) {
        let mut rows = vec![];
        for c in cues(d)
            .into_iter()
            .filter(|c| !c.removed && (only.is_empty() || only.contains(&c.id)))
        {
            let text = c.lines.join("\n");
            if job == Job::Translate
                && d.captions
                    .translations
                    .get(lang)
                    .and_then(|t| t.get(&c.id))
                    .is_some_and(|l| {
                        l.status == "edited"
                            || l.status == "reviewed"
                            || (only.is_empty() && l.source_hash == source_hash(&text))
                    })
            {
                continue;
            }
            if job == Job::CaptionBreaks && c.edited {
                continue;
            }
            let mut row = json!({
                "id": c.id,
                "text": text,
                "seconds": c.end - c.start,
                "maxChars": d.captions.rules.max_chars_per_line * d.captions.rules.max_lines
            });
            if job == Job::CaptionBreaks {
                row["words"] = json!(
                    c.words
                        .iter()
                        .map(|w| json!({"id": w.id, "text": w.text}))
                        .collect::<Vec<_>>()
                );
            }
            rows.push(row);
        }
        let max_segments_per_window = if job == Job::CaptionBreaks && max_input_tokens >= 32_000 {
            120
        } else if max_input_tokens >= 32_000 {
            64
        } else {
            32
        };
        for chunk in rows.chunks(max_segments_per_window) {
            let glossary: Vec<_> = d
                .captions
                .glossary
                .iter()
                .filter(|t| t.preserve)
                .map(|t| &t.text)
                .collect();
            out.push(make(json!({
                "language": d.captions.language,
                "target": lang,
                "segments": chunk,
                "rules": d.captions.rules,
                "preserve": glossary
            })));
        }
    }
    Ok(out)
}

fn shape(value: &Value, schema: &Value) -> bool {
    if let Some(opts) = schema["enum"].as_array()
        && !opts.contains(value)
    {
        return false;
    }
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|map| {
            schema["properties"].as_object().is_some_and(|p| {
                p.len() == map.len()
                    && p.iter()
                        .all(|(k, s)| map.get(k).is_some_and(|v| shape(v, s)))
            })
        }),
        Some("array") => value
            .as_array()
            .is_some_and(|a| a.len() <= 3000 && a.iter().all(|v| shape(v, &schema["items"]))),
        Some("string") => value.as_str().is_some_and(|s| s.len() <= 8192),
        Some("boolean") => value.is_boolean(),
        _ => false,
    }
}

fn valid_cut_review_shape(answer: &Value) -> bool {
    let Some(map) = answer.as_object() else {
        return false;
    };
    let str_ok = |v: &Value| v.as_str().is_some_and(|s| s.len() <= 8192);
    let arr_ok = |k: &str| {
        map.get(k)
            .is_none_or(|v| v.as_array().is_some_and(|a| a.len() <= 3000))
    };
    // Modern `retakeCuts` / `protectedSpans` schema (allows omitted optional strings in fixtures).
    if map.contains_key("retakeCuts") || map.contains_key("protectedSpans") {
        let allowed_top = [
            "videoSummary",
            "protectedSpans",
            "preserve",
            "retakeCuts",
            "fillerVerdicts",
        ];
        if !map.keys().all(|k| allowed_top.contains(&k.as_str())) {
            return false;
        }
        if map.get("videoSummary").is_some_and(|v| !str_ok(v)) {
            return false;
        }
        if !arr_ok("protectedSpans")
            || !arr_ok("preserve")
            || !arr_ok("retakeCuts")
            || !arr_ok("fillerVerdicts")
        {
            return false;
        }
        if let Some(rc_arr) = map.get("retakeCuts").and_then(Value::as_array) {
            for item in rc_arr {
                let Some(im) = item.as_object() else {
                    return false;
                };
                if !im.get("from").is_some_and(str_ok) || !im.get("to").is_some_and(str_ok) {
                    return false;
                }
                if let Some(d) = im.get("decision").and_then(Value::as_str)
                    && !matches!(d, "auto_cut" | "ask_user")
                {
                    return false;
                }
            }
        }
        if let Some(fv_arr) = map.get("fillerVerdicts").and_then(Value::as_array) {
            for item in fv_arr {
                if !item.is_object() || !item["isFiller"].is_boolean() {
                    return false;
                }
            }
        }
        return true;
    }
    // Legacy `keep` + `suggestions` + `fillerVerdicts` or 2-key `suggestions` + `fillerVerdicts`.
    let legacy_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "reasoning": {"type": "string"},
            "keep": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                        "reason": {"type": "string"}
                    },
                    "required": ["from", "to", "reason"]
                }
            },
            "suggestions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "kind": {"type": "string", "enum": ["retake", "false_start", "filler", "tangent"]},
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                        "reason": {"type": "string"},
                        "confidence": {"type": "string", "enum": ["high", "low"]}
                    },
                    "required": ["kind", "from", "to", "reason", "confidence"]
                }
            },
            "fillerVerdicts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "suggestionId": {"type": "string"},
                        "isFiller": {"type": "boolean"},
                        "reason": {"type": "string"}
                    },
                    "required": ["suggestionId", "isFiller", "reason"]
                }
            }
        },
        "required": ["reasoning", "keep", "suggestions", "fillerVerdicts"]
    });
    shape(answer, &legacy_schema)
        || (map.len() == 2
            && map.contains_key("suggestions")
            && map.contains_key("fillerVerdicts")
            && shape(
                &json!({
                    "reasoning": "",
                    "keep": [],
                    "suggestions": map["suggestions"],
                    "fillerVerdicts": map["fillerVerdicts"]
                }),
                &legacy_schema,
            ))
}

pub fn apply(
    d: &mut Document,
    w: &Window,
    answer: &Value,
    provider: &str,
) -> Result<(), &'static str> {
    let default_rules = Rules::default();
    let empty_frozen = HashSet::new();
    let empty_silences = BTreeMap::new();
    apply_with_context(
        d,
        w,
        answer,
        provider,
        &empty_frozen,
        &empty_silences,
        Some(&default_rules),
    )
}

pub fn apply_with_context(
    d: &mut Document,
    w: &Window,
    answer: &Value,
    provider: &str,
    frozen: &HashSet<CutId>,
    silences: &BTreeMap<SourceId, Arc<SilenceMap>>,
    rules: Option<&Rules>,
) -> Result<(), &'static str> {
    let valid_shape = match w.job {
        Job::CutReview => valid_cut_review_shape(answer),
        Job::AgentPrompt => valid_agent_prompt_shape(answer),
        _ => shape(answer, &w.job.schema()),
    };
    if !valid_shape {
        return Err("Invalid structured response.");
    }
    let strval = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let rows = |k: &str| answer[k].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let word_ids: HashMap<String, usize> = d
        .words
        .iter()
        .enumerate()
        .map(|(i, w)| (w.word_id(), i))
        .collect();
    let mut window_doc_indices: Vec<usize> = Vec::new();
    let mut tag_to_doc: HashMap<String, usize> = HashMap::new();
    let allowed: HashSet<_> = w.data["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .collect();
    for (local_idx, item) in w.data["words"].as_array().into_iter().flatten().enumerate() {
        let id_str = item["id"].as_str().unwrap_or_default();
        let idx = *word_ids
            .get(id_str)
            .ok_or("Transcript changed. Retry this window.")?;
        if !matches!(w.job, Job::CutReview | Job::AgentPrompt)
            && item["text"] != edit::corrected(&d.captions, &d.words[idx])
        {
            return Err("Transcript changed. Retry this window.");
        }
        window_doc_indices.push(idx);
        tag_to_doc.insert(format!("#{local_idx}"), idx);
        tag_to_doc.insert(local_idx.to_string(), idx);
        if let Some(custom_tag) = item["tag"].as_str() {
            tag_to_doc.insert(custom_tag.to_owned(), idx);
            tag_to_doc.insert(custom_tag.trim_start_matches('#').to_owned(), idx);
        }
        if let Some(src_tag) = item["sourceTag"].as_str() {
            tag_to_doc.insert(src_tag.to_owned(), idx);
        }
    }
    let lookup = |id: &str| {
        let trimmed = id.trim();
        if let Some(&idx) = tag_to_doc.get(trimmed) {
            return Ok(idx);
        }
        word_ids
            .get(trimmed)
            .copied()
            .filter(|_| allowed.contains(trimmed))
            .ok_or("Unknown transcript word.")
    };

    let mut next = d.captions.clone();
    match w.job {
        Job::CutReview => {
            let core_start_local = w.data["coreStartLocal"].as_u64().unwrap_or(0) as usize;
            let allowed_filler_ids: HashSet<String> = w.data["suggestions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s["id"].as_str().map(str::to_owned))
                .collect();
            return planner::apply_cut_review_planned(
                d,
                &window_doc_indices,
                core_start_local,
                &lookup,
                answer,
                provider,
                frozen,
                silences,
                rules,
                &allowed_filler_ids,
            );
        }
        Job::AgentPrompt => {
            let mut contiguous_doc_spans: Vec<(usize, usize)> = Vec::new();
            for &idx in &window_doc_indices {
                if let Some(last) = contiguous_doc_spans.last_mut()
                    && idx == last.1 + 1
                    && d.words[idx].source_id == d.words[last.1].source_id
                {
                    last.1 = idx;
                } else {
                    contiguous_doc_spans.push((idx, idx));
                }
            }
            return planner::apply_agent_prompt_scoped(
                d,
                &w.data,
                &contiguous_doc_spans,
                &lookup,
                answer,
                silences,
                rules,
            );
        }
        Job::TranscriptCorrect => {
            let mut fixes: Vec<Correction> = serde_json::from_value(answer["corrections"].clone())
                .map_err(|_| "Invalid corrections.")?;
            for f in &fixes {
                for id in &f.word_ids {
                    lookup(id)?;
                }
            }
            for p in rows("punctuation") {
                let id = strval(p, "wordId");
                let idx = lookup(&id)?;
                let after = strval(p, "after");
                if after.chars().count() > 3
                    || !after.chars().all(|c| ".?!,;:。！，？、".contains(c))
                {
                    return Err("Invalid punctuation.");
                }
                let existing = fixes.iter_mut().find(|f| f.word_ids.contains(&id));
                let mut words = existing
                    .as_ref()
                    .map(|f| {
                        f.text
                            .split_whitespace()
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec![edit::corrected(&next, &d.words[idx]).into()]);
                let at = existing
                    .as_ref()
                    .and_then(|f| f.word_ids.iter().position(|w| w == &id))
                    .unwrap_or(0);
                let word = words.get_mut(at).ok_or("Invalid correction.")?;
                *word = word
                    .trim_end_matches(|c: char| ".?!,;:。！，？、".contains(c))
                    .into();
                if p["capitalize"] == true
                    && let Some(first) = word.chars().next()
                {
                    *word = first.to_uppercase().collect::<String>() + &word[first.len_utf8()..];
                }
                word.push_str(&after);
                if let Some(f) = existing {
                    f.text = words.join(" ");
                } else {
                    fixes.push(Correction {
                        word_ids: vec![id],
                        text: words.join(" "),
                    });
                }
            }
            if !fixes.is_empty() {
                next = edit::apply(d, Operation::Correct { corrections: fixes })?.0;
            }
        }
        Job::CaptionBreaks | Job::Translate => {
            let current: HashMap<_, _> = cues(d)
                .into_iter()
                .filter(|c| !c.removed)
                .map(|c| (c.id.clone(), c))
                .collect();
            let expected: HashMap<_, _> = w.data["segments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (r["id"].as_str().unwrap(), r["text"].as_str().unwrap()))
                .collect();
            let mut seen = HashSet::new();
            for r in rows(if w.job == Job::Translate {
                "lines"
            } else {
                "breaks"
            }) {
                let id = r[if w.job == Job::Translate {
                    "id"
                } else {
                    "segmentId"
                }]
                .as_str()
                .unwrap();
                if !seen.insert(id) || !expected.contains_key(id) {
                    return Err("Unknown or duplicate caption.");
                }
                let c = current
                    .get(id)
                    .ok_or("Captions changed. Retry this window.")?;
                if c.lines.join("\n") != expected[id] {
                    return Err("Caption text changed. Retry this window.");
                }
                if w.job == Job::Translate {
                    let text = strval(r, "text");
                    if !edit::clean_text(&text) {
                        return Err("Empty translation.");
                    }
                    let track = next.translations.entry(w.lang.clone()).or_default();
                    if track.get(id).is_none_or(|v| v.status == "needs-review")
                        || w.replace_edited.as_ref().is_some_and(|(key, line)| {
                            key == id && line.status == "edited" && track.get(id) == Some(line)
                        })
                    {
                        track.insert(
                            id.into(),
                            Translation {
                                text,
                                status: "needs-review".into(),
                                source_hash: source_hash(expected[id]),
                                engine: provider.into(),
                            },
                        );
                    }
                } else {
                    if c.edited {
                        continue;
                    }
                    let ids: Vec<_> = c.words.iter().map(|w| w.id.clone()).collect();
                    for field in ["newLineAfter", "splitAfter"] {
                        let word = r[field].as_str().unwrap();
                        if word.is_empty() {
                            continue;
                        }
                        let at = ids
                            .iter()
                            .position(|id| id == word)
                            .filter(|i| *i + 1 < ids.len())
                            .ok_or("Unknown break word.")?;
                        if field == "splitAfter" {
                            next.edits.split_after.insert(word.into());
                        } else {
                            let texts: Vec<_> = c.words.iter().map(|w| w.text.as_str()).collect();
                            let sep = if ["zh", "ja"].contains(&next.language.as_str()) {
                                ""
                            } else {
                                " "
                            };
                            let lines = [texts[..=at].join(sep), texts[at + 1..].join(sep)];
                            if next.rules.max_lines >= 2
                                && lines
                                    .iter()
                                    .all(|s| s.chars().count() <= next.rules.max_chars_per_line)
                            {
                                next.edits.text.push(super::TextEdit {
                                    words: ids.clone(),
                                    text: lines.join("\n"),
                                    by: provider.into(),
                                });
                            }
                        }
                    }
                }
            }
            if w.job == Job::Translate && seen.len() != expected.len() {
                return Err("Missing caption translations.");
            }
        }
    }
    d.captions = next;
    Ok(())
}

fn valid_agent_prompt_shape(answer: &Value) -> bool {
    let Some(map) = answer.as_object() else {
        return false;
    };
    let allowed_top = ["reply", "operations", "resolutions", "resolvedQuestionIds"];
    if !map.keys().all(|k| allowed_top.contains(&k.as_str())) {
        return false;
    }
    let str_ok = |v: &Value| v.as_str().is_some_and(|s| s.len() <= 8192);
    if !map.get("reply").is_some_and(str_ok) {
        return false;
    }
    let Some(ops) = map.get("operations").and_then(Value::as_array) else {
        return false;
    };
    if ops.len() > 256 {
        return false;
    }
    for op in ops {
        let Some(om) = op.as_object() else {
            return false;
        };
        if !om
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| matches!(a, "cut" | "restore" | "protect" | "allow_demo_cleanup"))
        {
            return false;
        }
        if !om.get("from").is_some_and(str_ok) || !om.get("to").is_some_and(str_ok) {
            return false;
        }
    }
    if let Some(res) = map.get("resolutions") {
        let Some(arr) = res.as_array() else {
            return false;
        };
        if arr.len() > 128
            || arr.iter().any(|item| {
                !item["passageId"].as_str().is_some_and(|s| !s.is_empty())
                    || !item["optionId"].as_str().is_some_and(|s| !s.is_empty())
            })
        {
            return false;
        }
    }
    true
}

pub fn agent_prompt_window(d: &Document, prompt: &str) -> Result<Window, &'static str> {
    agent_prompt_window_scoped(d, prompt, None, None)
}

pub fn agent_prompt_window_scoped(
    d: &Document,
    prompt: &str,
    playhead_source_id: Option<&str>,
    playhead_sec: Option<f64>,
) -> Result<Window, &'static str> {
    agent_prompt_window_with_budget(d, prompt, playhead_source_id, playhead_sec, 128_000, 8_192)
}

pub(crate) fn agent_prompt_window_for_recipient(
    d: &Document,
    prompt: &str,
    playhead_source_id: Option<&str>,
    playhead_sec: Option<f64>,
    recipient: &Recipient,
) -> Result<Window, &'static str> {
    let (ctx_limit, output_reserve) = job_client::token_budget_for_recipient(recipient);
    agent_prompt_window_with_budget(
        d,
        prompt,
        playhead_source_id,
        playhead_sec,
        ctx_limit,
        output_reserve,
    )
}

pub fn agent_prompt_window_with_budget(
    d: &Document,
    prompt: &str,
    playhead_source_id: Option<&str>,
    playhead_sec: Option<f64>,
    total_context_tokens: usize,
    reserved_output_tokens: usize,
) -> Result<Window, &'static str> {
    let clean_prompt = prompt.trim();
    if clean_prompt.is_empty() {
        return Err("Enter an instruction for the Prompt Agent.");
    }
    if d.words.is_empty() {
        return Err("No transcript words available yet.");
    }
    let max_input_tokens = total_context_tokens
        .saturating_sub(reserved_output_tokens)
        .max(2_048);

    let mut conv_copy = d.clone();
    planner::ensure_conversation_schema(&mut conv_copy);
    let pending_questions: Vec<Value> = conv_copy.conversation["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| q["status"].as_str() == Some("pending"))
        .cloned()
        .collect();

    // Build prioritized candidate indices so recipient budget trimming preserves pending questions,
    // playhead/explicit timestamps, and requested start/end neighborhoods first (`P2-3a`).
    let prioritized_indices: Vec<usize> = {
        let mut ordered: Vec<usize> = Vec::new();
        let mut seen = HashSet::new();
        let max_len = d.words.len();
        fn push_idx(
            idx: usize,
            max_len: usize,
            seen: &mut HashSet<usize>,
            ordered: &mut Vec<usize>,
        ) {
            if idx < max_len && seen.insert(idx) {
                ordered.push(idx);
            }
        }

        let lower_prompt = clean_prompt.to_lowercase();
        let wants_end = ["end", "ending", "closing", "outro", "last", "final"]
            .iter()
            .any(|kw| lower_prompt.contains(kw));
        let wants_start = ["start", "beginning", "opening", "intro", "first"]
            .iter()
            .any(|kw| lower_prompt.contains(kw));

        let mut target_times: Vec<f64> = Vec::new();
        for tok in lower_prompt.split(|c: char| !c.is_ascii_digit() && c != ':') {
            if let Some((m_s, s_s)) = tok.split_once(':')
                && let (Ok(mins), Ok(secs)) = (m_s.parse::<f64>(), s_s.parse::<f64>())
            {
                target_times.push(mins * 60.0 + secs);
            }
        }
        if let Some(ph_s) = playhead_sec {
            target_times.push(ph_s);
        }

        // Priority 1: Pending passages.
        for q in &pending_questions {
            let q_sid = q["sourceId"].as_str().unwrap_or_default();
            let v1_s = q["version1"]["fromSec"].as_f64().unwrap_or(0.0) - 5.0;
            let v2_e = q["version2"]["toSec"].as_f64().unwrap_or(0.0) + 5.0;
            for (idx, w) in d.words.iter().enumerate() {
                if w.source_id.as_uuid().to_string() == q_sid {
                    let t = w.range.start().as_seconds_f64();
                    if t >= v1_s && t <= v2_e {
                        push_idx(idx, max_len, &mut seen, &mut ordered);
                    }
                }
            }
        }

        // Priority 2: Timestamp / playhead neighborhoods.
        for &tt in &target_times {
            for (idx, w) in d.words.iter().enumerate() {
                if playhead_source_id.is_none_or(|sid| w.source_id.as_uuid().to_string() == sid) {
                    let t = w.range.start().as_seconds_f64();
                    if (t - tt).abs() <= 45.0 {
                        push_idx(idx, max_len, &mut seen, &mut ordered);
                    }
                }
            }
        }

        if d.words.len() <= MAX_CUT_REVIEW_WORDS {
            for idx in 0..d.words.len() {
                push_idx(idx, max_len, &mut seen, &mut ordered);
            }
        } else {
            for src in d.project.sources() {
                let src_indices: Vec<usize> = d
                    .words
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.source_id == src.id)
                    .map(|(i, _)| i)
                    .collect();
                if wants_start || (ordered.is_empty() && !wants_end) {
                    for &idx in src_indices.iter().take(600) {
                        push_idx(idx, max_len, &mut seen, &mut ordered);
                    }
                }
                if wants_end {
                    let skip_n = src_indices.len().saturating_sub(800);
                    for &idx in src_indices.iter().skip(skip_n) {
                        push_idx(idx, max_len, &mut seen, &mut ordered);
                    }
                }
            }

            let query_terms: Vec<String> = lower_prompt
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| s.len() >= 4)
                .map(str::to_owned)
                .collect();
            if !query_terms.is_empty() {
                for (idx, w) in d.words.iter().enumerate() {
                    if query_terms.contains(&w.norm) {
                        let lo = idx.saturating_sub(20);
                        let hi = (idx + 20).min(d.words.len() - 1);
                        for k in lo..=hi {
                            if ordered.len() < 5_000 {
                                push_idx(k, max_len, &mut seen, &mut ordered);
                            }
                        }
                    }
                }
            }
            if ordered.is_empty() {
                for idx in 0..d.words.len().min(1_200) {
                    push_idx(idx, max_len, &mut seen, &mut ordered);
                }
            }
            ordered.truncate(5_000);
        }
        ordered
    };

    let source_ord_map: HashMap<SourceId, u32> = d
        .project
        .sources()
        .iter()
        .map(|s| (s.id, s.order))
        .collect();
    let multi_source = d.project.sources().len() > 1;
    let all_word_refs: Vec<&crate::model::word::Word> = d.words.iter().collect();
    let full_outline =
        (d.words.len() > MAX_CUT_REVIEW_WORDS).then(|| build_source_outline(d, &all_word_refs));

    let mut origin_passages = serde_json::Map::new();
    if let Some(psg_obj) = conv_copy.conversation["passages"].as_object() {
        for (pid, pval) in psg_obj {
            origin_passages.insert(
                pid.clone(),
                json!({
                    "generation": pval["generation"].as_u64().unwrap_or(0),
                    "choice": pval["choice"].as_str().unwrap_or("pending"),
                    "userDecided": pval["userDecided"].as_bool().unwrap_or(false),
                }),
            );
        }
    }

    let build_for_count = |keep_count: usize, include_outline: bool| -> Value {
        let mut selected_doc_indices: Vec<usize> = prioritized_indices
            .iter()
            .copied()
            .take(keep_count)
            .collect();
        selected_doc_indices.sort_unstable();

        let mut script = String::new();
        let mut rows = Vec::with_capacity(selected_doc_indices.len());
        let mut contiguous_spans: Vec<[usize; 2]> = Vec::new();
        let mut last_sid: Option<SourceId> = None;
        let mut prev_doc_idx: Option<usize> = None;
        let mut per_source_counter: HashMap<SourceId, usize> = HashMap::new();
        for (full_idx, w) in d.words.iter().enumerate() {
            let local_ord = per_source_counter.entry(w.source_id).or_insert(0);
            if selected_doc_indices.binary_search(&full_idx).is_ok() {
                let s_ord = source_ord_map.get(&w.source_id).copied().unwrap_or(0);
                if last_sid != Some(w.source_id) {
                    if !script.is_empty() {
                        script.push('\n');
                    }
                    script.push_str(&format!(
                        "[Clip {} · sourceId={}]\n",
                        s_ord + 1,
                        w.source_id.as_uuid()
                    ));
                    last_sid = Some(w.source_id);
                    prev_doc_idx = None;
                }
                if let Some(p_idx) = prev_doc_idx
                    && full_idx == p_idx + 1
                {
                    if let Some(last_span) = contiguous_spans.last_mut() {
                        last_span[1] = full_idx;
                    }
                } else {
                    if prev_doc_idx.is_some() {
                        script.push_str(" … ");
                    }
                    contiguous_spans.push([full_idx, full_idx]);
                }
                let t = w.range.start().as_seconds_f64();
                let mins = (t / 60.0).floor() as u64;
                let secs = t - (mins as f64 * 60.0);
                if prev_doc_idx.is_none() || prev_doc_idx.is_some_and(|p| full_idx > p + 1) {
                    script.push_str(&format!("[{mins:02}:{secs:04.1}] "));
                } else {
                    script.push(' ');
                }
                let is_cut = d
                    .cuts
                    .for_source(w.source_id)
                    .iter()
                    .any(|c| c.removes_footage() && c.range.overlaps(w.range));
                let text = edit::corrected(&d.captions, w);
                let display_tag = if multi_source {
                    format!("s{s_ord}#{}", *local_ord)
                } else {
                    format!("#{full_idx}")
                };
                if is_cut {
                    script.push_str(&format!("{display_tag} ~{text}~"));
                } else {
                    script.push_str(&format!("{display_tag} {text}"));
                }
                rows.push(json!({
                    "tag": format!("#{full_idx}"),
                    "sourceTag": format!("s{s_ord}#{}", *local_ord),
                    "id": w.word_id(),
                    "text": text,
                    "cut": is_cut,
                    "t": (t * 100.0).round() / 100.0
                }));
                prev_doc_idx = Some(full_idx);
            }
            *local_ord += 1;
        }

        let mut data = json!({
            "language": d.captions.language,
            "userPrompt": clean_prompt,
            "originProjectId": d.project.id.as_uuid().to_string(),
            "originPassageGenerations": origin_passages,
            "contiguousDocSpans": contiguous_spans,
            "coverageComplete": selected_doc_indices.len() == d.words.len(),
            "totalProjectWords": d.words.len(),
            "includedWords": selected_doc_indices.len(),
            "script": script,
            "words": rows,
            "pendingQuestions": pending_questions,
            "protectedSpans": conv_copy.conversation["protectedSpans"]
        });
        if include_outline && let Some(ref ch) = full_outline {
            data["sourceOutline"] = json!(ch);
        }
        data
    };

    let full_count = prioritized_indices.len();
    let full_data = build_for_count(full_count, true);
    let data = if wire_input_tokens(Job::AgentPrompt, &full_data) <= max_input_tokens {
        full_data
    } else {
        let without_outline = build_for_count(full_count, false);
        if wire_input_tokens(Job::AgentPrompt, &without_outline) <= max_input_tokens {
            without_outline
        } else {
            let mut lo = 1usize.min(full_count);
            let mut hi = full_count;
            let mut best = lo;
            while lo <= hi {
                let mid = usize::midpoint(lo, hi);
                let cand = build_for_count(mid, false);
                if wire_input_tokens(Job::AgentPrompt, &cand) <= max_input_tokens {
                    best = mid;
                    lo = mid + 1;
                } else {
                    if mid <= 1 {
                        break;
                    }
                    hi = mid - 1;
                }
            }
            build_for_count(best, false)
        }
    };

    Ok(Window {
        replace_edited: None,
        job: Job::AgentPrompt,
        lang: d.captions.language.clone(),
        data,
    })
}
