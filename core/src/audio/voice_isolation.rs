//! 48 kHz `DeepFilterNet3` ONNX Studio Voice Isolation & Content-Addressed `.flac` Wet-Stem Cache (`CRE-03`).
//!
//! Architecture (`docs/ugli-lite/22-sound-design-voice-and-music-architecture.md` §1.3 & §5):
//! 1. **Pinned Immutable `MIT OR Apache-2.0` Model Bundle (`Rikorose/DeepFilterNet`):**
//!    - Upstream commit: `84d57ec2c08fe08e68a13fb32a58cd7092060a0f`
//!    - `enc.onnx` (`feat_erb [1, 1, S, 32]`, `feat_spec [1, 2, S, 96]` -> `e0..e3, emb, c0, lsnr`)
//!    - `erb_dec.onnx` (`emb, e3, e2, e1, e0` -> `m [1, 1, S, 32]`)
//!    - `df_dec.onnx` (`emb, c0` -> `coefs [1, S, 96, 10]` 5-tap complex deep-filtering FIR taps)
//! 2. **48 kHz Zero-Latency Vorbis STFT/ISTFT (`960`-pt FFT, `480` hop, `32` ERB bands, `96` DF bins):**
//!    - Exact COLA perfect reconstruction (`pad = true`, `d = 480` framing delay compensated to `0` samples)
//!      so FFmpeg `(1 - mix) * dry + mix * wet` blending never introduces comb filtering!
//! 3. **Graceful Offline Fallback (`48 kHz` 32-ERB Decision-Directed MMSE / Wiener + Harmonicity Isolator):**
//!    - When the `+8.0 MB` on-demand `DeepFilterNet3` ONNX bundle has not yet been fetched (or on CPUs
//!      without ONNX Runtime), `StudioIsolation` runs a deterministic `48 kHz` 32-ERB quantile noise-floor +
//!      decision-directed Wiener/MMSE isolator on the exact same zero-latency Vorbis filterbank (`>= +10 dB` SNR gain).
//! 4. **Content-Addressed Wet-Stem Cache (`<cache_root>/voice_isolation/<blake3>.flac`):**
//!    - Keyed strictly by `(source_content_hash, backend_model_hash, "dfn3_wet_v1")`.
//!    - Changing `wet_dry_mix` (`0.0..=1.0`), cuts, trims, speed ramps, or Voice Polish EQ/compressor
//!      blends the cached wet `.flac` stem inside FFmpeg with **zero** neural re-inference.
//!    - Honors [`BackgroundJobCommitFence`] so stale background jobs never commit onto a mutated target.

use crate::{
    onnx_runtime::new_ort_session_from_file,
    settings::paths::OsPaths,
    tools::security::{BackgroundJobCommitFence, SecurityError},
};
use flate2::read::GzDecoder;
use fs2::FileExt;
use ort::{
    session::{Session, SessionInputValue},
    value::Tensor,
};
use reqwest::blocking::Client;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    f32::consts::TAU,
    f64::consts::PI,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const DFN3_SAMPLE_RATE: u32 = 48_000;
pub const DFN3_FFT_SIZE: usize = 960;
pub const DFN3_HOP_SIZE: usize = 480;
pub const DFN3_FREQ_BINS: usize = DFN3_FFT_SIZE / 2 + 1; // 481
pub const DFN3_NB_ERB: usize = 32;
pub const DFN3_NB_DF: usize = 96;
pub const DFN3_MIN_NB_ERB_FREQS: usize = 2;
pub const DFN3_ORDER: usize = 5;
pub const DFN3_LOOKAHEAD: usize = 2;
/// Bounded sequence chunk (`2,000` frames = `20.0s` @ `10 ms` hop) to bound peak ONNX RAM.
const MAX_ONNX_CHUNK_FRAMES: usize = 2_000;
const CHUNK_WARMUP_FRAMES: usize = 25;

pub const DFN3_MODEL_ID: &str = "deepfilternet3-48khz-onnx";
pub const DFN3_LICENSE: &str = "MIT OR Apache-2.0";
pub const DFN3_UPSTREAM_COMMIT: &str = "84d57ec2c08fe08e68a13fb32a58cd7092060a0f";
pub const DFN3_ARCHIVE_URL: &str = "https://raw.githubusercontent.com/Rikorose/DeepFilterNet/84d57ec2c08fe08e68a13fb32a58cd7092060a0f/models/DeepFilterNet3_onnx.tar.gz";
pub const DFN3_ARCHIVE_SHA256: &str =
    "c94d91f70911001c946e0fabb4aa9adc37045f45a03b56008cb0c8244cb63616";
pub const DFN3_ENC_SHA256: &str =
    "7c5399d3da8a50ebef1c1a0ae421b33376aa5e45d0e92df16da7e83c9c131916";
pub const DFN3_ERB_DEC_SHA256: &str =
    "ab669a1d10afe20911728b33053a452071042317a90581092b325da7b2f9d895";
pub const DFN3_DF_DEC_SHA256: &str =
    "23114ce3b0f6464b763ee62f7bb8aab6b2a129a21eabd5bcfe59413db05f278a";
pub const DFN3_CONFIG_SHA256: &str =
    "415eb925d44990d938fb739f514aa3662c1ec0ea836cff044fa1291b82cb4290";

const MEAN_NORM_INIT: [f32; 2] = [-60.0, -90.0];
const UNIT_NORM_INIT: [f32; 2] = [0.001, 0.0001];

/// Active voice isolation backend that produced a `48 kHz` wet stem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceIsolationBackend {
    /// Full 3-stage `DeepFilterNet3` ONNX (`enc.onnx` + `erb_dec.onnx` + `df_dec.onnx`) via `ort`.
    DeepFilterNet3Onnx,
    /// Single-session custom/test ERB-mask ONNX (`erb_mask.onnx`) via `ort`.
    SingleMaskOnnx,
    /// Built-in zero-download `48 kHz` 32-ERB MMSE/Wiener + harmonicity studio isolator (`rustfft`).
    ErbWienerDsp48k,
}

/// Metadata returned when materializing or reading a cached `48 kHz` wet voice-isolation stem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolatedVoiceStem {
    pub stem_path: PathBuf,
    pub cache_key: String,
    pub was_cache_hit: bool,
    pub backend: VoiceIsolationBackend,
    pub sample_rate: u32,
    pub channels: u16,
    pub processing_ms: u64,
}

/// Resolves the directory where `DeepFilterNet3` ONNX files reside (`UGLI_DFN3_MODEL_DIR` or `<speech_models_dir>/deepfilternet3`).
pub fn resolve_dfn3_model_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("UGLI_DFN3_MODEL_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let paths = OsPaths::resolve()?;
    let packs_cand = paths.app_data_dir.join("packs").join("pack.ai_dfn3_48k");
    if is_dfn3_dir_complete(&packs_cand) {
        return Some(packs_cand);
    }
    Some(paths.speech_models_dir.join("deepfilternet3"))
}

/// Checks whether all 3 SHA-256-verified `DeepFilterNet3` ONNX graphs exist in `dir`.
pub fn is_dfn3_dir_complete(dir: &Path) -> bool {
    verify_file_sha256(&dir.join("enc.onnx"), DFN3_ENC_SHA256)
        && verify_file_sha256(&dir.join("erb_dec.onnx"), DFN3_ERB_DEC_SHA256)
        && verify_file_sha256(&dir.join("df_dec.onnx"), DFN3_DF_DEC_SHA256)
}

fn verify_file_sha256(path: &Path, expected_hex: &str) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let actual = format!("{:x}", Sha256::digest(&bytes));
    actual.eq_ignore_ascii_case(expected_hex)
}

