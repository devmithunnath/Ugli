//! Zero-retranscribe short-form viral `libass` caption presets (`CRE-09` & `POC 8`).
//!
//! Separates authoritative word timestamps (`doc.words`) from visual caption styling (`doc.captions.style`)
//! so switching across all 10 `P0` `libass` viral presets (+ `cap.depth_hero` `P1`) updates state in
//! `< 2 ms`, regenerates the complete `.ass` script in `< 20 ms`, and triggers **0** speech transcription calls.

use super::{Cue, Style, WordView, cues};
use crate::{project::Document, typography::ass_font_face_for_caption};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// Authoritative descriptor for Ugli Core's 11 short-form caption presets (`10` `libass` `P0` + `depth_hero` `P1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViralCaptionPresetSpec {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub ui_label: String,
    pub category: String,
    pub group_mode: String,
    pub default_font_id: String,
    pub default_weight: u16,
    pub max_words_per_cue: Option<u8>,
    pub active_highlight: bool,
    pub default_highlight_hex: String,
    pub default_primary_hex: String,
    pub default_y_norm: f64,
    pub uppercase: bool,
    pub depth_behind_subject: bool,
    pub tags_csv: String,
}

/// Canonicalizes a preset ID (`"cap.active_word_pill"`), slug (`"active_word_pill"`), or
/// `ugli-lite-ui-mockup.html` UI label (`"Active Word Pill"`, `"Karaoke Sweep"`) to `"cap.<slug>"`.
pub fn canonical_viral_caption_preset(raw: &str) -> Option<&'static str> {
    let norm = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match norm.as_str() {
        "cap.standard_multiline"
        | "standard_multiline"
        | "standard_2_line_clean"
        | "clean_highlight" => Some("cap.standard_multiline"),
        "cap.single_word_punch" | "single_word_punch" => Some("cap.single_word_punch"),
        "cap.active_word_pill"
        | "active_word_pill"
        | "hormozi_active_pill"
        | "cap.hormozi_active_pill" => Some("cap.active_word_pill"),
        "cap.karaoke_fill"
        | "karaoke_fill"
        | "karaoke_sweep"
        | "karaoke_pop"
        | "karaoke_progressive_sweep" => Some("cap.karaoke_fill"),
        "cap.keyword_emphasis" | "keyword_emphasis" | "auto_keyword_&_metric_emphasis" => {
            Some("cap.keyword_emphasis")
        }
        "cap.pop_bounce" | "pop_bounce" | "word_pop_bounce" => Some("cap.pop_bounce"),
        "cap.word_reveal" | "word_reveal" | "progressive_word_reveal" => Some("cap.word_reveal"),
        "cap.minimal_creator"
        | "minimal_creator"
        | "minimal_creator_sans"
        | "minimal_clean"
        | "cap.minimal_clean" => Some("cap.minimal_creator"),
        "cap.bold_creator" | "bold_creator" | "bold_creator_impact" => Some("cap.bold_creator"),
        "cap.cinematic_sub" | "cinematic_sub" | "cinematic_subtitle" => Some("cap.cinematic_sub"),
        "cap.depth_hero"
        | "depth_hero"
        | "depth_hero_(behind_subject)"
        | "depth_hero_(behind_speaker)" => Some("cap.depth_hero"),
        _ => None,
    }
}

