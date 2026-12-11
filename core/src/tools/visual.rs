//! Visual & audio preview perception tools (`get_storyboard`, `get_clip_frame`, `get_clip_preview`).
//!
//! Computes exact edited-vs-source timeline sampling points using `TimelineMap` / `kept_ranges`
//! and renders bounded contact sheets, still frames, and 2–8 s cut-seam MP4/WAV previews via
//! Ugli's bundled `MediaTools` (`ffmpeg`) into the project's cache directory.
use super::{ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec};
use crate::{
    audio::cache::ProjectCache,
    cutlist::mapping::TimelineMap,
    media::{locate::MediaTools, screen_index::ScreenEventIndex},
    model::{SourceId, source::Source},
    project::Document,
    time::{FLICKS_PER_SECOND, Time},
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

pub fn storyboard_spec() -> ToolSpec {
    ToolSpec {
        name: "get_storyboard".into(),
        description: "Generate a zoomable 4×4 (default) visual contact sheet over an edited or source time window (e.g., 80s=5s/tile, 16s=1s/tile, 4s=250ms/tile) with exact per-tile timestamps.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string", "description": "Optional source UUID (required on clock=source when project has multiple sources)."},
                "clock": {"type": "string", "enum": ["edited", "source"], "description": "Clock for startMs/durationMs (default: edited)."},
                "startMs": {"type": "number", "minimum": 0},
                "durationMs": {"type": "number", "minimum": 500, "maximum": 300000, "description": "Window length in ms (default: min(80000, remaining))."},
                "cols": {"type": "integer", "minimum": 1, "maximum": 6, "description": "Grid columns (default: 4)."},
                "rows": {"type": "integer", "minimum": 1, "maximum": 6, "description": "Grid rows (default: 4)."},
                "tileWidth": {"type": "integer", "minimum": 120, "maximum": 640, "description": "Pixel width per tile (default: 320)."},
                "format": {"type": "string", "enum": ["jpeg", "png"], "description": "Output image format (default: jpeg)."},
                "mode": {"type": "string", "enum": ["uniform", "change_keyframes"], "description": "Sampling mode: `uniform` grid (default) or `change_keyframes` (1 tile per distinct graphic/seam/visual state, capped at 6 crisp 240px tiles)."},
                "focusRangeMs": {"type": "array", "items": {"type": "number", "minimum": 0}, "minItems": 2, "maxItems": 2, "description": "Optional [startMs, endMs] window to inspect only a modified region."},
                "includeBase64": {"type": "boolean", "description": "Include base64-encoded image bytes in response (default: true)."},
                "render": {"type": "boolean", "description": "Render contact sheet image via bundled FFmpeg (default: true; set false for timestamp plan only)."}
            },
            "additionalProperties": false
        }),
    }
}

pub fn clip_frame_spec() -> ToolSpec {
    ToolSpec {
        name: "get_clip_frame".into(),
        description: "Capture a single frame at an edited or source timestamp along with active layout, timed text, animation, canvas, and mirroring metadata.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "timeMs": {"type": "number", "minimum": 0},
                "sourceId": {"type": "string"},
                "clock": {"type": "string", "enum": ["edited", "source"]},
                "maxWidth": {"type": "integer", "minimum": 160, "maximum": 1920},
                "format": {"type": "string", "enum": ["jpeg", "png"]},
                "includeBase64": {"type": "boolean"},
                "render": {"type": "boolean"}
            },
            "required": ["timeMs"],
            "additionalProperties": false
        }),
    }
}

