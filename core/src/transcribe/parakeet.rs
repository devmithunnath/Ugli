//! NVIDIA `Parakeet-TDT-0.6B-v3` (`INT8` ONNX) cross-platform speech engine (`LITE-04`).
//!
//! Implements:
//! 1. 25-language European + English locale routing (`supports_parakeet_locale`).
//! 2. Crash-resumable, SHA-256-verified model bundle installer (`encoder-model.int8.onnx`,
//!    `decoder_joint-model.int8.onnx`, `nemo128.onnx`, `vocab.txt`) pinned to immutable upstream
//!    commit `8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce` inside `<speech_models_dir>/parakeet-tdt-0.6b-v3-int8/`.
//! 3. Dual Mel frontend: executes upstream `nemo128.onnx` (`waveforms` + `waveforms_lens` ->
//!    `features` `[1, 128, T]` + `features_lens`) when present in `bundle_dir`, or pure-Rust
//!    `128`-bin (or `80`-bin auto-detected) Slaney Log-Mel spectrogram extraction (`16 kHz`,
//!    `25 ms` Hann, `10 ms` hop, `512`-pt `rustfft`, per-feature mean/variance normalization).
//! 4. Name-bound stateful Token-and-Duration Transducer (TDT) greedy decoder resolving
//!    `outputs`, `prednet_lengths`, `output_states_1`, and `output_states_2` by tensor name,
//!    bounded `<= 30s` FastConformer windowing (preventing `O(T^2)` self-attention OOM), and
//!    non-blocking cancellable worker execution via `ParakeetTranscriber`.

use super::{TranscribeError, TranscribeRequest, Transcriber, WordTiming};
use crate::{
    audio::{vad, wav::PcmReader},
    onnx_runtime::new_ort_session_from_file,
    time::FLICKS_PER_SECOND,
};
use futures_channel::oneshot;
use ort::{
    session::{Session, SessionInputValue},
    value::{Tensor, TensorElementType, ValueType},
};
use reqwest::{StatusCode, blocking::Client, header};
use rustfft::{FftPlanner, num_complex::Complex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    f32::consts::PI,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub const PARAKEET_ENGINE_ID: &str = "parakeet-tdt-0.6b-v3-int8";
pub const PARAKEET_BUNDLE_SUBDIR: &str = "parakeet-tdt-0.6b-v3-int8";
/// Immutable upstream HuggingFace revision for `istupakov/parakeet-tdt-0.6b-v3-onnx`.
pub const PARAKEET_UPSTREAM_REVISION: &str = "8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce";

/// Audio sample rate expected by `Parakeet-TDT-0.6B-v3` (`16,000 Hz`).
pub const PARAKEET_SAMPLE_RATE: u32 = 16_000;
const PER_SAMPLE_FLICKS: i64 = FLICKS_PER_SECOND / (PARAKEET_SAMPLE_RATE as i64);
/// `10 ms` Mel hop × `8×` FastConformer subsampling = `80 ms` per encoder frame (`56,448,000` flicks).
pub const PARAKEET_ENCODER_FRAME_FLICKS: i64 = (FLICKS_PER_SECOND / 100) * 8;
/// Native Mel feature dimension of `Parakeet-TDT-0.6B-v3` (`features_size = 128`).
pub const DEFAULT_PARAKEET_MEL_BINS: usize = 128;
/// Hard maximum window length (`30s` @ `16 kHz` = `480,000` samples) per FastConformer pass to bound `O(T^2)` RAM.
pub const MAX_PARAKEET_WINDOW_SAMPLES: usize = 30 * (PARAKEET_SAMPLE_RATE as usize);
const MIN_SPLIT_SEARCH_SAMPLES: usize = 24 * (PARAKEET_SAMPLE_RATE as usize);
const WIN_SAMPLES: usize = 400; // 25 ms @ 16 kHz
const HOP_SAMPLES: usize = 160; // 10 ms @ 16 kHz
const FFT_SIZE: usize = 512;
const PREEMPH: f32 = 0.97;
const TDT_NUM_DURATIONS: usize = 5; // [0, 1, 2, 3, 4] encoder steps
const MAX_SYMBOLS_PER_STEP: usize = 6;

/// 25 European languages natively supported by `Parakeet-TDT-0.6B-v3` (`CC-BY-4.0`).
pub const PARAKEET_SUPPORTED_LANGUAGES: &[&str] = &[
    "en", "de", "es", "fr", "it", "pt", "nl", "pl", "ro", "sv", "da", "no", "fi", "cs", "sk", "hu",
    "bg", "hr", "sl", "uk", "ru", "el", "lt", "lv", "et",
];

/// Common spoken filler/disfluency tokens retained verbatim for Ugli filler/retake cuts.
pub const VERBATIM_FILLER_TOKENS: &[&str] = &[
    "um", "uh", "umm", "uhh", "er", "erm", "ah", "ahh", "hmm", "hm", "mm",
];

/// Returns `true` when `locale` (`"en"`, `"en-US"`, `"fr_FR"`, `"auto"`, etc.) is supported by
/// `Parakeet-TDT-0.6B-v3`. Non-European languages (e.g. `"ja"`, `"zh"`, `"hi"`, `"ar"`) return
/// `false` so headless routing selects `Whisper Large-v3-Turbo` automatically.
pub fn supports_parakeet_locale(locale: &str) -> bool {
    let trimmed = locale.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return true;
    }
    let primary = trimmed
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let normalized = match primary.as_str() {
        "nb" | "nn" => "no",
        other => other,
    };
    PARAKEET_SUPPORTED_LANGUAGES.contains(&normalized)
}

/// Returns `true` if `word` (after stripping surrounding punctuation) is a spoken filler word.
pub fn is_spoken_filler_word(word: &str) -> bool {
    let cleaned: String = word
        .chars()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect();
    VERBATIM_FILLER_TOKENS.contains(&cleaned.as_str())
}

/// Converts a `file://` URI into a platform-safe local [`PathBuf`], handling both Windows
/// drive-letter URIs (`file:///C:/Users/...` -> `C:/Users/...`) and POSIX paths (`file:///tmp/...` -> `/tmp/...`).
pub fn file_url_to_local_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
    {
        return Some(PathBuf::from(&rest[1..]));
    }
    Some(PathBuf::from(rest))
}