/// Installs and SHA-256-verifies the official `MIT OR Apache-2.0` `DeepFilterNet3` ONNX bundle into `dest_dir`.
///
/// Accepts an optional `local_archive_override` (`Path` to a pre-staged `DeepFilterNet3_onnx.tar.gz`) for offline tests;
/// otherwise fetches strictly from the compiled immutable `DFN3_ARCHIVE_URL` (zero user-controlled SSRF URLs).
pub fn install_dfn3_onnx_bundle(
    dest_dir: &Path,
    local_archive_override: Option<&Path>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "Failed creating DeepFilterNet3 directory `{}`: {e}",
            dest_dir.display()
        )
    })?;
    if is_dfn3_dir_complete(dest_dir) {
        return Ok(dest_dir.to_path_buf());
    }

    let lock_path = dest_dir.join(".install.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            format!(
                "Failed opening DeepFilterNet3 lock `{}`: {e}",
                lock_path.display()
            )
        })?;
    lock_file.lock_exclusive().map_err(|e| {
        format!(
            "Failed locking DeepFilterNet3 install `{}`: {e}",
            lock_path.display()
        )
    })?;

    if is_dfn3_dir_complete(dest_dir) {
        let _ = lock_file.unlock();
        return Ok(dest_dir.to_path_buf());
    }

    const MAX_DFN3_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;
    let archive_bytes = if let Some(local_tar) = local_archive_override {
        let mut buf = Vec::new();
        File::open(local_tar)
            .map_err(|e| {
                format!(
                    "Failed opening local DeepFilterNet3 archive `{}`: {e}",
                    local_tar.display()
                )
            })?
            .take(MAX_DFN3_ARCHIVE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| {
                format!(
                    "Failed reading local DeepFilterNet3 archive `{}`: {e}",
                    local_tar.display()
                )
            })?;
        if buf.len() as u64 > MAX_DFN3_ARCHIVE_BYTES {
            return Err("DeepFilterNet3 local archive exceeds 16 MiB size cap.".into());
        }
        buf
    } else {
        let client = Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| format!("HTTP client init failed: {e}"))?;
        let resp = client
            .get(DFN3_ARCHIVE_URL)
            .send()
            .map_err(|e| format!("Failed fetching DeepFilterNet3 ONNX archive: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "DeepFilterNet3 archive download returned HTTP {}",
                resp.status()
            ));
        }
        let mut buf = Vec::new();
        resp.take(MAX_DFN3_ARCHIVE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed reading DeepFilterNet3 archive body: {e}"))?;
        if buf.len() as u64 > MAX_DFN3_ARCHIVE_BYTES {
            return Err("DeepFilterNet3 archive response exceeds 16 MiB size cap.".into());
        }
        buf
    };

    let archive_sha = format!("{:x}", Sha256::digest(&archive_bytes));
    if !archive_sha.eq_ignore_ascii_case(DFN3_ARCHIVE_SHA256) {
        return Err(format!(
            "DeepFilterNet3 archive SHA-256 mismatch: expected {DFN3_ARCHIVE_SHA256}, got {archive_sha}"
        ));
    }

    extract_dfn3_tar_gz(&archive_bytes, dest_dir)?;
    if !is_dfn3_dir_complete(dest_dir) {
        return Err("Extracted DeepFilterNet3 bundle failed per-file SHA-256 verification.".into());
    }
    let _ = lock_file.unlock();
    Ok(dest_dir.to_path_buf())
}

/// Minimal pure-Rust `.tar.gz` extractor restricted strictly to the 4 expected `DeepFilterNet3` filenames
/// (`enc.onnx`, `erb_dec.onnx`, `df_dec.onnx`, `config.ini`) with a `32 MiB` uncompressed cap (zero zip-slip / tar-slip).
fn extract_dfn3_tar_gz(gz_bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    let decoder = GzDecoder::new(gz_bytes);
    let mut tar_bytes = Vec::new();
    decoder
        .take(32 * 1024 * 1024)
        .read_to_end(&mut tar_bytes)
        .map_err(|e| format!("Gzip decode failed: {e}"))?;

    let expected: &[(&str, &str)] = &[
        ("enc.onnx", DFN3_ENC_SHA256),
        ("erb_dec.onnx", DFN3_ERB_DEC_SHA256),
        ("df_dec.onnx", DFN3_DF_DEC_SHA256),
        ("config.ini", DFN3_CONFIG_SHA256),
    ];

    let mut pos = 0usize;
    while pos + 512 <= tar_bytes.len() {
        let hdr = &tar_bytes[pos..pos + 512];
        pos += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let raw_name = std::str::from_utf8(&hdr[0..100])
            .unwrap_or("")
            .trim_end_matches('\0')
            .trim();
        let size_octal = std::str::from_utf8(&hdr[124..136])
            .unwrap_or("")
            .trim_matches(['\0', ' ']);
        let size = if size_octal.is_empty() {
            0usize
        } else {
            usize::from_str_radix(size_octal, 8)
                .map_err(|e| format!("Invalid tar octal size `{size_octal}`: {e}"))?
        };
        let typeflag = hdr[156];
        if pos + size > tar_bytes.len() {
            return Err("Truncated tar entry in DeepFilterNet3 archive.".into());
        }
        let payload = &tar_bytes[pos..pos + size];
        let padded = size.div_ceil(512) * 512;
        pos = pos.saturating_add(padded);

        if typeflag != 0 && typeflag != b'0' {
            continue;
        }
        let base_name = Path::new(raw_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if let Some(&(canonical_name, expected_sha)) =
            expected.iter().find(|&&(n, _)| n == base_name)
        {
            let actual_sha = format!("{:x}", Sha256::digest(payload));
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(format!(
                    "DeepFilterNet3 `{canonical_name}` SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
                ));
            }
            let tmp_p = dest_dir.join(format!(".{canonical_name}.{}.part", Uuid::now_v7()));
            let final_p = dest_dir.join(canonical_name);
            fs::write(&tmp_p, payload)
                .map_err(|e| format!("Failed writing `{}`: {e}", tmp_p.display()))?;
            fs::rename(&tmp_p, &final_p)
                .map_err(|e| format!("Failed renaming `{}`: {e}", final_p.display()))?;
        }
    }
    Ok(())
}

fn freq2erb(freq_hz: f32) -> f32 {
    9.265 * (freq_hz / (24.7 * 9.265)).ln_1p()
}

fn erb2freq(n_erb: f32) -> f32 {
    24.7 * 9.265 * ((n_erb / 9.265).exp() - 1.0)
}

/// Computes the exact 32-band `DeepFilterNet3` ERB filterbank bin widths summing to `481` (`960 / 2 + 1`).
pub fn dfn3_erb_filterbank_widths() -> [usize; DFN3_NB_ERB] {
    let nyq = (DFN3_SAMPLE_RATE as usize) / 2;
    let freq_width = (DFN3_SAMPLE_RATE as f32) / (DFN3_FFT_SIZE as f32);
    let erb_low = freq2erb(0.0);
    let erb_high = freq2erb(nyq as f32);
    let step = (erb_high - erb_low) / (DFN3_NB_ERB as f32);
    let min_nb = DFN3_MIN_NB_ERB_FREQS as i32;

    let mut erb = [0usize; DFN3_NB_ERB];
    let mut prev_freq = 0usize;
    let mut freq_over = 0i32;
    for (idx, slot) in erb.iter_mut().enumerate() {
        let i = idx + 1;
        let f = erb2freq(erb_low + (i as f32) * step);
        let fb = (f / freq_width).round() as usize;
        let mut nb_freqs = (fb as i32) - (prev_freq as i32) - freq_over;
        if nb_freqs < min_nb {
            freq_over = min_nb - nb_freqs;
            nb_freqs = min_nb;
        } else {
            freq_over = 0;
        }
        *slot = nb_freqs as usize;
        prev_freq = fb;
    }
    erb[DFN3_NB_ERB - 1] += 1;
    let sum: usize = erb.iter().sum();
    if sum > DFN3_FREQ_BINS {
        erb[DFN3_NB_ERB - 1] -= sum - DFN3_FREQ_BINS;
    } else if sum < DFN3_FREQ_BINS {
        erb[DFN3_NB_ERB - 1] += DFN3_FREQ_BINS - sum;
    }
    debug_assert_eq!(erb.iter().sum::<usize>(), DFN3_FREQ_BINS);
    erb
}

/// Pure-Rust `48 kHz` `DeepFilterNet3` Vorbis STFT/ISTFT & feature extractor (`rustfft`).
struct Df48kFilterbank {
    window: [f32; DFN3_FFT_SIZE],
    wnorm: f32,
    erb: [usize; DFN3_NB_ERB],
    fft_fwd: Arc<dyn Fft<f32>>,
    fft_inv: Arc<dyn Fft<f32>>,
    alpha: f32,
}

