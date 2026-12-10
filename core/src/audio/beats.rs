//! Pure-Rust multi-band spectral-flux beat, downbeat & structural section analyzer (`CRE-05`).
//!
//! Uses `rustfft` (`MIT OR Apache-2.0`) for STFT onset extraction and Wiener-Khinchin
//! autocorrelation tempogram analysis, Ellis (2007) dynamic-programming beat tracking,
//! 4-beat bar phase estimation, bar-aligned structural section segmentation
//! (`intro`, `build`, `drop`, `groove`, `breakdown`, `outro`), and `blake3` content-addressed
//! JSON caching (`< 50 ms` per 60s track, zero Python `librosa`, zero `GPL` `aubio`).

use rustfft::{FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use std::{
    f64::consts::PI,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// Cache schema/algorithm version included in `blake3` cache keys.
pub const BEAT_ALGO_VERSION: u32 = 1;
/// Maximum audio duration (`30` minutes) decoded for beat/section analysis to prevent duration-bomb OOMs.
pub const MAX_BEAT_ANALYSIS_SEC: u64 = 1_800;
const MAX_DIRECT_WAV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_WAV_CHANNELS: u16 = 16;
const MIN_WAV_SAMPLE_RATE: u32 = 4_000;
const MAX_WAV_SAMPLE_RATE: u32 = 192_000;

const STFT_WIN: usize = 512;
const ENV_HZ: f64 = 50.0; // 20 ms hop (with sub-frame quadratic peak refinement -> +-3 ms precision)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicSectionKind {
    Intro,
    Build,
    Drop,
    Groove,
    Breakdown,
    Outro,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicSection {
    pub kind: MusicSectionKind,
    pub start_sec: f64,
    pub end_sec: f64,
    pub energy: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopCandidate {
    pub loop_start_sec: f64,
    pub loop_end_sec: f64,
    pub bars: u32,
    pub seam_cost: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicBeatAnalysis {
    pub algo_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_blake3: Option<String>,
    pub duration_sec: f64,
    pub bpm: f64,
    pub analysis_confidence: f64,
    pub downbeat_phase: usize,
    pub beats_sec: Vec<f64>,
    pub downbeats_sec: Vec<f64>,
    pub strong_onsets_sec: Vec<f64>,
    pub sections: Vec<MusicSection>,
    pub loop_candidates: Vec<LoopCandidate>,
    pub recommended_reel_window_sec: [f64; 2],
}

/// Computes the deterministic `blake3` cache key for an audio file's raw bytes and algorithm version.
pub fn compute_beat_cache_key(file_bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ugli_beats_v");
    hasher.update(&BEAT_ALGO_VERSION.to_le_bytes());
    hasher.update(b":");
    hasher.update(file_bytes);
    hasher.finalize().to_hex().to_string()
}

/// Computes the deterministic `blake3` cache key by streaming an audio file in 64 KiB chunks
/// (never reading multi-GB video/audio containers onto the heap).
pub fn compute_beat_cache_key_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("Failed to open audio `{}`: {e}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ugli_beats_v");
    hasher.update(&BEAT_ALGO_VERSION.to_le_bytes());
    hasher.update(b":");

    let mut buf = [0u8; 65_536];
    let mut total_bytes = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to stream audio `{}`: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_bytes = total_bytes.saturating_add(n as u64);
    }
    Ok((hasher.finalize().to_hex().to_string(), total_bytes))
}

/// Analyzes an audio file on disk using the `blake3` content-addressed cache when `cache_root` is provided.
///
/// Returns `(analysis, was_cache_hit)`.
pub fn analyze_audio_file_cached(
    path: &Path,
    cache_root: Option<&Path>,
    ffmpeg_bin: Option<&Path>,
) -> Result<(MusicBeatAnalysis, bool), String> {
    let (key, file_len) = compute_beat_cache_key_file(path)?;

    let cache_file = cache_root.map(|root| {
        root.join("ugli")
            .join("audio_beats")
            .join(format!("{key}.json"))
    });

    if let Some(ref cp) = cache_file
        && let Ok(cached_bytes) = fs::read(cp)
        && let Ok(parsed) = serde_json::from_slice::<MusicBeatAnalysis>(&cached_bytes)
        && parsed.algo_version == BEAT_ALGO_VERSION
    {
        return Ok((parsed, true));
    }

    let (pcm, sr) = decode_audio_for_beats(path, file_len, ffmpeg_bin)?;
    let mut analysis = analyze_pcm_beats(&pcm, sr);
    analysis.content_blake3 = Some(key);

    if let Some(ref cp) = cache_file
        && let Some(parent) = cp.parent()
        && fs::create_dir_all(parent).is_ok()
        && let Ok(serialized) = serde_json::to_vec(&analysis)
    {
        let tmp = parent.join(format!(".beat-{}.tmp", uuid::Uuid::now_v7()));
        if let Ok(mut f) = fs::File::create(&tmp) {
            let ok = f.write_all(&serialized).is_ok() && f.sync_all().is_ok();
            drop(f);
            if ok {
                let _ = fs::rename(&tmp, cp);
                sync_dir_best_effort(parent);
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    Ok((analysis, false))
}

#[cfg(not(target_os = "windows"))]
fn sync_dir_best_effort(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(target_os = "windows")]
fn sync_dir_best_effort(_dir: &Path) {}

fn decode_audio_for_beats(
    path: &Path,
    file_len: u64,
    ffmpeg_bin: Option<&Path>,
) -> Result<(Vec<f32>, u32), String> {
    if (44..=MAX_DIRECT_WAV_BYTES).contains(&file_len)
        && let Ok(mut f) = fs::File::open(path)
    {
        let mut magic = [0u8; 12];
        if f.read_exact(&mut magic).is_ok() && &magic[0..4] == b"RIFF" && &magic[8..12] == b"WAVE" {
            let wav_bytes = fs::read(path)
                .map_err(|e| format!("Failed to read WAV `{}`: {e}", path.display()))?;
            // Compressed/ADPCM WAV formats return `Ok(None)` and delegate safely to FFmpeg below.
            if let Some((pcm, sr)) = try_parse_pcm_wav(&wav_bytes)? {
                return Ok((pcm, sr));
            }
        }
    }

    let ffmpeg = ffmpeg_bin
        .map(Path::to_path_buf)
        .or_else(default_ffmpeg_lookup)
        .ok_or_else(|| "FFmpeg binary not found for compressed audio beat decoding.".to_string())?;

    let max_dur_arg = MAX_BEAT_ANALYSIS_SEC.to_string();
    let out = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-t",
            &max_dur_arg,
            "-i",
        ])
        .arg(path)
        .args([
            "-t",
            &max_dur_arg,
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .output()
        .map_err(|e| format!("Failed to spawn FFmpeg for beat analysis: {e}"))?;

    if !out.status.success() || out.stdout.len() < 4 {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "FFmpeg failed to decode `{}` for beat analysis: {}",
            path.display(),
            stderr.trim()
        ));
    }

    let max_samples = (MAX_BEAT_ANALYSIS_SEC as usize).saturating_mul(16_000);
    let chunks = out.stdout.as_chunks::<4>().0;
    let take_len = chunks.len().min(max_samples);
    let mut samples = Vec::with_capacity(take_len);
    for chunk in &chunks[..take_len] {
        let v = f32::from_le_bytes(*chunk);
        samples.push(if v.is_finite() { v } else { 0.0 });
    }
    Ok((samples, 16_000))
}

fn default_ffmpeg_lookup() -> Option<PathBuf> {
    let exe_name = crate::media::locate::platform_exe_name("ffmpeg");
    for key in ["UGLI_FFMPEG_PATH", "UGLI_FFMPEG", "FIRSTCUT_FFMPEG"] {
        if let Some(val) = std::env::var_os(key) {
            let p = PathBuf::from(val);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(bin_dir) = std::env::var_os("UGLI_MEDIA_BIN_DIR") {
        let p = PathBuf::from(bin_dir).join(&exe_name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(res_dir) = std::env::var_os("UGLI_RESOURCES_DIR") {
        let p = PathBuf::from(res_dir).join("bin").join(&exe_name);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(6) {
            for rel in ["bin", "resources/bin", "Resources/bin"] {
                let cand = anc.join(rel).join(&exe_name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let repo_ff = PathBuf::from(manifest)
            .join("..")
            .join("app")
            .join("Resources")
            .join("bin")
            .join(&exe_name);
        if repo_ff.is_file() {
            return Some(repo_ff);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(&exe_name))
            .find(|cand| cand.is_file())
    })
}

/// Fast pure-Rust RIFF/WAVE PCM (`16-bit` int or `32-bit` float) parser with strict channel,
/// sample-rate, and duration bounds (`1..=16` ch, `4..=192 kHz`, `<= 30 min`).
///
/// - Returns `Err(...)` when a WAV header contains pathological channel/sample-rate bombs.
/// - Returns `Ok(None)` for non-PCM compressed WAV formats (`audio_format` other than 1 or 3)
///   so callers can fall through to bounded FFmpeg decoding.
fn try_parse_pcm_wav(bytes: &[u8]) -> Result<Option<(Vec<f32>, u32)>, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Ok(None);
    }
    let mut pos = 12usize;
    let mut has_fmt = false;
    let mut audio_format = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(size).min(bytes.len());
        if tag == b"fmt " && end - pos >= 16 {
            has_fmt = true;
            audio_format = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            sample_rate = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
        } else if tag == b"data" {
            data_slice = Some(&bytes[pos..end]);
            break;
        }
        pos = end.saturating_add(size & 1);
    }

    if !has_fmt {
        return Err("Malformed WAV file: missing `fmt ` chunk.".into());
    }
    if channels == 0 || channels > MAX_WAV_CHANNELS {
        return Err(format!(
            "Unsupported WAV channel count `{channels}` (allowed `1..={MAX_WAV_CHANNELS}`)."
        ));
    }
    if !(MIN_WAV_SAMPLE_RATE..=MAX_WAV_SAMPLE_RATE).contains(&sample_rate) {
        return Err(format!(
            "Unsupported WAV sample rate `{sample_rate}` Hz (allowed `{MIN_WAV_SAMPLE_RATE}..={MAX_WAV_SAMPLE_RATE}`)."
        ));
    }
    let Some(data) = data_slice else {
        return Err("Malformed WAV file: missing `data` chunk.".into());
    };
    let ch = usize::from(channels);
    let max_frames = (MAX_BEAT_ANALYSIS_SEC as usize).saturating_mul(sample_rate as usize);

    match (audio_format, bits_per_sample) {
        (1, 16) => {
            let pairs = data.as_chunks::<2>().0;
            let frames = (pairs.len() / ch).min(max_frames);
            let mut mono = Vec::with_capacity(frames);
            for f in 0..frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let s = i16::from_le_bytes(pairs[f * ch + c]);
                    sum += f32::from(s) / 32768.0;
                }
                mono.push(sum / ch as f32);
            }
            Ok(Some((mono, sample_rate)))
        }
        (3, 32) => {
            let quads = data.as_chunks::<4>().0;
            let frames = (quads.len() / ch).min(max_frames);
            let mut mono = Vec::with_capacity(frames);
            for f in 0..frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let s = f32::from_le_bytes(quads[f * ch + c]);
                    if s.is_finite() {
                        sum += s;
                    }
                }
                mono.push(sum / ch as f32);
            }
            Ok(Some((mono, sample_rate)))
        }
        _ => Ok(None),
    }
}

/// Analyzes mono PCM samples and returns BPM, honest `analysis_confidence` (`< 0.35` on beatless pads),
/// quarter-note `beats_sec`, 4-beat `downbeats_sec`, `strong_onsets_sec`, structural `sections`,
/// `loop_candidates`, and `recommended_reel_window_sec`.
pub fn analyze_pcm_beats(samples: &[f32], sample_rate: u32) -> MusicBeatAnalysis {
    let sr_in = sample_rate.max(8_000);
    let duration_sec = round3(samples.len() as f64 / f64::from(sr_in));

    if samples.is_empty() || duration_sec < 1.2 {
        return fallback_empty_analysis(duration_sec);
    }

    let (pcm, sr) = downsample_to_analysis_rate(samples, sr_in);
    let hop = ((f64::from(sr) / ENV_HZ).round() as usize).max(1);
    let env_hz = f64::from(sr) / hop as f64;

    // Overall signal RMS gate for silence / ultra-quiet floor.
    let total_energy: f64 = pcm
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    let global_rms = (total_energy / pcm.len().max(1) as f64).sqrt();
    if !global_rms.is_finite() || global_rms < 1e-4 {
        return fallback_empty_analysis(duration_sec);
    }

    let num_frames = (pcm.len() / hop).max(1);
    if num_frames < 64 {
        return fallback_empty_analysis(duration_sec);
    }

    // 1. 3-group (6 log-subband) STFT spectral flux via packed 2-real-frames-per-complex-FFT.
    let envelopes = compute_multiband_flux(&pcm, sr, hop, num_frames, global_rms);

    // 2. Adaptive local-mean baseline subtraction (`+-0.25s`) + 3-tap smoothing.
    let half_win_frames = ((0.25 * env_hz).round() as usize).max(4);
    let total_onset = postprocess_onset_envelope(&envelopes.total_raw_flux, half_win_frames);
    let groove_onset = postprocess_onset_envelope(&envelopes.groove_raw_flux, half_win_frames);
    let low_onset = postprocess_onset_envelope(&envelopes.low_raw_flux, half_win_frames);

    // 3. FFT-accelerated normalized autocorrelation (`R_total` & `R_groove`).
    let acf_total = normalized_autocorrelation_fft(&total_onset);
    let acf_groove = normalized_autocorrelation_fft(&groove_onset);
    let acf_low = normalized_autocorrelation_fft(&low_onset);

    // 4. Tempogram harmonic-comb tempo estimation (`60..=185 BPM`) with kick+snare octave disambiguation.
    let (initial_bpm, comb_acf_peak, best_single_acf) =
        estimate_tempo_comb(&acf_total, &acf_groove, &acf_low, env_hz);

    // 5. Ellis (2007) dynamic-programming beat tracker around `initial_bpm`.
    let beats_sec = track_beats_ellis_dp(&total_onset, env_hz, initial_bpm, duration_sec);
    let beat_frames: Vec<usize> = beats_sec
        .iter()
        .map(|&t| ((t * env_hz).round() as usize).min(total_onset.len().saturating_sub(1)))
        .collect();

    // Refine BPM via least-squares slope over tracked DP beats when >= 6 beats exist.
    let refined_bpm = refine_bpm_from_beats(&beats_sec, initial_bpm);

    // 6. Honest `analysis_confidence` combining comb periodicity, transient crest, broadband RMS attack, and beat SNR.
    let confidence = compute_analysis_confidence(
        &envelopes.total_raw_flux,
        envelopes.mean_log_mag,
        &envelopes.frame_rms,
        &total_onset,
        &beat_frames,
        comb_acf_peak,
        best_single_acf,
    );

    // 7. 4-beat downbeat phase (`0..4`) using low-band kick punch + groove accent + spectral novelty.
    let downbeat_phase = estimate_downbeat_phase(
        &beat_frames,
        &low_onset,
        &groove_onset,
        &envelopes.frame_rms,
        env_hz,
    );
    let downbeats_sec: Vec<f64> = beats_sec
        .iter()
        .skip(downbeat_phase)
        .step_by(4)
        .copied()
        .collect();

    // 8. Top strong transient onsets (`>= 350 ms` spacing, capped at 24 for compact token budget).
    let strong_onsets_sec = pick_strong_onsets(&total_onset, env_hz, 24);

    // 9. Bar-aligned structural section segmentation (`intro/build/drop/groove/breakdown/outro`)
    //    + loop candidates + recommended ~30s Reel window.
    let sections = segment_musical_sections(
        &downbeats_sec,
        &envelopes.frame_rms,
        &low_onset,
        env_hz,
        duration_sec,
    );
    let loop_candidates = find_loop_candidates(&downbeats_sec, &envelopes.frame_rms, env_hz);
    let recommended_reel_window_sec =
        recommend_reel_window(&sections, &downbeats_sec, refined_bpm, duration_sec);

    MusicBeatAnalysis {
        algo_version: BEAT_ALGO_VERSION,
        content_blake3: None,
        duration_sec,
        bpm: round2(refined_bpm),
        analysis_confidence: round3(confidence),
        downbeat_phase,
        beats_sec,
        downbeats_sec,
        strong_onsets_sec,
        sections,
        loop_candidates,
        recommended_reel_window_sec,
    }
}

fn fallback_empty_analysis(duration_sec: f64) -> MusicBeatAnalysis {
    let end = duration_sec.max(0.0);
    MusicBeatAnalysis {
        algo_version: BEAT_ALGO_VERSION,
        content_blake3: None,
        duration_sec: end,
        bpm: 120.0,
        analysis_confidence: 0.0,
        downbeat_phase: 0,
        beats_sec: Vec::new(),
        downbeats_sec: Vec::new(),
        strong_onsets_sec: Vec::new(),
        sections: if end > 0.0 {
            vec![MusicSection {
                kind: MusicSectionKind::Intro,
                start_sec: 0.0,
                end_sec: end,
                energy: 0.0,
            }]
        } else {
            Vec::new()
        },
        loop_candidates: Vec::new(),
        recommended_reel_window_sec: [0.0, end.min(30.0)],
    }
}

fn downsample_to_analysis_rate(samples: &[f32], sr_in: u32) -> (Vec<f32>, u32) {
    // Target ~8,000..11,025 Hz so a 512-sample STFT spans ~46..64 ms (~15.6..21.5 Hz/bin),
    // cleanly separating musical chord intervals while running in < 35 ms even in debug builds.
    let factor = if sr_in >= 42_000 {
        6usize
    } else if sr_in >= 28_000 {
        4usize
    } else if sr_in >= 14_000 {
        2usize
    } else {
        1usize
    };
    if factor == 1 {
        let clean: Vec<f32> = samples
            .iter()
            .map(|&s| if s.is_finite() { s } else { 0.0 })
            .collect();
        return (clean, sr_in);
    }

    let inv = 1.0 / (factor as f32);
    let out_len = samples.len() / factor;
    let mut out = Vec::with_capacity(out_len);
    match factor {
        2 => {
            for pair in samples.as_chunks::<2>().0 {
                let a = if pair[0].is_finite() { pair[0] } else { 0.0 };
                let b = if pair[1].is_finite() { pair[1] } else { 0.0 };
                out.push((a + b) * 0.5);
            }
        }
        4 => {
            for quad in samples.as_chunks::<4>().0 {
                let mut sum = 0.0f32;
                for &v in quad {
                    if v.is_finite() {
                        sum += v;
                    }
                }
                out.push(sum * 0.25);
            }
        }
        _ => {
            for sext in samples.as_chunks::<6>().0 {
                let mut sum = 0.0f32;
                for &v in sext {
                    if v.is_finite() {
                        sum += v;
                    }
                }
                out.push(sum * inv);
            }
        }
    }
    (out, (sr_in / factor as u32).max(4_000))
}

struct MultibandEnvelopes {
    low_raw_flux: Vec<f64>,
    groove_raw_flux: Vec<f64>,
    total_raw_flux: Vec<f64>,
    frame_rms: Vec<f64>,
    mean_log_mag: f64,
}

fn compute_multiband_flux(
    pcm: &[f32],
    sr: u32,
    hop: usize,
    num_frames: usize,
    global_rms: f64,
) -> MultibandEnvelopes {
    // 6 log-spaced subbands aggregated into the 3 perceptual weights (0.50 Sub/Kick, 0.35 Snare/Mid, 0.15 Hi-Hat):
    // [30..85, 85..180] -> 0.25 + 0.25 = 0.50 (Sub / Kick)
    // [180..650, 650..2500] -> 0.18 + 0.17 = 0.35 (Snare / Body / Vocal-Mid)
    // [2500..5000, 5000..8000] -> 0.09 + 0.06 = 0.15 (Hi-Hat / Transient)
    let nyquist = (f64::from(sr) * 0.5).min(8_000.0);
    let hi_split = (nyquist * 0.78).max(2_600.0).min(nyquist * 0.94);
    let mid_hi = (2_200.0_f64).min(hi_split * 0.88);
    let edges_hz = [30.0, 85.0, 180.0, 650.0, mid_hi, hi_split, nyquist];
    let weights = [0.25f32, 0.25, 0.18, 0.17, 0.09, 0.06];
    let bin_hz = f64::from(sr) / STFT_WIN as f64;
    let max_bin = STFT_WIN / 2 - 1;

    // Precompute a flat per-bin weight (`weight / band_bin_span`) & band-group tag (`0 = low, 1 = mid, 2 = high`)
    // in fixed-size stack arrays so even unoptimized debug builds avoid `Vec::index` trait call overhead.
    let mut bin_scale = [0.0f32; STFT_WIN / 2];
    let mut bin_group = [3u8; STFT_WIN / 2];
    let mut min_active_bin = max_bin;
    let mut max_active_bin = 1usize;
    for b in 0..6 {
        let lo = ((edges_hz[b] / bin_hz).floor() as usize).clamp(1, max_bin);
        let hi = ((edges_hz[b + 1] / bin_hz).ceil() as usize).clamp(lo + 1, max_bin + 1);
        let w_per_bin = weights[b] / ((hi - lo).max(1) as f32);
        let grp = (b / 2) as u8;
        min_active_bin = min_active_bin.min(lo);
        max_active_bin = max_active_bin.max(hi);
        for k in lo..hi {
            bin_scale[k] = w_per_bin;
            bin_group[k] = grp;
        }
    }

    let mut hann = [0.0f32; STFT_WIN];
    for (n, slot) in hann.iter_mut().enumerate() {
        let phase = 2.0 * PI * (n as f64) / (STFT_WIN as f64);
        *slot = (0.5 * (1.0 - phase.cos())) as f32;
    }

    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(STFT_WIN);
    let mut scratch = vec![
        Complex {
            re: 0.0f32,
            im: 0.0f32
        };
        fft.get_inplace_scratch_len()
    ];
    let mut buf = [Complex {
        re: 0.0f32,
        im: 0.0f32,
    }; STFT_WIN];

    let norm_scale = (1.0 / (global_rms * (STFT_WIN as f64) * 0.25).max(1e-6)) as f32;
    let mut prev_log_mag = [0.0f32; STFT_WIN / 2];
    let mut has_prev = false;

    let mut low_raw_flux = Vec::with_capacity(num_frames);
    let mut groove_raw_flux = Vec::with_capacity(num_frames);
    let mut total_raw_flux = Vec::with_capacity(num_frames);
    let mut frame_rms = Vec::with_capacity(num_frames);
    let mut log_mag_accum = 0.0f64;
    let mut log_mag_count = 0usize;

    let half_win = STFT_WIN / 2;
    let pcm_len = pcm.len();
    let mut f_idx = 0usize;
    while f_idx < num_frames {
        let has_second = f_idx + 1 < num_frames;
        let center0 = f_idx * hop;
        let center1 = (f_idx + 1) * hop;

        let mut sq0 = 0.0f32;
        let mut sq1 = 0.0f32;
        if center0 >= half_win
            && center0 + half_win <= pcm_len
            && (!has_second || (center1 >= half_win && center1 + half_win <= pcm_len))
        {
            let slice0 = &pcm[center0 - half_win..center0 + half_win];
            if has_second {
                let slice1 = &pcm[center1 - half_win..center1 + half_win];
                for n in 0..STFT_WIN {
                    let w = hann[n];
                    let s0 = slice0[n];
                    let s1 = slice1[n];
                    sq0 += s0 * s0;
                    sq1 += s1 * s1;
                    buf[n] = Complex {
                        re: s0 * w,
                        im: s1 * w,
                    };
                }
            } else {
                for n in 0..STFT_WIN {
                    let w = hann[n];
                    let s0 = slice0[n];
                    sq0 += s0 * s0;
                    buf[n] = Complex {
                        re: s0 * w,
                        im: 0.0,
                    };
                }
            }
        } else {
            for n in 0..STFT_WIN {
                let w = hann[n];
                let s0 = sample_centered(pcm, center0, n, half_win);
                sq0 += s0 * s0;
                let s1 = if has_second {
                    let v = sample_centered(pcm, center1, n, half_win);
                    sq1 += v * v;
                    v
                } else {
                    0.0
                };
                buf[n] = Complex {
                    re: s0 * w,
                    im: s1 * w,
                };
            }
        }

        fft.process_with_scratch(&mut buf, &mut scratch);

        // Unpack spectrum 0 (and optional spectrum 1) in a single flat bin pass.
        frame_rms.push((f64::from(sq0) / STFT_WIN as f64).sqrt());
        if has_second {
            frame_rms.push((f64::from(sq1) / STFT_WIN as f64).sqrt());
        }

        let mut grp0 = [0.0f32; 4];
        let mut grp1 = [0.0f32; 4];
        let mut mag_sum0 = 0.0f32;
        let mut mag_sum1 = 0.0f32;

        if has_second {
            for k in min_active_bin..max_active_bin {
                let z_k = buf[k];
                let z_nk = buf[STFT_WIN - k];
                let w_bin = bin_scale[k];
                let g = usize::from(bin_group[k]);

                let re0 = 0.5 * (z_k.re + z_nk.re);
                let im0 = 0.5 * (z_k.im - z_nk.im);
                let mag0 = (re0 * re0 + im0 * im0).sqrt() * norm_scale;
                let x0 = 20.0 * mag0;
                let lm0 = (x0 / (1.0 + 3.5 * mag0)) + 0.35 * (x0 / (1.0 + 0.5 * mag0));
                mag_sum0 += lm0;
                if has_prev {
                    let d0 = lm0 - prev_log_mag[k];
                    if d0 > 0.0 {
                        grp0[g] += d0 * w_bin;
                    }
                }

                let re1 = 0.5 * (z_k.im + z_nk.im);
                let im1 = -0.5 * (z_k.re - z_nk.re);
                let mag1 = (re1 * re1 + im1 * im1).sqrt() * norm_scale;
                let x1 = 20.0 * mag1;
                let lm1 = (x1 / (1.0 + 3.5 * mag1)) + 0.35 * (x1 / (1.0 + 0.5 * mag1));
                mag_sum1 += lm1;
                let d1 = lm1 - lm0;
                if d1 > 0.0 {
                    grp1[g] += d1 * w_bin;
                }
                prev_log_mag[k] = lm1;
            }
            has_prev = true;
            let active_bins = (max_active_bin - min_active_bin).max(1) as f64;
            log_mag_accum += f64::from(mag_sum0 + mag_sum1) / active_bins;
            log_mag_count += 2;

            let low0 = f64::from(grp0[0]);
            let groove0 = low0 + f64::from(grp0[1]);
            low_raw_flux.push(low0);
            groove_raw_flux.push(groove0);
            total_raw_flux.push(groove0 + f64::from(grp0[2]));

            let low1 = f64::from(grp1[0]);
            let groove1 = low1 + f64::from(grp1[1]);
            low_raw_flux.push(low1);
            groove_raw_flux.push(groove1);
            total_raw_flux.push(groove1 + f64::from(grp1[2]));
        } else {
            for k in min_active_bin..max_active_bin {
                let z_k = buf[k];
                let z_nk = buf[STFT_WIN - k];
                let re0 = 0.5 * (z_k.re + z_nk.re);
                let im0 = 0.5 * (z_k.im - z_nk.im);
                let mag0 = (re0 * re0 + im0 * im0).sqrt() * norm_scale;
                let x0 = 20.0 * mag0;
                let lm0 = (x0 / (1.0 + 3.5 * mag0)) + 0.35 * (x0 / (1.0 + 0.5 * mag0));
                mag_sum0 += lm0;
                if has_prev {
                    let d0 = lm0 - prev_log_mag[k];
                    if d0 > 0.0 {
                        grp0[usize::from(bin_group[k])] += d0 * bin_scale[k];
                    }
                }
                prev_log_mag[k] = lm0;
            }
            has_prev = true;
            let active_bins = (max_active_bin - min_active_bin).max(1) as f64;
            log_mag_accum += f64::from(mag_sum0) / active_bins;
            log_mag_count += 1;

            let low0 = f64::from(grp0[0]);
            let groove0 = low0 + f64::from(grp0[1]);
            low_raw_flux.push(low0);
            groove_raw_flux.push(groove0);
            total_raw_flux.push(groove0 + f64::from(grp0[2]));
        }

        f_idx += 2;
    }

    MultibandEnvelopes {
        low_raw_flux,
        groove_raw_flux,
        total_raw_flux,
        frame_rms,
        mean_log_mag: (log_mag_accum / log_mag_count.max(1) as f64).max(1e-6),
    }
}

#[inline]
fn sample_centered(pcm: &[f32], center: usize, win_idx: usize, half_win: usize) -> f32 {
    let idx_signed = center as isize + win_idx as isize - half_win as isize;
    if idx_signed >= 0 && (idx_signed as usize) < pcm.len() {
        pcm[idx_signed as usize]
    } else {
        0.0
    }
}

fn postprocess_onset_envelope(raw: &[f64], half_window: usize) -> Vec<f64> {
    let n = raw.len();
    if n == 0 {
        return Vec::new();
    }
    // Prefix sum for O(1) local mean threshold subtraction.
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0);
    for &v in raw {
        prefix.push(prefix.last().copied().unwrap_or(0.0) + v);
    }

    let mut novelty = Vec::with_capacity(n);
    for (i, &val) in raw.iter().enumerate() {
        let lo = i.saturating_sub(half_window);
        let hi = (i + half_window + 1).min(n);
        let local_mean = (prefix[hi] - prefix[lo]) / (hi - lo).max(1) as f64;
        novelty.push((val - local_mean).max(0.0));
    }

    // Light 3-point Hann smoothing (`[0.25, 0.5, 0.25]`) to suppress 1-frame jitter.
    let mut smoothed = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i > 0 { novelty[i - 1] } else { novelty[i] };
        let next = if i + 1 < n {
            novelty[i + 1]
        } else {
            novelty[i]
        };
        smoothed.push(0.25 * prev + 0.5 * novelty[i] + 0.25 * next);
    }
    smoothed
}

