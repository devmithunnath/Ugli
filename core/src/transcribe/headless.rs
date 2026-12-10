//! Cross-platform headless speech model catalog, SHA-256 resumable GGML installer,
//! acoustic onset snapper, and background/synchronous `transcribe_media` job runner (`LITE-05`).
//!
//! Orchestrates:
//! 1. Dual speech catalog & locale router across `Parakeet-TDT-0.6B-v3` (`INT8` ONNX, 25 languages,
//!    `CC-BY-4.0`), `Whisper Large-v3-Turbo` (`q5_0` & `fp16` GGML, 99+ global languages, `MIT`),
//!    and opt-in / BYO `CrisperWhisper` GGML (verbatim English/German disfluencies).
//! 2. Per-source media pipeline: `MediaTools::extract_audio` (`16 kHz` mono WAV) ->
//!    `Peaks::load_or_generate` (`RCPK` `peaks.bin`) -> `silence::detect` (`Silero VAD` +
//!    `10 ms` loudness `silence.json`) -> `-60 dBFS` silent-track fast-path -> `plan_source` ->
//!    ASR (`Parakeet` or `Whisper`) -> `stitch_pieces` -> `speech_edges::refine` ->
//!    `-10 ms` acoustic rising-edge onset snapping -> `sentences::build` -> initial captions.
//! 3. Revision-fenced (`BackgroundJobCommitFence`) background job lifecycle (`0..=100%` atomic
//!    `progress.json` / `staged_transcript.json` / `result.json` + instant cancellation) and
//!    transactional single-step Undo/Redo commits.

pub use super::whisper::{
    CRISPER_WHISPER_TURBO_FP16_SHA, WHISPER_TURBO_FP16_SHA, WHISPER_TURBO_Q5_0_SHA,
};
use super::{
    TranscribeError, TranscribeRequest, Transcriber, WordTiming,
    parakeet::{
        PARAKEET_BUNDLE_SUBDIR, PARAKEET_ENGINE_ID, ParakeetBundleSpec, ParakeetInstallError,
        ParakeetSpeechModel, file_url_to_local_path, install_or_verify_parakeet_bundle,
        sha256_file_hex, supports_parakeet_locale, verify_parakeet_bundle,
    },
    sentences, stitch,
    whisper::{OfflineSpeechModel, OfflineSpeechRequest},
};
use crate::{
    audio::{
        cache::ProjectCache,
        extract::{Cancellation, ExtractOptions},
        peaks::Peaks,
        silence::{self, SilenceMap, SilenceOptions, WINDOW_FLICKS},
    },
    media::locate::MediaTools,
    model::{
        SourceId,
        piece::{Piece, PieceStatus},
        source::Source,
        word::Word,
    },
    pipeline::planner::{PlannerOptions, plan_source},
    project::{Checkpoint, Document, PieceWords},
    rules::speech_edges,
    time::{FLICKS_PER_SECOND, Time, TimeRange},
    tools::{
        ToolContext, ToolError, ToolOutcome, ToolResult, ToolSpec,
        security::{BackgroundJobCommitFence, SecurityError},
    },
};
use futures_util::future::{AbortHandle, Abortable};
use reqwest::{StatusCode, blocking::Client, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

/// Peak loudness ceiling (`dBFS`) at or below which a track is treated as silent room-floor /
/// muted audio and bypasses ASR model loading & decoding (`0` words emitted).
pub const SILENT_TRACK_DBFS_THRESHOLD: f32 = -60.0;

/// Immutable upstream `ggerganov/whisper.cpp` commit for `Large-v3-Turbo` GGML weights (`MIT`).
pub const WHISPER_CPP_UPSTREAM_REVISION: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

/// Immutable upstream `drbaph/CrisperWhisper2.0-GGML` commit for opt-in `CrisperWhisper` weights.
pub const CRISPER_GGML_UPSTREAM_REVISION: &str = "0784e207abcd309880909344f28e4a1e5ce50931";

pub const WHISPER_TURBO_Q5_0_FILENAME: &str = "ggml-large-v3-turbo-q5_0.bin";
pub const WHISPER_TURBO_Q5_0_BYTES: u64 = 574_041_195;

pub const WHISPER_TURBO_FP16_FILENAME: &str = "ggml-large-v3-turbo.bin";
pub const WHISPER_TURBO_FP16_BYTES: u64 = 1_624_555_275;

pub const CRISPER_WHISPER_TURBO_FILENAME: &str = "ggml-crisperwhisper-turbo-f16.bin";
pub const CRISPER_WHISPER_TURBO_BYTES: u64 = 1_624_655_191;

const CRISPER_SUPPORTED_LANGUAGES: &[&str] = &["en", "de"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechEngineSelector {
    Auto,
    ParakeetTdt,
    WhisperTurbo,
    WhisperTurboFp16,
    CrisperWhisper,
}

impl SpeechEngineSelector {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Auto);
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "parakeet_tdt" | "parakeet" | "parakeet-tdt-0.6b-v3-int8" => Ok(Self::ParakeetTdt),
            "whisper_turbo" | "whisper" | "whisper_turbo_q5_0" | "whisper-large-v3-turbo-q5_0" => {
                Ok(Self::WhisperTurbo)
            }
            "whisper_turbo_fp16" | "whisper-large-v3-turbo" => Ok(Self::WhisperTurboFp16),
            "crisper_whisper" | "crisper" | "crisper-whisper" => Ok(Self::CrisperWhisper),
            other => Err(format!(
                "Unsupported speech engine `{other}`. Choose `auto`, `parakeet_tdt`, `whisper_turbo`, `whisper_turbo_fp16`, or `crisper_whisper`."
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechModelId {
    ParakeetTdt,
    WhisperTurbo,
    WhisperTurboFp16,
    CrisperWhisper,
}

impl SpeechModelId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParakeetTdt => "parakeet_tdt",
            Self::WhisperTurbo => "whisper_turbo",
            Self::WhisperTurboFp16 => "whisper_turbo_fp16",
            Self::CrisperWhisper => "crisper_whisper",
        }
    }

    pub fn engine_id(self) -> &'static str {
        match self {
            Self::ParakeetTdt => PARAKEET_ENGINE_ID,
            Self::WhisperTurbo => "whisper-large-v3-turbo-q5_0",
            Self::WhisperTurboFp16 => "whisper-large-v3-turbo",
            Self::CrisperWhisper => "crisper-whisper",
        }
    }

    pub fn parse_download_target(raw: Option<&str>) -> Result<Self, String> {
        match SpeechEngineSelector::parse(raw)? {
            // Whisper Large-v3-Turbo (q5_0, 99 languages, native Metal/CPU) is the universal default
            // model pre-installed by ugli-mcp setup across macOS, Windows, and Linux.
            SpeechEngineSelector::Auto => Ok(Self::WhisperTurbo),
            SpeechEngineSelector::ParakeetTdt => Ok(Self::ParakeetTdt),
            SpeechEngineSelector::WhisperTurbo => Ok(Self::WhisperTurbo),
            SpeechEngineSelector::WhisperTurboFp16 => Ok(Self::WhisperTurboFp16),
            SpeechEngineSelector::CrisperWhisper => Ok(Self::CrisperWhisper),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechModelInfo {
    pub id: String,
    pub engine_id: String,
    pub display_name: String,
    pub license: String,
    pub commercial_use: bool,
    pub language_count: usize,
    pub total_bytes: u64,
    pub sha256: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgmlArtifactSpec {
    pub model_id: SpeechModelId,
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
    pub url: String,
    pub license: &'static str,
    pub commercial_use: bool,
    pub allow_english_only: bool,
}

impl GgmlArtifactSpec {
    pub fn whisper_turbo_q5_0() -> Self {
        Self {
            model_id: SpeechModelId::WhisperTurbo,
            filename: WHISPER_TURBO_Q5_0_FILENAME.into(),
            bytes: WHISPER_TURBO_Q5_0_BYTES,
            sha256: WHISPER_TURBO_Q5_0_SHA.into(),
            url: format!(
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/{WHISPER_CPP_UPSTREAM_REVISION}/{WHISPER_TURBO_Q5_0_FILENAME}"
            ),
            license: "MIT",
            commercial_use: true,
            allow_english_only: false,
        }
    }

    pub fn whisper_turbo_fp16() -> Self {
        Self {
            model_id: SpeechModelId::WhisperTurboFp16,
            filename: WHISPER_TURBO_FP16_FILENAME.into(),
            bytes: WHISPER_TURBO_FP16_BYTES,
            sha256: WHISPER_TURBO_FP16_SHA.into(),
            url: format!(
                "https://huggingface.co/ggerganov/whisper.cpp/resolve/{WHISPER_CPP_UPSTREAM_REVISION}/{WHISPER_TURBO_FP16_FILENAME}"
            ),
            license: "MIT",
            commercial_use: true,
            allow_english_only: false,
        }
    }

    pub fn crisper_whisper_turbo_fp16() -> Self {
        Self {
            model_id: SpeechModelId::CrisperWhisper,
            filename: CRISPER_WHISPER_TURBO_FILENAME.into(),
            bytes: CRISPER_WHISPER_TURBO_BYTES,
            sha256: CRISPER_WHISPER_TURBO_FP16_SHA.into(),
            url: format!(
                "https://huggingface.co/drbaph/CrisperWhisper2.0-GGML/resolve/{CRISPER_GGML_UPSTREAM_REVISION}/{CRISPER_WHISPER_TURBO_FILENAME}"
            ),
            license: "nyra-health-non-commercial-research",
            commercial_use: false,
            allow_english_only: true,
        }
    }

    pub fn with_base_url(mut self, base_url: &str) -> Self {
        let base = base_url.trim_end_matches('/');
        self.url = format!("{base}/{}", self.filename);
        self
    }
}

/// Resolves the shared cross-OS `SpeechModels` directory (`explicit` -> `$UGLI_SPEECH_MODELS_DIR` -> `OsPaths`).
pub fn resolve_speech_models_dir(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("UGLI_SPEECH_MODELS_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return Ok(p);
            }
        }
    }
    crate::settings::paths::OsPaths::resolve()
        .map(|p| p.speech_models_dir)
        .ok_or_else(|| "Could not resolve local SpeechModels directory.".to_owned())
}

pub fn supports_crisper_locale(locale: &str) -> bool {
    let trimmed = locale.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return true;
    }
    let primary = trimmed
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    CRISPER_SUPPORTED_LANGUAGES.contains(&primary.as_str())
}

pub fn supports_whisper_locale(locale: &str) -> bool {
    let trimmed = locale.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return true;
    }
    let primary = trimmed
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    whisper_rs::get_lang_id(&primary).is_some()
}

