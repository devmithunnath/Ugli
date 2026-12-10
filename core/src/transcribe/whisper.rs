//! One resident multilingual model per installation. A request owns its own
//! cancellation flag; already-open projects can share the decoder.
use super::{TranscribeError, TranscribeRequest, Transcriber, WordTiming};
use crate::{audio::wav::PcmReader, time::FLICKS_PER_SECOND};
use futures_channel::oneshot;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use unicode_segmentation::UnicodeSegmentation;
use whisper_rs::{
    DtwMode, DtwModelPreset, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
};

const RATE: i64 = 16_000;
const PER_SAMPLE: i64 = FLICKS_PER_SECOND / RATE;
const TICK: i64 = FLICKS_PER_SECOND / 100;

/// Pinned SHA-256 of Ugli's default `ggml-large-v3-turbo.bin` (`fp16`) model.
pub const WHISPER_TURBO_FP16_SHA: &str =
    "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69";
/// Pinned SHA-256 of Ugli's compact `ggml-large-v3-turbo-q5_0.bin` model.
pub const WHISPER_TURBO_Q5_0_SHA: &str =
    "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2";
/// Pinned SHA-256 of `CrisperWhisper 2.0 Turbo GGML` (`ggml-crisperwhisper-turbo-f16.bin`).
pub const CRISPER_WHISPER_TURBO_FP16_SHA: &str =
    "49e5c68e82b4fa624264685bb64f984502f8a8fef464ac1427b45659b8b07a31";

const DEFAULT_TURBO_SHA: &str = WHISPER_TURBO_FP16_SHA;

/// Selects the optimal `whisper.cpp` DTW cross-attention head preset for a GGML model path.
pub(crate) fn dtw_mode_for_model_path(path: &Path) -> DtwMode<'static> {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let preset = if lower.contains(DEFAULT_TURBO_SHA)
        || lower.contains(WHISPER_TURBO_Q5_0_SHA)
        || lower.contains(CRISPER_WHISPER_TURBO_FP16_SHA)
        || lower.contains("turbo")
    {
        DtwModelPreset::LargeV3Turbo
    } else if lower.contains("crisper") || lower.contains("large-v3") || lower.contains("large_v3")
    {
        DtwModelPreset::LargeV3
    } else if lower.contains("large-v2") || lower.contains("large_v2") {
        DtwModelPreset::LargeV2
    } else if lower.contains("large-v1") || lower.contains("large_v1") {
        DtwModelPreset::LargeV1
    } else if lower.contains("medium.en") {
        DtwModelPreset::MediumEn
    } else if lower.contains("medium") {
        DtwModelPreset::Medium
    } else if lower.contains("small.en") {
        DtwModelPreset::SmallEn
    } else if lower.contains("small") {
        DtwModelPreset::Small
    } else if lower.contains("base.en") {
        DtwModelPreset::BaseEn
    } else if lower.contains("base") {
        DtwModelPreset::Base
    } else if lower.contains("tiny.en") {
        DtwModelPreset::TinyEn
    } else if lower.contains("tiny") {
        DtwModelPreset::Tiny
    } else {
        // Fallback for renamed/hashed turbo or custom GGML files: top 4 attention heads.
        return DtwMode::TopMost { n_top: 4 };
    };
    DtwMode::ModelPreset {
        model_preset: preset,
    }
}

/// Returns true if a model file looks like a CrisperWhisper verbatim disfluency GGML model.
pub fn is_crisper_whisper_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains("crisper"))
}

/// Initial decoder prompt used in verbatim English transcription mode so Whisper
/// retains fillers (`um`, `uh`, `er`, `ah`), hesitations, stutters, and false starts
/// as timestamped anchors for filler/retake removal.
pub const VERBATIM_DISFLUENCY_PROMPT: &str =
    "Um, uh, er, ah, hmm, like, you know—so, I mean, uh, let's keep every filler and false start.";