/// Single file entry in a verified `Parakeet-TDT-0.6B-v3` ONNX model bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParakeetArtifactFile {
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Pinned manifest for `parakeet-tdt-0.6b-v3-int8` (`istupakov/parakeet-tdt-0.6b-v3-onnx`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParakeetBundleSpec {
    pub model_id: String,
    pub files: Vec<ParakeetArtifactFile>,
}

impl ParakeetBundleSpec {
    /// Pinned INT8 bundle definition (`encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx`,
    /// `nemo128.onnx`, and `vocab.txt` at immutable commit `8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce`).
    pub fn default_int8() -> Self {
        let base = std::env::var("UGLI_PARAKEET_MIRROR_URL").unwrap_or_else(|_| {
            format!(
                "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/{PARAKEET_UPSTREAM_REVISION}"
            )
        });
        let base = base.trim_end_matches('/');
        Self {
            model_id: PARAKEET_ENGINE_ID.to_owned(),
            files: vec![
                ParakeetArtifactFile {
                    file_name: "encoder-model.int8.onnx".to_owned(),
                    url: format!("{base}/encoder-model.int8.onnx"),
                    sha256: "6139d2fa7e1b086097b277c7149725edbab89cc7c7ae64b23c741be4055aff09"
                        .to_owned(),
                    size_bytes: 652_183_999,
                },
                ParakeetArtifactFile {
                    file_name: "decoder_joint-model.int8.onnx".to_owned(),
                    url: format!("{base}/decoder_joint-model.int8.onnx"),
                    sha256: "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70"
                        .to_owned(),
                    size_bytes: 18_202_004,
                },
                ParakeetArtifactFile {
                    file_name: "nemo128.onnx".to_owned(),
                    url: format!("{base}/nemo128.onnx"),
                    sha256: "a9fde1486ebfcc08f328d75ad4610c67835fea58c73ba57e3209a6f6cf019e9f"
                        .to_owned(),
                    size_bytes: 139_764,
                },
                ParakeetArtifactFile {
                    file_name: "vocab.txt".to_owned(),
                    url: format!("{base}/vocab.txt"),
                    sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d"
                        .to_owned(),
                    size_bytes: 93_939,
                },
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParakeetInstallError {
    Io(String),
    Network(String),
    VerificationFailed {
        file_name: String,
        expected_sha256: String,
        actual_sha256: String,
    },
    Cancelled,
}

impl std::fmt::Display for ParakeetInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(m) => write!(f, "Parakeet storage error: {m}"),
            Self::Network(m) => write!(f, "Parakeet download error: {m}"),
            Self::VerificationFailed {
                file_name,
                expected_sha256,
                actual_sha256,
            } => write!(
                f,
                "SHA-256 verification failed for `{file_name}` (expected {expected_sha256}, got {actual_sha256})"
            ),
            Self::Cancelled => write!(f, "Parakeet download cancelled"),
        }
    }
}

impl std::error::Error for ParakeetInstallError {}

/// Default directory `<speech_models_dir>/parakeet-tdt-0.6b-v3-int8`.
pub fn default_parakeet_bundle_dir() -> PathBuf {
    crate::settings::paths::OsPaths::resolve()
        .map(|p| p.speech_models_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("Ugli/SpeechModels"))
        .join(PARAKEET_BUNDLE_SUBDIR)
}

pub fn sha256_file_hex(path: &Path) -> io::Result<(String, u64)> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}

/// Verifies every file in `bundle_dir` against `spec`'s exact byte sizes and SHA-256 digests.
pub fn verify_parakeet_bundle(
    bundle_dir: &Path,
    spec: &ParakeetBundleSpec,
) -> Result<(), ParakeetInstallError> {
    for art in &spec.files {
        let path = bundle_dir.join(&art.file_name);
        let meta = fs::metadata(&path)
            .map_err(|e| ParakeetInstallError::Io(format!("missing `{}`: {e}", art.file_name)))?;
        if meta.len() != art.size_bytes {
            return Err(ParakeetInstallError::VerificationFailed {
                file_name: art.file_name.clone(),
                expected_sha256: art.sha256.clone(),
                actual_sha256: format!("size_mismatch:{}", meta.len()),
            });
        }
        let (digest, _) = sha256_file_hex(&path)
            .map_err(|e| ParakeetInstallError::Io(format!("read `{}`: {e}", art.file_name)))?;
        if !digest.eq_ignore_ascii_case(&art.sha256) {
            return Err(ParakeetInstallError::VerificationFailed {
                file_name: art.file_name.clone(),
                expected_sha256: art.sha256.clone(),
                actual_sha256: digest,
            });
        }
    }
    Ok(())
}

/// Downloads (or resumes from `.part` partial files) and SHA-256-verifies a `Parakeet-TDT-0.6B-v3`
/// model bundle into `bundle_dir`, writing `parakeet-active.json` atomically only after every
/// artifact passes verification. Never clobbers an existing verified file on hash mismatch.
pub fn install_or_verify_parakeet_bundle(
    bundle_dir: &Path,
    spec: &ParakeetBundleSpec,
    cancel: Option<&AtomicBool>,
    mut on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<PathBuf, ParakeetInstallError> {
    fs::create_dir_all(bundle_dir)
        .map_err(|e| ParakeetInstallError::Io(format!("create_dir_all: {e}")))?;
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(bundle_dir.join("install.lock"))
        .map_err(|e| ParakeetInstallError::Io(format!("open install.lock: {e}")))?;
    lock_file
        .lock()
        .map_err(|e| ParakeetInstallError::Io(format!("lock install.lock: {e}")))?;

    let total_bytes: u64 = spec.files.iter().map(|f| f.size_bytes).sum();
    let mut completed_bytes = 0u64;
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;

    for art in &spec.files {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(ParakeetInstallError::Cancelled);
        }
        let dest = bundle_dir.join(&art.file_name);
        if dest.is_file()
            && let Ok((digest, len)) = sha256_file_hex(&dest)
            && len == art.size_bytes
            && digest.eq_ignore_ascii_case(&art.sha256)
        {
            completed_bytes += art.size_bytes;
            if let Some(cb) = on_progress.as_deref_mut() {
                cb(completed_bytes, total_bytes);
            }
            continue;
        }

        let part_path = bundle_dir.join(format!("{}.{}.part", art.file_name, &art.sha256[..12]));
        let mut offset = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        if offset > art.size_bytes {
            let _ = fs::remove_file(&part_path);
            offset = 0;
        }

        if let Some(src_path) = file_url_to_local_path(&art.url) {
            if offset < art.size_bytes {
                let mut src_file = File::open(&src_path).map_err(|e| {
                    ParakeetInstallError::Network(format!(
                        "open mirror `{}`: {e}",
                        src_path.display()
                    ))
                })?;
                src_file
                    .seek(SeekFrom::Start(offset))
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                let mut out = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part_path)
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                let mut buf = vec![0u8; 128 * 1024];
                let mut cur = offset;
                loop {
                    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                        return Err(ParakeetInstallError::Cancelled);
                    }
                    let n = src_file
                        .read(&mut buf)
                        .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])
                        .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                    cur += n as u64;
                    if let Some(cb) = on_progress.as_deref_mut() {
                        cb(completed_bytes + cur.min(art.size_bytes), total_bytes);
                    }
                }
                out.sync_all()
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
            }
        } else if offset < art.size_bytes {
            let mut req = client.get(&art.url);
            if offset > 0 {
                req = req.header(header::RANGE, format!("bytes={offset}-"));
            }
            let mut resp = req
                .send()
                .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
            let status = resp.status();
            let mut out = if offset > 0 && status == StatusCode::PARTIAL_CONTENT {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part_path)
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?
            } else if status.is_success() {
                offset = 0;
                File::create(&part_path).map_err(|e| ParakeetInstallError::Io(e.to_string()))?
            } else {
                return Err(ParakeetInstallError::Network(format!(
                    "HTTP {status} for `{}`",
                    art.file_name
                )));
            };
            let mut buf = vec![0u8; 128 * 1024];
            let mut cur = offset;
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                    return Err(ParakeetInstallError::Cancelled);
                }
                let n = resp
                    .read(&mut buf)
                    .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                cur += n as u64;
                if let Some(cb) = on_progress.as_deref_mut() {
                    cb(completed_bytes + cur.min(art.size_bytes), total_bytes);
                }
            }
            out.sync_all()
                .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
        }

        let (digest, len) = sha256_file_hex(&part_path)
            .map_err(|e| ParakeetInstallError::Io(format!("hash `{}`: {e}", art.file_name)))?;
        if len != art.size_bytes || !digest.eq_ignore_ascii_case(&art.sha256) {
            let _ = fs::remove_file(&part_path);
            return Err(ParakeetInstallError::VerificationFailed {
                file_name: art.file_name.clone(),
                expected_sha256: art.sha256.clone(),
                actual_sha256: if len != art.size_bytes {
                    format!("size:{len}!=expected:{}:{digest}", art.size_bytes)
                } else {
                    digest
                },
            });
        }
        fs::rename(&part_path, &dest)
            .map_err(|e| ParakeetInstallError::Io(format!("commit `{}`: {e}", art.file_name)))?;
        completed_bytes += art.size_bytes;
    }

    let tmp_manifest = bundle_dir.join(".parakeet-active.json.tmp");
    let manifest_bytes = serde_json::to_vec_pretty(spec)
        .map_err(|e| ParakeetInstallError::Io(format!("serialize manifest: {e}")))?;
    fs::write(&tmp_manifest, manifest_bytes)
        .map_err(|e| ParakeetInstallError::Io(format!("write active manifest: {e}")))?;
    fs::rename(&tmp_manifest, bundle_dir.join("parakeet-active.json"))
        .map_err(|e| ParakeetInstallError::Io(format!("commit active manifest: {e}")))?;

    Ok(bundle_dir.to_path_buf())
}