pub fn clip_preview_spec() -> ToolSpec {
    ToolSpec {
        name: "get_clip_preview".into(),
        description: "Render a bounded 2–8 second MP4 and/or 16 kHz mono WAV preview snippet around a cut seam or moment on the edited or source timeline.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "startMs": {"type": "number", "minimum": 0},
                "durationMs": {"type": "number", "minimum": 2000, "maximum": 8000, "description": "Preview clip length in ms (2000..=8000, default: 4000)."},
                "sourceId": {"type": "string"},
                "clock": {"type": "string", "enum": ["edited", "source"]},
                "maxWidth": {"type": "integer", "minimum": 240, "maximum": 1280},
                "includeVideoMp4": {"type": "boolean"},
                "includeAudioWav": {"type": "boolean"},
                "render": {"type": "boolean"}
            },
            "required": ["startMs"],
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoryboardArgs {
    source_id: Option<String>,
    clock: Option<String>,
    start_ms: Option<f64>,
    duration_ms: Option<f64>,
    cols: Option<u32>,
    rows: Option<u32>,
    tile_width: Option<u32>,
    format: Option<String>,
    mode: Option<String>,
    focus_range_ms: Option<[f64; 2]>,
    include_base64: Option<bool>,
    render: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrameArgs {
    time_ms: f64,
    source_id: Option<String>,
    clock: Option<String>,
    max_width: Option<u32>,
    format: Option<String>,
    include_base64: Option<bool>,
    render: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviewArgs {
    start_ms: f64,
    duration_ms: Option<f64>,
    source_id: Option<String>,
    clock: Option<String>,
    max_width: Option<u32>,
    include_video_mp4: Option<bool>,
    include_audio_wav: Option<bool>,
    render: Option<bool>,
}

fn flicks_to_ms(flicks: i64) -> f64 {
    flicks as f64 * 1000.0 / FLICKS_PER_SECOND as f64
}

fn ms_to_flicks(ms: f64) -> i64 {
    (ms * FLICKS_PER_SECOND as f64 / 1000.0).round() as i64
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn parse_source<'a>(doc: &'a Document, raw: &str) -> ToolResult<&'a Source> {
    let uuid = Uuid::parse_str(raw.trim())
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    let id = SourceId::try_from(uuid)
        .map_err(|_| ToolError::invalid(format!("Invalid sourceId `{raw}`.")))?;
    doc.project
        .sources()
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ToolError::not_found(format!("Unknown sourceId `{raw}`.")))
}

fn locate_media_tools(ctx: &ToolContext<'_>) -> ToolResult<MediaTools> {
    super::delivery::locate_media_tools(ctx)
}

fn previews_dir(doc: &Document, ctx: &ToolContext<'_>) -> ToolResult<PathBuf> {
    let dir = if let Some(root) = ctx.cache_root {
        let cache = ProjectCache::new(root, doc.project.id)
            .map_err(|e| ToolError::internal(format!("Cache directory unavailable: {e}")))?;
        cache
            .ensure()
            .map_err(|e| ToolError::internal(format!("Could not prepare cache directory: {e}")))?;
        cache.root().join("previews")
    } else {
        std::env::temp_dir()
            .join("ugli-previews")
            .join(doc.project.id.as_uuid().to_string())
    };
    fs::create_dir_all(&dir)
        .map_err(|e| ToolError::internal(format!("Could not create preview directory: {e}")))?;
    Ok(dir)
}

fn short_hash(parts: &[String]) -> String {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher.update(p.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn frame_duration_ms(doc: &Document, source: Option<&Source>) -> f64 {
    let src = source.or_else(|| doc.project.sources().first());
    if let Some(s) = src {
        let num = f64::from(s.frame_rate.numerator().max(1));
        let den = f64::from(s.frame_rate.denominator().max(1));
        let fps = (num / den).clamp(1.0, 240.0);
        return 1000.0 / fps;
    }
    1000.0 / 30.0
}

/// Computes the true post-`xfade` rendered edited timeline duration in milliseconds across all playable segments (cuts + blade splits).
fn rendered_edited_duration_ms(doc: &Document, timeline: &TimelineMap) -> f64 {
    let raw_ms = flicks_to_ms(timeline.duration().0);
    let Ok(clock) = crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
    else {
        return raw_ms;
    };
    clock.rendered_duration_ms
}

fn probe_media_duration_ms(ffprobe: &Path, media_path: &Path) -> Option<f64> {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(media_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs: f64 = text.trim().parse().ok()?;
    (secs.is_finite() && secs > 0.0).then_some(secs * 1000.0)
}

fn atomic_publish_file(tmp: &Path, final_path: &Path) -> ToolResult<()> {
    match fs::rename(tmp, final_path) {
        Ok(()) => Ok(()),
        Err(err) => {
            if final_path.is_file() {
                let _ = fs::remove_file(tmp);
                Ok(())
            } else {
                let _ = fs::remove_file(tmp);
                Err(ToolError::internal(format!(
                    "Could not publish preview image atomically: {err}"
                )))
            }
        }
    }
}

/// Converts a binary PPM (`P6`) RGB24 buffer produced by FFmpeg into a valid lossless PNG
/// using RFC 1950 zlib stored blocks so PNG output never depends on FFmpeg's optional zlib/libpng encoder.
pub(crate) fn encode_ppm_to_png(ppm: &[u8]) -> ToolResult<Vec<u8>> {
    // Parse binary P6 header: "P6 <width> <height> <maxval>\n<rgb bytes>"
    let mut i = 0usize;
    let next_token = |i: &mut usize| -> Option<String> {
        while *i < ppm.len() {
            if ppm[*i] == b'#' {
                while *i < ppm.len() && ppm[*i] != b'\n' {
                    *i += 1;
                }
            } else if ppm[*i].is_ascii_whitespace() {
                *i += 1;
            } else {
                break;
            }
        }
        let start = *i;
        while *i < ppm.len() && !ppm[*i].is_ascii_whitespace() && ppm[*i] != b'#' {
            *i += 1;
        }
        if *i > start {
            std::str::from_utf8(&ppm[start..*i])
                .ok()
                .map(str::to_string)
        } else {
            None
        }
    };
    let magic = next_token(&mut i).ok_or_else(|| ToolError::internal("Invalid PPM magic."))?;
    if magic != "P6" {
        return Err(ToolError::internal(format!(
            "Unsupported PPM format `{magic}`."
        )));
    }
    let width: u32 = next_token(&mut i)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ToolError::internal("Invalid PPM width."))?;
    let height: u32 = next_token(&mut i)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ToolError::internal("Invalid PPM height."))?;
    let maxval: u32 = next_token(&mut i)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ToolError::internal("Invalid PPM maxval."))?;
    if width == 0 || height == 0 || maxval != 255 || i >= ppm.len() {
        return Err(ToolError::internal("Invalid PPM dimensions or depth."));
    }
    // Single whitespace delimiter after maxval
    i += 1;
    let row_bytes = (width as usize) * 3;
    let expected = row_bytes * (height as usize);
    if ppm.len() < i + expected {
        return Err(ToolError::internal("Truncated PPM pixel payload."));
    }
    let pixels = &ppm[i..i + expected];

    // Build raw PNG scanlines (filter type 0 = None per row) + Adler-32
    let mut scanlines = Vec::with_capacity((row_bytes + 1) * (height as usize));
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for y in 0..(height as usize) {
        scanlines.push(0u8);
        s2 = (s2 + s1) % 65521;
        let row = &pixels[y * row_bytes..(y + 1) * row_bytes];
        scanlines.extend_from_slice(row);
        for &b in row {
            s1 = (s1 + u32::from(b)) % 65521;
            s2 = (s2 + s1) % 65521;
        }
    }
    let adler = (s2 << 16) | s1;

    // Wrap scanlines in RFC 1950 zlib stream with RFC 1951 uncompressed DEFLATE blocks (<= 65535 bytes each)
    let mut zdata = Vec::with_capacity(scanlines.len() + (scanlines.len() / 65535 + 1) * 5 + 6);
    zdata.push(0x78); // CMF: deflate, 32K window
    zdata.push(0x01); // FLG: no dict, check bits (0x7801 % 31 == 0)
    let mut offset = 0usize;
    while offset < scanlines.len() {
        let end = (offset + 65535).min(scanlines.len());
        let len = (end - offset) as u16;
        let is_final = end == scanlines.len();
        zdata.push(if is_final { 0x01 } else { 0x00 });
        zdata.extend_from_slice(&len.to_le_bytes());
        zdata.extend_from_slice(&(!len).to_le_bytes());
        zdata.extend_from_slice(&scanlines[offset..end]);
        offset = end;
    }
    zdata.extend_from_slice(&adler.to_be_bytes());

    let crc32 = |chunk_type: &[u8; 4], data: &[u8]| -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in chunk_type.iter().chain(data.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    };
    let push_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(kind, data).to_be_bytes());
    };

    let mut png = Vec::with_capacity(zdata.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 2; // Truecolor RGB
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zdata);
    push_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn extract_single_frame(
    ffmpeg: &Path,
    path: &Path,
    mirrored: bool,
    source_time_sec: f64,
    max_width: u32,
    output: &Path,
    format: &str,
) -> ToolResult<()> {
    if !path.is_absolute() || !path.is_file() {
        return Err(ToolError::not_found(format!(
            "Source media file is missing on disk: {}",
            path.display()
        )));
    }
    let is_raw_rgb = matches!(format, "png" | "ppm");
    let mut vf = if is_raw_rgb {
        format!("scale='min({max_width},iw)':-2")
    } else {
        format!("scale='min({max_width},iw)':-2:in_range=auto:out_range=pc")
    };
    if mirrored {
        vf.push_str(",hflip");
    }
    if is_raw_rgb {
        vf.push_str(",format=rgb24");
    } else {
        vf.push_str(",format=yuvj420p");
    }

    let ff_ext = if is_raw_rgb { "ppm" } else { "jpg" };
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    let tmp_ff = parent.join(format!("frame-tmp-{}.{ff_ext}", Uuid::now_v7()));

    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-ss")
        .arg(format!("{:.3}", source_time_sec.max(0.0)))
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(&vf);
    if is_raw_rgb {
        cmd.arg("-c:v").arg("ppm");
    } else {
        cmd.arg("-strict")
            .arg("unofficial")
            .arg("-c:v")
            .arg("mjpeg")
            .arg("-q:v")
            .arg("4");
    }
    cmd.arg(&tmp_ff)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| ToolError::internal(format!("Failed to launch FFmpeg: {e}")))?;
    if !out.status.success() || !tmp_ff.is_file() {
        let _ = fs::remove_file(&tmp_ff);
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(ToolError::internal(format!(
            "FFmpeg frame extraction failed: {}",
            err.trim()
        )));
    }
    if format == "png" {
        let ppm_bytes = fs::read(&tmp_ff).map_err(|e| {
            let _ = fs::remove_file(&tmp_ff);
            ToolError::internal(format!("Could not read extracted PPM frame: {e}"))
        })?;
        let _ = fs::remove_file(&tmp_ff);
        let png_bytes = encode_ppm_to_png(&ppm_bytes)?;
        let tmp_png = parent.join(format!("frame-tmp-{}.png", Uuid::now_v7()));
        fs::write(&tmp_png, &png_bytes)
            .map_err(|e| ToolError::internal(format!("Could not write PNG frame: {e}")))?;
        atomic_publish_file(&tmp_png, output)
    } else {
        atomic_publish_file(&tmp_ff, output)
    }
}

