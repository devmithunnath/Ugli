//! RFC-compliant `.srt` (SubRip) and WebVTT (`.vtt`) subtitle parser and atomic `Document`
//! transcript / translation importer (`LITE-07b`).

use super::{
    TextEdit, Translation, cues, reconcile_words, source_hash,
    subtitles::{SubtitleRow, subtitle_rows},
};
use crate::{
    cutlist::mapping::TimelineMap,
    model::{
        SourceId,
        piece::PieceAddress,
        word::{Sentence, Word},
    },
    project::Document,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_SUBTITLE_IMPORT_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_SUBTITLE_IMPORT_CUES: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleFormat {
    Srt,
    Vtt,
}

impl SubtitleFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Vtt => "vtt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedSubtitleCue {
    pub index: usize,
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
    pub speaker: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedSubtitleTrack {
    pub format: SubtitleFormat,
    pub language_header: Option<String>,
    pub cues: Vec<ParsedSubtitleCue>,
}

#[derive(Clone, Debug)]
pub struct SubtitleImportOptions {
    pub language: Option<String>,
    /// `"edited"` (default, maps across surviving kept clips) or `"source"`.
    pub clock: String,
    pub source_id: Option<String>,
    /// When `true` (default for primary language or empty transcript), replaces `doc.words` & `doc.sentences`.
    /// When `false` and `language` differs from `doc.captions.language`, imports as a translation track.
    pub replace_transcript: bool,
}

impl Default for SubtitleImportOptions {
    fn default() -> Self {
        Self {
            language: None,
            clock: "edited".into(),
            source_id: None,
            replace_transcript: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleImportSummary {
    pub format: SubtitleFormat,
    pub target: String,
    pub language: String,
    pub imported_cues: usize,
    pub imported_words: usize,
    pub preview_cues: Vec<ParsedSubtitleCue>,
}

/// Auto-detects `.srt` vs WebVTT and parses subtitle cues with strict validation bounds.
pub fn parse_subtitles(raw: &str) -> Result<ParsedSubtitleTrack, String> {
    parse_subtitles_with_hint(raw, None)
}

/// Parses `.srt` or WebVTT subtitles with an optional explicit format hint (`"auto" | "srt" | "vtt"`).
pub fn parse_subtitles_with_hint(
    raw: &str,
    format_hint: Option<&str>,
) -> Result<ParsedSubtitleTrack, String> {
    if raw.len() > MAX_SUBTITLE_IMPORT_BYTES {
        return Err(format!(
            "Subtitle payload exceeds 10 MiB limit ({} bytes).",
            raw.len()
        ));
    }
    let stripped_bom = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    if stripped_bom.trim().is_empty() {
        return Err("Subtitle file is empty.".into());
    }
    if stripped_bom.contains('\0') {
        return Err("Subtitle payload contains NUL bytes (binary file rejected).".into());
    }

    // Normalize CRLF/CR to LF AND collapse whitespace-only separator lines (`"  \t  "`) to `""`
    // so Premiere/Resolve/Whisper exports with spaces on blank lines never merge adjacent cues!
    let normalized = stripped_bom
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(|l| if l.trim().is_empty() { "" } else { l })
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed_start = normalized.trim_start_matches([' ', '\t', '\n']);

    let detected_vtt = trimmed_start == "WEBVTT"
        || trimmed_start
            .strip_prefix("WEBVTT")
            .is_some_and(|rest| rest.starts_with([' ', '\t', '\n']));

    let format = match format_hint
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("vtt" | "webvtt") => {
            if !detected_vtt {
                return Err("Invalid WebVTT file: missing required `WEBVTT` header.".into());
            }
            SubtitleFormat::Vtt
        }
        Some("srt") => {
            if detected_vtt {
                return Err("Expected `.srt` format, but file starts with `WEBVTT` header.".into());
            }
            SubtitleFormat::Srt
        }
        Some(other) => {
            return Err(format!(
                "Unsupported subtitle format `{other}` (expected `auto`, `srt`, or `vtt`)."
            ));
        }
        None => {
            if detected_vtt {
                SubtitleFormat::Vtt
            } else {
                SubtitleFormat::Srt
            }
        }
    };

    let mut language_header: Option<String> = None;
    let body_text = if format == SubtitleFormat::Vtt {
        let mut parts = trimmed_start.splitn(2, "\n\n");
        let header_block = parts.next().unwrap_or("");
        for line in header_block.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("language")
            {
                let code = v.trim();
                if !code.is_empty() && code.len() <= 32 {
                    language_header = Some(code.to_owned());
                }
            }
        }
        parts.next().unwrap_or("")
    } else {
        trimmed_start
    };

    let mut raw_cues: Vec<(f64, f64, String, Option<String>)> = Vec::new();
    for block in body_text.split("\n\n") {
        let block_trimmed = block.trim();
        if block_trimmed.is_empty() {
            continue;
        }
        if format == SubtitleFormat::Vtt {
            let first_line = block_trimmed.lines().next().unwrap_or("").trim();
            if first_line == "NOTE"
                || first_line.starts_with("NOTE ")
                || first_line.starts_with("NOTE\t")
                || first_line == "STYLE"
                || first_line.starts_with("STYLE ")
                || first_line == "REGION"
                || first_line.starts_with("REGION ")
            {
                continue;
            }
        }

        let lines: Vec<&str> = block_trimmed.lines().collect();
        let Some(arrow_line_idx) = lines.iter().position(|l| l.contains("-->")) else {
            return Err(format!(
                "Malformed subtitle cue block missing `-->` timing line: `{}`.",
                lines.first().copied().unwrap_or("")
            ));
        };
        if arrow_line_idx > 1 {
            return Err(format!(
                "Malformed subtitle cue header before `-->`: `{}`.",
                lines[0]
            ));
        }
        if format == SubtitleFormat::Srt
            && arrow_line_idx == 1
            && !lines[0].trim().chars().all(|c| c.is_ascii_digit())
        {
            return Err(format!(
                "Invalid SRT sequence index `{}` before timestamp.",
                lines[0].trim()
            ));
        }

        let timing_line = lines[arrow_line_idx];
        let (start_sec, end_sec) = parse_timing_line(timing_line, format)?;
        if end_sec <= start_sec {
            return Err(format!(
                "Subtitle cue end timestamp must exceed start timestamp (`{timing_line}`)."
            ));
        }

        let payload_lines = &lines[arrow_line_idx + 1..];
        let (cleaned_text, speaker) = sanitize_cue_lines(payload_lines);
        if cleaned_text.is_empty() {
            continue;
        }
        if raw_cues.len() >= MAX_SUBTITLE_IMPORT_CUES {
            return Err(format!(
                "Subtitle file exceeds {MAX_SUBTITLE_IMPORT_CUES} cues."
            ));
        }
        raw_cues.push((start_sec, end_sec, cleaned_text, speaker));
    }

    if raw_cues.is_empty() {
        return Err("No valid subtitle cues found in file.".into());
    }

    let mut speaker_by_id: BTreeMap<String, Option<String>> = BTreeMap::new();
    let rows_in: Vec<SubtitleRow> = raw_cues
        .into_iter()
        .enumerate()
        .map(|(i, (start, end, text, speaker))| {
            let id = format!("imp-{i}");
            speaker_by_id.insert(id.clone(), speaker);
            SubtitleRow {
                id,
                text,
                start,
                end,
            }
        })
        .collect();

    let normalized_rows = subtitle_rows(rows_in, false);
    if normalized_rows.is_empty() {
        return Err("No non-empty subtitle intervals remained after normalization.".into());
    }

    let cues = normalized_rows
        .into_iter()
        .enumerate()
        .map(|(idx, r)| ParsedSubtitleCue {
            index: idx + 1,
            start_sec: r.start,
            end_sec: r.end,
            text: r.text,
            speaker: speaker_by_id.remove(&r.id).flatten(),
        })
        .collect();

    Ok(ParsedSubtitleTrack {
        format,
        language_header,
        cues,
    })
}

fn parse_timing_line(line: &str, format: SubtitleFormat) -> Result<(f64, f64), String> {
    let (lhs, rhs) = line
        .split_once("-->")
        .ok_or_else(|| format!("Missing `-->` in subtitle timing line `{line}`."))?;
    let start_token = lhs.trim();
    let end_token = rhs
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("Missing end timestamp in `{line}`."))?;
    let start = parse_timestamp(start_token, format)?;
    let end = parse_timestamp(end_token, format)?;
    Ok((start, end))
}

fn parse_timestamp(token: &str, format: SubtitleFormat) -> Result<f64, String> {
    let trimmed = token.trim();
    let (hms_part, millis_part) = if let Some(pair) = trimmed.split_once(',') {
        if format == SubtitleFormat::Vtt {
            return Err(format!(
                "WebVTT timestamps must use `.` millisecond separator, got `{trimmed}`."
            ));
        }
        pair
    } else if let Some(pair) = trimmed.split_once('.') {
        pair
    } else {
        return Err(format!(
            "Missing millisecond separator in timestamp `{trimmed}`."
        ));
    };

    if millis_part.is_empty()
        || millis_part.len() > 3
        || !millis_part.chars().all(|c| c.is_ascii_digit())
    {
        return Err(format!(
            "Invalid fractional milliseconds in timestamp `{trimmed}`."
        ));
    }
    let ms_raw: u64 = millis_part
        .parse()
        .map_err(|_| format!("Invalid milliseconds in `{trimmed}`."))?;
    let ms = match millis_part.len() {
        1 => ms_raw * 100,
        2 => ms_raw * 10,
        _ => ms_raw,
    };

    let parts: Vec<&str> = hms_part.split(':').collect();
    let (hours, mins, secs): (u64, u64, u64) = match parts.as_slice() {
        [h, m, s] => (
            parse_digits(h, trimmed)?,
            parse_digits(m, trimmed)?,
            parse_digits(s, trimmed)?,
        ),
        [m, s] if format == SubtitleFormat::Vtt => {
            (0, parse_digits(m, trimmed)?, parse_digits(s, trimmed)?)
        }
        _ => {
            return Err(format!(
                "Invalid timestamp format `{trimmed}` for {}.",
                format.as_str()
            ));
        }
    };

    if mins >= 60 || secs >= 60 || hours > 48 {
        return Err(format!("Out-of-range clock components in `{trimmed}`."));
    }
    let total_ms = ((hours * 3600 + mins * 60 + secs) * 1000) + ms;
    Ok(total_ms as f64 / 1000.0)
}

fn parse_digits(part: &str, full: &str) -> Result<u64, String> {
    if part.is_empty() || part.len() > 3 || !part.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Invalid numeric field `{part}` in `{full}`."));
    }
    part.parse::<u64>()
        .map_err(|_| format!("Invalid numeric field `{part}` in `{full}`."))
}

