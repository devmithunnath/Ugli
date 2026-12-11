//! Original Ugli clip styles. The template plan binds every graphic to a kept source phrase.
use super::recipe_planner::{PlanRequestOptions, find_ffmpeg, flicks_to_sec, sec_to_flicks};
use super::templates::*;
use crate::{
    cutlist::kept::kept_ranges_for_project,
    model::{project::ProjectCanvas, word::Word},
    project::Document,
    tools::ToolContext,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

pub const STYLES: [(&str, &str, &str, &str); 8] = [
    (
        "layercut",
        "Layercut",
        "Silver headlines behind the speaker with translucent editorial plates.",
        "#CBD5DF",
    ),
    (
        "billboard",
        "Billboard",
        "Oversized lemon words fly behind the speaker as thin captions slide in.",
        "#EBFF38",
    ),
    (
        "spiral",
        "Spiral",
        "Violet ribbons weave around the speaker and frame a frosted keyword card.",
        "#C5A7FF",
    ),
    (
        "eclipse",
        "Eclipse",
        "Cobalt headlines slam in and drift behind the speaker over a dark caption plate.",
        "#3863FF",
    ),
    (
        "wine",
        "Wine",
        "A burgundy set, glass hook card, gold line and orb alternate across phrases.",
        "#8C3652",
    ),
    (
        "aurora",
        "Aurora",
        "Warm editorial type and a gold halo frame each phrase over a karaoke caption.",
        "#F7CD65",
    ),
    (
        "explainer",
        "Explainer",
        "Footage sits in a tilted paper card with a drawn accent and timed italic words.",
        "#EE644B",
    ),
    (
        "retro",
        "Retro",
        "Each phrase becomes a faceless print poster with condensed type and a sunburst.",
        "#B53F35",
    ),
];
pub fn is_clip_style(id: &str) -> bool {
    STYLES.iter().any(|s| s.0 == id)
}
pub fn catalog() -> Vec<VideoTemplate> {
    STYLES.iter().map(|&(id, name, description, accent)| {
        let role = RecipeSlotSpec {
            role: "phrase".into(),
            title: "Spoken phrase".into(),
            min_count: 1,
            max_count: 48,
            min_duration_ms: 1,
            max_duration_ms: 60000,
            text_policy: "Use timed transcript words".into(),
            audio_policy: "Keep the original voice".into(),
            fallback: "Transcribe a take and select a spoken passage.".into(),
        };
        VideoTemplate {
            id: id.into(),
            name: name.into(),
            recipe_version: "1.0".into(),
            tagline: description.into(),
            description: description.into(),
            category: TemplateCategory::ViralReel9x16,
            slot_kind: TemplateSlotKind::FullReel,
            aspect_scope: AspectRatioScope::Portrait9x16Only,
            is_legacy: false,
            is_custom: false,
            accent_hex: accent.into(),
            badge: "Style".into(),
            canvas: ProjectCanvas::Vertical9x16,
            is_beta: false,
            default_duration_sec: 30,
            min_duration_sec: 1,
            max_duration_sec: 60,
            required_roles: vec![role],
            editable_controls: if id == "billboard" {
                ["selected_range","headline","caption","fill","position","layer_order","entrance","delay","sound","phrase_cues","camera_push_in","mute_music"].map(String::from).into()
            } else { ["selected_range","keyword","headline","caption","phrase_cues","camera_push_in","mute_music"].map(String::from).into() },
            supported_render_capabilities: ["sample_preview", "project_preview", "native_mp4"].map(String::from).into(),
            filter_name: name.into(),
            transition_name: "Phrase cuts".into(),
            music_title: music_bed(id).replace('_', " "),
            caption_summary: "Word-timed".into(),
            zoom_summary: "Portrait crop with optional word-timed camera push-in".into(),
            agent_creative_directives: format!("Choose a complete spoken passage and a meaningful keyword per phrase. Inspect the rendered {name} preview before applying."),
            declarative: None,
        }
    }).collect()
}

pub fn music_bed(style: &str) -> &'static str {
    match style {
        "retro" | "billboard" => "studio_groove",
        "spiral" | "eclipse" => "ambient_pulse",
        "aurora" | "wine" => "minimal_piano",
        _ => "lofi_drift",
    }
}

const WEAK_STYLE_KEYWORDS: &[&str] = &[
    "the",
    "then",
    "that",
    "this",
    "these",
    "those",
    "have",
    "has",
    "had",
    "with",
    "what",
    "which",
    "when",
    "where",
    "while",
    "just",
    "like",
    "from",
    "your",
    "yours",
    "about",
    "because",
    "there",
    "their",
    "theirs",
    "they",
    "them",
    "really",
    "very",
    "little",
    "another",
    "toward",
    "towards",
    "into",
    "onto",
    "over",
    "under",
    "after",
    "before",
    "between",
    "through",
    "during",
    "without",
    "within",
    "around",
    "something",
    "anything",
    "everything",
    "nothing",
    "someone",
    "everyone",
    "going",
    "being",
    "having",
    "doing",
    "making",
    "getting",
    "would",
    "could",
    "should",
    "might",
    "until",
    "since",
    "every",
    "other",
    "others",
    "some",
    "many",
    "much",
    "more",
    "most",
    "also",
    "even",
    "still",
    "always",
    "never",
    "maybe",
    "actually",
    "basically",
    "literally",
    "here",
    "were",
    "will",
    "been",
    "than",
    "only",
    "such",
    "each",
    "both",
    "same",
];