/// Returns the verbatim disfluency prompt when enabled and safe for the target locale.
/// Avoids injecting an English prompt when language detection is `auto` or another locale
/// so multilingual auto-detection is not biased toward English.
pub(crate) fn verbatim_prompt_for_locale(
    hint: &str,
    preserve_disfluencies: bool,
) -> Option<&'static str> {
    if preserve_disfluencies && hint == "en" {
        Some(VERBATIM_DISFLUENCY_PROMPT)
    } else {
        None
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct OfflineTranscript {
    pub language: String,
    pub words: Vec<WordTiming>,
}

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct OfflineSpeechModel {
    decoder: DecoderSlot,
}

struct Decoder {
    context: WhisperContext,
    is_crisper: bool,
}

type DecoderSlot = Arc<Mutex<Option<Decoder>>>;

struct ResidentDecoders {
    slots: Vec<DecoderSlot>,
}

static RESIDENT: Mutex<ResidentDecoders> = Mutex::new(ResidentDecoders { slots: Vec::new() });
static EXITING: AtomicBool = AtomicBool::new(false);

/// Releases any resident GGML speech decoders prior to process teardown.
pub fn release_all_resident_decoders() {
    EXITING.store(true, Ordering::Release);
    let mut resident = RESIDENT.lock().unwrap_or_else(|err| err.into_inner());
    for slot in resident.slots.drain(..) {
        slot.lock().unwrap_or_else(|err| err.into_inner()).take();
    }
}

impl Drop for OfflineSpeechModel {
    fn drop(&mut self) {
        let mut resident = RESIDENT.lock().unwrap_or_else(|err| err.into_inner());
        self.decoder
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        resident
            .slots
            .retain(|slot| !Arc::ptr_eq(slot, &self.decoder));
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl OfflineSpeechModel {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn open(path: String) -> Result<Arc<Self>, TranscribeError> {
        Self::open_internal(path, false)
    }

    /// Opens a custom or verbatim-disfluency GGML model (such as CrisperWhisper GGML)
    /// with DTW word-level timestamp alignment enabled, allowing English-only models.
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn open_custom(path: String) -> Result<Arc<Self>, TranscribeError> {
        Self::open_internal(path, true)
    }
}

impl OfflineSpeechModel {
    /// Returns `true` when this loaded GGML model is a `CrisperWhisper` verbatim disfluency model.
    pub fn is_crisper(&self) -> bool {
        self.decoder
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|d| d.is_crisper))
            .unwrap_or(false)
    }

    fn open_internal(path: String, allow_english_only: bool) -> Result<Arc<Self>, TranscribeError> {
        whisper_rs::install_logging_hooks();
        let model_path = Path::new(&path);
        let is_crisper = is_crisper_whisper_path(model_path);
        let ctx_params = WhisperContextParameters {
            flash_attn: false,
            dtw_parameters: whisper_rs::DtwParameters {
                mode: dtw_mode_for_model_path(model_path),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut resident = RESIDENT.lock().map_err(|_| TranscribeError::Other)?;
        if EXITING.load(Ordering::Acquire) {
            return Err(TranscribeError::Cancelled);
        }
        let context = WhisperContext::new_with_params(model_path, ctx_params)
            .map_err(|_| TranscribeError::ModelMissing)?;
        if !context.is_multilingual() && !allow_english_only && !is_crisper {
            return Err(TranscribeError::UnsupportedLocale);
        }
        let decoder = Arc::new(Mutex::new(Some(Decoder {
            context,
            is_crisper,
        })));
        resident.slots.push(Arc::clone(&decoder));
        Ok(Arc::new(Self { decoder }))
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct OfflineSpeechRequest {
    cancelled: AtomicBool,
    preserve_disfluencies: AtomicBool,
}

impl Default for OfflineSpeechRequest {
    fn default() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            preserve_disfluencies: AtomicBool::new(true),
        }
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl OfflineSpeechRequest {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn set_preserve_disfluencies(&self, preserve: bool) {
        self.preserve_disfluencies
            .store(preserve, Ordering::Release);
    }
    pub fn preserve_disfluencies(&self) -> bool {
        self.preserve_disfluencies.load(Ordering::Acquire)
    }

    pub fn run(
        &self,
        model: &OfflineSpeechModel,
        request: TranscribeRequest,
    ) -> Result<OfflineTranscript, TranscribeError> {
        self.check()?;
        let lease = model.decoder.lock().map_err(|_| TranscribeError::Other)?;
        let decoder = lease.as_ref().ok_or(TranscribeError::Cancelled)?;
        self.check()?;
        let hint = request
            .locale
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let automatic = hint == "auto" || hint.is_empty();
        if !automatic && whisper_rs::get_lang_id(&hint).is_none() {
            return Err(TranscribeError::UnsupportedLocale);
        }
        let samples = self.samples(&request)?;
        let mut words = Vec::new();
        let mut languages = std::collections::BTreeMap::new();
        for range in speech_windows(&samples) {
            self.check()?;
            let pcm = &samples[range.clone()];
            if pcm.iter().all(|s| *s == 0.0) {
                continue;
            }
            let start = request.start_flicks + range.start as i64 * PER_SAMPLE;
            let end =
                (request.start_flicks + range.end as i64 * PER_SAMPLE).min(request.end_flicks);
            let result = self.decode_window(decoder, pcm, &hint, start, end)?;
            *languages.entry(result.language).or_insert(0usize) += result.words.len();
            words.extend(result.words);
        }
        let language = languages
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(language, _)| language)
            .unwrap_or(hint);
        Ok(OfflineTranscript { language, words })
    }
}

impl OfflineSpeechRequest {
    fn decode_window(
        &self,
        model: &Decoder,
        samples: &[f32],
        hint: &str,
        start_flicks: i64,
        end_flicks: i64,
    ) -> Result<OfflineTranscript, TranscribeError> {
        let automatic = hint == "auto" || hint.is_empty();
        let mut state = model
            .context
            .create_state()
            .map_err(|_| TranscribeError::Other)?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_translate(false);
        params.set_language((!automatic).then_some(hint));
        params.set_token_timestamps(true);
        params.set_no_context(true);
        if !model.is_crisper
            && let Some(prompt) = verbatim_prompt_for_locale(hint, self.preserve_disfluencies())
        {
            params.set_initial_prompt(prompt);
        }
        params.set_n_threads(4);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        self.bind_cancellation(&mut params);
        let result = state.full(params, samples);
        self.check()?;
        result.map_err(|_| TranscribeError::Other)?;
        let language = whisper_rs::get_lang_str(state.full_lang_id_from_state())
            .unwrap_or(hint)
            .to_owned();
        let mut words = Vec::new();
        for segment in state.as_iter() {
            let seg_start = segment.start_timestamp() * TICK;
            let seg_end = segment.end_timestamp() * TICK;
            let mut bytes = Vec::new();
            let mut anchors = vec![(0, seg_start)];
            for i in 0..segment.n_tokens() {
                let token = segment.get_token(i).ok_or(TranscribeError::InvalidResult)?;
                if token.token_id() >= model.context.token_eot() {
                    continue;
                }
                let data = token.token_data();
                let raw = token
                    .to_bytes()
                    .map_err(|_| TranscribeError::InvalidResult)?;
                if raw.is_empty() {
                    continue;
                }
                // Prefer DTW cross-attention timestamp when valid and inside segment bounds;
                // fall back cleanly to Whisper's standard token start/end timestamps.
                let dtw_tick = (data.t_dtw >= 0)
                    .then_some(data.t_dtw * TICK)
                    .filter(|&t| t >= seg_start && (seg_end <= seg_start || t <= seg_end));
                let start_anchor = dtw_tick
                    .or_else(|| (data.t0 >= 0 && data.t1 > data.t0).then_some(data.t0 * TICK));
                if let Some(t0) = start_anchor {
                    anchor(&mut anchors, bytes.len(), t0);
                }
                bytes.extend_from_slice(raw);
                if data.t1 > data.t0 && data.t1 > 0 {
                    let end_t = dtw_tick.map_or(data.t1 * TICK, |d| (data.t1 * TICK).max(d));
                    anchor(&mut anchors, bytes.len(), end_t);
                }
            }
            anchor(&mut anchors, bytes.len(), seg_end);
            let text = std::str::from_utf8(&bytes).map_err(|_| TranscribeError::InvalidResult)?;
            for (start, end) in lexical_ranges(text) {
                let source_start =
                    (start_flicks + at_byte(&anchors, start)).clamp(start_flicks, end_flicks);
                let source_end = (start_flicks + at_byte(&anchors, end)).min(end_flicks);
                // Whisper pads the final frame to its 10 ms timestamp grid.
                // A token starting in that padding has no audio inside this range.
                if source_start >= end_flicks {
                    continue;
                }
                let word_start = words.last().map_or(source_start, |w: &WordTiming| {
                    w.end_flicks.max(source_start)
                });
                // Guard against DTW/token boundary ties: ensure every emitted word has
                // strictly positive duration rather than aborting the entire segment.
                let min_word_end = (word_start + TICK).min(end_flicks);
                let word_end = source_end.max(min_word_end);
                if word_end <= word_start {
                    continue;
                }
                words.push(WordTiming {
                    speaker: None,
                    confidence_permille: None,
                    text: text[start..end].into(),
                    start_flicks: word_start,
                    end_flicks: word_end,
                });
            }
        }
        Ok(OfflineTranscript { language, words })
    }
}

impl OfflineSpeechRequest {
    fn check(&self) -> Result<(), TranscribeError> {
        if self.cancelled.load(Ordering::Acquire) || EXITING.load(Ordering::Acquire) {
            Err(TranscribeError::Cancelled)
        } else {
            Ok(())
        }
    }
    fn samples(&self, req: &TranscribeRequest) -> Result<Vec<f32>, TranscribeError> {
        let mut pcm = PcmReader::open(Path::new(&req.audio_path))
            .map_err(|_| TranscribeError::AudioUnreadable)?;
        if pcm.info.sample_rate != RATE as u32 {
            return Err(TranscribeError::AudioUnreadable);
        }
        if req.start_flicks < 0
            || req.end_flicks <= req.start_flicks
            || req.start_flicks >= pcm.info.duration().0
        {
            return Err(TranscribeError::InvalidRange);
        }
        let first = req.start_flicks / PER_SAMPLE;
        let last = req
            .end_flicks
            .min(pcm.info.duration().0)
            .div_euclid(PER_SAMPLE);
        pcm.seek_sample(first as u64)
            .map_err(|_| TranscribeError::AudioUnreadable)?;
        let mut remain = (last - first) as usize;
        let mut out = Vec::with_capacity(remain.min(480_000));
        let mut block = [0i16; 8192];
        while remain > 0 {
            self.check()?;
            let cap = remain.min(block.len());
            let n = pcm
                .read_samples(&mut block[..cap])
                .map_err(|_| TranscribeError::AudioUnreadable)?;
            if n == 0 {
                return Err(TranscribeError::AudioUnreadable);
            }
            out.extend(block[..n].iter().map(|s| f32::from(*s) / 32768.0));
            remain -= n;
        }
        if out.len() < RATE as usize {
            out.resize(RATE as usize, 0.0);
        }
        Ok(out)
    }

    #[allow(unsafe_code)]
    fn bind_cancellation(&self, params: &mut FullParams<'_, '_>) {
        use std::ffi::c_void;
        unsafe extern "C" fn stopped(flag: *mut c_void) -> bool {
            // SAFETY: run borrows self until the synchronous full() call returns.
            let cancelled = unsafe { (&*flag.cast::<AtomicBool>()).load(Ordering::Acquire) };
            cancelled || EXITING.load(Ordering::Acquire)
        }
        // The callback reads only cancellation flags. Whisper joins its workers before
        // returning, so neither a Rust closure nor an owned raw allocation escapes.
        unsafe {
            params.set_abort_callback_user_data(
                std::ptr::from_ref(&self.cancelled).cast_mut().cast(),
            );
            params.set_abort_callback(Some(stopped));
        }
    }
}

/// Pre-ASR speech gating: runs neural Silero VAD (GGML) so Whisper only
/// transcribes active speech ranges (faster ASR, zero timestamp stretching over
/// dead air). Falls back cleanly to sustained quiet-gap splitting for synthetic
/// non-speech fixtures or targets without the VAD runtime.
fn speech_windows(samples: &[f32]) -> Vec<std::ops::Range<usize>> {
    if let Some(vad_windows) = crate::audio::vad::speech_windows_for_asr(samples) {
        return vad_windows;
    }
    fallback_quiet_gap_windows(samples)
}

fn fallback_quiet_gap_windows(samples: &[f32]) -> Vec<std::ops::Range<usize>> {
    let mut windows = Vec::new();
    let mut start = 0;
    if samples.len() > 25 * RATE as usize {
        let frame = RATE as usize / 100;
        let mut quiet_frames = 0;
        for (index, chunk) in samples.chunks(frame).enumerate() {
            if chunk.iter().all(|sample| sample.abs() < 0.002) {
                quiet_frames += 1;
            } else {
                if quiet_frames >= 55 {
                    let midpoint = (index - quiet_frames / 2) * frame;
                    if midpoint - start >= 3 * RATE as usize {
                        windows.push(start..midpoint);
                        start = midpoint;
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

fn anchor(points: &mut Vec<(usize, i64)>, offset: usize, t: i64) {
    let &(last, when) = points.last().expect("segment start");
    if offset > last && t > when {
        points.push((offset, t));
    }
}
fn at_byte(points: &[(usize, i64)], offset: usize) -> i64 {
    let right = points.partition_point(|(b, _)| *b < offset);
    let (lo, t0) = points[right.saturating_sub(1)];
    match points.get(right) {
        Some(&(hi, t1)) if hi > lo => t0 + (t1 - t0) * (offset - lo) as i64 / (hi - lo) as i64,
        Some(&(_, t)) => t,
        None => t0,
    }
}

/// Keep punctuation attached and combine UTF-8 bytes before splitting words.
/// Unicode word boundaries also cover scripts without whitespace separators.
fn lexical_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut prefix = None;
    for (start, part) in text.split_word_bound_indices() {
        let end = start + part.len();
        if part.chars().all(char::is_whitespace) {
            prefix = None;
            continue;
        }
        if part.chars().any(char::is_alphanumeric) {
            words.push((prefix.take().unwrap_or(start), end));
        } else if let Some(last) = words.last_mut().filter(|r| r.1 == start) {
            last.1 = end;
        } else {
            prefix.get_or_insert(start);
        }
    }
    words
}

/// Cross-platform [`Transcriber`] adapter around [`OfflineSpeechModel`] (`Whisper Large-v3-Turbo`
/// and `CrisperWhisper` GGML) running inference on a dedicated cancellable worker thread.
pub struct WhisperTranscriber {
    model: Arc<OfflineSpeechModel>,
    preserve_disfluencies: bool,
    engine_label: String,
}

impl WhisperTranscriber {
    pub fn new(model: Arc<OfflineSpeechModel>) -> Self {
        let engine_label = if model.is_crisper() {
            "crisper-whisper".to_owned()
        } else {
            "whisper-large-v3-turbo".to_owned()
        };
        Self {
            model,
            preserve_disfluencies: true,
            engine_label,
        }
    }

    pub fn with_engine_id(mut self, engine_id: impl Into<String>) -> Self {
        self.engine_label = engine_id.into();
        self
    }

    pub fn with_preserve_disfluencies(mut self, preserve: bool) -> Self {
        self.preserve_disfluencies = preserve;
        self
    }

    pub fn model(&self) -> &Arc<OfflineSpeechModel> {
        &self.model
    }

    /// Synchronous cancellable decode returning both detected `language` and word timings.
    /// Propagates `cancel_flag` live into `OfflineSpeechRequest::cancel()` (`whisper.cpp` C abort
    /// callback) so mid-decode cancellation from another thread stops inference promptly.
    pub fn transcribe_blocking(
        &self,
        request: TranscribeRequest,
        cancel_flag: &AtomicBool,
    ) -> Result<OfflineTranscript, TranscribeError> {
        let req = OfflineSpeechRequest::new();
        req.set_preserve_disfluencies(self.preserve_disfluencies);
        self.transcribe_with_request(request, &req, Some(cancel_flag))
    }

    pub fn transcribe_with_request(
        &self,
        request: TranscribeRequest,
        req: &OfflineSpeechRequest,
        external_cancel: Option<&AtomicBool>,
    ) -> Result<OfflineTranscript, TranscribeError> {
        let Some(ext) = external_cancel else {
            return req.run(&self.model, request);
        };
        if ext.load(Ordering::Acquire) {
            req.cancel();
            return Err(TranscribeError::Cancelled);
        }
        let finished = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                while !finished.load(Ordering::Acquire) {
                    if ext.load(Ordering::Acquire) {
                        req.cancel();
                        break;
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(5));
                }
            });
            let res = req.run(&self.model, request);
            finished.store(true, Ordering::Release);
            watcher.thread().unpark();
            res
        })
    }
}

struct CancelWhisperOnDrop(Arc<OfflineSpeechRequest>);

impl Drop for CancelWhisperOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[async_trait::async_trait]
impl Transcriber for WhisperTranscriber {
    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        let model = Arc::clone(&self.model);
        let req = OfflineSpeechRequest::new();
        req.set_preserve_disfluencies(self.preserve_disfluencies);
        let worker_req = Arc::clone(&req);
        let guard = CancelWhisperOnDrop(req);
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let res = worker_req.run(&model, request).map(|t| t.words);
            let _ = tx.send(res);
        });
        let result = rx.await.map_err(|_| TranscribeError::Cancelled)?;
        drop(guard);
        result
    }

    fn engine_id(&self) -> String {
        self.engine_label.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_take_windows_cover_every_sample_and_split_inside_a_real_pause() {
        let rate = RATE as usize;
        let mut pcm = vec![0.12; 32 * rate];
        assert_eq!(speech_windows(&pcm).len(), 1);
        pcm[12 * rate..13 * rate].fill(0.0);
        let windows = speech_windows(&pcm);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].start, 0);
        assert_eq!(windows[0].end, windows[1].start);
        assert_eq!(windows[1].end, pcm.len());
        assert!((12 * rate..13 * rate).contains(&windows[1].start));
    }
    #[test]
    fn scripts_and_byte_interpolation() {
        for s in [
            "अब GitHub पर pull request खोलें।",
            "Abre el pull request en GitHub.",
            "افتح GitHub.",
            "GitHubで開く。",
        ] {
            let words: Vec<_> = lexical_ranges(s)
                .into_iter()
                .map(|(a, b)| &s[a..b])
                .collect();
            assert_eq!(words.concat(), s.replace(' ', ""));
            assert!(words.iter().any(|w| w.starts_with("GitHub")));
        }
        assert_eq!(at_byte(&[(0, 12), (2, 24), (7, 44)], 4), 32);
    }
    #[test]
    fn verbatim_disfluency_prompt_is_locale_safe_and_toggleable() {
        let req = OfflineSpeechRequest::new();
        assert!(req.preserve_disfluencies());
        req.set_preserve_disfluencies(false);
        assert!(!req.preserve_disfluencies());
        assert_eq!(
            verbatim_prompt_for_locale("en", true),
            Some(VERBATIM_DISFLUENCY_PROMPT)
        );
        assert_eq!(verbatim_prompt_for_locale("en", false), None);
        assert_eq!(verbatim_prompt_for_locale("auto", true), None);
        assert_eq!(verbatim_prompt_for_locale("es", true), None);
    }
    #[test]
    fn dtw_preset_selects_large_v3_turbo_and_crisper_whisper() {
        assert!(matches!(
            dtw_mode_for_model_path(Path::new(
                "/models/1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69.bin"
            )),
            DtwMode::ModelPreset {
                model_preset: DtwModelPreset::LargeV3Turbo
            }
        ));
        assert!(matches!(
            dtw_mode_for_model_path(Path::new("/models/ggml-CrisperWhisper.bin")),
            DtwMode::ModelPreset {
                model_preset: DtwModelPreset::LargeV3
            }
        ));
        assert!(is_crisper_whisper_path(Path::new(
            "/models/ggml-CrisperWhisper.bin"
        )));
        assert!(!is_crisper_whisper_path(Path::new(
            "/models/ggml-large-v3-turbo.bin"
        )));
    }
    #[test]
    #[ignore = "requires UGLI_TEST_WHISPER_MODEL on a Mac with Metal"]
    fn process_exit_with_resident_model() {
        const CHILD: &str = "UGLI_TEST_RESIDENT_MODEL_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let model = OfflineSpeechModel::open(std::env::var("UGLI_TEST_WHISPER_MODEL").unwrap())
                .unwrap();
            // A native host can exit while Swift still holds this UniFFI object.
            std::mem::forget(model);
            std::process::exit(0);
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["process_exit_with_resident_model", "--ignored"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "resident model shutdown failed: {status}");
    }
    #[test]
    #[ignore = "set UGLI_TEST_WHISPER_MODEL and UGLI_TEST_WHISPER_PCM to run real inference"]
    fn transcribes_a_real_recording() {
        let path = std::env::var("UGLI_TEST_WHISPER_MODEL").unwrap();
        let audio_path = std::env::var("UGLI_TEST_WHISPER_PCM").unwrap();
        let locale = std::env::var("UGLI_TEST_WHISPER_LANGUAGE").unwrap_or_else(|_| "auto".into());
        let end_flicks = PcmReader::open(Path::new(&audio_path))
            .unwrap()
            .info
            .duration()
            .0;
        let model = OfflineSpeechModel::open(path).unwrap();
        let result = OfflineSpeechRequest::new()
            .run(
                &model,
                TranscribeRequest {
                    audio_path,
                    locale,
                    start_flicks: 0,
                    end_flicks,
                },
            )
            .unwrap();
        assert!(!result.words.is_empty());
        assert!(
            result
                .words
                .windows(2)
                .all(|w| w[0].end_flicks <= w[1].start_flicks)
        );
        assert!(result.words.last().unwrap().end_flicks <= end_flicks);
        if let Ok(path) = std::env::var("UGLI_TEST_TRANSCRIPT_OUTPUT") {
            std::fs::write(
                path,
                serde_json::to_vec(&(result.language, result.words)).unwrap(),
            )
            .unwrap();
        }
    }
}