pub fn execute_storyboard(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: StoryboardArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_storyboard arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let mode = args.mode.as_deref().unwrap_or("uniform");
    if !matches!(mode, "uniform" | "change_keyframes") {
        return Err(ToolError::invalid(
            "mode must be `uniform` or `change_keyframes`.",
        ));
    }
    let cols = args
        .cols
        .unwrap_or(if mode == "change_keyframes" { 3 } else { 4 })
        .clamp(1, 6);
    let rows = args
        .rows
        .unwrap_or(if mode == "change_keyframes" { 2 } else { 4 })
        .clamp(1, 6);
    let tile_width = args
        .tile_width
        .unwrap_or(if mode == "change_keyframes" { 240 } else { 320 })
        .clamp(120, 640);
    let format = args.format.as_deref().unwrap_or("jpeg");
    if !matches!(format, "jpeg" | "png") {
        return Err(ToolError::invalid("format must be `jpeg` or `png`."));
    }
    let include_base64 = args.include_base64.unwrap_or(true);
    let should_render = args.render.unwrap_or(true);

    let filter_source = match args.source_id.as_deref() {
        Some(raw) => Some(parse_source(doc, raw)?),
        None => None,
    };
    if doc.project.sources().is_empty() {
        return Err(ToolError::not_found("Project has no video sources."));
    }

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let raw_total_ms = if clock == "source" {
        let src = match filter_source {
            Some(s) => s,
            None if doc.project.sources().len() == 1 => &doc.project.sources()[0],
            None => {
                return Err(ToolError::invalid(
                    "sourceId is required when clock is `source` and project has multiple sources.",
                ));
            }
        };
        flicks_to_ms(src.duration.0)
    } else {
        flicks_to_ms(timeline.duration().0)
    };
    let rendered_total_ms = if clock == "edited" {
        rendered_edited_duration_ms(doc, &timeline)
    } else {
        raw_total_ms
    };
    let total_ms = rendered_total_ms;
    if total_ms <= 0.0 {
        return Err(ToolError::not_found("Timeline has zero playable duration."));
    }
    let frame_ms = frame_duration_ms(doc, filter_source);
    let max_seek_ms = (total_ms - frame_ms).max(0.0);

    let (requested_start_ms, focused_dur) = if let Some([a, b]) = args.focus_range_ms {
        if !a.is_finite() || !b.is_finite() || a < 0.0 || b <= a {
            return Err(ToolError::invalid(
                "focusRangeMs must be [startMs, endMs] with endMs > startMs.",
            ));
        }
        (a, Some((b - a).max(100.0)))
    } else {
        (args.start_ms.unwrap_or(0.0), args.duration_ms)
    };
    if !requested_start_ms.is_finite() || requested_start_ms < 0.0 {
        return Err(ToolError::invalid("startMs must be a non-negative number."));
    }
    if requested_start_ms > raw_total_ms + 1.0 {
        return Err(ToolError::invalid("startMs is out of timeline bounds."));
    }
    let start_ms = requested_start_ms.min(max_seek_ms);
    let clamped = (start_ms - requested_start_ms).abs() > 0.01;
    let remaining = (total_ms - start_ms).max(1.0);
    let duration_ms = focused_dur
        .unwrap_or_else(|| remaining.min(80_000.0))
        .clamp(1.0, remaining);
    let tile_count = (cols * rows) as usize;
    let step_ms = duration_ms / tile_count as f64;

    struct TileSample<'a> {
        index: usize,
        clock_ms: f64,
        edited_ms: Option<f64>,
        source_ms: f64,
        source: &'a Source,
    }
    let mut samples: Vec<TileSample<'_>> = Vec::with_capacity(tile_count);

    let rendered_clock =
        crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).map_err(
            |e| ToolError::internal(format!("Could not build rendered timeline clock: {e}")),
        )?;

    let sample_times: Vec<f64> = if mode == "change_keyframes" {
        let win_end = (start_ms + duration_ms).min(max_seek_ms);
        let mut pts: Vec<f64> = vec![(start_ms + 150.0).min(win_end)];
        for seam in &rendered_clock.seams {
            let t = seam.xfade_offset_ms;
            if t >= start_ms && t <= win_end {
                pts.push(t);
            }
        }
        for anim in &doc.project.animations {
            let mid = (flicks_to_ms(anim.scope.start) + flicks_to_ms(anim.scope.end)) * 0.5;
            if mid >= start_ms && mid <= win_end {
                pts.push(mid);
            }
        }
        for txt in &doc.project.timed_texts {
            let (s_f, e_f) =
                if let (Some(es), Some(ee)) = (txt.edited_start_flicks, txt.edited_end_flicks) {
                    (es, ee)
                } else {
                    (txt.start_flicks, txt.end_flicks)
                };
            let mid = (flicks_to_ms(s_f) + flicks_to_ms(e_f)) * 0.5;
            if mid >= start_ms && mid <= win_end {
                pts.push(mid);
            }
        }
        for ov in &doc.project.media_overlays {
            let mid = (flicks_to_ms(ov.start_flicks) + flicks_to_ms(ov.end_flicks)) * 0.5;
            if mid >= start_ms && mid <= win_end {
                pts.push(mid);
            }
        }
        pts.push((win_end - 150.0).max(start_ms));
        pts.sort_by(f64::total_cmp);
        let mut deduped: Vec<f64> = Vec::new();
        for t in pts {
            if deduped.last().is_none_or(|prev| (t - *prev).abs() >= 350.0) {
                deduped.push(t.clamp(0.0, max_seek_ms));
            }
        }
        if deduped.len() > tile_count {
            let stride = (deduped.len() - 1) as f64 / (tile_count - 1).max(1) as f64;
            deduped = (0..tile_count)
                .map(|i| deduped[(i as f64 * stride).round() as usize])
                .collect();
        } else if deduped.len() < 4.min(tile_count) {
            let fill = 4.min(tile_count);
            deduped = (0..fill)
                .map(|i| {
                    (start_ms + (i as f64 + 0.5) * (duration_ms / fill as f64))
                        .clamp(0.0, max_seek_ms)
                })
                .collect();
        }
        deduped
    } else {
        (0..tile_count)
            .map(|idx| {
                (start_ms + (idx as f64 + 0.5) * step_ms)
                    .min(max_seek_ms)
                    .max(0.0)
            })
            .collect()
    };

    for (idx, t_ms) in sample_times.into_iter().enumerate() {
        if clock == "source" {
            let src = filter_source.unwrap_or(&doc.project.sources()[0]);
            let s_time = Time(ms_to_flicks(t_ms).clamp(0, src.duration.0));
            let e_ms = rendered_clock
                .source_to_rendered(src.id, s_time)
                .map(round2);
            samples.push(TileSample {
                index: idx,
                clock_ms: round2(t_ms),
                edited_ms: e_ms,
                source_ms: round2(t_ms),
                source: src,
            });
        } else {
            let Some((sid, src_t)) = rendered_clock.rendered_to_source(t_ms) else {
                continue;
            };
            let Some(src) = doc.project.sources().iter().find(|s| s.id == sid) else {
                continue;
            };
            samples.push(TileSample {
                index: idx,
                clock_ms: round2(t_ms),
                edited_ms: Some(round2(t_ms)),
                source_ms: round2(flicks_to_ms(src_t.0)),
                source: src,
            });
        }
    }

    let mut image_path: Option<String> = None;
    let mut base64_data: Option<String> = None;
    let mime = if format == "png" {
        "image/png"
    } else {
        "image/jpeg"
    };

    if should_render && !samples.is_empty() {
        let movie = if clock == "edited" {
            Some(super::movie::sample_movie(
                doc,
                current_revision,
                ctx,
                start_ms,
                (start_ms + duration_ms + 100.0).min(total_ms),
            )?)
        } else {
            None
        };
        let tools = locate_media_tools(ctx)?;
        let movie_dur_ms = movie
            .as_ref()
            .and_then(|m| probe_media_duration_ms(&tools.ffprobe, &m.path));
        let out_dir = previews_dir(doc, ctx)?;
        let key = short_hash(&[
            format!(
                "sb:{current_revision}:{clock}:{cols}x{rows}:{tile_width}:{format}:{:?}:{:?}",
                movie.as_ref().map(|m| &m.path),
                filter_source.map(|s| s.id)
            ),
            format!("{:.1}:{:.1}", start_ms, duration_ms),
        ]);
        let ext = if format == "png" { "png" } else { "jpg" };
        let final_path = out_dir.join(format!("storyboard-{key}.{ext}"));

        if !final_path.is_file() {
            let work_dir = out_dir.join(format!("sb-tmp-{}", Uuid::now_v7()));
            fs::create_dir_all(&work_dir)
                .map_err(|e| ToolError::internal(format!("Could not create temp dir: {e}")))?;
            let render_res = (|| -> ToolResult<()> {
                for (i, sample) in samples.iter().enumerate() {
                    let tile_file = work_dir.join(format!("tile_{:02}.ppm", i + 1));
                    let seek_ms = if let Some(ref m) = movie {
                        let raw_rel = (sample.clock_ms - m.start_ms).max(0.0);
                        if let Some(md) = movie_dur_ms {
                            raw_rel.min((md - frame_ms).max(0.0))
                        } else {
                            raw_rel
                        }
                    } else {
                        sample.source_ms
                    };
                    extract_single_frame(
                        &tools.ffmpeg,
                        movie.as_ref().map_or(&sample.source.path, |m| &m.path),
                        movie.is_none() && sample.source.mirrored,
                        seek_ms / 1000.0,
                        tile_width,
                        &tile_file,
                        "ppm",
                    )?;
                }
                let seq = work_dir.join("tile_%02d.ppm");
                let ff_ext = if format == "png" { "ppm" } else { "jpg" };
                let tmp_ff = out_dir.join(format!("storyboard-tmp-{}.{ff_ext}", Uuid::now_v7()));
                let tile_vf = if format == "png" {
                    format!("tile={cols}x{rows}:padding=2:color=black,format=rgb24")
                } else {
                    format!(
                        "tile={cols}x{rows}:padding=2:color=black,scale=in_range=auto:out_range=pc,format=yuvj420p"
                    )
                };
                let mut cmd = Command::new(&tools.ffmpeg);
                cmd.arg("-hide_banner")
                    .arg("-loglevel")
                    .arg("error")
                    .arg("-y")
                    .arg("-i")
                    .arg(&seq)
                    .arg("-vf")
                    .arg(&tile_vf)
                    .arg("-frames:v")
                    .arg("1");
                if format == "png" {
                    cmd.arg("-c:v").arg("ppm");
                } else {
                    cmd.arg("-strict")
                        .arg("unofficial")
                        .arg("-c:v")
                        .arg("mjpeg")
                        .arg("-q:v")
                        .arg("4");
                }
                cmd.arg(&tmp_ff)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                let out = cmd.output().map_err(|e| {
                    let _ = fs::remove_file(&tmp_ff);
                    ToolError::internal(format!("Failed to compose storyboard: {e}"))
                })?;
                if !out.status.success() || !tmp_ff.is_file() {
                    let _ = fs::remove_file(&tmp_ff);
                    let err = String::from_utf8_lossy(&out.stderr);
                    return Err(ToolError::internal(format!(
                        "FFmpeg storyboard tile composition failed: {}",
                        err.trim()
                    )));
                }
                if format == "png" {
                    let ppm_bytes = fs::read(&tmp_ff).map_err(|e| {
                        let _ = fs::remove_file(&tmp_ff);
                        ToolError::internal(format!("Could not read storyboard PPM: {e}"))
                    })?;
                    let _ = fs::remove_file(&tmp_ff);
                    let png_bytes = encode_ppm_to_png(&ppm_bytes)?;
                    let tmp_png = out_dir.join(format!("storyboard-tmp-{}.png", Uuid::now_v7()));
                    fs::write(&tmp_png, &png_bytes).map_err(|e| {
                        ToolError::internal(format!("Could not write storyboard PNG: {e}"))
                    })?;
                    atomic_publish_file(&tmp_png, &final_path)
                } else {
                    atomic_publish_file(&tmp_ff, &final_path)
                }
            })();
            let _ = fs::remove_dir_all(&work_dir);
            render_res?;
        }
        image_path = Some(final_path.to_string_lossy().into_owned());
        if include_base64 {
            let bytes = fs::read(&final_path).map_err(|e| {
                ToolError::internal(format!("Could not read storyboard image: {e}"))
            })?;
            base64_data = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
    }

    let tiles: Vec<Value> = samples
        .iter()
        .map(|s| {
            json!({
                "index": s.index,
                "row": s.index / cols as usize,
                "col": s.index % cols as usize,
                "timeMs": s.clock_ms,
                "editedTimeMs": s.edited_ms,
                "sourceTimeMs": s.source_ms,
                "sourceId": s.source.id.as_uuid().to_string(),
            })
        })
        .collect();

    let mut payload = json!({
        "revision": current_revision,
        "clock": clock,
        "startMs": round2(start_ms),
        "durationMs": round2(duration_ms),
        "renderedDurationMs": round2(rendered_total_ms),
        "clamped": clamped,
        "intervalPerTileMs": round2(step_ms),
        "cols": cols,
        "rows": rows,
        "tileWidth": tile_width,
        "mimeType": mime,
        "path": image_path,
        "tiles": tiles,
    });
    if let Some(b64) = base64_data {
        payload["base64"] = json!(b64);
    }
    Ok(ToolOutcome {
        payload,
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn execute_clip_frame(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: FrameArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_clip_frame arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    if !args.time_ms.is_finite() || args.time_ms < 0.0 {
        return Err(ToolError::invalid("timeMs must be a non-negative number."));
    }
    let max_width = args.max_width.unwrap_or(960).clamp(160, 1920);
    let format = args.format.as_deref().unwrap_or("jpeg");
    if !matches!(format, "jpeg" | "png") {
        return Err(ToolError::invalid("format must be `jpeg` or `png`."));
    }
    let include_base64 = args.include_base64.unwrap_or(true);
    let should_render = args.render.unwrap_or(true);

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let rendered_total_ms = rendered_edited_duration_ms(doc, &timeline);
    let (source, source_time, edited_time_ms, clamped_time_ms, clamped, frame_ms) = if clock
        == "source"
    {
        let src = match args.source_id.as_deref() {
            Some(raw) => parse_source(doc, raw)?,
            None if doc.project.sources().len() == 1 => &doc.project.sources()[0],
            None => {
                return Err(ToolError::invalid(
                    "sourceId is required when clock is `source` and project has multiple sources.",
                ));
            }
        };
        let f_ms = frame_duration_ms(doc, Some(src));
        let max_ms = (flicks_to_ms(src.duration.0) - f_ms).max(0.0);
        let eff_ms = args.time_ms.min(max_ms).max(0.0);
        let st = Time(ms_to_flicks(eff_ms).clamp(0, src.duration.0));
        let rendered_clock =
            crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).ok();
        let et = rendered_clock
            .as_ref()
            .and_then(|c| c.source_to_rendered(src.id, st))
            .map(round2)
            .or_else(|| {
                timeline
                    .to_edited(src.id, st)
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)))
            });
        (
            src,
            st,
            et,
            eff_ms,
            (eff_ms - args.time_ms).abs() > 0.01,
            f_ms,
        )
    } else {
        let f_ms = frame_duration_ms(doc, None);
        let max_ms = (rendered_total_ms - f_ms).max(0.0);
        let eff_ms = args.time_ms.min(max_ms).max(0.0);
        let rendered_clock =
            crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).map_err(
                |e| ToolError::internal(format!("Could not build rendered timeline clock: {e}")),
            )?;
        let Some((sid, st)) = rendered_clock.rendered_to_source(eff_ms) else {
            return Err(ToolError::not_found(
                "No playable footage at the requested edited timestamp.",
            ));
        };
        let src = doc
            .project
            .sources()
            .iter()
            .find(|s| s.id == sid)
            .ok_or_else(|| ToolError::not_found("Mapped source missing from project."))?;
        (
            src,
            st,
            Some(round2(eff_ms)),
            eff_ms,
            (eff_ms - args.time_ms).abs() > 0.01,
            f_ms,
        )
    };

    let source_id_str = source.id.as_uuid().to_string();
    let active_layouts: Vec<Value> = doc
        .project
        .recording_layouts
        .iter()
        .filter(|l| l.source_id == source_id_str)
        .flat_map(|l| {
            let matching_sections: Vec<Value> = l
                .sections
                .iter()
                .filter(|sec| source_time.0 >= sec.range.start && source_time.0 < sec.range.end)
                .map(|sec| {
                    json!({
                        "kind": "section",
                        "startMs": round2(flicks_to_ms(sec.range.start)),
                        "endMs": round2(flicks_to_ms(sec.range.end)),
                        "layout": sec.layout,
                    })
                })
                .collect();
            if matching_sections.is_empty() {
                l.default_layout
                    .as_ref()
                    .map(|layout| vec![json!({"kind": "default", "layout": layout})])
                    .unwrap_or_default()
            } else {
                matching_sections
            }
        })
        .collect();

    let clamped_edited_flicks = ms_to_flicks(clamped_time_ms);
    let active_texts: Vec<Value> = doc
        .project
        .timed_texts
        .iter()
        .filter(|t| {
            if clock == "edited" && (t.is_sequence_clock() || t.anchored_word_id.is_some()) {
                t.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words)
                    .into_iter()
                    .any(|(es, ee)| clamped_edited_flicks >= es && clamped_edited_flicks < ee)
            } else {
                t.source_id == source_id_str
                    && source_time.0 >= t.start_flicks
                    && source_time.0 < t.end_flicks
            }
        })
        .map(|t| json!({"id": t.id, "text": t.text}))
        .collect();

    let active_end_freeze_window: Option<(i64, i64)> =
        if clock == "edited" && !doc.project.freeze_frames.is_empty() {
            crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts)
                .ok()
                .and_then(|rc| {
                    rc.segments.into_iter().find_map(|seg| {
                        if seg.source_start_flicks == seg.source_end_flicks
                            && seg.rendered_end_ms > seg.rendered_start_ms
                            && clamped_time_ms >= seg.rendered_start_ms - 1.0
                            && clamped_time_ms <= seg.rendered_end_ms + 1.0
                        {
                            let at_f = seg.source_start_flicks;
                            let rel_ms = (clamped_time_ms - seg.rendered_start_ms).max(0.0);
                            let virtual_f = at_f + ms_to_flicks(rel_ms);
                            Some((at_f, virtual_f))
                        } else {
                            None
                        }
                    })
                })
        } else {
            None
        };

    let active_animations: Vec<Value> = doc
        .project
        .animations
        .iter()
        .filter(|a| {
            if a.scope.source != source.id {
                return false;
            }
            if let Some((at_f, virtual_f)) = active_end_freeze_window {
                a.scope.start <= virtual_f && a.scope.end >= at_f
            } else {
                source_time.0 >= a.scope.start && source_time.0 < a.scope.end
            }
        })
        .map(|a| json!({"title": a.scene.title, "layers": a.scene.layers.len()}))
        .collect();

    let mut path_str: Option<String> = None;
    let mut base64_data: Option<String> = None;
    let mime = if format == "png" {
        "image/png"
    } else {
        "image/jpeg"
    };

    let mut rendered_dims: Option<(u32, u32)> = None;
    if should_render {
        let movie = if clock == "edited" {
            Some(super::movie::sample_movie(
                doc,
                current_revision,
                ctx,
                clamped_time_ms,
                (clamped_time_ms + 120.0).min(rendered_total_ms.max(clamped_time_ms + 120.0)),
            )?)
        } else {
            None
        };
        let tools = locate_media_tools(ctx)?;
        let movie_dur_ms = movie
            .as_ref()
            .and_then(|m| probe_media_duration_ms(&tools.ffprobe, &m.path));
        let out_dir = previews_dir(doc, ctx)?;
        let key = short_hash(&[
            source.id.as_uuid().to_string(),
            format!(
                "{}:{}:{max_width}:{format}:{:?}",
                source_time.0,
                source.mirrored,
                movie.as_ref().map(|m| &m.path)
            ),
        ]);
        let ext = if format == "png" { "png" } else { "jpg" };
        let out_file = out_dir.join(format!("frame-{key}.{ext}"));
        if !out_file.is_file() {
            let seek_ms = if let Some(ref m) = movie {
                let raw_rel = (clamped_time_ms - m.start_ms).max(0.0);
                if let Some(md) = movie_dur_ms {
                    raw_rel.min((md - frame_ms).max(0.0))
                } else {
                    raw_rel
                }
            } else {
                flicks_to_ms(source_time.0)
            };
            extract_single_frame(
                &tools.ffmpeg,
                movie.as_ref().map_or(&source.path, |m| &m.path),
                movie.is_none() && source.mirrored,
                seek_ms / 1000.0,
                max_width,
                &out_file,
                format,
            )?;
        }
        rendered_dims = image::image_dimensions(&out_file).ok();
        path_str = Some(out_file.to_string_lossy().into_owned());
        if include_base64 {
            let bytes = fs::read(&out_file)
                .map_err(|e| ToolError::internal(format!("Could not read frame image: {e}")))?;
            base64_data = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
    }

    let (report_width, report_height) = rendered_dims.unwrap_or_else(|| {
        if clock == "edited" {
            match doc.project.canvas {
                crate::model::project::ProjectCanvas::Vertical9x16 => (1080, 1920),
                crate::model::project::ProjectCanvas::Landscape16x9 => (1920, 1080),
                crate::model::project::ProjectCanvas::Legacy
                | crate::model::project::ProjectCanvas::MatchFirstVideo => {
                    (source.display_width, source.display_height)
                }
            }
        } else {
            (source.display_width, source.display_height)
        }
    });

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "timeMs": round2(clamped_time_ms),
            "requestedTimeMs": round2(args.time_ms),
            "clamped": clamped,
            "renderedDurationMs": round2(rendered_total_ms),
            "editedTimeMs": edited_time_ms,
            "sourceTimeMs": round2(flicks_to_ms(source_time.0)),
            "sourceId": source.id.as_uuid().to_string(),
            "width": report_width,
            "height": report_height,
            "sourceWidth": source.display_width,
            "sourceHeight": source.display_height,
            "mirrored": source.mirrored,
            "canvas": doc.project.canvas,
            "activeLayouts": active_layouts,
            "activeTimedTexts": active_texts,
            "activeAnimations": active_animations,
            "mimeType": mime,
            "path": path_str,
            "base64": base64_data,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn execute_clip_preview(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: PreviewArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_clip_preview arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    if !args.start_ms.is_finite() || args.start_ms < 0.0 {
        return Err(ToolError::invalid("startMs must be non-negative."));
    }
    let duration_ms = args.duration_ms.unwrap_or(4000.0);
    if !duration_ms.is_finite() || !(2000.0..=8000.0).contains(&duration_ms) {
        return Err(ToolError::invalid(
            "durationMs must be between 2000 and 8000 ms.",
        ));
    }
    let max_width = args.max_width.unwrap_or(640).clamp(240, 1280);
    let include_video = args.include_video_mp4.unwrap_or(true);
    let include_audio = args.include_audio_wav.unwrap_or(true);
    let should_render = args.render.unwrap_or(true);

    let mut segments: Vec<PreviewSegment<'_>> = Vec::new();
    let mut cut_seams_ms: Vec<f64> = Vec::new();

    if clock == "source" {
        let src = match args.source_id.as_deref() {
            Some(raw) => parse_source(doc, raw)?,
            None if doc.project.sources().len() == 1 => &doc.project.sources()[0],
            None => {
                return Err(ToolError::invalid(
                    "sourceId is required when clock is `source` and project has multiple sources.",
                ));
            }
        };
        let s_start = Time(ms_to_flicks(args.start_ms).clamp(0, src.duration.0));
        let s_end = Time(ms_to_flicks(args.start_ms + duration_ms).clamp(0, src.duration.0));
        if s_end <= s_start {
            return Err(ToolError::invalid(
                "Preview window is outside source bounds.",
            ));
        }
        segments.push(PreviewSegment {
            source: src,
            source_start: s_start,
            source_end: s_end,
            edited_start_ms: 0.0,
        });
    } else {
        let kept = crate::cutlist::kept::kept_ranges_for_project(&doc.project, &doc.cuts)
            .map_err(|e| ToolError::internal(format!("Could not map kept ranges: {e}")))?;
        let req_start = Time(ms_to_flicks(args.start_ms));
        let req_end = Time(ms_to_flicks(args.start_ms + duration_ms));
        let mut cursor = Time::ZERO;
        for seg in kept {
            let seg_len = seg.range.duration();
            let seg_edited_start = cursor;
            let seg_edited_end = Time(cursor.0 + seg_len.0);
            cursor = seg_edited_end;

            let ov_start = req_start.max(seg_edited_start);
            let ov_end = req_end.min(seg_edited_end);
            if ov_end <= ov_start {
                continue;
            }
            if !segments.is_empty() {
                cut_seams_ms.push(round2(flicks_to_ms(ov_start.0 - req_start.0)));
            }
            let src = doc
                .project
                .sources()
                .iter()
                .find(|s| s.id == seg.source_id)
                .ok_or_else(|| ToolError::not_found("Kept segment source missing."))?;
            let local_in = ov_start.0 - seg_edited_start.0;
            let local_out = ov_end.0 - seg_edited_start.0;
            segments.push(PreviewSegment {
                source: src,
                source_start: Time(seg.range.start().0 + local_in),
                source_end: Time(seg.range.start().0 + local_out),
                edited_start_ms: round2(flicks_to_ms(ov_start.0)),
            });
        }
    }

    if segments.is_empty() {
        return Err(ToolError::not_found(
            "Preview window does not intersect any playable timeline segment.",
        ));
    }

    let actual_dur_ms: f64 = segments
        .iter()
        .map(|s| flicks_to_ms(s.source_end.0 - s.source_start.0))
        .sum();

    let mut video_path: Option<String> = None;
    let mut audio_wav_path: Option<String> = None;

    if should_render && (include_video || include_audio) {
        let movie = if clock == "edited" {
            Some(super::movie::sample_movie(
                doc,
                current_revision,
                ctx,
                args.start_ms,
                args.start_ms + actual_dur_ms,
            )?)
        } else {
            None
        };
        let tools = locate_media_tools(ctx)?;
        let out_dir = previews_dir(doc, ctx)?;
        let sig: Vec<String> = segments
            .iter()
            .map(|s| {
                format!(
                    "{}:{}-{}:{}",
                    s.source.id.as_uuid(),
                    s.source_start.0,
                    s.source_end.0,
                    max_width
                )
            })
            .collect();
        let mut sig = sig;
        if let Some(movie) = &movie {
            sig.push(movie.path.to_string_lossy().into_owned());
        }
        let key = short_hash(&sig);
        let mp4_out = out_dir.join(format!("preview-{key}.mp4"));
        let wav_out = out_dir.join(format!("preview-{key}.wav"));

        for seg in &segments {
            if !seg.source.local_path().is_some_and(Path::is_file) {
                return Err(ToolError::not_found(format!(
                    "Source media file is missing on disk: {}",
                    seg.source.path.display()
                )));
            }
        }

        let mut composed_source = segments[0].source.clone();
        let sample_segments;
        let rendered_segments = if let Some(movie) = &movie {
            composed_source.path = movie.path.clone();
            composed_source.mirrored = false;
            // Read the delivered mix, including projects whose only audio is the music bed.
            composed_source.has_audio = tools
                .probe(&movie.path, 0)
                .map_err(|_| ToolError::conflict("Could not inspect the edited sample audio."))?
                .source
                .has_audio;
            sample_segments = vec![PreviewSegment {
                source: &composed_source,
                source_start: Time(ms_to_flicks(args.start_ms - movie.start_ms)),
                source_end: Time(ms_to_flicks(args.start_ms - movie.start_ms + actual_dur_ms)),
                edited_start_ms: args.start_ms,
            }];
            &sample_segments
        } else {
            &segments
        };
        if include_video && !mp4_out.is_file() {
            render_concat_preview(&tools.ffmpeg, rendered_segments, max_width, &mp4_out, false)?;
        }
        let audible = rendered_segments.iter().any(|s| s.source.has_audio);
        if include_audio && audible && !wav_out.is_file() {
            render_concat_preview(&tools.ffmpeg, rendered_segments, max_width, &wav_out, true)?;
        }
        if include_video {
            video_path = Some(mp4_out.to_string_lossy().into_owned());
        }
        if include_audio && audible {
            audio_wav_path = Some(wav_out.to_string_lossy().into_owned());
        }
    }

    let seg_json: Vec<Value> = segments
        .iter()
        .map(|s| {
            json!({
                "sourceId": s.source.id.as_uuid().to_string(),
                "sourceStartMs": round2(flicks_to_ms(s.source_start.0)),
                "sourceEndMs": round2(flicks_to_ms(s.source_end.0)),
                "editedStartMs": s.edited_start_ms,
                "durationMs": round2(flicks_to_ms(s.source_end.0 - s.source_start.0)),
            })
        })
        .collect();

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "startMs": round2(args.start_ms),
            "endMs": round2(args.start_ms + actual_dur_ms),
            "durationMs": round2(actual_dur_ms),
            "cutSeamsMs": cut_seams_ms,
            "segments": seg_json,
            "videoPath": video_path,
            "audioWavPath": audio_wav_path,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn render_concat_preview(
    ffmpeg: &Path,
    segments: &[PreviewSegRef<'_>],
    max_width: u32,
    output: &Path,
    audio_only_wav: bool,
) -> ToolResult<()> {
    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y");
    for seg in segments {
        let start_s = seg.source_start.0 as f64 / FLICKS_PER_SECOND as f64;
        let dur_s = (seg.source_end.0 - seg.source_start.0) as f64 / FLICKS_PER_SECOND as f64;
        cmd.arg("-ss")
            .arg(format!("{start_s:.3}"))
            .arg("-t")
            .arg(format!("{dur_s:.3}"))
            .arg("-i")
            .arg(&seg.source.path);
    }

    if audio_only_wav {
        if segments.len() == 1 {
            cmd.arg("-vn")
                .arg("-ac")
                .arg("1")
                .arg("-ar")
                .arg("16000")
                .arg("-c:a")
                .arg("pcm_s16le")
                .arg(output);
        } else {
            let mut filter = String::new();
            for i in 0..segments.len() {
                filter.push_str(&format!(
                    "[{i}:a]aresample=16000,aformat=channel_layouts=mono[a{i}];"
                ));
            }
            for i in 0..segments.len() {
                filter.push_str(&format!("[a{i}]"));
            }
            filter.push_str(&format!("concat=n={}:v=0:a=1[aout]", segments.len()));
            cmd.arg("-filter_complex")
                .arg(filter)
                .arg("-map")
                .arg("[aout]")
                .arg("-c:a")
                .arg("pcm_s16le")
                .arg(output);
        }
    } else {
        let has_audio = segments.iter().all(|s| s.source.has_audio);
        let mut filter = String::new();
        for (i, seg) in segments.iter().enumerate() {
            let flip = if seg.source.mirrored { ",hflip" } else { "" };
            filter.push_str(&format!(
                "[{i}:v]scale='min({max_width},iw)':-2{flip},setsar=1[v{i}];"
            ));
            if has_audio {
                filter.push_str(&format!(
                    "[{i}:a]aresample=48000,aformat=channel_layouts=stereo[a{i}];"
                ));
            }
        }
        for i in 0..segments.len() {
            filter.push_str(&format!("[v{i}]"));
            if has_audio {
                filter.push_str(&format!("[a{i}]"));
            }
        }
        let a_flag = if has_audio { 1 } else { 0 };
        let a_label = if has_audio { "[aout]" } else { "" };
        filter.push_str(&format!(
            "concat=n={}:v=1:a={a_flag}[vout]{a_label}",
            segments.len()
        ));
        cmd.arg("-filter_complex")
            .arg(filter)
            .arg("-map")
            .arg("[vout]");
        if has_audio {
            cmd.arg("-map").arg("[aout]").arg("-c:a").arg("aac");
        }
        let encoder = crate::export::runner::probe_best_h264_encoder(ffmpeg);
        cmd.arg("-c:v")
            .arg(&encoder.codec)
            .args(&encoder.extra_args)
            .arg("-b:v")
            .arg("1500k")
            .arg("-pix_fmt")
            .arg("yuv420p")
            .arg("-movflags")
            .arg("+faststart")
            .arg(output);
    }

    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ToolError::internal(format!("Failed to launch FFmpeg preview: {e}")))?;
    if !out.status.success() || !output.is_file() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(ToolError::internal(format!(
            "FFmpeg preview render failed: {}",
            err.trim()
        )));
    }
    Ok(())
}

pub fn screen_events_spec() -> ToolSpec {
    ToolSpec {
        name: "get_screen_events".into(),
        description: "Query Ugli's on-device visual activity & OCR screen index (scene changes, UI actions, scroll/motion bursts, and on-screen text) on the edited or source clock.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": {"type": "string", "description": "Optional source UUID to limit results to one clip."},
                "clock": {"type": "string", "enum": ["edited", "source"], "description": "Clock used for startMs/endMs filtering (default: edited)."},
                "startMs": {"type": "number", "minimum": 0},
                "endMs": {"type": "number", "minimum": 0},
                "query": {"type": "string", "description": "Optional case-insensitive substring match across OCR text and event summaries."},
                "minMotion": {"type": "number", "minimum": 0, "maximum": 1},
                "includeCut": {"type": "boolean", "description": "Whether to include screen events inside cut-out footage (default: false on edited clock, true on source clock)."}
            },
            "additionalProperties": false
        }),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScreenEventsArgs {
    source_id: Option<String>,
    clock: Option<String>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    query: Option<String>,
    min_motion: Option<f64>,
    include_cut: Option<bool>,
}