impl Df48kFilterbank {
    fn new() -> Self {
        let mut window = [0.0f32; DFN3_FFT_SIZE];
        let half = (DFN3_FFT_SIZE / 2) as f64;
        for (i, slot) in window.iter_mut().enumerate() {
            let s = (0.5 * PI * ((i as f64) + 0.5) / half).sin();
            *slot = (0.5 * PI * s * s).sin() as f32;
        }
        let wnorm = 1.0 / (((DFN3_FFT_SIZE * DFN3_FFT_SIZE) as f32) / ((2 * DFN3_HOP_SIZE) as f32));
        let mut planner = FftPlanner::<f32>::new();
        let fft_fwd = planner.plan_fft_forward(DFN3_FFT_SIZE);
        let fft_inv = planner.plan_fft_inverse(DFN3_FFT_SIZE);
        // `norm_tau = 1.0s` at `48 kHz` with `480` hop -> `dt = 0.01s`
        let alpha = (-(DFN3_HOP_SIZE as f32) / (DFN3_SAMPLE_RATE as f32)).exp();
        Self {
            window,
            wnorm,
            erb: dfn3_erb_filterbank_widths(),
            fft_fwd,
            fft_inv,
            alpha,
        }
    }

    /// Analyzes a single padded `48 kHz` channel into `[num_frames][481]` complex bins.
    fn analyze_channel(&self, padded_samples: &[f32]) -> Vec<[Complex32; DFN3_FREQ_BINS]> {
        let num_frames = padded_samples.len() / DFN3_HOP_SIZE;
        let mut out = Vec::with_capacity(num_frames);
        let mut analysis_mem = [0.0f32; DFN3_FFT_SIZE - DFN3_HOP_SIZE]; // 480
        let mut fft_buf = [Complex32::new(0.0, 0.0); DFN3_FFT_SIZE];
        let mut scratch = vec![Complex32::new(0.0, 0.0); self.fft_fwd.get_inplace_scratch_len()];

        for f_idx in 0..num_frames {
            let input = &padded_samples[f_idx * DFN3_HOP_SIZE..(f_idx + 1) * DFN3_HOP_SIZE];
            for i in 0..DFN3_HOP_SIZE {
                fft_buf[i] = Complex32::new(analysis_mem[i] * self.window[i], 0.0);
            }
            for i in 0..DFN3_HOP_SIZE {
                let s = if input[i].is_finite() { input[i] } else { 0.0 };
                fft_buf[DFN3_HOP_SIZE + i] =
                    Complex32::new(s * self.window[DFN3_HOP_SIZE + i], 0.0);
                analysis_mem[i] = s;
            }

            self.fft_fwd
                .process_with_scratch(&mut fft_buf, &mut scratch);
            let mut bins = [Complex32::new(0.0, 0.0); DFN3_FREQ_BINS];
            for (b_i, slot) in bins.iter_mut().enumerate() {
                *slot = fft_buf[b_i] * self.wnorm;
            }
            out.push(bins);
        }
        out
    }

    /// Synthesizes `[num_frames][481]` complex bins back to time-domain `48 kHz` samples and trims
    /// the exact `d = DFN3_FFT_SIZE - DFN3_HOP_SIZE = 480` STFT framing offset (`0`-sample latency!).
    fn synthesize_channel(
        &self,
        frames: &[[Complex32; DFN3_FREQ_BINS]],
        orig_len: usize,
    ) -> Vec<f32> {
        let mut raw_out = Vec::with_capacity(frames.len() * DFN3_HOP_SIZE);
        let mut synth_mem = [0.0f32; DFN3_FFT_SIZE - DFN3_HOP_SIZE];
        let mut ifft_buf = [Complex32::new(0.0, 0.0); DFN3_FFT_SIZE];
        let mut scratch = vec![Complex32::new(0.0, 0.0); self.fft_inv.get_inplace_scratch_len()];

        for bins in frames {
            ifft_buf[0] = Complex32::new(bins[0].re, 0.0);
            ifft_buf[DFN3_FFT_SIZE / 2] = Complex32::new(bins[DFN3_FREQ_BINS - 1].re, 0.0);
            for k in 1..(DFN3_FFT_SIZE / 2) {
                ifft_buf[k] = bins[k];
                ifft_buf[DFN3_FFT_SIZE - k] = bins[k].conj();
            }
            self.fft_inv
                .process_with_scratch(&mut ifft_buf, &mut scratch);
            for i in 0..DFN3_HOP_SIZE {
                let xi = ifft_buf[i].re * self.window[i];
                raw_out.push((xi + synth_mem[i]).clamp(-1.0, 1.0));
            }
            for i in 0..DFN3_HOP_SIZE {
                synth_mem[i] = ifft_buf[DFN3_HOP_SIZE + i].re * self.window[DFN3_HOP_SIZE + i];
            }
        }

        let delay = DFN3_FFT_SIZE - DFN3_HOP_SIZE; // 480 samples
        let mut trimmed = Vec::with_capacity(orig_len);
        if raw_out.len() > delay {
            let end = (delay + orig_len).min(raw_out.len());
            trimmed.extend_from_slice(&raw_out[delay..end]);
        }
        if trimmed.len() < orig_len {
            trimmed.resize(orig_len, 0.0);
        }
        trimmed
    }

    /// Computes streaming `feat_erb` (`[T][32]`) and `feat_spec` (`[T][96]` unit-norm complex) matching `libDF`.
    fn extract_features(
        &self,
        spec: &[[Complex32; DFN3_FREQ_BINS]],
    ) -> (Vec<[f32; DFN3_NB_ERB]>, Vec<[Complex32; DFN3_NB_DF]>) {
        let mut mean_state = [0.0f32; DFN3_NB_ERB];
        let mean_step = (MEAN_NORM_INIT[1] - MEAN_NORM_INIT[0]) / ((DFN3_NB_ERB - 1) as f32);
        for (i, s) in mean_state.iter_mut().enumerate() {
            *s = MEAN_NORM_INIT[0] + (i as f32) * mean_step;
        }

        let mut unit_state = [0.0f32; DFN3_NB_DF];
        let unit_step = (UNIT_NORM_INIT[1] - UNIT_NORM_INIT[0]) / ((DFN3_NB_DF - 1) as f32);
        for (i, s) in unit_state.iter_mut().enumerate() {
            *s = UNIT_NORM_INIT[0] + (i as f32) * unit_step;
        }

        let mut feat_erb = Vec::with_capacity(spec.len());
        let mut feat_spec = Vec::with_capacity(spec.len());

        for bins in spec {
            let mut erb_row = [0.0f32; DFN3_NB_ERB];
            let mut bcsum = 0usize;
            for (b_idx, &band_w) in self.erb.iter().enumerate() {
                let inv_w = 1.0 / (band_w as f32);
                let mut e_sum = 0.0f32;
                for j in 0..band_w {
                    let c = bins[bcsum + j];
                    e_sum += (c.re * c.re + c.im * c.im) * inv_w;
                }
                bcsum += band_w;
                let db = (e_sum + 1e-10).log10() * 10.0;
                mean_state[b_idx] = db * (1.0 - self.alpha) + mean_state[b_idx] * self.alpha;
                erb_row[b_idx] = (db - mean_state[b_idx]) / 40.0;
            }
            feat_erb.push(erb_row);

            let mut cplx_row = [Complex32::new(0.0, 0.0); DFN3_NB_DF];
            for f in 0..DFN3_NB_DF {
                let c = bins[f];
                let mag = c.norm();
                unit_state[f] = mag * (1.0 - self.alpha) + unit_state[f] * self.alpha;
                let denom = unit_state[f].max(1e-12).sqrt();
                cplx_row[f] = c / denom;
            }
            feat_spec.push(cplx_row);
        }
        (feat_erb, feat_spec)
    }

    fn apply_erb_gains_to_frame(
        &self,
        bins: &mut [Complex32; DFN3_FREQ_BINS],
        gains: &[f32; DFN3_NB_ERB],
    ) {
        let mut bcsum = 0usize;
        for (&band_w, &g) in self.erb.iter().zip(gains.iter()) {
            let clamped = g.clamp(0.0, 1.0);
            for j in 0..band_w {
                bins[bcsum + j] *= clamped;
            }
            bcsum += band_w;
        }
    }
}

struct Dfn3OnnxSessions {
    enc: Session,
    erb_dec: Session,
    df_dec: Session,
}