fn hz_to_mel_slaney(hz: f32) -> f32 {
    const F_SP: f32 = 200.0 / 3.0;
    const MIN_LOG_HZ: f32 = 1000.0;
    const MIN_LOG_MEL: f32 = MIN_LOG_HZ / F_SP;
    let logstep = (6.4_f32).ln() / 27.0;
    if hz < MIN_LOG_HZ {
        hz / F_SP
    } else {
        MIN_LOG_MEL + (hz / MIN_LOG_HZ).ln() / logstep
    }
}

fn mel_to_hz_slaney(mel: f32) -> f32 {
    const F_SP: f32 = 200.0 / 3.0;
    const MIN_LOG_HZ: f32 = 1000.0;
    const MIN_LOG_MEL: f32 = MIN_LOG_HZ / F_SP;
    let logstep = (6.4_f32).ln() / 27.0;
    if mel < MIN_LOG_MEL {
        mel * F_SP
    } else {
        MIN_LOG_HZ * (logstep * (mel - MIN_LOG_MEL)).exp()
    }
}

fn build_slaney_mel_filterbank(mel_bins: usize) -> Vec<Vec<(usize, f32)>> {
    let bins = mel_bins.max(1);
    let n_freqs = FFT_SIZE / 2 + 1;
    let f_min = 0.0_f32;
    let f_max = (PARAKEET_SAMPLE_RATE as f32) * 0.5;
    let mel_min = hz_to_mel_slaney(f_min);
    let mel_max = hz_to_mel_slaney(f_max);
    let mel_pts: Vec<f32> = (0..(bins + 2))
        .map(|i| {
            let m = mel_min + (mel_max - mel_min) * (i as f32) / ((bins + 1) as f32);
            mel_to_hz_slaney(m)
        })
        .collect();
    let fft_freqs: Vec<f32> = (0..n_freqs)
        .map(|k| (k as f32) * (PARAKEET_SAMPLE_RATE as f32) / (FFT_SIZE as f32))
        .collect();

    let mut banks = Vec::with_capacity(bins);
    for m in 0..bins {
        let left = mel_pts[m];
        let center = mel_pts[m + 1];
        let right = mel_pts[m + 2];
        let enorm = 2.0 / (right - left).max(1e-6);
        let mut weights = Vec::new();
        for (k, &freq) in fft_freqs.iter().enumerate() {
            let w = if freq >= left && freq <= center && center > left {
                (freq - left) / (center - left)
            } else if freq > center && freq <= right && right > center {
                (right - freq) / (right - center)
            } else {
                0.0
            };
            if w > 0.0 {
                weights.push((k, w * enorm));
            }
        }
        banks.push(weights);
    }
    banks
}

/// Computes normalized `[1, mel_bins, num_frames]` Slaney Log-Mel spectrogram features from `16 kHz`
/// mono PCM, matching NeMo `AudioToMelSpectrogramPreprocessor` (`25 ms` Hann, `10 ms` hop, `0.97` pre-emphasis).
pub fn extract_parakeet_log_mel(samples_16k: &[f32], mel_bins: usize) -> (Vec<f32>, usize) {
    let bins = mel_bins.max(1);
    if samples_16k.is_empty() {
        return (vec![0.0; bins], 1);
    }
    let num_frames = (samples_16k.len().saturating_sub(1) / HOP_SAMPLES) + 1;
    let hann: Vec<f32> = (0..WIN_SAMPLES)
        .map(|n| 0.5 - 0.5 * (2.0 * PI * (n as f32) / (WIN_SAMPLES as f32)).cos())
        .collect();
    let filterbank = build_slaney_mel_filterbank(bins);
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);

    // Row-major `[bins, num_frames]` so ONNX tensor shape `[1, bins, T]` is contiguous!
    let mut mel = vec![0.0_f32; bins * num_frames];
    let mut fft_buf = vec![
        Complex {
            re: 0.0_f32,
            im: 0.0_f32
        };
        FFT_SIZE
    ];
    let n_freqs = FFT_SIZE / 2 + 1;
    let mut power = vec![0.0_f32; n_freqs];
    let center_pad = WIN_SAMPLES / 2;

    for frame_idx in 0..num_frames {
        let start_center = frame_idx * HOP_SAMPLES;
        fft_buf.fill(Complex { re: 0.0, im: 0.0 });
        for i in 0..WIN_SAMPLES {
            let src_pos = (start_center + i) as isize - (center_pad as isize);
            let cur = if src_pos >= 0 && (src_pos as usize) < samples_16k.len() {
                samples_16k[src_pos as usize]
            } else {
                0.0
            };
            let prev = if src_pos > 0 && ((src_pos - 1) as usize) < samples_16k.len() {
                samples_16k[(src_pos - 1) as usize]
            } else {
                cur
            };
            let emphasized = cur - PREEMPH * prev;
            fft_buf[i].re = emphasized * hann[i];
        }
        fft.process(&mut fft_buf);
        for (k, p_out) in power.iter_mut().enumerate() {
            let c = fft_buf[k];
            *p_out = c.re * c.re + c.im * c.im;
        }
        for (b_idx, bank) in filterbank.iter().enumerate() {
            let mut sum = 0.0_f32;
            for &(k, weight) in bank {
                sum += power[k] * weight;
            }
            mel[b_idx * num_frames + frame_idx] = (sum + 1e-5).ln();
        }
    }

    // Per-feature zero-mean unit-variance normalization across time `T` (accumulated in `f64` for zero drift)
    if num_frames > 1 {
        let inv_t = 1.0 / (num_frames as f64);
        for b_idx in 0..bins {
            let row = &mut mel[b_idx * num_frames..(b_idx + 1) * num_frames];
            let mean: f64 = row.iter().map(|&v| f64::from(v)).sum::<f64>() * inv_t;
            let var: f64 = row
                .iter()
                .map(|&v| {
                    let d = f64::from(v) - mean;
                    d * d
                })
                .sum::<f64>()
                * inv_t;
            let inv_std = (1.0 / (var.sqrt() + 1e-5)) as f32;
            let mean_f32 = mean as f32;
            for v in row.iter_mut() {
                *v = (*v - mean_f32) * inv_std;
            }
        }
    }

    (mel, num_frames)
}