pub fn execute_screen_events(
    doc: &Document,
    current_revision: u64,
    raw_args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let args: ScreenEventsArgs = serde_json::from_value(raw_args.clone())
        .map_err(|e| ToolError::invalid(format!("Invalid get_screen_events arguments: {e}")))?;

    let clock = args.clock.as_deref().unwrap_or("edited");
    if !matches!(clock, "edited" | "source") {
        return Err(ToolError::invalid("clock must be `edited` or `source`."));
    }
    let start_ms = args.start_ms.unwrap_or(0.0);
    let end_ms = args.end_ms.unwrap_or(f64::MAX);
    if !start_ms.is_finite() || start_ms < 0.0 || !end_ms.is_finite() || end_ms <= start_ms {
        return Err(ToolError::invalid("Invalid startMs/endMs range."));
    }
    let min_motion = args.min_motion.unwrap_or(0.0) as f32;
    let query_lower = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let include_cut = args.include_cut.unwrap_or(clock == "source");

    let filter_source = match args.source_id.as_deref() {
        Some(raw) => Some(parse_source(doc, raw)?),
        None => None,
    };
    let sources: Vec<&Source> = doc
        .project
        .sources()
        .iter()
        .filter(|s| filter_source.is_none_or(|f| f.id == s.id))
        .collect();
    if sources.is_empty() {
        return Err(ToolError::not_found("Project has no matching sources."));
    }

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let mut indexed_sources = 0usize;
    let mut events_out: Vec<Value> = Vec::new();

    for source in sources {
        let Some(root) = ctx.cache_root else {
            continue;
        };
        let Ok(cache) = ProjectCache::new(root, doc.project.id) else {
            continue;
        };
        let Ok(paths) = cache.source(source.id, &source.file_fingerprint) else {
            continue;
        };
        let Ok(index) = ScreenEventIndex::read_cached(&paths.screen_events) else {
            continue;
        };
        indexed_sources += 1;

        for ev in &index.events {
            if ev.motion_score < min_motion {
                continue;
            }
            if let Some(q) = &query_lower {
                let in_summary = ev.summary.to_lowercase().contains(q);
                let in_ocr = ev
                    .ocr_texts
                    .iter()
                    .any(|o| o.text.to_lowercase().contains(q));
                if !in_summary && !in_ocr {
                    continue;
                }
            }
            let ev_start = Time(ev.start_flicks);
            let ev_end = Time(ev.end_flicks);
            let fully_cut = doc.cuts.excluded_sources().contains(&source.id)
                || doc.cuts.for_source(source.id).iter().any(|c| {
                    c.removes_footage() && c.range.start() <= ev_start && c.range.end() >= ev_end
                });
            if !include_cut && fully_cut {
                continue;
            }
            let s_start_ms = flicks_to_ms(ev.start_flicks);
            let s_end_ms = flicks_to_ms(ev.end_flicks);
            let edited_start = if fully_cut {
                None
            } else {
                timeline
                    .to_edited(source.id, ev_start)
                    .ok()
                    .map(|t| flicks_to_ms(t.0))
            };
            let edited_end = if fully_cut {
                None
            } else {
                timeline
                    .to_edited(source.id, ev_end)
                    .ok()
                    .map(|t| flicks_to_ms(t.0))
            };
            let (win_s, win_e) = if clock == "source" {
                (s_start_ms, s_end_ms)
            } else {
                match (edited_start, edited_end) {
                    (Some(es), Some(ee)) => (es, ee),
                    _ => {
                        let mapped = timeline
                            .to_edited(source.id, ev_start)
                            .ok()
                            .map(|t| flicks_to_ms(t.0))
                            .unwrap_or(0.0);
                        (mapped, mapped)
                    }
                }
            };
            if win_e < start_ms || win_s > end_ms {
                continue;
            }
            events_out.push(json!({
                "sourceId": source.id.as_uuid().to_string(),
                "sourceStartMs": round2(s_start_ms),
                "sourceEndMs": round2(s_end_ms),
                "editedStartMs": edited_start.map(round2),
                "editedEndMs": edited_end.map(round2),
                "kind": ev.kind,
                "motionScore": round2(f64::from(ev.motion_score)),
                "summary": ev.summary,
                "ocrTexts": ev.ocr_texts,
                "cut": fully_cut,
            }));
        }
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "clock": clock,
            "indexedSources": indexed_sources,
            "count": events_out.len(),
            "events": events_out,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn list_visual_changes_spec() -> ToolSpec {
    ToolSpec {
        name: "list_visual_changes".into(),
        description: "List detected visual shot boundaries and 64-bit pHash-deduplicated keyframes for project clips (pure-Rust HSV+Sobel shot detection, auto-computed and cached on demand). Use this to find scene cuts, slide transitions, or distinct visual moments without scanning duplicate frames.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "sourceId": { "type": "string", "description": "Optional single source UUID to inspect." },
                "shotsOnly": { "type": "boolean", "description": "If true, return only shot boundaries (default false)." },
                "sampleIntervalMs": { "type": "integer", "description": "Sampling interval in ms (250..5000, default 1000)." }
            },
            "additionalProperties": false
        }),
    }
}