fn find_installed_parakeet_dir(speech_models_dir: &Path) -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("UGLI_PARAKEET_MODEL_DIR") {
        let p = PathBuf::from(custom.trim());
        if p.join("encoder-model.int8.onnx").is_file()
            && p.join("decoder_joint-model.int8.onnx").is_file()
            && p.join("vocab.txt").is_file()
        {
            return Some(p);
        }
    }
    let bundle_dir = speech_models_dir.join(PARAKEET_BUNDLE_SUBDIR);
    let spec = ParakeetBundleSpec::default_int8();
    if verify_parakeet_bundle(&bundle_dir, &spec).is_ok() {
        return Some(bundle_dir);
    }
    // Also allow developer/test synthetic ONNX bundles laid out with matching filenames in `bundle_dir`.
    if bundle_dir.join("encoder-model.int8.onnx").is_file()
        && bundle_dir.join("decoder_joint-model.int8.onnx").is_file()
        && bundle_dir.join("vocab.txt").is_file()
    {
        return Some(bundle_dir);
    }
    None
}

fn find_installed_whisper_q5_0_in_dir(speech_models_dir: &Path) -> Option<PathBuf> {
    [
        speech_models_dir.join(WHISPER_TURBO_Q5_0_FILENAME),
        speech_models_dir.join(format!("{WHISPER_TURBO_Q5_0_SHA}.bin")),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn find_installed_whisper_q5_0(speech_models_dir: &Path) -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("UGLI_WHISPER_TURBO_Q5_PATH") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(custom) = std::env::var("UGLI_SPEECH_MODEL_PATH") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() && !super::whisper::is_crisper_whisper_path(&p) {
            return Some(p);
        }
    }
    find_installed_whisper_q5_0_in_dir(speech_models_dir)
}

/// Checks whether at least one runnable offline commercial speech model is installed in
/// `speech_models_dir` (Whisper Large-v3-Turbo q5_0/fp16 natively via compiled-in Metal/CPU
/// `whisper.cpp`, or Parakeet-TDT ONNX when `libonnxruntime` is also available).
pub fn runnable_speech_model_status_at(
    speech_models_dir: &Path,
    check_env: bool,
) -> (bool, String) {
    let q5 = if check_env {
        find_installed_whisper_q5_0(speech_models_dir)
    } else {
        find_installed_whisper_q5_0_in_dir(speech_models_dir)
    };
    if let Some(p) = q5 {
        return (
            true,
            format!(
                "Ready (Whisper Large-v3-Turbo q5_0 at {})",
                crate::settings::paths::normalize_display_path(&p)
            ),
        );
    }
    if let Some(p) = find_installed_whisper_fp16(speech_models_dir) {
        return (
            true,
            format!(
                "Ready (Whisper Large-v3-Turbo fp16 at {})",
                crate::settings::paths::normalize_display_path(&p)
            ),
        );
    }
    let parakeet_dir = if check_env {
        find_installed_parakeet_dir(speech_models_dir)
    } else {
        let bundle_dir = speech_models_dir.join(PARAKEET_BUNDLE_SUBDIR);
        if bundle_dir.join("encoder-model.int8.onnx").is_file()
            && bundle_dir.join("decoder_joint-model.int8.onnx").is_file()
            && bundle_dir.join("vocab.txt").is_file()
        {
            Some(bundle_dir)
        } else {
            None
        }
    };
    if let Some(p) = parakeet_dir {
        if crate::onnx_runtime::locate_onnxruntime_dylib(&[]).is_some() {
            return (
                true,
                format!(
                    "Ready (Parakeet-TDT ONNX at {})",
                    crate::settings::paths::normalize_display_path(&p)
                ),
            );
        }
        return (
            false,
            "Parakeet ONNX weights found, but ONNX Runtime is missing — install Whisper Large-v3-Turbo (native, 99 languages).".into(),
        );
    }
    (
        false,
        "Not installed (download Whisper Large-v3-Turbo ~547 MB in Setup for offline transcription & captions)".into(),
    )
}