fn keyword(words: &[&Word], visible: &BTreeSet<String>) -> String {
    // Favor concrete spoken nouns/verbs and emphasized words over function/quantifier stopwords,
    // with stable first-content-word ties while preserving the creator's original language.
    let mut best = words[0];
    let mut score = 0usize;
    for w in words {
        let char_count = w.norm.chars().count();
        let len = char_count.min(12);
        let is_weak = w.filler || char_count < 3 || WEAK_STYLE_KEYWORDS.contains(&w.norm.as_str());
        let rank = if is_weak {
            0
        } else {
            let dur_ms = ((w.range.end().0 - w.range.start().0).max(0) as f64 * 1000.0
                / crate::time::FLICKS_PER_SECOND as f64)
                .round() as usize;
            let ms_per_char = dur_ms / char_count.max(1);
            // Spoken emphasis bonus when the speaker holds a word longer per character or ends a clause.
            let cadence_bonus = usize::from(ms_per_char >= 65) * 4
                + usize::from(
                    w.text
                        .trim_end_matches(['"', '”'])
                        .ends_with(['.', '!', '?', ',', ';', ':']),
                ) * 3;
            10 + usize::from(emphasis_rank(w, visible)) * 20 + len + cadence_bonus
        };
        if rank > score {
            best = w;
            score = rank;
        }
    }
    if score == 0 {
        // Fallback when every word in a short phrase was a stopword: pick longest non-filler word.
        for w in words {
            let len = w.norm.chars().count();
            if !w.filler && len > best.norm.chars().count() {
                best = w;
            }
        }
    }
    best.text
        .trim_matches(|c: char| !c.is_alphanumeric())
        .chars()
        .take(48)
        .collect()
}
fn emphasis_rank(word: &Word, visible: &BTreeSet<String>) -> u8 {
    if word.filler {
        return 0;
    }
    if visible.contains(&word.word_id()) {
        return 4;
    }
    if word.norm.chars().any(char::is_numeric) {
        return 3;
    }
    match word.norm.as_str() {
        "result" | "finally" | "solved" | "fixed" | "finished" | "won" | "doubled" => 2,
        _ => 0,
    }
}

pub fn resolve_cues(
    doc: &Document,
    plan: &mut ResolvedTemplatePlan,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> Result<(), String> {
    let mut indexes = BTreeMap::new();
    let mut visible = BTreeSet::new();
    let explicit = options.phrase_cues.as_deref();
    let default_sound = plan.audio_policy.accent_sfx_id.clone();
    let mut chosen = None;
    for (index, slot) in plan.slots.iter_mut().enumerate() {
        let source = uuid::Uuid::parse_str(&slot.source_id).map_err(|_| "Invalid phrase source")?;
        let mut words: Vec<_> = doc
            .words
            .iter()
            .filter(|w| {
                w.source_id.as_uuid() == source
                    && w.range.start().0 >= slot.start_flicks
                    && w.range.end().0 <= slot.end_flicks
                    && !w.norm.is_empty()
            })
            .collect();
        words.sort_by_key(|w| w.range.start());
        if words.is_empty() {
            return Err(format!(
                "{} has no timed speech in its selected range.",
                slot.role
            ));
        }
        slot.evidence.word_ids = words.iter().map(|w| w.word_id()).collect();
        let cached_index = indexes.entry(source).or_insert_with(|| {
            let media = doc
                .project
                .sources()
                .iter()
                .find(|s| s.id.as_uuid() == source)?;
            super::recipe_planner::source_screen_index(doc, media, ctx)
        });
        visible.clear();
        if let Some(index) = cached_index {
            // Match a spoken word only while its text is actually visible on the source clock.
            for event in index
                .events
                .iter()
                .filter(|e| e.start_flicks < slot.end_flicks && e.end_flicks > slot.start_flicks)
            {
                for span in event
                    .ocr_texts
                    .iter()
                    .filter(|span| span.confidence >= 0.75)
                {
                    for token in span
                        .text
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|s| s.chars().count() >= 3)
                    {
                        let norm = token.to_lowercase();
                        for word in words.iter().filter(|w| {
                            !w.filler
                                && w.norm == norm
                                && w.range.start().0 < event.end_flicks
                                && w.range.end().0 > event.start_flicks
                        }) {
                            if visible.insert(word.word_id()) {
                                slot.evidence.ocr_hits.push(word.text.clone());
                            }
                        }
                    }
                }
            }
        }
        let label = slot.label.get_or_insert_with(|| keyword(&words, &visible));
        slot.cue = if let Some(requests) = explicit {
            if let Some(req) = requests.iter().find(|req| req.role == slot.role) {
                let word = words
                    .iter()
                    .find(|w| w.word_id() == req.word_id)
                    .ok_or_else(|| format!("The requested cue word is outside {}.", slot.role))?;
                if req.sound_id.as_deref().is_some_and(|id| {
                    !matches!(id, "sfx_pop" | "sfx_chime" | "sfx_whoosh" | "sfx_riser")
                }) || (!req.punch_in && req.sound_id.is_none())
                {
                    return Err("Select a library sound, a camera push-in, or both.".into());
                }
                Some(PhraseCue {
                    word_id: word.word_id(),
                    source_flicks: word.range.start().0,
                    sound_id: req.sound_id.clone(),
                    punch_in: req.punch_in,
                })
            } else {
                None
            }
        } else {
            let headline = label.to_lowercase();
            let word = words.iter().copied().filter(|w| !w.filler).max_by_key(|w| {
                (
                    emphasis_rank(w, &visible),
                    w.norm == headline,
                    std::cmp::Reverse(w.range.start()),
                )
            });
            word.map(|w| {
                let rank = emphasis_rank(w, &visible);
                if chosen.is_none_or(|(_, score)| rank > score) {
                    chosen = Some((index, rank));
                }
                PhraseCue {
                    word_id: w.word_id(),
                    source_flicks: w.range.start().0,
                    sound_id: default_sound.clone(),
                    punch_in: false,
                }
            })
        };
    }
    if let Some(reqs) = explicit {
        if reqs.len() != plan.slots.iter().filter(|s| s.cue.is_some()).count() {
            return Err("Use each existing phrase role at most once in phraseCues.".into());
        }
    } else if plan.template_id != "billboard" {
        for (i, s) in plan.slots.iter_mut().enumerate() {
            if Some(i) != chosen.map(|(i, _)| i) {
                s.cue = None;
            }
        }
    }
    super::reel_direction::refine(doc, plan, options, ctx);
    let first = plan.slots.iter().find_map(|s| {
        let cue = s.cue.as_ref()?;
        Some((
            cue.sound_id.clone()?,
            s.edited_start_flicks + (cue.source_flicks - s.start_flicks),
        ))
    });
    plan.audio_policy.accent_sfx_id = first.as_ref().map(|(id, _)| id.clone());
    plan.audio_policy.accent_at_edited_flicks = first.map(|(_, at)| at);
    // A background indexing job can finish between choosing a draft and applying it.
    // Pin the resolved evidence, so a newer plan cannot overwrite a reviewed plan in cache.
    let mut digest = Sha256::new();
    digest.update(plan.plan_id.as_bytes());
    digest.update(serde_json::to_vec(&plan.slots).map_err(|e| e.to_string())?);
    plan.plan_id = format!(
        "plan-{}-{}",
        plan.template_id,
        &format!("{:x}", digest.finalize())[..12]
    );
    Ok(())
}

