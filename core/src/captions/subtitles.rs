//! Ordered edited-clock caption rows shared by ASS artwork, sidecars and embedded tracks.
use std::fmt::Write;

#[derive(Clone, Debug)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SubtitleRow {
    pub id: String,
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn subtitle_rows(mut cues: Vec<SubtitleRow>, ass: bool) -> Vec<SubtitleRow> {
    let minimum = if ass { 0.01 } else { 0.001 };
    cues.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    let mut rows: Vec<SubtitleRow> = Vec::with_capacity(cues.len());
    for mut cue in cues {
        if cue.text.is_empty() || !cue.start.is_finite() || !cue.end.is_finite() {
            continue;
        }
        cue.start = cue.start.max(0.);
        if cue.end - cue.start < minimum {
            continue;
        }
        if let Some(previous) = rows.last_mut()
            && previous.end > cue.start
        {
            if cue.start - previous.start >= minimum {
                previous.end = cue.start;
            } else {
                cue.start = previous.end;
            }
        }
        if cue.end - cue.start >= minimum {
            rows.push(cue);
        }
    }
    rows
}

fn stamp(seconds: f64, separator: char) -> String {
    let ms = (seconds * 1000.).round() as i64;
    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn render_subtitle_rows(
    rows: Vec<SubtitleRow>,
    web_vtt: bool,
    language: &str,
    top: bool,
) -> String {
    let (mut output, separator) = if web_vtt {
        ("WEBVTT\n\n".to_string(), '.')
    } else {
        (String::new(), ',')
    };
    let alignment = if web_vtt && top { " line:7%" } else { "" };
    let rtl = web_vtt && matches!(language.split('-').next(), Some("ar" | "he" | "fa" | "ur"));
    for (index, row) in rows.iter().enumerate() {
        let safe = row
            .text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let direction = if rtl { "\u{200f}" } else { "" };
        write!(
            &mut output,
            "{}\n{} --> {}{}\n{}{}\n\n",
            index + 1,
            stamp(row.start, separator),
            stamp(row.end, separator),
            alignment,
            direction,
            safe
        )
        .unwrap();
    }
    output
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn translation_source_hash(text: &str) -> String {
    super::source_hash(text)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn translation_review_length(max_chars: u32, lines: u32) -> u64 {
    u64::from(max_chars) * u64::from(lines.min(2)) * 13 / 10
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct CaptionFontInputs {
    pub face: String,
    pub ass_scale: f64,
    pub iso_language: String,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn caption_font_inputs(language: &str, bold: bool) -> CaptionFontInputs {
    let code = language.split('-').next().unwrap_or("");
    let (family, scale) = match code {
        "ar" | "fa" | "ur" => ("Arabic", 2.169),
        "hi" | "mr" => ("Deva", 1.906),
        "ja" => ("JP", 1.448),
        "zh" => ("SC", 1.43),
        _ => ("Latin", 1.43),
    };
    let iso = match code {
        "en" => "eng",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        "pt" => "por",
        "ja" => "jpn",
        "zh" => "zho",
        "hi" => "hin",
        "ml" => "mal",
        "ar" => "ara",
        "id" => "ind",
        "it" => "ita",
        "ko" => "kor",
        "he" => "heb",
        "fa" => "fas",
        "ru" => "rus",
        "uk" => "ukr",
        "nl" => "nld",
        "tr" => "tur",
        _ => "und",
    };
    CaptionFontInputs {
        face: format!(
            "FCCaption{family}{}",
            if bold { "Bold" } else { "Semibold" }
        ),
        ass_scale: scale,
        iso_language: iso.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clips_overlaps_escapes_text_and_keeps_rtl_top_alignment() {
        let row = |id: &str, a, b| SubtitleRow {
            id: id.into(),
            text: "A < B".into(),
            start: a,
            end: b,
        };
        let rows = subtitle_rows(vec![row("b", 1., 2.), row("a", 0., 1.5)], false);
        assert_eq!((rows[0].id.as_str(), rows[0].end), ("a", 1.0));
        let vtt = render_subtitle_rows(rows, true, "ar-EG", true);
        assert!(vtt.contains("00:00:00.000 --> 00:00:01.000 line:7%\n\u{200f}A &lt; B"));
    }
}