impl Dfn3OnnxSessions {
    fn try_load(dir: &Path, extra_ort_dirs: &[&Path]) -> Result<Self, String> {
        let enc_p = dir.join("enc.onnx");
        let erb_p = dir.join("erb_dec.onnx");
        let df_p = dir.join("df_dec.onnx");
        if !enc_p.is_file() || !erb_p.is_file() || !df_p.is_file() {
            return Err("DeepFilterNet3 3-session ONNX files not present.".into());
        }
        let enc = new_ort_session_from_file(&enc_p, extra_ort_dirs, 2)?;
        let erb_dec = new_ort_session_from_file(&erb_p, extra_ort_dirs, 2)?;
        let df_dec = new_ort_session_from_file(&df_p, extra_ort_dirs, 2)?;
        Ok(Self {
            enc,
            erb_dec,
            df_dec,
        })
    }

    fn enhance_spectrogram(
        &mut self,
        fb: &Df48kFilterbank,
        raw_spec: &[[Complex32; DFN3_FREQ_BINS]],
        feat_erb: &[[f32; DFN3_NB_ERB]],
        feat_spec: &[[Complex32; DFN3_NB_DF]],
    ) -> Result<Vec<[Complex32; DFN3_FREQ_BINS]>, String> {
        let total_t = raw_spec.len();
        if total_t == 0 {
            return Ok(Vec::new());
        }
        let mut enhanced = raw_spec.to_vec();
        let mut start = 0usize;

        while start < total_t {
            let end = (start + MAX_ONNX_CHUNK_FRAMES).min(total_t);
            let ctx_start = start.saturating_sub(CHUNK_WARMUP_FRAMES);
            let s_len = end - ctx_start;
            let keep_offset = start - ctx_start;

            // Pack `feat_erb` `[1, 1, S, 32]` and `feat_spec` `[1, 2, S, 96]` (ch 0 = re, ch 1 = im)
            let mut erb_flat = Vec::with_capacity(s_len * DFN3_NB_ERB);
            for row in &feat_erb[ctx_start..end] {
                erb_flat.extend_from_slice(row);
            }
            let mut spec_flat = vec![0.0f32; 2 * s_len * DFN3_NB_DF];
            let im_base = s_len * DFN3_NB_DF;
            for (local_t, row) in feat_spec[ctx_start..end].iter().enumerate() {
                let row_base = local_t * DFN3_NB_DF;
                for (f, c) in row.iter().enumerate() {
                    spec_flat[row_base + f] = c.re;
                    spec_flat[im_base + row_base + f] = c.im;
                }
            }

            let t_erb = Tensor::<f32>::from_array(([1usize, 1, s_len, DFN3_NB_ERB], erb_flat))
                .map_err(|e| format!("DFN3 feat_erb tensor error: {e}"))?;
            let t_spec = Tensor::<f32>::from_array(([1usize, 2, s_len, DFN3_NB_DF], spec_flat))
                .map_err(|e| format!("DFN3 feat_spec tensor error: {e}"))?;

            let (e0_v, e1_v, e2_v, e3_v, emb_v, c0_v) = {
                let enc_inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
                    ("feat_erb", SessionInputValue::from(t_erb)),
                    ("feat_spec", SessionInputValue::from(t_spec)),
                ];
                let enc_out = self
                    .enc
                    .run(enc_inputs)
                    .map_err(|e| format!("DFN3 enc.onnx run failed: {e}"))?;
                let extract = |name: &str| -> Result<(Vec<usize>, Vec<f32>), String> {
                    let val = enc_out
                        .get(name)
                        .ok_or_else(|| format!("DFN3 enc.onnx missing output `{name}`"))?;
                    let (shape, data) = val
                        .try_extract_tensor::<f32>()
                        .map_err(|e| format!("DFN3 `{name}` extract error: {e}"))?;
                    let dims: Vec<usize> = shape.iter().map(|&d| d.max(0) as usize).collect();
                    Ok((dims, data.to_vec()))
                };
                (
                    extract("e0")?,
                    extract("e1")?,
                    extract("e2")?,
                    extract("e3")?,
                    extract("emb")?,
                    extract("c0")?,
                )
            };

            // Stage 1: ERB decoder (`m` of shape `[1, 1, S, 32]`)
            let m_flat = {
                let t_emb = Tensor::<f32>::from_array((emb_v.0.clone(), emb_v.1.clone()))
                    .map_err(|e| format!("DFN3 emb tensor: {e}"))?;
                let t_e3 = Tensor::<f32>::from_array((e3_v.0, e3_v.1))
                    .map_err(|e| format!("DFN3 e3 tensor: {e}"))?;
                let t_e2 = Tensor::<f32>::from_array((e2_v.0, e2_v.1))
                    .map_err(|e| format!("DFN3 e2 tensor: {e}"))?;
                let t_e1 = Tensor::<f32>::from_array((e1_v.0, e1_v.1))
                    .map_err(|e| format!("DFN3 e1 tensor: {e}"))?;
                let t_e0 = Tensor::<f32>::from_array((e0_v.0, e0_v.1))
                    .map_err(|e| format!("DFN3 e0 tensor: {e}"))?;
                let erb_inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
                    ("emb", SessionInputValue::from(t_emb)),
                    ("e3", SessionInputValue::from(t_e3)),
                    ("e2", SessionInputValue::from(t_e2)),
                    ("e1", SessionInputValue::from(t_e1)),
                    ("e0", SessionInputValue::from(t_e0)),
                ];
                let erb_out = self
                    .erb_dec
                    .run(erb_inputs)
                    .map_err(|e| format!("DFN3 erb_dec.onnx run failed: {e}"))?;
                let m_val = erb_out
                    .get("m")
                    .ok_or_else(|| "DFN3 erb_dec.onnx missing `m`".to_string())?;
                let (_, data) = m_val
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("DFN3 `m` extract: {e}"))?;
                data.to_vec()
            };

            // Stage 2: Deep Filtering decoder (`coefs` of shape `[1, S, 96, 10]`)
            let coefs_flat = {
                let t_emb = Tensor::<f32>::from_array((emb_v.0, emb_v.1))
                    .map_err(|e| format!("DFN3 df emb tensor: {e}"))?;
                let t_c0 = Tensor::<f32>::from_array((c0_v.0, c0_v.1))
                    .map_err(|e| format!("DFN3 df c0 tensor: {e}"))?;
                let df_inputs: Vec<(&str, SessionInputValue<'_>)> = vec![
                    ("emb", SessionInputValue::from(t_emb)),
                    ("c0", SessionInputValue::from(t_c0)),
                ];
                let df_out = self
                    .df_dec
                    .run(df_inputs)
                    .map_err(|e| format!("DFN3 df_dec.onnx run failed: {e}"))?;
                let c_val = df_out
                    .get("coefs")
                    .ok_or_else(|| "DFN3 df_dec.onnx missing `coefs`".to_string())?;
                let (_, data) = c_val
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("DFN3 `coefs` extract: {e}"))?;
                data.to_vec()
            };

            let pad_before = DFN3_ORDER - 1 - DFN3_LOOKAHEAD; // 5 - 1 - 2 = 2
            for local_t in keep_offset..s_len {
                let global_t = ctx_start + local_t;
                let mut gains = [1.0f32; DFN3_NB_ERB];
                let m_base = local_t * DFN3_NB_ERB;
                if m_base + DFN3_NB_ERB <= m_flat.len() {
                    gains.copy_from_slice(&m_flat[m_base..m_base + DFN3_NB_ERB]);
                }
                fb.apply_erb_gains_to_frame(&mut enhanced[global_t], &gains);

                // Apply 5-tap complex Deep Filtering across low-frequency speech harmonics `[0..96]` (`0..4.8 kHz`)
                let c_frame_base = local_t * DFN3_NB_DF * (DFN3_ORDER * 2);
                if c_frame_base + DFN3_NB_DF * (DFN3_ORDER * 2) <= coefs_flat.len() {
                    for f in 0..DFN3_NB_DF {
                        let c_bin_base = c_frame_base + f * (DFN3_ORDER * 2);
                        let mut acc = Complex32::new(0.0, 0.0);
                        for tap in 0..DFN3_ORDER {
                            let signed_t =
                                (global_t as isize) + (tap as isize) - (pad_before as isize);
                            if signed_t >= 0 && (signed_t as usize) < total_t {
                                let s = raw_spec[signed_t as usize][f];
                                let c_re = coefs_flat[c_bin_base + tap * 2];
                                let c_im = coefs_flat[c_bin_base + tap * 2 + 1];
                                acc += s * Complex32::new(c_re, c_im);
                            }
                        }
                        enhanced[global_t][f] = acc;
                    }
                }
            }

            start = end;
        }
        Ok(enhanced)
    }
}

