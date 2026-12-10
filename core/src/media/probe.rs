//! Read-only media inspection. Run on blocking workers, never the UI/state actor.
use crate::{
    media::locate::MediaTools,
    model::{
        SourceId,
        source::{Fingerprint, Source},
    },
    time::{FLICKS_PER_SECOND, FrameRate, Time},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MAX_JSON_BYTES: u64 = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Safe errors contain no source paths, media text or raw tool output.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    #[error("This file couldn't be read.")]
    Unreadable,
    #[error("This file has no usable video track.")]
    NoVideo,
    #[error("This video's timing or dimensions couldn't be read.")]
    InvalidMetadata,
    #[error("This video's frame rate isn't supported.")]
    UnsupportedFrameRate,
    #[error("The bundled media tool couldn't be started.")]
    ToolUnavailable,
    #[error("Reading this video took too long. Try importing it again.")]
    TimedOut,
    #[error("This file changed while it was being read. Try importing it again.")]
    SourceChanged,
}

/// Probe output before import validation and project ordering are applied.
#[derive(Clone, Debug)]
pub struct ProbedMedia {
    pub source: Source,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub average_frame_rate: Option<(u32, u32)>,
    pub timecode: Option<String>,
    pub audio_channels: Option<u32>,
    pub audio_sample_rate: Option<u32>,
    pub audio_tracks: u32,
}

/// Lightweight probed asset summary for video, audio, or image imports across OSes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbedAsset {
    pub path: PathBuf,
    pub display_path: String,
    pub size_bytes: u64,
    pub duration_flicks: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub has_alpha: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

/// Checks whether a file extension is permitted for the given `import_media` role.
pub fn is_supported_extension_for_role(path: &Path, role: &str) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    let is_video = matches!(lower.as_str(), "mp4" | "mov" | "m4v" | "webm" | "mkv");
    let is_audio = matches!(
        lower.as_str(),
        "wav" | "mp3" | "m4a" | "aac" | "flac" | "ogg"
    );
    let is_image = matches!(lower.as_str(), "png" | "jpg" | "jpeg" | "webp" | "pam");
    let is_font = matches!(lower.as_str(), "ttf" | "otf" | "ttc");
    let is_svg = lower == "svg";
    let is_lottie = matches!(lower.as_str(), "json" | "lottie");
    match role {
        "primary" => is_video,
        "audio" | "music" | "sfx" => is_audio || is_video,
        "image" => is_image,
        "font" => is_font,
        "svg" => is_svg,
        "lottie" => is_lottie,
        "vector" => is_svg || is_lottie,
        "broll" => is_video || is_image,
        "overlay" => is_video || is_image || is_svg || is_lottie,
        _ => false,
    }
}

impl MediaTools {
    /// Canonicalize and inspect one file without modifying or copying it.
    pub fn probe(&self, path: &Path, order: u32) -> Result<ProbedMedia, ProbeError> {
        let path = crate::settings::paths::canonicalize_portable(path)
            .map_err(|_| ProbeError::Unreadable)?;
        let before = path.metadata().map_err(|_| ProbeError::Unreadable)?;
        if !before.is_file() {
            return Err(ProbeError::Unreadable);
        }
        let modified = before.modified().map_err(|_| ProbeError::Unreadable)?;
        let json = run_probe(&self.ffprobe, &path, PROBE_TIMEOUT)?;
        let after = path.metadata().map_err(|_| ProbeError::SourceChanged)?;
        if before.len() != after.len() || after.modified().ok() != Some(modified) {
            return Err(ProbeError::SourceChanged);
        }
        parse_metadata(
            &json,
            path,
            order,
            before.len(),
            DateTime::<Utc>::from(modified),
        )
    }

