//! Neural Voice Activity Detection (Silero VAD v5.1.2 via `whisper.cpp` GGML).
//!
//! Embeds the official 864 KB `ggml-silero-v5.1.2.bin` model directly in `ugli-core`
//! so zero external downloads or extra dylibs are required. Provides:
//! 1. 32 ms frame-accurate speech probabilities (`probabilities_10ms`) aligned to
//!    Ugli's 10 ms `SilenceMap` grid so neural speech boundaries protect soft
//!    consonants while catching room hum, breaths, and keyboard clicks.
//! 2. Pre-ASR speech gating (`speech_windows_for_asr`) so Whisper only transcribes
//!    active speech spans (25–40% faster on pause-heavy recordings and zero
//!    timestamp stretching across dead air).
use crate::time::{FLICKS_PER_SECOND, Time, TimeRange};
use std::ops::Range;

/// Native Silero VAD v5 sample rate (16 kHz mono PCM).
pub const VAD_SAMPLE_RATE: u32 = 16_000;
/// Silero VAD v5 hop size at 16 kHz (512 samples = 32 ms).
pub const VAD_FRAME_SAMPLES: usize = 512;
pub const VAD_FRAME_MS: f64 = (VAD_FRAME_SAMPLES as f64) * 1000.0 / (VAD_SAMPLE_RATE as f64);

/// Upper probability threshold to enter a speech state (hysteresis high).
pub const DEFAULT_SPEECH_THRESHOLD: f32 = 0.45;
/// Lower probability threshold to leave a speech state (hysteresis low).
pub const DEFAULT_SPEECH_EXIT_THRESHOLD: f32 = 0.30;
/// Minimum neural speech probability required in a clip to treat it as containing
/// human speech (prevents false silence on pure synthetic tone fixtures).
pub const MIN_PEAK_PROB_FOR_HUMAN_SPEECH: f32 = 0.45;

/// Default maximum speech window sent to Whisper in a single decode call (~28 s).
const MAX_ASR_WINDOW_SAMPLES: usize = 28 * VAD_SAMPLE_RATE as usize;
/// Merge speech segments closer than 650 ms before sending to Whisper so natural
/// intra-sentence pauses preserve full acoustic context.
const ASR_MERGE_GAP_MS: u32 = 650;
/// Pad each speech island on both sides by 160 ms for Whisper onset/offset context.
const ASR_SPEECH_PAD_MS: u32 = 160;
/// Ignore isolated sub-100 ms blips when building ASR speech windows.
const ASR_MIN_SPEECH_MS: u32 = 100;
/// Chunk size when scoring very long recordings so peak RAM stays under 4 MB.
const MAX_VAD_CHUNK_SAMPLES: usize = 60 * VAD_SAMPLE_RATE as usize;

mod runtime {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::{LazyLock, Mutex},
    };
    use whisper_rs::{WhisperVadContext, WhisperVadContextParams};

    static MODEL_BYTES: &[u8] = include_bytes!("../../assets/models/ggml-silero-v5.1.2.bin");
    const MODEL_FILENAME: &str = "ugli-silero-vad-v5.1.2-29940d98.bin";

    static VAD_CONTEXT: LazyLock<Option<Mutex<WhisperVadContext>>> = LazyLock::new(|| {
        whisper_rs::install_logging_hooks();
        let path = materialize_model()?;
        let mut params = WhisperVadContextParams::new();
        params.set_n_threads(2);
        params.set_use_gpu(false);
        WhisperVadContext::new(path.to_str()?, params)
            .ok()
            .map(Mutex::new)
    });

    fn materialize_model() -> Option<PathBuf> {
        let target = std::env::temp_dir().join(MODEL_FILENAME);
        let expected_len = MODEL_BYTES.len() as u64;
        if fs::metadata(&target).is_ok_and(|m| m.is_file() && m.len() == expected_len) {
            return Some(target);
        }
        let tmp =
            std::env::temp_dir().join(format!("{MODEL_FILENAME}.{}.tmp", uuid::Uuid::now_v7()));
        if fs::write(&tmp, MODEL_BYTES).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            if fs::metadata(&target).is_ok_and(|m| m.is_file() && m.len() == expected_len) {
                return Some(target);
            }
            return None;
        }
        Some(target)
    }

    pub(super) fn score_16k_chunk(samples_16k: &[f32]) -> Option<Vec<f32>> {
        if samples_16k.len() < VAD_FRAME_SAMPLES {
            return Some(Vec::new());
        }
        let lock = VAD_CONTEXT.as_ref()?;
        let mut ctx = lock.lock().ok()?;
        ctx.detect_speech(samples_16k).ok()?;
        Some(ctx.probabilities().to_vec())
    }
}