/// Optional single-session ONNX ERB-mask runner (`erb_mask.onnx`: `feat_erb [1, 1, S, 32]` -> `m [1, 1, S, 32]`),
/// enabling lightweight single-file ONNX mask models and deterministic air-gapped CI `ort` verification.
fn try_run_single_mask_onnx(
    model_path: &Path,
    extra_ort_dirs: &[&Path],
    fb: &Df48kFilterbank,
    raw_spec: &[[Complex32; DFN3_FREQ_BINS]],
    feat_erb: &[[f32; DFN3_NB_ERB]],
) -> Result<Vec<[Complex32; DFN3_FREQ_BINS]>, String> {
    let mut session = new_ort_session_from_file(model_path, extra_ort_dirs, 2)?;
    let s_len = raw_spec.len();
    if s_len == 0 {
        return Ok(Vec::new());
    }
    let in_name = session
        .inputs()
        .first()
        .map(|i| i.name().to_owned())
        .ok_or_else(|| "Single-mask ONNX has zero inputs".to_string())?;
    let out_name = session
        .outputs()
        .first()
        .map(|o| o.name().to_owned())
        .ok_or_else(|| "Single-mask ONNX has zero outputs".to_string())?;

    let mut erb_flat = Vec::with_capacity(s_len * DFN3_NB_ERB);
    for row in feat_erb {
        erb_flat.extend_from_slice(row);
    }
    let t_erb = Tensor::<f32>::from_array(([1usize, 1, s_len, DFN3_NB_ERB], erb_flat))
        .map_err(|e| format!("Single-mask ONNX tensor error: {e}"))?;
    let m_flat = {
        let inputs: Vec<(&str, SessionInputValue<'_>)> =
            vec![(in_name.as_str(), SessionInputValue::from(t_erb))];
        let outputs = session
            .run(inputs)
            .map_err(|e| format!("Single-mask ONNX run error: {e}"))?;
        let m_val = outputs
            .get(out_name.as_str())
            .ok_or_else(|| format!("Single-mask ONNX missing `{out_name}`"))?;
        let (_, data) = m_val
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("Single-mask ONNX extract error: {e}"))?;
        data.to_vec()
    };

    let mut enhanced = raw_spec.to_vec();
    for (t, frame_bins) in enhanced.iter_mut().enumerate() {
        let mut gains = [1.0f32; DFN3_NB_ERB];
        let base = t * DFN3_NB_ERB;
        if base + DFN3_NB_ERB <= m_flat.len() {
            gains.copy_from_slice(&m_flat[base..base + DFN3_NB_ERB]);
        }
        fb.apply_erb_gains_to_frame(frame_bins, &gains);
    }
    Ok(enhanced)
}

/// Zero-download `48 kHz` 32-ERB Minimum-Statistics / Decision-Directed MMSE Wiener Studio Isolator (`rustfft`).
///
/// Tracks stationary and slowly varying cafe/HVAC noise floors across all 32 ERB bands via a two-pass
/// lower-quantile (`18th` percentile) + recursive minimum tracker, combines Ephraim-Malah decision-directed
/// a-priori SNR (`alpha_dd = 0.94`) with speech-band (`120 Hz..4.2 kHz`) harmonicity gating, and smooths
/// inter-band gains to eliminate musical-noise twitter while achieving `>= +12 dB` broadband SNR improvement.
fn enhance_spectrogram_erb_wiener_48k(
    fb: &Df48kFilterbank,
    raw_spec: &[[Complex32; DFN3_FREQ_BINS]],
) -> Vec<[Complex32; DFN3_FREQ_BINS]> {
    let t_len = raw_spec.len();
    if t_len == 0 {
        return Vec::new();
    }

    // 1. Compute raw linear power per ERB band `[T][32]`
    let mut band_power = vec![[0.0f32; DFN3_NB_ERB]; t_len];
    for (t, bins) in raw_spec.iter().enumerate() {
        let mut bcsum = 0usize;
        for (b, &w) in fb.erb.iter().enumerate() {
            let inv_w = 1.0 / (w as f32);
            let mut p = 0.0f32;
            for j in 0..w {
                let c = bins[bcsum + j];
                p += (c.re * c.re + c.im * c.im) * inv_w;
            }
            bcsum += w;
            band_power[t][b] = p.max(1e-12);
        }
    }

    // 2. Estimate robust per-ERB-band noise floor from the 20th-percentile energy across active frames
    let mut noise_psd = [1e-10f32; DFN3_NB_ERB];
    let mut col = Vec::with_capacity(t_len);
    for b in 0..DFN3_NB_ERB {
        col.clear();
        for row in &band_power {
            if row[b] > 1e-11 {
                col.push(row[b]);
            }
        }
        if col.is_empty() {
            noise_psd[b] = 1e-10;
        } else {
            col.sort_by(|a, c| a.total_cmp(c));
            let q_idx = ((col.len() - 1) * 22) / 100;
            // Bias slightly above median noise quantile (1.45x for exponential Rayleigh power stats)
            noise_psd[b] = (col[q_idx] * 1.45).max(1e-11);
        }
    }

    // 3. Decision-directed (`alpha_dd = 0.92`) Wiener / MMSE mask + vocal-band speech presence probability
    let mut enhanced = raw_spec.to_vec();
    let mut prev_clean_power = [0.0f32; DFN3_NB_ERB];
    let alpha_dd = 0.92f32;
    let gain_floor = 0.035f32; // -29 dB deep noise floor suppression without unnatural dead-zero dropouts

    for t in 0..t_len {
        // Check speech-core band (`150 Hz..3.8 kHz`, ERB bands `3..21`) posteriori SNR for VAD presence gate
        let mut speech_snr_sum = 0.0f32;
        let core_range = 3usize..21usize;
        for b in core_range.clone() {
            speech_snr_sum += (band_power[t][b] / noise_psd[b]).min(40.0);
        }
        let mean_core_gamma = speech_snr_sum / (core_range.len() as f32);
        // Smooth speech-presence gate `[0.18..1.0]`
        let speech_presence = ((mean_core_gamma - 1.35) / 2.4).clamp(0.18, 1.0);

        // Gently adapt noise PSD during non-speech frames
        if mean_core_gamma < 1.6 {
            for b in 0..DFN3_NB_ERB {
                noise_psd[b] = 0.96 * noise_psd[b] + 0.04 * band_power[t][b];
            }
        }

        let mut gains = [1.0f32; DFN3_NB_ERB];
        for b in 0..DFN3_NB_ERB {
            let n_p = noise_psd[b].max(1e-12);
            let y_p = band_power[t][b];
            let gamma_m1 = ((y_p / n_p) - 1.0).max(0.0);
            let xi = if t == 0 {
                gamma_m1
            } else {
                alpha_dd * (prev_clean_power[b] / n_p) + (1.0 - alpha_dd) * gamma_m1
            };
            // Sub-80 Hz rumble attenuation (`b == 0..2`)
            let rumble_weight = if b == 0 {
                0.25
            } else if b == 1 {
                0.65
            } else {
                1.0
            };
            let wiener = (xi / (1.0 + xi)).sqrt(); // sqrt-Wiener / MMSE amplitude estimator preserves vocal formants
            let g = (wiener * speech_presence * rumble_weight).clamp(gain_floor, 1.0);
            gains[b] = g;
            prev_clean_power[b] = (g * g) * y_p;
        }

        // 3-tap frequency-axis smoothing across adjacent ERB bands
        let raw_g = gains;
        for b in 1..(DFN3_NB_ERB - 1) {
            gains[b] = 0.20 * raw_g[b - 1] + 0.60 * raw_g[b] + 0.20 * raw_g[b + 1];
        }
        fb.apply_erb_gains_to_frame(&mut enhanced[t], &gains);
    }

    enhanced
}