fn find_installed_whisper_fp16(speech_models_dir: &Path) -> Option<PathBuf> {
    [
        speech_models_dir.join(WHISPER_TURBO_FP16_FILENAME),
        speech_models_dir.join(format!("{WHISPER_TURBO_FP16_SHA}.bin")),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn find_installed_crisper(speech_models_dir: &Path) -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("UGLI_CRISPER_MODEL_PATH") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(custom) = std::env::var("UGLI_SPEECH_MODEL_PATH") {
        let p = PathBuf::from(custom.trim());
        if p.is_file() && super::whisper::is_crisper_whisper_path(&p) {
            return Some(p);
        }
    }
    [
        speech_models_dir.join(CRISPER_WHISPER_TURBO_FILENAME),
        speech_models_dir.join("ggml-crisperwhisper.bin"),
        speech_models_dir.join("ggml-CrisperWhisper.bin"),
        speech_models_dir.join(format!("{CRISPER_WHISPER_TURBO_FP16_SHA}.bin")),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Inspects the shared `SpeechModels` directory and lists all supported local speech models.
pub fn list_speech_models(speech_models_dir: &Path) -> Vec<SpeechModelInfo> {
    let parakeet_spec = ParakeetBundleSpec::default_int8();
    let parakeet_total: u64 = parakeet_spec.files.iter().map(|f| f.size_bytes).sum();
    let parakeet_sha = parakeet_spec
        .files
        .first()
        .map(|f| f.sha256.clone())
        .unwrap_or_default();
    let parakeet_path = find_installed_parakeet_dir(speech_models_dir);
    let q5_path = find_installed_whisper_q5_0(speech_models_dir);
    let fp16_path = find_installed_whisper_fp16(speech_models_dir);
    let crisper_path = find_installed_crisper(speech_models_dir);

    vec![
        SpeechModelInfo {
            id: SpeechModelId::ParakeetTdt.as_str().into(),
            engine_id: SpeechModelId::ParakeetTdt.engine_id().into(),
            display_name: "NVIDIA Parakeet-TDT-0.6B-v3 (INT8 ONNX)".into(),
            license: "CC-BY-4.0".into(),
            commercial_use: true,
            language_count: 25,
            total_bytes: parakeet_total,
            sha256: parakeet_sha,
            installed: parakeet_path.is_some(),
            local_path: parakeet_path.map(|p| crate::settings::paths::normalize_display_path(&p)),
        },
        SpeechModelInfo {
            id: SpeechModelId::WhisperTurbo.as_str().into(),
            engine_id: SpeechModelId::WhisperTurbo.engine_id().into(),
            display_name: "Whisper Large-v3-Turbo (q5_0 GGML)".into(),
            license: "MIT".into(),
            commercial_use: true,
            language_count: 99,
            total_bytes: WHISPER_TURBO_Q5_0_BYTES,
            sha256: WHISPER_TURBO_Q5_0_SHA.into(),
            installed: q5_path.is_some(),
            local_path: q5_path.map(|p| crate::settings::paths::normalize_display_path(&p)),
        },
        SpeechModelInfo {
            id: SpeechModelId::WhisperTurboFp16.as_str().into(),
            engine_id: SpeechModelId::WhisperTurboFp16.engine_id().into(),
            display_name: "Whisper Large-v3-Turbo (fp16 GGML)".into(),
            license: "MIT".into(),
            commercial_use: true,
            language_count: 99,
            total_bytes: WHISPER_TURBO_FP16_BYTES,
            sha256: WHISPER_TURBO_FP16_SHA.into(),
            installed: fp16_path.is_some(),
            local_path: fp16_path.map(|p| crate::settings::paths::normalize_display_path(&p)),
        },
        SpeechModelInfo {
            id: SpeechModelId::CrisperWhisper.as_str().into(),
            engine_id: SpeechModelId::CrisperWhisper.engine_id().into(),
            display_name: "CrisperWhisper 2.0 Turbo (Verbatim Disfluency GGML — Non-Commercial)"
                .into(),
            license: "nyra-health-non-commercial-research".into(),
            commercial_use: false,
            language_count: 2,
            total_bytes: CRISPER_WHISPER_TURBO_BYTES,
            sha256: CRISPER_WHISPER_TURBO_FP16_SHA.into(),
            installed: crisper_path.is_some(),
            local_path: crisper_path.map(|p| crate::settings::paths::normalize_display_path(&p)),
        },
    ]
}

/// Resolves the target speech engine for `selector` and `language` given installed models on disk.
pub fn resolve_speech_engine(
    selector: SpeechEngineSelector,
    language: &str,
    speech_models_dir: &Path,
) -> Result<SpeechModelId, String> {
    if !supports_whisper_locale(language) && !supports_parakeet_locale(language) {
        return Err(format!(
            "Unsupported transcription language `{language}`. Use an ISO-639-1 code such as `en`, `es`, `fr`, `de`, `ja`, `hi`, or `auto`."
        ));
    }

    let ort_ok = crate::onnx_runtime::locate_onnxruntime_dylib(&[]).is_some();
    let parakeet_installed = find_installed_parakeet_dir(speech_models_dir).is_some();
    let parakeet_runnable = parakeet_installed && ort_ok;
    let q5_installed = find_installed_whisper_q5_0(speech_models_dir).is_some();
    let fp16_installed = find_installed_whisper_fp16(speech_models_dir).is_some();

    match selector {
        SpeechEngineSelector::Auto => {
            // Prefer native Whisper Large-v3-Turbo (99 languages, Metal/CPU, zero extra setup)
            // whenever installed or as the default download target, falling back to Parakeet-TDT
            // only if the user explicitly installed Parakeet without Whisper on a supported locale.
            if q5_installed {
                Ok(SpeechModelId::WhisperTurbo)
            } else if fp16_installed {
                Ok(SpeechModelId::WhisperTurboFp16)
            } else if supports_parakeet_locale(language) && parakeet_runnable {
                Ok(SpeechModelId::ParakeetTdt)
            } else {
                Ok(SpeechModelId::WhisperTurbo)
            }
        }
        SpeechEngineSelector::ParakeetTdt => {
            if !supports_parakeet_locale(language) {
                return Err(format!(
                    "`parakeet_tdt` supports 25 European languages + English, not `{language}`. Use `engine: \"whisper_turbo\"` (or `\"auto\"`) for 99+ global languages."
                ));
            }
            Ok(SpeechModelId::ParakeetTdt)
        }
        SpeechEngineSelector::WhisperTurbo => Ok(SpeechModelId::WhisperTurbo),
        SpeechEngineSelector::WhisperTurboFp16 => Ok(SpeechModelId::WhisperTurboFp16),
        SpeechEngineSelector::CrisperWhisper => {
            if !supports_crisper_locale(language) {
                return Err(format!(
                    "`crisper_whisper` supports English (`en`) and German (`de`), not `{language}`. Use `engine: \"whisper_turbo\"` or `\"parakeet_tdt\"`."
                ));
            }
            Ok(SpeechModelId::CrisperWhisper)
        }
    }
}

/// Crash-resumable, SHA-256-verified GGML single-file downloader supporting both `https://` (`Range`
/// HTTP `206` resume) and offline `file://` transfers (Windows & POSIX paths).
///
/// When `verify_ggml_load` is `true`, validates that `OfflineSpeechModel` loads the staged `.part`
/// file cleanly before atomically renaming it into `<speech_models_dir>/<filename>`.
pub fn install_or_verify_ggml_model(
    speech_models_dir: &Path,
    spec: &GgmlArtifactSpec,
    accept_non_commercial_license: bool,
    verify_ggml_load: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, ParakeetInstallError> {
    if !spec.commercial_use && !accept_non_commercial_license {
        return Err(ParakeetInstallError::Io(format!(
            "Model `{}` uses `{}` (non-commercial research only). Pass `acceptNonCommercialLicense: true` to confirm non-commercial download, or use `parakeet_tdt` (`CC-BY-4.0`) / `whisper_turbo` (`MIT`).",
            spec.model_id.as_str(),
            spec.license
        )));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ParakeetInstallError::Cancelled);
    }
    fs::create_dir_all(speech_models_dir).map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(speech_models_dir.join(format!("{}.lock", spec.filename)))
        .map_err(|e| ParakeetInstallError::Io(format!("open {}.lock: {e}", spec.filename)))?;
    lock_file
        .lock()
        .map_err(|e| ParakeetInstallError::Io(format!("lock {}.lock: {e}", spec.filename)))?;

    let final_path = speech_models_dir.join(&spec.filename);
    if final_path.is_file()
        && fs::metadata(&final_path).is_ok_and(|m| m.len() == spec.bytes)
        && sha256_file_hex(&final_path)
            .is_ok_and(|(actual, _)| actual.eq_ignore_ascii_case(&spec.sha256))
    {
        on_progress(spec.bytes, spec.bytes);
        return Ok(final_path);
    }

    let part_path = speech_models_dir.join(format!("{}.part", spec.filename));
    let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let mut offset = if existing_len > spec.bytes {
        let _ = fs::remove_file(&part_path);
        0
    } else {
        existing_len
    };
    on_progress(offset, spec.bytes);

    if offset < spec.bytes {
        if spec.url.starts_with("file://") {
            let src_path = file_url_to_local_path(&spec.url).ok_or_else(|| {
                ParakeetInstallError::Network(format!("Invalid file:// URL: {}", spec.url))
            })?;
            let mut src = File::open(&src_path)
                .map_err(|e| ParakeetInstallError::Network(format!("{}: {e}", spec.url)))?;
            if offset > 0 {
                src.seek(SeekFrom::Start(offset))
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
            }
            let mut out = OpenOptions::new()
                .create(true)
                .append(offset > 0)
                .write(true)
                .truncate(offset == 0)
                .open(&part_path)
                .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
            let mut buf = vec![0u8; 128 * 1024];
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(ParakeetInstallError::Cancelled);
                }
                let n = src
                    .read(&mut buf)
                    .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
                if n == 0 {
                    break;
                }
                offset = offset.saturating_add(n as u64);
                if offset > spec.bytes {
                    drop(out);
                    let _ = fs::remove_file(&part_path);
                    return Err(ParakeetInstallError::VerificationFailed {
                        file_name: spec.filename.clone(),
                        expected_sha256: spec.sha256.clone(),
                        actual_sha256: format!("size_exceeded:{offset}"),
                    });
                }
                out.write_all(&buf[..n])
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                on_progress(offset, spec.bytes);
            }
            out.sync_all()
                .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
        } else {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .tcp_keepalive(Some(Duration::from_secs(30)))
                .timeout(Duration::from_secs(1800))
                .build()
                .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
            let mut req = client.get(&spec.url);
            if offset > 0 {
                req = req.header(header::RANGE, format!("bytes={offset}-"));
            }
            let mut resp = req
                .send()
                .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
            if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE {
                let _ = fs::remove_file(&part_path);
                offset = 0;
                resp = client
                    .get(&spec.url)
                    .send()
                    .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
            }
            let status = resp.status();
            let append_mode = if offset > 0 && status == StatusCode::PARTIAL_CONTENT {
                true
            } else if status == StatusCode::OK {
                offset = 0;
                false
            } else {
                return Err(ParakeetInstallError::Network(format!(
                    "HTTP {status} fetching {}",
                    spec.filename
                )));
            };
            let mut out = OpenOptions::new()
                .create(true)
                .append(append_mode)
                .write(true)
                .truncate(!append_mode)
                .open(&part_path)
                .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
            let mut buf = vec![0u8; 128 * 1024];
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(ParakeetInstallError::Cancelled);
                }
                let n = resp
                    .read(&mut buf)
                    .map_err(|e| ParakeetInstallError::Network(e.to_string()))?;
                if n == 0 {
                    break;
                }
                offset = offset.saturating_add(n as u64);
                if offset > spec.bytes {
                    drop(out);
                    let _ = fs::remove_file(&part_path);
                    return Err(ParakeetInstallError::VerificationFailed {
                        file_name: spec.filename.clone(),
                        expected_sha256: spec.sha256.clone(),
                        actual_sha256: format!("size_exceeded:{offset}"),
                    });
                }
                out.write_all(&buf[..n])
                    .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
                on_progress(offset, spec.bytes);
            }
            out.sync_all()
                .map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
        }
    }

    let final_len = fs::metadata(&part_path)
        .map_err(|e| ParakeetInstallError::Io(e.to_string()))?
        .len();
    if final_len != spec.bytes {
        let _ = fs::remove_file(&part_path);
        return Err(ParakeetInstallError::VerificationFailed {
            file_name: spec.filename.clone(),
            expected_sha256: spec.sha256.clone(),
            actual_sha256: format!("size_mismatch:{final_len}"),
        });
    }
    let (actual_sha, _) =
        sha256_file_hex(&part_path).map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
    if !actual_sha.eq_ignore_ascii_case(&spec.sha256) {
        let _ = fs::remove_file(&part_path);
        return Err(ParakeetInstallError::VerificationFailed {
            file_name: spec.filename.clone(),
            expected_sha256: spec.sha256.clone(),
            actual_sha256: actual_sha,
        });
    }

    if verify_ggml_load {
        let open_res = if spec.allow_english_only {
            OfflineSpeechModel::open_custom(part_path.to_string_lossy().into_owned())
        } else {
            OfflineSpeechModel::open(part_path.to_string_lossy().into_owned())
        };
        if open_res.is_err() {
            let _ = fs::remove_file(&part_path);
            return Err(ParakeetInstallError::VerificationFailed {
                file_name: spec.filename.clone(),
                expected_sha256: spec.sha256.clone(),
                actual_sha256: "ggml_activation_failed".into(),
            });
        }
    }

    fs::rename(&part_path, &final_path).map_err(|e| ParakeetInstallError::Io(e.to_string()))?;
    Ok(final_path)
}

/// Shared cancellation handle coordinating FFmpeg audio extraction, ONNX `Parakeet` loops,
/// and `whisper.cpp` C++ decoder callbacks.
#[derive(Default)]
pub struct SpeechJobCancelHandle {
    pub audio_cancel: Cancellation,
    pub asr_cancel: AtomicBool,
    whisper_req: Mutex<Option<Arc<OfflineSpeechRequest>>>,
    abort_handles: Mutex<Vec<AbortHandle>>,
}

impl SpeechJobCancelHandle {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.audio_cancel.cancel();
        self.asr_cancel.store(true, Ordering::Release);
        if let Ok(guard) = self.whisper_req.lock()
            && let Some(ref req) = *guard
        {
            req.cancel();
        }
        if let Ok(mut aborts) = self.abort_handles.lock() {
            for h in aborts.drain(..) {
                h.abort();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.asr_cancel.load(Ordering::Acquire) || self.audio_cancel.is_cancelled()
    }

    pub fn bind_whisper_request(&self, req: &Arc<OfflineSpeechRequest>) {
        if let Ok(mut guard) = self.whisper_req.lock() {
            *guard = Some(Arc::clone(req));
        }
        if self.is_cancelled() {
            req.cancel();
        }
    }

    pub fn clear_whisper_request(&self) {
        if let Ok(mut guard) = self.whisper_req.lock() {
            *guard = None;
        }
    }

    fn register_abort(&self, handle: AbortHandle) {
        if let Ok(mut guard) = self.abort_handles.lock() {
            if self.is_cancelled() {
                handle.abort();
            } else {
                guard.push(handle);
            }
        }
    }
}

/// Pluggable per-piece speech inference backend used by the headless transcription runner.
pub trait HeadlessSpeechBackend: Send + Sync {
    fn engine_id(&self) -> String;
    fn transcribe_piece(
        &self,
        request: TranscribeRequest,
        cancel: &SpeechJobCancelHandle,
    ) -> Result<(String, Vec<WordTiming>), TranscribeError>;
}

pub struct ParakeetHeadlessBackend {
    model: Arc<ParakeetSpeechModel>,
}

impl ParakeetHeadlessBackend {
    pub fn new(model: Arc<ParakeetSpeechModel>) -> Self {
        Self { model }
    }
}

impl HeadlessSpeechBackend for ParakeetHeadlessBackend {
    fn engine_id(&self) -> String {
        PARAKEET_ENGINE_ID.into()
    }