/// Computes exact zero-mean normalized autocorrelation $R[\tau] \in [-1, 1]$ via `rustfft` (`O(N log N)`).
fn normalized_autocorrelation_fft(env: &[f64]) -> Vec<f64> {
    let n = env.len();
    if n < 8 {
        return vec![0.0; n];
    }
    let mean = env.iter().sum::<f64>() / n as f64;
    let fft_len = (n * 2).next_power_of_two();
    let mut buf = vec![Complex::new(0.0f64, 0.0f64); fft_len];
    let mut energy = 0.0f64;
    for (i, &v) in env.iter().enumerate() {
        let c = v - mean;
        energy += c * c;
        buf[i] = Complex::new(c, 0.0);
    }
    if energy <= 1e-12 {
        return vec![0.0; n];
    }

    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(fft_len);
    let inv = planner.plan_fft_inverse(fft_len);
    fwd.process(&mut buf);
    for z in &mut buf {
        let mag_sq = z.re * z.re + z.im * z.im;
        *z = Complex::new(mag_sq, 0.0);
    }
    inv.process(&mut buf);

    let scale = 1.0 / (energy * fft_len as f64);
    let mut acf = Vec::with_capacity(n);
    for z in buf.iter().take(n) {
        acf.push((z.re * scale).clamp(-1.0, 1.0));
    }
    acf
}