/// Returns all 11 short-form caption presets (`10` `P0` `libass` presets + `1` `P1` `cap.depth_hero`).
pub fn builtin_viral_caption_presets() -> Vec<ViralCaptionPresetSpec> {
    vec![
        ViralCaptionPresetSpec {
            id: "cap.standard_multiline".into(),
            slug: "standard_multiline".into(),
            name: "Standard 2-Line Clean".into(),
            ui_label: "Clean Highlight".into(),
            category: "clean".into(),
            group_mode: "phrase_2line".into(),
            default_font_id: "font.inter".into(),
            default_weight: 600,
            max_words_per_cue: None,
            active_highlight: false,
            default_highlight_hex: "#FF5500".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.80,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "clean,two_line,readable,editorial".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.single_word_punch".into(),
            slug: "single_word_punch".into(),
            name: "Single-Word Punch".into(),
            ui_label: "Single-Word Punch".into(),
            category: "viral".into(),
            group_mode: "single_word".into(),
            default_font_id: "font.anton".into(),
            default_weight: 400,
            max_words_per_cue: Some(1),
            active_highlight: true,
            default_highlight_hex: "#FFE600".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.74,
            uppercase: true,
            depth_behind_subject: false,
            tags_csv: "single,word,punch,fast,tiktok".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.active_word_pill".into(),
            slug: "active_word_pill".into(),
            name: "Active Word Pill".into(),
            ui_label: "Active Word Pill".into(),
            category: "viral".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.space_grotesk".into(),
            default_weight: 700,
            max_words_per_cue: Some(3),
            active_highlight: true,
            default_highlight_hex: "#FF5500".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.77,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "pill,box,hormozi,capcut,active,tech".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.karaoke_fill".into(),
            slug: "karaoke_fill".into(),
            name: "Karaoke Progressive Sweep".into(),
            ui_label: "Karaoke Sweep".into(),
            category: "viral".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.montserrat".into(),
            default_weight: 800,
            max_words_per_cue: Some(3),
            active_highlight: true,
            default_highlight_hex: "#FF5500".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.78,
            uppercase: true,
            depth_behind_subject: false,
            tags_csv: "karaoke,sweep,fill,music,sing".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.keyword_emphasis".into(),
            slug: "keyword_emphasis".into(),
            name: "Auto Keyword & Metric Emphasis".into(),
            ui_label: "Keyword Emphasis".into(),
            category: "educational".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.poppins".into(),
            default_weight: 700,
            max_words_per_cue: Some(4),
            active_highlight: true,
            default_highlight_hex: "#22C55E".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.78,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "keyword,number,metric,explainer,saas".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.pop_bounce".into(),
            slug: "pop_bounce".into(),
            name: "Word Pop Bounce".into(),
            ui_label: "Word Pop Bounce".into(),
            category: "viral".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.montserrat".into(),
            default_weight: 800,
            max_words_per_cue: Some(3),
            active_highlight: true,
            default_highlight_hex: "#FFE600".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.76,
            uppercase: true,
            depth_behind_subject: false,
            tags_csv: "pop,bounce,spring,high_energy".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.word_reveal".into(),
            slug: "word_reveal".into(),
            name: "Progressive Word Reveal".into(),
            ui_label: "Word Reveal".into(),
            category: "clean".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.manrope".into(),
            default_weight: 700,
            max_words_per_cue: Some(4),
            active_highlight: true,
            default_highlight_hex: "#FBE8C2".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.78,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "reveal,progressive,story".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.minimal_creator".into(),
            slug: "minimal_creator".into(),
            name: "Minimal Creator Sans".into(),
            ui_label: "Minimal Creator".into(),
            category: "minimal".into(),
            group_mode: "phrase_2line".into(),
            default_font_id: "font.dm_sans".into(),
            default_weight: 500,
            max_words_per_cue: None,
            active_highlight: false,
            default_highlight_hex: "#3B82F6".into(),
            default_primary_hex: "#F5F5F0".into(),
            default_y_norm: 0.82,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "minimal,clean,founder,subtle".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.bold_creator".into(),
            slug: "bold_creator".into(),
            name: "Bold Creator Impact".into(),
            ui_label: "Bold Creator".into(),
            category: "bold".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.montserrat".into(),
            default_weight: 900,
            max_words_per_cue: Some(3),
            active_highlight: true,
            default_highlight_hex: "#FF5500".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.76,
            uppercase: true,
            depth_behind_subject: false,
            tags_csv: "bold,heavy,impact,outline".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.cinematic_sub".into(),
            slug: "cinematic_sub".into(),
            name: "Cinematic Subtitle".into(),
            ui_label: "Cinematic Sub".into(),
            category: "cinematic".into(),
            group_mode: "phrase_2line".into(),
            default_font_id: "font.inter".into(),
            default_weight: 500,
            max_words_per_cue: None,
            active_highlight: false,
            default_highlight_hex: "#FBE8C2".into(),
            default_primary_hex: "#FBE8C2".into(),
            default_y_norm: 0.86,
            uppercase: false,
            depth_behind_subject: false,
            tags_csv: "cinematic,film,warm,documentary".into(),
        },
        ViralCaptionPresetSpec {
            id: "cap.depth_hero".into(),
            slug: "depth_hero".into(),
            name: "Depth Hero (Behind Speaker)".into(),
            ui_label: "Depth Hero (Behind Subject)".into(),
            category: "flagship".into(),
            group_mode: "auto_3word".into(),
            default_font_id: "font.anton".into(),
            default_weight: 400,
            max_words_per_cue: Some(3),
            active_highlight: true,
            default_highlight_hex: "#FFE600".into(),
            default_primary_hex: "#FFFFFF".into(),
            default_y_norm: 0.78,
            uppercase: true,
            depth_behind_subject: true,
            tags_csv: "depth,behind,speaker,subject,hero,anton,unicorn".into(),
        },
    ]
}

