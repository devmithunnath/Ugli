//! Local footage observations and editorial choices for the normal portrait planner.
use super::{
    recipe_planner::{PlanRequestOptions, find_ffmpeg, flicks_to_sec},
    templates::{PhraseCue, ResolvedTemplatePlan},
    word::Word,
};
use crate::{project::Document, tools::ToolContext};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Direction {
    edits: Vec<Edit>,
    used_language_model: bool,
    sampled_frames: usize,
    #[serde(default)]
    passage: Option<usize>,
}
#[derive(Serialize, Deserialize)]
struct Edit {
    phrase: usize,
    first: usize,
    last: usize,
    anchor: usize,
    sound: Option<String>,
    push: bool,
    reason: String,
}

fn run(worker: &Path, request: &[u8], cache: &Path) -> Option<Direction> {
    if let Ok(bytes) = fs::read(cache)
        && let Ok(prior) = serde_json::from_slice::<Direction>(&bytes)
        && (prior.used_language_model
            || cache.metadata().ok()?.modified().ok()?.elapsed().ok()? < Duration::from_secs(300))
    {
        return Some(prior);
    }
    let mut child = Command::new(worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(request).is_ok());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if sent && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(30))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let direction: Direction = serde_json::from_slice(&output.stdout).ok()?;
    let tmp = cache.with_extension(format!("{}.tmp", Uuid::now_v7()));
    if fs::write(&tmp, &output.stdout).is_ok() {
        let _ = fs::rename(&tmp, cache);
    }
    let _ = fs::remove_file(tmp);
    Some(direction)
}

fn cached_direction(doc: &Document, request: &[u8], ctx: &ToolContext<'_>) -> Option<Direction> {
    let worker = find_ffmpeg(ctx)?.with_file_name("ugli-reel-direct");
    let modified = worker
        .metadata()
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let dir = super::reel_styles::folder(ctx, doc, false).ok()?;
    let key = format!(
        "direction-{}-{:x}.json",
        modified.as_nanos(),
        Sha256::digest(request)
    );
    run(&worker, request, &dir.join(key))
}