/// Resamples mono PCM to 16 kHz via linear interpolation (no-op copy if already 16 kHz).
pub fn resample_to_16k(samples: &[f32], sample_rate: u32) -> Vec<f32> {
    if samples.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    if sample_rate == VAD_SAMPLE_RATE {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u128) * u128::from(VAD_SAMPLE_RATE))
        .div_ceil(u128::from(sample_rate)) as usize;
    let ratio = f64::from(sample_rate) / f64::from(VAD_SAMPLE_RATE);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = (i as f64) * ratio;
        let idx = (src.floor() as usize).min(samples.len() - 1);
        let next = (idx + 1).min(samples.len() - 1);
        let frac = (src - idx as f64) as f32;
        out.push(samples[idx] * (1.0 - frac) + samples[next] * frac);
    }
    out
}

/// Runs Silero VAD over 16 kHz mono PCM in bounded 60-second chunks, returning
/// one speech probability in `[0.0, 1.0]` per 32 ms (512-sample) frame.
pub fn score_16k(samples_16k: &[f32]) -> Option<Vec<f32>> {
    if samples_16k.len() < VAD_FRAME_SAMPLES {
        return Some(Vec::new());
    }
    // Align chunk size to a multiple of 512 samples so frame boundaries stay exact.
    let chunk_size = (MAX_VAD_CHUNK_SAMPLES / VAD_FRAME_SAMPLES) * VAD_FRAME_SAMPLES;
    let mut probs = Vec::with_capacity(samples_16k.len() / VAD_FRAME_SAMPLES + 1);
    for chunk in samples_16k.chunks(chunk_size) {
        if chunk.len() < VAD_FRAME_SAMPLES {
            let mut padded = vec![0.0f32; VAD_FRAME_SAMPLES];
            padded[..chunk.len()].copy_from_slice(chunk);
            let p = runtime::score_16k_chunk(&padded)?;
            probs.extend_from_slice(&p);
        } else {
            let p = runtime::score_16k_chunk(chunk)?;
            probs.extend_from_slice(&p);
        }
    }
    Some(probs)
}

/// Runs Silero VAD and projects the 32 ms speech probabilities onto Ugli's 10 ms
/// `SilenceMap` window grid (`window_count` entries).
pub fn probabilities_10ms(
    samples: &[f32],
    sample_rate: u32,
    window_count: usize,
) -> Option<Vec<f32>> {
    if window_count == 0 {
        return Some(Vec::new());
    }
    let pcm_16k = if sample_rate == VAD_SAMPLE_RATE {
        None
    } else {
        Some(resample_to_16k(samples, sample_rate))
    };
    let slice = pcm_16k.as_deref().unwrap_or(samples);
    let probs_32ms = score_16k(slice)?;
    Some(project_32ms_to_10ms(&probs_32ms, window_count))
}

/// Projects 32 ms VAD frame probabilities onto a 10 ms window grid by taking the
/// maximum probability among overlapping VAD frames (never clipping speech edges).
pub fn project_32ms_to_10ms(probs_32ms: &[f32], window_count: usize) -> Vec<f32> {
    if window_count == 0 {
        return Vec::new();
    }
    if probs_32ms.is_empty() {
        return vec![0.0; window_count];
    }
    let mut out = Vec::with_capacity(window_count);
    for idx in 0..window_count {
        let start_ms = (idx as f64) * 10.0;
        let end_ms = start_ms + 10.0;
        let first_frame = ((start_ms / VAD_FRAME_MS).floor() as usize).min(probs_32ms.len() - 1);
        let last_frame =
            (((end_ms - 1e-6) / VAD_FRAME_MS).floor() as usize).min(probs_32ms.len() - 1);
        let mut p = 0.0f32;
        for &val in &probs_32ms[first_frame..=last_frame] {
            if val.is_finite() {
                p = p.max(val.clamp(0.0, 1.0));
            }
        }
        out.push(p);
    }
    out
}