/// Native `128`-bin Slaney Log-Mel frontend for `Parakeet-TDT-0.6B-v3`.
pub fn extract_parakeet_log_mel_128(samples_16k: &[f32]) -> (Vec<f32>, usize) {
    extract_parakeet_log_mel(samples_16k, DEFAULT_PARAKEET_MEL_BINS)
}

/// Legacy `80`-bin Slaney Log-Mel frontend for older Conformer variants.
pub fn extract_parakeet_log_mel_80(samples_16k: &[f32]) -> (Vec<f32>, usize) {
    extract_parakeet_log_mel(samples_16k, 80)
}

/// Emitted TDT subword token span on the `80 ms` encoder frame grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TdtTokenSpan {
    pub token_id: usize,
    pub start_frame: usize,
    pub end_frame: usize,
    pub confidence_permille: u16,
}

fn softmax_prob_permille(logits: &[f32], chosen_idx: usize) -> u16 {
    if logits.is_empty() || chosen_idx >= logits.len() {
        return 500;
    }
    let max_l = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if !max_l.is_finite() {
        return 500;
    }
    let sum_exp: f32 = logits.iter().map(|&v| (v - max_l).exp()).sum();
    if sum_exp <= 0.0 || !sum_exp.is_finite() {
        return 500;
    }
    let prob = ((logits[chosen_idx] - max_l).exp() / sum_exp).clamp(0.0, 1.0);
    (prob * 1000.0).round().clamp(1.0, 1000.0) as u16
}

fn argmax(slice: &[f32]) -> usize {
    let mut best_i = 0usize;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &v) in slice.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best_i = i;
        }
    }
    best_i
}

/// Converts TDT subword token spans + SentencePiece vocabulary (`▁` word-boundary prefix)
/// into monotonic, non-overlapping source-clock [`WordTiming`]s while preserving raw spoken
/// fillers (`"um"`, `"uh"`, `"er"`, `"ah"`) and attached punctuation.
pub fn tdt_tokens_to_word_timings(
    tokens: &[TdtTokenSpan],
    vocab: &[String],
    blank_id: usize,
    window_start_flicks: i64,
    window_end_flicks: i64,
) -> Vec<WordTiming> {
    if window_end_flicks <= window_start_flicks {
        return Vec::new();
    }

    struct RawWord {
        text: String,
        start_frame: usize,
        end_frame: usize,
        conf_sum: u64,
        conf_count: u64,
    }

    let mut raw_words: Vec<RawWord> = Vec::new();
    for span in tokens {
        if span.token_id == blank_id || span.token_id >= vocab.len() {
            continue;
        }
        let piece = vocab[span.token_id].as_str();
        if piece.is_empty()
            || piece == "<blk>"
            || piece == "<blank>"
            || piece == "<unk>"
            || piece == "<pad>"
            || (piece.starts_with("<|") && piece.ends_with("|>"))
        {
            continue;
        }
        let starts_new_word = piece.starts_with('▁') || piece.starts_with(' ');
        let cleaned = piece.trim_start_matches(['▁', ' ']);
        if cleaned.is_empty() {
            continue;
        }
        let is_pure_punct = cleaned.chars().all(|c| !c.is_alphanumeric());
        if (starts_new_word || raw_words.is_empty()) && !(is_pure_punct && !raw_words.is_empty()) {
            raw_words.push(RawWord {
                text: cleaned.to_owned(),
                start_frame: span.start_frame,
                end_frame: span.end_frame.max(span.start_frame + 1),
                conf_sum: u64::from(span.confidence_permille),
                conf_count: 1,
            });
        } else if let Some(last) = raw_words.last_mut() {
            last.text.push_str(cleaned);
            last.end_frame = last.end_frame.max(span.end_frame.max(last.start_frame + 1));
            last.conf_sum += u64::from(span.confidence_permille);
            last.conf_count += 1;
        }
    }

    raw_words.retain(|w| !w.text.trim().is_empty());
    if raw_words.is_empty() {
        return Vec::new();
    }

    let min_word_flicks = FLICKS_PER_SECOND / 100; // 10 ms minimum word span
    let n = raw_words.len();
    let mut out = Vec::with_capacity(n);
    let mut cursor = window_start_flicks;

    for (idx, w) in raw_words.into_iter().enumerate() {
        let remaining_words = (n - 1 - idx) as i64;
        let latest_start =
            (window_end_flicks - (remaining_words + 1) * min_word_flicks).max(window_start_flicks);
        if cursor > latest_start {
            break;
        }
        let raw_start = window_start_flicks
            .saturating_add((w.start_frame as i64).saturating_mul(PARAKEET_ENCODER_FRAME_FLICKS));
        let raw_end = window_start_flicks
            .saturating_add((w.end_frame as i64).saturating_mul(PARAKEET_ENCODER_FRAME_FLICKS));
        let start_flicks = raw_start.clamp(cursor, latest_start);
        let latest_end = (window_end_flicks - remaining_words * min_word_flicks)
            .max(start_flicks + min_word_flicks)
            .min(window_end_flicks);
        if latest_end <= start_flicks {
            break;
        }
        let end_flicks = raw_end.max(start_flicks + min_word_flicks).min(latest_end);
        cursor = end_flicks;
        let conf = (w.conf_sum / w.conf_count.max(1)).clamp(1, 1000) as u16;
        out.push(WordTiming {
            speaker: None,
            confidence_permille: Some(conf),
            text: w.text,
            start_flicks,
            end_flicks,
        });
    }

    out
}

fn parse_vocab_file(path: &Path) -> Result<(Vec<String>, usize), TranscribeError> {
    let raw = fs::read_to_string(path).map_err(|_| TranscribeError::ModelMissing)?;
    let mut entries: Vec<(usize, String)> = Vec::new();
    for (line_idx, line) in raw.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        if let Some((tok, id_str)) = line.rsplit_once(' ')
            && !tok.is_empty()
            && let Ok(parsed_id) = id_str.trim().parse::<usize>()
        {
            entries.push((parsed_id, tok.to_owned()));
        } else {
            entries.push((line_idx, line.to_owned()));
        }
    }
    if entries.is_empty() {
        return Err(TranscribeError::ModelMissing);
    }
    let max_id = entries.iter().map(|(i, _)| *i).max().unwrap_or(0);
    let mut vocab = vec![String::new(); max_id + 1];
    for (id, tok) in entries {
        vocab[id] = tok;
    }
    let blank_id = vocab
        .iter()
        .rposition(|t| t == "<blk>" || t == "<blank>")
        .unwrap_or(vocab.len() - 1);
    Ok((vocab, blank_id))
}

#[derive(Clone, Debug)]
enum DecInputKind {
    EncoderOutputs,
    Targets { is_i64: bool },
    TargetLength { is_i64: bool },
    State1,
    State2,
}

struct DecoderLayout {
    state1_shape: Vec<usize>,
    state2_shape: Vec<usize>,
    input_order: Vec<DecInputKind>,
    out_logits_idx: usize,
    out_state1_idx: Option<usize>,
    out_state2_idx: Option<usize>,
    channel_first_enc_frame: bool,
}