pub fn execute_list_visual_changes(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let filter_source = args.get("sourceId").and_then(Value::as_str);
    let shots_only = args
        .get("shotsOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sample_interval_ms = args
        .get("sampleIntervalMs")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(250, 5_000) as u32)
        .unwrap_or(1000);

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let mut sources_out = Vec::new();
    for source in doc.project.sources() {
        let sid = source.id.as_uuid().to_string();
        if let Some(target) = filter_source
            && target != sid
        {
            continue;
        }
        let cache_paths = ctx
            .cache_root
            .and_then(|root| ProjectCache::new(root, doc.project.id).ok())
            .and_then(|cache| cache.source(source.id, &source.file_fingerprint).ok());

        let index = if let Some(ref paths) = cache_paths
            && let Ok(cached) =
                crate::media::visual_index::VisualIndex::read_cached(&paths.visual_index)
        {
            Some(cached)
        } else if let Ok(tools) = locate_media_tools(ctx) {
            match crate::media::visual_index::analyze_media_visual_index(
                &tools,
                sid.clone(),
                &source.path,
                source.duration,
                sample_interval_ms,
            ) {
                Ok(idx) => {
                    if let Some(ref paths) = cache_paths {
                        let _ = idx.write_cached(&paths.visual_index);
                    }
                    Some(idx)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let Some(idx) = index else {
            continue;
        };

        let shots: Vec<Value> = idx
            .shots
            .iter()
            .map(|s| {
                let edited_start = timeline
                    .to_edited(source.id, Time(s.start_flicks))
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)));
                json!({
                    "index": s.index,
                    "sourceStartMs": round2(flicks_to_ms(s.start_flicks)),
                    "sourceEndMs": round2(flicks_to_ms(s.end_flicks)),
                    "editedStartMs": edited_start,
                    "changeScore": round2(f64::from(s.change_score)),
                })
            })
            .collect();

        let keyframes: Vec<Value> = if shots_only {
            Vec::new()
        } else {
            idx.distinct_keyframes
                .iter()
                .map(|kf| {
                    let edited_ms = timeline
                        .to_edited(source.id, Time(kf.time_flicks))
                        .ok()
                        .map(|t| round2(flicks_to_ms(t.0)));
                    json!({
                        "sourceMs": round2(flicks_to_ms(kf.time_flicks)),
                        "editedMs": edited_ms,
                        "hammingFromPrev": kf.hamming_from_prev,
                        "changeScore": round2(f64::from(kf.change_score)),
                        "isShotBoundary": kf.is_shot_boundary,
                        "shotIndex": kf.shot_index,
                    })
                })
                .collect()
        };

        sources_out.push(json!({
            "sourceId": sid,
            "totalSampledFrames": idx.total_sampled_frames,
            "distinctFrameCount": idx.distinct_frame_count,
            "dedupRatio": round2(f64::from(idx.dedup_ratio)),
            "shotCount": shots.len(),
            "shots": shots,
            "distinctKeyframes": keyframes,
        }));
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "sourceCount": sources_out.len(),
            "sources": sources_out,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

pub fn search_project_moments_spec() -> ToolSpec {
    ToolSpec {
        name: "search_project_moments".into(),
        description: "Sub-millisecond SQLite FTS5 BM25 search across the entire project's unified multimodal index (spoken transcript, on-screen Vision OCR text, visual shot boundaries, and mouse click clusters) with ±3s cross-modal temporal fusion. Returns exact source and edited timestamps.".into(),
        read_only: true,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Free-text search query (spoken phrase, slide heading, error message, code identifier, or visual action)." },
                "kinds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional modality filter: subset of ['speech', 'ocr', 'screen_event', 'shot', 'mouse']."
                },
                "sourceId": { "type": "string", "description": "Optional single source UUID to search." },
                "limit": { "type": "integer", "description": "Maximum results to return (1..50, default 12)." },
                "includeCut": { "type": "boolean", "description": "Include moments inside currently cut ranges (default true)." }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }
}

pub fn execute_search_project_moments(
    doc: &Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid("`query` must be a non-empty string."))?;
    let kinds: Option<Vec<String>> = args.get("kinds").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect()
    });
    let filter_source = args.get("sourceId").and_then(Value::as_str);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(1, 50) as usize)
        .unwrap_or(12);
    let include_cut = args
        .get("includeCut")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let fallback_root = std::env::temp_dir().join("ugli-multimodal-cache");
    let root = ctx.cache_root.unwrap_or(fallback_root.as_path());
    let db_path = crate::media::multimodal_index::index_db_path(root, doc)
        .map_err(|e| ToolError::internal(format!("Could not open multimodal index: {e}")))?;
    let stats =
        crate::media::multimodal_index::sync_project_index(doc, ctx.cache_root, &db_path)
            .map_err(|e| ToolError::internal(format!("Could not sync multimodal index: {e}")))?;
    let raw_hits = crate::media::multimodal_index::search_moments(
        &db_path,
        query,
        kinds.as_deref(),
        filter_source,
        limit * 2,
    )
    .map_err(|e| ToolError::internal(format!("Multimodal FTS5 search failed: {e}")))?;

    let timeline = TimelineMap::for_project(&doc.project, &doc.cuts)
        .map_err(|e| ToolError::internal(format!("Could not map timeline clocks: {e}")))?;

    let mut hits_out = Vec::new();
    for hit in raw_hits {
        if hits_out.len() >= limit {
            break;
        }
        let source_uuid = uuid::Uuid::parse_str(&hit.source_id).ok();
        let source_obj =
            source_uuid.and_then(|u| doc.project.sources().iter().find(|s| s.id.as_uuid() == u));
        let (fully_cut, edited_start, edited_end) = if let Some(src) = source_obj {
            let s_t = Time(hit.start_flicks);
            let e_t = Time(hit.end_flicks);
            let cut =
                doc.cuts.excluded_sources().contains(&src.id)
                    || doc.cuts.for_source(src.id).iter().any(|c| {
                        c.removes_footage() && c.range.start() <= s_t && c.range.end() >= e_t
                    });
            let es = if cut {
                None
            } else {
                timeline
                    .to_edited(src.id, s_t)
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)))
            };
            let ee = if cut {
                None
            } else {
                timeline
                    .to_edited(src.id, e_t)
                    .ok()
                    .map(|t| round2(flicks_to_ms(t.0)))
            };
            (cut, es, ee)
        } else {
            (false, None, None)
        };
        if !include_cut && fully_cut {
            continue;
        }
        let meta: Value = serde_json::from_str(&hit.meta_json).unwrap_or_else(|_| json!({}));
        hits_out.push(json!({
            "sourceId": hit.source_id,
            "kind": hit.kind,
            "sourceStartMs": round2(flicks_to_ms(hit.start_flicks)),
            "sourceEndMs": round2(flicks_to_ms(hit.end_flicks)),
            "editedStartMs": edited_start,
            "editedEndMs": edited_end,
            "text": hit.text,
            "score": round2(hit.fused_score),
            "corroboratingModalities": hit.corroborating_modalities,
            "cut": fully_cut,
            "meta": meta,
        }));
    }

    Ok(ToolOutcome {
        payload: json!({
            "revision": current_revision,
            "query": query,
            "indexStats": stats,
            "count": hits_out.len(),
            "hits": hits_out,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

// Type alias helper for render_concat_preview signature clarity.
type PreviewSegRef<'a> = PreviewSegment<'a>;

struct PreviewSegment<'a> {
    source: &'a Source,
    source_start: Time,
    source_end: Time,
    edited_start_ms: f64,
}