pub fn find_viral_caption_preset(raw: &str) -> Option<ViralCaptionPresetSpec> {
    let canon = canonical_viral_caption_preset(raw)?;
    builtin_viral_caption_presets()
        .into_iter()
        .find(|p| p.id == canon)
}

/// Populates `captions::Style` fields from a viral preset ID while keeping Desktop Studio base fields valid.
pub fn apply_viral_preset_defaults(style: &mut Style, preset_spec: &ViralCaptionPresetSpec) {
    style.viral_preset = Some(preset_spec.id.clone());
    style.font_id = Some(preset_spec.default_font_id.clone());
    style.max_words_per_cue = preset_spec.max_words_per_cue;
    style.active_word_highlight = preset_spec.active_highlight;
    style.highlight_color = preset_spec.default_highlight_hex.clone();
    // Reset named color override so `preset_spec.default_primary_hex` takes effect unless the caller
    // explicitly supplies `"color"` in the same partial style patch.
    style.color = "white".into();
    style.y_norm = Some(preset_spec.default_y_norm);
    style.position = if preset_spec.default_y_norm < 0.35 {
        "top".into()
    } else {
        "bottom".into()
    };

    style.font_size_px = None;
    match preset_spec.id.as_str() {
        "cap.active_word_pill" => {
            style.preset = "boxed".into();
            style.background = "shadow".into();
            style.highlight_style = "pill".into();
            style.size = "medium".into();
        }
        "cap.pop_bounce" | "cap.single_word_punch" | "cap.depth_hero" => {
            style.preset = "bold".into();
            style.background = "shadow".into();
            style.highlight_style = "scale_pop".into();
            style.size = "large".into();
        }
        "cap.bold_creator" | "cap.karaoke_fill" => {
            style.preset = "bold".into();
            style.background = "shadow".into();
            style.highlight_style = "color".into();
            style.size = "large".into();
        }
        "cap.minimal_creator" | "cap.cinematic_sub" => {
            style.preset = "clean".into();
            style.background = "shadow".into();
            style.highlight_style = "color".into();
            style.size = "small".into();
        }
        _ => {
            style.preset = "clean".into();
            style.background = "shadow".into();
            style.highlight_style = "color".into();
            style.size = "medium".into();
        }
    }
}

/// Heuristic detector for short-form metric/keyword tokens (`$10k`, `3x`, `94%`, `48kHz`, ALL-CAPS `>= 2` letters).
pub fn is_auto_emphasis_keyword(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | ':' | ';' | '"' | '\'' | '(' | ')' | '[' | ']'
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.chars().any(|c| c.is_ascii_digit())
        || trimmed
            .chars()
            .any(|c| matches!(c, '$' | '€' | '£' | '₹' | '%'))
    {
        return true;
    }
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    alpha_count >= 2
        && trimmed
            .chars()
            .filter(|c| c.is_alphabetic())
            .all(char::is_uppercase)
}