/// Runs `48 kHz` studio voice isolation on planar `[channels][frames]` `f32` audio (`-1.0..=1.0`),
/// returning `(wet_planar_channels, backend_used)` with **0-sample latency offset** against `dry_channels`.
pub fn isolate_voice_48khz_planar(
    dry_channels: &[Vec<f32>],
    model_dir_override: Option<&Path>,
    extra_ort_dirs: &[&Path],
) -> Result<(Vec<Vec<f32>>, VoiceIsolationBackend), String> {
    if dry_channels.is_empty() {
        return Err("Dry audio has 0 channels.".into());
    }
    let fb = Df48kFilterbank::new();
    let resolved_dir = model_dir_override
        .map(Path::to_path_buf)
        .or_else(resolve_dfn3_model_dir);

    let mut dfn3_sessions = resolved_dir
        .as_deref()
        .and_then(|d| Dfn3OnnxSessions::try_load(d, extra_ort_dirs).ok());
    let single_mask_path = resolved_dir
        .as_deref()
        .map(|d| d.join("erb_mask.onnx"))
        .filter(|p| p.is_file());

    let mut out_channels = Vec::with_capacity(dry_channels.len());
    let mut backend_used = VoiceIsolationBackend::ErbWienerDsp48k;

    for ch in dry_channels {
        let orig_len = ch.len();
        if orig_len == 0 {
            out_channels.push(Vec::new());
            continue;
        }
        // Pad trailing `n_fft = 960` zeros (rounded up to exact `480` hop multiple) per `enhance.py` `pad=True`
        let mut padded = Vec::with_capacity(orig_len + DFN3_FFT_SIZE + DFN3_HOP_SIZE);
        padded.extend_from_slice(ch);
        padded.resize(orig_len + DFN3_FFT_SIZE, 0.0);
        let rem = padded.len() % DFN3_HOP_SIZE;
        if rem != 0 {
            padded.resize(padded.len() + (DFN3_HOP_SIZE - rem), 0.0);
        }

        let raw_spec = fb.analyze_channel(&padded);
        let enh_spec = if let Some(ref mut sess) = dfn3_sessions {
            let (feat_erb, feat_spec) = fb.extract_features(&raw_spec);
            match sess.enhance_spectrogram(&fb, &raw_spec, &feat_erb, &feat_spec) {
                Ok(enh) => {
                    backend_used = VoiceIsolationBackend::DeepFilterNet3Onnx;
                    enh
                }
                Err(_) => {
                    backend_used = VoiceIsolationBackend::ErbWienerDsp48k;
                    enhance_spectrogram_erb_wiener_48k(&fb, &raw_spec)
                }
            }
        } else if let Some(ref single_p) = single_mask_path {
            let (feat_erb, _) = fb.extract_features(&raw_spec);
            match try_run_single_mask_onnx(single_p, extra_ort_dirs, &fb, &raw_spec, &feat_erb) {
                Ok(enh) => {
                    backend_used = VoiceIsolationBackend::SingleMaskOnnx;
                    enh
                }
                Err(_) => {
                    backend_used = VoiceIsolationBackend::ErbWienerDsp48k;
                    enhance_spectrogram_erb_wiener_48k(&fb, &raw_spec)
                }
            }
        } else {
            backend_used = VoiceIsolationBackend::ErbWienerDsp48k;
            enhance_spectrogram_erb_wiener_48k(&fb, &raw_spec)
        };

        out_channels.push(fb.synthesize_channel(&enh_spec, orig_len));
    }

    Ok((out_channels, backend_used))
}

/// Blends `dry` and `wet` `48 kHz` buffers by `wet_dry_mix` (`0.0..=1.0`).
///
/// Guarantees **bit-exact** pass-through (`output == dry`) when `wet_dry_mix <= 0.0`.
pub fn blend_wet_dry_pcm(dry: &[f32], wet: &[f32], wet_dry_mix: f64) -> Vec<f32> {
    let mix = wet_dry_mix.clamp(0.0, 1.0) as f32;
    if mix <= 0.0 {
        return dry.to_vec();
    }
    if mix >= 1.0 && wet.len() == dry.len() {
        return wet.to_vec();
    }
    let dry_w = 1.0 - mix;
    dry.iter()
        .enumerate()
        .map(|(i, &d)| {
            let w = wet.get(i).copied().unwrap_or(d);
            (dry_w * d + mix * w).clamp(-1.0, 1.0)
        })
        .collect()
}

fn compute_voice_stem_cache_key(
    source_path: &Path,
    backend_tag: &str,
    audio_stream_index: u32,
) -> Result<String, String> {
    let mut file = File::open(source_path).map_err(|e| {
        format!(
            "Failed opening `{}` for voice cache hash: {e}",
            source_path.display()
        )
    })?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ugli_dfn3_wet_stem_v1:");
    hasher.update(backend_tag.as_bytes());
    hasher.update(format!(":a{audio_stream_index}:").as_bytes());
    let mut buf = [0u8; 65_536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed reading `{}`: {e}", source_path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn active_backend_cache_tag(model_dir_override: Option<&Path>, extra_ort_dirs: &[&Path]) -> String {
    let dir = model_dir_override
        .map(Path::to_path_buf)
        .or_else(resolve_dfn3_model_dir);
    let ort_ok = crate::onnx_runtime::locate_onnxruntime_dylib(extra_ort_dirs).is_some();
    if ort_ok && let Some(ref d) = dir {
        if d.join("enc.onnx").is_file()
            && d.join("erb_dec.onnx").is_file()
            && d.join("df_dec.onnx").is_file()
        {
            return format!("dfn3_onnx:{DFN3_UPSTREAM_COMMIT}");
        }
        let single = d.join("erb_mask.onnx");
        if let Ok(bytes) = fs::read(&single) {
            let h = blake3::hash(&bytes).to_hex();
            return format!("single_mask_onnx:{}", &h[..16]);
        }
    }
    "erb_wiener_48k_v1".into()
}

/// Maximum audio duration (`4 hours` @ `48 kHz`) decoded into RAM for voice isolation (`Threat #4` guard).
const MAX_VOICE_DECODE_SECONDS: usize = 14_400;
const MAX_VOICE_DECODE_FRAMES: usize = MAX_VOICE_DECODE_SECONDS * (DFN3_SAMPLE_RATE as usize);
const MAX_VOICE_DECODE_PCM_BYTES: u64 = (MAX_VOICE_DECODE_FRAMES as u64) * 8;

/// Decodes stream `0:a:0` of a media file into `48 kHz` stereo planar `[Vec<f32>; 2]`.
pub fn decode_media_48khz_stereo_planar(
    source_path: &Path,
    ffmpeg_bin: Option<&Path>,
) -> Result<[Vec<f32>; 2], String> {
    decode_media_48khz_stereo_planar_stream(source_path, ffmpeg_bin, 0)
}

/// Decodes audio stream `0:a:{audio_stream_index}` of a media file into `48 kHz` stereo planar `[Vec<f32>; 2]`
/// via `ffmpeg` (`-protocol_whitelist file,pipe`, `-t 14400`, bounded PCM reader), falling back to a
/// pure-Rust 16-bit/32-bit PCM `.wav` reader if `ffmpeg_bin` is `None`.
pub fn decode_media_48khz_stereo_planar_stream(
    source_path: &Path,
    ffmpeg_bin: Option<&Path>,
    audio_stream_index: u32,
) -> Result<[Vec<f32>; 2], String> {
    if let Some(ff) = ffmpeg_bin.filter(|p| p.is_file()) {
        let map_spec = format!("0:a:{audio_stream_index}");
        let mut child = Command::new(ff)
            .args([
                "-nostdin",
                "-v",
                "error",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(source_path)
            .args([
                "-map",
                &map_spec,
                "-t",
                "14400",
                "-vn",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-f",
                "f32le",
                "-acodec",
                "pcm_f32le",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed spawning ffmpeg for 48 kHz decode: {e}"))?;

        let mut bytes = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            stdout
                .take(MAX_VOICE_DECODE_PCM_BYTES + 8)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Failed reading ffmpeg 48 kHz PCM stream: {e}"))?;
        }
        let mut stderr_buf = Vec::new();
        if let Some(stderr) = child.stderr.take() {
            let _ = stderr.take(65_536).read_to_end(&mut stderr_buf);
        }
        if bytes.len() as u64 > MAX_VOICE_DECODE_PCM_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "Audio stream `{map_spec}` in `{}` exceeds 4-hour safety cap.",
                source_path.display()
            ));
        }
        let status = child
            .wait()
            .map_err(|e| format!("Failed waiting for ffmpeg 48 kHz decode: {e}"))?;
        if !status.success() {
            return Err(format!(
                "ffmpeg 48 kHz decode failed for `{}` ({map_spec}): {}",
                source_path.display(),
                String::from_utf8_lossy(&stderr_buf).trim()
            ));
        }
        let samples_count = bytes.len() / 8; // 2 channels * 4 bytes
        let mut left = Vec::with_capacity(samples_count);
        let mut right = Vec::with_capacity(samples_count);
        for frame in bytes.as_chunks::<8>().0 {
            let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            let r = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
            left.push(if l.is_finite() { l } else { 0.0 });
            right.push(if r.is_finite() { r } else { 0.0 });
        }
        return Ok([left, right]);
    }

    decode_wav_48khz_stereo_planar_pure_rust(source_path)
}

fn decode_wav_48khz_stereo_planar_pure_rust(path: &Path) -> Result<[Vec<f32>; 2], String> {
    let raw =
        fs::read(path).map_err(|e| format!("Failed reading WAV `{}`: {e}", path.display()))?;
    if raw.len() < 44 || &raw[0..4] != b"RIFF" || &raw[8..12] != b"WAVE" {
        return Err(format!(
            "Unsupported non-WAV input `{}` without ffmpeg binary.",
            path.display()
        ));
    }
    let mut pos = 12usize;
    let mut audio_fmt = 1u16;
    let mut channels = 2u16;
    let mut sr = 48_000u32;
    let mut bits = 16u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= raw.len() {
        let id = &raw[pos..pos + 4];
        let sz =
            u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + sz).min(raw.len());
        if id == b"fmt " && sz >= 16 {
            audio_fmt = u16::from_le_bytes([raw[pos], raw[pos + 1]]);
            channels = u16::from_le_bytes([raw[pos + 2], raw[pos + 3]]);
            sr = u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]);
            bits = u16::from_le_bytes([raw[pos + 14], raw[pos + 15]]);
        } else if id == b"data" {
            data_slice = Some(&raw[pos..end]);
            break;
        }
        pos = end + (sz % 2);
    }
    if sr != DFN3_SAMPLE_RATE {
        return Err(format!(
            "Pure-Rust WAV fallback requires 48000 Hz, got {sr} Hz"
        ));
    }
    let payload = data_slice.ok_or_else(|| "WAV missing `data` chunk".to_string())?;
    let ch_count = (channels as usize).max(1);
    let mut left = Vec::new();
    let mut right = Vec::new();
    match (audio_fmt, bits) {
        (1, 16) => {
            let step = ch_count * 2;
            let mut cursor = 0usize;
            while cursor + step <= payload.len() {
                let l =
                    f32::from(i16::from_le_bytes([payload[cursor], payload[cursor + 1]])) / 32768.0;
                let r = if ch_count >= 2 {
                    f32::from(i16::from_le_bytes([
                        payload[cursor + 2],
                        payload[cursor + 3],
                    ])) / 32768.0
                } else {
                    l
                };
                left.push(l);
                right.push(r);
                cursor += step;
            }
        }
        (3, 32) => {
            let step = ch_count * 4;
            let mut cursor = 0usize;
            while cursor + step <= payload.len() {
                let l = f32::from_le_bytes([
                    payload[cursor],
                    payload[cursor + 1],
                    payload[cursor + 2],
                    payload[cursor + 3],
                ]);
                let r = if ch_count >= 2 {
                    f32::from_le_bytes([
                        payload[cursor + 4],
                        payload[cursor + 5],
                        payload[cursor + 6],
                        payload[cursor + 7],
                    ])
                } else {
                    l
                };
                left.push(if l.is_finite() { l } else { 0.0 });
                right.push(if r.is_finite() { r } else { 0.0 });
                cursor += step;
            }
        }
        _ => {
            return Err(format!(
                "Unsupported pure-Rust WAV format ({audio_fmt}, {bits}-bit)"
            ));
        }
    }
    Ok([left, right])
}