pub fn plan(
    doc: &Document,
    template: &VideoTemplate,
    base_revision: u64,
    plan_id: String,
    media_fingerprints: Vec<String>,
    options: &PlanRequestOptions,
    ctx: &ToolContext<'_>,
) -> ResolvedTemplatePlan {
    let mut slots = vec![];
    let mut cursor = 0;
    let cap = sec_to_flicks(f64::from(template.max_duration_sec));
    let selected = options.selected_range.as_ref();
    for kept in kept_ranges_for_project(&doc.project, &doc.cuts).unwrap_or_default() {
        let source = kept.source_id.as_uuid().to_string();
        let mut start = kept.range.start().0;
        let mut end = kept.range.end().0;
        if let Some(sel) = selected {
            if sel.source_id != source {
                continue;
            }
            start = start.max(sel.start_flicks);
            end = end.min(sel.end_flicks);
        }
        let mut words: Vec<_> = doc
            .words
            .iter()
            .filter(|w| {
                w.source_id == kept.source_id
                    && w.range.start().0 >= start
                    && w.range.end().0 <= end
                    && !w.norm.is_empty()
            })
            .collect();
        words.sort_by_key(|w| w.range.start());
        let mut head = 0;
        while head < words.len() {
            let mut tail = head + 1;
            while tail < words.len() && tail - head < 7 {
                let prev = words[tail - 1];
                if prev.text.ends_with(['.', '!', '?', '。', '！', '？'])
                    || words[tail].range.start().0 - prev.range.end().0 > sec_to_flicks(0.55)
                    || words[tail].range.end().0 - words[head].range.start().0 > sec_to_flicks(3.4)
                {
                    break;
                }
                tail += 1;
            }
            let group = &words[head..tail];
            let first = group[0].range.start().0;
            let last = group.last().unwrap().range.end().0;
            // Contiguous phrases keep breath and room tone; do not reintroduce a removed range.
            let stop = if tail < words.len() {
                words[tail].range.start().0.min(last + sec_to_flicks(0.4))
            } else {
                end.min(last + sec_to_flicks(0.2))
            };
            if stop <= first {
                break;
            }
            slots.push(PlannedSlot {
                caption: None,
                cue: None,
                instance_id: format!("phrase-{}-{}", plan_id, slots.len() + 1),
                role: format!("phrase_{}", slots.len() + 1),
                source_id: source.clone(),
                start_flicks: first,
                end_flicks: stop,
                edited_start_flicks: cursor,
                edited_end_flicks: cursor + stop - first,
                label: None,
                evidence: CandidateEvidence {
                    word_ids: group.iter().map(|w| w.word_id()).collect(),
                    ..Default::default()
                },
                alternatives: vec![],
                reason: "Kept transcript phrase and its spoken keyword.".into(),
            });
            cursor += stop - first;
            head = tail;
        }
    }
    let opening = if selected.is_some() {
        0
    } else {
        super::reel_direction::opening(doc, &slots, &template.id, cap, ctx)
    };
    let offset = slots.get(opening).map_or(0, |s| s.edited_start_flicks);
    slots = slots
        .into_iter()
        .skip(opening)
        .take(48)
        .take_while(|s| s.edited_end_flicks - offset <= cap)
        .collect();
    for (i, slot) in slots.iter_mut().enumerate() {
        slot.role = format!("phrase_{}", i + 1);
        slot.edited_start_flicks -= offset;
        slot.edited_end_flicks -= offset;
    }
    if let Some(label) = options
        .hook_title
        .as_ref()
        .or(options.premise_line.as_ref())
        .filter(|s| !s.trim().is_empty())
        && let Some(first) = slots.first_mut()
    {
        first.label = Some(label.trim().chars().take(48).collect());
    }
    let mut audio = PlannedAudioPolicy::silent_voice_first();
    audio.muted = options.mute_music;
    audio.music_library_id = (!options.mute_music).then(|| music_bed(&template.id).into());
    audio.music_gain_db = -26.0;
    audio.music_ducking_db = 0.0;
    if !slots.is_empty() {
        audio.accent_sfx_id = Some(
            match template.id.as_str() {
                "spiral" | "layercut" => "sfx_whoosh",
                "wine" | "aurora" => "sfx_chime",
                _ => "sfx_pop",
            }
            .into(),
        );
    }
    let ready = !slots.is_empty();
    let reason = if ready {
        "Timed graphics to the words in the selected footage."
    } else {
        "Transcribe a clip with spoken words, then select a passage that contains speech."
    };
    ResolvedTemplatePlan {
        plan_id,
        template_id: template.id.clone(),
        template_name: template.name.clone(),
        recipe_version: template.recipe_version.clone(),
        base_revision,
        base_version_id: None,
        media_fingerprints,
        status: if ready {
            PlanStatus::Ready
        } else {
            PlanStatus::NeedsInput
        },
        fit_score: if ready { 1.0 } else { 0.0 },
        fit_reason: reason.into(),
        mode: "phrase_style".into(),
        missing_roles: if ready {
            vec![]
        } else {
            vec!["timed_speech".into()]
        },
        fallback_suggestion: (!ready).then(|| reason.into()),
        premise_line: None,
        slots,
        audio_policy: audio,
        warnings: vec![],
    }
}