/// Compare candidate passages across the recording before limiting a short to its duration.
pub(super) fn opening(
    doc: &Document,
    slots: &[super::templates::PlannedSlot],
    style: &str,
    cap: i64,
    ctx: &ToolContext<'_>,
) -> usize {
    use super::recipe_planner::sec_to_flicks;
    let Some(last) = slots.last() else { return 0 };
    if last.edited_end_flicks <= cap && slots.len() <= 48 {
        return 0;
    }
    let mut starts = vec![0];
    for (i, s) in slots.iter().enumerate().skip(1) {
        if last.edited_end_flicks - s.edited_start_flicks >= sec_to_flicks(6.0)
            && (s.source_id != slots[i - 1].source_id
                || s.edited_start_flicks - slots[*starts.last().unwrap()].edited_start_flicks
                    >= sec_to_flicks(12.0))
        {
            starts.push(i);
        }
    }
    if starts.len() < 2 {
        return 0;
    }
    if starts.len() > 12 {
        starts = (0..12)
            .map(|i| starts[i * (starts.len() - 1) / 11])
            .collect();
    }
    let words: HashMap<_, _> = doc.words.iter().map(|w| (w.word_id(), w)).collect();
    let passages: Vec<_> = starts
        .iter()
        .map(|&start| {
            let group: Vec<_> = slots[start..]
                .iter()
                .take(48)
                .take_while(|s| s.edited_end_flicks - slots[start].edited_start_flicks <= cap)
                .collect();
            // Give the director the beginning, middle and payoff of each candidate within context limits.
            let samples = group.len().min(5);
            (0..samples)
                .flat_map(|i| {
                    &group[i * (group.len() - 1) / ((samples - 1).max(1))]
                        .evidence
                        .word_ids
                })
                .filter_map(|id| words.get(id).map(|w| w.text.as_str()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let request = serde_json::json!({"style":style,"phrases":[],"passages":passages});
    cached_direction(doc, request.to_string().as_bytes(), ctx)
        .and_then(|r| r.passage)
        .and_then(|i| starts.get(i).copied())
        .unwrap_or(0)
}

pub(super) fn refine(
    doc: &Document,
    plan: &mut ResolvedTemplatePlan,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) {
    if plan.slots.is_empty() || options.phrase_cues.is_some() {
        return;
    }
    let words: HashMap<_, _> = doc.words.iter().map(|w| (w.word_id(), w)).collect();
    let sources: HashMap<_, _> = doc
        .project
        .sources()
        .iter()
        .map(|s| (s.id.as_uuid().to_string(), s))
        .collect();
    let mut ordered = Vec::new();
    let mut phrases = Vec::new();
    for slot in &plan.slots {
        let Some(source) = sources.get(&slot.source_id) else {
            return;
        };
        let phrase: Vec<&Word> = slot
            .evidence
            .word_ids
            .iter()
            .filter_map(|id| words.get(id).copied())
            .collect();
        if phrase.is_empty() {
            return;
        }
        let speech: Vec<_> = phrase.iter().map(|w| serde_json::json!({"text":w.text, "start":flicks_to_sec(w.range.start().0),"end":flicks_to_sec(w.range.end().0)})).collect();
        phrases.push(serde_json::json!({"path":source.path,"fingerprint":source.file_fingerprint,"words":speech}));
        ordered.push(phrase);
    }
    let Ok(request) =
        serde_json::to_vec(&serde_json::json!({"style":plan.template_id,"phrases":phrases}))
    else {
        return;
    };
    let Some(direction) = cached_direction(doc, &request, ctx) else {
        plan.warnings.push("Local footage analysis was unavailable. Used the timed transcript and cached screen evidence.".into());
        return;
    };
    let mut seen = HashSet::new();
    if direction.edits.len() != ordered.len()
        || !direction.edits.iter().all(|d| {
            ordered.get(d.phrase).is_some_and(|words| {
                d.first <= d.last
                    && d.last - d.first < 5
                    && d.last < words.len()
                    && d.anchor < words.len()
                    && seen.insert(d.phrase)
                    && d.sound
                        .as_deref()
                        .is_none_or(|s| matches!(s, "sfx_chime" | "sfx_whoosh" | "sfx_pop"))
            })
        })
    {
        return;
    }
    let duration = plan.slots.last().map_or(0, |s| s.edited_end_flicks);
    let mut remaining = (flicks_to_sec(duration) / 12.0).ceil().clamp(1.0, 3.0) as usize;
    let mut previous = None;
    for edit in direction.edits {
        let slot = &mut plan.slots[edit.phrase];
        let words = &ordered[edit.phrase];
        let custom_label = (edit.phrase == 0
            && options
                .hook_title
                .as_ref()
                .or(options.premise_line.as_ref())
                .is_some_and(|s| !s.trim().is_empty()))
            || options.slot_overrides.iter().any(|o| {
                o.role == slot.role && o.label.as_ref().is_some_and(|s| !s.trim().is_empty())
            });
        if !custom_label && slot.evidence.ocr_hits.is_empty() {
            let label = words[edit.first..=edit.last]
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let clean = label.trim_matches(|c: char| !c.is_alphanumeric());
            if !clean.is_empty() {
                slot.label = Some(clean.chars().take(48).collect());
            }
        }
        slot.reason = edit.reason;
        slot.cue = None;
        let word = words[edit.anchor];
        let at = slot.edited_start_flicks + word.range.start().0 - slot.start_flicks;
        if remaining > 0
            && (edit.sound.is_some() || edit.push)
            && previous.is_none_or(|before| flicks_to_sec(at - before) >= 2.0)
        {
            slot.cue = Some(PhraseCue {
                word_id: word.word_id(),
                source_flicks: word.range.start().0,
                sound_id: edit.sound,
                punch_in: edit.push,
            });
            remaining -= 1;
            previous = Some(at);
        }
    }
    let method = if direction.used_language_model {
        "On-device language model"
    } else {
        "Local speech and framing analysis"
    };
    plan.fit_reason = format!(
        "{method} used the timed passage with {} sampled frames.",
        direction.sampled_frames
    );
}