struct EncoderLayout {
    mel_bins: usize,
    signal_first: bool,
    len_is_i64: bool,
    out_features_idx: usize,
    out_lengths_idx: Option<usize>,
}

struct PreprocessorLayout {
    waveforms_first: bool,
    len_is_i64: bool,
    out_features_idx: usize,
    out_lengths_idx: Option<usize>,
}

struct LoadedSessions {
    preprocessor: Option<(Session, PreprocessorLayout)>,
    encoder: Session,
    enc_layout: EncoderLayout,
    decoder_joint: Session,
    dec_layout: DecoderLayout,
}

fn infer_state_shape(vt: &ValueType, fallback_hidden: usize) -> Vec<usize> {
    if let ValueType::Tensor { shape, .. } = vt {
        let dims: Vec<usize> = shape
            .iter()
            .map(|&d| if d > 0 { d as usize } else { 1 })
            .collect();
        if !dims.is_empty() {
            return dims;
        }
    }
    vec![2, 1, fallback_hidden]
}

fn is_i64_tensor(vt: &ValueType) -> bool {
    matches!(
        vt,
        ValueType::Tensor {
            ty: TensorElementType::Int64,
            ..
        }
    )
}

fn inspect_encoder_layout(encoder: &Session) -> EncoderLayout {
    let inputs = encoder.inputs();
    let mut mel_bins = DEFAULT_PARAKEET_MEL_BINS;
    let mut signal_first = true;
    let mut len_is_i64 = true;
    for (idx, outlet) in inputs.iter().enumerate() {
        let name = outlet.name();
        if name == "audio_signal" || name == "features" || (idx == 0 && name != "length") {
            if idx != 0 {
                signal_first = false;
            }
            if let ValueType::Tensor { shape, .. } = outlet.dtype()
                && shape.len() == 3
            {
                if shape[1] > 1 {
                    mel_bins = shape[1] as usize;
                } else if shape[2] > 1 {
                    mel_bins = shape[2] as usize;
                }
            }
        } else if name.contains("len") || idx == 1 {
            len_is_i64 = is_i64_tensor(outlet.dtype());
        }
    }
    let outputs = encoder.outputs();
    let out_features_idx = outputs
        .iter()
        .position(|o| o.name() == "outputs" || o.name() == "encoder_outputs")
        .unwrap_or(0);
    let out_lengths_idx = outputs
        .iter()
        .position(|o| o.name().contains("len"))
        .or_else(|| (outputs.len() > 1).then_some(1 - out_features_idx.min(1)));
    EncoderLayout {
        mel_bins,
        signal_first,
        len_is_i64,
        out_features_idx,
        out_lengths_idx,
    }
}

fn inspect_preprocessor_layout(prep: &Session) -> PreprocessorLayout {
    let inputs = prep.inputs();
    let mut waveforms_first = true;
    let mut len_is_i64 = true;
    for (idx, outlet) in inputs.iter().enumerate() {
        let name = outlet.name();
        if name == "waveforms" {
            waveforms_first = idx == 0;
        } else if name.contains("len") {
            len_is_i64 = is_i64_tensor(outlet.dtype());
        }
    }
    let outputs = prep.outputs();
    let out_features_idx = outputs
        .iter()
        .position(|o| o.name() == "features")
        .unwrap_or(0);
    let out_lengths_idx = outputs.iter().position(|o| o.name().contains("len"));
    PreprocessorLayout {
        waveforms_first,
        len_is_i64,
        out_features_idx,
        out_lengths_idx,
    }
}

fn inspect_decoder_layout(decoder_joint: &Session) -> Result<DecoderLayout, TranscribeError> {
    let mut state1_shape = vec![2, 1, 640];
    let mut state2_shape = vec![2, 1, 640];
    let mut input_order = Vec::with_capacity(decoder_joint.inputs().len());
    let mut channel_first_enc_frame = true;

    for outlet in decoder_joint.inputs() {
        match outlet.name() {
            "encoder_outputs" => {
                if let ValueType::Tensor { shape, .. } = outlet.dtype()
                    && shape.len() == 3
                {
                    channel_first_enc_frame = shape[2] == 1 || shape[2] < 0;
                }
                input_order.push(DecInputKind::EncoderOutputs);
            }
            "targets" => input_order.push(DecInputKind::Targets {
                is_i64: is_i64_tensor(outlet.dtype()),
            }),
            "target_length" => input_order.push(DecInputKind::TargetLength {
                is_i64: is_i64_tensor(outlet.dtype()),
            }),
            "input_states_1" => {
                state1_shape = infer_state_shape(outlet.dtype(), 640);
                input_order.push(DecInputKind::State1);
            }
            "input_states_2" => {
                state2_shape = infer_state_shape(outlet.dtype(), 640);
                input_order.push(DecInputKind::State2);
            }
            _ => return Err(TranscribeError::ModelMissing),
        }
    }

    let outputs = decoder_joint.outputs();
    let out_logits_idx = outputs
        .iter()
        .position(|o| o.name() == "outputs" || o.name() == "logits")
        .unwrap_or(0);
    // Explicitly match by name so `"prednet_lengths"` at index `1` on real NeMo TDT exports
    // is never confused with `"output_states_1"` (index `2`) or `"output_states_2"` (index `3`)!
    let out_state1_idx = outputs
        .iter()
        .position(|o| o.name() == "output_states_1" || o.name() == "states_1");
    let out_state2_idx = outputs
        .iter()
        .position(|o| o.name() == "output_states_2" || o.name() == "states_2");

    Ok(DecoderLayout {
        state1_shape,
        state2_shape,
        input_order,
        out_logits_idx,
        out_state1_idx,
        out_state2_idx,
        channel_first_enc_frame,
    })
}

/// Loaded `Parakeet-TDT-0.6B-v3` INT8 ONNX speech model (`nemo128`? + `encoder` + `decoder_joint` + `vocab`).
pub struct ParakeetSpeechModel {
    sessions: Mutex<LoadedSessions>,
    vocab: Vec<String>,
    blank_id: usize,
}

impl ParakeetSpeechModel {
    /// Opens a `Parakeet-TDT-0.6B-v3` ONNX directory containing `encoder-model.int8.onnx`
    /// (or `encoder-model.onnx`), `decoder_joint-model.int8.onnx` (or `decoder_joint-model.onnx`),
    /// optional `nemo128.onnx`, and `vocab.txt`.
    pub fn open(bundle_dir: &Path) -> Result<Arc<Self>, TranscribeError> {
        Self::open_with_ort_dirs(bundle_dir, &[])
    }

    pub fn open_with_ort_dirs(
        bundle_dir: &Path,
        extra_ort_dirs: &[&Path],
    ) -> Result<Arc<Self>, TranscribeError> {
        Self::open_with_ort_dirs_detailed(bundle_dir, extra_ort_dirs).map_err(|err| {
            if err.starts_with("missing_file:") {
                TranscribeError::ModelMissing
            } else {
                TranscribeError::Other
            }
        })
    }