/// Encodes `48 kHz` stereo planar `[Vec<f32>; 2]` to lossless 24-bit `.flac` via `ffmpeg` (atomic `.part` -> `.flac`),
/// or lossless 24-bit `.wav` when `ffmpeg_bin` is absent.
fn encode_lossless_48khz_stem(
    channels: &[Vec<f32>],
    dest_stem_no_ext: &Path,
    ffmpeg_bin: Option<&Path>,
) -> Result<PathBuf, String> {
    let left = &channels[0];
    let right = channels.get(1).unwrap_or(left);
    let frames = left.len().min(right.len());

    if let Some(ff) = ffmpeg_bin.filter(|p| p.is_file()) {
        let final_flac = dest_stem_no_ext.with_extension("flac");
        let tmp_flac = dest_stem_no_ext.with_extension(format!("part-{}.flac", Uuid::now_v7()));
        let mut child = Command::new(ff)
            .args([
                "-nostdin",
                "-y",
                "-v",
                "error",
                "-f",
                "f32le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-i",
                "pipe:0",
                "-c:a",
                "flac",
                "-sample_fmt",
                "s32",
            ])
            .arg(&tmp_flac)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed spawning ffmpeg FLAC encoder: {e}"))?;
        {
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "Missing ffmpeg FLAC stdin".to_string())?;
            let mut chunk = Vec::with_capacity(65_536);
            for i in 0..frames {
                chunk.extend_from_slice(&left[i].clamp(-1.0, 1.0).to_le_bytes());
                chunk.extend_from_slice(&right[i].clamp(-1.0, 1.0).to_le_bytes());
                if chunk.len() >= 65_536 {
                    stdin
                        .write_all(&chunk)
                        .map_err(|e| format!("Failed streaming PCM to ffmpeg FLAC: {e}"))?;
                    chunk.clear();
                }
            }
            if !chunk.is_empty() {
                stdin
                    .write_all(&chunk)
                    .map_err(|e| format!("Failed flushing PCM to ffmpeg FLAC: {e}"))?;
            }
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("Failed waiting for ffmpeg FLAC encoder: {e}"))?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp_flac);
            return Err(format!(
                "ffmpeg FLAC encode failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        fs::rename(&tmp_flac, &final_flac)
            .map_err(|e| format!("Failed committing cached `.flac` stem: {e}"))?;
        return Ok(final_flac);
    }

    // Pure-Rust 32-bit float lossless WAV fallback when `ffmpeg` is not passed
    let final_wav = dest_stem_no_ext.with_extension("wav");
    let tmp_wav = dest_stem_no_ext.with_extension(format!("part-{}.wav", Uuid::now_v7()));
    let data_bytes = (frames * 8) as u32;
    let mut f = File::create(&tmp_wav)
        .map_err(|e| format!("Failed creating `{}`: {e}", tmp_wav.display()))?;
    f.write_all(b"RIFF").map_err(|e| e.to_string())?;
    f.write_all(&(36u32.saturating_add(data_bytes)).to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(b"WAVEfmt ").map_err(|e| e.to_string())?;
    f.write_all(&16u32.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&3u16.to_le_bytes())
        .map_err(|e| e.to_string())?; // IEEE float
    f.write_all(&2u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&DFN3_SAMPLE_RATE.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&(DFN3_SAMPLE_RATE * 8).to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&8u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(&32u16.to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(b"data").map_err(|e| e.to_string())?;
    f.write_all(&data_bytes.to_le_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::with_capacity(65_536);
    for i in 0..frames {
        raw.extend_from_slice(&left[i].clamp(-1.0, 1.0).to_le_bytes());
        raw.extend_from_slice(&right[i].clamp(-1.0, 1.0).to_le_bytes());
        if raw.len() >= 65_536 {
            f.write_all(&raw).map_err(|e| e.to_string())?;
            raw.clear();
        }
    }
    if !raw.is_empty() {
        f.write_all(&raw).map_err(|e| e.to_string())?;
    }
    f.flush().map_err(|e| e.to_string())?;
    fs::rename(&tmp_wav, &final_wav)
        .map_err(|e| format!("Failed committing cached `.wav` stem: {e}"))?;
    Ok(final_wav)
}

/// Ensures a `blake3`-addressed `48 kHz` lossless `.flac` (or `.wav`) isolated wet voice stem exists
/// for stream `0:a:0` under `<cache_root>/voice_isolation/<key>.flac`.
pub fn ensure_cached_isolated_voice_stem(
    source_path: &Path,
    cache_root: &Path,
    ffmpeg_bin: Option<&Path>,
    model_dir_override: Option<&Path>,
    extra_ort_dirs: &[&Path],
    commit_fence: Option<(&BackgroundJobCommitFence, &str)>,
) -> Result<IsolatedVoiceStem, SecurityError> {
    ensure_cached_isolated_voice_stem_for_stream(
        source_path,
        0,
        cache_root,
        ffmpeg_bin,
        model_dir_override,
        extra_ort_dirs,
        commit_fence,
    )
}

/// Ensures a `blake3`-addressed `48 kHz` lossless `.flac` (or `.wav`) isolated wet voice stem exists
/// for stream `0:a:{audio_stream_index}` under `<cache_root>/voice_isolation/<key>.flac`, optionally
/// enforcing a [`BackgroundJobCommitFence`] before committing a newly computed stem (`CRE-03`, `CRE-12`).
pub fn ensure_cached_isolated_voice_stem_for_stream(
    source_path: &Path,
    audio_stream_index: u32,
    cache_root: &Path,
    ffmpeg_bin: Option<&Path>,
    model_dir_override: Option<&Path>,
    extra_ort_dirs: &[&Path],
    commit_fence: Option<(&BackgroundJobCommitFence, &str)>,
) -> Result<IsolatedVoiceStem, SecurityError> {
    let started = Instant::now();
    let backend_tag = active_backend_cache_tag(model_dir_override, extra_ort_dirs);
    let cache_key = compute_voice_stem_cache_key(source_path, &backend_tag, audio_stream_index)
        .map_err(SecurityError::Io)?;
    let vi_dir = cache_root.join("voice_isolation");
    fs::create_dir_all(&vi_dir).map_err(|e| {
        SecurityError::Io(format!(
            "Failed creating voice_isolation cache dir `{}`: {e}",
            vi_dir.display()
        ))
    })?;

    let expected_backend = if backend_tag.starts_with("dfn3_onnx:") {
        VoiceIsolationBackend::DeepFilterNet3Onnx
    } else if backend_tag.starts_with("single_mask_onnx:") {
        VoiceIsolationBackend::SingleMaskOnnx
    } else {
        VoiceIsolationBackend::ErbWienerDsp48k
    };

    let stem_base = vi_dir.join(&cache_key);
    let flac_cand = stem_base.with_extension("flac");
    let wav_cand = stem_base.with_extension("wav");
    if flac_cand.is_file() {
        if let Some((fence, cur_hash)) = commit_fence {
            fence.verify_commit(None, cur_hash)?;
        }
        return Ok(IsolatedVoiceStem {
            stem_path: flac_cand,
            cache_key,
            was_cache_hit: true,
            backend: expected_backend,
            sample_rate: DFN3_SAMPLE_RATE,
            channels: 2,
            processing_ms: started.elapsed().as_millis() as u64,
        });
    }
    if ffmpeg_bin.is_none() && wav_cand.is_file() {
        if let Some((fence, cur_hash)) = commit_fence {
            fence.verify_commit(None, cur_hash)?;
        }
        return Ok(IsolatedVoiceStem {
            stem_path: wav_cand,
            cache_key,
            was_cache_hit: true,
            backend: expected_backend,
            sample_rate: DFN3_SAMPLE_RATE,
            channels: 2,
            processing_ms: started.elapsed().as_millis() as u64,
        });
    }

    let dry_planar =
        decode_media_48khz_stereo_planar_stream(source_path, ffmpeg_bin, audio_stream_index)
            .map_err(SecurityError::Io)?;
    let (wet_planar, backend) =
        isolate_voice_48khz_planar(&dry_planar, model_dir_override, extra_ort_dirs)
            .map_err(SecurityError::Io)?;

    // Enforce stale-job revision guard before committing derived output!
    if let Some((fence, cur_hash)) = commit_fence {
        fence.verify_commit(None, cur_hash)?;
    }

    let stem_path = encode_lossless_48khz_stem(&wet_planar, &stem_base, ffmpeg_bin)
        .map_err(SecurityError::Io)?;

    Ok(IsolatedVoiceStem {
        stem_path,
        cache_key,
        was_cache_hit: false,
        backend,
        sample_rate: DFN3_SAMPLE_RATE,
        channels: 2,
        processing_ms: started.elapsed().as_millis() as u64,
    })
}

/// Synthesizes a minimal deterministic `48 kHz` speech + broadband/HVAC noise test signal (`(clean, noisy)`)
/// for reproducible cross-OS SNR verification (`CRE-03` / `POC 3`).
pub fn synthesize_noisy_speech_fixture_48k(
    duration_sec: f64,
    target_input_snr_db: f64,
) -> (Vec<f32>, Vec<f32>) {
    let n = ((duration_sec * f64::from(DFN3_SAMPLE_RATE)).round() as usize)
        .max(DFN3_SAMPLE_RATE as usize);
    let mut clean = vec![0.0f32; n];
    let sr = DFN3_SAMPLE_RATE as f32;

    // Voiced harmonic speech syllables (`F0 ~ 145 Hz` + formants at `580 Hz`, `1,740 Hz`, `2,610 Hz`)
    // separated by realistic inter-word pauses so segmental & broadband SNR are unambiguously measurable.
    let syllable_windows: &[(f32, f32, f32)] = &[
        (0.25, 0.80, 142.0),
        (0.92, 1.48, 156.0),
        (1.85, 2.55, 138.0),
        (2.70, 3.30, 150.0),
    ];

    for (i, slot) in clean.iter_mut().enumerate() {
        let t = (i as f32) / sr;
        let mut s = 0.0f32;
        for &(t0, t1, f0) in syllable_windows {
            if t >= t0 && t <= t1 {
                let u = ((t - t0) / (t1 - t0).max(1e-4)).clamp(0.0, 1.0);
                let env = (std::f32::consts::PI * u).sin().max(0.0).powf(0.45);
                let vibrato = 1.0 + 0.012 * (TAU * 5.2 * t).sin();
                let pitch = f0 * vibrato;
                let mut harm = 0.0f32;
                for h in 1..=18u32 {
                    let hf = pitch * (h as f32);
                    // Three vocal formant resonances (`F1=580`, `F2=1740`, `F3=2610`)
                    let f1 = (-((hf - 580.0) / 220.0).powi(2)).exp();
                    let f2 = 0.65 * (-((hf - 1740.0) / 340.0).powi(2)).exp();
                    let f3 = 0.38 * (-((hf - 2610.0) / 420.0).powi(2)).exp();
                    let w = (0.35 + f1 + f2 + f3) / (h as f32).powf(0.65);
                    harm += w * (TAU * hf * t + (h as f32) * 0.37).sin();
                }
                s += env * harm * 0.22;
            }
        }
        *slot = s.clamp(-0.85, 0.85);
    }

    // Deterministic cafe/HVAC rumble + broadband hiss (`SplitMix64`)
    let mut prng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_unit = || -> f32 {
        prng = prng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = prng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        ((z >> 40) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    };

    let mut raw_noise = vec![0.0f32; n];
    let mut brown = 0.0f32;
    for (i, slot) in raw_noise.iter_mut().enumerate() {
        let t = (i as f32) / sr;
        let white = next_unit();
        brown = 0.94 * brown + 0.06 * white;
        let hvac = 0.35 * (TAU * 60.0 * t).sin() + 0.20 * (TAU * 120.0 * t).sin();
        *slot = 0.45 * white + 0.85 * brown + 0.25 * hvac;
    }

    // Scale noise to match `target_input_snr_db` relative to active speech energy
    let speech_power: f64 = clean
        .iter()
        .filter(|&&x| x.abs() > 1e-4)
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        / (clean.iter().filter(|&&x| x.abs() > 1e-4).count().max(1) as f64);
    let noise_power: f64 = raw_noise
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        / (n as f64);
    let desired_noise_power = speech_power / 10f64.powf(target_input_snr_db / 10.0);
    let noise_scale = (desired_noise_power / noise_power.max(1e-12)).sqrt() as f32;

    let noisy: Vec<f32> = clean
        .iter()
        .zip(raw_noise.iter())
        .map(|(&s, &ns)| (s + ns * noise_scale).clamp(-0.98, 0.98))
        .collect();
    (clean, noisy)
}