    /// At most four independent child processes. Preserve input order even when
    /// later probes finish first; one bad file cannot abort the remaining batch.
    pub fn probe_batch(&self, paths: &[PathBuf]) -> Vec<Result<ProbedMedia, ProbeError>> {
        let mut results = Vec::with_capacity(paths.len());
        for (chunk_index, chunk) in paths.chunks(4).enumerate() {
            let batch = std::thread::scope(|scope| {
                let jobs: Vec<_> = chunk
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        scope.spawn(move || {
                            u32::try_from(chunk_index * 4 + index)
                                .map_err(|_| ProbeError::InvalidMetadata)
                                .and_then(|order| self.probe(path, order))
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| job.join().unwrap_or(Err(ProbeError::Unreadable)))
                    .collect::<Vec<_>>()
            });
            results.extend(batch);
        }
        results
    }

    /// Probes a video, audio-only, or still-image asset without requiring a video stream.
    pub fn probe_asset(&self, path: &Path) -> Result<ProbedAsset, ProbeError> {
        let path = crate::settings::paths::canonicalize_portable(path)
            .map_err(|_| ProbeError::Unreadable)?;
        let meta = path.metadata().map_err(|_| ProbeError::Unreadable)?;
        if !meta.is_file() {
            return Err(ProbeError::Unreadable);
        }
        let raw = run_probe(&self.ffprobe, &path, PROBE_TIMEOUT)?;
        let data: Value = serde_json::from_slice(&raw).map_err(|_| ProbeError::InvalidMetadata)?;
        let streams = data["streams"]
            .as_array()
            .ok_or(ProbeError::InvalidMetadata)?;
        let video = streams.iter().find(|s| {
            s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64() != Some(1)
        });
        let audio = streams.iter().find(|s| s["codec_type"] == "audio");
        if video.is_none() && audio.is_none() {
            return Err(ProbeError::InvalidMetadata);
        }
        let duration_flicks = video
            .and_then(|v| duration(v, &data["format"]).ok())
            .or_else(|| audio.and_then(|a| duration(a, &data["format"]).ok()))
            .map(|t| t.0);
        let width = video
            .and_then(|v| v["width"].as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0);
        let height = video
            .and_then(|v| v["height"].as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0);
        let has_alpha = video.is_some_and(stream_has_alpha);
        let sample_rate = audio
            .and_then(|a| a["sample_rate"].as_str())
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|n| *n > 0);
        let channels = audio
            .and_then(|a| a["channels"].as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0);
        let display_path = crate::settings::paths::normalize_display_path(&path);
        Ok(ProbedAsset {
            path,
            display_path,
            size_bytes: meta.len(),
            duration_flicks,
            width,
            height,
            sample_rate,
            channels,
            has_alpha,
            video_codec: video
                .and_then(|v| v["codec_name"].as_str())
                .map(str::to_owned),
            audio_codec: audio
                .and_then(|a| a["codec_name"].as_str())
                .map(str::to_owned),
        })
    }
}

fn stream_has_alpha(video: &Value) -> bool {
    if let Some(pix) = video["pix_fmt"].as_str() {
        let p = pix.to_ascii_lowercase();
        if p.starts_with("yuva")
            || p.contains("rgba")
            || p.contains("argb")
            || p.contains("bgra")
            || p.contains("gbrap")
            || p.starts_with("ya8")
            || p.starts_with("ya16")
            || p.starts_with("graya")
            || p == "pal8"
        {
            return true;
        }
    }
    let tags = &video["tags"];
    for key in ["alpha_mode", "ALPHA_MODE"] {
        if tags[key].as_str() == Some("1") || tags[key].as_i64() == Some(1) {
            return true;
        }
    }
    if let Some(side_list) = video["side_data_list"].as_array()
        && side_list.iter().any(|sd| {
            sd["side_data_type"]
                .as_str()
                .is_some_and(|t| t.to_ascii_lowercase().contains("alpha"))
        })
    {
        return true;
    }
    false
}

/// Returns `true` when `path` is a VP9 `.webm`/`.mkv` input whose `BlockAdditional` alpha plane
/// requires prepending `-c:v libvpx-vp9` *before* `-i <path>` in FFmpeg (`GFX-02`).
pub fn requires_libvpx_vp9_alpha_decoder(path: &Path, probed: Option<&ProbedAsset>) -> bool {
    let is_webm_or_mkv = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "webm" | "mkv"));
    if !is_webm_or_mkv {
        return false;
    }
    match probed {
        Some(asset) => {
            asset.has_alpha
                && asset
                    .video_codec
                    .as_deref()
                    .is_none_or(|c| c.eq_ignore_ascii_case("vp9"))
        }
        None => true,
    }
}