fn hex_to_ass_bgr(hex: &str) -> String {
    let clean = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if clean.len() == 6 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = &clean[0..2];
        let g = &clean[2..4];
        let b = &clean[4..6];
        format!(
            "{}{}{}",
            b.to_ascii_uppercase(),
            g.to_ascii_uppercase(),
            r.to_ascii_uppercase()
        )
    } else {
        "FFFFFF".into()
    }
}

fn pill_text_ink_bgr(pill_bg_hex: &str) -> &'static str {
    let clean = pill_bg_hex
        .trim()
        .strip_prefix('#')
        .unwrap_or(pill_bg_hex.trim());
    if clean.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        )
    {
        // Perceived brightness: bright yellow/lime/cream pills get crisp Obsidian `#09090B` ink;
        // Pulp `#FF5500` / blue / dark pills get high-contrast white `#FFFFFF` ink.
        let luma = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
        if luma >= 155.0 {
            return "0B0909";
        }
    }
    "FFFFFF"
}

fn ass_centiseconds(sec: f64) -> u64 {
    if !sec.is_finite() || sec <= 0.0 {
        0
    } else {
        (sec * 100.0).round() as u64
    }
}

fn format_ass_stamp(cs: u64) -> String {
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360_000,
        (cs / 6_000) % 60,
        (cs / 100) % 60,
        cs % 100
    )
}

fn escape_ass_word(text: &str) -> String {
    text.replace('\\', "\\\u{2060}")
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace('\n', "\\N")
}

fn direction_prefix(lang: &str) -> &'static str {
    if matches!(lang.split('-').next(), Some("ar" | "he" | "fa" | "ur")) {
        "\u{200f}"
    } else {
        ""
    }
}

/// Generates a complete, deterministic ASS V4+ script (`PlayResX × PlayResY`) for `doc`
/// implementing all 10 `P0` `libass` viral caption presets in `< 20 ms` with **0** retranscription.
pub fn render_viral_captions_ass(doc: &Document, canvas_width: u32, canvas_height: u32) -> String {
    render_viral_captions_ass_for_language(doc, canvas_width, canvas_height, None)
}