    /// Opens a `Parakeet-TDT-0.6B-v3` ONNX directory while preserving the full diagnostic error
    /// message (e.g. missing `libonnxruntime` shared library vs missing model weights).
    pub fn open_with_ort_dirs_detailed(
        bundle_dir: &Path,
        extra_ort_dirs: &[&Path],
    ) -> Result<Arc<Self>, String> {
        let enc_path = ["encoder-model.int8.onnx", "encoder-model.onnx"]
            .into_iter()
            .map(|n| bundle_dir.join(n))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                format!(
                    "missing_file: encoder-model.int8.onnx not found in `{}`",
                    bundle_dir.display()
                )
            })?;
        let dec_path = ["decoder_joint-model.int8.onnx", "decoder_joint-model.onnx"]
            .into_iter()
            .map(|n| bundle_dir.join(n))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                format!(
                    "missing_file: decoder_joint-model.int8.onnx not found in `{}`",
                    bundle_dir.display()
                )
            })?;
        let vocab_path = bundle_dir.join("vocab.txt");
        if !vocab_path.is_file() {
            return Err(format!(
                "missing_file: vocab.txt not found in `{}`",
                bundle_dir.display()
            ));
        }
        let (vocab, blank_id) =
            parse_vocab_file(&vocab_path).map_err(|e| format!("Invalid Parakeet vocab: {e}"))?;
        let preprocessor = {
            let nemo_path = bundle_dir.join("nemo128.onnx");
            if nemo_path.is_file() {
                let sess = new_ort_session_from_file(&nemo_path, extra_ort_dirs, 2)?;
                let layout = inspect_preprocessor_layout(&sess);
                Some((sess, layout))
            } else {
                None
            }
        };
        let encoder = new_ort_session_from_file(&enc_path, extra_ort_dirs, 4)?;
        let enc_layout = inspect_encoder_layout(&encoder);
        let decoder_joint = new_ort_session_from_file(&dec_path, extra_ort_dirs, 2)?;
        let dec_layout = inspect_decoder_layout(&decoder_joint)
            .map_err(|e| format!("Invalid Parakeet decoder layout: {e}"))?;

        Ok(Arc::new(Self {
            sessions: Mutex::new(LoadedSessions {
                preprocessor,
                encoder,
                enc_layout,
                decoder_joint,
                dec_layout,
            }),
            vocab,
            blank_id,
        }))
    }

    pub fn vocab(&self) -> &[String] {
        &self.vocab
    }

    pub fn blank_id(&self) -> usize {
        self.blank_id
    }

    /// Transcribes a single `<= 30s` `16 kHz` mono PCM speech window into flick-accurate [`WordTiming`]s.
    pub fn decode_pcm_window(
        &self,
        samples_16k: &[f32],
        window_start_flicks: i64,
        window_end_flicks: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(TranscribeError::Cancelled);
        }
        let mut guard = self.sessions.lock().map_err(|_| TranscribeError::Other)?;
        let LoadedSessions {
            preprocessor,
            encoder,
            enc_layout,
            decoder_joint,
            dec_layout,
        } = &mut *guard;

        // 1. Extract `[1, mel_bins, T]` features via `nemo128.onnx` if bundled, else pure-Rust Slaney Log-Mel
        let (mel, mel_bins, num_mel_frames, valid_mel_frames) =
            if let Some((prep_sess, prep_layout)) = preprocessor.as_mut() {
                let n_samples = samples_16k.len();
                let wav_tensor = Tensor::from_array(([1_usize, n_samples], samples_16k.to_vec()))
                    .map_err(|_| TranscribeError::Other)?;
                let len_val = if prep_layout.len_is_i64 {
                    SessionInputValue::from(
                        Tensor::from_array(([1_usize], vec![n_samples as i64]))
                            .map_err(|_| TranscribeError::Other)?,
                    )
                } else {
                    SessionInputValue::from(
                        Tensor::from_array(([1_usize], vec![n_samples as i32]))
                            .map_err(|_| TranscribeError::Other)?,
                    )
                };
                let wav_val = SessionInputValue::from(wav_tensor);
                let prep_inputs = if prep_layout.waveforms_first {
                    [wav_val, len_val]
                } else {
                    [len_val, wav_val]
                };
                let prep_out = prep_sess
                    .run(prep_inputs)
                    .map_err(|_| TranscribeError::Other)?;
                let (f_shape, f_slice) = prep_out[prep_layout.out_features_idx]
                    .try_extract_tensor::<f32>()
                    .map_err(|_| TranscribeError::Other)?;
                if f_shape.len() != 3 || f_shape[0] != 1 {
                    return Err(TranscribeError::InvalidResult);
                }
                let bins = f_shape[1].max(1) as usize;
                let frames = f_shape[2].max(1) as usize;
                let valid =
                    prep_layout
                        .out_lengths_idx
                        .and_then(|i| {
                            prep_out[i]
                                .try_extract_tensor::<i64>()
                                .ok()
                                .and_then(|(_, s)| s.first().copied().map(|v| v.max(1) as usize))
                                .or_else(|| {
                                    prep_out[i].try_extract_tensor::<i32>().ok().and_then(
                                        |(_, s)| s.first().copied().map(|v| v.max(1) as usize),
                                    )
                                })
                        })
                        .unwrap_or(frames)
                        .min(frames);
                (f_slice.to_vec(), bins, frames, valid)
            } else {
                let bins = enc_layout.mel_bins;
                let (m, frames) = extract_parakeet_log_mel(samples_16k, bins);
                (m, bins, frames, frames)
            };

        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(TranscribeError::Cancelled);
        }

        // 2. Run FastConformer encoder
        let mel_val = SessionInputValue::from(
            Tensor::from_array(([1_usize, mel_bins, num_mel_frames], mel))
                .map_err(|_| TranscribeError::Other)?,
        );
        let enc_len_val = if enc_layout.len_is_i64 {
            SessionInputValue::from(
                Tensor::from_array(([1_usize], vec![valid_mel_frames as i64]))
                    .map_err(|_| TranscribeError::Other)?,
            )
        } else {
            SessionInputValue::from(
                Tensor::from_array(([1_usize], vec![valid_mel_frames as i32]))
                    .map_err(|_| TranscribeError::Other)?,
            )
        };
        let enc_inputs = if enc_layout.signal_first {
            [mel_val, enc_len_val]
        } else {
            [enc_len_val, mel_val]
        };

        let (enc_dims, enc_data, valid_enc_frames) = {
            let enc_outputs = encoder
                .run(enc_inputs)
                .map_err(|_| TranscribeError::Other)?;
            let (enc_shape, enc_slice) = enc_outputs[enc_layout.out_features_idx]
                .try_extract_tensor::<f32>()
                .map_err(|_| TranscribeError::Other)?;
            let dims: Vec<usize> = enc_shape.iter().map(|&d| d.max(0) as usize).collect();
            if dims.len() != 3 || dims[0] != 1 {
                return Err(TranscribeError::InvalidResult);
            }
            let reported_len = enc_layout.out_lengths_idx.and_then(|idx| {
                enc_outputs[idx]
                    .try_extract_tensor::<i64>()
                    .ok()
                    .and_then(|(_, s)| s.first().copied().map(|v| v.max(0) as usize))
                    .or_else(|| {
                        enc_outputs[idx]
                            .try_extract_tensor::<i32>()
                            .ok()
                            .and_then(|(_, s)| s.first().copied().map(|v| v.max(0) as usize))
                    })
            });
            (dims, enc_slice.to_vec(), reported_len)
        };

        let dec_expects_channel_first = dec_layout.channel_first_enc_frame;
        let (d_model, t_enc, enc_channel_first) = if dec_expects_channel_first {
            (enc_dims[1], enc_dims[2], true)
        } else {
            (enc_dims[2], enc_dims[1], false)
        };
        let t_total = valid_enc_frames.map_or(t_enc, |n| n.min(t_enc));
        if t_total == 0 || d_model == 0 {
            return Ok(Vec::new());
        }

        // 3. Name-bound stateful TDT greedy decoding (`outputs`, `output_states_1`, `output_states_2`)
        let s1_elems: usize = dec_layout.state1_shape.iter().product();
        let s2_elems: usize = dec_layout.state2_shape.iter().product();
        let mut state1 = vec![0.0_f32; s1_elems.max(1)];
        let mut state2 = vec![0.0_f32; s2_elems.max(1)];
        let mut last_token = self.blank_id;
        let mut emitted: Vec<TdtTokenSpan> = Vec::new();
        let vocab_size = self.vocab.len();

        let mut t = 0usize;
        while t < t_total {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(TranscribeError::Cancelled);
            }
            let mut frame_vec = Vec::with_capacity(d_model);
            if enc_channel_first {
                for d in 0..d_model {
                    frame_vec.push(enc_data[d * t_enc + t]);
                }
            } else {
                let base = t * d_model;
                frame_vec.extend_from_slice(&enc_data[base..base + d_model]);
            }

            let mut syms_at_t = 0usize;
            loop {
                let mut step_inputs: Vec<SessionInputValue<'_>> =
                    Vec::with_capacity(dec_layout.input_order.len());
                for kind in &dec_layout.input_order {
                    match *kind {
                        DecInputKind::EncoderOutputs => {
                            let enc_t = if dec_expects_channel_first {
                                Tensor::from_array(([1_usize, d_model, 1], frame_vec.clone()))
                            } else {
                                Tensor::from_array(([1_usize, 1, d_model], frame_vec.clone()))
                            }
                            .map_err(|_| TranscribeError::Other)?;
                            step_inputs.push(SessionInputValue::from(enc_t));
                        }
                        DecInputKind::Targets { is_i64 } => {
                            if is_i64 {
                                let tgt =
                                    Tensor::from_array(([1_usize, 1], vec![last_token as i64]))
                                        .map_err(|_| TranscribeError::Other)?;
                                step_inputs.push(SessionInputValue::from(tgt));
                            } else {
                                let tgt =
                                    Tensor::from_array(([1_usize, 1], vec![last_token as i32]))
                                        .map_err(|_| TranscribeError::Other)?;
                                step_inputs.push(SessionInputValue::from(tgt));
                            }
                        }
                        DecInputKind::TargetLength { is_i64 } => {
                            if is_i64 {
                                let tl = Tensor::from_array(([1_usize], vec![1_i64]))
                                    .map_err(|_| TranscribeError::Other)?;
                                step_inputs.push(SessionInputValue::from(tl));
                            } else {
                                let tl = Tensor::from_array(([1_usize], vec![1_i32]))
                                    .map_err(|_| TranscribeError::Other)?;
                                step_inputs.push(SessionInputValue::from(tl));
                            }
                        }
                        DecInputKind::State1 => {
                            let s1_t = Tensor::from_array((
                                dec_layout.state1_shape.clone(),
                                state1.clone(),
                            ))
                            .map_err(|_| TranscribeError::Other)?;
                            step_inputs.push(SessionInputValue::from(s1_t));
                        }
                        DecInputKind::State2 => {
                            let s2_t = Tensor::from_array((
                                dec_layout.state2_shape.clone(),
                                state2.clone(),
                            ))
                            .map_err(|_| TranscribeError::Other)?;
                            step_inputs.push(SessionInputValue::from(s2_t));
                        }
                    }
                }

                let (logits_vec, next_s1, next_s2) = {
                    let dec_out = decoder_joint
                        .run(step_inputs.as_slice())
                        .map_err(|_| TranscribeError::Other)?;
                    let (_, logits_slice) = dec_out[dec_layout.out_logits_idx]
                        .try_extract_tensor::<f32>()
                        .map_err(|_| TranscribeError::Other)?;
                    let ns1 = dec_layout.out_state1_idx.and_then(|idx| {
                        dec_out[idx]
                            .try_extract_tensor::<f32>()
                            .ok()
                            .map(|(_, s)| s.to_vec())
                    });
                    let ns2 = dec_layout.out_state2_idx.and_then(|idx| {
                        dec_out[idx]
                            .try_extract_tensor::<f32>()
                            .ok()
                            .map(|(_, s)| s.to_vec())
                    });
                    (logits_slice.to_vec(), ns1, ns2)
                };

                if logits_vec.len() < vocab_size {
                    return Err(TranscribeError::InvalidResult);
                }
                let token_logits = &logits_vec[..vocab_size];
                let dur_logits = if logits_vec.len() >= vocab_size + TDT_NUM_DURATIONS {
                    &logits_vec[vocab_size..vocab_size + TDT_NUM_DURATIONS]
                } else {
                    &logits_vec[vocab_size..]
                };

                let tok_id = argmax(token_logits);
                let pred_dur = if dur_logits.is_empty() {
                    1
                } else {
                    argmax(dur_logits)
                };

                if tok_id == self.blank_id {
                    t += pred_dur.max(1);
                    break;
                }

                if let Some(ns1) = next_s1
                    && ns1.len() == state1.len()
                {
                    state1 = ns1;
                }
                if let Some(ns2) = next_s2
                    && ns2.len() == state2.len()
                {
                    state2 = ns2;
                }
                last_token = tok_id;
                let span_dur = pred_dur.max(1);
                emitted.push(TdtTokenSpan {
                    token_id: tok_id,
                    start_frame: t,
                    end_frame: (t + span_dur).min(t_total.max(t + 1)),
                    confidence_permille: softmax_prob_permille(token_logits, tok_id),
                });
                syms_at_t += 1;

                if pred_dur > 0 {
                    t += pred_dur;
                    break;
                }
                if syms_at_t >= MAX_SYMBOLS_PER_STEP {
                    t += 1;
                    break;
                }
            }
        }

        Ok(tdt_tokens_to_word_timings(
            &emitted,
            &self.vocab,
            self.blank_id,
            window_start_flicks,
            window_end_flicks,
        ))
    }

    /// Reads `[request.start_flicks .. request.end_flicks]` from `request.audio_path`, gates active
    /// speech spans via Silero VAD v5.1.2 (capped to `<= 30s` per Conformer pass), and returns
    /// source-clock [`WordTiming`]s.
    pub fn transcribe_request(
        &self,
        request: &TranscribeRequest,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        if !supports_parakeet_locale(&request.locale) {
            return Err(TranscribeError::UnsupportedLocale);
        }
        let samples_16k = read_16k_pcm_slice(request, cancel)?;
        let windows = speech_windows_16k(&samples_16k);
        let mut all_words = Vec::new();
        for range in windows {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(TranscribeError::Cancelled);
            }
            let slice = &samples_16k[range.clone()];
            if slice.iter().all(|s| s.abs() < 1e-5) {
                continue;
            }
            let win_start = request.start_flicks + (range.start as i64) * PER_SAMPLE_FLICKS;
            let win_end = (request.start_flicks + (range.end as i64) * PER_SAMPLE_FLICKS)
                .min(request.end_flicks);
            if win_end <= win_start {
                continue;
            }
            let mut words = self.decode_pcm_window(slice, win_start, win_end, cancel)?;
            if let Some(prev_end) = all_words.last().map(|w: &WordTiming| w.end_flicks) {
                words.retain_mut(|w| {
                    if w.start_flicks < prev_end {
                        w.start_flicks = prev_end;
                    }
                    w.end_flicks > w.start_flicks
                });
            }
            all_words.extend(words);
        }
        Ok(all_words)
    }
}

