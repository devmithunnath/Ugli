//! Relative + neural Silero VAD silence detection from prepared PCM, independent of transcription.
use super::{extract::Cancellation, vad, wav::PcmReader};
use crate::time::{FLICKS_PER_SECOND, Time, TimeRange};
use std::path::Path;

pub const WINDOWS_PER_SECOND: u64 = 100;
pub const WINDOW_FLICKS: i64 = FLICKS_PER_SECOND / WINDOWS_PER_SECOND as i64;
pub const DBFS_FLOOR: f32 = -120.0;

#[derive(Clone, Copy, Debug)]
pub struct SilenceOptions {
    pub db_below_speech: f32,
    pub minimum_duration: Time,
    /// Worker memory budget: default 24 hours at 100 windows/second. A caller
    /// may set a smaller budget. Larger sources fail explicitly, never truncate.
    pub max_windows: usize,
}
impl Default for SilenceOptions {
    fn default() -> Self {
        Self {
            db_below_speech: 25.0,
            minimum_duration: Time(FLICKS_PER_SECOND * 3 / 10),
            max_windows: 24 * 60 * 60 * WINDOWS_PER_SECOND as usize,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SilenceMap {
    pub duration: Time,
    /// Fixed 10ms grid; the last window is clamped to the actual audio duration.
    pub loudness_dbfs: Vec<f32>,
    /// Optional 10ms-aligned Silero VAD neural speech probabilities in `[0.0, 1.0]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vad_speech_prob: Vec<f32>,
    pub speech_level_dbfs: f32,
    pub ranges: Vec<TimeRange>,
}

impl SilenceMap {
    /// Atomically persists a silence map into the project cache directory.
    pub fn write_cached(&self, path: &Path) -> std::io::Result<()> {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Invalid silence cache target",
            ));
        }
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
        let write = (|| {
            let bytes = serde_json::to_vec(self)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            std::fs::write(&temporary, bytes)?;
            std::fs::rename(&temporary, path)
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        write
    }

    /// Reads a cached silence map JSON file safely.
    pub fn read_cached(path: &Path) -> std::io::Result<Self> {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Invalid silence cache file",
            ));
        }
        let bytes = std::fs::read(path)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Re-evaluates silence spans from this map's 10 ms loudness envelope and
    /// neural Silero VAD probabilities using custom duration / threshold parameters.
    /// Returns `(speech_level_dbfs, threshold_dbfs, ranges)`.
    pub fn analyze_with_options(
        &self,
        options: SilenceOptions,
    ) -> Result<(f32, f32, Vec<TimeRange>), SilenceError> {
        let (speech_level, threshold, ranges) = detect_from_loudness_and_vad(
            &self.loudness_dbfs,
            &self.vad_speech_prob,
            self.duration,
            options,
            &Cancellation::default(),
        )?;
        Ok((speech_level, threshold, ranges))
    }
    /// Clamps a PCM-derived silence map to a container's `source.duration` when
    /// codec frame padding makes extracted audio up to one video frame longer
    /// than the probed source duration.
    pub fn clamped_to(mut self, max_duration: Time) -> Self {
        if max_duration <= Time::ZERO {
            self.duration = Time::ZERO;
            self.loudness_dbfs.clear();
            self.vad_speech_prob.clear();
            self.ranges.clear();
            return self;
        }
        if self.duration > max_duration {
            self.duration = max_duration;
            let max_windows = usize::try_from((max_duration.0 - 1) / WINDOW_FLICKS + 1)
                .unwrap_or(self.loudness_dbfs.len());
            self.loudness_dbfs.truncate(max_windows);
            if self.vad_speech_prob.len() > max_windows {
                self.vad_speech_prob.truncate(max_windows);
            }
        }
        self.ranges = self
            .ranges
            .into_iter()
            .filter_map(|range| TimeRange::new(range.start(), range.end().min(max_duration)).ok())
            .collect();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SilenceError {
    #[error("Audio analysis was cancelled.")]
    Cancelled,
    #[error("The silence detection settings aren't supported.")]
    InvalidSettings,
    #[error("The prepared audio couldn't be read. Prepare this source again.")]
    AudioUnreadable,
    #[error("This recording exceeds the audio analysis memory budget.")]
    LimitExceeded,
}

/// Blocking worker API. Retains only one f32 per window plus percentile scratch
/// (at most 8 bytes/window), never a recording-sized sample buffer.
pub fn detect(
    path: &Path,
    options: SilenceOptions,
    cancellation: &Cancellation,
) -> Result<SilenceMap, SilenceError> {
    check_cancelled(cancellation)?;
    if !options.db_below_speech.is_finite()
        || options.db_below_speech <= 0.0
        || options.db_below_speech > 120.0
        || options.minimum_duration <= Time::ZERO
        || options.max_windows == 0
    {
        return Err(SilenceError::InvalidSettings);
    }
    let mut reader = PcmReader::open(path).map_err(|_| SilenceError::AudioUnreadable)?;
    let info = reader.info;
    let count = (u128::from(info.samples) * u128::from(WINDOWS_PER_SECOND))
        .div_ceil(u128::from(info.sample_rate));
    let count = usize::try_from(count).map_err(|_| SilenceError::LimitExceeded)?;
    if count > options.max_windows {
        return Err(SilenceError::LimitExceeded);
    }
    let mut loudness_dbfs = Vec::new();
    loudness_dbfs
        .try_reserve_exact(count)
        .map_err(|_| SilenceError::LimitExceeded)?;
    // Score Silero VAD in bounded 60-second chunks so peak scratch RAM stays <4 MB.
    let vad_chunk_windows = 60 * WINDOWS_PER_SECOND as usize;
    let mut vad_pcm: Vec<f32> = Vec::with_capacity(
        (info.sample_rate as usize) * 60usize.min((count / WINDOWS_PER_SECOND as usize).max(1)),
    );
    let mut vad_chunk_win_count = 0usize;
    let mut vad_speech_prob: Vec<f32> = Vec::new();
    let mut vad_available = true;
    let mut samples =
        vec![0i16; (u64::from(info.sample_rate).div_ceil(WINDOWS_PER_SECOND)) as usize];
    let mut cursor = 0u64;
    for index in 0..count {
        check_cancelled(cancellation)?;
        // Alternating integer frame counts handle rates such as 22050 Hz
        // without accumulating drift from rounded samples/window.
        let end = (((index as u128 + 1) * u128::from(info.sample_rate)
            / u128::from(WINDOWS_PER_SECOND)) as u64)
            .min(info.samples);
        let frames = (end - cursor) as usize;
        let actual = reader
            .read_samples(&mut samples[..frames])
            .map_err(|_| SilenceError::AudioUnreadable)?;
        if actual != frames || frames == 0 {
            return Err(SilenceError::AudioUnreadable);
        }
        let mut sum_sq = 0.0f64;
        for &value in &samples[..frames] {
            let normalized = f32::from(value) / 32768.0;
            if vad_available {
                vad_pcm.push(normalized);
            }
            let n64 = f64::from(normalized);
            sum_sq += n64 * n64;
        }
        let mean_square = sum_sq / frames as f64;
        loudness_dbfs.push(if mean_square == 0.0 {
            DBFS_FLOOR
        } else {
            (10.0 * mean_square.log10()).max(f64::from(DBFS_FLOOR)) as f32
        });
        cursor = end;
        if vad_available {
            vad_chunk_win_count += 1;
            if vad_chunk_win_count >= vad_chunk_windows || index + 1 == count {
                if let Some(chunk_probs) =
                    vad::probabilities_10ms(&vad_pcm, info.sample_rate, vad_chunk_win_count)
                {
                    vad_speech_prob.extend_from_slice(&chunk_probs);
                } else {
                    vad_available = false;
                    vad_speech_prob.clear();
                }
                vad_pcm.clear();
                vad_chunk_win_count = 0;
            }
        }
    }
    let duration = info.duration();
    let (speech_level_dbfs, _threshold, ranges) = detect_from_loudness_and_vad(
        &loudness_dbfs,
        &vad_speech_prob,
        duration,
        options,
        cancellation,
    )?;
    Ok(SilenceMap {
        duration,
        loudness_dbfs,
        vad_speech_prob,
        speech_level_dbfs,
        ranges,
    })
}

/// Evaluates silence intervals directly from a 10 ms loudness envelope.
pub fn detect_from_loudness(
    loudness_dbfs: &[f32],
    duration: Time,
    options: SilenceOptions,
    cancellation: &Cancellation,
) -> Result<(f32, f32, Vec<TimeRange>), SilenceError> {
    detect_from_loudness_and_vad(loudness_dbfs, &[], duration, options, cancellation)
}

/// Evaluates silence intervals from a 10 ms loudness envelope fused with optional
/// 10 ms Silero VAD neural speech probabilities.
///
/// When human speech is present in `vad_speech_prob` (peak >= 0.45):
/// - Soft consonants / quiet speech with `vad >= 0.35` are protected from clipping.
/// - Non-speech noise (room hum, breaths, desk/keyboard clicks) with `vad < 0.25`
///   is classified as silence even when its RMS level sits near the dB threshold.
///
/// When `vad_speech_prob` is empty or contains no neural speech (e.g. synthetic
/// tone fixtures or instrumental demos), falls back cleanly to RMS loudness rules.
pub fn detect_from_loudness_and_vad(
    loudness_dbfs: &[f32],
    vad_speech_prob: &[f32],
    duration: Time,
    options: SilenceOptions,
    cancellation: &Cancellation,
) -> Result<(f32, f32, Vec<TimeRange>), SilenceError> {
    check_cancelled(cancellation)?;
    if !options.db_below_speech.is_finite()
        || options.db_below_speech <= 0.0
        || options.db_below_speech > 120.0
        || options.minimum_duration <= Time::ZERO
        || options.max_windows == 0
    {
        return Err(SilenceError::InvalidSettings);
    }
    let count = loudness_dbfs.len();
    if count == 0 {
        return Ok((DBFS_FLOOR, DBFS_FLOOR, Vec::new()));
    }
    let mut sorted = Vec::new();
    sorted
        .try_reserve_exact(count)
        .map_err(|_| SilenceError::LimitExceeded)?;
    sorted.extend_from_slice(loudness_dbfs);
    // Estimate active speech level at the 92nd percentile so pause-heavy clips
    // (where 70-85% of the recording is room tone) still anchor to real speech.
    let rank = count.saturating_sub((count * 8 / 100).max(1));
    let (_, level, _) = sorted.select_nth_unstable_by(rank, f32::total_cmp);
    let speech_level_dbfs = *level;
    // Room tone is not digital zero. Estimate its lower envelope, while keeping
    // at least 15 dB separation from ordinary speech. A constant-level recording
    // therefore never becomes silence merely because it has a low absolute gain.
    let (_, noise, _) = sorted.select_nth_unstable_by(count / 5, f32::total_cmp);
    let noise_level_dbfs = *noise;
    drop(sorted);
    check_cancelled(cancellation)?;
    let threshold = (speech_level_dbfs - options.db_below_speech)
        .max((noise_level_dbfs + 6.0).min(speech_level_dbfs - 15.0));
    let use_neural_vad = vad_speech_prob.len() == count
        && vad_speech_prob.iter().copied().fold(0.0f32, f32::max)
            >= vad::MIN_PEAK_PROB_FOR_HUMAN_SPEECH;
    // When Silero VAD confirms human speech is present, bridge up to 120ms of brief
    // non-speech transients (breaths, desk taps, clicks) so long silences never shatter.
    let transient_bridge_windows: usize = if use_neural_vad { 12 } else { 5 };
    let mut ranges = Vec::new();
    let mut quiet_start = None;
    let mut quiet_end = 0;
    for (index, &dbfs) in loudness_dbfs.iter().enumerate() {
        check_cancelled(cancellation)?;
        // Digital zero is silence even when the 75th percentile is zero audio.
        // This avoids NaN/-infinity and correctly handles all-silent recordings.
        let rms_quiet = dbfs == DBFS_FLOOR || dbfs < threshold;
        let quiet = if use_neural_vad {
            let p = vad_speech_prob[index];
            if dbfs == DBFS_FLOOR {
                true
            } else if p >= 0.35 {
                // Neural VAD detects human speech (including quiet consonants) — protect it.
                false
            } else if p < 0.20 {
                // Silero VAD is >= 80% confident there is NO human speech (room tone,
                // AC/fan hum, breaths, or clicks): trust neural VAD even on high-room-tone
                // microphones where ambient noise sits only 6–10 dB below speech, guarding
                // only against intentional full-volume non-speech audio (music/SFX).
                rms_quiet || dbfs < speech_level_dbfs - 3.0
            } else {
                rms_quiet
            }
        } else {
            rms_quiet
        };
        if quiet {
            quiet_start.get_or_insert(index);
            quiet_end = index + 1;
        } else if quiet_start.is_some()
            && index.saturating_sub(quiet_end) >= transient_bridge_windows
        {
            let start = quiet_start.take().expect("quiet start exists");
            append_range(
                &mut ranges,
                start,
                Time(quiet_end as i64 * WINDOW_FLICKS),
                options.minimum_duration,
            );
        }
    }
    if let Some(start) = quiet_start {
        append_range(
            &mut ranges,
            start,
            Time(quiet_end as i64 * WINDOW_FLICKS).min(duration),
            options.minimum_duration,
        );
    }
    Ok((speech_level_dbfs, threshold, ranges))
}

fn append_range(ranges: &mut Vec<TimeRange>, start: usize, end: Time, minimum: Time) {
    let start = Time(start as i64 * WINDOW_FLICKS);
    if end.0 - start.0 >= minimum.0 {
        // Nonzero duration and nonnegative start were established above.
        ranges.push(TimeRange::new(start, end).expect("valid quiet window range"));
    }
}
fn check_cancelled(cancellation: &Cancellation) -> Result<(), SilenceError> {
    if cancellation.is_cancelled() {
        Err(SilenceError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neural_vad_protects_soft_speech_and_catches_breath_noise() {
        // 300 windows = 3.0s at 10ms/window:
        // [0.0..1.0s]: normal speech (-16 dBFS, vad=0.90)
        // [1.0..1.3s]: soft trailing consonant (-44 dBFS, vad=0.65) -> MUST BE PROTECTED
        // [1.3..2.1s]: elevated breath/room hum (-28 dBFS, vad=0.05) -> MUST BE SILENCE
        // [2.1..3.0s]: normal speech (-16 dBFS, vad=0.90)
        let mut loudness = vec![-16.0f32; 300];
        let mut vad_prob = vec![0.90f32; 300];
        for i in 100..130 {
            loudness[i] = -44.0;
            vad_prob[i] = 0.65;
        }
        for i in 130..210 {
            loudness[i] = -28.0;
            vad_prob[i] = 0.05;
        }
        let duration = Time(300 * WINDOW_FLICKS);
        let (_, _, ranges) = detect_from_loudness_and_vad(
            &loudness,
            &vad_prob,
            duration,
            SilenceOptions::default(),
            &Cancellation::default(),
        )
        .unwrap();
        assert_eq!(
            ranges.len(),
            1,
            "expected exactly the breath/hum span as silence"
        );
        let r = ranges[0];
        assert!(
            r.start() >= Time(130 * WINDOW_FLICKS),
            "soft consonant at 1.0..1.3s must be protected by neural VAD, got start={:?}",
            r.start()
        );
        assert!(
            r.end() <= Time(210 * WINDOW_FLICKS),
            "silence must end when speech resumes at 2.1s, got end={:?}",
            r.end()
        );
    }

    #[test]
    fn neural_vad_catches_long_silence_with_elevated_room_tone_and_breaths() {
        // Reproduces real microphone conditions: speech at -30 dBFS, room hum oscillating
        // around -39..-35 dBFS (only 5-9 dB below speech!) across a 5-second pause where
        // Silero VAD reports p <= 0.05. Must produce ONE continuous ~5.0s silence range.
        let mut loudness = vec![-30.0f32; 800]; // 8.0s
        let mut vad_prob = vec![0.95f32; 800];
        for i in 150..650 {
            // Oscillating room hum + a -33.5 dB inhale at 3.5s
            loudness[i] = if (350..365).contains(&i) {
                -33.5
            } else if i % 40 < 20 {
                -38.5
            } else {
                -40.5
            };
            vad_prob[i] = 0.02;
        }
        let duration = Time(800 * WINDOW_FLICKS);
        let (_, _, ranges) = detect_from_loudness_and_vad(
            &loudness,
            &vad_prob,
            duration,
            SilenceOptions::default(),
            &Cancellation::default(),
        )
        .unwrap();
        assert_eq!(
            ranges.len(),
            1,
            "elevated room hum must never shatter a neural silence into fragments: {:?}",
            ranges
        );
        assert!(
            ranges[0].duration() >= Time(490 * WINDOW_FLICKS),
            "expected full ~5.0s silence range, got {:?}",
            ranges[0]
        );
    }
}