    fn transcribe_piece(
        &self,
        request: TranscribeRequest,
        cancel: &SpeechJobCancelHandle,
    ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
        let lang = normalize_detected_language(&request.locale);
        let words = self
            .model
            .transcribe_request(&request, Some(&cancel.asr_cancel))?;
        Ok((lang, words))
    }
}

pub struct WhisperHeadlessBackend {
    model: Arc<OfflineSpeechModel>,
    engine_id: String,
    preserve_disfluencies: bool,
}

impl WhisperHeadlessBackend {
    pub fn new(model: Arc<OfflineSpeechModel>, engine_id: impl Into<String>) -> Self {
        Self {
            model,
            engine_id: engine_id.into(),
            preserve_disfluencies: true,
        }
    }
}

impl HeadlessSpeechBackend for WhisperHeadlessBackend {
    fn engine_id(&self) -> String {
        self.engine_id.clone()
    }

    fn transcribe_piece(
        &self,
        request: TranscribeRequest,
        cancel: &SpeechJobCancelHandle,
    ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        let req = OfflineSpeechRequest::new();
        req.set_preserve_disfluencies(self.preserve_disfluencies);
        cancel.bind_whisper_request(&req);
        let result = req.run(&self.model, request);
        cancel.clear_whisper_request();
        let transcript = result?;
        Ok((transcript.language, transcript.words))
    }
}

/// Adapts any [`Transcriber`] trait object into a [`HeadlessSpeechBackend`].
pub struct TranscriberHeadlessBackend {
    transcriber: Arc<dyn Transcriber>,
}

impl TranscriberHeadlessBackend {
    pub fn new(transcriber: Arc<dyn Transcriber>) -> Self {
        Self { transcriber }
    }
}

impl HeadlessSpeechBackend for TranscriberHeadlessBackend {
    fn engine_id(&self) -> String {
        self.transcriber.engine_id()
    }

    fn transcribe_piece(
        &self,
        request: TranscribeRequest,
        cancel: &SpeechJobCancelHandle,
    ) -> Result<(String, Vec<WordTiming>), TranscribeError> {
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        let lang = normalize_detected_language(&request.locale);
        let (abort_handle, abort_reg) = AbortHandle::new_pair();
        cancel.register_abort(abort_handle);
        let words = futures_executor::block_on(Abortable::new(
            self.transcriber.transcribe(request),
            abort_reg,
        ))
        .map_err(|_| TranscribeError::Cancelled)??;
        Ok((lang, words))
    }
}

fn normalize_detected_language(locale: &str) -> String {
    let trimmed = locale.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        "en".into()
    } else {
        trimmed
            .split(['-', '_'])
            .next()
            .unwrap_or("en")
            .to_ascii_lowercase()
    }
}