/// Generates a complete, deterministic ASS V4+ script (`PlayResX × PlayResY`) for either the
/// primary transcript language (`language: None` or matching `doc.captions.language`) or a
/// secondary translated caption track (`doc.captions.translations[lang]`), automatically selecting
/// the target language's bundled `SIL OFL-1.1` / `Noto` fallback font and RTL BiDi prefix.
pub fn render_viral_captions_ass_for_language(
    doc: &Document,
    canvas_width: u32,
    canvas_height: u32,
    language: Option<&str>,
) -> String {
    let w = canvas_width.max(2);
    let h = canvas_height.max(2);
    let short_axis = f64::from(w.min(h));
    let portrait = h > w;

    let target_lang = language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.captions.language);

    let style = &doc.captions.style;
    let preset_id = style
        .viral_preset
        .as_deref()
        .and_then(canonical_viral_caption_preset)
        .unwrap_or_else(|| match style.preset.as_str() {
            "boxed" if style.active_word_highlight => "cap.active_word_pill",
            "bold" if style.highlight_style == "scale_pop" => "cap.pop_bounce",
            "bold" => "cap.bold_creator",
            _ => "cap.standard_multiline",
        });
    let spec = find_viral_caption_preset(preset_id)
        .unwrap_or_else(|| builtin_viral_caption_presets().remove(0));

    let requested_font = style.font_id.as_deref().unwrap_or(&spec.default_font_id);
    let gdi_face = ass_font_face_for_caption(Some(requested_font), target_lang)
        .unwrap_or_else(|| "Inter".into());

    let base_font_px = style
        .font_size_px
        .unwrap_or(match (preset_id, style.size.as_str()) {
            ("cap.single_word_punch", "small") => 72.0,
            ("cap.single_word_punch", "medium") => 84.0,
            ("cap.single_word_punch", _) => 96.0,
            ("cap.bold_creator", "small") => 60.0,
            ("cap.bold_creator", "medium") => 70.0,
            ("cap.bold_creator", _) => 82.0,
            ("cap.cinematic_sub", "medium") => 60.0,
            ("cap.cinematic_sub", "large") => 72.0,
            ("cap.cinematic_sub", _) => 50.0,
            ("cap.minimal_creator", "medium") => 64.0,
            ("cap.minimal_creator", "large") => 76.0,
            ("cap.minimal_creator", _) => 54.0,
            (_, "small") => 52.0,
            (_, "large") => 80.0,
            _ => 68.0,
        });
    let scaled_font_size = (base_font_px * short_axis / 1080.0).round().max(18.0);

    let primary_hex = if let Some(ref app) = doc.captions.visuals.style {
        app.color.as_str()
    } else {
        match style.color.as_str() {
            "yellow" => "#FFE600",
            "lime" => "#B9F26B",
            "sky" => "#7DD4FF",
            _ => spec.default_primary_hex.as_str(),
        }
    };
    let primary_bgr = hex_to_ass_bgr(primary_hex);
    let highlight_bgr = hex_to_ass_bgr(&style.highlight_color);
    let pill_ink_bgr = pill_text_ink_bgr(&style.highlight_color);

    let y_norm = style
        .y_norm
        .or_else(|| doc.captions.visuals.style.as_ref().map(|a| a.position.y))
        .unwrap_or(spec.default_y_norm)
        .clamp(0.06, 0.94);
    let pos_x = (f64::from(w) * 0.5).round() as u32;
    let pos_y = (f64::from(h) * y_norm).round() as u32;
    let margin_h = (f64::from(w) * if portrait { 0.08 } else { 0.06 })
        .round()
        .max(32.0) as u32;
    let margin_v = (f64::from(h) * (1.0 - y_norm).clamp(0.06, 0.90))
        .round()
        .max(36.0) as u32;

    let bold_flag = if spec.default_weight >= 700 { -1 } else { 0 };
    let (outline_px, shadow_px) = match preset_id {
        "cap.bold_creator" | "cap.single_word_punch" => (
            (6.0 * short_axis / 1080.0).max(2.0),
            (3.0 * short_axis / 1080.0).max(1.0),
        ),
        "cap.minimal_creator" => (0.0, (2.5 * short_axis / 1080.0).max(1.0)),
        "cap.cinematic_sub" => (
            (1.5 * short_axis / 1080.0).max(1.0),
            (2.5 * short_axis / 1080.0).max(1.0),
        ),
        _ => (
            (4.0 * short_axis / 1080.0).max(1.5),
            (2.0 * short_axis / 1080.0).max(1.0),
        ),
    };
    let pill_pad = (10.0 * short_axis / 1080.0).round().max(4.0);

    // For `karaoke_fill`, ASS `\kf` sweeps from SecondaryColour -> PrimaryColour!
    let (style_primary_bgr, style_secondary_bgr) = if preset_id == "cap.karaoke_fill" {
        (highlight_bgr.as_str(), primary_bgr.as_str())
    } else {
        (primary_bgr.as_str(), highlight_bgr.as_str())
    };

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {w}\nPlayResY: {h}\nScaledBorderAndShadow: yes\nWrapStyle: {}\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: UgliBase,{gdi_face},{scaled_font_size:.1},&H00{style_primary_bgr},&H00{style_secondary_bgr},&H1809090B,&H66000000,{bold_flag},0,0,0,100,100,0,0,1,{outline_px:.1},{shadow_px:.1},5,{margin_h},{margin_h},{margin_v},1\n\
         Style: UgliPillActive,{gdi_face},{scaled_font_size:.1},&H00{pill_ink_bgr},&H00{highlight_bgr},&H08{highlight_bgr},&H00000000,{bold_flag},0,0,0,100,100,0,0,3,{pill_pad:.1},0,5,{margin_h},{margin_h},{margin_v},1\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
        if portrait { 0 } else { 2 }
    );

    if !doc.captions.enabled {
        return out;
    }

    let dir = direction_prefix(target_lang);
    let active_cues: Vec<Cue> = if target_lang == doc.captions.language {
        cues(doc).into_iter().filter(|c| !c.removed).collect()
    } else {
        translated_cues_for_language(doc, target_lang, preset_id == "cap.single_word_punch")
    };

    for cue in &active_cues {
        let cue_start_cs = ass_centiseconds(cue.edit_start);
        let cue_end_cs = ass_centiseconds(cue.edit_end);
        if cue_end_cs <= cue_start_cs {
            continue;
        }
        let pos_tag = format!("\\an5\\pos({pos_x},{pos_y})");
        let explicit_emp = doc
            .captions
            .visuals
            .emphasis
            .get(&cue.id)
            .and_then(|m| m.get(target_lang))
            .map(|e| &e.indices);

        match preset_id {
            "cap.single_word_punch" => {
                let text = format_display_text(&cue.lines.join(" "), spec.uppercase);
                let _ = writeln!(
                    out,
                    "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}\\fad(25,0)\\t(0,65,\\fscx110\\fscy110)\\t(65,130,\\fscx100\\fscy100)}}{dir}{}",
                    format_ass_stamp(cue_start_cs),
                    format_ass_stamp(cue_end_cs),
                    escape_ass_word(&text)
                );
            }
            "cap.karaoke_fill" => {
                let body = render_karaoke_cue_body(cue, cue_start_cs, cue_end_cs, spec.uppercase);
                let _ = writeln!(
                    out,
                    "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}}}{dir}{body}",
                    format_ass_stamp(cue_start_cs),
                    format_ass_stamp(cue_end_cs),
                );
            }
            "cap.active_word_pill" | "cap.pop_bounce" | "cap.word_reveal" | "cap.bold_creator" => {
                emit_word_sliced_events(
                    &mut out,
                    cue,
                    cue_start_cs,
                    cue_end_cs,
                    preset_id,
                    spec.uppercase,
                    &pos_tag,
                    margin_h,
                    dir,
                    &primary_bgr,
                    &highlight_bgr,
                );
            }
            "cap.keyword_emphasis" => {
                let body = render_keyword_emphasis_body(
                    cue,
                    spec.uppercase,
                    &primary_bgr,
                    &highlight_bgr,
                    explicit_emp,
                );
                let _ = writeln!(
                    out,
                    "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}\\fad(25,25)}}{dir}{body}",
                    format_ass_stamp(cue_start_cs),
                    format_ass_stamp(cue_end_cs),
                );
            }
            "cap.cinematic_sub" => {
                let text = format_display_text(&cue.lines.join("\n"), false);
                let _ = writeln!(
                    out,
                    "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}\\fad(80,80)}}{dir}{}",
                    format_ass_stamp(cue_start_cs),
                    format_ass_stamp(cue_end_cs),
                    escape_ass_word(&text)
                );
            }
            _ => {
                // `cap.standard_multiline`, `cap.minimal_creator`, and foreground sub of `cap.depth_hero`
                let text = format_display_text(&cue.lines.join("\n"), spec.uppercase);
                let _ = writeln!(
                    out,
                    "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}\\fad(35,35)}}{dir}{}",
                    format_ass_stamp(cue_start_cs),
                    format_ass_stamp(cue_end_cs),
                    escape_ass_word(&text)
                );
            }
        }
    }

    out
}