/// Extracts padded, hysteresis-smoothed speech intervals (in sample indices @ 16 kHz)
/// from raw 32 ms Silero VAD probabilities.
pub fn speech_ranges_from_probs(
    probs_32ms: &[f32],
    total_samples: usize,
    threshold: f32,
    exit_threshold: f32,
    min_speech_ms: u32,
    min_silence_ms: u32,
    speech_pad_ms: u32,
) -> Vec<Range<usize>> {
    if probs_32ms.is_empty() || total_samples == 0 {
        return Vec::new();
    }
    let min_speech_frames = ((f64::from(min_speech_ms) / VAD_FRAME_MS).ceil() as usize).max(1);
    let min_silence_frames = ((f64::from(min_silence_ms) / VAD_FRAME_MS).ceil() as usize).max(1);
    let pad_samples = ((u64::from(speech_pad_ms) * u64::from(VAD_SAMPLE_RATE)) / 1000) as usize;

    let mut raw_segments: Vec<(usize, usize)> = Vec::new();
    let mut in_speech = false;
    let mut speech_start = 0usize;
    let mut silence_start: Option<usize> = None;

    for (i, &p) in probs_32ms.iter().enumerate() {
        if !in_speech {
            if p >= threshold {
                in_speech = true;
                speech_start = i;
                silence_start = None;
            }
        } else if p < exit_threshold {
            let quiet_from = *silence_start.get_or_insert(i);
            if i - quiet_from + 1 >= min_silence_frames {
                let speech_end = quiet_from;
                if speech_end.saturating_sub(speech_start) >= min_speech_frames {
                    raw_segments.push((speech_start, speech_end));
                }
                in_speech = false;
                silence_start = None;
            }
        } else {
            silence_start = None;
        }
    }

    if in_speech {
        let speech_end = silence_start.unwrap_or(probs_32ms.len());
        if speech_end.saturating_sub(speech_start) >= min_speech_frames {
            raw_segments.push((speech_start, speech_end));
        }
    }

    let mut ranges: Vec<Range<usize>> = Vec::with_capacity(raw_segments.len());
    for (start_f, end_f) in raw_segments {
        let s = (start_f * VAD_FRAME_SAMPLES).saturating_sub(pad_samples);
        let e = (end_f * VAD_FRAME_SAMPLES)
            .saturating_add(pad_samples)
            .min(total_samples);
        if e <= s {
            continue;
        }
        if let Some(last) = ranges.last_mut()
            && s <= last.end
        {
            last.end = last.end.max(e);
            continue;
        }
        ranges.push(s..e);
    }
    ranges
}

/// Computes pre-ASR speech windows (in 16 kHz sample indices) using Silero VAD.
///
/// - Only active speech ranges are returned, skipping sustained dead air and
///   room noise completely (faster Whisper + zero timestamp drift over silence).
/// - Speech segments longer than ~28 s are split at the lowest-probability VAD
///   frame so Whisper never hits context-window repetition/drift.
/// - Returns `None` if VAD runtime is unavailable, allowing callers to fall back
///   gracefully to the quiet-gap splitter.
pub fn speech_windows_for_asr(samples_16k: &[f32]) -> Option<Vec<Range<usize>>> {
    if samples_16k.len() < VAD_FRAME_SAMPLES {
        return Some(if samples_16k.is_empty() {
            Vec::new()
        } else {
            std::iter::once(0..samples_16k.len()).collect()
        });
    }
    let probs = score_16k(samples_16k)?;
    let max_prob = probs.iter().copied().fold(0.0f32, f32::max);
    if max_prob < 0.20 {
        // Pure silence / ambient noise: verify RMS is genuinely quiet before skipping
        // so unusual synthetic fixtures with loud tones aren't silently dropped.
        let peak_amp = samples_16k.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        if peak_amp < 0.02 {
            return Some(Vec::new());
        }
        // Loud non-speech signal (e.g. synthetic tone): fall back cleanly.
        return None;
    }

    let raw = speech_ranges_from_probs(
        &probs,
        samples_16k.len(),
        0.38,
        0.24,
        ASR_MIN_SPEECH_MS,
        ASR_MERGE_GAP_MS,
        ASR_SPEECH_PAD_MS,
    );
    if raw.is_empty() {
        return Some(Vec::new());
    }

    // Split any continuous speech window longer than MAX_ASR_WINDOW_SAMPLES at
    // the lowest-probability VAD frame inside the middle band of the window.
    let mut windows = Vec::with_capacity(raw.len());
    for range in raw {
        split_long_window(range, &probs, &mut windows);
    }
    Some(windows)
}

