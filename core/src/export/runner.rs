//! Self-contained pure-Rust cross-platform LGPLv2.1 FFmpeg export & preview runner (`LITE-09` & `GFX-02`).
//!
//! Replaces the macOS-only `Ugli.app --ugli-movie-job` Swift worker with a 100% cross-platform
//! Rust pipeline across macOS, Windows, and Linux:
//! - Dynamic hardware H.264 encoder prober (`h264_videotoolbox` / `h264_nvenc` / `h264_qsv` /
//!   `h264_amf` / `h264_mf` / `h264_vaapi` / `libopenh264`).
//! - Automatic `-c:v libvpx-vp9` input decoder injection for VP9 Alpha `.webm` overlays and
//!   Rec.709 straight-alpha (`alpha=straight`) compositing (`GFX-02`).
//! - Pure-Rust `SlateClip`, `MotionScene` v2 `.ffconcat`, animated/static `TimedText`, `ColorGrade`
//!   and `.cube` 3D LUTs, `ZoomSection`, `RedactionMask`, `FreezeFrameHold`, `xfade` transitions,
//!   viral `libass` `captions.ass` burn-in, `.srt`/`.vtt` sidecars, embedded `mov_text`, 2-pass
//!   `loudnorm` voice polish, and speech-ducked A2 music & anchored SFX.
//! - Live `-progress pipe:1` (`0–100%`) `progress.json` streaming and `< 100 ms` job cancellation.

use super::{
    ExportError,
    movie::{
        FrozenMovie, MoviePixels, MovieRenderPlan,
        audio::{
            AudioSlice, compute_edited_speech_spans, movie_audio_stems, parse_measurement,
            plan_a2_clip_ducking, plan_sfx_voiceover_ducking,
        },
        geometry::{
            MovieRate, MovieSize, MovieSlice, movie_canvas_size, movie_encoder, movie_output_rate,
            movie_video_slice_with_reframe, place_movie_source,
        },
        publication::MovieSidecar,
    },
};
use crate::{
    api::dto::KeptRecord,
    audio::library::materialize_library_audio,
    captions::{
        self,
        subtitles::{SubtitleRow, render_subtitle_rows, subtitle_rows},
        viral::render_viral_captions_ass_for_language,
    },
    cutlist::kept::{kept_ranges_for_project, playable_segments_for_project},
    media::{
        locate::MediaTools,
        probe::{ProbedAsset, requires_libvpx_vp9_alpha_decoder},
    },
    model::{
        audio_mix::resolve_audio_clips_with_words,
        project::ProjectCanvas,
        slate::{FreezeFramePosition, SlatePosition},
        source::{FramingMode, Source},
        speed::{build_chained_atempo_filter, partition_speed_spans, speed_adjusted_duration_ms},
        transform::resolve_clip_transform,
    },
    project::Document,
    render::{
        MotionFrameFormat, export_freeze_motion_track_ffconcat, export_motion_track_ffconcat,
        render_svg_file_rgba, render_timed_text_frame_rgba, write_branded_slate_pam,
        write_rgba_pam,
    },
    time::FLICKS_PER_SECOND,
    tools::security::SandboxPolicy,
    typography::{build_isolated_font_system, escape_ffmpeg_filter_path, libass_fonts_dir},
};
use cosmic_text::{FontSystem, SwashCache};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Supported output resolution presets for `start_movie_export` and `runner`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportResolutionOption {
    #[default]
    Standard,
    Vertical540,
    Vertical720,
    Vertical1080,
    Horizontal540,
    Horizontal720,
}

impl ExportResolutionOption {
    pub fn parse(raw: Option<&str>, default_vertical: bool) -> Result<Self, ExportError> {
        let base = raw.map(|s| s.split_once('@').map_or(s, |(r, _)| r));
        match base {
            None => Ok(if default_vertical {
                Self::Vertical1080
            } else {
                Self::Standard
            }),
            Some("standard") => Ok(Self::Standard),
            Some("vertical540") => Ok(Self::Vertical540),
            Some("vertical720") => Ok(Self::Vertical720),
            Some("vertical1080") => Ok(Self::Vertical1080),
            Some("horizontal540") => Ok(Self::Horizontal540),
            Some("horizontal720") => Ok(Self::Horizontal720),
            Some("540p") => Ok(if default_vertical {
                Self::Vertical540
            } else {
                Self::Horizontal540
            }),
            Some("720p") => Ok(if default_vertical {
                Self::Vertical720
            } else {
                Self::Horizontal720
            }),
            Some("1080p") => Ok(if default_vertical {
                Self::Vertical1080
            } else {
                Self::Standard
            }),
            Some(_) => Err(ExportError::InvalidEdit),
        }
    }
}

/// Subtitle burn-in, embedded track, and sidecar delivery options.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportCaptionOptions {
    #[serde(default)]
    pub burn: Option<String>,
    #[serde(default)]
    pub embedded: Vec<String>,
    #[serde(default)]
    pub sidecars: BTreeMap<String, Vec<String>>,
}

/// Complete request payload for a pure-Rust movie or sample export run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieExportRequest {
    pub path: PathBuf,
    #[serde(default)]
    pub resolution: Option<String>,
    /// Optional container override (`"mp4"` default, or `"webm"` for `libvpx-vp9` proxy on stripped Linux WebViews).
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub captions: Option<ExportCaptionOptions>,
    #[serde(default)]
    pub sample_start_ms: Option<f64>,
    #[serde(default)]
    pub sample_end_ms: Option<f64>,
    #[serde(default)]
    pub replace_existing: bool,
}

/// Probed best available H.264 encoder for a specific `ffmpeg` binary on the current host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedVideoEncoder {
    pub codec: String,
    pub extra_args: Vec<String>,
    pub supports_h264_metadata_bsf: bool,
}

/// Final outcome of a synchronous or background movie export job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportRunOutcome {
    Completed {
        output_path: PathBuf,
        encoder: String,
        depth_hero_spans: usize,
        warnings: Vec<String>,
    },
    Cancelled,
}

struct StageCleanupGuard(PathBuf);

impl Drop for StageCleanupGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Probeswhether `ffmpeg` supports a specific decoder (e.g. `"libvpx-vp9"`, `"png"`).
pub fn ffmpeg_supports_decoder(ffmpeg: &Path, decoder_name: &str) -> bool {
    static DECODERS: OnceLock<Mutex<HashMap<PathBuf, BTreeSet<String>>>> = OnceLock::new();
    let key = ffmpeg
        .canonicalize()
        .unwrap_or_else(|_| ffmpeg.to_path_buf());
    let cache = DECODERS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(set) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return set.contains(decoder_name);
    }
    let mut found = BTreeSet::new();
    if let Ok(out) = Command::new(ffmpeg)
        .args(["-hide_banner", "-decoders"])
        .stdin(Stdio::null())
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[0].len() == 6 {
                found.insert(parts[1].to_owned());
            }
        }
    }
    let has = found.contains(decoder_name);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, found);
    has
}

/// FFmpeg 6 uses a named option to read a graph from a file. Newer builds
/// also accept the file-indirection syntax and may omit the legacy option.
fn filtergraph_file_option(ffmpeg: &Path) -> &'static str {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut options = cache.lock().unwrap_or_else(|e| e.into_inner());
    options.entry(ffmpeg.to_owned()).or_insert_with(|| {
        let legacy = Command::new(ffmpeg)
            .args(["-hide_banner", "-h", "full"])
            .output()
            .is_ok_and(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some("-filter_complex_script"))
            });
        if legacy {
            "-filter_complex_script"
        } else {
            "-/filter_complex"
        }
    })
}

/// Probes whether `ffmpeg` supports a specific encoder (e.g. `"libvpx-vp9"`, `"libopus"`).
pub fn ffmpeg_supports_encoder(ffmpeg: &Path, encoder_name: &str) -> bool {
    static ENCODER_LIST: OnceLock<Mutex<HashMap<PathBuf, BTreeSet<String>>>> = OnceLock::new();
    let key = ffmpeg
        .canonicalize()
        .unwrap_or_else(|_| ffmpeg.to_path_buf());
    let cache = ENCODER_LIST.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(set) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return set.contains(encoder_name);
    }
    let mut found = BTreeSet::new();
    if let Ok(out) = Command::new(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[0].len() == 6 {
                found.insert(parts[1].to_owned());
            }
        }
    }
    let has = found.contains(encoder_name);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, found);
    has
}

fn ffmpeg_supports_bsf(ffmpeg: &Path, bsf_name: &str) -> bool {
    Command::new(ffmpeg)
        .args(["-hide_banner", "-bsfs"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.trim() == bsf_name)
        })
}

/// Probes the fastest working H.264 encoder on the current host by executing a real 1-frame
/// `128×128` hardware/software encode test and caching the winner per `ffmpeg` binary path.
pub fn probe_best_h264_encoder(ffmpeg: &Path) -> SelectedVideoEncoder {
    static ENCODERS: OnceLock<Mutex<HashMap<PathBuf, SelectedVideoEncoder>>> = OnceLock::new();
    let key = ffmpeg
        .canonicalize()
        .unwrap_or_else(|_| ffmpeg.to_path_buf());
    let cache = ENCODERS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return hit;
    }

    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[
            ("h264_videotoolbox", &["-allow_sw", "1"]),
            ("libopenh264", &[]),
            ("libx264", &["-preset", "veryfast"]),
        ]
    } else if cfg!(target_os = "windows") {
        &[
            ("h264_nvenc", &[]),
            ("h264_qsv", &[]),
            ("h264_amf", &[]),
            ("h264_mf", &[]),
            ("libopenh264", &[]),
            ("libx264", &["-preset", "veryfast"]),
        ]
    } else {
        &[
            ("h264_nvenc", &[]),
            ("h264_qsv", &[]),
            ("h264_amf", &[]),
            ("h264_vaapi", &[]),
            ("libopenh264", &[]),
            ("libx264", &["-preset", "veryfast"]),
        ]
    };

    let has_h264_bsf = ffmpeg_supports_bsf(ffmpeg, "h264_metadata");
    let probe_mp4 = std::env::temp_dir().join(format!(".ugli-enc-probe-{}.mp4", Uuid::now_v7()));
    let mut selected: Option<SelectedVideoEncoder> = None;

    for &(codec, extra) in candidates {
        let _ = fs::remove_file(&probe_mp4);
        let mut cmd = Command::new(ffmpeg);
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x141416:s=128x128:d=0.04:r=25",
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            codec,
        ]);
        cmd.args(extra);
        cmd.args(["-b:v", "400k"]).arg(&probe_mp4);
        if let Ok(out) = cmd.stdin(Stdio::null()).output()
            && out.status.success()
            && probe_mp4.metadata().is_ok_and(|m| m.len() > 64)
        {
            selected = Some(SelectedVideoEncoder {
                codec: codec.to_owned(),
                extra_args: extra.iter().map(|s| (*s).to_owned()).collect(),
                supports_h264_metadata_bsf: has_h264_bsf,
            });
            break;
        }
    }
    let _ = fs::remove_file(&probe_mp4);

    let winner = selected.unwrap_or_else(|| SelectedVideoEncoder {
        codec: "mpeg4".into(),
        extra_args: Vec::new(),
        supports_h264_metadata_bsf: false,
    });
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, winner.clone());
    winner
}

/// Builds the FFmpeg input arguments for an overlay video/image path, automatically prepending
/// `-c:v libvpx-vp9` before `-i` when `path` is a VP9 Alpha `.webm` and `ffmpeg` supports `libvpx-vp9` (`GFX-02`).
pub fn build_overlay_ffmpeg_input_args(
    ffmpeg: &Path,
    overlay_path: &Path,
    probed: Option<&ProbedAsset>,
    is_still_image: bool,
) -> Vec<String> {
    let mut args = Vec::new();
    if is_still_image {
        args.extend(["-loop".into(), "1".into()]);
    } else if requires_libvpx_vp9_alpha_decoder(overlay_path, probed)
        && ffmpeg_supports_decoder(ffmpeg, "libvpx-vp9")
    {
        args.extend(["-c:v".into(), "libvpx-vp9".into()]);
    }
    args.push("-i".into());
    args.push(overlay_path.to_string_lossy().into_owned());
    args
}

fn default_caption_options_for_doc(doc: &Document) -> ExportCaptionOptions {
    if !doc.captions.enabled {
        return ExportCaptionOptions::default();
    }
    let has_cues = captions::cues(doc).into_iter().any(|c| !c.removed);
    ExportCaptionOptions {
        burn: has_cues.then(|| doc.captions.language.clone()),
        embedded: Vec::new(),
        sidecars: BTreeMap::new(),
    }
}

fn is_valid_bcp47_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !(2..=8).contains(&first.len()) || !first.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|sub| (1..=8).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn parse_ass_timestamp_sec(ts: &str) -> Option<f64> {
    let mut parts = ts.trim().split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !h.is_finite() || !m.is_finite() || !s.is_finite() {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + s)
}

fn format_ass_timestamp_sec(sec: f64) -> String {
    let total_cs = (sec.max(0.0) * 100.0).round() as u64;
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

fn offset_ass_dialogue_timestamps(ass: &str, offset_sec: f64) -> String {
    if offset_sec.abs() <= 0.0005 {
        return ass.to_owned();
    }
    let mut out = String::with_capacity(ass.len() + 128);
    for line in ass.lines() {
        if line.starts_with("Dialogue:") {
            let parts: Vec<&str> = line.splitn(4, ',').collect();
            if parts.len() == 4
                && let (Some(s0), Some(e0)) = (
                    parse_ass_timestamp_sec(parts[1]),
                    parse_ass_timestamp_sec(parts[2]),
                )
            {
                let _ = writeln!(
                    out,
                    "{},{},{},{}",
                    parts[0],
                    format_ass_timestamp_sec(s0 + offset_sec),
                    format_ass_timestamp_sec(e0 + offset_sec),
                    parts[3]
                );
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn collect_subtitle_rows_for_lang(
    doc: &Document,
    lang: &str,
    offset_sec: f64,
) -> Result<Vec<SubtitleRow>, ExportError> {
    if !is_valid_bcp47_tag(lang) {
        return Err(ExportError::InvalidEdit);
    }
    let is_primary = lang == doc.captions.language;
    let translations = doc.captions.translations.get(lang);
    if !is_primary && translations.is_none() {
        return Err(ExportError::InvalidEdit);
    }
    let rows: Vec<SubtitleRow> = captions::cues(doc)
        .into_iter()
        .filter(|c| !c.removed)
        .filter_map(|cue| {
            let text = if is_primary {
                cue.lines.join("\n")
            } else {
                translations?.get(&cue.id)?.text.clone()
            };
            (!text.trim().is_empty()).then_some(SubtitleRow {
                id: cue.id,
                text,
                start: (cue.edit_start + offset_sec).max(0.0),
                end: (cue.edit_end + offset_sec).max(0.0),
            })
        })
        .collect();
    Ok(subtitle_rows(rows, false))
}

fn render_subtitle_text_for_lang(
    doc: &Document,
    lang: &str,
    format: &str,
    offset_sec: f64,
) -> Result<(String, bool), ExportError> {
    let normalized = collect_subtitle_rows_for_lang(doc, lang, offset_sec)?;
    let has_cues = !normalized.is_empty();
    let rendered = render_subtitle_rows(
        normalized,
        format == "vtt",
        lang,
        doc.captions.style.position == "top",
    );
    Ok((rendered, has_cues))
}

fn iso639_code(lang: &str) -> &'static str {
    match lang.split('-').next().unwrap_or("en") {
        "en" => "eng",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        "pt" => "por",
        "it" => "ita",
        "ja" => "jpn",
        "ko" => "kor",
        "zh" => "zho",
        "ar" => "ara",
        "hi" => "hin",
        "ru" => "rus",
        "nl" => "nld",
        "tr" => "tur",
        "pl" => "pol",
        _ => "und",
    }
}

fn probe_source_audio_stems(ffprobe: &Path, source: &Source) -> (Option<u32>, Option<u32>) {
    if !source.has_audio || source.local_path().is_none() {
        return (None, None);
    }
    let Ok(out) = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-select_streams",
            "a",
            "-show_entries",
            "stream_tags=title,handler_name",
            "-of",
            "json",
            "-i",
        ])
        .arg(&source.path)
        .stdin(Stdio::null())
        .output()
    else {
        return (Some(0), None);
    };
    if !out.status.success() {
        return (Some(0), None);
    }
    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return (Some(0), None);
    };
    let Some(streams) = val["streams"].as_array() else {
        return (Some(0), None);
    };
    if streams.is_empty() {
        return (None, None);
    }
    let labels: Vec<String> = streams
        .iter()
        .map(|s| {
            s["tags"]["title"]
                .as_str()
                .or_else(|| s["tags"]["handler_name"].as_str())
                .unwrap_or("")
                .to_owned()
        })
        .collect();
    let sel = movie_audio_stems(labels);
    (sel.primary, sel.system)
}

fn stage_overlay_input(
    overlay_path: &Path,
    stage_dir: &Path,
    index: usize,
    canvas_w: u32,
    canvas_h: u32,
) -> Result<(PathBuf, bool), ExportError> {
    let ext = overlay_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => {
            let max_dim = canvas_w.max(canvas_h).clamp(64, 2048);
            let frame = render_svg_file_rgba(overlay_path, Some(max_dim), Some(max_dim))
                .map_err(|_| ExportError::MediaUnavailable)?;
            let staged = stage_dir.join(format!("overlay-{index}.pam"));
            write_rgba_pam(&staged, frame.width, frame.height, &frame.straight_rgba)
                .map_err(|_| ExportError::WriteFailed)?;
            Ok((staged, true))
        }
        "png" | "jpg" | "jpeg" | "webp" => {
            let dyn_img = image::open(overlay_path).map_err(|_| ExportError::MediaUnavailable)?;
            let rgba = dyn_img.to_rgba8();
            let staged = stage_dir.join(format!("overlay-{index}.pam"));
            write_rgba_pam(&staged, rgba.width(), rgba.height(), rgba.as_raw())
                .map_err(|_| ExportError::WriteFailed)?;
            Ok((staged, true))
        }
        "pam" => Ok((overlay_path.to_path_buf(), true)),
        _ => Ok((overlay_path.to_path_buf(), false)),
    }
}

struct StagedTimedTextOverlay {
    input_path: PathBuf,
    is_ffconcat: bool,
    start_sec: f64,
    end_sec: f64,
    behind_subject: bool,
}

#[allow(clippy::too_many_arguments)]
fn stage_timed_texts_post_xfade(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    doc: &Document,
    canvas_w: u32,
    canvas_h: u32,
    fps: f64,
    rate_str: &str,
    start_slate_sec: f64,
    exported_duration_sec: f64,
    stage_dir: &Path,
    cancel_flag: &AtomicBool,
) -> Result<Vec<StagedTimedTextOverlay>, ExportError> {
    let mut staged = Vec::new();
    let ticks = FLICKS_PER_SECOND as f64;

    for (t_idx, text) in doc.project.timed_texts.iter().enumerate() {
        if text.text.trim().is_empty() || text.opacity <= 1e-4 {
            continue;
        }
        let windows = text.resolved_edited_windows_flicks(&doc.project, &doc.cuts, &doc.words);
        for (w_idx, (s_flk, e_flk)) in windows.into_iter().enumerate() {
            if cancel_flag.load(Ordering::Relaxed) {
                return Err(ExportError::WriteFailed);
            }
            let start_sec = (start_slate_sec + (s_flk as f64 / ticks)).max(0.0);
            let end_sec = (start_slate_sec + (e_flk as f64 / ticks)).min(exported_duration_sec);
            let dur_sec = end_sec - start_sec;
            if dur_sec <= 0.02 {
                continue;
            }
            let has_anim = text.entrance_preset.is_some()
                || text.exit_preset.is_some()
                || text.loop_preset.is_some();
            if !has_anim {
                let frame = render_timed_text_frame_rgba(
                    font_system,
                    swash_cache,
                    text,
                    canvas_w,
                    canvas_h,
                    dur_sec * 500.0,
                    dur_sec * 1000.0,
                )
                .map_err(|_| ExportError::WriteFailed)?;
                let pam_path = stage_dir.join(format!("text-static-{t_idx}-{w_idx}.pam"));
                write_rgba_pam(&pam_path, canvas_w, canvas_h, &frame.straight_rgba)
                    .map_err(|_| ExportError::WriteFailed)?;
                staged.push(StagedTimedTextOverlay {
                    input_path: pam_path,
                    is_ffconcat: false,
                    start_sec,
                    end_sec,
                    behind_subject: text.behind_subject,
                });
            } else {
                let count = ((dur_sec * fps - 1e-8).ceil() as isize).max(1) as usize;
                let total_ms = dur_sec * 1000.0;
                let stem = format!("text-anim-{t_idx}-{w_idx}");
                let mut pictures: Vec<(usize, String)> = Vec::new();
                let mut last_rgba: Option<Vec<u8>> = None;

                for f in 0..count {
                    if cancel_flag.load(Ordering::Relaxed) {
                        return Err(ExportError::WriteFailed);
                    }
                    let elapsed_ms = ((f as f64 + 0.5) / fps * 1000.0).clamp(0.0, total_ms);
                    let rendered = render_timed_text_frame_rgba(
                        font_system,
                        swash_cache,
                        text,
                        canvas_w,
                        canvas_h,
                        elapsed_ms,
                        total_ms,
                    )
                    .map_err(|_| ExportError::WriteFailed)?;
                    if last_rgba.as_ref() != Some(&rendered.straight_rgba) {
                        let name = format!("{stem}-{f}.pam");
                        write_rgba_pam(
                            &stage_dir.join(&name),
                            canvas_w,
                            canvas_h,
                            &rendered.straight_rgba,
                        )
                        .map_err(|_| ExportError::WriteFailed)?;
                        pictures.push((f, name));
                        last_rgba = Some(rendered.straight_rgba);
                    }
                }
                if pictures.is_empty() {
                    continue;
                }
                let mut script = String::from("ffconcat version 1.0\n");
                for (p_idx, (frame_no, name)) in pictures.iter().enumerate() {
                    let _ = writeln!(script, "file '{name}'\noption framerate {rate_str}");
                    let next_f = if p_idx + 1 < pictures.len() {
                        pictures[p_idx + 1].0
                    } else {
                        count
                    };
                    if next_f > *frame_no {
                        let d = ((next_f - *frame_no) as f64) / fps;
                        let _ = writeln!(script, "duration {d:.9}");
                    }
                }
                if let Some((_, last_name)) = pictures.last() {
                    let _ = writeln!(script, "file '{last_name}'\noption framerate {rate_str}");
                }
                let ff_path = stage_dir.join(format!("{stem}.ffconcat"));
                fs::write(&ff_path, script.as_bytes()).map_err(|_| ExportError::WriteFailed)?;
                staged.push(StagedTimedTextOverlay {
                    input_path: ff_path,
                    is_ffconcat: true,
                    start_sec,
                    end_sec,
                    behind_subject: text.behind_subject,
                });
            }
        }
    }
    Ok(staged)
}