pub(super) fn folder(
    ctx: &ToolContext<'_>,
    doc: &Document,
    delivery: bool,
) -> Result<PathBuf, String> {
    let root = if delivery {
        if let Some(path) = ctx.project_path.filter(|p| p.join("CURRENT").is_file()) {
            path.join("assets").join("reel-styles")
        } else {
            crate::settings::paths::OsPaths::resolve()
                .ok_or("Missing user media directory")?
                .app_data_dir
                .join("Reel Media")
                .join(doc.project.id.as_uuid().to_string())
        }
    } else {
        ctx.cache_root
            .map(Path::to_path_buf)
            .or_else(crate::tools::default_cache_root)
            .unwrap_or_else(std::env::temp_dir)
            .join("reel-previews")
            .join(doc.project.id.as_uuid().to_string())
    };
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    Ok(root)
}
struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn stage(dir: &Path) -> Result<Staging, String> {
    let p = dir.join(format!(".render-{}", Uuid::now_v7()));
    fs::create_dir(&p).map_err(|e| e.to_string())?;
    Ok(Staging(p))
}
fn run(command: &mut Command) -> Result<(), String> {
    let result = command.output().map_err(|e| e.to_string())?;
    if result.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Style renderer failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
                .chars()
                .take(600)
                .collect::<String>()
        ))
    }
}
/// Both the preview mixer and the A2 writer consume these same occurrence and clock values.
pub fn sound_cues(plan: &ResolvedTemplatePlan) -> Vec<(Option<&String>, &str, i64)> {
    if is_clip_style(&plan.template_id) {
        plan.slots
            .iter()
            .filter_map(|slot| {
                let cue = slot.cue.as_ref()?;
                Some((
                    Some(&slot.instance_id),
                    cue.sound_id.as_deref()?,
                    slot.edited_start_flicks + (cue.source_flicks - slot.start_flicks),
                ))
            })
            .collect()
    } else {
        plan.audio_policy
            .accent_sfx_id
            .as_deref()
            .zip(plan.audio_policy.accent_at_edited_flicks)
            .map(|(id, at)| (None, id, at))
            .into_iter()
            .collect()
    }
}