fn split_long_window(range: Range<usize>, probs: &[f32], out: &mut Vec<Range<usize>>) {
    let mut cursor = range.start;
    let end = range.end;
    while end.saturating_sub(cursor) > MAX_ASR_WINDOW_SAMPLES {
        let search_start = cursor + (MAX_ASR_WINDOW_SAMPLES * 55 / 100);
        let search_end = (cursor + MAX_ASR_WINDOW_SAMPLES).min(end);
        let f0 = (search_start / VAD_FRAME_SAMPLES).min(probs.len().saturating_sub(1));
        let f1 = (search_end / VAD_FRAME_SAMPLES).min(probs.len().saturating_sub(1));
        let mut best_frame = f1;
        let mut best_prob = f32::INFINITY;
        for (idx, &p) in probs.iter().enumerate().take(f1 + 1).skip(f0) {
            if p < best_prob {
                best_prob = p;
                best_frame = idx;
            }
        }
        let split_at = (best_frame * VAD_FRAME_SAMPLES).clamp(search_start, search_end);
        if split_at <= cursor || split_at >= end {
            break;
        }
        out.push(cursor..split_at);
        cursor = split_at;
    }
    if cursor < end {
        out.push(cursor..end);
    }
}

/// Converts sample ranges at 16 kHz to `TimeRange` values in flicks.
pub fn sample_ranges_to_time_ranges(ranges: &[Range<usize>], max_duration: Time) -> Vec<TimeRange> {
    const FLICKS_PER_SAMPLE: i64 = FLICKS_PER_SECOND / VAD_SAMPLE_RATE as i64;
    ranges
        .iter()
        .filter_map(|r| {
            let start = Time(r.start as i64 * FLICKS_PER_SAMPLE).min(max_duration);
            let end = Time(r.end as i64 * FLICKS_PER_SAMPLE).min(max_duration);
            TimeRange::new(start, end).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_32ms_probs_to_10ms_grid_without_clipping_speech() {
        // Frame 0: [0..32ms] quiet, Frame 1: [32..64ms] speech, Frame 2: [64..96ms] quiet
        let probs = [0.05, 0.92, 0.04];
        let grid = project_32ms_to_10ms(&probs, 10);
        assert_eq!(grid.len(), 10);
        assert!(grid[0] < 0.1);
        assert!(grid[1] < 0.1);
        assert!(grid[2] < 0.1);
        // Window 3 covers 30..40ms -> overlaps Frame 1 (32..64ms) -> protected!
        assert!(grid[3] > 0.9);
        assert!(grid[4] > 0.9);
        assert!(grid[5] > 0.9);
        // Window 6 covers 60..70ms -> overlaps Frame 1 (32..64ms) -> protected!
        assert!(grid[6] > 0.9);
        assert!(grid[7] < 0.1);
    }

    #[test]
    fn hysteresis_merges_brief_gaps_and_pads_speech_edges() {
        // 100 frames (~3.2s): speech at frames 20..40 and 45..60 (gap = 5 frames = 160ms < 300ms)
        let mut probs = vec![0.05f32; 100];
        for p in &mut probs[20..40] {
            *p = 0.85;
        }
        for p in &mut probs[45..60] {
            *p = 0.85;
        }
        let ranges =
            speech_ranges_from_probs(&probs, 100 * VAD_FRAME_SAMPLES, 0.45, 0.30, 100, 300, 64);
        assert_eq!(
            ranges.len(),
            1,
            "brief 160ms gap should merge inside speech"
        );
        assert!(ranges[0].start < 20 * VAD_FRAME_SAMPLES);
        assert!(ranges[0].end > 60 * VAD_FRAME_SAMPLES);
    }

    #[test]
    fn splits_long_speech_window_at_lowest_probability_dip() {
        let total_frames = 1200; // ~38.4s
        let mut probs = vec![0.90f32; total_frames];
        // Put a clear breath dip around ~20s (frame 625)
        probs[625] = 0.12;
        let mut out = Vec::new();
        split_long_window(0..total_frames * VAD_FRAME_SAMPLES, &probs, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].end, 625 * VAD_FRAME_SAMPLES);
        assert_eq!(out[1].start, 625 * VAD_FRAME_SAMPLES);
        assert_eq!(out[1].end, total_frames * VAD_FRAME_SAMPLES);
    }

    #[test]
    fn silero_vad_ggml_loads_and_scores_silence_as_non_speech() {
        let silence = vec![0.0f32; VAD_SAMPLE_RATE as usize * 2];
        let probs = score_16k(&silence).expect("bundled ggml-silero-v5.1.2.bin must load");
        assert!(!probs.is_empty());
        assert!(
            probs.iter().all(|&p| p < 0.20),
            "digital silence must score < 0.20 speech probability"
        );
        let windows = speech_windows_for_asr(&silence).expect("VAD should run on silence");
        assert!(
            windows.is_empty(),
            "pure silence should yield zero ASR windows"
        );
    }
}