fn apply_v1_clip_transform_filter(
    filter_parts: &mut Vec<String>,
    pic_lbl: &str,
    tag: &str,
    ct: &crate::model::transform::V1ClipTransform,
    seg_dur_sec: f64,
    canvas: (u32, u32),
    fps_expr: &str,
) -> String {
    let (out_w, out_h) = canvas;
    let sw = (((f64::from(out_w) * ct.scale).round() as u32) / 2 * 2).max(2);
    let sh = (((f64::from(out_h) * ct.scale).round() as u32) / 2 * 2).max(2);
    let dx = (ct.x * f64::from(out_w)).round() as i64;
    let dy = (ct.y * f64::from(out_h)).round() as i64;
    let fg_lbl = format!("v1xfg{tag}");
    let bg_lbl = format!("v1xbg{tag}");
    let out_lbl = format!("v1xout{tag}");
    let mut fg_chain = format!("[{pic_lbl}]format=rgba,scale={sw}:{sh}:flags=lanczos");
    if ct.rotation_degrees.abs() > 1e-3 {
        let rad = ct.rotation_degrees.to_radians();
        let _ = write!(
            fg_chain,
            ",rotate={rad:.6}:ow='rotw({rad:.6})':oh='roth({rad:.6})':c=0x00000000:bilinear=1"
        );
    }
    if ct.opacity < 0.9995 {
        let _ = write!(
            fg_chain,
            ",colorchannelmixer=aa={:.5}",
            ct.opacity.clamp(0.0, 1.0)
        );
    }
    let _ = write!(fg_chain, "[{fg_lbl}]");
    filter_parts.push(fg_chain);
    filter_parts.push(format!(
        "color=c=0x141416:s={out_w}x{out_h}:r={fps_expr}:d={:.6},format=yuv420p[{bg_lbl}]",
        seg_dur_sec + 0.5
    ));
    filter_parts.push(format!(
        "[{bg_lbl}][{fg_lbl}]overlay=x='(W-w)/2+({dx})':y='(H-h)/2+({dy})':shortest=1:eof_action=pass:format=auto:alpha=straight,trim=duration={seg_dur_sec:.6},setpts=PTS-STARTPTS,format=yuv420p[{out_lbl}]"
    ));
    out_lbl
}

fn build_freeze_scale_pad_chain(
    source: &Source,
    out_w: u32,
    out_h: u32,
    reframe: Option<&crate::media::face_onnx::SourceReframeTrack>,
    at_ms: f64,
) -> String {
    let disp_w = if source.display_width > 0 {
        source.display_width
    } else {
        source.width
    };
    let disp_h = if source.display_height > 0 {
        source.display_height
    } else {
        source.height
    };
    let src_size = MovieSize {
        width: f64::from(disp_w.max(1)),
        height: f64::from(disp_h.max(1)),
    };
    let canvas_size = MovieSize {
        width: f64::from(out_w),
        height: f64::from(out_h),
    };
    let mut framing = source.framing.clone();
    let base_p = place_movie_source(src_size, canvas_size, framing.clone());
    if framing.mode == FramingMode::Fill
        && let Some(track) = reframe.filter(|t| t.enabled && !t.keyframes.is_empty())
    {
        let (fx, fy) = track.focus_at_ms(at_ms);
        if track.backdrop_mode == crate::media::face_onnx::ReframeBackdropMode::AmbientBlur {
            let (eff_w, eff_h) = source.effective_display_size();
            return crate::export::movie::geometry::build_ambient_blur_single_frame_vf(
                base_p.rotation_override,
                eff_w,
                eff_h,
                out_w,
                out_h,
                track.framing_height_ratio.unwrap_or(0.62),
                fx,
                true,
            );
        }
        framing.offset_x =
            crate::media::face_onnx::focus_to_fill_offset(fx, base_p.scaled_width, out_w);
        framing.offset_y =
            crate::media::face_onnx::focus_to_fill_offset(fy, base_p.scaled_height, out_h);
    }
    let p = place_movie_source(src_size, canvas_size, framing);
    let mut ops = Vec::new();
    match p.rotation_override {
        90 => ops.push("transpose=1".to_owned()),
        180 => ops.push("hflip,vflip".to_owned()),
        270 => ops.push("transpose=2".to_owned()),
        _ => {}
    }
    ops.push(format!(
        "scale={}:{}:flags=lanczos,setsar=1",
        p.scaled_width, p.scaled_height
    ));
    match source.framing.mode {
        FramingMode::Fill => ops.push(format!(
            "crop={}:{}:{}:{}",
            p.canvas_width, p.canvas_height, p.crop_x, p.crop_y
        )),
        FramingMode::Fit => ops.push(format!(
            "pad={}:{}:{}:{}:color=0x15171C",
            p.canvas_width, p.canvas_height, p.pad_x, p.pad_y
        )),
    }
    ops.push(
        "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv".to_owned(),
    );
    ops.join(",")
}

fn write_atomic_json(dest: &Path, val: &Value) {
    let Some(parent) = dest.parent() else {
        return;
    };
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        dest.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("progress"),
        Uuid::now_v7()
    ));
    if let Ok(bytes) = serde_json::to_vec(val)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, dest);
    }
}

fn run_ffmpeg_with_progress_and_cancel(
    ffmpeg: &Path,
    stage_dir: &Path,
    args: &[String],
    total_duration_sec: f64,
    cancel_flag: &AtomicBool,
    cancel_file: Option<&Path>,
    progress_file: Option<(&Path, Uuid)>,
) -> Result<ExportRunOutcome, (ExportError, String)> {
    if cancel_flag.load(Ordering::Relaxed) || cancel_file.is_some_and(Path::is_file) {
        return Ok(ExportRunOutcome::Cancelled);
    }

    let mut cmd = Command::new(ffmpeg);
    cmd.current_dir(stage_dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let isolated = crate::lifecycle::isolate_process_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        (
            ExportError::WriteFailed,
            format!("Failed starting ffmpeg: {e}"),
        )
    })?;
    let _tracked = crate::lifecycle::track_child(child.id(), "ffmpeg_export", isolated);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let progress_path_opt = progress_file.map(|(p, id)| (p.to_path_buf(), id));
    let total_us = total_duration_sec.max(0.05) * 1_000_000.0;
    let out_reader = std::thread::spawn(move || {
        let Some(out) = stdout else {
            return;
        };
        let reader = BufReader::new(out);
        let mut last_written = Instant::now() - Duration::from_secs(1);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(us_str) = line
                .strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="))
                && let Ok(us) = us_str.trim().parse::<i64>()
                && us >= 0
                && let Some((ref p_path, job_id)) = progress_path_opt
                && last_written.elapsed() >= Duration::from_millis(80)
            {
                let pct = ((us as f64 / total_us) * 100.0).clamp(0.0, 99.5);
                write_atomic_json(
                    p_path,
                    &json!({
                        "jobId": job_id,
                        "state": "running",
                        "percent": (pct * 10.0).round() / 10.0,
                    }),
                );
                last_written = Instant::now();
            }
        }
    });

    let err_reader = std::thread::spawn(move || -> String {
        let Some(mut err) = stderr else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = (&mut err).take(64 * 1024).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    loop {
        if cancel_flag.load(Ordering::Relaxed) || cancel_file.is_some_and(Path::is_file) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            return Ok(ExportRunOutcome::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = out_reader.join();
                let stderr_log = err_reader.join().unwrap_or_default();
                if status.success() {
                    return Ok(ExportRunOutcome::Completed {
                        output_path: PathBuf::new(),
                        encoder: String::new(),
                        depth_hero_spans: 0,
                        warnings: Vec::new(),
                    });
                }
                let (mapped_err, summary) =
                    classify_ffmpeg_export_failure(status.code(), &stderr_log);
                return Err((mapped_err, summary));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(35)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err((ExportError::WriteFailed, e.to_string()));
            }
        }
    }
}