fn translated_cues_for_language(doc: &Document, target_lang: &str, single_word: bool) -> Vec<Cue> {
    let Some(track) = doc.captions.translations.get(target_lang) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for base in cues(doc).into_iter().filter(|c| !c.removed) {
        let Some(entry) = track.get(&base.id) else {
            continue;
        };
        let trimmed = entry.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lines: Vec<String> = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let dur = (base.edit_end - base.edit_start).max(0.01);
        let weights: Vec<usize> = tokens.iter().map(|t| t.chars().count().max(1)).collect();
        let total_weight: f64 = (weights.iter().sum::<usize>().max(1)) as f64;
        let mut cursor = base.edit_start;
        let mut synth_words = Vec::with_capacity(tokens.len());
        for (idx, (&tok, &w_chars)) in tokens.iter().zip(weights.iter()).enumerate() {
            let w_end = if idx + 1 == tokens.len() {
                base.edit_end
            } else {
                (cursor + dur * (w_chars as f64 / total_weight)).min(base.edit_end)
            };
            synth_words.push(WordView {
                id: format!("{}-{target_lang}-{idx}", base.id),
                text: tok.to_owned(),
                start: cursor,
                end: w_end,
                speaker: None,
                edit_start: Some(cursor),
                edit_end: Some(w_end),
            });
            cursor = w_end;
        }

        if single_word && !synth_words.is_empty() {
            for w in synth_words {
                let ws = w.edit_start.unwrap_or(base.edit_start);
                let we = w.edit_end.unwrap_or(base.edit_end);
                out.push(Cue {
                    id: base.id.clone(),
                    source: base.source.clone(),
                    start: ws,
                    end: we,
                    edit_start: ws,
                    edit_end: we,
                    lines: vec![w.text.clone()],
                    words: vec![w],
                    removed: false,
                    partial: base.partial,
                    edited: true,
                    by: base.by.clone(),
                    fast: base.fast,
                    long: false,
                    cps: base.cps,
                });
            }
        } else {
            out.push(Cue {
                lines,
                words: synth_words,
                ..base
            });
        }
    }
    out
}