/// Fast zero-load availability check mirroring `load_installed_backend` so async `start` jobs
/// fail fast when no runnable offline speech model is installed instead of reporting `running`
/// (`LITE-34`).
pub fn check_installed_backend_available(
    model_id: SpeechModelId,
    speech_models_dir: &Path,
) -> Result<(), String> {
    match model_id {
        SpeechModelId::ParakeetTdt => {
            let ort_ok = crate::onnx_runtime::locate_onnxruntime_dylib(&[]).is_some();
            let parakeet_dir = find_installed_parakeet_dir(speech_models_dir);
            if ort_ok && parakeet_dir.is_some() {
                return Ok(());
            }
            if find_installed_whisper_q5_0(speech_models_dir).is_some()
                || find_installed_whisper_fp16(speech_models_dir).is_some()
            {
                return Ok(());
            }
            if !ort_ok {
                return Err(
                    "Parakeet ONNX requires the ONNX Runtime library (`libonnxruntime`), which is not installed on this machine, and no Whisper Large-v3-Turbo model was found. Open Ugli Core Setup to download the required Offline Speech Model (Whisper Large-v3-Turbo) or call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"`."
                        .to_owned(),
                );
            }
            Err(
                "Speech model `parakeet_tdt` is not installed yet. Open Ugli Core Setup to install the Offline Speech Model or call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"`."
                    .to_owned(),
            )
        }
        SpeechModelId::WhisperTurbo => {
            if find_installed_whisper_q5_0(speech_models_dir).is_some()
                || find_installed_whisper_fp16(speech_models_dir).is_some()
            {
                Ok(())
            } else {
                Err(
                    "Speech model `whisper_turbo` is not installed yet. Open Ugli Core Setup to install the Offline Speech Model or call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"` first."
                        .to_owned(),
                )
            }
        }
        SpeechModelId::WhisperTurboFp16 => {
            if find_installed_whisper_fp16(speech_models_dir).is_some() {
                Ok(())
            } else {
                Err(
                    "Speech model `whisper_turbo_fp16` is not installed yet. Call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo_fp16\"` first."
                        .to_owned(),
                )
            }
        }
        SpeechModelId::CrisperWhisper => {
            if find_installed_crisper(speech_models_dir).is_some() {
                Ok(())
            } else {
                Err(
                    "Speech model `crisper_whisper` is not installed. Supply a local GGML path via `UGLI_CRISPER_MODEL_PATH` or call `transcribe_media` with `action: \"download_model\", engine: \"crisper_whisper\", acceptNonCommercialLicense: true`."
                        .to_owned(),
                )
            }
        }
    }
}

/// Loads the resolved on-disk speech model (`Parakeet` ONNX or `Whisper`/`CrisperWhisper` GGML).
pub fn load_installed_backend(
    model_id: SpeechModelId,
    speech_models_dir: &Path,
) -> Result<Arc<dyn HeadlessSpeechBackend>, String> {
    match model_id {
        SpeechModelId::ParakeetTdt => {
            let ort_ok = crate::onnx_runtime::locate_onnxruntime_dylib(&[]).is_some();
            let parakeet_dir = find_installed_parakeet_dir(speech_models_dir);
            if !ort_ok || parakeet_dir.is_none() {
                let whisper_fallback = find_installed_whisper_q5_0(speech_models_dir)
                    .map(|p| (p, SpeechModelId::WhisperTurbo.engine_id()))
                    .or_else(|| {
                        find_installed_whisper_fp16(speech_models_dir)
                            .map(|p| (p, SpeechModelId::WhisperTurboFp16.engine_id()))
                    });
                if let Some((whisper_path, engine_id)) = whisper_fallback {
                    let model =
                        OfflineSpeechModel::open(whisper_path.to_string_lossy().into_owned())
                            .map_err(|e| {
                                format!("Failed loading Whisper Turbo GGML fallback model: {e}")
                            })?;
                    return Ok(Arc::new(WhisperHeadlessBackend::new(model, engine_id)));
                }
                if !ort_ok {
                    return Err(
                        "Parakeet ONNX requires the ONNX Runtime library (`libonnxruntime`), which is not installed on this machine, and no Whisper Large-v3-Turbo model was found. Open Ugli Core Setup to download the required Offline Speech Model (Whisper Large-v3-Turbo) or call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"`."
                            .to_owned(),
                    );
                }
                return Err(
                    "Speech model `parakeet_tdt` is not installed yet. Open Ugli Core Setup to install the Offline Speech Model or call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"`."
                        .to_owned(),
                );
            }
            let dir = parakeet_dir.expect("checked Some above");
            let model = ParakeetSpeechModel::open_with_ort_dirs_detailed(&dir, &[])
                .map_err(|e| format!("Failed loading Parakeet ONNX speech model: {e}"))?;
            Ok(Arc::new(ParakeetHeadlessBackend::new(model)))
        }
        SpeechModelId::WhisperTurbo => {
            let path = find_installed_whisper_q5_0(speech_models_dir)
                .or_else(|| find_installed_whisper_fp16(speech_models_dir))
                .ok_or_else(|| {
                    "Speech model `whisper_turbo` is not installed yet. Call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo\"` first.".to_owned()
                })?;
            let model = OfflineSpeechModel::open(path.to_string_lossy().into_owned())
                .map_err(|e| format!("Failed loading Whisper Turbo GGML model: {e}"))?;
            Ok(Arc::new(WhisperHeadlessBackend::new(
                model,
                model_id.engine_id(),
            )))
        }
        SpeechModelId::WhisperTurboFp16 => {
            let path = find_installed_whisper_fp16(speech_models_dir).ok_or_else(|| {
                "Speech model `whisper_turbo_fp16` is not installed yet. Call `transcribe_media` with `action: \"download_model\", engine: \"whisper_turbo_fp16\"` first.".to_owned()
            })?;
            let model = OfflineSpeechModel::open(path.to_string_lossy().into_owned())
                .map_err(|e| format!("Failed loading Whisper Turbo fp16 GGML model: {e}"))?;
            Ok(Arc::new(WhisperHeadlessBackend::new(
                model,
                model_id.engine_id(),
            )))
        }
        SpeechModelId::CrisperWhisper => {
            let path = find_installed_crisper(speech_models_dir).ok_or_else(|| {
                "Speech model `crisper_whisper` is not installed. Supply a local GGML path via `UGLI_CRISPER_MODEL_PATH` or call `transcribe_media` with `action: \"download_model\", engine: \"crisper_whisper\", acceptNonCommercialLicense: true`.".to_owned()
            })?;
            let model = OfflineSpeechModel::open_custom(path.to_string_lossy().into_owned())
                .map_err(|e| format!("Failed loading CrisperWhisper GGML model: {e}"))?;
            Ok(Arc::new(WhisperHeadlessBackend::new(
                model,
                model_id.engine_id(),
            )))
        }
    }
}

/// Returns `true` when `silence_map` has peak 10 ms loudness `<= -60.0 dBFS` (silent track).
pub fn is_silent_audio_envelope(silence_map: &SilenceMap) -> bool {
    let peak_dbfs = silence_map
        .loudness_dbfs
        .iter()
        .copied()
        .filter(|db| db.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    !peak_dbfs.is_finite() || peak_dbfs <= SILENT_TRACK_DBFS_THRESHOLD
}

/// Refines word leading edges on `source_id` using the `10 ms` (`WINDOW_FLICKS`) acoustic loudness
/// and neural Silero VAD envelope:
/// - Captures up to `30 ms` (`3` windows) of early consonant onset preceding the raw ASR timestamp,
/// - Applies a `-10 ms` (`1` window) rising-edge onset cushion so crisp plosives (`p`, `t`, `k`, `b`)
///   and active-word karaoke highlights never clip the attack transient, and
/// - Clamps strictly to `[prev_word_end, word.end - min_dur]` and `[0, source_duration]` so word
///   timestamps stay strictly monotonic and overlap-free.
pub fn snap_words_to_acoustic_onsets(
    words: &[Word],
    source_id: SourceId,
    source_duration: Time,
    silence_map: &SilenceMap,
) -> Vec<Word> {
    if silence_map.loudness_dbfs.is_empty() {
        return words.to_vec();
    }
    let onset_db = (silence_map.speech_level_dbfs - 22.0).max(SILENT_TRACK_DBFS_THRESHOLD + 3.0);
    let len = silence_map.loudness_dbfs.len();
    let is_onset_win = |idx: usize| -> bool {
        let loud = silence_map
            .loudness_dbfs
            .get(idx)
            .is_some_and(|&db| db.is_finite() && db >= onset_db);
        let vad = silence_map
            .vad_speech_prob
            .get(idx)
            .is_some_and(|&p| p.is_finite() && p >= 0.35);
        loud || vad
    };

    let mut out = Vec::with_capacity(words.len());
    let mut prev_end_on_source = 0i64;
    for word in words {
        if word.source_id != source_id {
            out.push(word.clone());
            continue;
        }
        let raw_start = word.range.start().0;
        let raw_end = word.range.end().0.min(source_duration.0);
        if raw_end <= raw_start {
            out.push(word.clone());
            continue;
        }

        let start_win = ((raw_start / WINDOW_FLICKS).max(0) as usize).min(len.saturating_sub(1));
        let min_scan_win = start_win.saturating_sub(3);
        let mut onset_win = start_win;
        while onset_win > min_scan_win && is_onset_win(onset_win - 1) {
            onset_win -= 1;
        }

        let onset_flicks = (onset_win as i64 * WINDOW_FLICKS).min(raw_start);
        // Apply -10 ms rising-edge onset cushion, bounded strictly by `prev_end_on_source`.
        let cushioned_start = (onset_flicks - WINDOW_FLICKS)
            .max(prev_end_on_source)
            .max(0)
            .min(raw_start);

        let mut updated = word.clone();
        if cushioned_start < raw_end
            && let Ok(range) = TimeRange::new(Time(cushioned_start), Time(raw_end))
        {
            updated.range = range;
        }
        prev_end_on_source = updated.range.end().0;
        out.push(updated);
    }
    out
}

fn sanitize_piece_timings(piece: &Piece, raw: Vec<WordTiming>) -> Vec<WordTiming> {
    let min_start = piece.padded.start().0;
    let max_end = piece.padded.end().0;
    let min_tick = FLICKS_PER_SECOND / 1_000; // 1 ms floor
    let mut cursor = min_start;
    let mut clean = Vec::with_capacity(raw.len());
    for mut w in raw {
        let trimmed = w.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() != w.text.len() {
            w.text = trimmed.to_owned();
        }
        let s = w.start_flicks.max(cursor).min(max_end);
        if s >= max_end {
            continue;
        }
        let e = w.end_flicks.max(s + min_tick).min(max_end);
        if e <= s {
            continue;
        }
        w.start_flicks = s;
        w.end_flicks = e;
        cursor = e;
        clean.push(w);
    }
    clean
}

/// Computes a deterministic SHA-256 fingerprint of a project's ordered primary sources so
/// `BackgroundJobCommitFence` rejects stale background transcription commits if sources changed.
pub fn sources_fingerprint_hash(doc: &Document) -> String {
    let mut hasher = Sha256::new();
    hasher.update(doc.project.id.as_uuid().as_bytes());
    for src in doc.project.sources() {
        hasher.update(src.id.as_uuid().as_bytes());
        hasher.update(src.order.to_le_bytes());
        hasher.update(src.duration.0.to_le_bytes());
        hasher.update(src.file_fingerprint.size_bytes.to_le_bytes());
        hasher.update(
            src.file_fingerprint
                .modified_at
                .timestamp_nanos_opt()
                .unwrap_or(0)
                .to_le_bytes(),
        );
    }
    format!("{:x}", hasher.finalize())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedHeadlessTranscript {
    pub fence: BackgroundJobCommitFence,
    pub engine_used: String,
    pub detected_language: String,
    pub silent_sources: usize,
    pub total_sources: usize,
    pub words: Vec<Word>,
    pub checkpoints: Vec<Checkpoint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechJobProgress {
    pub job_id: Uuid,
    pub state: String,
    pub stage: String,
    pub progress_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_used: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Executes the full headless extraction -> `RCPK` peaks -> Silero VAD silence -> `-60 dBFS`
/// fast-path -> ASR -> `stitch_pieces` -> `10 ms` onset-snapped transcript pipeline without
/// mutating `doc`, returning a validated [`StagedHeadlessTranscript`] ready for atomic commit.
pub fn run_headless_pipeline<F, P>(
    sources: &[Source],
    fence: BackgroundJobCommitFence,
    language: &str,
    env: (&MediaTools, &ProjectCache),
    cancel: &SpeechJobCancelHandle,
    load_backend: F,
    mut on_progress: P,
) -> Result<StagedHeadlessTranscript, String>
where
    F: FnOnce() -> Result<Arc<dyn HeadlessSpeechBackend>, String>,
    P: FnMut(&str, f64),
{
    let (media_tools, project_cache) = env;
    if sources.is_empty() {
        return Err("Project has no imported media sources to transcribe.".into());
    }
    let mut ordered_sources = sources.to_vec();
    ordered_sources.sort_by_key(|s| s.order);

    let total_sources = ordered_sources.len();
    let mut prepared: Vec<(Source, Option<(PathBuf, SilenceMap)>)> =
        Vec::with_capacity(total_sources);
    let mut silent_sources = 0usize;

    on_progress("extracting_audio", 5.0);
    for (idx, src) in ordered_sources.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled.to_string());
        }
        if !src.has_audio {
            silent_sources += 1;
            prepared.push((src.clone(), None));
            continue;
        }
        let extracted = media_tools
            .extract_audio(
                src,
                project_cache,
                ExtractOptions::default(),
                &cancel.audio_cancel,
            )
            .map_err(|e| match e {
                crate::audio::extract::ExtractError::Cancelled => {
                    TranscribeError::Cancelled.to_string()
                }
                other => format!("Audio extraction failed: {other}"),
            })?;
        let pct_extract = 5.0 + ((idx + 1) as f64 / total_sources as f64) * 15.0;
        on_progress("analyzing_peaks_and_vad", pct_extract);

        let cache_paths = project_cache
            .source(src.id, &src.file_fingerprint)
            .map_err(|e| format!("Audio cache unavailable: {e}"))?;
        Peaks::load_or_generate(&extracted.path, &cache_paths.peaks, &cancel.audio_cancel)
            .map_err(|e| format!("Waveform RCPK generation failed: {e}"))?;

        let silence_map = silence::detect(
            &extracted.path,
            SilenceOptions::default(),
            &cancel.audio_cancel,
        )
        .map_err(|e| match e {
            silence::SilenceError::Cancelled => TranscribeError::Cancelled.to_string(),
            other => format!("Silence & VAD analysis failed: {other}"),
        })?
        .clamped_to(src.duration);
        silence_map
            .write_cached(&cache_paths.silence)
            .map_err(|e| format!("Could not cache silence map: {e}"))?;

        if is_silent_audio_envelope(&silence_map) {
            silent_sources += 1;
            prepared.push((src.clone(), None));
        } else {
            prepared.push((src.clone(), Some((extracted.path, silence_map))));
        }
        let pct_vad = 20.0 + ((idx + 1) as f64 / total_sources as f64) * 15.0;
        on_progress("analyzing_peaks_and_vad", pct_vad);
    }

    // Fast-path: if every source in the project is silent (`!has_audio` or `<= -60 dBFS`),
    // skip loading any 600 MB+ ASR model and complete immediately with 0 words!
    if silent_sources == total_sources {
        let mut checkpoints = Vec::with_capacity(total_sources);
        for (src, _) in &prepared {
            let mut pieces = plan_source(src, &[], PlannerOptions::default())
                .map_err(|e| format!("Could not plan source segments: {e}"))?;
            let mut results = Vec::with_capacity(pieces.len());
            for piece in &mut pieces {
                let _ = piece.transition(PieceStatus::Transcribing, false);
                let _ = piece.transition(PieceStatus::Done, false);
                results.push(PieceWords {
                    address: piece.address,
                    words: Vec::new(),
                });
            }
            checkpoints.push(Checkpoint {
                source_id: src.id,
                complete: true,
                ready_through_flicks: src.duration.0,
                pieces,
                results,
            });
        }
        on_progress("completed", 100.0);
        return Ok(StagedHeadlessTranscript {
            fence,
            engine_used: "silent_fast_path".into(),
            detected_language: normalize_detected_language(language),
            silent_sources,
            total_sources,
            words: Vec::new(),
            checkpoints,
        });
    }

    on_progress("transcribing", 38.0);
    let backend = load_backend()?;
    let engine_used = backend.engine_id();

    let mut all_words: Vec<Word> = Vec::new();
    let mut checkpoints: Vec<Checkpoint> = Vec::with_capacity(total_sources);
    let mut language_votes: BTreeMap<String, usize> = BTreeMap::new();

    let audible_total = (total_sources - silent_sources).max(1);
    let mut audible_done = 0usize;

    for (src, maybe_audio) in &prepared {
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled.to_string());
        }
        let Some((audio_path, silence_map)) = maybe_audio else {
            let mut pieces = plan_source(src, &[], PlannerOptions::default())
                .map_err(|e| format!("Could not plan silent source segments: {e}"))?;
            let mut results = Vec::with_capacity(pieces.len());
            for piece in &mut pieces {
                let _ = piece.transition(PieceStatus::Transcribing, false);
                let _ = piece.transition(PieceStatus::Done, false);
                results.push(PieceWords {
                    address: piece.address,
                    words: Vec::new(),
                });
            }
            checkpoints.push(Checkpoint {
                source_id: src.id,
                complete: true,
                ready_through_flicks: src.duration.0,
                pieces,
                results,
            });
            continue;
        };

        let mut pieces = plan_source(src, &silence_map.ranges, PlannerOptions::default())
            .map_err(|e| format!("Could not plan speech segments: {e}"))?;
        let piece_count = pieces.len().max(1);
        let mut piece_results: Vec<PieceWords> = Vec::with_capacity(pieces.len());

        for (p_idx, piece) in pieces.iter_mut().enumerate() {
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled.to_string());
            }
            piece
                .transition(PieceStatus::Transcribing, false)
                .map_err(|e| format!("Invalid piece transition: {e}"))?;
            let req = TranscribeRequest {
                audio_path: audio_path.to_string_lossy().into_owned(),
                start_flicks: piece.padded.start().0,
                end_flicks: piece.padded.end().0,
                locale: language.to_owned(),
            };
            let (piece_lang, raw_words) = backend
                .transcribe_piece(req, cancel)
                .map_err(|e| e.to_string())?;
            let clean_words = sanitize_piece_timings(piece, raw_words);
            if !piece_lang.trim().is_empty() && !piece_lang.eq_ignore_ascii_case("auto") {
                *language_votes
                    .entry(piece_lang.to_ascii_lowercase())
                    .or_insert(0) += clean_words.len().max(1);
            }
            piece
                .transition(PieceStatus::Done, false)
                .map_err(|e| format!("Invalid piece completion transition: {e}"))?;
            piece_results.push(PieceWords {
                address: piece.address,
                words: clean_words,
            });

            let frac = (audible_done as f64 + (p_idx + 1) as f64 / piece_count as f64)
                / audible_total as f64;
            on_progress("transcribing", 40.0 + frac * 50.0);
        }

        on_progress("stitching", 92.0);
        let stitch_refs: Vec<(&Piece, &[WordTiming])> = pieces
            .iter()
            .zip(piece_results.iter())
            .map(|(p, r)| (p, r.words.as_slice()))
            .collect();
        let stitched = stitch::stitch_pieces(&stitch_refs)
            .map_err(|e| format!("Failed stitching piece word timings: {e}"))?;
        let edge_refined = speech_edges::refine(&stitched, src.id, silence_map);
        let onset_snapped =
            snap_words_to_acoustic_onsets(&edge_refined, src.id, src.duration, silence_map);
        all_words.extend(onset_snapped);

        checkpoints.push(Checkpoint {
            source_id: src.id,
            complete: true,
            ready_through_flicks: src.duration.0,
            pieces,
            results: piece_results,
        });
        audible_done += 1;
    }

    let detected_language = language_votes
        .into_iter()
        .max_by_key(|(_, votes)| *votes)
        .map(|(lang, _)| lang)
        .unwrap_or_else(|| normalize_detected_language(language));

    on_progress("completed", 100.0);
    Ok(StagedHeadlessTranscript {
        fence,
        engine_used,
        detected_language,
        silent_sources,
        total_sources,
        words: all_words,
        checkpoints,
    })
}