fn read_16k_pcm_slice(
    req: &TranscribeRequest,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<f32>, TranscribeError> {
    let path = Path::new(&req.audio_path);
    if !path.is_absolute() {
        return Err(TranscribeError::AudioUnreadable);
    }
    let mut pcm = PcmReader::open(path).map_err(|_| TranscribeError::AudioUnreadable)?;
    let rate = pcm.info.sample_rate;
    let total_dur = pcm.info.duration().0;
    if req.start_flicks < 0 || req.end_flicks <= req.start_flicks || req.start_flicks >= total_dur {
        return Err(TranscribeError::InvalidRange);
    }
    let per_src_sample = FLICKS_PER_SECOND / i64::from(rate);
    if per_src_sample <= 0 {
        return Err(TranscribeError::AudioUnreadable);
    }
    let first =
        ((req.start_flicks as u128) * u128::from(rate) / (FLICKS_PER_SECOND as u128)) as u64;
    let last = (((req.end_flicks.min(total_dur) as u128) * u128::from(rate))
        .div_ceil(FLICKS_PER_SECOND as u128) as u64)
        .min(pcm.info.samples);
    if last <= first {
        return Err(TranscribeError::InvalidRange);
    }
    pcm.seek_sample(first)
        .map_err(|_| TranscribeError::AudioUnreadable)?;
    let mut remain = (last - first) as usize;
    let mut raw = Vec::with_capacity(remain.min(960_000));
    let mut block = [0i16; 8192];
    while remain > 0 {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(TranscribeError::Cancelled);
        }
        let cap = remain.min(block.len());
        let n = pcm
            .read_samples(&mut block[..cap])
            .map_err(|_| TranscribeError::AudioUnreadable)?;
        if n == 0 {
            return Err(TranscribeError::AudioUnreadable);
        }
        raw.extend(block[..n].iter().map(|&s| f32::from(s) / 32768.0));
        remain -= n;
    }
    let mut out = if rate == PARAKEET_SAMPLE_RATE {
        raw
    } else {
        vad::resample_to_16k(&raw, rate)
    };
    if out.len() < PARAKEET_SAMPLE_RATE as usize {
        out.resize(PARAKEET_SAMPLE_RATE as usize, 0.0);
    }
    Ok(out)
}