fn sanitize_cue_lines(lines: &[&str]) -> (String, Option<String>) {
    let mut speaker: Option<String> = None;
    let mut cleaned_lines: Vec<String> = Vec::new();

    for &raw_line in lines {
        let mut out = String::with_capacity(raw_line.len());
        let chars: Vec<char> = raw_line.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '<'
                && let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '>')
            {
                let tag_inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let tag_trim = tag_inner.trim();
                let parsed_speaker = if let Some(rest) = tag_trim
                    .strip_prefix("v ")
                    .or_else(|| tag_trim.strip_prefix("v\t"))
                {
                    let sp = rest.trim();
                    (!sp.is_empty()).then_some(sp)
                } else if let Some(rest) = tag_trim.strip_prefix("v.") {
                    // `<v.loud.bright Jane Doe>` has dot-separated classes before whitespace, then full speaker name;
                    // `<v.loud>` with no whitespace has classes only and no speaker annotation.
                    rest.split_once(char::is_whitespace)
                        .map(|(_, sp)| sp.trim())
                        .filter(|sp| !sp.is_empty())
                } else {
                    None
                };
                if let Some(sp) = parsed_speaker
                    && speaker.is_none()
                {
                    speaker = Some(sp.to_owned());
                }
                i += rel_end + 2;
                continue;
            }
            out.push(chars[i]);
            i += 1;
        }
        let decoded = decode_html_entities(&out);
        let filtered: String = decoded
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !matches!(
                        c,
                        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                    )
            })
            .collect();
        let trimmed = filtered.trim();
        if !trimmed.is_empty() {
            cleaned_lines.push(trimmed.to_owned());
        }
    }

    (cleaned_lines.join("\n"), speaker)
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    input
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Atomically applies a parsed `.srt` / WebVTT track onto `doc` (either into the primary canonical
/// transcript `words` + `sentences` + `captions`, or into a secondary `captions.translations` track).
pub fn apply_imported_subtitles(
    doc: &mut Document,
    track: &ParsedSubtitleTrack,
    opts: &SubtitleImportOptions,
) -> Result<SubtitleImportSummary, String> {
    if doc.project.sources().is_empty() {
        return Err("Import at least one media source before importing subtitles.".into());
    }

    let requested_lang = opts
        .language
        .as_deref()
        .or(track.language_header.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.captions.language)
        .to_owned();

    let import_as_translation = !opts.replace_transcript
        && !doc.words.is_empty()
        && !requested_lang.eq_ignore_ascii_case(&doc.captions.language);

    if import_as_translation {
        return apply_translation_subtitles(doc, track, &requested_lang);
    }

    apply_primary_transcript_subtitles(doc, track, opts, &requested_lang)
}

fn apply_translation_subtitles(
    doc: &mut Document,
    track: &ParsedSubtitleTrack,
    lang: &str,
) -> Result<SubtitleImportSummary, String> {
    let active_cues: Vec<_> = cues(doc).into_iter().filter(|c| !c.removed).collect();
    if active_cues.is_empty() {
        return Err("No active primary caption cues exist to attach translated subtitles.".into());
    }
    let mut lang_map: BTreeMap<String, Translation> = BTreeMap::new();
    for active in &active_cues {
        let best = track
            .cues
            .iter()
            .filter_map(|imp| {
                let overlap = (active.edit_end.min(imp.end_sec)
                    - active.edit_start.max(imp.start_sec))
                .max(0.0);
                (overlap > 0.02).then_some((overlap, imp))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, matched)) = best {
            lang_map.insert(
                active.id.clone(),
                Translation {
                    text: matched.text.clone(),
                    status: "reviewed".into(),
                    source_hash: source_hash(&active.lines.join("\n")),
                    engine: "import".into(),
                },
            );
        }
    }
    if lang_map.is_empty() {
        return Err(
            "Imported translation cues did not overlap any active timeline captions.".into(),
        );
    }
    let imported_count = lang_map.len();
    doc.captions.translations.insert(lang.to_owned(), lang_map);
    doc.captions.enabled = true;

    Ok(SubtitleImportSummary {
        format: track.format,
        target: "translation".into(),
        language: lang.to_owned(),
        imported_cues: imported_count,
        imported_words: 0,
        preview_cues: track.cues.iter().take(5).cloned().collect(),
    })
}

fn apply_primary_transcript_subtitles(
    doc: &mut Document,
    track: &ParsedSubtitleTrack,
    opts: &SubtitleImportOptions,
    lang: &str,
) -> Result<SubtitleImportSummary, String> {
    // Build source-allocated cue slices: `(SourceId, source_order, start_flicks, end_flicks, cue_text, speaker_idx)`
    let mut speaker_ids: BTreeMap<String, u8> = BTreeMap::new();
    let mut source_cues: Vec<(SourceId, u32, i64, i64, String, Option<u8>)> = Vec::new();

    if opts.clock.eq_ignore_ascii_case("source") {
        let target_source = if let Some(ref sid) = opts.source_id {
            doc.project
                .sources()
                .iter()
                .find(|s| s.id.as_uuid().to_string() == sid.trim())
                .ok_or_else(|| format!("Unknown sourceId `{sid}`."))?
        } else {
            doc.project
                .sources()
                .first()
                .ok_or_else(|| "Project has no sources.".to_owned())?
        };
        let dur_f = target_source.duration.0;
        for cue in &track.cues {
            let s_f = ((cue.start_sec * FLICKS_PER_SECOND as f64).round() as i64).clamp(0, dur_f);
            let e_f = ((cue.end_sec * FLICKS_PER_SECOND as f64).round() as i64).clamp(0, dur_f);
            if e_f - s_f >= 1_000 {
                let sp = resolve_speaker_index(&mut speaker_ids, cue.speaker.as_deref());
                source_cues.push((
                    target_source.id,
                    target_source.order,
                    s_f,
                    e_f,
                    cue.text.clone(),
                    sp,
                ));
            }
        }
    } else {
        let tl_map = TimelineMap::for_project(&doc.project, &doc.cuts)
            .map_err(|e| format!("Could not resolve edited timeline map: {e}"))?;
        let intervals = tl_map.selectable();
        if intervals.is_empty() {
            return Err("Edited timeline has no surviving kept clips.".into());
        }
        let source_lookup: BTreeMap<String, (SourceId, u32, i64)> = doc
            .project
            .sources()
            .iter()
            .map(|s| (s.id.as_uuid().to_string(), (s.id, s.order, s.duration.0)))
            .collect();

        for cue in &track.cues {
            let cue_es = (cue.start_sec * FLICKS_PER_SECOND as f64).round() as i64;
            let cue_ee = (cue.end_sec * FLICKS_PER_SECOND as f64).round() as i64;
            if cue_ee <= cue_es {
                continue;
            }
            // Pick the kept clip interval with maximum overlap with `[cue_es, cue_ee]`
            // so a cue stay coherent instead of duplicating its full text across a cut!
            let best_iv = intervals
                .iter()
                .filter_map(|iv| {
                    let iv_len = iv.end.saturating_sub(iv.start);
                    if iv_len <= 0 {
                        return None;
                    }
                    let iv_es = iv.edited_offset;
                    let iv_ee = iv_es.saturating_add(iv_len);
                    let ov_s = cue_es.max(iv_es);
                    let ov_e = cue_ee.min(iv_ee);
                    (ov_e > ov_s).then_some((ov_e - ov_s, iv, ov_s, ov_e))
                })
                .max_by_key(|(ov_len, _, _, _)| *ov_len);

            if let Some((_, iv, ov_s, ov_e)) = best_iv
                && let Some(&(src_id, src_order, src_dur)) = source_lookup.get(&iv.source_id)
            {
                let local_s = (iv.start + (ov_s - iv.edited_offset)).clamp(0, src_dur);
                let local_e = (iv.start + (ov_e - iv.edited_offset)).clamp(0, src_dur);
                if local_e - local_s >= 1_000 {
                    let sp = resolve_speaker_index(&mut speaker_ids, cue.speaker.as_deref());
                    source_cues.push((src_id, src_order, local_s, local_e, cue.text.clone(), sp));
                }
            }
        }
    }

    if source_cues.is_empty() {
        return Err("No subtitle cues fell within the project's media duration.".into());
    }

    // Sort strictly by `(source_order, start_flicks)` as required by `Document::validate()`.
    source_cues.sort_by_key(|c| (c.1, c.2, c.3));

    let mut new_words: Vec<Word> = Vec::new();
    let mut cue_word_ranges: Vec<(usize, usize, String)> = Vec::new();
    let mut cursor_by_source: BTreeMap<u32, i64> = BTreeMap::new();

    for (src_id, src_order, raw_s, raw_e, cue_text, speaker) in source_cues {
        let src_dur = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id == src_id)
            .map(|s| s.duration.0)
            .unwrap_or(raw_e);
        let floor = cursor_by_source.get(&src_order).copied().unwrap_or(0);
        let start_f = raw_s.max(floor).min(src_dur);
        let end_f = raw_e.min(src_dur);
        let tokens: Vec<&str> = cue_text
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() || end_f - start_f < tokens.len() as i64 {
            continue;
        }

        let total_span = end_f - start_f;
        let total_chars: usize = tokens.iter().map(|t| t.chars().count().max(1)).sum();
        let word_start_idx = new_words.len();
        let mut cur_f = start_f;

        for (t_idx, tok) in tokens.iter().enumerate() {
            let remaining_tokens = (tokens.len() - 1 - t_idx) as i64;
            let max_this_end = end_f - remaining_tokens;
            let w_end = if t_idx + 1 == tokens.len() {
                end_f
            } else {
                let weight = tok.chars().count().max(1) as i128;
                let prop = ((total_span as i128 * weight) / (total_chars.max(1) as i128)) as i64;
                (cur_f + prop.max(1)).min(max_this_end).max(cur_f + 1)
            };
            let range = TimeRange::new(Time(cur_f), Time(w_end))
                .map_err(|_| "Invalid word time range during subtitle import.".to_owned())?;
            let word = Word::new(
                (*tok).to_owned(),
                range,
                src_id,
                PieceAddress {
                    source_order: src_order,
                    index: 0,
                },
            )
            .with_recognition(speaker, Some(1000));
            new_words.push(word);
            cur_f = w_end;
        }
        cursor_by_source.insert(src_order, cur_f);
        let word_end_idx = new_words.len();
        if word_end_idx > word_start_idx {
            cue_word_ranges.push((word_start_idx, word_end_idx, cue_text));
        }
    }

    if new_words.is_empty() {
        return Err("No spoken words could be extracted from imported subtitles.".into());
    }

    if !doc.words.is_empty() {
        reconcile_words(&doc.words, &mut new_words);
    }

    let mut new_sentences: Vec<Sentence> = Vec::with_capacity(cue_word_ranges.len());
    let mut split_after: BTreeSet<String> = BTreeSet::new();
    let mut text_edits: Vec<TextEdit> = Vec::new();

    for (s_idx, (w_start, w_end, cue_text)) in cue_word_ranges.iter().enumerate() {
        let sentence = Sentence::from_words((s_idx + 1) as u32, &new_words, *w_start, *w_end)
            .map_err(|_| {
                "Failed building transcript sentences from imported subtitles.".to_owned()
            })?;
        new_sentences.push(sentence);

        if let Some(last_w) = new_words.get(w_end.saturating_sub(1)) {
            split_after.insert(last_w.word_id());
        }
        if cue_text.contains('\n') && cue_text.lines().count() <= doc.captions.rules.max_lines {
            let ids: Vec<String> = new_words[*w_start..*w_end]
                .iter()
                .map(Word::word_id)
                .collect();
            text_edits.push(TextEdit {
                words: ids,
                text: cue_text.clone(),
                by: "import".into(),
            });
        }
    }

    let imported_cues = new_sentences.len();
    let imported_words = new_words.len();

    doc.words = new_words;
    doc.sentences = new_sentences;
    doc.captions.enabled = true;
    doc.captions.language = lang.to_owned();
    doc.captions.edits.split_after = split_after;
    doc.captions.edits.text = text_edits;
    doc.captions.edits.merges.clear();
    doc.captions.edits.timing.clear();
    doc.captions.edits.corrections.clear();

    Ok(SubtitleImportSummary {
        format: track.format,
        target: "primary".into(),
        language: lang.to_owned(),
        imported_cues,
        imported_words,
        preview_cues: track.cues.iter().take(5).cloned().collect(),
    })
}

fn resolve_speaker_index(map: &mut BTreeMap<String, u8>, raw: Option<&str>) -> Option<u8> {
    let sp = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let next_id = (map.len() as u8).saturating_add(1);
    Some(*map.entry(sp.to_owned()).or_insert(next_id))
}