const ALLOWED_PROBE_FORMATS: &str =
    "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,wav,flac,mp3,ogg,aac,image2,png_pipe,pam_pipe,webp_pipe";

fn run_probe(tool: &Path, path: &Path, timeout: Duration) -> Result<Vec<u8>, ProbeError> {
    let mut child = Command::new(tool)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            ALLOWED_PROBE_FORMATS,
            "-show_entries",
            "stream=codec_type,codec_name,codec_tag_string,pix_fmt,width,height,sample_aspect_ratio,display_aspect_ratio,color_primaries,color_transfer,color_space,r_frame_rate,avg_frame_rate,time_base,start_time,duration_ts,duration,channels,sample_rate:stream_tags=creation_time,timecode,rotate,alpha_mode,ALPHA_MODE:stream_disposition=attached_pic:stream_side_data:format=start_time,duration:format_tags=creation_time,timecode",
            "-of",
            "json",
            "-i",
        ])
        .arg(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|_| ProbeError::ToolUnavailable)?;
    let stdout = child.stdout.take().ok_or(ProbeError::ToolUnavailable)?;
    // Drain concurrently: even valid metadata can exceed a pipe buffer. Cap both
    // memory and runtime; never wait for child exit while its output pipe is full.
    let reader = std::thread::spawn(move || {
        let mut data = Vec::new();
        stdout
            .take(MAX_JSON_BYTES + 1)
            .read_to_end(&mut data)
            .map(|_| data)
    });
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(ProbeError::Unreadable)
                };
            }
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(ProbeError::TimedOut);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(ProbeError::Unreadable);
            }
        }
    };
    let output = reader
        .join()
        .map_err(|_| ProbeError::Unreadable)?
        .map_err(|_| ProbeError::Unreadable)?;
    result?;
    if output.len() as u64 > MAX_JSON_BYTES {
        return Err(ProbeError::InvalidMetadata);
    }
    Ok(output)
}

fn rational(text: &str) -> Option<(u32, u32)> {
    let (num, den) = text.split_once('/')?;
    let (num, den) = (num.parse::<u32>().ok()?, den.parse::<u32>().ok()?);
    (num > 0 && den > 0).then_some((num, den))
}

fn duration(stream: &Value, format: &Value) -> Result<Time, ProbeError> {
    if let (Some(ticks), Some((num, den))) = (
        stream["duration_ts"].as_i64(),
        stream["time_base"].as_str().and_then(rational),
    ) {
        let numerator = i128::from(ticks) * i128::from(num) * i128::from(FLICKS_PER_SECOND);
        let value = (numerator + i128::from(den) / 2) / i128::from(den);
        if ticks > 0 && value > 0 {
            return i64::try_from(value)
                .map(Time)
                .map_err(|_| ProbeError::InvalidMetadata);
        }
    }
    // ffprobe renders seconds as a decimal string. Parse to integer flicks without
    // converting through floating point or discarding exact NTSC frame timing.
    let text = stream["duration"]
        .as_str()
        .filter(|s| *s != "N/A")
        .or_else(|| format["duration"].as_str())
        .ok_or(ProbeError::InvalidMetadata)?;
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 12
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ProbeError::InvalidMetadata);
    }
    let scale = 10_i128.pow(fraction.len() as u32);
    let whole: i128 = whole.parse().map_err(|_| ProbeError::InvalidMetadata)?;
    let fraction: i128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().map_err(|_| ProbeError::InvalidMetadata)?
    };
    let value = whole
        .checked_mul(i128::from(FLICKS_PER_SECOND))
        .and_then(|v| v.checked_add((fraction * i128::from(FLICKS_PER_SECOND) + scale / 2) / scale))
        .and_then(|v| i64::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or(ProbeError::InvalidMetadata)?;
    Ok(Time(value))
}