/// Executes a complete movie or sample export synchronously in pure Rust + `ffmpeg`.
pub fn run_movie_export(
    doc: &Document,
    revision: u64,
    tools: &MediaTools,
    request: &MovieExportRequest,
    cancel_flag: &AtomicBool,
    cancel_file: Option<&Path>,
    progress_file: Option<(&Path, Uuid)>,
) -> Result<ExportRunOutcome, (ExportError, String)> {
    let sources = doc.project.sources();
    if sources
        .iter()
        .any(|s| !doc.cuts.excluded_sources().contains(&s.id) && s.local_path().is_none())
    {
        return Err((
            ExportError::MediaUnavailable,
            "Relink the source media on this machine before exporting.".into(),
        ));
    }
    if sources.is_empty() {
        return Err((
            ExportError::EmptyProject,
            ExportError::EmptyProject.to_string(),
        ));
    }
    let sandbox = SandboxPolicy::from_env_or_os(false);
    let is_sample = request.sample_start_ms.is_some() && request.sample_end_ms.is_some();

    // Build FrozenMovie & MovieRenderPlan
    let facts = FrozenMovie::new(doc, revision);
    let mut render_plan = MovieRenderPlan {
        facts: Some(facts),
        overlays: doc.project.media_overlays.clone(),
        grades: doc.project.color_grades.clone(),
        zooms: doc.project.zoom_sections.clone(),
        transitions: doc.project.transitions.clone(),
        audio_mix: doc.project.audio_mix.clone(),
        voice: doc.project.voice_polish.clone(),
        music: doc.project.music_track.clone(),
        has_active_a2_audio: doc.project.audio_clips.iter().any(|c| !c.muted),
        speech_spans: compute_edited_speech_spans(doc),
        masks: doc.project.redaction_masks.clone(),
        telemetry: HashMap::new(),
        cursor: doc.project.cursor_style.clone(),
        speed_segments: doc.project.speed_segments.clone(),
        clip_transforms: doc.project.clip_transforms.clone(),
        reframe_tracks: doc.project.reframe_tracks.clone(),
        clip_vfx_stacks: doc.project.clip_vfx_stacks.clone(),
        graphic_assets: doc.project.graphic_assets.clone(),
    };

    // Pre-flight `GraphicAsset` artifact binding (`GFX-05`): if any `MediaOverlay` links to a
    // `GraphicAsset`, prefer `final_artifact` on full-res exports (or `draft_artifact` on `540p`/`720p` proxies)
    // and resolve package-relative `rec.rel_path` (`graphics/<id>/renders/...`) against candidate `.ugli`
    // package roots before falling back to `GraphicRenderCache` by `blake3` `cache_key`.
    {
        let default_gfx_cache = crate::settings::paths::OsPaths::resolve()
            .map(|p| crate::graphics::GraphicRenderCache::new(&p.cache_dir));
        let candidate_pkg_roots = candidate_package_roots_for_graphic_resolution(doc);
        let is_proxy_req = request.resolution.as_deref().is_some_and(|r| {
            matches!(
                r,
                "vertical540" | "vertical720" | "horizontal540" | "horizontal720" | "540p" | "720p"
            )
        });
        for ovl in &mut render_plan.overlays {
            let Some(ref gid) = ovl.graphic_asset_id else {
                continue;
            };
            let Some(g_asset) = render_plan.graphic_assets.iter().find(|g| &g.id == gid) else {
                continue;
            };
            let chosen_rec = if is_proxy_req {
                g_asset
                    .draft_artifact
                    .as_ref()
                    .or(g_asset.final_artifact.as_ref())
            } else {
                g_asset
                    .final_artifact
                    .as_ref()
                    .or(g_asset.draft_artifact.as_ref())
            };
            let path_missing =
                ovl.asset_path.trim().is_empty() || !Path::new(&ovl.asset_path).is_file();
            let wants_final_upgrade = !is_proxy_req
                && g_asset.final_artifact.is_some()
                && ovl.asset_path.contains("draft_");
            if (path_missing || wants_final_upgrade)
                && let Some(rec) = chosen_rec
            {
                if let Some(pkg_resolved) = candidate_pkg_roots
                    .iter()
                    .map(|root| root.join(&rec.rel_path))
                    .find(|p| p.is_file())
                {
                    ovl.asset_path = pkg_resolved.to_string_lossy().into_owned();
                } else if Path::new(&rec.rel_path).is_file() {
                    ovl.asset_path = rec.rel_path.clone();
                } else if let Some(hit) = default_gfx_cache
                    .as_ref()
                    .and_then(|c| c.lookup(&rec.cache_key))
                {
                    ovl.asset_path = hit.output_path.to_string_lossy().into_owned();
                }
            }
        }
    }

    let is_webm = match request
        .format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(f) if f.eq_ignore_ascii_case("webm") => true,
        Some(f) if f.eq_ignore_ascii_case("mp4") => false,
        Some(other) => {
            return Err((
                ExportError::InvalidEdit,
                format!("Unsupported export format `{other}`."),
            ));
        }
        None => request
            .path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("webm")),
    };
    if is_webm && !ffmpeg_supports_encoder(&tools.ffmpeg, "libvpx-vp9") {
        return Err((
            ExportError::WriteFailed,
            "FFmpeg binary lacks `libvpx-vp9` encoder required for WebM proxy output.".into(),
        ));
    }

    let summary = render_plan
        .delivery_summary()
        .map_err(|e| (e.clone(), e.to_string()))?;
    let source_paths: Vec<PathBuf> = sources.iter().map(|s| s.path.clone()).collect();
    if is_sample {
        for src in sources {
            if !doc.cuts.excluded_sources().contains(&src.id) {
                let checked = sandbox
                    .validate_read_path(&src.path.to_string_lossy())
                    .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
                if !checked.is_file() {
                    return Err((
                        ExportError::MediaUnavailable,
                        ExportError::MediaUnavailable.to_string(),
                    ));
                }
            }
        }
    } else {
        render_plan
            .verify_frozen_sources()
            .map_err(|e| (e.clone(), e.to_string()))?;
    }
    if !is_sample {
        if is_webm {
            let mut check_dest = request.path.clone();
            if check_dest
                .extension()
                .and_then(|e| e.to_str())
                .is_none_or(|e| !e.eq_ignore_ascii_case("webm"))
            {
                check_dest.set_extension("webm");
            }
            if !request.replace_existing {
                sandbox
                    .validate_deliverable_export_path(
                        &check_dest.to_string_lossy(),
                        true,
                        &source_paths,
                    )
                    .map_err(|e| match e {
                        crate::tools::security::SecurityError::OverwriteForbidden(_) => {
                            (ExportError::AlreadyExists, e.to_string())
                        }
                        _ => (ExportError::UnsafeDestination, e.to_string()),
                    })?;
            } else if source_paths.iter().any(|p| p == &check_dest) {
                return Err((
                    ExportError::UnsafeDestination,
                    ExportError::UnsafeDestination.to_string(),
                ));
            }
        } else {
            render_plan
                .check_movie_destination(&request.path.to_string_lossy(), request.replace_existing)
                .map_err(|e| (e.clone(), e.to_string()))?;
        }
    }

    let all_kept: Vec<KeptRecord> = if !doc.cuts.kept_splits().is_empty()
        && (!doc.project.transitions.is_empty()
            || !doc.project.clip_transforms.is_empty()
            || !doc.project.clip_vfx_stacks.is_empty())
    {
        playable_segments_for_project(&doc.project, &doc.cuts)
            .map_err(|_| {
                (
                    ExportError::InvalidEdit,
                    "Invalid playable timeline.".into(),
                )
            })?
            .into_iter()
            .map(|seg| KeptRecord {
                instance_id: seg.range.instance_id,
                source_id: seg.range.source_id.as_uuid().to_string(),
                start_flicks: seg.range.range.start().0,
                end_flicks: seg.range.range.end().0,
            })
            .filter(|k| k.end_flicks > k.start_flicks)
            .collect()
    } else {
        kept_ranges_for_project(&doc.project, &doc.cuts)
            .map_err(|_| (ExportError::InvalidEdit, "Invalid kept timeline.".into()))?
            .into_iter()
            .map(|k| KeptRecord {
                instance_id: k.instance_id,
                source_id: k.source_id.as_uuid().to_string(),
                start_flicks: k.range.start().0,
                end_flicks: k.range.end().0,
            })
            .filter(|k| k.end_flicks > k.start_flicks)
            .collect()
    };
    if all_kept.is_empty() {
        return Err((
            ExportError::NoKeptFootage,
            ExportError::NoKeptFootage.to_string(),
        ));
    }

    // Determine output canvas dimensions & frame rate
    let first_size = sources.first().map(|s| MovieSize {
        width: f64::from(if s.display_width > 0 {
            s.display_width
        } else {
            s.width
        }),
        height: f64::from(if s.display_height > 0 {
            s.display_height
        } else {
            s.height
        }),
    });
    let included_first = sources
        .iter()
        .find(|s| !doc.cuts.excluded_sources().contains(&s.id))
        .map(|s| MovieSize {
            width: f64::from(if s.display_width > 0 {
                s.display_width
            } else {
                s.width
            }),
            height: f64::from(if s.display_height > 0 {
                s.display_height
            } else {
                s.height
            }),
        });
    let default_vertical = doc.project.is_portrait_9x16();
    let resolution = ExportResolutionOption::parse(request.resolution.as_deref(), default_vertical)
        .map_err(|e| (e.clone(), e.to_string()))?;
    let effective_canvas_enum = match resolution {
        ExportResolutionOption::Vertical540
        | ExportResolutionOption::Vertical720
        | ExportResolutionOption::Vertical1080 => ProjectCanvas::Vertical9x16,
        ExportResolutionOption::Horizontal540 | ExportResolutionOption::Horizontal720 => {
            ProjectCanvas::Landscape16x9
        }
        ExportResolutionOption::Standard => doc.project.canvas,
    };
    let canvas_size = match resolution {
        ExportResolutionOption::Vertical540 => MovieSize {
            width: 540.0,
            height: 960.0,
        },
        ExportResolutionOption::Horizontal540 => MovieSize {
            width: 960.0,
            height: 540.0,
        },
        ExportResolutionOption::Horizontal720 => MovieSize {
            width: 1280.0,
            height: 720.0,
        },
        _ => movie_canvas_size(
            effective_canvas_enum,
            first_size,
            included_first,
            resolution == ExportResolutionOption::Vertical720,
        ),
    };
    let out_w = (canvas_size.width.round() as u32).max(2);
    let out_h = (canvas_size.height.round() as u32).max(2);
    let is_vertical = out_h > out_w;
    let explicit_fps = request
        .resolution
        .as_deref()
        .and_then(|s| s.split_once('@'))
        .and_then(|(_, f)| f.parse::<u32>().ok())
        .filter(|f| (24..=120).contains(f));
    let out_rate: MovieRate = match explicit_fps {
        Some(fps_override) => MovieRate {
            numerator: fps_override,
            denominator: 1,
        },
        None => movie_output_rate(
            is_vertical,
            summary.sequence_fps_numerator,
            summary.sequence_fps_denominator,
        ),
    };
    let target_fps = f64::from(out_rate.numerator) / f64::from(out_rate.denominator.max(1));
    let fps_expr = format!("{}/{}", out_rate.numerator, out_rate.denominator.max(1));

    let sample_window_sec = match (request.sample_start_ms, request.sample_end_ms) {
        (Some(s), Some(e)) => {
            if !s.is_finite() || !e.is_finite() || s < 0.0 || e <= s {
                return Err((ExportError::InvalidEdit, "Invalid sample window.".into()));
            }
            Some((s / 1000.0, e / 1000.0))
        }
        _ => None,
    };

    // Create private `.ugli-export-<uuid>` staging directory inside the output parent directory
    let dest_parent = request.path.parent().ok_or_else(|| {
        (
            ExportError::UnsafeDestination,
            "Invalid destination parent.".into(),
        )
    })?;
    fs::create_dir_all(dest_parent).map_err(|e| {
        (
            ExportError::WriteFailed,
            format!("Cannot create export folder: {e}"),
        )
    })?;
    let stage_dir = dest_parent.join(format!(".ugli-export-{}", Uuid::now_v7()));
    crate::lifecycle::create_job_dir(&stage_dir).map_err(|e| {
        (
            ExportError::WriteFailed,
            format!("Cannot create staging dir: {e}"),
        )
    })?;
    let _cleanup = StageCleanupGuard(stage_dir.clone());

    let mut font_system = build_isolated_font_system(None, &[]).map_err(|e| {
        (
            ExportError::WriteFailed,
            format!("Typography init failed: {e}"),
        )
    })?;
    let mut swash_cache = SwashCache::new();

    // Stage `.cube` 3D LUT files (`grade{i}.cube`) if any ColorGrade uses a LUT
    for lut in render_plan.movie_luts() {
        let safe_lut = sandbox
            .validate_read_path(&lut.source_path)
            .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
        super::movie::picture::check_movie_lut(safe_lut.to_string_lossy().into_owned())
            .map_err(|e| (e.clone(), e.to_string()))?;
        fs::copy(&safe_lut, stage_dir.join(&lut.staging_name))
            .map_err(|e| (ExportError::WriteFailed, format!("Failed staging LUT: {e}")))?;
    }

    // Build ordered unique primary video inputs `0..N` and splice any `Inline` FreezeFrameHolds
    let source_by_id: HashMap<String, &Source> = sources
        .iter()
        .map(|s| (s.id.as_uuid().to_string(), s))
        .collect();
    let mut input_index: HashMap<String, usize> = HashMap::new();
    let mut ordered_inputs: Vec<&Source> = Vec::new();
    for seg in &all_kept {
        if !input_index.contains_key(&seg.source_id)
            && let Some(&src) = source_by_id.get(&seg.source_id)
        {
            input_index.insert(seg.source_id.clone(), ordered_inputs.len());
            ordered_inputs.push(src);
        }
    }
    for hold in &doc.project.freeze_frames {
        if !input_index.contains_key(&hold.source_id)
            && let Some(&src) = source_by_id.get(&hold.source_id)
        {
            input_index.insert(hold.source_id.clone(), ordered_inputs.len());
            ordered_inputs.push(src);
        }
    }

    #[derive(Clone)]
    enum TimelineSegment {
        Video(KeptRecord),
        InlineFreeze {
            source_id: String,
            instance_id: Option<String>,
            at_ms: i64,
            duration_ms: u32,
        },
    }
    let inline_freezes: Vec<_> = doc
        .project
        .freeze_frames
        .iter()
        .filter(|f| f.position == FreezeFramePosition::Inline)
        .collect();
    let mut timeline_segments: Vec<TimelineSegment> = Vec::new();
    let mut orig_kept_last_expanded_idx: Vec<usize> = Vec::with_capacity(all_kept.len());
    for seg in &all_kept {
        if !input_index.contains_key(&seg.source_id) || !source_by_id.contains_key(&seg.source_id) {
            orig_kept_last_expanded_idx.push(timeline_segments.len().saturating_sub(1));
            continue;
        }
        let mut cursor = seg.start_flicks;
        let mut matching: Vec<_> = inline_freezes
            .iter()
            .filter(|f| {
                if f.source_id != seg.source_id {
                    return false;
                }
                let at_flk =
                    ((f.at_ms as f64) * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
                at_flk >= seg.start_flicks && at_flk <= seg.end_flicks
            })
            .collect();
        matching.sort_by_key(|f| f.at_ms);
        for hold in matching {
            let at_flk = ((hold.at_ms as f64) * (FLICKS_PER_SECOND as f64) / 1000.0)
                .round()
                .clamp(cursor as f64, seg.end_flicks as f64) as i64;
            if at_flk > cursor {
                timeline_segments.push(TimelineSegment::Video(KeptRecord {
                    instance_id: seg.instance_id.clone(),
                    source_id: seg.source_id.clone(),
                    start_flicks: cursor,
                    end_flicks: at_flk,
                }));
                cursor = at_flk;
            }
            timeline_segments.push(TimelineSegment::InlineFreeze {
                source_id: hold.source_id.clone(),
                instance_id: seg.instance_id.clone(),
                at_ms: hold.at_ms,
                duration_ms: hold.duration_ms,
            });
        }
        if seg.end_flicks > cursor {
            timeline_segments.push(TimelineSegment::Video(KeptRecord {
                instance_id: seg.instance_id.clone(),
                source_id: seg.source_id.clone(),
                start_flicks: cursor,
                end_flicks: seg.end_flicks,
            }));
        }
        orig_kept_last_expanded_idx.push(timeline_segments.len().saturating_sub(1));
    }

    let start_slates: Vec<_> = doc
        .project
        .slate_clips
        .iter()
        .filter(|s| s.position == SlatePosition::Start)
        .collect();
    let end_freezes: Vec<_> = doc
        .project
        .freeze_frames
        .iter()
        .filter(|f| {
            f.position == FreezeFramePosition::End
                && input_index.contains_key(&f.source_id)
                && source_by_id.contains_key(&f.source_id)
        })
        .collect();
    let end_slates: Vec<_> = doc
        .project
        .slate_clips
        .iter()
        .filter(|s| s.position == SlatePosition::End)
        .collect();

    // Pre-calculate exact item durations, instance metadata, remapped transition seams, and `video_body_start_sec`
    // so captions (`.srt`/`.vtt`, `mov_text`, `captions.ass`), video `xfade`, and `timeline_audio` share one clock.
    let mut pre_item_durations_sec: Vec<f64> = Vec::new();
    let mut pre_item_instances: Vec<Option<String>> = Vec::new();
    let mut pre_item_is_video: Vec<bool> = Vec::new();
    for slate in &start_slates {
        pre_item_durations_sec.push((f64::from(slate.duration_ms) / 1000.0).max(0.3));
        pre_item_instances.push(None);
        pre_item_is_video.push(false);
    }
    for t_seg in &timeline_segments {
        match t_seg {
            TimelineSegment::Video(seg) => {
                let dur = (speed_adjusted_duration_ms(
                    &seg.source_id,
                    seg.start_flicks,
                    seg.end_flicks,
                    &render_plan.speed_segments,
                ) / 1000.0)
                    .max(1.0 / target_fps);
                pre_item_durations_sec.push(dur);
                pre_item_instances.push(seg.instance_id.clone());
                pre_item_is_video.push(true);
            }
            TimelineSegment::InlineFreeze { duration_ms, .. } => {
                pre_item_durations_sec.push((f64::from(*duration_ms) / 1000.0).max(0.2));
                pre_item_instances.push(None);
                pre_item_is_video.push(false);
            }
        }
    }
    for hold in &end_freezes {
        pre_item_durations_sec.push((f64::from(hold.duration_ms) / 1000.0).max(0.2));
        pre_item_instances.push(None);
        pre_item_is_video.push(false);
    }
    for slate in &end_slates {
        pre_item_durations_sec.push((f64::from(slate.duration_ms) / 1000.0).max(0.3));
        pre_item_instances.push(None);
        pre_item_is_video.push(false);
    }

    let start_slate_count = start_slates.len();
    let mut remapped_transitions: Vec<crate::model::transition::ClipTransition> = Vec::new();
    if pre_item_durations_sec.len() > 1 {
        let max_seam = pre_item_durations_sec.len() - 1;
        for tr in &doc.project.transitions {
            let mut target_seam: Option<usize> = None;
            let raw = tr.seam_index as usize;
            if let (Some(l_inst), Some(r_inst)) = (
                tr.left_instance_id.as_deref(),
                tr.right_instance_id.as_deref(),
            ) && l_inst != r_inst
            {
                if raw < max_seam
                    && pre_item_instances[raw].as_deref() == Some(l_inst)
                    && pre_item_instances[raw + 1].as_deref() == Some(r_inst)
                {
                    target_seam = Some(raw);
                } else if let Some(found) = (0..max_seam).find(|&s| {
                    pre_item_instances[s].as_deref() == Some(l_inst)
                        && pre_item_instances[s + 1].as_deref() == Some(r_inst)
                }) {
                    target_seam = Some(found);
                }
            }
            if target_seam.is_none() {
                if raw < max_seam && pre_item_is_video[raw] && pre_item_is_video[raw + 1] {
                    target_seam = Some(raw);
                } else if raw + 1 < all_kept.len() {
                    let mapped = start_slate_count + orig_kept_last_expanded_idx[raw];
                    if mapped < max_seam
                        && pre_item_is_video[mapped]
                        && pre_item_is_video[mapped + 1]
                    {
                        target_seam = Some(mapped);
                    } else if raw < max_seam {
                        target_seam = Some(raw);
                    }
                } else if raw < max_seam {
                    target_seam = Some(raw);
                }
            }
            if let Some(eff_seam) = target_seam
                && !remapped_transitions
                    .iter()
                    .any(|e| e.seam_index as usize == eff_seam)
            {
                let mut copy = tr.clone();
                copy.seam_index = eff_seam as u32;
                remapped_transitions.push(copy);
            }
        }
        remapped_transitions.sort_by_key(|t| t.seam_index);
    }
    render_plan.transitions = remapped_transitions;

    let mut pre_active_overlaps: HashMap<usize, f64> = HashMap::new();
    if pre_item_durations_sec.len() > 1 {
        for tr in &render_plan.transitions {
            let seam = tr.seam_index as usize;
            if seam + 1 < pre_item_durations_sec.len() {
                let left_sec = pre_item_durations_sec[seam];
                let right_sec = pre_item_durations_sec[seam + 1];
                if left_sec >= 0.25 && right_sec >= 0.25 {
                    let safe_dur =
                        (f64::from(tr.duration_ms) / 1000.0).min(left_sec.min(right_sec) * 0.45);
                    if safe_dur >= 0.10 {
                        pre_active_overlaps.insert(seam, safe_dur);
                    }
                }
            }
        }
    }
    let video_body_start_sec: f64 = if start_slate_count == 0 {
        0.0
    } else {
        let slate_sum: f64 = pre_item_durations_sec[..start_slate_count].iter().sum();
        let slate_overlaps: f64 = (0..start_slate_count)
            .filter_map(|s| pre_active_overlaps.get(&s).copied())
            .sum();
        (slate_sum - slate_overlaps).max(0.0)
    };

    // Prepare caption sidecars, embedded SRTs, and `captions.ass` burn-in (gated on `doc.captions.enabled`
    // and shifted by `+video_body_start_sec` whenever `SlatePosition::Start` intro slates precede primary footage).
    let caption_opts = request
        .captions
        .clone()
        .unwrap_or_else(|| default_caption_options_for_doc(doc));
    let use_captions = doc.captions.enabled
        && (caption_opts.burn.is_some()
            || !caption_opts.embedded.is_empty()
            || !caption_opts.sidecars.is_empty());
    let mut sidecar_files: Vec<MovieSidecar> = Vec::new();
    let mut embedded_tracks: Vec<(PathBuf, String)> = Vec::new();
    let mut burn_ass_path: Option<PathBuf> = None;

    if use_captions {
        let mut requested_langs: BTreeSet<&str> = BTreeSet::new();
        for k in caption_opts.sidecars.keys() {
            requested_langs.insert(k.as_str());
        }
        for e in &caption_opts.embedded {
            requested_langs.insert(e.as_str());
        }
        if let Some(ref b) = caption_opts.burn {
            requested_langs.insert(b.as_str());
        }
        for lang in requested_langs {
            let known =
                lang == doc.captions.language || doc.captions.translations.contains_key(lang);
            if !known || !is_valid_bcp47_tag(lang) {
                return Err((
                    ExportError::InvalidEdit,
                    format!("Unknown or invalid caption language `{lang}`."),
                ));
            }
        }

        if !is_sample {
            let safe_proj_name = doc.project.name.replace(['/', '\\', ':'], "-");
            let first_stem = ordered_inputs
                .first()
                .copied()
                .unwrap_or(&sources[0])
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("recording");
            let sidecar_stem = format!("{safe_proj_name} - {first_stem}");

            for (lang, formats) in &caption_opts.sidecars {
                for fmt in formats {
                    if !matches!(fmt.as_str(), "srt" | "vtt") {
                        return Err((
                            ExportError::InvalidEdit,
                            "Unsupported sidecar format.".into(),
                        ));
                    }
                    let (text, _) =
                        render_subtitle_text_for_lang(doc, lang, fmt, video_body_start_sec)
                            .map_err(|e| (e.clone(), e.to_string()))?;
                    let staged_name = format!("{lang}.{fmt}");
                    fs::write(stage_dir.join(&staged_name), text.as_bytes()).map_err(|_| {
                        (ExportError::WriteFailed, "Failed writing sidecar.".into())
                    })?;
                    sidecar_files.push(MovieSidecar {
                        staged_name,
                        output_name: format!("{sidecar_stem}.{lang}.{fmt}"),
                    });
                }
            }

            let mut ordered_embedded = caption_opts.embedded.clone();
            ordered_embedded.sort_by(|a, b| {
                let a_prim = a == &doc.captions.language;
                let b_prim = b == &doc.captions.language;
                b_prim.cmp(&a_prim).then_with(|| a.cmp(b))
            });
            for (idx, lang) in ordered_embedded.iter().enumerate() {
                let (srt_text, has_cues) =
                    render_subtitle_text_for_lang(doc, lang, "srt", video_body_start_sec)
                        .map_err(|e| (e.clone(), e.to_string()))?;
                if !has_cues {
                    return Err((
                        ExportError::InvalidEdit,
                        format!("No caption cues for embedded language `{lang}`."),
                    ));
                }
                let sub_path = stage_dir.join(format!("embed-{idx}.srt"));
                fs::write(&sub_path, srt_text.as_bytes()).map_err(|_| {
                    (
                        ExportError::WriteFailed,
                        "Failed writing embedded SRT.".into(),
                    )
                })?;
                embedded_tracks.push((sub_path, lang.clone()));
            }
        }

        if let Some(ref burn_lang) = caption_opts.burn {
            let (_, has_cues) =
                render_subtitle_text_for_lang(doc, burn_lang, "srt", video_body_start_sec)
                    .map_err(|e| (e.clone(), e.to_string()))?;
            if !has_cues {
                return Err((
                    ExportError::InvalidEdit,
                    format!("No caption cues for burn-in language `{burn_lang}`."),
                ));
            }
            let raw_ass =
                render_viral_captions_ass_for_language(doc, out_w, out_h, Some(burn_lang));
            let ass_script = offset_ass_dialogue_timestamps(&raw_ass, video_body_start_sec);
            let ass_path = stage_dir.join("captions.ass");
            fs::write(&ass_path, ass_script.as_bytes()).map_err(|_| {
                (
                    ExportError::WriteFailed,
                    "Failed writing captions.ass.".into(),
                )
            })?;
            burn_ass_path = Some(ass_path);
        }
    }

    // Probe audio stems per ordered input
    let mut audio_stems: HashMap<String, (Option<u32>, Option<u32>)> = HashMap::new();
    for src in &ordered_inputs {
        audio_stems.insert(
            src.id.as_uuid().to_string(),
            probe_source_audio_stems(&tools.ffprobe, src),
        );
    }

    // Stage MediaOverlay inputs (`first_overlay..`)
    let first_overlay = ordered_inputs.len();
    let mut staged_overlays: Vec<(PathBuf, Option<ProbedAsset>, bool)> =
        Vec::with_capacity(render_plan.overlays.len());
    for (o_idx, ovl) in render_plan.overlays.iter().enumerate() {
        if ovl.asset_path.trim().is_empty() {
            let blank_ovl = stage_dir.join(format!("unrendered-overlay-{o_idx}.pam"));
            write_rgba_pam(&blank_ovl, 2, 2, &[0u8; 16]).map_err(|_| {
                (
                    ExportError::WriteFailed,
                    "Failed staging blank overlay PAM".into(),
                )
            })?;
            staged_overlays.push((blank_ovl, None, true));
            continue;
        }
        let safe_ovl = sandbox
            .validate_read_path(&ovl.asset_path)
            .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
        let (staged_path, is_still) =
            stage_overlay_input(&safe_ovl, &stage_dir, o_idx, out_w, out_h)
                .map_err(|e| (e.clone(), e.to_string()))?;
        let probed = if is_still {
            None
        } else {
            tools.probe_asset(&staged_path).ok()
        };
        staged_overlays.push((staged_path, probed, is_still));
    }

    let sub_input_offset = first_overlay + staged_overlays.len();
    let seg_matte_offset = sub_input_offset + embedded_tracks.len();
    let mut seg_matte_pams: Vec<(PathBuf, f64)> = Vec::new();
    let mut seg_matte_index_by_seg: HashMap<usize, usize> = HashMap::new();
    for (idx, t_seg) in timeline_segments.iter().enumerate() {
        let TimelineSegment::Video(seg) = t_seg else {
            continue;
        };
        let seg_src_id = Uuid::parse_str(seg.source_id.trim())
            .ok()
            .and_then(|u| crate::model::SourceId::try_from(u).ok());
        let has_behind_ovl = render_plan.overlays.iter().any(|o| {
            !o.uses_post_xfade_sequence_clock()
                && !o.asset_path.trim().is_empty()
                && o.behind_subject
                && (o.instance_id.is_none() || o.instance_id == seg.instance_id)
                && o.source_id == seg.source_id
                && o.start_flicks < seg.end_flicks
                && o.end_flicks > seg.start_flicks
        });
        let has_behind_anim = seg_src_id.is_some_and(|sid| {
            doc.project.animations.iter().any(|a| {
                a.behind_subject
                    && a.scope.source == sid
                    && a.scope.start < seg.end_flicks
                    && a.scope.end > seg.start_flicks
            })
        });
        if !has_behind_ovl && !has_behind_anim {
            continue;
        }
        let Some(&src) = source_by_id.get(&seg.source_id) else {
            continue;
        };
        let reframe_track = render_plan
            .reframe_tracks
            .iter()
            .find(|rt| rt.source_id == seg.source_id && rt.enabled);
        let mid_sec = ((seg.start_flicks + seg.end_flicks) as f64 * 0.5) / FLICKS_PER_SECOND as f64;
        let vf_chain =
            build_freeze_scale_pad_chain(src, out_w, out_h, reframe_track, mid_sec * 1000.0);
        if let Ok(rgb) = crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
            &src.path,
            mid_sec,
            out_w,
            out_h,
            Some(&vf_chain),
            &tools.ffmpeg,
        ) && let Ok(matte) = crate::media::matting_onnx::segment_person_alpha_rgb24(
            &rgb,
            out_w,
            out_h,
            None,
            None,
            &[],
        ) && matte.foreground_coverage_ratio > 0.01
        {
            let mask_pam = stage_dir.join(format!("seg-matte-{idx}.pam"));
            write_grayscale_alpha_as_rgba_pam(&matte.alpha_mask, out_w, out_h, &mask_pam)
                .map_err(|e| (ExportError::WriteFailed, e))?;
            let seg_dur =
                (((seg.end_flicks - seg.start_flicks) as f64) / FLICKS_PER_SECOND as f64).max(0.2);
            let m_in = seg_matte_offset + seg_matte_pams.len();
            seg_matte_pams.push((mask_pam, seg_dur + 1.0));
            seg_matte_index_by_seg.insert(idx, m_in);
        }
    }
    let anim_input_base = seg_matte_offset + seg_matte_pams.len();

    let mut filter_parts: Vec<String> = Vec::new();
    let mut animation_manifests: Vec<String> = Vec::new();
    let mut video_labels: Vec<String> = Vec::new();
    let mut segment_durations_sec: Vec<f64> = Vec::new();

    for (idx, t_seg) in timeline_segments.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) || cancel_file.is_some_and(Path::is_file) {
            return Ok(ExportRunOutcome::Cancelled);
        }
        match t_seg {
            TimelineSegment::Video(seg) => {
                let Some(&in_idx) = input_index.get(&seg.source_id) else {
                    continue;
                };
                let Some(&src) = source_by_id.get(&seg.source_id) else {
                    continue;
                };
                let disp_w = if src.display_width > 0 {
                    src.display_width
                } else {
                    src.width
                };
                let disp_h = if src.display_height > 0 {
                    src.display_height
                } else {
                    src.height
                };
                let track_end_sec = src.duration.0 as f64 / FLICKS_PER_SECOND as f64;
                let reframe_track = render_plan
                    .reframe_tracks
                    .iter()
                    .find(|rt| rt.source_id == seg.source_id && rt.enabled);
                filter_parts.push(movie_video_slice_with_reframe(
                    MovieSlice {
                        source: MovieSize {
                            width: f64::from(disp_w),
                            height: f64::from(disp_h),
                        },
                        canvas: MovieSize {
                            width: f64::from(out_w),
                            height: f64::from(out_h),
                        },
                        framing: src.framing.clone(),
                        hdr: src.is_hdr,
                        span: seg.clone(),
                        track_end: track_end_sec,
                        input: in_idx as u32,
                        segment: idx as u32,
                        rate: MovieRate {
                            numerator: out_rate.numerator,
                            denominator: out_rate.denominator,
                        },
                    },
                    reframe_track,
                ));
                let mut pic_lbl = format!("v{idx}");

                let grade = render_plan.grade_filters(&seg.source_id, idx as u32, true);
                let zoom = render_plan
                    .zoom_filters(seg.clone(), out_w, out_h, &fps_expr)
                    .map_err(|e| (e.clone(), e.to_string()))?;
                let look_chain: Vec<&str> = [grade.as_str(), zoom.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect();
                if !look_chain.is_empty() {
                    let next = format!("look{idx}");
                    filter_parts.push(format!(
                        "[{pic_lbl}]{},format=yuv420p[{next}]",
                        look_chain.join(",")
                    ));
                    pic_lbl = next;
                }

                // Apply freeform V1 spatial & opacity transform (`scale`, `x`, `y`, `rotationDegrees`, `opacity`) over Obsidian `#141416` (`LITE-10`)
                if let Some(ct) = crate::model::transform::resolve_clip_transform_for_span(
                    &render_plan.clip_transforms,
                    &seg.source_id,
                    seg.instance_id.as_deref(),
                    seg.start_flicks,
                    seg.end_flicks,
                ) {
                    let raw_seg_dur = ((seg.end_flicks - seg.start_flicks) as f64
                        / FLICKS_PER_SECOND as f64)
                        .max(1.0 / target_fps);
                    pic_lbl = apply_v1_clip_transform_filter(
                        &mut filter_parts,
                        &pic_lbl,
                        &idx.to_string(),
                        ct,
                        raw_seg_dur,
                        (out_w, out_h),
                        &fps_expr,
                    );
                }

                // Apply native LGPL `ClipVfxStack` pixel effects (`GFX-09`)
                let vfx_chains: Vec<String> = render_plan
                    .clip_vfx_stacks
                    .iter()
                    .filter(|st| {
                        st.enabled
                            && st.source_id == seg.source_id
                            && (st.instance_id.is_none()
                                || st.instance_id == seg.instance_id
                                || st
                                    .instance_id
                                    .as_deref()
                                    .and_then(crate::model::transform::parse_span_instance_id)
                                    .is_some_and(|(sf, ef)| {
                                        sf < seg.end_flicks && ef > seg.start_flicks
                                    }))
                    })
                    .filter_map(|st| {
                        st.compile_ffmpeg_filter_for_segment(
                            seg.start_flicks,
                            seg.end_flicks,
                            out_w,
                            out_h,
                        )
                    })
                    .collect();
                if !vfx_chains.is_empty() {
                    let next = format!("vvfx{idx}");
                    filter_parts.push(format!(
                        "[{pic_lbl}]{},setsar=1,format=yuv420p[{next}]",
                        vfx_chains.join(",")
                    ));
                    pic_lbl = next;
                }

                if let Some(&matte_in_idx) = seg_matte_index_by_seg.get(&idx) {
                    // Composite `behind_subject: true` overlays & `ClipAnimation`s underneath the live moving speaker cutout (`GFX-09`)
                    filter_parts.push(format!("[{pic_lbl}]split=2[vbsbg{idx}][vbsfg{idx}]"));
                    let behind_ovl = render_plan
                        .overlay_graph_filtered(
                            seg.clone(),
                            idx as u32,
                            MoviePixels {
                                width: out_w,
                                height: out_h,
                            },
                            &fps_expr,
                            first_overlay as u32,
                            &format!("vbsbg{idx}"),
                            Some(true),
                            &format!("vbsmid{idx}"),
                        )
                        .map_err(|e| (e.clone(), e.to_string()))?;
                    let mut under_lbl = if !behind_ovl.is_empty() {
                        filter_parts.push(behind_ovl);
                        format!("vbsmid{idx}")
                    } else {
                        format!("vbsbg{idx}")
                    };

                    let behind_anims: Vec<_> = doc
                        .project
                        .animations
                        .iter()
                        .filter(|a| a.behind_subject)
                        .cloned()
                        .collect();
                    if !behind_anims.is_empty()
                        && let Some(track) = export_motion_track_ffconcat(
                            &mut font_system,
                            &mut swash_cache,
                            seg,
                            &behind_anims,
                            sources,
                            out_w,
                            out_h,
                            target_fps,
                            &fps_expr,
                            &stage_dir,
                            idx + 100_000,
                            MotionFrameFormat::Pam,
                            Some(cancel_flag),
                        )
                        .map_err(|e| (ExportError::WriteFailed, e))?
                    {
                        let anim_in = anim_input_base + animation_manifests.len();
                        animation_manifests.push(track.ffconcat_name);
                        let next_under = format!("vbsanim{idx}");
                        filter_parts.push(format!(
                            "[{under_lbl}][{anim_in}:v]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0,format=yuv420p[{next_under}]"
                        ));
                        under_lbl = next_under;
                    }

                    filter_parts.push(format!(
                        "[vbsfg{idx}]format=rgba[vbsfgrgba{idx}];[{matte_in_idx}:v]fps=fps={fps_expr}:round=near,scale={out_w}:{out_h},format=gray[vbsmask{idx}];[vbsfgrgba{idx}][vbsmask{idx}]alphamerge[vbsfgcut{idx}];[{under_lbl}][vbsfgcut{idx}]overlay=0:0:format=auto:alpha=straight:eof_action=pass,format=yuv420p[vbsdone{idx}]"
                    ));
                    pic_lbl = format!("vbsdone{idx}");

                    let fg_ovl = render_plan
                        .overlay_graph_filtered(
                            seg.clone(),
                            idx as u32,
                            MoviePixels {
                                width: out_w,
                                height: out_h,
                            },
                            &fps_expr,
                            first_overlay as u32,
                            &pic_lbl,
                            Some(false),
                            &format!("mediaout{idx}"),
                        )
                        .map_err(|e| (e.clone(), e.to_string()))?;
                    if !fg_ovl.is_empty() {
                        filter_parts.push(fg_ovl);
                        pic_lbl = format!("mediaout{idx}");
                    }

                    let fg_anims: Vec<_> = doc
                        .project
                        .animations
                        .iter()
                        .filter(|a| !a.behind_subject)
                        .cloned()
                        .collect();
                    if !fg_anims.is_empty()
                        && let Some(track) = export_motion_track_ffconcat(
                            &mut font_system,
                            &mut swash_cache,
                            seg,
                            &fg_anims,
                            sources,
                            out_w,
                            out_h,
                            target_fps,
                            &fps_expr,
                            &stage_dir,
                            idx,
                            MotionFrameFormat::Pam,
                            Some(cancel_flag),
                        )
                        .map_err(|e| (ExportError::WriteFailed, e))?
                    {
                        let anim_in = anim_input_base + animation_manifests.len();
                        animation_manifests.push(track.ffconcat_name);
                        let next = format!("motionout{idx}");
                        filter_parts.push(format!(
                            "[{pic_lbl}][{anim_in}:v]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0,format=yuv420p[{next}]"
                        ));
                        pic_lbl = next;
                    }
                } else {
                    let media_ovl = render_plan
                        .overlay_graph(
                            seg.clone(),
                            idx as u32,
                            MoviePixels {
                                width: out_w,
                                height: out_h,
                            },
                            &fps_expr,
                            first_overlay as u32,
                            &pic_lbl,
                        )
                        .map_err(|e| (e.clone(), e.to_string()))?;
                    if !media_ovl.is_empty() {
                        filter_parts.push(media_ovl);
                        pic_lbl = format!("mediaout{idx}");
                    }

                    if let Some(track) = export_motion_track_ffconcat(
                        &mut font_system,
                        &mut swash_cache,
                        seg,
                        &doc.project.animations,
                        sources,
                        out_w,
                        out_h,
                        target_fps,
                        &fps_expr,
                        &stage_dir,
                        idx,
                        MotionFrameFormat::Pam,
                        Some(cancel_flag),
                    )
                    .map_err(|e| (ExportError::WriteFailed, e))?
                    {
                        let anim_in = anim_input_base + animation_manifests.len();
                        animation_manifests.push(track.ffconcat_name);
                        let next = format!("motionout{idx}");
                        filter_parts.push(format!(
                            "[{pic_lbl}][{anim_in}:v]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0,format=yuv420p[{next}]"
                        ));
                        pic_lbl = next;
                    }
                }

                let masks = render_plan
                    .redaction_filters(seg.clone(), idx as u32, out_w, out_h, target_fps)
                    .map_err(|e| (e.clone(), e.to_string()))?;
                if !masks.is_empty() {
                    let next = format!("redacted{idx}");
                    filter_parts.push(format!("[{pic_lbl}]{masks}[{next}]"));
                    pic_lbl = next;
                }

                // Apply non-destructive `ClipSpeedSegment` time-warp (`setpts=(PTS-STARTPTS)/rate`) so video, audio, captions & clock match (`LITE-10`)
                let norm_lbl = format!("vnorm{idx}");
                let speed_spans = partition_speed_spans(
                    &seg.source_id,
                    seg.start_flicks,
                    seg.end_flicks,
                    &render_plan.speed_segments,
                );
                let has_speed_warp = speed_spans.iter().any(|sp| (sp.rate - 1.0).abs() > 1e-5);
                let dur = if !has_speed_warp || speed_spans.is_empty() {
                    filter_parts.push(format!(
                        "[{pic_lbl}]fps=fps={fps_expr}:round=near,setsar=1,settb=1/90000,format=yuv420p[{norm_lbl}]"
                    ));
                    ((seg.end_flicks - seg.start_flicks) as f64 / FLICKS_PER_SECOND as f64)
                        .max(1.0 / target_fps)
                } else if speed_spans.len() == 1 {
                    let sp = &speed_spans[0];
                    let out_dur = sp.rendered_duration_sec().max(1.0 / target_fps);
                    filter_parts.push(format!(
                        "[{pic_lbl}]setpts=(PTS-STARTPTS)/{:.6},fps=fps={fps_expr}:round=near,tpad=stop_mode=clone:stop_duration=0.5,trim=duration={out_dur:.6},setpts=PTS-STARTPTS,setsar=1,settb=1/90000,format=yuv420p[{norm_lbl}]",
                        sp.rate
                    ));
                    out_dur
                } else {
                    let m = speed_spans.len();
                    let split_pads: String = (0..m).map(|k| format!("[vspdin{idx}_{k}]")).collect();
                    filter_parts.push(format!("[{pic_lbl}]split={m}{split_pads}"));
                    let mut sub_outs = Vec::with_capacity(m);
                    let mut total_dur = 0.0f64;
                    for (k, sp) in speed_spans.iter().enumerate() {
                        let local_s0 = ((sp.start_flicks - seg.start_flicks) as f64
                            / FLICKS_PER_SECOND as f64)
                            .max(0.0);
                        let local_s1 = ((sp.end_flicks - seg.start_flicks) as f64
                            / FLICKS_PER_SECOND as f64)
                            .max(local_s0 + 0.001);
                        let sub_dur = sp.rendered_duration_sec().max(1.0 / target_fps);
                        total_dur += sub_dur;
                        let out_k = format!("vspdout{idx}_{k}");
                        filter_parts.push(format!(
                            "[vspdin{idx}_{k}]trim=start={local_s0:.6}:end={local_s1:.6},setpts=(PTS-STARTPTS)/{:.6},fps=fps={fps_expr}:round=near,tpad=stop_mode=clone:stop_duration=0.5,trim=duration={sub_dur:.6},setpts=PTS-STARTPTS,setsar=1,format=yuv420p[{out_k}]",
                            sp.rate
                        ));
                        sub_outs.push(format!("[{out_k}]"));
                    }
                    let out_dur = total_dur.max(1.0 / target_fps);
                    filter_parts.push(format!(
                        "{}concat=n={m}:v=1:a=0,fps=fps={fps_expr}:round=near,trim=duration={out_dur:.6},setpts=PTS-STARTPTS,setsar=1,settb=1/90000,format=yuv420p[{norm_lbl}]",
                        sub_outs.join("")
                    ));
                    out_dur
                };
                video_labels.push(norm_lbl);
                segment_durations_sec.push(dur);
            }
            TimelineSegment::InlineFreeze {
                source_id,
                instance_id,
                at_ms,
                duration_ms,
            } => {
                let Some(&in_idx) = input_index.get(source_id) else {
                    continue;
                };
                let Some(&src) = source_by_id.get(source_id) else {
                    continue;
                };
                let dur_sec = (f64::from(*duration_ms) / 1000.0).max(0.2);
                let src_dur_sec = src.duration.0 as f64 / FLICKS_PER_SECOND as f64;
                let at_sec = ((*at_ms as f64) / 1000.0)
                    .clamp(0.0, (src_dur_sec - 1.0 / target_fps).max(0.0));
                let reframe_track = render_plan
                    .reframe_tracks
                    .iter()
                    .find(|rt| rt.source_id == *source_id && rt.enabled);
                let scale_pad =
                    build_freeze_scale_pad_chain(src, out_w, out_h, reframe_track, *at_ms as f64);
                let mut frz_lbl = format!("vifrzraw{idx}");
                filter_parts.push(format!(
                    "[{in_idx}:v]trim=start={at_sec:.6}:duration={:.6},setpts=PTS-STARTPTS,{scale_pad},tpad=stop_mode=clone:stop_duration={dur_sec:.6},trim=duration={dur_sec:.6},fps=fps={fps_expr}:round=near,format=yuv420p[{frz_lbl}]",
                    (2.0 / target_fps).max(0.05)
                ));
                let grade = render_plan.grade_filters(source_id, idx as u32, true);
                if !grade.is_empty() {
                    let graded = format!("vifrzgrade{idx}");
                    filter_parts.push(format!("[{frz_lbl}]{grade},format=yuv420p[{graded}]"));
                    frz_lbl = graded;
                }
                if let Some(ct) = resolve_clip_transform(
                    &render_plan.clip_transforms,
                    source_id,
                    instance_id.as_deref(),
                ) {
                    frz_lbl = apply_v1_clip_transform_filter(
                        &mut filter_parts,
                        &frz_lbl,
                        &format!("ifrz{idx}"),
                        ct,
                        dur_sec,
                        (out_w, out_h),
                        &fps_expr,
                    );
                }
                let norm_lbl = format!("vnorm{idx}");
                filter_parts.push(format!(
                    "[{frz_lbl}]fps=fps={fps_expr}:round=near,setsar=1,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,settb=1/90000,format=yuv420p[{norm_lbl}]"
                ));
                video_labels.push(norm_lbl);
                segment_durations_sec.push(dur_sec);
            }
        }
    }

    // End FreezeFrameHolds + MotionScene freeze tracks
    let mut end_freeze_anim_inputs: HashMap<usize, usize> = HashMap::new();
    for (f_idx, hold) in end_freezes.iter().enumerate() {
        let Some(&src) = source_by_id.get(&hold.source_id) else {
            continue;
        };
        let dur_sec = (f64::from(hold.duration_ms) / 1000.0).max(0.2);
        let src_dur_sec = src.duration.0 as f64 / FLICKS_PER_SECOND as f64;
        let at_sec =
            ((hold.at_ms as f64) / 1000.0).clamp(0.0, (src_dur_sec - 1.0 / target_fps).max(0.0));
        let at_flicks = (at_sec * FLICKS_PER_SECOND as f64).round() as i64;
        if let Some(track) = export_freeze_motion_track_ffconcat(
            &mut font_system,
            &mut swash_cache,
            src.id,
            at_flicks,
            dur_sec,
            &doc.project.animations,
            sources,
            out_w,
            out_h,
            target_fps,
            &fps_expr,
            &stage_dir,
            f_idx,
            MotionFrameFormat::Pam,
            Some(cancel_flag),
        )
        .map_err(|e| (ExportError::WriteFailed, e))?
        {
            let anim_in = anim_input_base + animation_manifests.len();
            animation_manifests.push(track.ffconcat_name);
            end_freeze_anim_inputs.insert(f_idx, anim_in);
        }
    }

    let music_input_idx = anim_input_base + animation_manifests.len();
    let music_spec = render_plan.music_input();
    if let Some(ref m) = music_spec {
        sandbox
            .validate_read_path(&m.path)
            .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
    }
    let a2_input_offset = music_input_idx + usize::from(music_spec.is_some());

    // Resolve & materialize active A1/A2 audio clips (music, bundled SFX, custom files, & procedural SFX, `CRE-06`/`CRE-14`)
    let persistent_audio_cache =
        crate::tools::default_cache_root().unwrap_or_else(|| stage_dir.to_path_buf());
    let resolved_a2 = resolve_audio_clips_with_words(&doc.project, &doc.cuts, &doc.words);
    let mut active_a2: Vec<(crate::model::audio_mix::ResolvedAudioClip, PathBuf)> = Vec::new();
    for r in resolved_a2 {
        if r.clip.muted || r.suppressed_orphan || r.resolved_end_flicks <= r.resolved_start_flicks {
            continue;
        }
        let audio_path = if let Some(ref recipe) = r.clip.procedural_recipe {
            let expected_key = recipe.cache_key();
            let existing = Path::new(r.clip.asset_path.trim());
            if !r.clip.asset_path.trim().is_empty()
                && existing.is_file()
                && !existing
                    .symlink_metadata()
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(true)
                && existing.file_stem().and_then(|s| s.to_str()) == Some(expected_key.as_str())
            {
                existing.to_path_buf()
            } else {
                crate::audio::proc_sfx::ensure_cached_procedural_sfx(
                    recipe,
                    &persistent_audio_cache,
                    Some(&tools.ffmpeg),
                )
                .map_err(|e| (ExportError::MediaUnavailable, e))?
                .asset_path
            }
        } else if !r.clip.asset_path.trim().is_empty() && Path::new(&r.clip.asset_path).is_file() {
            sandbox
                .validate_read_path(&r.clip.asset_path)
                .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?
        } else if let Some(ref lib_id) = r.clip.library_id
            && !lib_id.trim().is_empty()
        {
            let mat =
                materialize_library_audio(lib_id.clone(), stage_dir.to_string_lossy().into_owned())
                    .map_err(|_| {
                        (
                            ExportError::MediaUnavailable,
                            format!("Missing library audio `{lib_id}`."),
                        )
                    })?;
            PathBuf::from(mat)
        } else {
            continue;
        };
        active_a2.push((r, audio_path));
    }

    // Materialize `48 kHz` `DeepFilterNet3` cached wet stems when `StudioIsolation` is active (`CRE-03`)
    let voice_iso_input_offset = a2_input_offset + active_a2.len();
    let mut isolated_voice_inputs: Vec<PathBuf> = Vec::new();
    let mut wet_stems_map: std::collections::HashMap<String, (u32, f64)> =
        std::collections::HashMap::new();
    if doc.project.voice_polish.enhance_mode
        == crate::model::audio_mix::VoiceEnhanceMode::StudioIsolation
        && doc.project.voice_polish.wet_dry_mix > 0.0001
        && !doc.project.audio_mix.mic_muted
    {
        let mix = doc.project.voice_polish.wet_dry_mix.clamp(0.0, 1.0);
        for src in &ordered_inputs {
            let sid = src.id.as_uuid().to_string();
            let Some(primary_idx) = audio_stems.get(&sid).and_then(|(p, _)| *p) else {
                continue;
            };
            let stem = crate::audio::voice_isolation::ensure_cached_isolated_voice_stem_for_stream(
                &src.path,
                primary_idx,
                &persistent_audio_cache,
                Some(&tools.ffmpeg),
                None,
                &[],
                None,
            )
            .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
            let in_idx = (voice_iso_input_offset + isolated_voice_inputs.len()) as u32;
            isolated_voice_inputs.push(stem.stem_path);
            wet_stems_map.insert(sid, (in_idx, mix));
        }
    }

    let slate_input_offset = voice_iso_input_offset + isolated_voice_inputs.len();
    let mut slate_inputs: Vec<(PathBuf, f64)> = Vec::new();
    let mut all_video_labels: Vec<String> = Vec::new();
    let mut all_durations_sec: Vec<f64> = Vec::new();

    for (s_idx, slate) in start_slates.iter().enumerate() {
        let dur_sec = (f64::from(slate.duration_ms) / 1000.0).max(0.3);
        let pam_path = stage_dir.join(format!("slate-start-{s_idx}.pam"));
        write_branded_slate_pam(
            &mut font_system,
            &mut swash_cache,
            slate,
            out_w,
            out_h,
            &pam_path,
        )
        .map_err(|e| (ExportError::WriteFailed, e))?;
        let in_idx = slate_input_offset + slate_inputs.len();
        slate_inputs.push((pam_path, dur_sec));
        let lbl = format!("vslates{s_idx}");
        filter_parts.push(format!(
            "[{in_idx}:v]fps=fps={fps_expr}:round=near,trim=duration={dur_sec:.6},setpts=PTS-STARTPTS,setsar=1,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,settb=1/90000,format=yuv420p[{lbl}]"
        ));
        all_video_labels.push(lbl);
        all_durations_sec.push(dur_sec);
    }

    all_video_labels.extend(video_labels);
    all_durations_sec.extend(&segment_durations_sec);

    for (f_idx, hold) in end_freezes.iter().enumerate() {
        let Some(&in_idx) = input_index.get(&hold.source_id) else {
            continue;
        };
        let Some(&src) = source_by_id.get(&hold.source_id) else {
            continue;
        };
        let dur_sec = (f64::from(hold.duration_ms) / 1000.0).max(0.2);
        let src_dur_sec = src.duration.0 as f64 / FLICKS_PER_SECOND as f64;
        let at_sec =
            ((hold.at_ms as f64) / 1000.0).clamp(0.0, (src_dur_sec - 1.0 / target_fps).max(0.0));
        let reframe_track = render_plan
            .reframe_tracks
            .iter()
            .find(|rt| rt.source_id == hold.source_id && rt.enabled);
        let scale_pad =
            build_freeze_scale_pad_chain(src, out_w, out_h, reframe_track, hold.at_ms as f64);
        let mut frz_lbl = format!("vfrzraw{f_idx}");
        filter_parts.push(format!(
            "[{in_idx}:v]trim=start={at_sec:.6}:duration={:.6},setpts=PTS-STARTPTS,{scale_pad},tpad=stop_mode=clone:stop_duration={dur_sec:.6},trim=duration={dur_sec:.6},fps=fps={fps_expr}:round=near,format=yuv420p[{frz_lbl}]",
            (2.0 / target_fps).max(0.05)
        ));
        let grade = render_plan.grade_filters(
            &hold.source_id,
            (timeline_segments.len() + f_idx) as u32,
            true,
        );
        if !grade.is_empty() {
            let graded = format!("vfrzgrade{f_idx}");
            filter_parts.push(format!("[{frz_lbl}]{grade},format=yuv420p[{graded}]"));
            frz_lbl = graded;
        }
        let end_inst_id = all_kept
            .iter()
            .rev()
            .find(|k| k.source_id == hold.source_id)
            .and_then(|k| k.instance_id.as_deref());
        if let Some(ct) =
            resolve_clip_transform(&render_plan.clip_transforms, &hold.source_id, end_inst_id)
        {
            frz_lbl = apply_v1_clip_transform_filter(
                &mut filter_parts,
                &frz_lbl,
                &format!("efrz{f_idx}"),
                ct,
                dur_sec,
                (out_w, out_h),
                &fps_expr,
            );
        }
        if let Some(&anim_in) = end_freeze_anim_inputs.get(&f_idx) {
            let animated = format!("vfrzanim{f_idx}");
            filter_parts.push(format!(
                "[{frz_lbl}][{anim_in}:v]overlay=0:0:shortest=1:eof_action=repeat:repeatlast=1:format=auto:alpha=straight,trim=duration={dur_sec:.6},setpts=PTS-STARTPTS,format=yuv420p[{animated}]"
            ));
            frz_lbl = animated;
        }
        let lbl = format!("vfrze{f_idx}");
        filter_parts.push(format!(
            "[{frz_lbl}]fps=fps={fps_expr}:round=near,setsar=1,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,settb=1/90000,format=yuv420p[{lbl}]"
        ));
        all_video_labels.push(lbl);
        all_durations_sec.push(dur_sec);
    }

    for (s_idx, slate) in end_slates.iter().enumerate() {
        let dur_sec = (f64::from(slate.duration_ms) / 1000.0).max(0.3);
        let pam_path = stage_dir.join(format!("slate-end-{s_idx}.pam"));
        write_branded_slate_pam(
            &mut font_system,
            &mut swash_cache,
            slate,
            out_w,
            out_h,
            &pam_path,
        )
        .map_err(|e| (ExportError::WriteFailed, e))?;
        let in_idx = slate_input_offset + slate_inputs.len();
        slate_inputs.push((pam_path, dur_sec));
        let lbl = format!("vslatee{s_idx}");
        filter_parts.push(format!(
            "[{in_idx}:v]fps=fps={fps_expr}:round=near,trim=duration={dur_sec:.6},setpts=PTS-STARTPTS,setsar=1,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,settb=1/90000,format=yuv420p[{lbl}]"
        ));
        all_video_labels.push(lbl);
        all_durations_sec.push(dur_sec);
    }

    if all_video_labels.is_empty() {
        return Err((
            ExportError::NoKeptFootage,
            "No playable video segments.".into(),
        ));
    }

    // Assemble seam `xfade` transitions or `concat` over the unified `all_video_labels` sequence
    let mut active_seams: HashMap<usize, (&crate::model::transition::ClipTransition, f64)> =
        HashMap::new();
    if all_video_labels.len() > 1 && !render_plan.transitions.is_empty() {
        for seam in 0..(all_video_labels.len() - 1) {
            if let Some(tr) = render_plan
                .transitions
                .iter()
                .find(|t| t.seam_index as usize == seam)
            {
                let left_sec = all_durations_sec[seam];
                let right_sec = all_durations_sec[seam + 1];
                if left_sec >= 0.25 && right_sec >= 0.25 {
                    let safe_dur =
                        (f64::from(tr.duration_ms) / 1000.0).min(left_sec.min(right_sec) * 0.45);
                    if safe_dur >= 0.10 {
                        active_seams.insert(seam, (tr, safe_dur));
                    }
                }
            }
        }
    }

    let mut seam_stinger_specs: Vec<(String, f64, f64)> = Vec::new();
    let mut exported_duration_sec: f64 = all_durations_sec.iter().sum();
    let mut video_stage_label = if all_video_labels.len() == 1 {
        all_video_labels[0].clone()
    } else if !active_seams.is_empty() {
        let mut cur_v = all_video_labels[0].clone();
        let mut cum_sec = all_durations_sec[0];
        for seam in 0..(all_video_labels.len() - 1) {
            let next_v = &all_video_labels[seam + 1];
            let out_v = format!("vtr{seam}");
            if let Some(&(tr, eff_sec)) = active_seams.get(&seam) {
                let offset = (cum_sec - eff_sec).max(0.0);
                if let Some(ref stinger_p) = tr.stinger_overlay_path {
                    seam_stinger_specs.push((stinger_p.clone(), offset + 0.5 * eff_sec, eff_sec));
                }
                filter_parts.push(format!(
                    "[{cur_v}][{next_v}]xfade=transition={}:duration={eff_sec:.6}:offset={offset:.6},settb=1/90000,format=yuv420p[{out_v}]",
                    tr.kind.ffmpeg_xfade_name()
                ));
                cum_sec = cum_sec + all_durations_sec[seam + 1] - eff_sec;
            } else {
                filter_parts.push(format!(
                    "[{cur_v}][{next_v}]concat=n=2:v=1:a=0,settb=1/90000,format=yuv420p[{out_v}]"
                ));
                cum_sec += all_durations_sec[seam + 1];
            }
            cur_v = out_v;
        }
        exported_duration_sec = cum_sec.max(0.05);
        cur_v
    } else {
        let joined: String = all_video_labels.iter().map(|l| format!("[{l}]")).collect();
        filter_parts.push(format!(
            "{joined}concat=n={}:v=1:a=0[vcat]",
            all_video_labels.len()
        ));
        "vcat".into()
    };

    // Stage & composite pure-Rust static/animated `TimedText` overlays on the post-`xfade` sequence clock
    let text_input_offset = slate_input_offset + slate_inputs.len();
    let staged_texts = stage_timed_texts_post_xfade(
        &mut font_system,
        &mut swash_cache,
        doc,
        out_w,
        out_h,
        target_fps,
        &fps_expr,
        video_body_start_sec,
        exported_duration_sec,
        &stage_dir,
        cancel_flag,
    )
    .map_err(|e| (e.clone(), e.to_string()))?;

    // Stage & composite optional transition alpha stinger overlays centered on seam midpoints (`GFX-09`)
    let stinger_input_offset = text_input_offset + staged_texts.len();
    let mut staged_stingers: Vec<(PathBuf, Option<ProbedAsset>, bool)> = Vec::new();
    for (st_i, (stinger_raw, center_sec, eff_sec)) in seam_stinger_specs.iter().enumerate() {
        let safe_st = sandbox
            .validate_read_path(stinger_raw)
            .map_err(|e| (ExportError::MediaUnavailable, e.to_string()))?;
        let (staged_path, is_still) =
            stage_overlay_input(&safe_st, &stage_dir, 10_000 + st_i, out_w, out_h)
                .map_err(|e| (e.clone(), e.to_string()))?;
        let probed = if is_still {
            None
        } else {
            tools.probe_asset(&staged_path).ok()
        };
        let dur_sec = probed
            .as_ref()
            .and_then(|p| p.duration_flicks)
            .map(|df| (df as f64 / FLICKS_PER_SECOND as f64).clamp(0.15, 4.0))
            .unwrap_or_else(|| (eff_sec * 1.4).clamp(0.25, 2.0));
        let s0 = (center_sec - 0.5 * dur_sec).clamp(0.0, exported_duration_sec);
        let s1 = (s0 + dur_sec).clamp(s0 + 0.05, exported_duration_sec);
        let in_idx = stinger_input_offset + staged_stingers.len();
        staged_stingers.push((staged_path, probed, is_still));
        let prep_lbl = format!("stngprep{st_i}");
        let out_lbl = format!("stngout{st_i}");
        filter_parts.push(format!(
            "[{in_idx}:v]fps=fps={fps_expr}:round=near,scale={out_w}:{out_h},format=rgba,setpts=PTS-STARTPTS+{s0:.6}/TB[{prep_lbl}]"
        ));
        filter_parts.push(format!(
            "[{video_stage_label}][{prep_lbl}]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{s0:.6})*lt(t,{s1:.6})',format=yuv420p[{out_lbl}]"
        ));
        video_stage_label = out_lbl;
    }

    // Stage & composite `cap.depth_hero` (`CRE-13`): `85%`-width condensed `Anton` hero keyword
    // sandwiched *behind* the ONNX-segmented live moving speaker when `>= 15%` occlusion check passes,
    // compiled into 2 sparse `.ffconcat` manifests (words + speaker masks) across timelines of arbitrary length!
    let post_xfade_clock =
        crate::cutlist::kept::RenderedTimelineClock::build(&doc.project, &doc.cuts).ok();
    let depth_hero_input_offset = stinger_input_offset + staged_stingers.len();
    let mut staged_depth_hero_ffconcats: Vec<PathBuf> = Vec::new();
    let mut depth_hero_spans_rendered: usize = 0;
    let mut export_warnings: Vec<String> = Vec::new();
    let is_depth_hero_active = burn_ass_path.is_some()
        && doc
            .captions
            .style
            .viral_preset
            .as_deref()
            .and_then(crate::captions::viral::canonical_viral_caption_preset)
            == Some("cap.depth_hero");
    let mut ort_dirs_shared: Vec<PathBuf> = Vec::new();
    if let Some(bin_dir) = tools.ffmpeg.parent() {
        ort_dirs_shared.push(bin_dir.to_path_buf());
        if let Some(res_root) = bin_dir.parent() {
            ort_dirs_shared.push(res_root.join("lib"));
            ort_dirs_shared.push(res_root.to_path_buf());
        }
    }
    let ort_dir_refs_shared: Vec<&Path> = ort_dirs_shared.iter().map(PathBuf::as_path).collect();
    let mut projected_face_cache: std::collections::BTreeMap<
        (String, i64),
        Option<crate::media::face_onnx::FaceBBox>,
    > = std::collections::BTreeMap::new();
    let mut detect_projected_face_hint = |sample_src: &Source,
                                          sample_src_sec: f64,
                                          reframe_track: Option<
        &crate::media::face_onnx::SourceReframeTrack,
    >|
     -> Option<crate::media::face_onnx::FaceBBox> {
        use crate::export::movie::geometry::{
            MovieSize, compute_ambient_blur_geometry, place_movie_source,
        };
        use crate::media::face_onnx::{
            FaceBBox, ReframeBackdropMode, detect_faces_rgb24, focus_to_fill_offset,
        };
        use crate::model::source::FramingMode;

        let sid_key = sample_src.id.as_uuid().to_string();
        let bucket = (sample_src_sec.max(0.0) * 2.0).round() as i64;
        if let Some(cached) = projected_face_cache.get(&(sid_key.clone(), bucket)) {
            return *cached;
        }
        let (eff_w, eff_h) = sample_src.effective_display_size();
        let probe_w = 640u32;
        let probe_h = (((f64::from(probe_w) * f64::from(eff_h.max(1))) / f64::from(eff_w.max(1)))
            .round() as u32)
            .clamp(180, 1140)
            / 2
            * 2;
        let raw_face = crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
            &sample_src.path,
            sample_src_sec,
            probe_w,
            probe_h,
            None,
            &tools.ffmpeg,
        )
        .ok()
        .and_then(|raw_rgb| {
            detect_faces_rgb24(&raw_rgb, probe_w, probe_h, 0.55, &ort_dir_refs_shared).ok()
        })
        .and_then(|faces| faces.into_iter().next().map(|f| f.bbox));

        let projected = raw_face.map(|face| {
            let canvas = MovieSize {
                width: f64::from(out_w.max(2)),
                height: f64::from(out_h.max(2)),
            };
            let src_size = MovieSize {
                width: f64::from(eff_w.max(1)),
                height: f64::from(eff_h.max(1)),
            };
            let sample_ms = sample_src_sec * 1000.0;
            let (x0_px, y0_px, x1_px, y1_px) = if sample_src.framing.mode == FramingMode::Fill
                && let Some(track) = reframe_track.filter(|t| !t.keyframes.is_empty())
                && track.backdrop_mode == ReframeBackdropMode::AmbientBlur
            {
                let geom = compute_ambient_blur_geometry(
                    eff_w,
                    eff_h,
                    out_w,
                    out_h,
                    track.framing_height_ratio.unwrap_or(0.62),
                );
                let (fx, _) = track.focus_at_ms(sample_ms);
                let extra_x = geom.fg_scaled_width.saturating_sub(geom.fg_crop_width);
                let crop_x = (fx.clamp(0.0, 1.0) * f64::from(geom.fg_scaled_width)
                    - 0.5 * f64::from(geom.fg_crop_width))
                .clamp(0.0, f64::from(extra_x));
                let sw = f64::from(geom.fg_scaled_width);
                let sh = f64::from(geom.fg_scaled_height);
                let ox = f64::from(geom.fg_overlay_x);
                let oy = f64::from(geom.fg_overlay_y);
                (
                    ox + face.x * sw - crop_x,
                    oy + face.y * sh,
                    ox + (face.x + face.width) * sw - crop_x,
                    oy + (face.y + face.height) * sh,
                )
            } else {
                let mut framing = sample_src.framing.clone();
                let base_p = place_movie_source(src_size, canvas, framing.clone());
                if framing.mode == FramingMode::Fill
                    && let Some(track) = reframe_track.filter(|t| !t.keyframes.is_empty())
                {
                    let (fx, fy) = track.focus_at_ms(sample_ms);
                    framing.offset_x = focus_to_fill_offset(fx, base_p.scaled_width, out_w);
                    framing.offset_y = focus_to_fill_offset(fy, base_p.scaled_height, out_h);
                }
                let p = place_movie_source(src_size, canvas, framing);
                let sw = f64::from(p.scaled_width);
                let sh = f64::from(p.scaled_height);
                match sample_src.framing.mode {
                    FramingMode::Fill => {
                        let cx = f64::from(p.crop_x);
                        let cy = f64::from(p.crop_y);
                        (
                            face.x * sw - cx,
                            face.y * sh - cy,
                            (face.x + face.width) * sw - cx,
                            (face.y + face.height) * sh - cy,
                        )
                    }
                    FramingMode::Fit => {
                        let px = f64::from(p.pad_x);
                        let py = f64::from(p.pad_y);
                        (
                            px + face.x * sw,
                            py + face.y * sh,
                            px + (face.x + face.width) * sw,
                            py + (face.y + face.height) * sh,
                        )
                    }
                }
            };
            let cwf = f64::from(out_w.max(2));
            let chf = f64::from(out_h.max(2));
            let nx0 = (x0_px / cwf).clamp(0.0, 0.98);
            let ny0 = (y0_px / chf).clamp(0.0, 0.98);
            let nx1 = (x1_px / cwf).clamp(nx0 + 0.02, 1.0);
            let ny1 = (y1_px / chf).clamp(ny0 + 0.02, 1.0);
            FaceBBox {
                x: nx0,
                y: ny0,
                width: nx1 - nx0,
                height: ny1 - ny0,
            }
        });
        projected_face_cache.insert((sid_key, bucket), projected);
        projected
    };

    if is_depth_hero_active && let Some(&first_src) = ordered_inputs.first() {
        let hero_rgb =
            parse_hex_color_rgb(&doc.captions.style.highlight_color).unwrap_or([255, 230, 0]);
        let hero_rgba = [hero_rgb[0], hero_rgb[1], hero_rgb[2], 242];
        let active_cues: Vec<_> = crate::captions::cues(doc)
            .into_iter()
            .filter(|c| !c.removed && c.edit_end > c.edit_start)
            .collect();
        let mut accepted_spans: Vec<(f64, f64, String, String)> = Vec::new();
        let mut last_end_sec = 0.0f64;

        for (dh_i, cue) in active_cues.iter().enumerate() {
            let c0 = (video_body_start_sec + cue.edit_start)
                .max(last_end_sec)
                .clamp(0.0, exported_duration_sec);
            let c1 = (video_body_start_sec + cue.edit_end).clamp(c0, exported_duration_sec);
            if c1 - c0 < 0.12 {
                continue;
            }
            let mid_body_sec = ((c0 + c1) * 0.5 - video_body_start_sec).max(0.0);
            let (sample_src, sample_src_sec) = post_xfade_clock
                .as_ref()
                .and_then(|clk| clk.rendered_to_source(mid_body_sec * 1000.0))
                .and_then(|(sid, stime)| {
                    let s = sources.iter().find(|cand| cand.id == sid)?;
                    Some((s, stime.0 as f64 / FLICKS_PER_SECOND as f64))
                })
                .unwrap_or((first_src, mid_body_sec));
            let sid_str = sample_src.id.as_uuid().to_string();
            let reframe_track = render_plan
                .reframe_tracks
                .iter()
                .find(|rt| rt.source_id == sid_str && rt.enabled);
            let vf_chain = build_freeze_scale_pad_chain(
                sample_src,
                out_w,
                out_h,
                reframe_track,
                sample_src_sec * 1000.0,
            );
            let Ok(rgb_frame) = crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
                &sample_src.path,
                sample_src_sec,
                out_w,
                out_h,
                Some(&vf_chain),
                &tools.ffmpeg,
            ) else {
                continue;
            };
            let face_hint = detect_projected_face_hint(sample_src, sample_src_sec, reframe_track);
            let Ok(matte) = crate::media::matting_onnx::segment_person_alpha_rgb24(
                &rgb_frame,
                out_w,
                out_h,
                None,
                face_hint,
                &ort_dir_refs_shared,
            ) else {
                continue;
            };
            let joined = cue.lines.join(" ");
            let word_tokens: Vec<&str> = joined.split_whitespace().collect();
            let Ok(crate::captions::depth_hero::DepthHeroPlacement::BehindSpeaker {
                full_canvas_rgba,
                ..
            }) = crate::captions::depth_hero::plan_and_rasterize_depth_hero_word(
                &mut font_system,
                &mut swash_cache,
                &word_tokens,
                out_w,
                out_h,
                hero_rgba,
                &matte,
            )
            else {
                // `< 15%` speaker cover or `> 78%` occlusion -> gracefully fall back to foreground `libass` only!
                continue;
            };

            let word_name = format!("depth-hero-word-{dh_i}.pam");
            let mask_name = format!("depth-hero-mask-{dh_i}.pam");
            full_canvas_rgba
                .write_pam(&stage_dir.join(&word_name))
                .map_err(|e| (ExportError::WriteFailed, e))?;
            write_grayscale_alpha_as_rgba_pam(
                &matte.alpha_mask,
                out_w,
                out_h,
                &stage_dir.join(&mask_name),
            )
            .map_err(|e| (ExportError::WriteFailed, e))?;
            accepted_spans.push((c0, c1, word_name, mask_name));
            last_end_sec = c1;
        }

        depth_hero_spans_rendered = accepted_spans.len();
        if accepted_spans.is_empty() && !active_cues.is_empty() {
            export_warnings.push(
                "Depth Hero (`cap.depth_hero`) fell back to standard foreground captions on all cues because the speaker matte did not fall inside the 15%–78% behind-subject occlusion window (try Smart 9:16 reframing or a slightly wider framing so the hero word can peek cleanly behind the speaker's head/shoulders)."
                    .into(),
            );
        }
        if !accepted_spans.is_empty() {
            let clear_word_name = "depth-hero-clear-word.pam";
            let clear_mask_name = "depth-hero-clear-mask.pam";
            let clear_rgba = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
            write_rgba_pam(&stage_dir.join(clear_word_name), out_w, out_h, &clear_rgba).map_err(
                |_| {
                    (
                        ExportError::WriteFailed,
                        "Failed writing clear word PAM".into(),
                    )
                },
            )?;
            let zero_mask = vec![0u8; (out_w as usize) * (out_h as usize)];
            write_grayscale_alpha_as_rgba_pam(
                &zero_mask,
                out_w,
                out_h,
                &stage_dir.join(clear_mask_name),
            )
            .map_err(|e| (ExportError::WriteFailed, e))?;

            let mut words_script = String::from("ffconcat version 1.0\n");
            let mut masks_script = String::from("ffconcat version 1.0\n");
            let mut cursor = 0.0f64;
            for (c0, c1, word_name, mask_name) in &accepted_spans {
                let gap = *c0 - cursor;
                if gap > 1e-4 {
                    let _ = writeln!(
                        words_script,
                        "file '{clear_word_name}'\noption framerate {fps_expr}\nduration {gap:.9}"
                    );
                    let _ = writeln!(
                        masks_script,
                        "file '{clear_mask_name}'\noption framerate {fps_expr}\nduration {gap:.9}"
                    );
                }
                let span_dur = (*c1 - *c0).max(1e-4);
                let _ = writeln!(
                    words_script,
                    "file '{word_name}'\noption framerate {fps_expr}\nduration {span_dur:.9}"
                );
                let _ = writeln!(
                    masks_script,
                    "file '{mask_name}'\noption framerate {fps_expr}\nduration {span_dur:.9}"
                );
                cursor = *c1;
            }
            let tail = (exported_duration_sec - cursor).max(1.0 / target_fps);
            let _ = writeln!(
                words_script,
                "file '{clear_word_name}'\noption framerate {fps_expr}\nduration {tail:.9}\nfile '{clear_word_name}'\noption framerate {fps_expr}"
            );
            let _ = writeln!(
                masks_script,
                "file '{clear_mask_name}'\noption framerate {fps_expr}\nduration {tail:.9}\nfile '{clear_mask_name}'\noption framerate {fps_expr}"
            );

            let words_ff = stage_dir.join("depth-hero-words.ffconcat");
            let masks_ff = stage_dir.join("depth-hero-masks.ffconcat");
            fs::write(&words_ff, words_script.as_bytes())
                .map_err(|e| (ExportError::WriteFailed, e.to_string()))?;
            fs::write(&masks_ff, masks_script.as_bytes())
                .map_err(|e| (ExportError::WriteFailed, e.to_string()))?;

            let word_in = depth_hero_input_offset;
            let mask_in = depth_hero_input_offset + 1;
            staged_depth_hero_ffconcats.push(words_ff);
            staged_depth_hero_ffconcats.push(masks_ff);

            filter_parts.push(format!(
                "[{video_stage_label}]split=2[dhbg][dhfg];\
                 [{word_in}:v]fps=fps={fps_expr}:round=near,setpts=PTS-STARTPTS[dhwords];\
                 [dhbg][dhwords]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0[dhmid];\
                 [dhfg]format=rgba[dhfgrgba];\
                 [{mask_in}:v]fps=fps={fps_expr}:round=near,scale={out_w}:{out_h},format=gray,setpts=PTS-STARTPTS[dhmask];\
                 [dhfgrgba][dhmask]alphamerge[dhfgcut];\
                 [dhmid][dhfgcut]overlay=0:0:format=auto:alpha=straight:eof_action=pass:repeatlast=0,format=yuv420p[dhout]"
            ));
            video_stage_label = "dhout".to_owned();
        }
    }

    let text_matte_input_offset = depth_hero_input_offset + staged_depth_hero_ffconcats.len();
    let mut staged_text_mattes: Vec<PathBuf> = Vec::new();

    // Composite V4 anchored / `GraphicAsset`-linked `MediaOverlay` placements on the post-`xfade`
    // sequence clock (`GFX-03`, §8): honors `TranscriptWord`/`SourceTime` ripple shifts, `AnchorCut`
    // muting, `SequenceInstance` clip reorders, cross-clip spans, and crisp `1.0x` graphic playback over V1 speed ramps!
    let mut v4_overlays: Vec<(usize, &crate::model::overlay::MediaOverlay)> = render_plan
        .overlays
        .iter()
        .enumerate()
        .filter(|(_, o)| o.uses_post_xfade_sequence_clock() && !o.asset_path.trim().is_empty())
        .collect();
    v4_overlays.sort_by_key(|(o_idx, o)| (o.track_index, o.z_index, *o_idx));
    for (o_idx, ovl) in v4_overlays {
        let resolved = ovl.resolve_edited_window_ms(&doc.project, &doc.cuts, &doc.words);
        if resolved.status == crate::model::overlay::ResolvedOverlayStatus::AnchorCut {
            continue;
        }
        let s0 = (video_body_start_sec + (resolved.start_ms as f64 / 1000.0))
            .clamp(0.0, exported_duration_sec);
        let s1 = (video_body_start_sec + (resolved.end_ms as f64 / 1000.0))
            .clamp(s0, exported_duration_sec);
        let play_dur = s1 - s0;
        if play_dur <= 0.02 {
            continue;
        }

        let in_idx = first_overlay + o_idx;
        let base_w = ovl.width * f64::from(out_w);
        let base_h = ovl.height * f64::from(out_h);
        let cx = ovl.x * f64::from(out_w) + 0.5 * base_w;
        let cy = ovl.y * f64::from(out_h) + 0.5 * base_h;
        let eff_scale = if ovl.scale.is_finite() {
            ovl.scale.clamp(0.05, 4.0)
        } else {
            1.0
        };
        let w = (base_w * eff_scale).round().max(1.0);
        let h = (base_h * eff_scale).round().max(1.0);
        let x = (cx - 0.5 * w).round();
        let y = (cy - 0.5 * h).round();
        let trim_in_sec = resolved.effective_source_in_ms as f64 / 1000.0;
        let has_rotation = ovl.rotation_deg.is_finite() && ovl.rotation_deg.abs() > 1e-3;
        let rotate_stage = if has_rotation {
            let rad = ovl.rotation_deg.to_radians();
            format!(
                ",rotate={rad:.6}:ow='rotw({rad:.6})':oh='roth({rad:.6})':c=0x00000000:bilinear=1"
            )
        } else {
            String::new()
        };

        let mut prep_chain = format!(
            "[{in_idx}:v]setpts=PTS-STARTPTS,fps=fps={fps_expr}:round=near,tpad=stop_mode=clone:stop_duration={:.6},trim=start={trim_in_sec:.6}:duration={play_dur:.6},setpts=PTS-STARTPTS,scale={w}:{h},setsar=1,format=rgba",
            trim_in_sec + play_dur
        );
        if ovl.opacity < 0.9999 {
            prep_chain.push_str(&format!(
                ",colorchannelmixer=aa={:.5}",
                ovl.opacity.clamp(0.0, 1.0)
            ));
        }
        if ovl.fade_ms > 0 {
            let f = (f64::from(ovl.fade_ms) / 1000.0)
                .min(play_dur * 0.5)
                .max(0.01);
            let out_st = (play_dur - f).max(0.0);
            prep_chain.push_str(&format!(
                ",fade=t=in:st=0:d={f:.4}:alpha=1,fade=t=out:st={out_st:.4}:d={f:.4}:alpha=1"
            ));
        }
        let prep_lbl = format!("v4ovl{o_idx}");
        prep_chain.push_str(&format!("{rotate_stage},setpts=PTS+{s0:.6}/TB[{prep_lbl}]"));
        filter_parts.push(prep_chain);

        let mut ovl_matte_in: Option<usize> = None;
        if ovl.behind_subject
            && let Some(&first_src) = ordered_inputs.first()
        {
            let mid_body_sec = ((s0 + s1) * 0.5 - video_body_start_sec).max(0.0);
            let (sample_src, sample_src_sec) = post_xfade_clock
                .as_ref()
                .and_then(|clk| clk.rendered_to_source(mid_body_sec * 1000.0))
                .and_then(|(sid, stime)| {
                    let s = sources.iter().find(|cand| cand.id == sid)?;
                    Some((s, stime.0 as f64 / FLICKS_PER_SECOND as f64))
                })
                .unwrap_or((first_src, mid_body_sec));
            let sid_str = sample_src.id.as_uuid().to_string();
            let reframe_track = render_plan
                .reframe_tracks
                .iter()
                .find(|rt| rt.source_id == sid_str && rt.enabled);
            let vf_chain = build_freeze_scale_pad_chain(
                sample_src,
                out_w,
                out_h,
                reframe_track,
                sample_src_sec * 1000.0,
            );
            let face_hint = detect_projected_face_hint(sample_src, sample_src_sec, reframe_track);
            if let Ok(rgb_frame) =
                crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
                    &sample_src.path,
                    sample_src_sec,
                    out_w,
                    out_h,
                    Some(&vf_chain),
                    &tools.ffmpeg,
                )
                && let Ok(matte) = crate::media::matting_onnx::segment_person_alpha_rgb24(
                    &rgb_frame,
                    out_w,
                    out_h,
                    None,
                    face_hint,
                    &ort_dir_refs_shared,
                )
                && matte.foreground_coverage_ratio > 0.01
            {
                let mask_pam = stage_dir.join(format!("v4ovl-matte-{o_idx}.pam"));
                write_grayscale_alpha_as_rgba_pam(&matte.alpha_mask, out_w, out_h, &mask_pam)
                    .map_err(|e| (ExportError::WriteFailed, e))?;
                let m_in = text_matte_input_offset + staged_text_mattes.len();
                staged_text_mattes.push(mask_pam);
                ovl_matte_in = Some(m_in);
            }
        }

        let (ovl_x, ovl_y) = if has_rotation {
            (
                format!("'({cx:.2})-overlay_w/2'"),
                format!("'({cy:.2})-overlay_h/2'"),
            )
        } else {
            (format!("{x}"), format!("{y}"))
        };
        let out_lbl = format!("v4ovlout{o_idx}");
        if let Some(m_in) = ovl_matte_in {
            filter_parts.push(format!(
                "[{video_stage_label}]split=2[v4bg{o_idx}][v4fg{o_idx}];\
                 [v4bg{o_idx}][{prep_lbl}]overlay=x={ovl_x}:y={ovl_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{s0:.6})*lt(t,{s1:.6})'[v4mid{o_idx}];\
                 [v4fg{o_idx}]format=rgba[v4fgrgba{o_idx}];\
                 [{m_in}:v]fps=fps={fps_expr}:round=near,scale={out_w}:{out_h},format=gray[v4mask{o_idx}];\
                 [v4fgrgba{o_idx}][v4mask{o_idx}]alphamerge[v4fgcut{o_idx}];\
                 [v4mid{o_idx}][v4fgcut{o_idx}]overlay=0:0:format=auto:alpha=straight:eof_action=pass:enable='gte(t,{s0:.6})*lt(t,{s1:.6})',format=yuv420p[{out_lbl}]"
            ));
        } else if ovl.shadow_opacity > 0.0 {
            let padding = (w.min(h) * 0.04).ceil().max(4.0);
            let (sh_x, sh_y) = if has_rotation {
                (
                    format!("'({cx:.2})-overlay_w/2'"),
                    format!("'({cy:.2})-overlay_h/2+{:.2}'", padding * 0.5),
                )
            } else {
                (format!("{}", x - padding), format!("{}", y - padding / 2.0))
            };
            filter_parts.push(format!(
                "[{prep_lbl}]split[v4fgp{o_idx}][v4shp{o_idx}];\
                 [v4shp{o_idx}]pad=iw+{}:ih+{}:{padding}:{padding}:color=black@0,colorchannelmixer=rr=0:gg=0:bb=0:aa={},gblur=sigma={}:planes=8[v4sh{o_idx}];\
                 [{video_stage_label}][v4sh{o_idx}]overlay=x={sh_x}:y={sh_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{s0:.6})*lt(t,{s1:.6})'[v4shbg{o_idx}];\
                 [v4shbg{o_idx}][v4fgp{o_idx}]overlay=x={ovl_x}:y={ovl_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{s0:.6})*lt(t,{s1:.6})',format=yuv420p[{out_lbl}]",
                padding * 2.0,
                padding * 2.0,
                ovl.shadow_opacity,
                padding / 2.0,
            ));
        } else {
            filter_parts.push(format!(
                "[{video_stage_label}][{prep_lbl}]overlay=x={ovl_x}:y={ovl_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{s0:.6})*lt(t,{s1:.6})',format=yuv420p[{out_lbl}]"
            ));
        }
        video_stage_label = out_lbl;
    }

    for (t_i, item) in staged_texts.iter().enumerate() {
        let in_idx = text_input_offset + t_i;
        let shifted = format!("ttpts{t_i}");
        let out_lbl = format!("ttout{t_i}");
        let start = item.start_sec;
        let stop = item.end_sec;

        let mut text_matte_in: Option<usize> = None;
        if item.behind_subject
            && let Some(&first_src) = ordered_inputs.first()
        {
            let mid_body_sec = ((start + stop) * 0.5 - video_body_start_sec).max(0.0);
            let (sample_src, sample_src_sec) = post_xfade_clock
                .as_ref()
                .and_then(|clk| clk.rendered_to_source(mid_body_sec * 1000.0))
                .and_then(|(sid, stime)| {
                    let s = sources.iter().find(|cand| cand.id == sid)?;
                    Some((s, stime.0 as f64 / FLICKS_PER_SECOND as f64))
                })
                .unwrap_or((first_src, mid_body_sec));
            let sid_str = sample_src.id.as_uuid().to_string();
            let reframe_track = render_plan
                .reframe_tracks
                .iter()
                .find(|rt| rt.source_id == sid_str && rt.enabled);
            let vf_chain = build_freeze_scale_pad_chain(
                sample_src,
                out_w,
                out_h,
                reframe_track,
                sample_src_sec * 1000.0,
            );
            let face_hint = detect_projected_face_hint(sample_src, sample_src_sec, reframe_track);
            if let Ok(rgb_frame) =
                crate::media::matting_onnx::extract_rgb24_frame_at_sec_with_filter(
                    &sample_src.path,
                    sample_src_sec,
                    out_w,
                    out_h,
                    Some(&vf_chain),
                    &tools.ffmpeg,
                )
                && let Ok(matte) = crate::media::matting_onnx::segment_person_alpha_rgb24(
                    &rgb_frame,
                    out_w,
                    out_h,
                    None,
                    face_hint,
                    &ort_dir_refs_shared,
                )
                && matte.foreground_coverage_ratio > 0.01
            {
                let mask_pam = stage_dir.join(format!("text-matte-{t_i}.pam"));
                write_grayscale_alpha_as_rgba_pam(&matte.alpha_mask, out_w, out_h, &mask_pam)
                    .map_err(|e| (ExportError::WriteFailed, e))?;
                let m_in = text_matte_input_offset + staged_text_mattes.len();
                staged_text_mattes.push(mask_pam);
                text_matte_in = Some(m_in);
            }
        }

        let text_src_lbl = if item.is_ffconcat {
            filter_parts.push(format!(
                "[{in_idx}:v]setpts=PTS-STARTPTS+{start:.6}/TB[{shifted}]"
            ));
            shifted
        } else {
            format!("{in_idx}:v")
        };
        let repeat_flag = if item.is_ffconcat {
            ":repeatlast=0"
        } else {
            ""
        };

        if let Some(m_in) = text_matte_in {
            filter_parts.push(format!(
                "[{video_stage_label}]split=2[ttbg{t_i}][ttfg{t_i}];\
                 [ttbg{t_i}][{text_src_lbl}]overlay=0:0:format=auto:alpha=straight:eof_action=pass{repeat_flag}:enable='gte(t,{start:.6})*lt(t,{stop:.6})'[ttmid{t_i}];\
                 [ttfg{t_i}]format=rgba[ttfgrgba{t_i}];\
                 [{m_in}:v]fps=fps={fps_expr}:round=near,scale={out_w}:{out_h},format=gray[ttmask{t_i}];\
                 [ttfgrgba{t_i}][ttmask{t_i}]alphamerge[ttfgcut{t_i}];\
                 [ttmid{t_i}][ttfgcut{t_i}]overlay=0:0:format=auto:alpha=straight:eof_action=pass:enable='gte(t,{start:.6})*lt(t,{stop:.6})',format=yuv420p[{out_lbl}]"
            ));
        } else {
            filter_parts.push(format!(
                "[{video_stage_label}][{text_src_lbl}]overlay=0:0:format=auto:alpha=straight:eof_action=pass{repeat_flag}:enable='gte(t,{start:.6})*lt(t,{stop:.6})',format=yuv420p[{out_lbl}]"
            ));
        }
        video_stage_label = out_lbl;
    }

    // Burn in `captions.ass` via `libass` + bundled `SIL OFL-1.1` / `Noto` fontsdir
    let final_video_label = if let Some(ref ass_path) = burn_ass_path {
        let out_lbl = "vout".to_owned();
        if let Some(fonts_dir) = libass_fonts_dir() {
            filter_parts.push(format!(
                "[{video_stage_label}]ass=filename='{}':fontsdir='{}',format=yuv420p[{out_lbl}]",
                escape_ffmpeg_filter_path(ass_path),
                escape_ffmpeg_filter_path(&fonts_dir),
            ));
        } else {
            filter_parts.push(format!(
                "[{video_stage_label}]ass=filename='{}',format=yuv420p[{out_lbl}]",
                escape_ffmpeg_filter_path(ass_path),
            ));
        }
        out_lbl
    } else {
        video_stage_label
    };

    // Build 1:1 primary + slate/freeze + overlay + music + A2 audio filtergraph aligned with `all_video_labels`
    let mut audio_slices: Vec<AudioSlice> = Vec::with_capacity(all_video_labels.len());
    for (s_idx, slate) in start_slates.iter().enumerate() {
        let dur_sec = (f64::from(slate.duration_ms) / 1000.0).max(0.3);
        let dur_flk = (dur_sec * FLICKS_PER_SECOND as f64).round() as i64;
        audio_slices.push(AudioSlice {
            source: format!("__slate_start_{s_idx}"),
            input: 0,
            start: 0,
            end: dur_flk.max(1),
            primary: None,
            system: None,
        });
    }
    for (idx, t_seg) in timeline_segments.iter().enumerate() {
        match t_seg {
            TimelineSegment::Video(seg) => {
                if let Some(&in_idx) = input_index.get(&seg.source_id) {
                    let (primary, system) = audio_stems
                        .get(&seg.source_id)
                        .copied()
                        .unwrap_or((None, None));
                    audio_slices.push(AudioSlice {
                        source: seg.source_id.clone(),
                        input: in_idx as u32,
                        start: seg.start_flicks,
                        end: seg.end_flicks,
                        primary,
                        system,
                    });
                }
            }
            TimelineSegment::InlineFreeze {
                source_id,
                duration_ms,
                ..
            } => {
                if let Some(&in_idx) = input_index.get(source_id) {
                    let dur_sec = (f64::from(*duration_ms) / 1000.0).max(0.2);
                    let dur_flk = (dur_sec * FLICKS_PER_SECOND as f64).round() as i64;
                    audio_slices.push(AudioSlice {
                        source: format!("__inline_freeze_{idx}"),
                        input: in_idx as u32,
                        start: 0,
                        end: dur_flk.max(1),
                        primary: None,
                        system: None,
                    });
                }
            }
        }
    }
    for (f_idx, hold) in end_freezes.iter().enumerate() {
        let dur_sec = (f64::from(hold.duration_ms) / 1000.0).max(0.2);
        let dur_flk = (dur_sec * FLICKS_PER_SECOND as f64).round() as i64;
        audio_slices.push(AudioSlice {
            source: format!("__end_freeze_{f_idx}"),
            input: 0,
            start: 0,
            end: dur_flk.max(1),
            primary: None,
            system: None,
        });
    }
    for (s_idx, slate) in end_slates.iter().enumerate() {
        let dur_sec = (f64::from(slate.duration_ms) / 1000.0).max(0.3);
        let dur_flk = (dur_sec * FLICKS_PER_SECOND as f64).round() as i64;
        audio_slices.push(AudioSlice {
            source: format!("__slate_end_{s_idx}"),
            input: 0,
            start: 0,
            end: dur_flk.max(1),
            primary: None,
            system: None,
        });
    }

    // 3-Bus `48 kHz` `fltp` Mastering Graph (`CRE-04` & `CRE-06`):
    //   Bus 1 (`Dialogue` + audible V2/V3 video overlays + legacy music_track, zero pre-mix loudnorm)
    //   Bus 2 (`A1 Music` with 40 Hz lo-cut, loop/clip `acrossfade`, `atempo`, FX presets & speech ducking)
    //   Bus 3 (`A2 SFX` with pre-zero `trim_in`, `atempo`, FX presets & per-SFX `under_voiceover_db` speech masking)
    //   -> 32-bit float sum -> Single-Stage Master (`-14.0 LUFS` linear 2-pass + `-1.0 dBTP` brickwall `alimiter`).
    let overlay_audio_indices: Vec<u32> = render_plan
        .audible_overlays(all_kept.clone())
        .into_iter()
        .filter(|&i| {
            staged_overlays
                .get(i as usize)
                .and_then(|(_, p, is_still)| (!*is_still).then_some(p.as_ref())?)
                .is_some_and(|p| p.audio_codec.is_some())
        })
        .collect();

    let target_audio_dur = exported_duration_sec.max(0.05);
    let fmt_norm = "aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo";
    let mut audio_filter_parts: Vec<String> = Vec::new();

    let mut bus1_dialogue_label: Option<String> = None;
    if !audio_slices.is_empty() {
        let audio_graph = render_plan
            .timeline_audio_three_bus_base(
                audio_slices,
                overlay_audio_indices,
                first_overlay as u32,
                music_input_idx as u32,
                (!wet_stems_map.is_empty()).then_some(&wet_stems_map),
            )
            .map_err(|e| (e.clone(), e.to_string()))?;
        audio_filter_parts.extend(audio_graph.filters);
        if let Some(base) = audio_graph.output {
            audio_filter_parts.push(format!(
                "[{base}]{fmt_norm},asetpts=PTS-STARTPTS,apad,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[abus1_dialogue]"
            ));
            bus1_dialogue_label = Some("abus1_dialogue".into());
        }
    }

    // `RenderedTimelineClock` already accounts for `SlatePosition::Start`, `ClipSpeedSegment`, and `xfade` overlaps
    let speech_spans = render_plan.edited_speech_spans();
    let mut has_music_bus_program = music_spec.is_some();

    let premaster_audio_label: Option<String> = if active_a2.is_empty() {
        bus1_dialogue_label.clone()
    } else {
        struct PreparedBusClip<'a> {
            idx: usize,
            res: &'a crate::model::audio_mix::ResolvedAudioClip,
            path: &'a Path,
            is_sfx: bool,
            start_sec: f64,
            end_sec: f64,
            dur_sec: f64,
            plan: super::movie::audio::A2ClipDuckingPlan,
            needs_sidechain: bool,
        }

        let mut prepared = Vec::new();
        for (a_idx, (res, a2_path)) in active_a2.iter().enumerate() {
            let raw_start = res.resolved_start_flicks as f64 / FLICKS_PER_SECOND as f64;
            let raw_end = res.resolved_end_flicks as f64 / FLICKS_PER_SECOND as f64;
            let start_sec = raw_start.clamp(0.0, exported_duration_sec);
            let end_sec = raw_end.clamp(start_sec, exported_duration_sec);
            let dur_sec = end_sec - start_sec;
            if dur_sec <= 0.015 {
                continue;
            }
            let is_sfx = res.clip.kind == crate::audio::library::AudioClipKind::Sfx;
            if !is_sfx {
                has_music_bus_program = true;
            }
            let plan = if is_sfx {
                plan_sfx_voiceover_ducking(
                    start_sec,
                    end_sec,
                    res.clip.gain_db,
                    res.clip.effective_under_voiceover_db(),
                    res.clip.fade_in_ms,
                    res.clip.fade_out_ms,
                    speech_spans.clone(),
                )
            } else {
                plan_a2_clip_ducking(
                    start_sec,
                    end_sec,
                    res.clip.gain_db,
                    res.clip.ducking_db,
                    res.clip.fade_in_ms,
                    res.clip.fade_out_ms,
                    false,
                    speech_spans.clone(),
                )
            };
            let needs_sidechain = !is_sfx
                && res.clip.ducking_db < -0.05
                && bus1_dialogue_label.is_some()
                && !plan.has_speech_ducking;
            prepared.push(PreparedBusClip {
                idx: a_idx,
                res,
                path: a2_path,
                is_sfx,
                start_sec,
                end_sec,
                dur_sec,
                plan,
                needs_sidechain,
            });
        }

        // Partition Music (Bus 2) vs SFX (Bus 3), sort Music chronologically, and pre-group
        // consecutive `acrossfade` chains so sidechain `asplit` count matches consumed feeds 1:1.
        let (sfx_items, mut music_items): (Vec<PreparedBusClip<'_>>, Vec<PreparedBusClip<'_>>) =
            prepared.into_iter().partition(|p| p.is_sfx);
        music_items.sort_by(|a, b| {
            a.start_sec
                .total_cmp(&b.start_sec)
                .then_with(|| a.idx.cmp(&b.idx))
        });

        struct MusicGroupPlan {
            start_idx: usize,
            end_idx: usize,
            group_duck_plan: Option<crate::export::movie::audio::A2ClipDuckingPlan>,
            needs_sidechain: bool,
        }
        let mut music_groups: Vec<MusicGroupPlan> = Vec::new();
        let mut g_cursor = 0usize;
        while g_cursor < music_items.len() {
            let mut group_end = g_cursor + 1;
            while group_end < music_items.len() {
                let prev = &music_items[group_end - 1];
                let curr = &music_items[group_end];
                let xf_sec = f64::from(curr.res.clip.crossfade_prev_ms) / 1000.0;
                if curr.res.clip.crossfade_prev_ms >= 50
                    && curr.start_sec <= prev.end_sec + 0.05
                    && curr.start_sec + 0.05 >= prev.end_sec - xf_sec
                    && prev.dur_sec > xf_sec * 1.2
                    && curr.dur_sec > xf_sec * 1.2
                {
                    group_end += 1;
                } else {
                    break;
                }
            }
            if group_end == g_cursor + 1 {
                let needs_sc = music_items[g_cursor].needs_sidechain;
                music_groups.push(MusicGroupPlan {
                    start_idx: g_cursor,
                    end_idx: group_end,
                    group_duck_plan: None,
                    needs_sidechain: needs_sc,
                });
            } else {
                let first = &music_items[g_cursor];
                let group_end_sec = music_items[group_end - 1].end_sec;
                let group_plan = plan_a2_clip_ducking(
                    first.start_sec,
                    group_end_sec,
                    0.0,
                    first.res.clip.ducking_db,
                    first.res.clip.fade_in_ms,
                    music_items[group_end - 1].res.clip.fade_out_ms,
                    false,
                    speech_spans.clone(),
                );
                let needs_sc = first.res.clip.ducking_db < -0.05
                    && bus1_dialogue_label.is_some()
                    && !group_plan.has_speech_ducking;
                music_groups.push(MusicGroupPlan {
                    start_idx: g_cursor,
                    end_idx: group_end,
                    group_duck_plan: Some(group_plan),
                    needs_sidechain: needs_sc,
                });
            }
            g_cursor = group_end;
        }

        let mut bus1_mix_feed: Option<String> = None;
        let mut sc_feeds: Vec<String> = Vec::new();
        if let Some(ref base) = bus1_dialogue_label {
            let sc_count = music_groups.iter().filter(|g| g.needs_sidechain).count();
            if sc_count > 0 {
                let mut splits = vec!["[abus1_mix]".to_owned()];
                for s in 0..sc_count {
                    let lbl = format!("abus1_sc{s}");
                    splits.push(format!("[{lbl}]"));
                    sc_feeds.push(lbl);
                }
                audio_filter_parts.push(format!(
                    "[{base}]asplit={}{}",
                    1 + sc_count,
                    splits.join("")
                ));
                bus1_mix_feed = Some("abus1_mix".into());
            } else {
                bus1_mix_feed = Some(base.clone());
            }
        }

        let mut music_bus_streams: Vec<String> = Vec::new();
        let mut sfx_bus_streams: Vec<String> = Vec::new();
        let mut sc_cursor = 0usize;

        // Helper to build a single trimmed/rate-stretched/FX-processed clip body `[<lbl_prefix>{idx}]`
        let build_clip_body = |item: &PreparedBusClip<'_>,
                               extra_tail_sec: f64,
                               apply_gain_and_fades: bool,
                               parts: &mut Vec<String>|
         -> String {
            let in_pos = a2_input_offset + item.idx;
            let rate = item.res.clip.rate.clamp(0.5, 2.0);
            let offset_sec =
                (item.res.effective_source_offset_flicks.max(0) as f64) / FLICKS_PER_SECOND as f64;
            let target_clip_dur = (item.dur_sec + extra_tail_sec).max(0.015);
            let raw_trim_dur = target_clip_dur * rate;
            let loop_xf_sec = if !item.is_sfx
                && item.res.clip.loop_to_fit
                && item.res.clip.crossfade_prev_ms >= 50
            {
                (f64::from(item.res.clip.crossfade_prev_ms) / 1000.0).min(4.0)
            } else {
                0.0
            };
            let probed_file_dur_sec = if loop_xf_sec >= 0.05 {
                tools
                    .probe_asset(item.path)
                    .ok()
                    .and_then(|pa| pa.duration_flicks)
                    .map(|df| df as f64 / FLICKS_PER_SECOND as f64)
                    .unwrap_or(0.0)
            } else {
                0.0
            };

            let pre_lbl = if loop_xf_sec >= 0.05
                && probed_file_dur_sec > offset_sec + 2.5 * loop_xf_sec
                && raw_trim_dur > (probed_file_dur_sec - offset_sec) + 0.05
            {
                // Seamless `acrossfade` loop wrap across N iterations (`CRE-04`)
                let first_cycle_len = (probed_file_dur_sec - offset_sec).max(loop_xf_sec * 2.2);
                let step_advance = (probed_file_dur_sec - loop_xf_sec).max(0.25);
                let needed_after_first = (raw_trim_dur - first_cycle_len).max(0.0);
                let extra_cycles =
                    ((needed_after_first / step_advance).ceil() as usize).clamp(1, 16);
                let total_cycles = 1 + extra_cycles;
                let split_outs: String = (0..total_cycles)
                    .map(|c| format!("[aloopsp{}_{c}]", item.idx))
                    .collect();
                parts.push(format!(
                    "[{in_pos}:a]{fmt_norm},asplit={total_cycles}{split_outs}"
                ));
                let mut cur_loop = format!("alooptr{}_0", item.idx);
                parts.push(format!(
                    "[aloopsp{}_0]atrim=start={offset_sec:.6}:end={probed_file_dur_sec:.6},asetpts=PTS-STARTPTS[{cur_loop}]",
                    item.idx
                ));
                for c in 1..total_cycles {
                    let cyc_lbl = format!("aloopcyc{}_{c}", item.idx);
                    let next_loop = format!("alooptr{}_{c}", item.idx);
                    parts.push(format!(
                        "[aloopsp{}_{c}]atrim=start=0:end={probed_file_dur_sec:.6},asetpts=PTS-STARTPTS[{cyc_lbl}]",
                        item.idx
                    ));
                    parts.push(format!(
                        "[{cur_loop}][{cyc_lbl}]acrossfade=d={loop_xf_sec:.4}:c1=tri:c2=tri[{next_loop}]"
                    ));
                    cur_loop = next_loop;
                }
                let out_pre = format!("apre{}", item.idx);
                parts.push(format!(
                    "[{cur_loop}]apad,atrim=duration={raw_trim_dur:.6},asetpts=PTS-STARTPTS[{out_pre}]"
                ));
                out_pre
            } else {
                let mut chain = format!("[{in_pos}:a]{fmt_norm}");
                if item.res.clip.loop_to_fit {
                    chain.push_str(",aloop=loop=-1:size=2097152");
                } else {
                    chain.push_str(",apad");
                }
                let out_pre = format!("apre{}", item.idx);
                let _ = write!(
                    chain,
                    ",atrim=start={offset_sec:.6}:duration={raw_trim_dur:.6},asetpts=PTS-STARTPTS[{out_pre}]"
                );
                parts.push(chain);
                out_pre
            };

            let mut chain = format!("[{pre_lbl}]");
            let mut post_ops: Vec<String> = Vec::new();
            let atempo = build_chained_atempo_filter(rate);
            if !atempo.is_empty() {
                post_ops.push(atempo);
                post_ops.push(format!(
                    "apad,atrim=duration={target_clip_dur:.6},asetpts=PTS-STARTPTS"
                ));
            }
            if !item.is_sfx {
                post_ops.push("highpass=f=40".into());
            }
            if let Some(fx) = item.res.clip.effect_preset.build_ffmpeg_filter() {
                post_ops.push(fx.to_owned());
            }
            if apply_gain_and_fades {
                let fade_in_sec =
                    (f64::from(item.res.clip.fade_in_ms) / 1000.0).min(target_clip_dur * 0.45);
                let fade_out_sec =
                    (f64::from(item.res.clip.fade_out_ms) / 1000.0).min(target_clip_dur * 0.45);
                if fade_in_sec > 0.01 {
                    post_ops.push(format!("afade=t=in:st=0:d={fade_in_sec:.6}"));
                }
                if fade_out_sec > 0.01 {
                    post_ops.push(format!(
                        "afade=t=out:st={:.6}:d={fade_out_sec:.6}",
                        (target_clip_dur - fade_out_sec).max(0.0)
                    ));
                }
                if item.plan.has_speech_ducking {
                    post_ops.push(format!(
                        "volume=eval=frame:volume='{}'",
                        item.plan.ffmpeg_volume_expr
                    ));
                } else {
                    post_ops.push(format!("volume={:.2}dB", item.res.clip.gain_db));
                }
            } else {
                post_ops.push(format!("volume={:.2}dB", item.res.clip.gain_db));
            }
            post_ops.push(fmt_norm.to_owned());
            let body_lbl = format!("a2body{}", item.idx);
            let _ = write!(chain, "{}[{body_lbl}]", post_ops.join(","));
            parts.push(chain);
            body_lbl
        };

        // Place a clip body onto the `[0 .. target_audio_dur]` timeline
        let place_on_timeline = |body_lbl: &str,
                                 start_sec: f64,
                                 idx_tag: &str,
                                 parts: &mut Vec<String>|
         -> String {
            let placed_lbl = format!("aplaced_{idx_tag}");
            if start_sec > 0.001 {
                let sil_lbl = format!("asil_{idx_tag}");
                parts.push(format!(
                    "anullsrc=r=48000:cl=stereo:d={start_sec:.6},{fmt_norm}[{sil_lbl}]"
                ));
                parts.push(format!(
                        "[{sil_lbl}][{body_lbl}]concat=n=2:v=0:a=1,apad,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[{placed_lbl}]"
                    ));
            } else {
                parts.push(format!(
                        "[{body_lbl}]apad,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[{placed_lbl}]"
                    ));
            }
            placed_lbl
        };

        // Bus 2 (`A1 Music`): emit single music beds or consecutive `acrossfade` groups,
        // consuming sidechain feeds 1:1 with `music_groups.iter().filter(|g| g.needs_sidechain)`.
        let attach_sidechain_duck = |placed: String,
                                     ducking_db: f64,
                                     tag: &str,
                                     sc_feed: &str,
                                     parts: &mut Vec<String>|
         -> String {
            let dry = 10_f64.powf(ducking_db / 20.0);
            let wet = (1.0 - dry).max(0.0);
            let dry_l = format!("a2dry_{tag}");
            let wet_l = format!("a2wet_{tag}");
            let cmp_l = format!("a2cmp_{tag}");
            let duck_l = format!("a2duck_{tag}");
            parts.push(format!("[{placed}]asplit=2[{dry_l}][{wet_l}]"));
            parts.push(format!(
                    "[{wet_l}][{sc_feed}]sidechaincompress=threshold=0.02:ratio=12:attack=25:release=280[{cmp_l}]"
                ));
            parts.push(format!(
                    "[{dry_l}][{cmp_l}]amix=inputs=2:duration=first:dropout_transition=0:weights='{dry:.5} {wet:.5}':normalize=0,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[{duck_l}]"
                ));
            duck_l
        };

        for grp in &music_groups {
            let m_cursor = grp.start_idx;
            let group_end = grp.end_idx;
            if group_end == m_cursor + 1 {
                let item = &music_items[m_cursor];
                let body = build_clip_body(item, 0.0, true, &mut audio_filter_parts);
                let placed = place_on_timeline(
                    &body,
                    item.start_sec,
                    &format!("m{}", item.idx),
                    &mut audio_filter_parts,
                );
                if grp.needs_sidechain && sc_cursor < sc_feeds.len() {
                    let sc_feed = &sc_feeds[sc_cursor];
                    sc_cursor += 1;
                    music_bus_streams.push(attach_sidechain_duck(
                        placed,
                        item.res.clip.ducking_db,
                        &format!("{}", item.idx),
                        sc_feed,
                        &mut audio_filter_parts,
                    ));
                } else {
                    music_bus_streams.push(placed);
                }
            } else {
                // Consecutive Music clips chained via real FFmpeg `acrossfade`!
                let first = &music_items[m_cursor];
                let next_xf = (f64::from(music_items[m_cursor + 1].res.clip.crossfade_prev_ms)
                    / 1000.0)
                    .min(first.dur_sec * 0.45);
                let extra0 = (next_xf
                    - (first.end_sec - music_items[m_cursor + 1].start_sec).max(0.0))
                .max(0.0);
                let mut cur_chain_lbl =
                    build_clip_body(first, extra0, false, &mut audio_filter_parts);
                for g_i in (m_cursor + 1)..group_end {
                    let curr = &music_items[g_i];
                    let prev = &music_items[g_i - 1];
                    let xf_sec = (f64::from(curr.res.clip.crossfade_prev_ms) / 1000.0)
                        .min(prev.dur_sec * 0.45)
                        .min(curr.dur_sec * 0.45)
                        .max(0.05);
                    let extra_next = if g_i + 1 < group_end {
                        let nxt = &music_items[g_i + 1];
                        let nxt_xf = (f64::from(nxt.res.clip.crossfade_prev_ms) / 1000.0)
                            .min(curr.dur_sec * 0.45);
                        (nxt_xf - (curr.end_sec - nxt.start_sec).max(0.0)).max(0.0)
                    } else {
                        0.0
                    };
                    let next_body =
                        build_clip_body(curr, extra_next, false, &mut audio_filter_parts);
                    let xf_out = format!("amxf_{}_{}", m_cursor, g_i);
                    audio_filter_parts.push(format!(
                        "[{cur_chain_lbl}][{next_body}]acrossfade=d={xf_sec:.4}:c1=tri:c2=tri[{xf_out}]"
                    ));
                    cur_chain_lbl = xf_out;
                }
                let group_end_sec = music_items[group_end - 1].end_sec;
                let group_dur = (group_end_sec - first.start_sec).max(0.05);
                let fin = (f64::from(first.res.clip.fade_in_ms) / 1000.0).min(group_dur * 0.45);
                let fout = (f64::from(music_items[group_end - 1].res.clip.fade_out_ms) / 1000.0)
                    .min(group_dur * 0.45);
                let mut grp_ops = vec![format!(
                    "apad,atrim=duration={group_dur:.6},asetpts=PTS-STARTPTS"
                )];
                if fin > 0.01 {
                    grp_ops.push(format!("afade=t=in:st=0:d={fin:.6}"));
                }
                if fout > 0.01 {
                    grp_ops.push(format!(
                        "afade=t=out:st={:.6}:d={fout:.6}",
                        (group_dur - fout).max(0.0)
                    ));
                }
                if let Some(ref group_plan) = grp.group_duck_plan
                    && group_plan.has_speech_ducking
                {
                    grp_ops.push(format!(
                        "volume=eval=frame:volume='{}'",
                        group_plan.ffmpeg_volume_expr
                    ));
                }
                let grp_shaped = format!("amgrp_{m_cursor}");
                audio_filter_parts.push(format!(
                    "[{cur_chain_lbl}]{}[{grp_shaped}]",
                    grp_ops.join(",")
                ));
                let placed = place_on_timeline(
                    &grp_shaped,
                    first.start_sec,
                    &format!("mgrp{m_cursor}"),
                    &mut audio_filter_parts,
                );
                if grp.needs_sidechain && sc_cursor < sc_feeds.len() {
                    let sc_feed = &sc_feeds[sc_cursor];
                    sc_cursor += 1;
                    music_bus_streams.push(attach_sidechain_duck(
                        placed,
                        first.res.clip.ducking_db,
                        &format!("grp{m_cursor}"),
                        sc_feed,
                        &mut audio_filter_parts,
                    ));
                } else {
                    music_bus_streams.push(placed);
                }
            }
        }

        // Bus 3 (`A2 SFX`): rate-stretch (`atempo`), FX presets & per-SFX `under_voiceover_db` speech protection
        for item in &sfx_items {
            let body = build_clip_body(item, 0.0, true, &mut audio_filter_parts);
            let placed = place_on_timeline(
                &body,
                item.start_sec,
                &format!("s{}", item.idx),
                &mut audio_filter_parts,
            );
            sfx_bus_streams.push(placed);
        }

        let bus2_music_label: Option<String> = if music_bus_streams.is_empty() {
            None
        } else if music_bus_streams.len() == 1 {
            Some(music_bus_streams.remove(0))
        } else {
            let ins: String = music_bus_streams.iter().map(|l| format!("[{l}]")).collect();
            audio_filter_parts.push(format!(
                "{ins}amix=inputs={}:duration=first:dropout_transition=0:normalize=0,{fmt_norm},atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[abus2_music]",
                music_bus_streams.len()
            ));
            Some("abus2_music".into())
        };

        let bus3_sfx_label: Option<String> = if sfx_bus_streams.is_empty() {
            None
        } else if sfx_bus_streams.len() == 1 {
            Some(sfx_bus_streams.remove(0))
        } else {
            let ins: String = sfx_bus_streams.iter().map(|l| format!("[{l}]")).collect();
            audio_filter_parts.push(format!(
                "{ins}amix=inputs={}:duration=first:dropout_transition=0:normalize=0,{fmt_norm},atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[abus3_sfx]",
                sfx_bus_streams.len()
            ));
            Some("abus3_sfx".into())
        };

        let active_buses: Vec<String> = [bus1_mix_feed, bus2_music_label, bus3_sfx_label]
            .into_iter()
            .flatten()
            .collect();
        if active_buses.is_empty() {
            None
        } else if active_buses.len() == 1 {
            Some(active_buses[0].clone())
        } else {
            let bus_ins: String = active_buses.iter().map(|l| format!("[{l}]")).collect();
            audio_filter_parts.push(format!(
                "{bus_ins}amix=inputs={}:duration=first:dropout_transition=0:normalize=0,{fmt_norm},atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[apremaster]",
                active_buses.len()
            ));
            Some("apremaster".into())
        }
    };

    // Single-Stage Master Bus (`-14.0 LUFS` linear 2-pass + `-1.0 dBTP` brickwall `alimiter`, zero double-`loudnorm`)
    let is_fast_proxy = is_sample
        || matches!(
            resolution,
            ExportResolutionOption::Vertical540 | ExportResolutionOption::Horizontal540
        );
    let target_lufs = if render_plan.voice.is_active() {
        render_plan.voice.target_lufs.clamp(-24.0, -10.0)
    } else {
        -14.0
    };
    let tp_dbtp = if render_plan.voice.is_active() {
        render_plan.voice.true_peak_dbtp.clamp(-3.0, -0.5)
    } else {
        -1.0
    };
    // `-0.08 dB` headroom margin inside `alimiter` ensures 4x-oversampled inter-sample True Peak
    // after lossy AAC encoding stays strictly `<= tp_dbtp` (`<= -1.0 dBTP`).
    let tp_linear = 10_f64.powf((tp_dbtp - 0.08) / 20.0).clamp(0.45, 0.96);

    let want_master_loudnorm = !is_fast_proxy
        && target_audio_dur >= 1.2
        && (render_plan.voice.is_active() || has_music_bus_program);

    let mut master_measurement = None;
    if want_master_loudnorm && let Some(ref pre_lbl) = premaster_audio_label {
        let mut meter_parts = audio_filter_parts.clone();
        meter_parts.push(format!(
            "[{pre_lbl}]loudnorm=I={target_lufs:.1}:TP={tp_dbtp:.1}:LRA=11:print_format=json[amaster_meter]"
        ));
        let meter_path = stage_dir.join("meter.txt");
        fs::write(&meter_path, meter_parts.join(";\n").as_bytes())
            .map_err(|_| (ExportError::WriteFailed, "Failed writing meter.txt.".into()))?;
        let mut m_cmd = Command::new(&tools.ffmpeg);
        m_cmd
            .current_dir(&stage_dir)
            .args(["-nostdin", "-nostats", "-loglevel", "info"]);
        for src in &ordered_inputs {
            m_cmd.arg("-i").arg(&src.path);
        }
        for (ovl_path, probed, is_still) in &staged_overlays {
            for arg in
                build_overlay_ffmpeg_input_args(&tools.ffmpeg, ovl_path, probed.as_ref(), *is_still)
            {
                m_cmd.arg(arg);
            }
        }
        for (sub_path, _) in &embedded_tracks {
            m_cmd.arg("-i").arg(
                sub_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("embed.srt"),
            );
        }
        for (matte_pam, dur_sec) in &seg_matte_pams {
            m_cmd
                .args(["-loop", "1", "-t", &format!("{dur_sec:.6}"), "-i"])
                .arg(matte_pam);
        }
        for manifest in &animation_manifests {
            m_cmd
                .args(["-f", "concat", "-safe", "0", "-i"])
                .arg(manifest);
        }
        if let Some(ref music) = music_spec {
            if music.repeat_to_fit {
                m_cmd.args(["-stream_loop", "-1"]);
            }
            m_cmd.arg("-i").arg(&music.path);
        }
        for (_, a2_path) in &active_a2 {
            m_cmd.arg("-i").arg(a2_path);
        }
        for vi_path in &isolated_voice_inputs {
            m_cmd.arg("-i").arg(vi_path);
        }
        m_cmd.args([
            filtergraph_file_option(&tools.ffmpeg),
            "meter.txt",
            "-vn",
            "-map",
            "[amaster_meter]",
            "-f",
            "null",
            "-",
        ]);
        if let Ok(m_out) = m_cmd.stdin(Stdio::null()).output()
            && m_out.status.success()
        {
            let log_str = String::from_utf8_lossy(&m_out.stderr);
            master_measurement = parse_measurement(&log_str);
        }
    }

    filter_parts.extend(audio_filter_parts);
    let final_audio_label: Option<String> = if let Some(pre_lbl) = premaster_audio_label {
        if let Some(m) = master_measurement
            .filter(|m| m.measured_i.is_finite() && (-42.0..=-4.0).contains(&m.measured_i))
        {
            filter_parts.push(format!(
                "[{pre_lbl}]loudnorm=I={target_lufs:.1}:TP={tp_dbtp:.1}:LRA=11:measured_I={:.2}:measured_LRA={:.2}:measured_TP={:.2}:measured_thresh={:.2}:offset={:.2}:linear=true,{fmt_norm},alimiter=limit={tp_linear:.5}:attack=5:release=50:level=disabled:latency=true,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[amastered]",
                m.measured_i,
                m.measured_lra,
                m.measured_tp,
                m.measured_thresh,
                m.offset,
            ));
            Some("amastered".into())
        } else {
            filter_parts.push(format!(
                "[{pre_lbl}]alimiter=limit={tp_linear:.5}:attack=5:release=50:level=disabled:latency=true,atrim=duration={target_audio_dur:.6},asetpts=PTS-STARTPTS[amastered]"
            ));
            Some("amastered".into())
        }
    } else {
        None
    };

    let filter_file = stage_dir.join("filter.txt");
    fs::write(&filter_file, filter_parts.join(";\n").as_bytes()).map_err(|_| {
        (
            ExportError::WriteFailed,
            "Failed writing filter.txt.".into(),
        )
    })?;

    // Assemble ordered FFmpeg CLI arguments
    let mut ff_args: Vec<String> = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        "-y".into(),
    ];

    for src in &ordered_inputs {
        ff_args.push("-i".into());
        ff_args.push(src.path.to_string_lossy().into_owned());
    }
    for (ovl_path, probed, is_still) in &staged_overlays {
        ff_args.extend(build_overlay_ffmpeg_input_args(
            &tools.ffmpeg,
            ovl_path,
            probed.as_ref(),
            *is_still,
        ));
    }
    for (sub_path, _) in &embedded_tracks {
        ff_args.push("-i".into());
        ff_args.push(
            sub_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("embed.srt")
                .to_owned(),
        );
    }
    for (matte_pam, dur_sec) in &seg_matte_pams {
        ff_args.extend([
            "-loop".into(),
            "1".into(),
            "-t".into(),
            format!("{dur_sec:.6}"),
            "-i".into(),
            matte_pam.to_string_lossy().into_owned(),
        ]);
    }
    for manifest in &animation_manifests {
        ff_args.extend([
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            manifest.clone(),
        ]);
    }
    if let Some(ref music) = music_spec {
        if music.repeat_to_fit {
            ff_args.extend(["-stream_loop".into(), "-1".into()]);
        }
        ff_args.push("-i".into());
        ff_args.push(music.path.clone());
    }
    for (_, a2_path) in &active_a2 {
        ff_args.push("-i".into());
        ff_args.push(a2_path.to_string_lossy().into_owned());
    }
    for vi_path in &isolated_voice_inputs {
        ff_args.push("-i".into());
        ff_args.push(vi_path.to_string_lossy().into_owned());
    }
    for (slate_path, dur_sec) in &slate_inputs {
        ff_args.extend([
            "-loop".into(),
            "1".into(),
            "-t".into(),
            format!("{dur_sec:.6}"),
            "-i".into(),
            slate_path.to_string_lossy().into_owned(),
        ]);
    }
    for t_item in &staged_texts {
        if t_item.is_ffconcat {
            ff_args.extend([
                "-f".into(),
                "concat".into(),
                "-safe".into(),
                "0".into(),
                "-i".into(),
                t_item
                    .input_path
                    .file_name()
                    .expect("staged manifest filename")
                    .to_string_lossy()
                    .into_owned(),
            ]);
        } else {
            ff_args.extend([
                "-loop".into(),
                "1".into(),
                "-t".into(),
                format!("{:.6}", exported_duration_sec.max(0.1)),
                "-i".into(),
                t_item.input_path.to_string_lossy().into_owned(),
            ]);
        }
    }
    for (st_path, st_probed, st_is_still) in &staged_stingers {
        ff_args.extend(build_overlay_ffmpeg_input_args(
            &tools.ffmpeg,
            st_path,
            st_probed.as_ref(),
            *st_is_still,
        ));
    }
    for dh_ff in &staged_depth_hero_ffconcats {
        ff_args.extend([
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            dh_ff
                .file_name()
                .expect("staged manifest filename")
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    for tm_pam in &staged_text_mattes {
        ff_args.extend([
            "-loop".into(),
            "1".into(),
            "-t".into(),
            format!("{:.6}", exported_duration_sec.max(0.1)),
            "-i".into(),
            tm_pam.to_string_lossy().into_owned(),
        ]);
    }

    let is_proxy_540 = matches!(
        resolution,
        ExportResolutionOption::Vertical540 | ExportResolutionOption::Horizontal540
    );
    let is_proxy_720 = matches!(
        resolution,
        ExportResolutionOption::Vertical720 | ExportResolutionOption::Horizontal720
    );
    let selected_enc = probe_best_h264_encoder(&tools.ffmpeg);
    let mut enc_tuning = movie_encoder(
        out_w,
        out_h,
        is_vertical,
        is_proxy_540 || is_proxy_720,
        target_fps,
    );
    if is_proxy_540 {
        // `LITE-10`: `540p` fast scrub proxy uses `-g 15` (0.5s GOP) and `2.8 Mbps` bitrate
        enc_tuning.gop = 15;
        enc_tuning.bitrate = 2_800_000;
    }

    ff_args.extend([
        filtergraph_file_option(&tools.ffmpeg).into(),
        "filter.txt".into(),
        "-map".into(),
        format!("[{final_video_label}]"),
    ]);
    if let Some(ref a_lbl) = final_audio_label {
        ff_args.extend(["-map".into(), format!("[{a_lbl}]")]);
    }
    if !is_webm {
        for (idx, (_, lang)) in embedded_tracks.iter().enumerate() {
            ff_args.extend([
                "-map".into(),
                format!("{}:s:0", sub_input_offset + idx),
                format!("-metadata:s:s:{idx}"),
                format!("language={}", iso639_code(lang)),
                format!("-disposition:s:{idx}"),
                if lang == &doc.captions.language {
                    "default".into()
                } else {
                    "0".into()
                },
            ]);
        }
    }

    let used_video_codec = if is_webm {
        ff_args.extend([
            "-c:v".into(),
            "libvpx-vp9".into(),
            "-b:v".into(),
            "2200000".into(),
            "-crf".into(),
            "32".into(),
            "-deadline".into(),
            "realtime".into(),
            "-cpu-used".into(),
            "6".into(),
            "-row-mt".into(),
            "1".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-g".into(),
            if is_proxy_540 {
                "15".into()
            } else {
                enc_tuning.gop.to_string()
            },
            "-color_primaries".into(),
            "bt709".into(),
            "-color_trc".into(),
            "bt709".into(),
            "-colorspace".into(),
            "bt709".into(),
            "-color_range".into(),
            "tv".into(),
        ]);
        "libvpx-vp9".to_owned()
    } else {
        ff_args.extend(["-c:v".into(), selected_enc.codec.clone()]);
        ff_args.extend(selected_enc.extra_args.clone());
        ff_args.extend([
            "-b:v".into(),
            enc_tuning.bitrate.to_string(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-g".into(),
            enc_tuning.gop.to_string(),
            "-color_primaries".into(),
            "bt709".into(),
            "-color_trc".into(),
            "bt709".into(),
            "-colorspace".into(),
            "bt709".into(),
            "-color_range".into(),
            "tv".into(),
        ]);
        if selected_enc.supports_h264_metadata_bsf {
            ff_args.extend([
                "-bsf:v".into(),
                "h264_metadata=colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1:video_full_range_flag=0".into(),
            ]);
        }
        selected_enc.codec.clone()
    };

    if final_audio_label.is_some() {
        if is_webm {
            if ffmpeg_supports_encoder(&tools.ffmpeg, "libopus") {
                ff_args.extend([
                    "-c:a".into(),
                    "libopus".into(),
                    "-b:a".into(),
                    "128k".into(),
                    "-ar".into(),
                    "48000".into(),
                    "-ac".into(),
                    "2".into(),
                ]);
            } else if ffmpeg_supports_encoder(&tools.ffmpeg, "libvorbis") {
                ff_args.extend([
                    "-c:a".into(),
                    "libvorbis".into(),
                    "-b:a".into(),
                    "128k".into(),
                    "-ar".into(),
                    "48000".into(),
                    "-ac".into(),
                    "2".into(),
                ]);
            } else {
                ff_args.extend([
                    "-c:a".into(),
                    "vorbis".into(),
                    "-strict".into(),
                    "-2".into(),
                    "-b:a".into(),
                    "128k".into(),
                    "-ar".into(),
                    "48000".into(),
                    "-ac".into(),
                    "2".into(),
                ]);
            }
        } else {
            ff_args.extend([
                "-c:a".into(),
                "aac".into(),
                "-profile:a".into(),
                "aac_low".into(),
                "-b:a".into(),
                "192k".into(),
                "-ar".into(),
                "48000".into(),
                "-ac".into(),
                "2".into(),
            ]);
        }
    }
    if !is_webm && !embedded_tracks.is_empty() {
        ff_args.extend(["-c:s".into(), "mov_text".into()]);
    }
    let effective_encode_dur = if let Some((w_start, w_end)) = sample_window_sec {
        let dur = (w_end - w_start).max(0.05);
        ff_args.extend([
            "-ss".into(),
            format!("{w_start:.6}"),
            "-t".into(),
            format!("{dur:.6}"),
        ]);
        dur
    } else {
        exported_duration_sec
    };
    let staged_result_name = if is_webm { "result.webm" } else { "result.mp4" };
    if !is_webm {
        ff_args.extend(["-movflags".into(), "+faststart".into()]);
    }
    ff_args.push(staged_result_name.into());

    let run_res = run_ffmpeg_with_progress_and_cancel(
        &tools.ffmpeg,
        &stage_dir,
        &ff_args,
        effective_encode_dur,
        cancel_flag,
        cancel_file,
        progress_file,
    )?;
    if matches!(run_res, ExportRunOutcome::Cancelled) {
        return Ok(ExportRunOutcome::Cancelled);
    }

    let rendered_out = stage_dir.join(staged_result_name);
    if !rendered_out.is_file() {
        return Err((
            ExportError::WriteFailed,
            format!("FFmpeg exited cleanly without producing {staged_result_name}."),
        ));
    }

    let final_path = if is_sample {
        fs::rename(&rendered_out, &request.path).map_err(|e| {
            (
                ExportError::WriteFailed,
                format!("Sample publish failed: {e}"),
            )
        })?;
        request.path.clone()
    } else if is_webm {
        let mut dest = request.path.clone();
        if dest
            .extension()
            .and_then(|e| e.to_str())
            .is_none_or(|e| !e.eq_ignore_ascii_case("webm"))
        {
            dest.set_extension("webm");
        }
        if !request.replace_existing {
            sandbox
                .validate_deliverable_export_path(&dest.to_string_lossy(), true, &source_paths)
                .map_err(|e| match e {
                    crate::tools::security::SecurityError::OverwriteForbidden(_) => {
                        (ExportError::AlreadyExists, e.to_string())
                    }
                    _ => (ExportError::UnsafeDestination, e.to_string()),
                })?;
            for sc in &sidecar_files {
                let sc_dest = dest.with_file_name(&sc.output_name);
                sandbox
                    .validate_deliverable_export_path(
                        &sc_dest.to_string_lossy(),
                        true,
                        &source_paths,
                    )
                    .map_err(|e| match e {
                        crate::tools::security::SecurityError::OverwriteForbidden(_) => {
                            (ExportError::AlreadyExists, e.to_string())
                        }
                        _ => (ExportError::UnsafeDestination, e.to_string()),
                    })?;
            }
        } else {
            for sc in &sidecar_files {
                let sc_dest = dest.with_file_name(&sc.output_name);
                if source_paths.iter().any(|p| p == &sc_dest) {
                    return Err((
                        ExportError::UnsafeDestination,
                        ExportError::UnsafeDestination.to_string(),
                    ));
                }
            }
        }
        for sc in &sidecar_files {
            let sc_dest = dest.with_file_name(&sc.output_name);
            fs::copy(stage_dir.join(&sc.staged_name), &sc_dest).map_err(|e| {
                (
                    ExportError::WriteFailed,
                    format!("Sidecar publish failed: {e}"),
                )
            })?;
        }
        fs::rename(&rendered_out, &dest).map_err(|e| {
            (
                ExportError::WriteFailed,
                format!("WebM publish failed: {e}"),
            )
        })?;
        dest
    } else {
        let published = render_plan
            .publish_movie(
                &stage_dir.to_string_lossy(),
                &request.path.to_string_lossy(),
                sidecar_files,
                request.replace_existing,
                false,
            )
            .map_err(|e| (e.clone(), e.to_string()))?;
        PathBuf::from(published)
    };

    if let Some((p_path, job_id)) = progress_file {
        write_atomic_json(
            p_path,
            &json!({
                "jobId": job_id,
                "state": "completed",
                "percent": 100.0,
            }),
        );
    }

    Ok(ExportRunOutcome::Completed {
        output_path: final_path,
        encoder: used_video_codec,
        depth_hero_spans: depth_hero_spans_rendered,
        warnings: export_warnings,
    })
}

/// Spawns an asynchronous background pure-Rust export worker holding `worker_lock`, streaming
/// `progress.json`, honoring `job_dir/cancel`, and atomically writing `job_dir/result.json`.
pub fn spawn_background_movie_export_job(
    doc: Document,
    revision: u64,
    tools: MediaTools,
    job_id: Uuid,
    job_dir: PathBuf,
    request: MovieExportRequest,
    worker_lock: fs::File,
) {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let busy = crate::lifecycle::busy_guard("movie_export");
    std::thread::spawn(move || {
        let _busy = busy;
        let _held_lock = worker_lock;
        let cancel_path = job_dir.join("cancel");
        let progress_path = job_dir.join("progress.json");
        let result_path = job_dir.join("result.json");

        write_atomic_json(
            &progress_path,
            &json!({
                "jobId": job_id,
                "state": "running",
                "percent": 0.0,
            }),
        );

        let receipt = match run_movie_export(
            &doc,
            revision,
            &tools,
            &request,
            &cancel_flag,
            Some(&cancel_path),
            Some((&progress_path, job_id)),
        ) {
            Ok(ExportRunOutcome::Completed {
                output_path,
                encoder,
                depth_hero_spans,
                warnings,
            }) => {
                let mut obj = serde_json::Map::new();
                obj.insert("jobId".into(), json!(job_id));
                obj.insert("state".into(), json!("completed"));
                obj.insert("percent".into(), json!(100.0));
                obj.insert("encoder".into(), json!(encoder));
                obj.insert("path".into(), json!(output_path.to_string_lossy()));
                if depth_hero_spans > 0 || !warnings.is_empty() {
                    obj.insert("depthHeroSpans".into(), json!(depth_hero_spans));
                }
                if !warnings.is_empty() {
                    obj.insert("warnings".into(), json!(warnings));
                }
                Value::Object(obj)
            }
            Ok(ExportRunOutcome::Cancelled) => json!({
                "jobId": job_id,
                "state": "cancelled",
            }),
            Err((err, detail)) => {
                let trimmed = detail.trim();
                let msg = if trimmed.is_empty() {
                    err.to_string()
                } else if trimmed.starts_with("FFmpeg render failed") {
                    trimmed.to_owned()
                } else {
                    format!("{err} ({})", trimmed.lines().last().unwrap_or("").trim())
                };
                json!({
                    "jobId": job_id,
                    "state": "failed",
                    "message": msg,
                })
            }
        };

        write_atomic_json(&result_path, &receipt);
        let _ = fs::remove_dir_all(job_dir.join("sequence.ugli"));
        let _ = fs::remove_file(job_dir.join("request.json"));
    });
}

fn classify_ffmpeg_export_failure(
    exit_code: Option<i32>,
    stderr_log: &str,
) -> (ExportError, String) {
    let lines: Vec<&str> = stderr_log
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("Conversion failed!"))
        .collect();
    let tail_slice = if lines.len() > 4 {
        &lines[lines.len() - 4..]
    } else {
        &lines[..]
    };
    let mut joined = tail_slice.join(" | ");
    if joined.chars().count() > 520 {
        joined = joined.chars().take(520).collect();
    }
    let lower = stderr_log.to_ascii_lowercase();
    let is_disk_or_perm_io = [
        "no space left on device",
        "permission denied",
        "read-only file system",
        "disk quota exceeded",
        "input/output error",
    ]
    .iter()
    .any(|pat| lower.contains(pat));
    if is_disk_or_perm_io {
        return (ExportError::WriteFailed, joined);
    }
    let code_str = exit_code.map_or_else(|| "signal".to_owned(), |c| c.to_string());
    let detail = if joined.is_empty() {
        format!("FFmpeg render failed (exit {code_str}).")
    } else {
        format!("FFmpeg render failed (exit {code_str}): {joined}")
    };
    (ExportError::InvalidEdit, detail)
}

fn write_grayscale_alpha_as_rgba_pam(
    alpha_mask: &[u8],
    width: u32,
    height: u32,
    dest: &Path,
) -> Result<(), String> {
    let pixels = (width as usize) * (height as usize);
    let header = format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    );
    let mut out = Vec::with_capacity(header.len() + pixels * 4);
    out.extend_from_slice(header.as_bytes());
    for i in 0..pixels {
        let a = alpha_mask.get(i).copied().unwrap_or(0);
        out.extend_from_slice(&[a, a, a, 255]);
    }
    fs::write(dest, out).map_err(|e| format!("Failed writing mask PAM `{}`: {e}", dest.display()))
}

fn parse_hex_color_rgb(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() < 6 || !s[..6].bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some([
        u8::from_str_radix(&s[0..2], 16).ok()?,
        u8::from_str_radix(&s[2..4], 16).ok()?,
        u8::from_str_radix(&s[4..6], 16).ok()?,
    ])
}

/// Derives candidate `.ugli` package root directories from `doc`'s sources and overlay paths so
/// package-relative `CachedGraphicRender.rel_path` (`graphics/<id>/renders/...`) resolves cleanly
/// regardless of process CWD or moved `.ugli` folders.
fn candidate_package_roots_for_graphic_resolution(doc: &Document) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push_unique = |cand: PathBuf| {
        if !roots.contains(&cand) {
            roots.push(cand);
        }
    };

    for ovl in &doc.project.media_overlays {
        if ovl.asset_path.trim().is_empty() {
            continue;
        }
        for anc in Path::new(&ovl.asset_path).ancestors() {
            if anc
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ugli"))
                || anc.join("graphics").is_dir()
                || anc.join("project.json").is_file()
            {
                push_unique(anc.to_path_buf());
            }
        }
    }

    for src in doc.project.sources() {
        let Some(path) = src.local_path() else {
            continue;
        };
        for anc in path.ancestors() {
            if anc
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ugli"))
                || anc.join("graphics").is_dir()
                || anc.join("project.json").is_file()
            {
                push_unique(anc.to_path_buf());
            }
        }
    }

    roots
}