/// Applies a [`StagedHeadlessTranscript`] onto a cloned working [`Document`], verifying the
/// [`BackgroundJobCommitFence`], preserving existing caption word IDs (`captions::rebind_ids`),
/// rebuilding `sentences`, enabling initial captions, and running full `working.validate()`.
///
/// When `strict_revision` is `true`, requires `current_revision == staged.fence.base_revision`;
/// when `false` (default for background ASR while non-source UI tweaks occur), enforces exact
/// `project_id` and `sources_fingerprint_hash` equivalence via [`BackgroundJobCommitFence`].
pub fn apply_staged_transcript_to_document(
    doc: &mut Document,
    current_revision: u64,
    staged: &StagedHeadlessTranscript,
    strict_revision: bool,
) -> ToolResult<Value> {
    if doc.project.id.as_uuid().to_string() != staged.fence.target_element_id {
        return Err(ToolError::stale(
            "Stale background speech job: active project changed before transcription finished.",
        ));
    }
    let current_sources_hash = sources_fingerprint_hash(doc);
    let rev_check = strict_revision.then_some(current_revision);
    staged
        .fence
        .verify_commit(rev_check, &current_sources_hash)
        .map_err(|e| match e {
            SecurityError::StaleJobRevision { .. } => ToolError::stale(e.to_string()),
            other => ToolError::from(other),
        })?;

    let mut working = doc.clone();
    let mut new_words = staged.words.clone();
    crate::captions::reconcile_words(&working.words, &mut new_words);

    let built = sentences::build(working.project.sources(), &new_words, &[])
        .map_err(|e| ToolError::internal(format!("Transcript sentence build failed: {e}")))?;
    if !crate::project::transcript_fits(&built, &working.versions) {
        return Err(ToolError::conflict(
            "Generated transcript exceeds maximum package component size.",
        ));
    }

    working.words = built.words;
    working.sentences = built.sentences;
    working.checkpoints = staged.checkpoints.clone();
    working.captions.enabled = true;
    if !staged.detected_language.trim().is_empty()
        && !staged.detected_language.eq_ignore_ascii_case("auto")
    {
        working.captions.language = staged.detected_language.clone();
    }

    let preview_raw: String = working
        .words
        .iter()
        .take(16)
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    if let Some(conv) = working.conversation.as_object_mut() {
        conv.insert(
            "lastTranscription".into(),
            json!({
                "engineUsed": staged.engine_used,
                "detectedLanguage": staged.detected_language,
                "wordCount": working.words.len(),
                "sentenceCount": working.sentences.len(),
                "silentSources": staged.silent_sources,
                "totalSources": staged.total_sources,
                "baseRevision": staged.fence.expected_project_revision,
            }),
        );
    }

    working
        .validate()
        .map_err(|e| ToolError::internal(format!("Transcript validation failed: {e}")))?;
    let word_count = working.words.len();
    let sentence_count = working.sentences.len();
    *doc = working;

    let mut payload = json!({
        "state": "completed",
        "engineUsed": staged.engine_used,
        "progressPct": 100.0,
        "wordCount": word_count,
        "sentenceCount": sentence_count,
        "detectedLanguage": staged.detected_language,
        "silentSources": staged.silent_sources,
        "totalSources": staged.total_sources,
        "captionsEnabled": true,
    });
    if !preview_raw.is_empty()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("previewText".into(), Value::String(preview_raw));
    }
    crate::tools::security::fence_untrusted_json_payload(&mut payload);
    Ok(payload)
}

// ============================================================================
// Active Background Job Registry & Atomic Disk Receipts
// ============================================================================

struct ActiveSpeechJobEntry {
    cancel: Arc<SpeechJobCancelHandle>,
    join: Option<std::thread::JoinHandle<()>>,
}

static ACTIVE_SPEECH_JOBS: LazyLock<Mutex<HashMap<Uuid, ActiveSpeechJobEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Cancels and joins any in-flight background speech worker threads prior to process teardown
/// so no detached thread initializes or invokes `ggml` / Metal during C++ `atexit` destruction.
pub fn shutdown_active_speech_jobs() {
    let entries: Vec<ActiveSpeechJobEntry> = match ACTIVE_SPEECH_JOBS.lock() {
        Ok(mut map) => map.drain().map(|(_, v)| v).collect(),
        Err(_) => return,
    };
    for entry in &entries {
        entry.cancel.cancel();
    }
    for mut entry in entries {
        if let Some(handle) = entry.join.take() {
            let _ = handle.join();
        }
    }
}

type CustomBackendHook =
    Arc<dyn Fn() -> Result<Arc<dyn HeadlessSpeechBackend>, String> + Send + Sync>;

static TEST_BACKEND_OVERRIDE: LazyLock<Mutex<Option<CustomBackendHook>>> =
    LazyLock::new(|| Mutex::new(None));

/// Installs or clears an in-process custom speech backend factory for deterministic offline tests.
pub fn set_custom_speech_backend_hook(hook: Option<CustomBackendHook>) {
    if let Ok(mut guard) = TEST_BACKEND_OVERRIDE.lock() {
        *guard = hook;
    }
}

fn atomic_write_json(dir: &Path, filename: &str, val: &Value) -> io::Result<()> {
    let tmp = dir.join(format!(".{filename}.{}.tmp", Uuid::now_v7()));
    let bytes = serde_json::to_vec(val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let mut f = File::create(&tmp)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, dir.join(filename))
}

fn speech_job_root(doc: &Document, ctx: &ToolContext<'_>) -> ToolResult<ProjectCache> {
    let fallback = crate::tools::default_cache_root();
    let cache_base = ctx
        .cache_root
        .or(fallback.as_deref())
        .ok_or_else(|| ToolError::internal("The speech job cache is unavailable."))?;
    let cache = ProjectCache::new(cache_base, doc.project.id)
        .map_err(|e| ToolError::internal(e.to_string()))?;
    cache
        .ensure()
        .map_err(|e| ToolError::internal(e.to_string()))?;
    Ok(cache)
}

fn job_abandoned(job_dir: &Path) -> bool {
    let Ok(lock) = File::open(job_dir.join("worker.lock")) else {
        return false;
    };
    lock.try_lock().is_ok()
}

/// Canonical `transcribe_media` tool specification shared by Ugli's in-app Agent and `ugli-mcp`.
pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "transcribe_media".into(),
        description: "Run or poll local cross-platform speech recognition (Parakeet-TDT-0.6B-v3 ONNX default, Whisper Large-v3-Turbo for 99+ languages, or opt-in CrisperWhisper for verbatim disfluencies), Silero VAD pause analysis, and RCPK speech waveform generation.".into(),
        read_only: false,
        destructive: false,
        input_schema: json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["start", "status", "cancel", "list_models", "download_model"]
                },
                "engine": {
                    "type": "string",
                    "enum": ["auto", "parakeet_tdt", "whisper_turbo", "whisper_turbo_fp16", "crisper_whisper"]
                },
                "language": {
                    "type": "string",
                    "description": "ISO-639-1 language code (e.g. `en`, `es`, `fr`, `de`, `ja`, `hi`) or `auto`."
                },
                "jobId": {
                    "type": "string",
                    "format": "uuid"
                },
                "wait": {
                    "type": "boolean",
                    "description": "When true on `start` or `status`, waits for transcription to finish and commit (bounded by `waitUpToMs` on `status`, default 30000ms)."
                },
                "waitUpToMs": {
                    "type": "integer",
                    "minimum": 100,
                    "maximum": 60000,
                    "description": "Max milliseconds to wait on `status` when `wait: true` (default 30000)."
                },
                "expectedRevision": {
                    "type": "integer",
                    "minimum": 0
                },
                "strictRevision": {
                    "type": "boolean",
                    "description": "When true, rejects job commit if any non-source edit bumped agentRevision while ASR was running."
                },
                "acceptNonCommercialLicense": {
                    "type": "boolean",
                    "description": "Required true only when downloading `crisper_whisper` (nyra-health-non-commercial-research)."
                }
            },
            "additionalProperties": false
        }),
    }
}