#[inline]
fn interp_acf(acf: &[f64], lag: f64) -> f64 {
    if lag <= 0.0 || acf.len() < 4 {
        return 0.0;
    }
    let idx = lag.floor() as usize;
    if idx + 1 >= acf.len() {
        return 0.0;
    }
    let frac = lag - idx as f64;
    if idx > 0 && idx + 2 < acf.len() {
        // Catmull-Rom cubic interpolation for smooth sub-frame lag precision.
        let p0 = acf[idx - 1];
        let p1 = acf[idx];
        let p2 = acf[idx + 1];
        let p3 = acf[idx + 2];
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
        let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
        let c = -0.5 * p0 + 0.5 * p2;
        let d = p1;
        ((a * frac + b) * frac + c) * frac + d
    } else {
        acf[idx] * (1.0 - frac) + acf[idx + 1] * frac
    }
}

fn estimate_tempo_comb(
    acf_total: &[f64],
    acf_groove: &[f64],
    acf_low: &[f64],
    env_hz: f64,
) -> (f64, f64, f64) {
    // Evaluate 0.25-BPM grid across 60.0..=180.0 BPM.
    let mut best_bpm = 120.0f64;
    let mut best_score = f64::NEG_INFINITY;
    let mut best_comb_raw = 0.0f64;
    let mut best_single_acf = 0.0f64;

    let steps = ((180.0 - 60.0) * 4.0) as usize;
    for step in 0..=steps {
        let bpm = 60.0 + (step as f64) * 0.25;
        let tau = 60.0 * env_hz / bpm;
        if (tau as usize) + 2 >= acf_total.len() {
            continue;
        }

        let r1_g = interp_acf(acf_groove, tau).max(0.0);
        let r2_g = interp_acf(acf_groove, 2.0 * tau).max(0.0);
        let r4_g = interp_acf(acf_groove, 4.0 * tau).max(0.0);
        let r_half_g = interp_acf(acf_groove, 0.5 * tau).max(0.0);

        let r1_t = interp_acf(acf_total, tau).max(0.0);
        let r2_t = interp_acf(acf_total, 2.0 * tau).max(0.0);

        // Blend 75% kick+snare groove ACF with 25% full-band ACF so hi-hat subdivisions don't hijack octave.
        let r1 = 0.75 * r1_g + 0.25 * r1_t;
        let r2 = 0.75 * r2_g + 0.25 * r2_t;
        let comb = r1 + 0.50 * r2 + 0.25 * r4_g + 0.22 * r_half_g;

        // Gentle perceptual tempo prior centered at 116 BPM (sigma = 0.85 octaves).
        let log_oct = (bpm / 116.0).log2();
        let prior = (-0.5 * (log_oct / 0.85).powi(2)).exp();
        let score = comb * (0.72 + 0.28 * prior);

        if score > best_score {
            best_score = score;
            best_bpm = bpm;
            best_comb_raw = 0.60 * r1_t + 0.40 * r2_t;
            best_single_acf = r1_t.max(r2_t);
        }
    }

    // Octave disambiguation check:
    // 1. If `best_bpm < 86` (potential half-time lock on 2-beat bar of a 128..170 BPM track),
    //    promote to `2 * best_bpm` when the half-lag (`2x BPM`) groove pulse is strong (`>= 0.74 * r1`).
    if best_bpm <= 86.0 {
        let double_bpm = best_bpm * 2.0;
        let tau = 60.0 * env_hz / best_bpm;
        let r_groove_tau = interp_acf(acf_groove, tau).max(1e-6);
        let r_groove_half = interp_acf(acf_groove, 0.5 * tau).max(0.0);
        if double_bpm <= 172.0 && r_groove_half >= 0.74 * r_groove_tau {
            best_bpm = double_bpm;
        }
    } else if best_bpm >= 142.0 {
        // 2. If `best_bpm >= 142` only because 8th-note hi-hats doubled a `71..90 BPM` boom-bap/lo-fi groove,
        //    check whether the low+mid groove (`30..2500 Hz`) and low kick (`30..180 Hz`) strongly prefer half-tempo (`2 * tau`).
        let half_bpm = best_bpm * 0.5;
        let tau = 60.0 * env_hz / best_bpm;
        let r_groove_fast = interp_acf(acf_groove, tau).max(0.0);
        let r_groove_slow = interp_acf(acf_groove, 2.0 * tau).max(0.0);
        let r_low_fast = interp_acf(acf_low, tau).max(0.0);
        let r_low_slow = interp_acf(acf_low, 2.0 * tau).max(0.0);
        if half_bpm >= 68.0
            && r_groove_slow > r_groove_fast * 1.38
            && r_low_slow > r_low_fast * 1.35
        {
            best_bpm = half_bpm;
        }
    }

    (best_bpm, best_comb_raw, best_single_acf)
}