fn format_display_text(raw: &str, uppercase: bool) -> String {
    if uppercase {
        raw.to_uppercase()
    } else {
        raw.to_owned()
    }
}

fn resolved_word_windows_cs(
    cue: &Cue,
    cue_start_cs: u64,
    cue_end_cs: u64,
) -> Vec<(&WordView, u64, u64)> {
    if cue.words.is_empty() {
        return Vec::new();
    }
    let n = cue.words.len();
    let mut windows: Vec<(&WordView, u64, u64)> = Vec::with_capacity(n);
    for (idx, w) in cue.words.iter().enumerate() {
        let ws = w
            .edit_start
            .map(ass_centiseconds)
            .unwrap_or_else(|| {
                cue_start_cs + ((cue_end_cs - cue_start_cs) * idx as u64) / (n as u64)
            })
            .clamp(cue_start_cs, cue_end_cs);
        let next_ws = cue
            .words
            .get(idx + 1)
            .and_then(|nw| nw.edit_start.map(ass_centiseconds))
            .unwrap_or(cue_end_cs)
            .clamp(ws, cue_end_cs);
        let we = if idx + 1 == n {
            cue_end_cs
        } else {
            next_ws.max(ws.saturating_add(1)).min(cue_end_cs)
        };
        let eff_s = if idx == 0 {
            cue_start_cs
        } else {
            windows.last().map(|(_, _, prev_e)| *prev_e).unwrap_or(ws)
        };
        let eff_e = we.max(eff_s);
        if eff_e > eff_s {
            windows.push((w, eff_s, eff_e));
        }
    }
    windows
}

fn render_karaoke_cue_body(
    cue: &Cue,
    cue_start_cs: u64,
    cue_end_cs: u64,
    uppercase: bool,
) -> String {
    if cue.words.is_empty() {
        let text = format_display_text(&cue.lines.join(" "), uppercase);
        let dur = (cue_end_cs - cue_start_cs).max(1);
        return format!("{{\\kf{dur}}}{}", escape_ass_word(&text));
    }
    let mut body = String::new();
    let mut cursor_cs = cue_start_cs;
    for (idx, w) in cue.words.iter().enumerate() {
        if idx > 0 {
            body.push(' ');
        }
        let ws = w
            .edit_start
            .map(ass_centiseconds)
            .unwrap_or(cursor_cs)
            .clamp(cursor_cs, cue_end_cs);
        if ws > cursor_cs {
            let _ = write!(body, "{{\\k{}}}", ws - cursor_cs);
        }
        let we = w
            .edit_end
            .map(ass_centiseconds)
            .unwrap_or(ws + 10)
            .clamp(ws.saturating_add(1), cue_end_cs.max(ws + 1));
        let dur = (we - ws).max(1);
        let tok = format_display_text(&w.text, uppercase);
        let _ = write!(body, "{{\\kf{dur}}}{}", escape_ass_word(&tok));
        cursor_cs = we;
    }
    body
}

