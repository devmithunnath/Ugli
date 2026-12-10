//! ASS layout and serialization shared by native caption preview and movie delivery.
use super::subtitles::caption_font_inputs;

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AssCaptionStyle {
    pub language: String,
    pub bold: bool,
    pub top: bool,
    pub fraction: f64,
    pub color: String,
    pub background: String,
    pub width: u32,
    pub height: u32,
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AssCaptionHeader {
    pub text: String,
    pub horizontal: u32,
    pub vertical: u32,
}
const STYLE_FIELDS: &str = "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding";
const EVENT_FIELDS: &str =
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
fn header(width: u32, height: u32, wrap: u8, styles: &str) -> String {
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {width}\nPlayResY: {height}\nScaledBorderAndShadow: yes\nWrapStyle: {wrap}\n[V4+ Styles]\n{STYLE_FIELDS}\n{styles}[Events]\n{EVENT_FIELDS}\n"
    )
}
/// Builds an ASS V4+ header using any of Ugli's 16 bundled `SIL OFL-1.1` creator font families
/// (or automatic `Noto Sans Arabic/Devanagari/Malayalam` script fallback) when `requested_font` is `Some(...)`,
/// falling back to `FCCaption*` Studio aliases when `None`.
pub fn caption_ass_header_with_font(
    style: AssCaptionStyle,
    visual_style: String,
    requested_font: Option<&str>,
) -> AssCaptionHeader {
    let w = style.width.max(2);
    let h = style.height.max(2);
    let portrait = h > w;
    let axis = f64::from(w.min(h));
    let horizontal = (f64::from(w) * if portrait { 0.08 } else { 0.05 })
        .round()
        .max(36.) as u32;
    let vertical = (f64::from(h) * if portrait { 0.14 } else { 0.0704 })
        .round()
        .max(48.) as u32;
    let font = caption_font_inputs(&style.language, style.bold);
    let resolved_face =
        crate::typography::ass_font_face_for_caption(requested_font, &style.language)
            .unwrap_or(font.face);
    let bold_flag = if requested_font.is_some() && style.bold {
        -1
    } else {
        0
    };
    let size = axis * style.fraction * font.ass_scale;
    let color = match style.color.as_str() {
        "yellow" => "00FFFF",
        "lime" => "6BF2B9",
        "sky" => "FFD47D",
        _ => "FFFFFF",
    };
    let shade = (axis * 0.002).round().max(2.);
    let (border, outline, shadow) = match style.background.as_str() {
        "none" => (1, 0., 0.),
        "box" => (3, (axis * 0.0055).round().max(4.), 0.),
        "shadow" => (1, shade, shade),
        _ => (1, shade, 0.),
    };
    let align = if style.top { 8 } else { 2 };
    let styles = format!(
        "Style: Default,{resolved_face},{size},&H00{color},&H00FFFFFF,&H40000000,&H40000000,{bold_flag},0,0,0,100,100,0,0,{border},{outline},{shadow},{align},{horizontal},{horizontal},{vertical},1\n{visual_style}",
    );
    AssCaptionHeader {
        text: header(w, h, if portrait { 0 } else { 2 }, &styles),
        horizontal,
        vertical,
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_ass_header(style: AssCaptionStyle, visual_style: String) -> AssCaptionHeader {
    caption_ass_header_with_font(style, visual_style, None)
}
/// Builds an ASS V4+ `UgliVisual` header using any of Ugli's 16 bundled `SIL OFL-1.1` creator font families
/// (or automatic `Noto Sans Arabic/Devanagari/Malayalam` script fallback) when `requested_font` is `Some(...)`,
/// falling back to `FCCaptionLatinSemibold` when `None`.
pub fn caption_visual_header_with_font(
    width: u32,
    height: u32,
    background: &str,
    requested_font: Option<&str>,
    language: &str,
) -> String {
    let short = f64::from(width.min(height));
    let (border, outline) = match background {
        "box" => (3, 6.),
        "none" => (1, 0.),
        _ => (1, 3.),
    };
    let outline = outline * short / 1080.;
    let shadow = if background == "shadow" {
        2. * short / 1080.
    } else {
        0.
    };
    let resolved_face = crate::typography::ass_font_face_for_caption(requested_font, language)
        .unwrap_or_else(|| "FCCaptionLatinSemibold".into());
    let style = format!(
        "Style: UgliVisual,{resolved_face},60,&H00FFFFFF,&H00FFFFFF,&H26000000,&H40000000,0,0,0,0,100,100,0,0,{border},{outline},{shadow},5,1,1,1,-1\n"
    );
    header(width, height, 0, &style)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_visual_header(width: u32, height: u32, background: &str) -> String {
    caption_visual_header_with_font(width, height, background, None, "en")
}
fn stamp(n: u64) -> String {
    format!(
        "{}:{:02}:{:02}.{:02}",
        n / 360000,
        n / 6000 % 60,
        n / 100 % 60,
        n % 100
    )
}
fn direction(lang: &str) -> &'static str {
    if matches!(lang.split('-').next(), Some("ar" | "he" | "fa" | "ur")) {
        "\u{200f}"
    } else {
        ""
    }
}
fn escaped(text: &str, slash: &str) -> String {
    text.replace('\\', slash)
        .replace('{', "\\{")
        .replace('}', "\\}")
        .replace('\n', "\\N")
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_legacy_event(
    row: super::subtitles::SubtitleRow,
    language: &str,
    left: u32,
    right: u32,
    vertical: u32,
) -> String {
    let at = |s: f64| stamp((s * 100.).round() as u64);
    format!(
        "Dialogue: 0,{},{},Default,,{left},{right},{vertical},,{}{}",
        at(row.start),
        at(row.end),
        direction(language),
        escaped(&row.text, "＼")
    )
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AssCaptionRun {
    pub family: String,
    pub bold: bool,
    pub size: f64,
    pub ink: String,
    pub underline: bool,
    pub text: String,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_ass_runs(runs: Vec<AssCaptionRun>) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for run in runs {
        let rgb = run
            .ink
            .strip_prefix('#')
            .filter(|v| v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or("FFFFFF");
        let legacy = match run.family.as_str() {
            "Latin" => Some(("Latin", 1.4302)),
            "Mono" => Some(("Mono", 1.32)),
            "Malayalam" => Some(("Malayalam", 1.247)),
            "Arabic" => Some(("Arabic", 2.169)),
            "Deva" => Some(("Deva", 1.906)),
            "SC" => Some(("SC", 1.448)),
            "JP" => Some(("JP", 1.448)),
            _ => None,
        };
        if let Some((family, scale)) = legacy {
            let weight = if run.bold { "Bold" } else { "Semibold" };
            let _ = write!(
                &mut out,
                "{{\\fnFCCaption{family}{weight}\\fs{}\\1c&H{}{}{}&\\u{}}}{}",
                run.size * scale,
                &rgb[4..6],
                &rgb[2..4],
                &rgb[..2],
                u8::from(run.underline),
                escaped(&run.text, "\\\u{2060}")
            );
        } else if let Some(gdi_face) =
            crate::typography::ass_font_face_for_caption(Some(&run.family), "en")
        {
            let scale = match crate::typography::canonical_static_font_id(&run.family) {
                Some("font.jetbrains_mono") => 1.32,
                Some("font.noto_sans_malayalam") => 1.247,
                Some("font.noto_sans_arabic") => 2.169,
                Some("font.noto_sans_devanagari") => 1.906,
                _ => 1.4302,
            };
            let _ = write!(
                &mut out,
                "{{\\fn{gdi_face}\\b{}\\fs{}\\1c&H{}{}{}&\\u{}}}{}",
                u8::from(run.bold),
                run.size * scale,
                &rgb[4..6],
                &rgb[2..4],
                &rgb[..2],
                u8::from(run.underline),
                escaped(&run.text, "\\\u{2060}")
            );
        } else {
            let weight = if run.bold { "Bold" } else { "Semibold" };
            let _ = write!(
                &mut out,
                "{{\\fnFCCaptionLatin{weight}\\fs{}\\1c&H{}{}{}&\\u{}}}{}",
                run.size * 1.4302,
                &rgb[4..6],
                &rgb[2..4],
                &rgb[..2],
                u8::from(run.underline),
                escaped(&run.text, "\\\u{2060}")
            );
        }
    }
    out
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct AssCaptionPlacement {
    pub left: u32,
    pub right: u32,
    pub x: f64,
    pub y: f64,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_visual_event(
    start: u64,
    end: u64,
    place: AssCaptionPlacement,
    language: &str,
    body: &str,
) -> String {
    format!(
        "Dialogue: 0,{},{},UgliVisual,,{},{},0,,{{\\q0\\an5\\pos({},{})}}{}{}\n",
        stamp(start),
        stamp(end),
        place.left,
        place.right,
        place.x,
        place.y,
        direction(language),
        body
    )
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn translation_review_status(
    original: &str,
    source_hash: Option<String>,
    status: Option<String>,
) -> String {
    let Some(hash) = source_hash else {
        return "Not translated".into();
    };
    if hash != super::source_hash(original) {
        return "Out of date".into();
    }
    match status.as_deref() {
        Some("reviewed") => "Reviewed",
        Some("edited") => "Edited",
        _ => "Needs review",
    }
    .into()
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn subtitle_line(
    original: String,
    translation: Option<String>,
    original_language: bool,
    removed: bool,
    start: f64,
    end: f64,
) -> Option<String> {
    if removed || end <= start {
        return None;
    }
    (if original_language {
        Some(original)
    } else {
        translation
    })
    .filter(|s| !s.is_empty())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caption_review_and_dialogue_share_original_text_and_clock() {
        let row = super::super::subtitles::SubtitleRow {
            id: "1".into(),
            text: "{hello}".into(),
            start: 1.0251,
            end: 2.5,
        };
        assert_eq!(
            caption_legacy_event(row, "ar", 10, 11, 21),
            "Dialogue: 0,0:00:01.03,0:00:02.50,Default,,10,11,21,,\u{200f}\\{hello\\}"
        );
        assert_eq!(
            translation_review_status(
                "new",
                Some(super::super::source_hash("old")),
                Some("reviewed".into())
            ),
            "Out of date"
        );
        assert_eq!(
            translation_review_status(
                "new",
                Some(super::super::source_hash("new")),
                Some("reviewed".into())
            ),
            "Reviewed"
        );
        assert_eq!(subtitle_line("text".into(), None, true, true, 0., 1.), None);
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionGlyphRun {
    pub text: String,
    pub face: String,
    pub word: Option<u32>,
    pub underline: bool,
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionGlyphs {
    pub aligned: bool,
    pub runs: Vec<CaptionGlyphRun>,
}

fn family(grapheme: &str, language: &str, font: &str) -> &'static str {
    let cid = crate::typography::canonical_static_font_id(font);
    let is_studio_alias = matches!(cid, None | Some("font.inter") | Some("font.jetbrains_mono"));
    for c in grapheme.chars() {
        match c as u32 {
            0x0d00..=0x0d7f => {
                return if is_studio_alias {
                    "Malayalam"
                } else {
                    "font.noto_sans_malayalam"
                };
            }
            0x0600..=0x06ff
            | 0x0750..=0x077f
            | 0x08a0..=0x08ff
            | 0xfb50..=0xfdff
            | 0xfe70..=0xfeff => {
                return if is_studio_alias {
                    "Arabic"
                } else {
                    "font.noto_sans_arabic"
                };
            }
            0x0900..=0x097f => {
                return match cid {
                    Some("font.poppins") => "font.poppins",
                    _ if is_studio_alias => "Deva",
                    _ => "font.noto_sans_devanagari",
                };
            }
            0x3000..=0x30ff | 0x3400..=0x9fff => {
                return if language.starts_with("zh") {
                    "SC"
                } else {
                    "JP"
                };
            }
            _ => {}
        }
    }
    match cid {
        None | Some("font.inter") => "Latin",
        Some("font.jetbrains_mono") => "Mono",
        Some(other) => other,
    }
}
/// Word timing applies only after the entire phrase matches the source words.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_glyphs(
    text: &str,
    words: Vec<String>,
    original: bool,
    language: &str,
    font: &str,
    marked: Vec<u32>,
) -> CaptionGlyphs {
    use unicode_segmentation::UnicodeSegmentation;
    let chars: Vec<_> = text.graphemes(true).collect();
    let mut align = vec![None; chars.len()];
    let mut cursor = 0;
    let mut aligned = original && !words.is_empty();
    let space = |s: &str| s.chars().all(char::is_whitespace);
    if aligned {
        for (i, word) in words.iter().enumerate() {
            while cursor < chars.len() && space(chars[cursor]) {
                cursor += 1;
            }
            if (cursor == 0 || chars[cursor - 1] == "\n")
                && chars[cursor..].starts_with(&["–", " "])
                && !word.starts_with('–')
            {
                cursor += 2;
            }
            let token: Vec<_> = word.graphemes(true).collect();
            if token.is_empty() || !chars[cursor..].starts_with(&token) {
                aligned = false;
                break;
            }
            align[cursor..cursor + token.len()].fill(Some(i as u32));
            cursor += token.len();
        }
        aligned &= chars[cursor..].iter().all(|s| space(s));
    }
    let marked: std::collections::HashSet<_> = marked.into_iter().collect();
    let mut group = 0u32;
    let mut was_space = true;
    let mut runs: Vec<CaptionGlyphRun> = Vec::new();
    for (i, ch) in chars.into_iter().enumerate() {
        let is_space = space(ch);
        if !is_space && was_space {
            group += 1;
        }
        let word = if aligned { align[i] } else { None };
        let face = family(ch, language, font);
        let underline = !is_space && marked.contains(&(group - 1));
        if let Some(last) = runs.last_mut()
            && last.face == face
            && last.word == word
            && last.underline == underline
        {
            last.text.push_str(ch);
        } else {
            runs.push(CaptionGlyphRun {
                text: ch.into(),
                face: face.into(),
                word,
                underline,
            });
        }
        was_space = is_space;
    }
    CaptionGlyphs { aligned, runs }
}

#[cfg(test)]
mod alignment_tests {
    use super::*;
    #[test]
    fn punctuation_and_rewording_never_inherit_a_neighbors_highlight() {
        let make = |text: &str| {
            caption_glyphs(
                text,
                vec!["First".into(), "word".into()],
                true,
                "en",
                "Inter",
                vec![1],
            )
        };
        let original = make("– First word");
        assert!(original.aligned);
        assert!(
            original
                .runs
                .iter()
                .any(|r| r.text == "word" && r.word == Some(1) && !r.underline)
        );
        let modified = make("– First new word");
        assert!(!modified.aligned);
        assert!(modified.runs.iter().all(|r| r.word.is_none()));
    }
}
