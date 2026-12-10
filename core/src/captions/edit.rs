//! Apply a validated operation to a frozen document. The caller commits the result atomically.
use super::{Captions, Rules, Style, TextEdit, cues};
use crate::project::Document;
use serde::Deserialize;
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Operation {
    Visual {
        revision: u64,
        change: super::appearance::VisualEdit,
    },
    FixNames {
        value: bool,
    },
    SpeechChoice {
        region: String,
        model: String,
        local: bool,
    },
    TranslationText {
        id: String,
        lang: String,
        text: String,
    },
    ReviewTranslation {
        id: String,
        lang: String,
    },

    Replace {
        find: String,
        replacement: String,
    },
    Glossary {
        term: super::Term,
    },
    Correct {
        corrections: Vec<Correction>,
    },
    Enabled {
        value: bool,
    },
    HideFillers {
        value: bool,
    },
    Style {
        value: Style,
    },
    Rules {
        value: Rules,
    },
    Text {
        id: String,
        text: String,
    },
    Split {
        id: String,
        after: String,
    },
    Merge {
        id: String,
    },
    Timing {
        id: String,
        edge: String,
        delta: f64,
        snap: bool,
    },
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Correction {
    pub word_ids: Vec<String>,
    pub text: String,
}
pub fn normalized(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}
fn lexical(s: &str) -> bool {
    clean_text(s)
        && s.len() <= 256
        && s.split_whitespace().count() == 1
        && !normalized(s).is_empty()
}
pub fn corrected<'a>(p: &'a Captions, w: &'a crate::model::word::Word) -> &'a str {
    p.edits
        .corrections
        .get(&w.word_id())
        .map_or(w.text.as_str(), String::as_str)
}
pub fn clean_text(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 8192 && !s.chars().any(|c| c.is_control() && c != '\n')
}
pub fn apply(d: &Document, op: Operation) -> Result<(Captions, &'static str), &'static str> {
    let mut p = d.captions.clone();
    let label = match op {
        Operation::Visual { change, .. } => change.apply(d, &mut p)?,
        Operation::FixNames { value } => {
            p.fix_names = value;
            "Change transcript correction preference"
        }
        Operation::SpeechChoice {
            region,
            model,
            local,
        } => {
            if !["eu", "jp", "us"].contains(&region.as_str())
                || model.is_empty()
                || model.len() > 256
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            {
                return Err("Unknown speech service.");
            }
            p.consent.retain(|c| !c.starts_with("speech:"));
            p.consent.insert(if local {
                "speech:local".into()
            } else {
                format!("speech:soniox:{region}:{model}")
            });
            "Change project transcription"
        }
        Operation::TranslationText { id, lang, text } => {
            if !clean_text(&text)
                || lang == p.language
                || crate::settings::language(&lang).is_none()
            {
                return Err("Invalid translated line.");
            }
            let cue = cues(d)
                .into_iter()
                .find(|c| c.id == id && !c.removed)
                .ok_or("Unknown caption.")?;
            let line = p
                .translations
                .get_mut(&lang)
                .ok_or("Unknown translation track.")?;
            line.insert(
                id,
                super::Translation {
                    text: text.trim().into(),
                    status: "edited".into(),
                    source_hash: super::source_hash(&cue.lines.join("\n")),
                    engine: "user".into(),
                },
            );
            "Edit translation"
        }
        Operation::ReviewTranslation { id, lang } => {
            let cue = cues(d)
                .into_iter()
                .find(|c| c.id == id && !c.removed)
                .ok_or("Unknown caption.")?;
            let line = p
                .translations
                .get_mut(&lang)
                .and_then(|t| t.get_mut(&id))
                .filter(|l| !l.text.is_empty())
                .ok_or("Translate this line before reviewing.")?;
            line.status = "reviewed".into();
            line.source_hash = super::source_hash(&cue.lines.join("\n"));
            "Review translation"
        }
        Operation::Glossary { term } => {
            if !term.valid() {
                return Err("Enter a valid glossary term.");
            }
            p.glossary
                .retain(|t| t.text.to_lowercase() != term.text.to_lowercase());
            if p.glossary.len() >= 512 {
                return Err("The glossary is full.");
            }
            p.glossary.push(term);
            "Update glossary"
        }
        Operation::Correct { corrections } => {
            if corrections.is_empty() || corrections.len() > 2000 {
                return Err("Invalid corrections.");
            }
            let indices: std::collections::HashMap<_, _> = d
                .words
                .iter()
                .enumerate()
                .map(|(i, w)| (w.word_id(), i))
                .collect();
            let mut modified = std::collections::HashSet::new();
            for correction in corrections {
                let terms: Vec<_> = correction.text.split_whitespace().collect();
                if terms.len() != correction.word_ids.len()
                    || !(1..=3).contains(&terms.len())
                    || !terms.iter().all(|t| lexical(t))
                {
                    return Err("Corrections must preserve word count.");
                }
                let i = *indices
                    .get(&correction.word_ids[0])
                    .ok_or("Unknown word.")?;
                for (j, (id, term)) in correction.word_ids.into_iter().zip(terms).enumerate() {
                    if indices.get(&id) != Some(&(i + j))
                        || d.words[i + j].source_id != d.words[i].source_id
                        || !modified.insert(id.clone())
                    {
                        return Err("Corrections must use consecutive words in one take.");
                    }
                    p.edits.corrections.insert(id, term.into());
                }
            }
            "Correct transcript words"
        }
        Operation::Replace { find, replacement } => {
            if !lexical(&find) || !lexical(&replacement) {
                return Err("Enter one word in each field.");
            }
            let search = normalized(&find);
            for w in &d.words {
                let original = corrected(&d.captions, w);
                if normalized(original) == search {
                    let body = original.trim_matches(|c: char| !c.is_alphanumeric());
                    let fixed = original.replacen(body, replacement.trim(), 1);
                    p.edits.corrections.insert(w.word_id(), fixed);
                }
            }
            "Replace transcript words"
        }
        Operation::Enabled { value } => {
            p.enabled = value;
            "Toggle captions"
        }
        Operation::HideFillers { value } => {
            p.hide_fillers = value;
            "Change filler visibility"
        }
        Operation::Style { mut value } if value.valid() => {
            value.viral_preset = value
                .viral_preset
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                .and_then(super::viral::canonical_viral_caption_preset)
                .map(str::to_owned);
            let viral_spec = value
                .viral_preset
                .as_deref()
                .and_then(super::viral::find_viral_caption_preset);
            let kinetic_highlight = value.active_word_highlight;
            let hi_color = value.highlight_color.clone();
            let hi_bg = if value.highlight_style == "pill" {
                "box".to_string()
            } else {
                value.background.clone()
            };
            let preset = value.preset.clone();
            let pos_y = value
                .y_norm
                .unwrap_or(if value.position == "top" { 0.16 } else { 0.80 });
            let color_hex = match value.color.as_str() {
                "yellow" => "#FFE600",
                "lime" => "#B9F26B",
                "sky" => "#7DD4FF",
                _ => viral_spec
                    .as_ref()
                    .map(|s| s.default_primary_hex.as_str())
                    .unwrap_or("#FFFFFF"),
            };
            let size_px: u16 = match value.size.as_str() {
                "small" => 48,
                "large" => 76,
                _ => 62,
            };
            let weight: u16 = viral_spec.as_ref().map(|s| s.default_weight).unwrap_or(
                if preset == "bold" || value.highlight_style == "scale_pop" {
                    800
                } else {
                    600
                },
            );
            let avoid_bubble = value.avoid_bubble;
            let normalized_font_id = value
                .font_id
                .as_deref()
                .and_then(crate::typography::canonical_font_id);
            let custom_font_family = normalized_font_id
                .as_deref()
                .and_then(crate::typography::canonical_font_family_name);
            let has_viral_or_y = value.viral_preset.is_some() || value.y_norm.is_some();
            value.font_id = normalized_font_id;
            p.style = value;
            p.visuals.style = if kinetic_highlight || custom_font_family.is_some() || has_viral_or_y
            {
                Some(super::appearance::Appearance {
                    preset,
                    font: custom_font_family.unwrap_or_else(|| "Inter".into()),
                    weight,
                    size: size_px,
                    color: color_hex.into(),
                    background: hi_bg,
                    position: super::appearance::Position { x: 0.5, y: pos_y },
                    highlight: kinetic_highlight,
                    highlight_color: hi_color,
                    avoid_bubble,
                })
            } else {
                None
            };
            "Change caption style"
        }
        Operation::Rules { value } if value.valid() => {
            p.rules = value;
            "Change line rules"
        }
        Operation::Style { .. } | Operation::Rules { .. } => {
            return Err("Invalid caption settings.");
        }
        other => {
            let id = match &other {
                Operation::Text { id, .. }
                | Operation::Split { id, .. }
                | Operation::Merge { id }
                | Operation::Timing { id, .. } => id,
                _ => unreachable!(),
            };
            let items = cues(d);
            let i = items
                .iter()
                .position(|c| &c.id == id)
                .ok_or("Caption changed. Select it again.")?;
            let cue = &items[i];
            let mut ids: Vec<_> = cue.words.iter().map(|w| w.id.clone()).collect();
            match other {
                Operation::Text { text, .. } => {
                    if !clean_text(&text) || text.lines().count() > p.rules.max_lines {
                        return Err("Enter valid caption text within the line limit.");
                    }
                    p.edits
                        .text
                        .retain(|e| !e.words.iter().any(|w| ids.contains(w)));
                    p.edits.text.push(TextEdit {
                        words: ids,
                        text: text.trim().into(),
                        by: "user".into(),
                    });
                    "Edit caption"
                }
                Operation::Split { after, .. } => {
                    if cue.removed || !ids[..ids.len() - 1].contains(&after) {
                        return Err("Choose a word before the end of this caption.");
                    }
                    p.edits.merges.retain(|m| !m.contains(&after));
                    let after_index = ids.iter().position(|w| w == &after).unwrap();
                    let new_id = format!("c-{}", ids[after_index + 1]);
                    for track in p.translations.values_mut() {
                        if let Some(old) = track.get(&cue.id).cloned() {
                            track.entry(new_id.clone()).or_insert(super::Translation {
                                text: String::new(),
                                status: "needs-review".into(),
                                source_hash: String::new(),
                                engine: old.engine,
                            });
                        }
                    }
                    p.edits.split_after.insert(after);
                    "Split caption"
                }
                Operation::Merge { .. } => {
                    let next = items
                        .get(i + 1)
                        .filter(|n| {
                            !cue.removed
                                && !n.removed
                                && n.source == cue.source
                                && n.end - cue.start <= p.rules.max_sec
                                && n.words[0].speaker == cue.words[0].speaker
                        })
                        .ok_or("These captions cannot be merged.")?;
                    if d.cuts.all().any(|c| {
                        c.removes_footage()
                            && c.source_id.as_uuid().to_string() == cue.source
                            && c.range.start().as_seconds_f64() < next.start
                            && c.range.end().as_seconds_f64() > cue.end
                    }) {
                        return Err("A cut separates these captions.");
                    }
                    p.edits.split_after.remove(ids.last().unwrap());
                    ids.extend(next.words.iter().map(|w| w.id.clone()));
                    for track in p.translations.values_mut() {
                        if let Some(second) = track.remove(&next.id) {
                            let line = track.entry(cue.id.clone()).or_insert(super::Translation {
                                text: String::new(),
                                status: "needs-review".into(),
                                source_hash: String::new(),
                                engine: second.engine.clone(),
                            });
                            if !line.text.is_empty() && !second.text.is_empty() {
                                line.text.push(' ');
                            }
                            line.text.push_str(&second.text);
                            line.source_hash.clear();
                            if second.status == "reviewed" || second.status == "edited" {
                                line.status = second.status;
                            }
                        }
                    }
                    p.edits.merges.push(ids);
                    "Merge captions"
                }
                Operation::Timing {
                    edge, delta, snap, ..
                } => {
                    if !delta.is_finite() || delta.abs() > 3600. || cue.removed {
                        return Err("Invalid timing change.");
                    }
                    let index = match edge.as_str() {
                        "start" => 0,
                        "end" => 1,
                        _ => return Err("Choose start or end."),
                    };
                    let src = d
                        .project
                        .sources()
                        .iter()
                        .find(|s| s.id.as_uuid().to_string() == cue.source)
                        .unwrap();
                    let mut bounds = if index == 0 {
                        (0., cue.end - 0.04)
                    } else {
                        (cue.start + 0.04, src.duration.as_seconds_f64())
                    };
                    if index == 0 && i > 0 && items[i - 1].source == cue.source {
                        bounds.0 = bounds.0.max(items[i - 1].end + 0.08);
                    }
                    if index == 1
                        && let Some(n) = items.get(i + 1).filter(|n| n.source == cue.source)
                    {
                        bounds.1 = bounds.1.min(n.start - 0.08);
                    }
                    for cut in d
                        .cuts
                        .for_source(src.id)
                        .iter()
                        .filter(|c| c.removes_footage())
                    {
                        let (a, b) = (
                            cut.range.start().as_seconds_f64(),
                            cut.range.end().as_seconds_f64(),
                        );
                        if index == 0 && b <= cue.start {
                            bounds.0 = bounds.0.max(b);
                        }
                        if index == 1 && a >= cue.end {
                            bounds.1 = bounds.1.min(a);
                        }
                    }
                    if bounds.0 > bounds.1 {
                        return Err("No room between adjacent captions.");
                    }
                    let from = if index == 0 { cue.start } else { cue.end };
                    let mut target = from + delta;
                    if snap
                        && let Some(t) = d
                            .words
                            .iter()
                            .filter(|w| w.source_id == src.id)
                            .flat_map(|w| {
                                [
                                    w.range.start().as_seconds_f64(),
                                    w.range.end().as_seconds_f64(),
                                ]
                            })
                            .filter(|v| (*v - target).abs() <= 0.12)
                            .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()))
                    {
                        target = t;
                    }
                    p.edits.timing.entry(cue.id.clone()).or_default()[index] +=
                        target.clamp(bounds.0, bounds.1) - from;
                    "Retime caption"
                }
                _ => unreachable!(),
            }
        }
    };
    Ok((p, label))
}