#[allow(clippy::too_many_arguments)]
fn emit_word_sliced_events(
    out: &mut String,
    cue: &Cue,
    cue_start_cs: u64,
    cue_end_cs: u64,
    preset_id: &str,
    uppercase: bool,
    pos_tag: &str,
    margin_h: u32,
    dir: &str,
    primary_bgr: &str,
    highlight_bgr: &str,
) {
    let slices = resolved_word_windows_cs(cue, cue_start_cs, cue_end_cs);
    if slices.is_empty() {
        let text = format_display_text(&cue.lines.join(" "), uppercase);
        let _ = writeln!(
            out,
            "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}}}{dir}{}",
            format_ass_stamp(cue_start_cs),
            format_ass_stamp(cue_end_cs),
            escape_ass_word(&text)
        );
        return;
    }

    for (active_idx, &(_, slice_s, slice_e)) in slices.iter().enumerate() {
        let mut phrase = String::new();
        for (w_idx, w) in cue.words.iter().enumerate() {
            if w_idx > 0 {
                phrase.push(' ');
            }
            let tok = escape_ass_word(&format_display_text(&w.text, uppercase));
            match preset_id {
                "cap.active_word_pill" => {
                    if w_idx == active_idx {
                        let _ = write!(
                            phrase,
                            "{{\\rUgliPillActive{pos_tag}}}{tok}{{\\rUgliBase{pos_tag}}}"
                        );
                    } else {
                        phrase.push_str(&tok);
                    }
                }
                "cap.pop_bounce" => {
                    if w_idx == active_idx {
                        let _ = write!(
                            phrase,
                            "{{\\1c&H00{highlight_bgr}&\\t(0,85,\\fscx114\\fscy114)\\t(85,165,\\fscx100\\fscy100)}}{tok}{{\\1c&H00{primary_bgr}&\\fscx100\\fscy100}}"
                        );
                    } else {
                        phrase.push_str(&tok);
                    }
                }
                "cap.word_reveal" => {
                    if w_idx < active_idx {
                        let _ = write!(phrase, "{{\\alpha&H00&\\1c&H00{primary_bgr}&}}{tok}");
                    } else if w_idx == active_idx {
                        let _ = write!(phrase, "{{\\alpha&H00&\\1c&H00{highlight_bgr}&}}{tok}");
                    } else {
                        // Keep unspoken future words transparent in place so layout width never shifts!
                        let _ = write!(
                            phrase,
                            "{{\\1a&HFF&\\3a&HFF&\\4a&HFF&}}{tok}{{\\1a&H00&\\3a&H18&\\4a&H66&}}"
                        );
                    }
                }
                _ => {
                    // `cap.bold_creator`
                    if w_idx == active_idx {
                        let _ = write!(
                            phrase,
                            "{{\\1c&H00{highlight_bgr}&}}{tok}{{\\1c&H00{primary_bgr}&}}"
                        );
                    } else {
                        phrase.push_str(&tok);
                    }
                }
            }
        }
        let _ = writeln!(
            out,
            "Dialogue: 0,{},{},UgliBase,,{margin_h},{margin_h},0,,{{{pos_tag}}}{dir}{phrase}",
            format_ass_stamp(slice_s),
            format_ass_stamp(slice_e),
        );
    }
}

fn render_keyword_emphasis_body(
    cue: &Cue,
    uppercase: bool,
    primary_bgr: &str,
    highlight_bgr: &str,
    explicit_emp: Option<&std::collections::BTreeSet<usize>>,
) -> String {
    if cue.words.is_empty() {
        return escape_ass_word(&format_display_text(&cue.lines.join(" "), uppercase));
    }
    let mut body = String::new();
    for (idx, w) in cue.words.iter().enumerate() {
        if idx > 0 {
            body.push(' ');
        }
        let emphasized =
            explicit_emp.is_some_and(|set| set.contains(&idx)) || is_auto_emphasis_keyword(&w.text);
        let tok = escape_ass_word(&format_display_text(&w.text, uppercase));
        if emphasized {
            let _ = write!(
                body,
                "{{\\1c&H00{highlight_bgr}&\\fscx115\\fscy115}}{tok}{{\\1c&H00{primary_bgr}&\\fscx100\\fscy100}}"
            );
        } else {
            body.push_str(&tok);
        }
    }
    body
}