pub fn billboard_scene(doc: &Document, slot: &PlannedSlot) -> super::billboard::BillboardScene {
    let mut words: Vec<_> = doc
        .words
        .iter()
        .filter(|w| {
            w.source_id.as_uuid().to_string() == slot.source_id
                && w.range.start().0 >= slot.start_flicks
                && w.range.end().0 <= slot.end_flicks
        })
        .collect();
    words.sort_by_key(|w| w.range.start());
    let starts = words
        .iter()
        .take(512)
        .map(|w| ((w.range.start().0 - slot.start_flicks) / 705600) as u32)
        .collect();
    let mut scene = super::billboard::BillboardScene::new(
        slot.label
            .clone()
            .unwrap_or_default()
            .to_uppercase()
            .chars()
            .take(96)
            .collect(),
        words
            .into_iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(512)
            .collect(),
    );
    if let Some(caption) = &slot.caption {
        scene.caption.clone_from(caption);
    }
    scene.punch_in_source_flicks = slot
        .cue
        .as_ref()
        .filter(|c| c.punch_in)
        .map(|c| c.source_flicks);
    scene.word_starts_ms = starts;
    scene
}
#[allow(clippy::too_many_arguments)]
pub fn render_shot(
    doc: &Document,
    billboard: Option<&super::billboard::BillboardScene>,
    style: &str,
    slot: &PlannedSlot,
    index: usize,
    last_phrase: bool,
    ctx: &ToolContext<'_>,
    delivery: bool,
) -> Result<PathBuf, String> {
    let source = doc
        .project
        .sources()
        .iter()
        .find(|s| s.id.as_uuid().to_string() == slot.source_id)
        .ok_or("Missing style source")?;
    let media_path = source
        .local_path()
        .ok_or("Relink this source on the current machine before rendering.")?;
    let mut spoken: Vec<_> = doc
        .words
        .iter()
        .filter(|w| {
            w.source_id == source.id
                && w.range.start().0 >= slot.start_flicks
                && w.range.end().0 <= slot.end_flicks
        })
        .collect();
    spoken.sort_by_key(|w| w.range.start());
    let words: Vec<_> = spoken
        .into_iter()
        .map(|w| {
            json!({
                "text": w.text,
                "start": flicks_to_sec(w.range.start().0 - slot.start_flicks),
                "end": flicks_to_sec(w.range.end().0 - slot.start_flicks)
            })
        })
        .collect();
    if words.is_empty() {
        return Err("Choose a phrase with timed speech before rendering this style.".into());
    }
    let width = if delivery { 1080 } else { 540 };
    let mut request = json!({
        "source": media_path,
        "fingerprint": source.file_fingerprint,
        "style": style,
        "index": index,
        "width": width,
        "start": flicks_to_sec(slot.start_flicks),
        "duration": flicks_to_sec(slot.end_flicks-slot.start_flicks),
        "keyword": slot.label,
        "words": words,
        "hasAudio": source.has_audio,
        "lastPhrase": last_phrase,
        "rendererVersion": 4
    });
    let push = billboard
        .and_then(|s| s.punch_in_source_flicks)
        .filter(|at| (slot.start_flicks..slot.end_flicks).contains(at))
        .map(|at| flicks_to_sec(at - slot.start_flicks));
    if let Some(at) = push {
        request["punchInAt"] = json!(at);
    }
    if let Some(scene) = billboard.filter(|_| style != "billboard") {
        request["keyword"] = json!(scene.headline);
        let original: Vec<_> = words
            .iter()
            .filter_map(|word| word["text"].as_str())
            .collect();
        if scene.caption != original.join(" ") {
            request["spokenWords"] = json!(original);
            let caption: Vec<_> = scene.caption.split_whitespace().collect();
            let mut cues = Vec::with_capacity(caption.len());
            // Fit replacement copy to the original speech. Whole-word boundaries retain
            // pauses. Extra display words share the spoken word's measured interval.
            let at = |unit: usize, count: usize, end: bool| {
                let scaled = unit * words.len();
                let idx = if end {
                    scaled.saturating_sub(1) / count
                } else {
                    scaled / count
                };
                let start = words[idx]["start"].as_f64().unwrap_or_default();
                let stop = words[idx]["end"].as_f64().unwrap_or(start);
                start + (stop - start) * (scaled - idx * count) as f64 / count as f64
            };
            for (i, text) in caption.iter().enumerate() {
                cues.push(json!({"text":text, "start":at(i, caption.len(), false),
                                 "end":at(i+1, caption.len(), true)}));
            }
            request["words"] = json!(cues);
        }
    }
    if let Some(scene) = billboard.filter(|_| style == "billboard") {
        let mut art = serde_json::to_value(scene).map_err(|e| e.to_string())?;
        art.as_object_mut().unwrap().remove("soundClipId");
        request["keyword"] = json!(scene.headline);
        request["index"] = json!(0);
        request["lastPhrase"] = json!(false);
        request["billboard"] = art;
        // The mask depends only on the decoded source, crop and frame time.
        let mask_key = json!([
            source.path,
            source.file_fingerprint,
            slot.start_flicks,
            slot.end_flicks,
            width,
            push,
            1
        ]);
        let mask_dir = folder(ctx, doc, false)?
            .join(format!("mask-{:x}", Sha256::digest(mask_key.to_string())));
        request["maskDirectory"] = json!(mask_dir);
    }
    let bytes = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    let dir = folder(ctx, doc, delivery)?;
    let file = dir.join(format!("{:x}.mp4", Sha256::digest(&bytes)));
    if file.is_file() {
        return Ok(file);
    }
    let ffmpeg = find_ffmpeg(ctx).ok_or("Missing bundled FFmpeg")?;
    let worker = ffmpeg.with_file_name("ugli-reel-render");
    let tmp = stage(&dir)?;
    let movie = tmp.0.join("shot.mp4");
    if worker.is_file() {
        let spec = tmp.0.join("shot.json");
        fs::write(&spec, bytes).map_err(|e| e.to_string())?;
        run(Command::new(worker).arg(spec).arg(&movie).arg(&ffmpeg))?;
    } else {
        render_shot_pure_rust(&request, &movie, &ffmpeg, &tmp.0, ctx)?;
    }
    fs::rename(movie, &file).map_err(|e| e.to_string())?;
    Ok(file)
}
pub fn preview(
    doc: &Document,
    plan: &ResolvedTemplatePlan,
    ctx: &ToolContext<'_>,
) -> Result<PathBuf, String> {
    let dir = folder(ctx, doc, false)?;
    let mut files = vec![];
    for (i, slot) in plan.slots.iter().enumerate() {
        let scene = billboard_scene(doc, slot);
        files.push(render_shot(
            doc,
            Some(&scene),
            &plan.template_id,
            slot,
            i,
            i + 1 == plan.slots.len(),
            ctx,
            false,
        )?)
    }
    let mut hash = Sha256::new();
    for path in &files {
        hash.update(
            path.file_name()
                .ok_or("Invalid shot path")?
                .as_encoded_bytes(),
        );
    }
    hash.update(serde_json::to_vec(&plan.audio_policy).map_err(|e| e.to_string())?);
    hash.update(serde_json::to_vec(&sound_cues(plan)).map_err(|e| e.to_string())?);
    let out = dir.join(format!("preview-{:x}.mp4", hash.finalize()));
    if out.is_file() {
        return Ok(out);
    }
    let tmp = stage(&dir)?;
    let mut listing = String::new();
    for (i, path) in files.iter().enumerate() {
        // Keep arbitrary user path characters out of ffconcat syntax.
        let link = format!("shot-{i}.mp4");
        fs::hard_link(path, tmp.0.join(&link)).map_err(|e| e.to_string())?;
        listing.push_str(&format!("file '{link}'\n"));
    }
    fs::write(tmp.0.join("list"), listing).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(find_ffmpeg(ctx).ok_or("Missing FFmpeg")?);
    cmd.current_dir(&tmp.0).args([
        "-nostdin", "-v", "error", "-f", "concat", "-safe", "1", "-i", "list",
    ]);
    let duration = flicks_to_sec(
        plan.slots
            .last()
            .ok_or("Empty style plan")?
            .edited_end_flicks,
    );
    let cache = ctx
        .cache_root
        .map(Path::to_path_buf)
        .or_else(crate::tools::default_cache_root)
        .unwrap_or_else(std::env::temp_dir);
    let mut filters = Vec::new();
    let mut mix = String::from("[0:a]");
    let mut inputs = 1;
    if let Some(bed) = &plan.audio_policy.music_library_id {
        let path = crate::audio::library::ensure_library_wav(bed, &cache)?;
        cmd.args(["-stream_loop", "-1", "-i"]).arg(path);
        filters.push(format!("[{inputs}:a]atrim=duration={duration},volume={}dB,afade=t=in:d=0.25,afade=t=out:st={}:d=0.6[music]",plan.audio_policy.music_gain_db,(duration-0.6).max(0.)));
        mix.push_str("[music]");
        inputs += 1;
    }
    for (_, sfx, at) in sound_cues(plan) {
        let path = crate::audio::library::ensure_library_wav(sfx, &cache)?;
        cmd.arg("-i").arg(path);
        filters.push(format!(
            "[{inputs}:a]volume=-8dB,adelay={}:all=1[accent{inputs}]",
            (flicks_to_sec(at) * 1000.).round()
        ));
        mix.push_str(&format!("[accent{inputs}]"));
        inputs += 1;
    }
    if inputs > 1 {
        filters.push(format!(
            "{mix}amix=inputs={inputs}:normalize=0:duration=first[a]"
        ));
        cmd.arg("-filter_complex")
            .arg(filters.join(";"))
            .args(["-map", "0:v", "-map", "[a]", "-c:v", "copy", "-c:a", "aac"]);
    } else {
        cmd.args(["-c", "copy"]);
    }
    run(cmd.args(["-movflags", "+faststart", "preview.mp4"]))?;
    fs::rename(tmp.0.join("preview.mp4"), &out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn parse_style_hex_rgba(hex: &str, alpha: u8) -> [u8; 4] {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        )
    {
        return [r, g, b, alpha];
    }
    [236, 255, 56, alpha]
}

fn add_rounded_backdrop_rgba(
    fg: &crate::typography::RasterizedTextBuffer,
    bg_rgba: [u8; 4],
    pad_x: u32,
    pad_y: u32,
    radius: f32,
) -> (u32, u32, Vec<u8>) {
    let out_w = (fg.width + pad_x * 2).max(2);
    let out_h = (fg.height + pad_y * 2).max(2);
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let r = radius.max(0.0).min(out_w.min(out_h) as f32 * 0.5);
    let r2 = r * r;

    for y in 0..out_h {
        for x in 0..out_w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let cx = fx.clamp(r, out_w as f32 - r);
            let cy = fy.clamp(r, out_h as f32 - r);
            let dist2 = (fx - cx) * (fx - cx) + (fy - cy) * (fy - cy);
            if dist2 <= r2 {
                let i = ((y * out_w + x) as usize) * 4;
                out[i] = bg_rgba[0];
                out[i + 1] = bg_rgba[1];
                out[i + 2] = bg_rgba[2];
                out[i + 3] = bg_rgba[3];
            }
        }
    }

    for y in 0..fg.height {
        for x in 0..fg.width {
            let si = ((y * fg.width + x) as usize) * 4;
            let sa = fg.straight_rgba[si + 3] as f32 / 255.0;
            if sa <= 0.0 {
                continue;
            }
            let dx = x + pad_x;
            let dy = y + pad_y;
            let di = ((dy * out_w + dx) as usize) * 4;
            let da = out[di + 3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a > 1e-5 {
                for c in 0..3 {
                    let sc = fg.straight_rgba[si + c] as f32;
                    let dc = out[di + c] as f32;
                    out[di + c] = ((sc * sa + dc * da * (1.0 - sa)) / out_a)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
                out[di + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    (out_w, out_h, out)
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| "Invalid RGBA buffer dimensions".to_owned())?;
    img.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("Failed writing style PNG: {e}"))
}

fn write_gray_alpha_pam(path: &Path, width: u32, height: u32, alpha: &[u8]) -> Result<(), String> {
    let pixels = (width as usize) * (height as usize);
    let header = format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    );
    let mut out = Vec::with_capacity(header.len() + pixels * 4);
    out.extend_from_slice(header.as_bytes());
    for i in 0..pixels {
        let a = alpha.get(i).copied().unwrap_or(0);
        out.extend_from_slice(&[a, a, a, 255]);
    }
    fs::write(path, out).map_err(|e| format!("Failed writing mask PAM: {e}"))
}

fn pick_cross_platform_h264_encoder(ffmpeg: &Path) -> &'static str {
    if cfg!(target_os = "macos")
        && Command::new(ffmpeg)
            .args(["-nostdin", "-hide_banner", "-encoders"])
            .output()
            .ok()
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("h264_videotoolbox"))
    {
        "h264_videotoolbox"
    } else {
        "libx264"
    }
}

/// Cross-platform pure-Rust + bundled-FFmpeg portrait style shot compositor used whenever
/// the macOS-only `ugli-reel-render` Swift helper is absent (Ugli Core on macOS, Windows, Linux).
fn render_shot_pure_rust(
    request: &serde_json::Value,
    dest_movie: &Path,
    ffmpeg: &Path,
    work_dir: &Path,
    ctx: &ToolContext<'_>,
) -> Result<(), String> {
    use crate::typography::{TextRasterRequest, build_isolated_font_system, rasterize_text_rgba};
    use cosmic_text::{Align, SwashCache};

    let style = request["style"].as_str().unwrap_or("billboard");
    let source_path = request["source"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing shot source path")?;
    let width = (request["width"].as_u64().unwrap_or(540) as u32).clamp(360, 2160);
    let w = (width / 2) * 2;
    let h = ((w * 16 / 9) / 2) * 2;
    let start_sec = request["start"].as_f64().unwrap_or(0.0).max(0.0);
    let dur_sec = request["duration"]
        .as_f64()
        .unwrap_or(1.0)
        .clamp(0.1, 180.0);
    let has_audio = request["hasAudio"].as_bool().unwrap_or(true);
    let punch_in_at = request["punchInAt"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0);

    let (default_accent, plate_hex, font_family, italic, use_plate, default_behind) = match style {
        "layercut" => ("#DAE3EF", "#202731", "Anton", false, true, true),
        "billboard" => ("#ECFF38", "#202522", "Anton", false, false, true),
        "spiral" => ("#C5A7FF", "#302842", "Montserrat", false, true, false),
        "eclipse" => ("#3863FF", "#131625", "Anton", false, false, true),
        "wine" => ("#F9CE82", "#500F27", "Playfair Display", true, true, false),
        "aurora" => ("#F7CD65", "#382B16", "Playfair Display", true, true, false),
        "explainer" => ("#EE644B", "#261E18", "Playfair Display", false, true, false),
        "retro" => ("#FFD691", "#A93027", "Anton", false, true, false),
        _ => ("#ECFF38", "#202522", "Anton", false, false, false),
    };

    let bb = request.get("billboard");
    let headline_raw = bb
        .and_then(|b| b["headline"].as_str())
        .or_else(|| request["keyword"].as_str())
        .unwrap_or("")
        .trim();
    let headline = headline_raw.to_uppercase();
    let caption_text = bb
        .and_then(|b| b["caption"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            request["words"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v["text"].as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default()
        });
    let fill_hex = bb
        .and_then(|b| b["fill"].as_str())
        .unwrap_or(default_accent);
    let x_pct = bb.and_then(|b| b["x"].as_u64()).unwrap_or(50).clamp(10, 90) as f64 / 100.0;
    let y_pct = bb
        .and_then(|b| b["y"].as_u64())
        .unwrap_or(if default_behind { 24 } else { 22 })
        .clamp(10, 85) as f64
        / 100.0;
    let caption_y_pct = bb
        .and_then(|b| b["captionY"].as_u64())
        .unwrap_or(73)
        .clamp(18, 91) as f64
        / 100.0;
    let want_behind = bb
        .and_then(|b| b["behind"].as_bool())
        .unwrap_or(default_behind);
    let entrance = bb.and_then(|b| b["entrance"].as_str()).unwrap_or("left");
    let delay_sec = bb.and_then(|b| b["delayMs"].as_u64()).unwrap_or(0).min(800) as f64 / 1000.0;

    let fonts_override = ctx
        .resources
        .map(|r| r.join("creative/fonts"))
        .filter(|d| d.join("fonts_manifest.json").is_file());
    let mut font_system = build_isolated_font_system(fonts_override.as_deref(), &[])?;
    let mut swash_cache = SwashCache::new();
    let scale_k = f64::from(w) / 540.0;

    let mut headline_png: Option<(PathBuf, u32, u32)> = None;
    if !headline.is_empty() {
        let char_len = headline.chars().count().max(1);
        let base_px = if char_len <= 5 {
            106.0
        } else if char_len <= 8 {
            84.0
        } else if char_len <= 12 {
            66.0
        } else {
            52.0
        };
        let font_px = (base_px * scale_k) as f32;
        let max_w = (f64::from(w) * 0.84) as f32;
        let fg = rasterize_text_rgba(
            &mut font_system,
            &mut swash_cache,
            &TextRasterRequest {
                text: &headline,
                font_id_or_family: font_family,
                font_size_px: font_px,
                line_height_mult: 1.05,
                weight: 800,
                italic,
                color_rgba: parse_style_hex_rgba(fill_hex, 255),
                max_width_px: Some(max_w),
                padding_px: (8.0 * scale_k).round() as u32,
                align: Some(Align::Center),
            },
        )?;
        let p = work_dir.join("headline.png");
        if use_plate {
            let (pw, ph, rgba) = add_rounded_backdrop_rgba(
                &fg,
                parse_style_hex_rgba(plate_hex, 218),
                (18.0 * scale_k).round() as u32,
                (10.0 * scale_k).round() as u32,
                (14.0 * scale_k) as f32,
            );
            write_rgba_png(&p, pw, ph, &rgba)?;
            headline_png = Some((p, pw, ph));
        } else {
            // Subtle dark backing pad when no solid plate is used so light footage keeps crisp contrast
            let (pw, ph, rgba) = add_rounded_backdrop_rgba(
                &fg,
                [16, 18, 22, if want_behind { 0 } else { 150 }],
                4,
                2,
                8.0,
            );
            write_rgba_png(&p, pw, ph, &rgba)?;
            headline_png = Some((p, pw, ph));
        }
    }

    let mut caption_png: Option<(PathBuf, u32, u32)> = None;
    if !caption_text.trim().is_empty() {
        let cap_px = (22.0 * scale_k) as f32;
        let fg = rasterize_text_rgba(
            &mut font_system,
            &mut swash_cache,
            &TextRasterRequest {
                text: caption_text.trim(),
                font_id_or_family: "Inter",
                font_size_px: cap_px,
                line_height_mult: 1.28,
                weight: 600,
                italic: false,
                color_rgba: [250, 250, 252, 255],
                max_width_px: Some((f64::from(w) * 0.80) as f32),
                padding_px: (6.0 * scale_k).round() as u32,
                align: Some(Align::Center),
            },
        )?;
        let (pw, ph, rgba) = add_rounded_backdrop_rgba(
            &fg,
            parse_style_hex_rgba(plate_hex, 204),
            (16.0 * scale_k).round() as u32,
            (9.0 * scale_k).round() as u32,
            (12.0 * scale_k) as f32,
        );
        let p = work_dir.join("caption.png");
        write_rgba_png(&p, pw, ph, &rgba)?;
        caption_png = Some((p, pw, ph));
    }

    // Optional ONNX speaker cutout when `want_behind` is requested.
    let mut matte_pam: Option<PathBuf> = None;
    if want_behind && headline_png.is_some() {
        let mut ort_dirs: Vec<PathBuf> = Vec::new();
        if let Some(res) = ctx.resources {
            ort_dirs.push(res.join("lib"));
            ort_dirs.push(res.join("onnxruntime"));
            ort_dirs.push(res.to_path_buf());
        }
        if let Some(bin_dir) = ffmpeg.parent() {
            ort_dirs.push(bin_dir.to_path_buf());
            if let Some(parent) = bin_dir.parent() {
                ort_dirs.push(parent.join("lib"));
            }
        }
        let ort_refs: Vec<&Path> = ort_dirs.iter().map(PathBuf::as_path).collect();
        let base_vf =
            format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},setsar=1");
        let mid_sec = start_sec + dur_sec * 0.5;
        if let Ok(rgb) = crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
            Path::new(source_path),
            mid_sec,
            w,
            h,
            Some(&base_vf),
            ffmpeg,
        ) && let Ok(matte) = crate::media::matting_onnx::segment_person_alpha_rgb24(
            &rgb, w, h, None, None, &ort_refs,
        ) && matte.foreground_coverage_ratio > 0.02
        {
            let pam = work_dir.join("matte.pam");
            if write_gray_alpha_pam(&pam, w, h, &matte.alpha_mask).is_ok() {
                matte_pam = Some(pam);
            }
        }
    }

    // Verify whether source actually contains an audio stream when `has_audio` is true.
    let source_has_real_audio = has_audio && {
        let ffprobe = ffmpeg.with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        });
        if ffprobe.is_file() {
            Command::new(&ffprobe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "stream=codec_type",
                    "-of",
                    "csv=p=0",
                ])
                .arg(source_path)
                .output()
                .ok()
                .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        } else {
            true
        }
    };

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-nostdin", "-v", "error", "-y"]);
    // Input 0: source video
    cmd.args([
        "-ss",
        &format!("{start_sec:.6}"),
        "-t",
        &format!("{dur_sec:.6}"),
        "-i",
        source_path,
    ]);
    // Input 1: audio (source or silent 48 kHz stereo `anullsrc` so concat preview `[0:a]` never fails)
    if source_has_real_audio {
        cmd.args([
            "-ss",
            &format!("{start_sec:.6}"),
            "-t",
            &format!("{dur_sec:.6}"),
            "-i",
            source_path,
        ]);
    } else {
        cmd.args([
            "-f",
            "lavfi",
            "-t",
            &format!("{dur_sec:.6}"),
            "-i",
            "anullsrc=r=48000:cl=stereo",
        ]);
    }

    let mut next_in = 2usize;
    let headline_in = if let Some((ref p, _, _)) = headline_png {
        cmd.args(["-loop", "1", "-t", &format!("{dur_sec:.6}"), "-i"])
            .arg(p);
        let idx = next_in;
        next_in += 1;
        Some(idx)
    } else {
        None
    };
    let matte_in = if let Some(ref p) = matte_pam {
        cmd.args(["-loop", "1", "-t", &format!("{dur_sec:.6}"), "-i"])
            .arg(p);
        let idx = next_in;
        next_in += 1;
        Some(idx)
    } else {
        None
    };
    let caption_in = if let Some((ref p, _, _)) = caption_png {
        cmd.args(["-loop", "1", "-t", &format!("{dur_sec:.6}"), "-i"])
            .arg(p);
        let idx = next_in;
        Some(idx)
    } else {
        None
    };

    let mut filters: Vec<String> = Vec::new();
    let mut cur_v = "vbase".to_owned();
    if style == "retro" {
        // Stylized print poster background tint
        filters.push(format!(
            "[0:v]fps=30,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},hue=s=0.35:b=-0.6,setsar=1,format=yuv420p[{cur_v}]"
        ));
    } else if let Some(at) = punch_in_at {
        let zoom_w = (((f64::from(w) * 1.12).round() as u32) / 2) * 2;
        let zoom_h = (((f64::from(h) * 1.12).round() as u32) / 2) * 2;
        filters.push(format!(
            "[0:v]fps=30,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},setsar=1,split=2[vnrm][vpnc];\
             [vpnc]scale={zoom_w}:{zoom_h}:flags=bilinear,crop={w}:{h}:(iw-ow)/2:(ih-oh)/2,setsar=1[vpncz];\
             [vnrm][vpncz]overlay=0:0:enable='gte(t,{at:.4})',setsar=1,format=yuv420p[{cur_v}]"
        ));
    } else {
        filters.push(format!(
            "[0:v]fps=30,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},setsar=1,format=yuv420p[{cur_v}]"
        ));
    }

    if let (Some(h_in), Some((_, hw, hh))) = (headline_in, &headline_png) {
        let target_x = (f64::from(w) * x_pct - f64::from(*hw) * 0.5).round() as i32;
        let target_y = (f64::from(h) * y_pct - f64::from(*hh) * 0.5).round() as i32;
        let x_expr = match entrance {
            "left" => format!(
                "'if(lt(t,{delay_sec:.4}),-{hw},{target_x}-({target_x}+{hw})*pow(1-min(1,(t-{delay_sec:.4})/0.24),3))'"
            ),
            "right" => format!(
                "'if(lt(t,{delay_sec:.4}),{w},{target_x}+({w}-{target_x})*pow(1-min(1,(t-{delay_sec:.4})/0.24),3))'"
            ),
            _ => format!("{target_x}"),
        };
        let enable_expr = format!("enable='gte(t,{delay_sec:.4})'");
        if let Some(m_in) = matte_in {
            filters.push(format!(
                "[{cur_v}]split=2[vbg][vfg];\
                 [vbg][{h_in}:v]overlay=x={x_expr}:y={target_y}:format=auto:alpha=straight:{enable_expr}[vmid];\
                 [vfg]format=rgba[vfgrgba];\
                 [{m_in}:v]scale={w}:{h},format=gray[vmask];\
                 [vfgrgba][vmask]alphamerge[vcut];\
                 [vmid][vcut]overlay=0:0:format=auto:alpha=straight,setsar=1,format=yuv420p[vhdone]"
            ));
        } else {
            filters.push(format!(
                "[{cur_v}][{h_in}:v]overlay=x={x_expr}:y={target_y}:format=auto:alpha=straight:{enable_expr},setsar=1,format=yuv420p[vhdone]"
            ));
        }
        cur_v = "vhdone".to_owned();
    }

    if let (Some(c_in), Some((_, cw, ch))) = (caption_in, &caption_png) {
        let cx = ((f64::from(w) - f64::from(*cw)) * 0.5).round() as i32;
        let cy = (f64::from(h) * caption_y_pct - f64::from(*ch) * 0.5).round() as i32;
        filters.push(format!(
            "[{cur_v}][{c_in}:v]overlay=x={cx}:y={cy}:format=auto:alpha=straight,setsar=1,format=yuv420p[vcdone]"
        ));
        cur_v = "vcdone".to_owned();
    }

    filters.push(
        "[1:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=duration="
            .to_owned()
            + &format!("{dur_sec:.6},asetpts=PTS-STARTPTS[aout]"),
    );

    let enc = pick_cross_platform_h264_encoder(ffmpeg);
    cmd.arg("-filter_complex").arg(filters.join(";")).args([
        "-map",
        &format!("[{cur_v}]"),
        "-map",
        "[aout]",
        "-r",
        "30",
        "-t",
        &format!("{dur_sec:.6}"),
        "-c:v",
        enc,
    ]);
    if enc == "h264_videotoolbox" {
        cmd.args(["-b:v", if w <= 540 { "3M" } else { "9M" }]);
    } else {
        cmd.args(["-preset", "veryfast", "-crf", "20"]);
    }
    cmd.args([
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-movflags",
        "+faststart",
    ])
    .arg(dest_movie);
    run(&mut cmd)
}