/// Computes the presentation end of a track relative to container start so screen
/// recordings whose audio continues past the final static video packet retain their
/// full spoken narration.
fn track_end(stream: &Value, format: &Value) -> Result<Time, ProbeError> {
    let length = duration(stream, format)?;
    if stream["duration_ts"].as_i64().is_none()
        && stream["duration"].as_str().is_none_or(|v| v == "N/A")
    {
        return Ok(length);
    }
    let seconds = |value: &Value| value.as_str().and_then(|s| s.parse::<f64>().ok());
    let origin = seconds(&format["start_time"]).unwrap_or(0.0);
    let offset = (seconds(&stream["start_time"]).unwrap_or(origin) - origin).max(0.0);
    let offset_flicks = Time::from_seconds_f64(offset).map_err(|_| ProbeError::InvalidMetadata)?;
    length
        .0
        .checked_add(offset_flicks.0)
        .map(Time)
        .ok_or(ProbeError::InvalidMetadata)
}

fn ratio_colon(text: &str) -> Option<(u32, u32)> {
    let (num, den) = text.split_once(':')?;
    let (num, den) = (num.parse::<u32>().ok()?, den.parse::<u32>().ok()?);
    (num > 0 && den > 0).then_some((num, den))
}

struct DisplayGeometry {
    display_width: u32,
    display_height: u32,
    rotation_degrees: u16,
    mirrored: bool,
    pixel_aspect_num: u32,
    pixel_aspect_den: u32,
    is_hdr: bool,
    orientation_warning: Option<String>,
}

/// Inspects the 2x2 upper-left submatrix of an ffprobe Display Matrix text dump.
/// Returns `Some(determinant)` when rows 0 and 1 parse cleanly.
fn parse_display_matrix_determinant(text: &str) -> Option<i128> {
    let mut rows: [[i128; 2]; 2] = [[0; 2]; 2];
    let mut found = [false; 2];
    for line in text.lines() {
        let Some((idx_str, rest)) = line.trim().split_once(':') else {
            continue;
        };
        let row_idx = match idx_str.trim() {
            "00000000" => 0,
            "00000001" => 1,
            _ => continue,
        };
        let nums: Vec<i128> = rest
            .split_whitespace()
            .take(2)
            .filter_map(|s| s.parse::<i128>().ok())
            .collect();
        if nums.len() == 2 {
            rows[row_idx][0] = nums[0];
            rows[row_idx][1] = nums[1];
            found[row_idx] = true;
        }
    }
    if found[0] && found[1] {
        Some(rows[0][0] * rows[1][1] - rows[0][1] * rows[1][0])
    } else {
        None
    }
}

fn normalize_orthogonal_cw(raw_cw: f64) -> Result<u16, String> {
    if !raw_cw.is_finite() {
        return Err("Orientation metadata is invalid. Use manual rotation if needed.".into());
    }
    let snapped = (raw_cw / 90.0).round() * 90.0;
    if (raw_cw - snapped).abs() > 1.0 {
        return Err(
            "Video has non-standard rotation metadata. Use manual rotation if needed.".into(),
        );
    }
    let deg = (snapped as i64).rem_euclid(360) as u16;
    Ok(deg)
}