/// Executes `transcribe_media` against `doc` at `current_revision`.
pub fn execute(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let action = args["action"]
        .as_str()
        .ok_or_else(|| ToolError::invalid("Missing required `action`."))?;
    let speech_models_dir =
        resolve_speech_models_dir(ctx.speech_models_dir).map_err(ToolError::internal)?;

    match action {
        "list_models" => {
            let models = list_speech_models(&speech_models_dir);
            let language = args
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let recommended =
                resolve_speech_engine(SpeechEngineSelector::Auto, language, &speech_models_dir)
                    .ok()
                    .map(SpeechModelId::as_str);
            Ok(ToolOutcome {
                payload: json!({
                    "speechModelsDir": crate::settings::paths::normalize_display_path(&speech_models_dir),
                    "recommendedEngine": recommended,
                    "models": models,
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "download_model" => {
            let model_id =
                SpeechModelId::parse_download_target(args.get("engine").and_then(Value::as_str))
                    .map_err(ToolError::invalid)?;
            let accept_nc = args
                .get("acceptNonCommercialLicense")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Only host-controlled `$UGLI_SPEECH_MIRROR_URL` may override pinned HuggingFace URLs
            // (never an LLM-controlled tool argument, preventing SSRF / HTTPS exfiltration).
            let host_mirror = std::env::var("UGLI_SPEECH_MIRROR_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if let Some(ref u) = host_mirror
                && !u.starts_with("https://")
                && !u.starts_with("file://")
            {
                return Err(ToolError::internal(
                    "`UGLI_SPEECH_MIRROR_URL` must use `https://` or local `file://`.",
                ));
            }
            let cancel = AtomicBool::new(false);
            let local_path = match model_id {
                SpeechModelId::ParakeetTdt => {
                    let mut spec = ParakeetBundleSpec::default_int8();
                    if let Some(ref u) = host_mirror {
                        let base = u.trim_end_matches('/');
                        for f in &mut spec.files {
                            f.url = format!("{base}/{}", f.file_name);
                        }
                    }
                    let dir = speech_models_dir.join(PARAKEET_BUNDLE_SUBDIR);
                    install_or_verify_parakeet_bundle(&dir, &spec, Some(&cancel), None)
                        .map_err(|e| ToolError::internal(e.to_string()))?;
                    dir
                }
                SpeechModelId::WhisperTurbo => {
                    let mut spec = GgmlArtifactSpec::whisper_turbo_q5_0();
                    if let Some(ref u) = host_mirror {
                        spec = spec.with_base_url(u);
                    }
                    install_or_verify_ggml_model(
                        &speech_models_dir,
                        &spec,
                        true,
                        true,
                        &cancel,
                        |_, _| {},
                    )
                    .map_err(|e| ToolError::internal(e.to_string()))?
                }
                SpeechModelId::WhisperTurboFp16 => {
                    let mut spec = GgmlArtifactSpec::whisper_turbo_fp16();
                    if let Some(ref u) = host_mirror {
                        spec = spec.with_base_url(u);
                    }
                    install_or_verify_ggml_model(
                        &speech_models_dir,
                        &spec,
                        true,
                        true,
                        &cancel,
                        |_, _| {},
                    )
                    .map_err(|e| ToolError::internal(e.to_string()))?
                }
                SpeechModelId::CrisperWhisper => {
                    let mut spec = GgmlArtifactSpec::crisper_whisper_turbo_fp16();
                    if let Some(ref u) = host_mirror {
                        spec = spec.with_base_url(u);
                    }
                    install_or_verify_ggml_model(
                        &speech_models_dir,
                        &spec,
                        accept_nc,
                        true,
                        &cancel,
                        |_, _| {},
                    )
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("acceptNonCommercialLicense") {
                            ToolError::forbidden(msg)
                        } else {
                            ToolError::internal(msg)
                        }
                    })?
                }
            };
            Ok(ToolOutcome {
                payload: json!({
                    "state": "ready",
                    "modelId": model_id.as_str(),
                    "engineId": model_id.engine_id(),
                    "installed": true,
                    "localPath": crate::settings::paths::normalize_display_path(&local_path),
                }),
                mutated: false,
                undo_label: String::new(),
            })
        }
        "start" => execute_start(doc, current_revision, args, ctx, &speech_models_dir),
        "status" => execute_status(doc, current_revision, args, ctx),
        "cancel" => execute_cancel(doc, args, ctx),
        other => Err(ToolError::invalid(format!(
            "Unsupported `transcribe_media` action `{other}`."
        ))),
    }
}

fn execute_start(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
    speech_models_dir: &Path,
) -> ToolResult<ToolOutcome> {
    if let Some(expected) = args.get("expectedRevision").and_then(Value::as_u64)
        && expected != current_revision
    {
        return Err(ToolError::stale(format!(
            "Expected revision {expected}, but project is at revision {current_revision}."
        )));
    }
    if doc.project.sources().is_empty() {
        return Err(ToolError::conflict(
            "Import at least one video or audio clip before running `transcribe_media`.",
        ));
    }

    let selector = SpeechEngineSelector::parse(args.get("engine").and_then(Value::as_str))
        .map_err(ToolError::invalid)?;
    let language = args
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_owned();
    let resolved_model = resolve_speech_engine(selector, &language, speech_models_dir)
        .map_err(ToolError::invalid)?;
    let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let strict_revision = args
        .get("strictRevision")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let media_tools = crate::tools::delivery::locate_media_tools(ctx)?;
    let project_cache = speech_job_root(doc, ctx)?;
    let job_id = Uuid::now_v7();
    let fence = BackgroundJobCommitFence::new(
        job_id.to_string(),
        doc.project.id.as_uuid().to_string(),
        Some(current_revision),
        sources_fingerprint_hash(doc),
    );
    let custom_hook = TEST_BACKEND_OVERRIDE.lock().ok().and_then(|g| g.clone());

    if wait {
        let cancel = SpeechJobCancelHandle::new();
        let models_dir = speech_models_dir.to_path_buf();
        let staged = run_headless_pipeline(
            doc.project.sources(),
            fence,
            &language,
            (&media_tools, &project_cache),
            &cancel,
            move || {
                if let Some(hook) = custom_hook {
                    hook()
                } else {
                    load_installed_backend(resolved_model, &models_dir)
                }
            },
            |_, _| {},
        )
        .map_err(|msg| {
            if msg.contains("not installed") {
                ToolError::conflict(msg)
            } else {
                ToolError::internal(msg)
            }
        })?;
        let payload =
            apply_staged_transcript_to_document(doc, current_revision, &staged, strict_revision)?;
        return Ok(ToolOutcome {
            payload,
            mutated: true,
            undo_label: "Transcribed media audio".into(),
        });
    }

    // Fail fast before spawning a background worker when a project has audio tracks and no
    // runnable offline speech model is installed (`LITE-34`).
    if custom_hook.is_none()
        && doc.project.sources().iter().any(|s| s.has_audio)
        && let Err(msg) = check_installed_backend_available(resolved_model, speech_models_dir)
    {
        return Err(ToolError::conflict(msg));
    }

    // Background job lifecycle (`<project_cache>/speech-<job_id>/`)
    let job_dir = project_cache.root().join(format!("speech-{job_id}"));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&job_dir)
        .map_err(|e| ToolError::internal(format!("Could not create speech job directory: {e}")))?;

    let worker_lock = File::create_new(job_dir.join("worker.lock"))
        .and_then(|f| {
            f.lock()?;
            Ok(f)
        })
        .map_err(|e| ToolError::internal(format!("Could not lock speech job worker: {e}")))?;

    let initial_progress = json!(SpeechJobProgress {
        job_id,
        state: "running".into(),
        stage: "extracting_audio".into(),
        progress_pct: 0.0,
        engine_used: Some(resolved_model.engine_id().into()),
        message: None,
    });
    let _ = atomic_write_json(&job_dir, "progress.json", &initial_progress);

    let cancel_handle = SpeechJobCancelHandle::new();
    let entry_cancel = Arc::clone(&cancel_handle);

    let sources_snapshot = doc.project.sources().to_vec();
    let models_dir = speech_models_dir.to_path_buf();
    let pkg_path = ctx.project_path.map(Path::to_path_buf);
    let worker_job_dir = job_dir.clone();

    if let Ok(mut map) = ACTIVE_SPEECH_JOBS.lock() {
        map.insert(
            job_id,
            ActiveSpeechJobEntry {
                cancel: entry_cancel,
                join: None,
            },
        );
    }

    let busy = crate::lifecycle::busy_guard("speech_job");
    let join_handle = std::thread::spawn(move || {
        let _busy = busy;
        let _held_lock = worker_lock;
        let check_disk_cancel = |handle: &SpeechJobCancelHandle, dir: &Path| {
            if dir.join("cancel").is_file() {
                handle.cancel();
            }
        };
        check_disk_cancel(&cancel_handle, &worker_job_dir);

        let pipeline_res = run_headless_pipeline(
            &sources_snapshot,
            fence,
            &language,
            (&media_tools, &project_cache),
            &cancel_handle,
            || {
                if let Some(hook) = custom_hook {
                    hook()
                } else {
                    load_installed_backend(resolved_model, &models_dir)
                }
            },
            |stage, pct| {
                check_disk_cancel(&cancel_handle, &worker_job_dir);
                let snap = json!(SpeechJobProgress {
                    job_id,
                    state: "running".into(),
                    stage: stage.into(),
                    progress_pct: (pct * 10.0).round() / 10.0,
                    engine_used: Some(resolved_model.engine_id().into()),
                    message: None,
                });
                let _ = atomic_write_json(&worker_job_dir, "progress.json", &snap);
            },
        );

        if let Ok(mut map) = ACTIVE_SPEECH_JOBS.lock() {
            map.remove(&job_id);
        }

        match pipeline_res {
            Ok(staged) => {
                if cancel_handle.is_cancelled() || worker_job_dir.join("cancel").is_file() {
                    let _ = atomic_write_json(
                        &worker_job_dir,
                        "result.json",
                        &json!({
                            "jobId": job_id,
                            "state": "cancelled",
                            "progressPct": 0.0,
                        }),
                    );
                    return;
                }

                // When backed by a `.ugli` package on disk (`ugli-mcp`), commit immediately under
                // `agent_transaction` so the React UI & subsequent reads see the transcript right away.
                if let Some(ref pkg) = pkg_path
                    && pkg.is_dir()
                {
                    let mut commit_err: Option<ToolError> = None;
                    let tx = crate::project::agent_transaction(pkg, |live_doc| {
                        let before = live_doc.clone();
                        let rev = live_doc.captions.agent_revision;
                        match apply_staged_transcript_to_document(
                            live_doc,
                            rev,
                            &staged,
                            strict_revision,
                        ) {
                            Ok(mut payload) => {
                                crate::tools::context::record_revision_transition(
                                    &before,
                                    live_doc,
                                    rev,
                                    rev + 1,
                                    "Transcribed media audio",
                                );
                                if let Some(obj) = payload.as_object_mut() {
                                    obj.insert("jobId".into(), json!(job_id));
                                    obj.insert("revision".into(), json!(rev + 1));
                                    obj.insert("committedToPackage".into(), Value::Bool(true));
                                }
                                Ok(payload)
                            }
                            Err(e) => {
                                commit_err = Some(e);
                                Err("Background transcript commit rejected.".into())
                            }
                        }
                    });
                    match tx {
                        Ok(receipt_val) => {
                            let _ = atomic_write_json(&worker_job_dir, "result.json", &receipt_val);
                        }
                        Err(msg) => {
                            let err_payload = if let Some(te) = commit_err {
                                json!({
                                    "jobId": job_id,
                                    "state": "failed",
                                    "errorCode": te.code,
                                    "message": te.message,
                                })
                            } else {
                                json!({
                                    "jobId": job_id,
                                    "state": "failed",
                                    "errorCode": "commit_failed",
                                    "message": msg,
                                })
                            };
                            let _ = atomic_write_json(&worker_job_dir, "result.json", &err_payload);
                        }
                    }
                } else {
                    // In-memory `Document` caller: persist `staged_transcript.json` so the next
                    // `transcribe_media(action: "status", jobId)` harvests and commits it transactionally!
                    let staged_val = serde_json::to_value(&staged).unwrap_or(Value::Null);
                    let _ =
                        atomic_write_json(&worker_job_dir, "staged_transcript.json", &staged_val);
                    let _ = atomic_write_json(
                        &worker_job_dir,
                        "progress.json",
                        &json!(SpeechJobProgress {
                            job_id,
                            state: "ready_to_commit".into(),
                            stage: "completed".into(),
                            progress_pct: 100.0,
                            engine_used: Some(staged.engine_used.clone()),
                            message: None,
                        }),
                    );
                }
            }
            Err(err_msg) => {
                let is_cancelled = cancel_handle.is_cancelled()
                    || worker_job_dir.join("cancel").is_file()
                    || err_msg == TranscribeError::Cancelled.to_string();
                let payload = if is_cancelled {
                    json!({
                        "jobId": job_id,
                        "state": "cancelled",
                        "progressPct": 0.0,
                    })
                } else {
                    json!({
                        "jobId": job_id,
                        "state": "failed",
                        "message": err_msg,
                    })
                };
                let _ = atomic_write_json(&worker_job_dir, "result.json", &payload);
            }
        }
    });

    if let Ok(mut map) = ACTIVE_SPEECH_JOBS.lock()
        && let Some(entry) = map.get_mut(&job_id)
    {
        entry.join = Some(join_handle);
    }

    Ok(ToolOutcome {
        payload: json!({
            "jobId": job_id,
            "state": "running",
            "engineUsed": resolved_model.engine_id(),
            "progressPct": 0.0,
            "baseRevision": current_revision,
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_status(
    doc: &mut Document,
    current_revision: u64,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> ToolResult<ToolOutcome> {
    let job_id = Uuid::parse_str(args["jobId"].as_str().unwrap_or(""))
        .map_err(|_| ToolError::invalid("Provide a valid `jobId` UUID for `status`."))?;
    let strict_revision = args
        .get("strictRevision")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let project_cache = speech_job_root(doc, ctx)?;
    let job_dir = project_cache.root().join(format!("speech-{job_id}"));
    if !job_dir.is_dir() {
        return Err(ToolError::not_found(
            "No such speech transcription job in this project.",
        ));
    }

    let result_path = job_dir.join("result.json");
    let staged_path = job_dir.join("staged_transcript.json");

    // Honor `wait: true` on `status` with a bounded poll loop (default 30s, clamped 100ms..=60s)
    // so agents don't burn multiple turns busy-polling a running transcription job (`LITE-34`).
    let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(false);
    if wait && !result_path.is_file() && !staged_path.is_file() {
        let wait_ms = args
            .get("waitUpToMs")
            .and_then(Value::as_u64)
            .unwrap_or(30_000)
            .clamp(100, 60_000);
        let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
        while std::time::Instant::now() < deadline {
            if result_path.is_file() || staged_path.is_file() || job_abandoned(&job_dir) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if result_path.is_file() {
        let bytes = fs::read(&result_path)
            .map_err(|e| ToolError::internal(format!("Could not read speech job receipt: {e}")))?;
        let val: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ToolError::internal("Unreadable speech job receipt."))?;
        if val["state"].as_str() == Some("failed")
            && val["errorCode"].as_str() == Some("stale_revision")
        {
            return Err(ToolError::stale(
                val["message"]
                    .as_str()
                    .unwrap_or("Stale background speech job rejected."),
            ));
        }
        return Ok(ToolOutcome {
            payload: val,
            mutated: false,
            undo_label: String::new(),
        });
    }

    if staged_path.is_file() {
        let bytes = fs::read(&staged_path)
            .map_err(|e| ToolError::internal(format!("Could not read staged transcript: {e}")))?;
        let staged: StagedHeadlessTranscript = serde_json::from_slice(&bytes)
            .map_err(|_| ToolError::internal("Corrupt staged transcript receipt."))?;
        if let Some(pkg) = ctx.project_path.filter(|p| p.is_dir()) {
            let mut commit_err: Option<ToolError> = None;
            let tx = crate::project::agent_transaction(pkg, |live_doc| {
                let before = live_doc.clone();
                let rev = live_doc.captions.agent_revision;
                match apply_staged_transcript_to_document(live_doc, rev, &staged, strict_revision) {
                    Ok(mut payload) => {
                        crate::tools::context::record_revision_transition(
                            &before,
                            live_doc,
                            rev,
                            rev + 1,
                            "Transcribed media audio",
                        );
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("jobId".into(), json!(job_id));
                            obj.insert("revision".into(), json!(rev + 1));
                            obj.insert("committedToPackage".into(), Value::Bool(true));
                        }
                        Ok(payload)
                    }
                    Err(e) => {
                        commit_err = Some(e);
                        Err("Staged transcript commit rejected.".into())
                    }
                }
            });
            match tx {
                Ok(payload) => {
                    let _ = atomic_write_json(&job_dir, "result.json", &payload);
                    let _ = fs::remove_file(&staged_path);
                    if let Ok(latest) = crate::project::read_committed(pkg) {
                        *doc = latest;
                    }
                    return Ok(ToolOutcome {
                        payload,
                        mutated: false,
                        undo_label: String::new(),
                    });
                }
                Err(msg) => {
                    if let Some(err) = commit_err {
                        return Err(err);
                    }
                    return Err(ToolError::conflict(msg));
                }
            }
        }
        let mut payload =
            apply_staged_transcript_to_document(doc, current_revision, &staged, strict_revision)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("jobId".into(), json!(job_id));
            obj.insert("revision".into(), json!(current_revision + 1));
        }
        let _ = atomic_write_json(&job_dir, "result.json", &payload);
        let _ = fs::remove_file(&staged_path);
        return Ok(ToolOutcome {
            payload,
            mutated: true,
            undo_label: "Transcribed media audio".into(),
        });
    }

    if job_abandoned(&job_dir) {
        if result_path.is_file()
            && let Ok(bytes) = fs::read(&result_path)
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
        {
            return Ok(ToolOutcome {
                payload: val,
                mutated: false,
                undo_label: String::new(),
            });
        }
        if staged_path.is_file() {
            // Worker exited right after writing `staged_transcript.json`; recurse once to harvest.
            return execute_status(doc, current_revision, args, ctx);
        }
        return Ok(ToolOutcome {
            payload: json!({
                "jobId": job_id,
                "state": "failed",
                "message": "The local speech worker stopped before completing transcription.",
            }),
            mutated: false,
            undo_label: String::new(),
        });
    }

    let progress = fs::read(job_dir.join("progress.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<SpeechJobProgress>(&b).ok());
    let state = if job_dir.join("cancel").is_file() {
        "cancelling"
    } else {
        "running"
    };
    Ok(ToolOutcome {
        payload: json!({
            "jobId": job_id,
            "state": state,
            "stage": progress.as_ref().map(|p| p.stage.as_str()).unwrap_or("running"),
            "progressPct": progress.as_ref().map(|p| p.progress_pct).unwrap_or(0.0),
            "engineUsed": progress.and_then(|p| p.engine_used),
        }),
        mutated: false,
        undo_label: String::new(),
    })
}

fn execute_cancel(doc: &Document, args: &Value, ctx: &ToolContext<'_>) -> ToolResult<ToolOutcome> {
    let job_id = Uuid::parse_str(args["jobId"].as_str().unwrap_or(""))
        .map_err(|_| ToolError::invalid("Provide a valid `jobId` UUID for `cancel`."))?;
    let project_cache = speech_job_root(doc, ctx)?;
    let job_dir = project_cache.root().join(format!("speech-{job_id}"));
    if !job_dir.is_dir() {
        return Err(ToolError::not_found(
            "No such speech transcription job in this project.",
        ));
    }
    let result_path = job_dir.join("result.json");
    if result_path.is_file()
        && let Ok(bytes) = fs::read(&result_path)
        && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
    {
        return Ok(ToolOutcome {
            payload: val,
            mutated: false,
            undo_label: String::new(),
        });
    }
    let _ = fs::write(job_dir.join("cancel"), b"");
    if let Ok(map) = ACTIVE_SPEECH_JOBS.lock()
        && let Some(entry) = map.get(&job_id)
    {
        entry.cancel.cancel();
    }
    Ok(ToolOutcome {
        payload: json!({
            "jobId": job_id,
            "state": "cancelling",
        }),
        mutated: false,
        undo_label: String::new(),
    })
}