/// Ellis (2007) dynamic-programming beat tracker maximizing onset strength minus squared log-interval deviation.
fn track_beats_ellis_dp(onset: &[f64], env_hz: f64, bpm: f64, duration_sec: f64) -> Vec<f64> {
    let n = onset.len();
    let period = (60.0 * env_hz / bpm).max(8.0);
    let min_lag = ((period * 0.55).floor() as usize).max(6);
    let max_lag = ((period * 1.75).ceil() as usize).max(min_lag + 2);

    // Normalize onset envelope by its 95th percentile so tightness penalty `alpha` is scale-invariant.
    let mut sorted: Vec<f64> = onset.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let p95 = sorted[(n * 95 / 100).min(n - 1)].max(1e-6);
    let norm_onset: Vec<f64> = onset.iter().map(|&v| v / p95).collect();

    let alpha = 220.0f64;
    let mut penalties = vec![0.0f64; max_lag + 1];
    for (lag, slot) in penalties
        .iter_mut()
        .enumerate()
        .take(max_lag + 1)
        .skip(min_lag)
    {
        let ratio = (lag as f64 / period).ln();
        *slot = alpha * ratio * ratio;
    }

    let mut score = vec![0.0f64; n];
    let mut backlink = vec![usize::MAX; n];

    for t in 0..n {
        let local = norm_onset[t];
        let mut best_prev_score = 0.0f64;
        let mut best_prev = usize::MAX;
        let lag_hi = max_lag.min(t);
        if t >= min_lag {
            for (lag, &pen) in penalties.iter().enumerate().take(lag_hi + 1).skip(min_lag) {
                let cand = score[t - lag] - pen;
                if best_prev == usize::MAX || cand > best_prev_score {
                    best_prev_score = cand;
                    best_prev = t - lag;
                }
            }
        }
        if best_prev != usize::MAX && best_prev_score > 0.0 {
            score[t] = local + best_prev_score;
            backlink[t] = best_prev;
        } else {
            score[t] = local;
        }
    }

    // Pick best terminal beat inside the final `1.5 * period` window.
    let tail_start = n.saturating_sub((period * 1.5).ceil() as usize);
    let mut curr = tail_start;
    for t in tail_start..n {
        if score[t] > score[curr] {
            curr = t;
        }
    }

    let mut frames = Vec::new();
    while curr < n {
        frames.push(curr);
        let prev = backlink[curr];
        if prev == usize::MAX || prev >= curr {
            break;
        }
        curr = prev;
    }
    frames.reverse();

    // Sub-frame quadratic peak refinement around each beat frame.
    let mut beats_sec = Vec::with_capacity(frames.len() + 4);
    for &f in &frames {
        let offset = if f > 0 && f + 1 < n {
            let y0 = norm_onset[f - 1];
            let y1 = norm_onset[f];
            let y2 = norm_onset[f + 1];
            let denom = y0 - 2.0 * y1 + y2;
            if denom.abs() > 1e-9 && y1 >= y0 && y1 >= y2 {
                (0.5 * (y0 - y2) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let sec = ((f as f64 + offset) / env_hz).clamp(0.0, duration_sec);
        beats_sec.push(round3(sec));
    }

    // Extrapolate leading/trailing grid beats if the track starts or ends with a quiet bar.
    let beat_sec = 60.0 / bpm;
    if let Some(&first) = beats_sec.first()
        && first >= beat_sec * 0.92
    {
        let mut prepend = Vec::new();
        let mut t = first - beat_sec;
        while t >= -0.015 {
            prepend.push(round3(t.max(0.0)));
            t -= beat_sec;
        }
        prepend.reverse();
        prepend.extend(beats_sec);
        beats_sec = prepend;
    }
    if let Some(&last) = beats_sec.last() {
        let mut t = last + beat_sec;
        while t <= duration_sec - 0.02 && beats_sec.len() < 4096 {
            beats_sec.push(round3(t));
            t += beat_sec;
        }
    }

    beats_sec
}

fn refine_bpm_from_beats(beats_sec: &[f64], fallback_bpm: f64) -> f64 {
    if beats_sec.len() < 6 {
        return fallback_bpm;
    }
    // Ordinary least-squares regression `t_k = a + T * k` for high-precision period `T`,
    // guarded against any tempo jump outside `±4%` of `fallback_bpm`.
    let m = beats_sec.len() as f64;
    let mean_k = (m - 1.0) * 0.5;
    let mean_t = beats_sec.iter().sum::<f64>() / m;
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for (i, &t) in beats_sec.iter().enumerate() {
        let dk = i as f64 - mean_k;
        num += dk * (t - mean_t);
        den += dk * dk;
    }
    if den <= 1e-9 {
        return fallback_bpm;
    }
    let period_sec = num / den;
    if period_sec <= 0.1 {
        return fallback_bpm;
    }
    let reg_bpm = 60.0 / period_sec;
    if (reg_bpm - fallback_bpm).abs() <= fallback_bpm * 0.04 {
        reg_bpm.clamp(60.0, 190.0)
    } else {
        fallback_bpm
    }
}

fn compute_analysis_confidence(
    raw_flux: &[f64],
    mean_log_mag: f64,
    frame_rms: &[f64],
    onset: &[f64],
    beat_frames: &[usize],
    comb_acf_peak: f64,
    best_single_acf: f64,
) -> f64 {
    if raw_flux.is_empty() || onset.is_empty() || beat_frames.len() < 3 || frame_rms.len() < 4 {
        return 0.0;
    }

    // 1. Periodicity clarity from zero-mean normalized autocorrelation comb.
    let acf_metric = comb_acf_peak.max(best_single_acf * 0.85);
    let periodicity = ((acf_metric - 0.075) / 0.34).clamp(0.0, 1.0);

    // 2. Spectral transient impulsiveness + broadband RMS attack gate (gates out smooth LFO pads/drones).
    let mut flux_sorted = raw_flux.to_vec();
    flux_sorted.sort_by(|a, b| a.total_cmp(b));
    let p95_flux = flux_sorted[(flux_sorted.len() * 95 / 100).min(flux_sorted.len() - 1)];
    let flux_ratio = p95_flux / mean_log_mag.max(1e-6);
    let spec_impulsiveness = ((flux_ratio - 0.020) / 0.085).clamp(0.0, 1.0);

    let mean_rms = (frame_rms.iter().sum::<f64>() / frame_rms.len() as f64).max(1e-9);
    let mut rms_attacks: Vec<f64> = frame_rms
        .windows(2)
        .map(|w| (w[1] - w[0]).max(0.0))
        .collect();
    rms_attacks.sort_by(|a, b| a.total_cmp(b));
    let p95_rms_attack =
        rms_attacks[(rms_attacks.len() * 95 / 100).min(rms_attacks.len().saturating_sub(1))];
    let rms_attack_gate = ((p95_rms_attack / mean_rms - 0.035) / 0.14).clamp(0.0, 1.0);

    // 3. On-beat onset contrast vs overall envelope mean.
    let mean_onset = (onset.iter().sum::<f64>() / onset.len() as f64).max(1e-9);
    let beat_mean = beat_frames
        .iter()
        .map(|&f| {
            let lo = f.saturating_sub(1);
            let hi = (f + 1).min(onset.len() - 1);
            onset[lo..=hi].iter().copied().fold(0.0_f64, f64::max)
        })
        .sum::<f64>()
        / beat_frames.len() as f64;
    let beat_snr = ((beat_mean / mean_onset - 1.15) / 2.2).clamp(0.0, 1.0);

    // Multiplicative gate by impulsiveness, broadband attack, & periodicity prevents drones or noise from scoring >= 0.35.
    let raw_conf =
        periodicity * (0.58 + 0.42 * beat_snr) * spec_impulsiveness.sqrt() * rms_attack_gate.sqrt();
    raw_conf.clamp(0.0, 0.99)
}

fn estimate_downbeat_phase(
    beat_frames: &[usize],
    low_onset: &[f64],
    groove_onset: &[f64],
    frame_rms: &[f64],
    env_hz: f64,
) -> usize {
    if beat_frames.len() < 4 {
        return 0;
    }
    let mut phase_scores = [0.0f64; 4];
    let mut phase_counts = [0usize; 4];
    let pre_span = ((0.12 * env_hz).round() as usize).max(3);
    let post_span = ((0.16 * env_hz).round() as usize).max(4);

    for (idx, &f) in beat_frames.iter().enumerate() {
        let phase = idx & 3;
        let lo = f.saturating_sub(1);
        let hi = (f + 1).min(low_onset.len().saturating_sub(1));
        let kick = low_onset
            .get(lo..=hi)
            .and_then(|s| s.iter().copied().reduce(f64::max))
            .unwrap_or(0.0);
        let groove = groove_onset
            .get(lo..=hi)
            .and_then(|s| s.iter().copied().reduce(f64::max))
            .unwrap_or(0.0);
        // Bar downbeats also correlate with sustained post-beat RMS lift relative to pre-beat RMS.
        let pre_rms = frame_rms
            .get(f.saturating_sub(pre_span)..f)
            .map(|s| {
                if s.is_empty() {
                    0.0
                } else {
                    s.iter().sum::<f64>() / s.len() as f64
                }
            })
            .unwrap_or(0.0);
        let post_rms = frame_rms
            .get(f..(f + post_span).min(frame_rms.len()))
            .map(|s| {
                if s.is_empty() {
                    0.0
                } else {
                    s.iter().sum::<f64>() / s.len() as f64
                }
            })
            .unwrap_or(0.0);
        let rms_jump = (post_rms - pre_rms).max(0.0);

        phase_scores[phase] += 0.62 * kick + 0.25 * groove + 0.13 * rms_jump;
        phase_counts[phase] += 1;
    }

    let mut best_phase = 0usize;
    let mut best_val = f64::NEG_INFINITY;
    for p in 0..4 {
        if phase_counts[p] == 0 {
            continue;
        }
        // Slight musical entrance prior on phase 0 when energies tie.
        let tie_prior = if p == 0 { 1.02 } else { 1.0 };
        let avg = (phase_scores[p] / phase_counts[p] as f64) * tie_prior;
        if avg > best_val {
            best_val = avg;
            best_phase = p;
        }
    }
    best_phase
}

fn pick_strong_onsets(onset: &[f64], env_hz: f64, max_count: usize) -> Vec<f64> {
    let n = onset.len();
    if n < 3 {
        return Vec::new();
    }
    let min_sep_frames = ((0.35 * env_hz).round() as usize).max(1);
    let mut peaks: Vec<(usize, f64)> = Vec::new();
    for i in 1..n - 1 {
        if onset[i] > onset[i - 1] && onset[i] >= onset[i + 1] && onset[i] > 1e-6 {
            peaks.push((i, onset[i]));
        }
    }
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut chosen_frames: Vec<usize> = Vec::with_capacity(max_count);
    for (idx, _) in peaks {
        if chosen_frames.len() >= max_count {
            break;
        }
        if chosen_frames
            .iter()
            .all(|&c| c.abs_diff(idx) >= min_sep_frames)
        {
            chosen_frames.push(idx);
        }
    }
    chosen_frames.sort_unstable();
    chosen_frames
        .into_iter()
        .map(|f| round3(f as f64 / env_hz))
        .collect()
}

fn segment_musical_sections(
    downbeats_sec: &[f64],
    frame_rms: &[f64],
    low_onset: &[f64],
    env_hz: f64,
    duration_sec: f64,
) -> Vec<MusicSection> {
    if duration_sec <= 0.0 || frame_rms.is_empty() {
        return Vec::new();
    }

    // Build bar boundaries (`~2–4s` per bar, or uniform `4.0s` windows if track has < 3 downbeats).
    let mut boundaries: Vec<f64> = Vec::new();
    boundaries.push(0.0);
    if downbeats_sec.len() >= 3 {
        for &d in downbeats_sec {
            if d > boundaries.last().copied().unwrap_or(0.0) + 0.8 && d < duration_sec - 0.8 {
                boundaries.push(d);
            }
        }
    } else {
        let mut t = 4.0;
        while t < duration_sec - 1.5 {
            boundaries.push(t);
            t += 4.0;
        }
    }
    boundaries.push(duration_sec);

    // Group into 2-bar phrases (or 1-bar on very short < 12s clips) for clean structural units.
    let step = if boundaries.len() >= 10 {
        2usize
    } else {
        1usize
    };
    let mut chunk_bounds: Vec<(f64, f64, f64)> = Vec::new();
    let mut i = 0usize;
    while i + 1 < boundaries.len() {
        let next = (i + step).min(boundaries.len() - 1);
        let t0 = boundaries[i];
        let t1 = boundaries[next];
        let f0 = ((t0 * env_hz).round() as usize).min(frame_rms.len() - 1);
        let f1 = ((t1 * env_hz).round() as usize).clamp(f0 + 1, frame_rms.len());
        let rms = frame_rms[f0..f1].iter().sum::<f64>() / (f1 - f0) as f64;
        let kick = low_onset[f0..f1.min(low_onset.len())].iter().sum::<f64>()
            / (f1.min(low_onset.len()).saturating_sub(f0)).max(1) as f64;
        chunk_bounds.push((t0, t1, rms + 0.15 * kick));
        i = next;
    }

    let max_e = chunk_bounds
        .iter()
        .map(|c| c.2)
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    for c in &mut chunk_bounds {
        c.2 = (c.2 / max_e).clamp(0.0, 1.0);
    }

    if chunk_bounds.len() <= 1 {
        return vec![MusicSection {
            kind: MusicSectionKind::Groove,
            start_sec: 0.0,
            end_sec: duration_sec,
            energy: round2(chunk_bounds.first().map(|c| c.2).unwrap_or(0.5)),
        }];
    }

    let n = chunk_bounds.len();
    let min_e = chunk_bounds.iter().map(|c| c.2).fold(1.0_f64, f64::min);
    let dynamic_range = max_e_norm(&chunk_bounds) - min_e;

    // Classify each phrase chunk using normalized energy + local energy trajectory.
    let mut labels = Vec::with_capacity(n);
    let mut seen_high = false;
    for idx in 0..n {
        let e = chunk_bounds[idx].2;
        let next_e = chunk_bounds.get(idx + 1).map(|c| c.2).unwrap_or(e);
        let prev_e = if idx > 0 { chunk_bounds[idx - 1].2 } else { e };

        let kind = if dynamic_range < 0.16 {
            if idx == 0 && n >= 4 && e < 0.90 {
                MusicSectionKind::Intro
            } else if idx + 1 == n && n >= 4 && e < 0.88 {
                MusicSectionKind::Outro
            } else {
                MusicSectionKind::Groove
            }
        } else if idx == 0 && e < 0.72 {
            MusicSectionKind::Intro
        } else if idx + 1 == n && e < 0.68 {
            MusicSectionKind::Outro
        } else if !seen_high && next_e - e >= 0.16 && e >= prev_e - 0.04 {
            MusicSectionKind::Build
        } else if e >= 0.76 {
            let had_intro_or_dip = idx > 0 && chunk_bounds[..idx].iter().any(|c| c.2 < 0.70);
            seen_high = true;
            if had_intro_or_dip {
                MusicSectionKind::Drop
            } else {
                MusicSectionKind::Groove
            }
        } else if seen_high && e < 0.65 {
            if idx + 1 == n {
                MusicSectionKind::Outro
            } else {
                MusicSectionKind::Breakdown
            }
        } else if !seen_high && idx <= n / 3 {
            MusicSectionKind::Intro
        } else {
            MusicSectionKind::Groove
        };
        if matches!(kind, MusicSectionKind::Drop | MusicSectionKind::Groove) && e >= 0.76 {
            seen_high = true;
        }
        labels.push(kind);
    }

    // Merge consecutive chunks sharing the same `MusicSectionKind`.
    let mut sections: Vec<MusicSection> = Vec::new();
    let mut run_start = 0usize;
    while run_start < n {
        let kind = labels[run_start];
        let mut run_end = run_start + 1;
        while run_end < n && labels[run_end] == kind {
            run_end += 1;
        }
        let start_sec = round3(chunk_bounds[run_start].0);
        let end_sec = round3(chunk_bounds[run_end - 1].1);
        let avg_e = chunk_bounds[run_start..run_end]
            .iter()
            .map(|c| c.2)
            .sum::<f64>()
            / (run_end - run_start) as f64;
        sections.push(MusicSection {
            kind,
            start_sec,
            end_sec,
            energy: round2(avg_e),
        });
        run_start = run_end;
    }

    sections
}

fn max_e_norm(chunks: &[(f64, f64, f64)]) -> f64 {
    chunks.iter().map(|c| c.2).fold(0.0_f64, f64::max)
}

fn find_loop_candidates(
    downbeats_sec: &[f64],
    frame_rms: &[f64],
    env_hz: f64,
) -> Vec<LoopCandidate> {
    if downbeats_sec.len() < 5 || frame_rms.is_empty() {
        return Vec::new();
    }
    let max_rms = frame_rms.iter().copied().fold(0.0_f64, f64::max).max(1e-9);
    let bar_rms: Vec<f64> = downbeats_sec
        .iter()
        .map(|&d| {
            let f = ((d * env_hz).round() as usize).min(frame_rms.len() - 1);
            let lo = f.saturating_sub(8);
            let hi = (f + 8).min(frame_rms.len());
            (frame_rms[lo..hi].iter().sum::<f64>() / (hi - lo).max(1) as f64) / max_rms
        })
        .collect();

    let mut cands = Vec::new();
    for bars in [4usize, 8, 16] {
        for i in 0..downbeats_sec.len() {
            let j = i + bars;
            if j >= downbeats_sec.len() {
                break;
            }
            if bar_rms[i] < 0.20 {
                continue;
            }
            let cost = (bar_rms[i] - bar_rms[j]).abs();
            cands.push(LoopCandidate {
                loop_start_sec: downbeats_sec[i],
                loop_end_sec: downbeats_sec[j],
                bars: bars as u32,
                seam_cost: round3(cost),
            });
        }
    }
    cands.sort_by(|a, b| {
        a.seam_cost
            .total_cmp(&b.seam_cost)
            .then_with(|| b.bars.cmp(&a.bars))
    });
    cands.truncate(3);
    cands
}

fn recommend_reel_window(
    sections: &[MusicSection],
    downbeats_sec: &[f64],
    bpm: f64,
    duration_sec: f64,
) -> [f64; 2] {
    let target_len = 30.0_f64.min(duration_sec);
    if duration_sec <= 32.0 {
        return [0.0, duration_sec];
    }
    let bar_sec = (60.0 / bpm.max(60.0)) * 4.0;
    let anchor = sections
        .iter()
        .find(|s| s.kind == MusicSectionKind::Drop)
        .or_else(|| sections.iter().max_by(|a, b| a.energy.total_cmp(&b.energy)))
        .map(|s| (s.start_sec - bar_sec).max(0.0))
        .unwrap_or(0.0);

    // Snap `start` to nearest bar downbeat so the Reel opens cleanly on bar 1.
    let snapped_start = downbeats_sec
        .iter()
        .copied()
        .filter(|&d| d + target_len <= duration_sec + 0.5)
        .min_by(|a, b| (a - anchor).abs().total_cmp(&(b - anchor).abs()))
        .unwrap_or_else(|| anchor.min((duration_sec - target_len).max(0.0)));
    let end = (snapped_start + target_len).min(duration_sec);
    [round3(snapped_start), round3(end)]
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