fn extract_display_geometry(video: &Value, width: u32, height: u32) -> DisplayGeometry {
    let mut base_w = width;
    let mut base_h = height;
    let mut rotation_degrees: u16 = 0;
    let mut mirrored = false;
    let mut orientation_warning: Option<String> = None;
    let mut saw_display_matrix = false;

    if let Some(side_data) = video["side_data_list"].as_array() {
        for entry in side_data {
            let kind = entry["side_data_type"].as_str().unwrap_or_default();
            if kind.eq_ignore_ascii_case("Display Matrix") {
                saw_display_matrix = true;
                if let Some(matrix_text) = entry["displaymatrix"].as_str()
                    && let Some(det) = parse_display_matrix_determinant(matrix_text)
                {
                    if det == 0 {
                        orientation_warning = Some(
                            "Video has invalid display matrix metadata. Use manual rotation if needed."
                                .into(),
                        );
                    } else if det < 0 {
                        mirrored = true;
                    }
                }
                if orientation_warning.is_none() {
                    let raw_rot = entry["rotation"].as_f64().or_else(|| {
                        entry["rotation"]
                            .as_str()
                            .and_then(|s| s.parse::<f64>().ok())
                    });
                    if let Some(ccw) = raw_rot {
                        // ffprobe Display Matrix `rotation` is counter-clockwise degrees (e.g. -90 for 90° CW).
                        match normalize_orthogonal_cw(-ccw) {
                            Ok(cw) => rotation_degrees = cw,
                            Err(msg) => orientation_warning = Some(msg),
                        }
                    }
                }
            } else if kind.eq_ignore_ascii_case("Clean Aperture") {
                let cw = entry["width"]
                    .as_u64()
                    .or_else(|| entry["clean_aperture_width"].as_u64())
                    .and_then(|v| u32::try_from(v).ok());
                let ch = entry["height"]
                    .as_u64()
                    .or_else(|| entry["clean_aperture_height"].as_u64())
                    .and_then(|v| u32::try_from(v).ok());
                if let (Some(cw), Some(ch)) = (cw, ch)
                    && cw > 0
                    && ch > 0
                    && cw <= width
                    && ch <= height
                {
                    base_w = cw;
                    base_h = ch;
                }
            }
        }
    }

    if !saw_display_matrix && let Some(rot_tag) = video["tags"]["rotate"].as_str() {
        match rot_tag.trim().parse::<f64>() {
            Ok(cw) => match normalize_orthogonal_cw(cw) {
                Ok(deg) => rotation_degrees = deg,
                Err(msg) => orientation_warning = Some(msg),
            },
            Err(_) => {
                orientation_warning = Some(
                    "Video has unreadable rotation tag metadata. Use manual rotation if needed."
                        .into(),
                );
            }
        }
    }

    let (pixel_aspect_num, pixel_aspect_den) = video["sample_aspect_ratio"]
        .as_str()
        .and_then(ratio_colon)
        .unwrap_or((1, 1));

    let sar_w = if pixel_aspect_num != pixel_aspect_den {
        let scaled = (u64::from(base_w) * u64::from(pixel_aspect_num)
            + u64::from(pixel_aspect_den) / 2)
            / u64::from(pixel_aspect_den);
        u32::try_from(scaled).unwrap_or(base_w).max(1)
    } else {
        base_w
    };
    let sar_h = base_h;

    let (display_width, display_height) = if rotation_degrees % 180 == 90 {
        (sar_h, sar_w)
    } else {
        (sar_w, sar_h)
    };

    let transfer = video["color_transfer"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_hdr = matches!(transfer.as_str(), "smpte2084" | "arib-std-b67");

    DisplayGeometry {
        display_width,
        display_height,
        rotation_degrees,
        mirrored,
        pixel_aspect_num,
        pixel_aspect_den,
        is_hdr,
        orientation_warning,
    }
}

/// Parser shared by the subprocess path and deterministic malformed-input tests.
pub fn parse_metadata(
    json: &[u8],
    path: PathBuf,
    order: u32,
    size_bytes: u64,
    modified_at: DateTime<Utc>,
) -> Result<ProbedMedia, ProbeError> {
    if json.len() as u64 > MAX_JSON_BYTES {
        return Err(ProbeError::InvalidMetadata);
    }
    let data: Value = serde_json::from_slice(json).map_err(|_| ProbeError::InvalidMetadata)?;
    let streams = data["streams"]
        .as_array()
        .ok_or(ProbeError::InvalidMetadata)?;
    let video = streams
        .iter()
        .find(|s| {
            s["codec_type"] == "video"
                && s["disposition"]["attached_pic"].as_u64().unwrap_or(0) == 0
        })
        .ok_or(ProbeError::NoVideo)?;
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let average_frame_rate = video["avg_frame_rate"].as_str().and_then(rational);
    let rate = video["r_frame_rate"]
        .as_str()
        .and_then(rational)
        .or(average_frame_rate)
        .ok_or(ProbeError::UnsupportedFrameRate)?;
    let exact_rate = FrameRate::new(rate.0, rate.1).ok();
    let frame_rate = match (exact_rate, average_frame_rate) {
        (Some(exact), _) => exact,
        // ffprobe estimates a nominal cadence from sparse, irregular capture timestamps.
        // The editor needs a representable frame grid. Media duration and playback use PTS.
        (None, Some((num, den)))
            if u64::from(rate.0) * u64::from(den) != u64::from(num) * u64::from(rate.1) =>
        {
            let nearest = (f64::from(rate.0) / f64::from(rate.1)).round() as u32;
            FrameRate::new(nearest, 1).map_err(|_| ProbeError::UnsupportedFrameRate)?
        }
        _ => return Err(ProbeError::UnsupportedFrameRate),
    };
    let video_end = track_end(video, &data["format"])?;
    let audio_end = audio
        .filter(|stream| {
            stream["duration_ts"].as_i64().is_some()
                || stream["duration"].as_str().is_some_and(|v| v != "N/A")
                || data["format"]["duration"].is_string()
        })
        .map(|s| track_end(s, &data["format"]))
        .transpose()?;
    let format_end = if audio.is_some()
        && data["format"]["duration"]
            .as_str()
            .is_some_and(|v| v != "N/A")
    {
        Some(duration(&Value::Null, &data["format"])?)
    } else {
        None
    };
    let tail_end = audio_end.into_iter().chain(format_end).max();
    let duration = match tail_end {
        Some(longer)
            if longer.0
                > video_end
                    .0
                    .saturating_add(frame_rate.frame_duration().0.saturating_mul(2)) =>
        {
            longer
        }
        _ => video_end,
    };
    let dimension = |key: &str| {
        video[key]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
            .ok_or(ProbeError::InvalidMetadata)
    };
    let creation_time = video["tags"]["creation_time"]
        .as_str()
        .or_else(|| data["format"]["tags"]["creation_time"].as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc));
    let width = dimension("width")?;
    let height = dimension("height")?;
    let geometry = extract_display_geometry(video, width, height);
    let source = Source {
        id: SourceId::new(),
        order,
        path,
        file_fingerprint: Fingerprint {
            size_bytes,
            modified_at,
            duration,
        },
        duration,
        frame_rate,
        width,
        height,
        display_width: geometry.display_width,
        display_height: geometry.display_height,
        rotation_degrees: geometry.rotation_degrees,
        mirrored: geometry.mirrored,
        pixel_aspect_num: geometry.pixel_aspect_num,
        pixel_aspect_den: geometry.pixel_aspect_den,
        is_hdr: geometry.is_hdr,
        orientation_warning: geometry.orientation_warning,
        framing: Default::default(),
        has_audio: audio.is_some(),
        creation_time,
        variable_frame_rate: exact_rate.is_none(),
    };
    source.validate().map_err(|_| ProbeError::InvalidMetadata)?;
    Ok(ProbedMedia {
        source,
        video_codec: video["codec_name"]
            .as_str()
            .ok_or(ProbeError::InvalidMetadata)?
            .to_owned(),
        audio_codec: audio
            .and_then(|s| s["codec_name"].as_str())
            .map(str::to_owned),
        average_frame_rate,
        timecode: video["tags"]["timecode"]
            .as_str()
            .or_else(|| data["format"]["tags"]["timecode"].as_str())
            .or_else(|| {
                streams
                    .iter()
                    .find(|s| s["codec_name"] == "tmcd" || s["codec_tag_string"] == "tmcd")
                    .and_then(|s| s["tags"]["timecode"].as_str())
            })
            .map(str::to_owned),
        audio_channels: audio
            .and_then(|s| s["channels"].as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0),
        audio_sample_rate: audio
            .and_then(|s| s["sample_rate"].as_str())
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0),
        audio_tracks: u32::try_from(
            streams
                .iter()
                .filter(|s| s["codec_type"] == "audio")
                .count(),
        )
        .map_err(|_| ProbeError::InvalidMetadata)?,
    })
}

#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn bounded_reader_handles_large_output_and_reaps_timeout() {
        let directory = std::env::temp_dir().join(format!("ugli-probe-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&directory).unwrap();
        let tool = directory.join("probe");
        fs::write(&tool, "#!/bin/sh\nhead -c 100000 /dev/zero\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            run_probe(&tool, Path::new("/unused"), Duration::from_secs(2))
                .unwrap()
                .len(),
            100000
        );
        fs::write(&tool, "#!/bin/sh\nexec sleep 30\n").unwrap();
        assert_eq!(
            run_probe(&tool, Path::new("/unused"), Duration::from_millis(25)),
            Err(ProbeError::TimedOut)
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