/// Splits `samples` into active speech windows bounded strictly to `<= MAX_PARAKEET_WINDOW_SAMPLES`
/// (`30s` @ `16 kHz`) so global Conformer self-attention never suffers `O(T^2)` memory spikes on
/// long continuous monologues or background-music recordings.
pub fn speech_windows_16k(samples: &[f32]) -> Vec<Range<usize>> {
    let raw_windows = if let Some(vad_windows) = vad::speech_windows_for_asr(samples) {
        if !vad_windows.is_empty() {
            vad_windows
        } else if samples.iter().all(|s| s.abs() < 0.005) {
            return Vec::new();
        } else {
            fallback_quiet_gap_windows_16k(samples)
        }
    } else {
        fallback_quiet_gap_windows_16k(samples)
    };
    cap_conformer_windows_16k(samples, raw_windows)
}

fn fallback_quiet_gap_windows_16k(samples: &[f32]) -> Vec<Range<usize>> {
    let mut windows = Vec::new();
    let rate = PARAKEET_SAMPLE_RATE as usize;
    let mut start = 0usize;
    if samples.len() > 25 * rate {
        let frame = rate / 100;
        let mut quiet_frames = 0usize;
        for (idx, chunk) in samples.chunks(frame).enumerate() {
            if chunk.iter().all(|s| s.abs() < 0.002) {
                quiet_frames += 1;
            } else {
                if quiet_frames >= 55 {
                    let mid = (idx - quiet_frames / 2) * frame;
                    if mid - start >= 3 * rate {
                        windows.push(start..mid);
                        start = mid;
                    }
                }
                quiet_frames = 0;
            }
        }
    }
    if start < samples.len() {
        windows.push(start..samples.len());
    }
    windows
}

/// Subdivides any speech window exceeding `MAX_PARAKEET_WINDOW_SAMPLES` (`30s` @ `16 kHz`) at the
/// minimum-RMS `10 ms` frame inside `[24s .. 30s]` so global Conformer self-attention stays bounded.
pub fn cap_conformer_windows_16k(samples: &[f32], windows: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut bounded = Vec::with_capacity(windows.len());
    let frame = HOP_SAMPLES; // 10 ms = 160 samples
    for win in windows {
        let mut cur = win.start;
        while win.end.saturating_sub(cur) > MAX_PARAKEET_WINDOW_SAMPLES {
            let search_lo = (cur + MIN_SPLIT_SEARCH_SAMPLES).min(cur + MAX_PARAKEET_WINDOW_SAMPLES);
            let search_hi = (cur + MAX_PARAKEET_WINDOW_SAMPLES).min(win.end);
            let mut best_split = search_hi;
            let mut best_energy = f32::INFINITY;
            let mut probe = search_lo;
            while probe + frame <= search_hi {
                let energy: f32 = samples[probe..probe + frame].iter().map(|&s| s * s).sum();
                if energy < best_energy {
                    best_energy = energy;
                    best_split = probe + frame / 2;
                }
                probe += frame;
            }
            if best_split <= cur {
                best_split = search_hi;
            }
            bounded.push(cur..best_split);
            cur = best_split;
        }
        if cur < win.end {
            bounded.push(cur..win.end);
        }
    }
    bounded
}

struct CancelFlagOnDrop {
    flag: Arc<AtomicBool>,
    disarmed: bool,
}

impl Drop for CancelFlagOnDrop {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

/// Host-neutral [`Transcriber`] adapter backed by [`ParakeetSpeechModel`].
pub struct ParakeetTranscriber {
    model: Arc<ParakeetSpeechModel>,
}

impl ParakeetTranscriber {
    pub fn new(model: Arc<ParakeetSpeechModel>) -> Arc<Self> {
        Arc::new(Self { model })
    }

    pub fn open(bundle_dir: &Path) -> Result<Arc<Self>, TranscribeError> {
        Ok(Self::new(ParakeetSpeechModel::open(bundle_dir)?))
    }
}

#[async_trait::async_trait]
impl Transcriber for ParakeetTranscriber {
    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let mut drop_guard = CancelFlagOnDrop {
            flag: Arc::clone(&cancel_flag),
            disarmed: false,
        };
        let model = Arc::clone(&self.model);
        let worker_cancel = Arc::clone(&cancel_flag);
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let res = model.transcribe_request(&request, Some(&worker_cancel));
            let _ = tx.send(res);
        });
        let outcome = rx.await.map_err(|_| TranscribeError::Cancelled)?;
        drop_guard.disarmed = true;
        outcome
    }

    fn engine_id(&self) -> String {
        PARAKEET_ENGINE_ID.to_owned()
    }
}
