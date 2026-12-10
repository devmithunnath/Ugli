//! Multi-track audio mix settings for mic + system audio capture & export (ZOOM-05).
use super::ModelError;
use serde::{Deserialize, Serialize};

pub const MIN_TRACK_GAIN_DB: f64 = -60.0;
pub const MAX_TRACK_GAIN_DB: f64 = 18.0;
pub const MIN_DUCKING_DB: f64 = -30.0;
pub const MAX_DUCKING_DB: f64 = 0.0;
pub const MAX_AUDIO_CLIPS: usize = 128;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioMixSettings {
    /// Gain applied to the creator's microphone track in dB (`-60.0..=18.0`).
    #[serde(default)]
    pub mic_gain_db: f64,
    /// Mute microphone track during preview and export.
    #[serde(default)]
    pub mic_muted: bool,
    /// Gain applied to captured desktop/system audio in dB (`-60.0..=18.0`).
    #[serde(default = "default_system_gain_db")]
    pub system_gain_db: f64,
    /// Mute system audio track during preview and export.
    #[serde(default)]
    pub system_muted: bool,
    /// Automatic attenuation of system audio while speech is active (`-30.0..=0.0` dB).
    #[serde(default = "default_system_ducking_db")]
    pub system_audio_ducking_db: f64,
    /// Whether desktop/system audio capture is enabled for ScreenCaptureKit sessions.
    #[serde(default)]
    pub capture_system_audio: bool,
}

fn default_system_gain_db() -> f64 {
    -6.0
}

fn default_system_ducking_db() -> f64 {
    -10.0
}

impl Default for AudioMixSettings {
    fn default() -> Self {
        Self {
            mic_gain_db: 0.0,
            mic_muted: false,
            system_gain_db: default_system_gain_db(),
            system_muted: false,
            system_audio_ducking_db: default_system_ducking_db(),
            capture_system_audio: false,
        }
    }
}

impl AudioMixSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        if !self.mic_gain_db.is_finite()
            || !(MIN_TRACK_GAIN_DB..=MAX_TRACK_GAIN_DB).contains(&self.mic_gain_db)
        {
            return Err(ModelError::Invalid("mic gain dB out of range (-60..=18)"));
        }
        if !self.system_gain_db.is_finite()
            || !(MIN_TRACK_GAIN_DB..=MAX_TRACK_GAIN_DB).contains(&self.system_gain_db)
        {
            return Err(ModelError::Invalid(
                "system gain dB out of range (-60..=18)",
            ));
        }
        if !self.system_audio_ducking_db.is_finite()
            || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&self.system_audio_ducking_db)
        {
            return Err(ModelError::Invalid(
                "system audio ducking dB out of range (-30..=0)",
            ));
        }
        Ok(())
    }

    /// Convert a dB gain to linear multiplier (`0.0` when muted).
    pub fn linear_gain(gain_db: f64, muted: bool) -> f64 {
        if muted {
            0.0
        } else {
            10.0_f64.powf(gain_db / 20.0)
        }
    }

    /// Build a deterministic FFmpeg audio filtergraph for mixing `[0:a]` (mic) and optional `[1:a]` (system).
    pub fn build_ffmpeg_mix_filter(&self, has_system_track: bool) -> String {
        let mic_vol = if self.mic_muted {
            "volume=0".to_string()
        } else {
            format!("volume={:.2}dB", self.mic_gain_db)
        };
        if !has_system_track || self.system_muted {
            return format!("[0:a]{mic_vol}[aout]");
        }
        let sys_vol = format!("volume={:.2}dB", self.system_gain_db);
        if self.system_audio_ducking_db < -0.5 && !self.mic_muted {
            // Sidechain compress system audio against mic voice track for clean speech ducking.
            let ratio = (1.0 + (-self.system_audio_ducking_db / 3.0)).clamp(2.0, 12.0);
            format!(
                "[0:a]{mic_vol},asplit=2[mic_mix][mic_sc];\
                 [1:a]{sys_vol}[sys_lvl];\
                 [sys_lvl][mic_sc]sidechaincompress=threshold=0.02:ratio={ratio:.1}:attack=25:release=280[sys_duck];\
                 [mic_mix][sys_duck]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[aout]"
            )
        } else {
            format!(
                "[0:a]{mic_vol}[mic_mix];\
                 [1:a]{sys_vol}[sys_lvl];\
                 [mic_mix][sys_lvl]amix=inputs=2:duration=first:dropout_transition=0:normalize=0[aout]"
            )
        }
    }
}

/// Pass-1 loudness measurements used to drive exact two-pass EBU R128 normalization (PRO-03).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoudnormMeasurement {
    pub measured_i: f64,
    pub measured_lra: f64,
    pub measured_tp: f64,
    pub measured_thresh: f64,
    pub offset: f64,
}

/// Studio voice enhancement mode (`CRE-03`, `docs/ugli-lite/22-sound-design-voice-and-music-architecture.md` §1.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEnhanceMode {
    /// Bypass neural/DSP voice cleanup unless legacy `VoicePolishSettings.enabled` is explicitly `true`.
    #[default]
    Off,
    /// Zero-download FFmpeg `highpass=f=85` + `afftdn` + `deesser` + `acompressor` (`< 0.25s`).
    CleanFast,
    /// `48 kHz` `DeepFilterNet3` ONNX studio voice isolation (`blake3`-cached `.flac` wet stem + `wet_dry_mix` blend).
    StudioIsolation,
}

fn default_wet_dry_mix() -> f64 {
    0.75
}

/// Local studio voice polish & two-pass loudness normalization settings (PRO-03 + `CRE-03`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoicePolishSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Studio voice enhancement mode (`off` default | `clean_fast` | `studio_isolation`, `CRE-03`).
    #[serde(default)]
    pub enhance_mode: VoiceEnhanceMode,
    /// Wet/dry blend (`0.0..=1.0`, default `0.75`) for `studio_isolation` cached `DeepFilterNet3` wet stem (`CRE-03`).
    #[serde(default = "default_wet_dry_mix")]
    pub wet_dry_mix: f64,
    /// Noise reduction intensity (`0.0..=1.0`; maps to FFmpeg `afftdn` floor).
    #[serde(default = "default_nr")]
    pub noise_reduction: f64,
    /// High-pass + speech presence EQ shaping for voice isolation.
    #[serde(default = "default_true")]
    pub voice_isolation: bool,
    /// Sibilance control intensity (`0.0..=1.0`, default `0.40` -> FFmpeg `deesser`).
    #[serde(default = "default_deesser")]
    pub deesser_intensity: f64,
    /// Target integrated loudness in LUFS (`-24.0..=-10.0`, e.g. `-14.0` YouTube / `-16.0` Podcast).
    #[serde(default = "default_lufs")]
    pub target_lufs: f64,
    /// True peak ceiling in dBTP (`-3.0..=-0.5`, default `-1.0`).
    #[serde(default = "default_tp")]
    pub true_peak_dbtp: f64,
}

fn default_nr() -> f64 {
    0.35
}
fn default_deesser() -> f64 {
    0.40
}
fn default_true() -> bool {
    true
}
fn default_lufs() -> f64 {
    -14.0
}
fn default_tp() -> f64 {
    -1.0
}

impl Default for VoicePolishSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            enhance_mode: VoiceEnhanceMode::Off,
            wet_dry_mix: default_wet_dry_mix(),
            noise_reduction: default_nr(),
            voice_isolation: true,
            deesser_intensity: default_deesser(),
            target_lufs: default_lufs(),
            true_peak_dbtp: default_tp(),
        }
    }
}

impl VoicePolishSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.enabled || self.enhance_mode != VoiceEnhanceMode::Off
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        if !self.wet_dry_mix.is_finite() || !(0.0..=1.0).contains(&self.wet_dry_mix) {
            return Err(ModelError::Invalid("wetDryMix out of range (0..=1)"));
        }
        if !self.noise_reduction.is_finite() || !(0.0..=1.0).contains(&self.noise_reduction) {
            return Err(ModelError::Invalid("noiseReduction out of range (0..=1)"));
        }
        if !self.deesser_intensity.is_finite() || !(0.0..=1.0).contains(&self.deesser_intensity) {
            return Err(ModelError::Invalid("deesserIntensity out of range (0..=1)"));
        }
        if !self.target_lufs.is_finite() || !(-24.0..=-10.0).contains(&self.target_lufs) {
            return Err(ModelError::Invalid("targetLufs out of range (-24..=-10)"));
        }
        if !self.true_peak_dbtp.is_finite() || !(-3.0..=-0.5).contains(&self.true_peak_dbtp) {
            return Err(ModelError::Invalid(
                "truePeakDbtp out of range (-3.0..=-0.5)",
            ));
        }
        Ok(())
    }

    /// Build the Dialogue sub-bus (`Bus 1`) FFmpeg filter chain (`highpass -> deesser -> EQ -> afftdn -> acompressor`)
    /// WITHOUT pre-mix `loudnorm` so the 3-Bus Master stage normalizes the summed mix once (`CRE-04`, zero double-`loudnorm`).
    pub fn build_dialogue_bus_filter(&self) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        // When `StudioIsolation` (`DeepFilterNet3` wet/dry stem) is active while EQ polish is
        // explicitly bypassed (`!enabled && !voice_isolation`), preserve the pure stem blend.
        if !self.enabled
            && !self.voice_isolation
            && self.enhance_mode == VoiceEnhanceMode::StudioIsolation
        {
            return None;
        }
        let mut chain: Vec<String> = Vec::new();
        if self.voice_isolation || self.enhance_mode != VoiceEnhanceMode::Off {
            chain.push("highpass=f=85".into());
            if self.deesser_intensity > 0.01 {
                chain.push(format!(
                    "deesser=i={:.2}:m=0.5:f=0.5:s=o",
                    self.deesser_intensity.clamp(0.0, 1.0)
                ));
            }
            chain.push("equalizer=f=3200:t=q:w=1.2:g=2.0".into());
        } else if self.deesser_intensity > 0.01 {
            chain.push(format!(
                "deesser=i={:.2}:m=0.5:f=0.5:s=o",
                self.deesser_intensity.clamp(0.0, 1.0)
            ));
        }
        // When `StudioIsolation` (`DeepFilterNet3` wet/dry stem) is active, skip redundant heavy `afftdn`
        // so we don't double-denoise the vocal stem!
        if self.enhance_mode != VoiceEnhanceMode::StudioIsolation && self.noise_reduction > 0.01 {
            let nr_db = (6.0 + self.noise_reduction * 18.0).clamp(6.0, 24.0);
            chain.push(format!("afftdn=nr={nr_db:.1}:nf=-42"));
        }
        chain.push("acompressor=threshold=-18dB:ratio=3:attack=5:release=60:makeup=2dB".into());
        Some(chain.join(","))
    }

    /// Build a deterministic LGPL FFmpeg filter chain for local voice cleanup and loudness normalization.
    pub fn build_ffmpeg_filter(&self, pass2: Option<&LoudnormMeasurement>) -> Option<String> {
        let mut chain: Vec<String> = vec![self.build_dialogue_bus_filter()?];
        if let Some(m) = pass2 {
            chain.push(format!(
                "loudnorm=I={:.1}:TP={:.1}:LRA=11:measured_I={:.2}:measured_LRA={:.2}:measured_TP={:.2}:measured_thresh={:.2}:offset={:.2}:linear=true",
                self.target_lufs,
                self.true_peak_dbtp,
                m.measured_i,
                m.measured_lra,
                m.measured_tp,
                m.measured_thresh,
                m.offset
            ));
        } else {
            chain.push(format!(
                "loudnorm=I={:.1}:TP={:.1}:LRA=11:print_format=json",
                self.target_lufs, self.true_peak_dbtp
            ));
        }
        Some(chain.join(","))
    }
}

/// A3 background music track with automatic speech-envelope ducking (PRO-04).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicTrack {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
    pub asset_path: String,
    #[serde(default = "default_music_gain")]
    pub base_gain_db: f64,
    /// Attenuation during detected speech (`-30.0..=0.0` dB, default `-12.0`).
    #[serde(default = "default_music_ducking")]
    pub ducking_db: f64,
    #[serde(default = "default_fade_in")]
    pub fade_in_ms: u32,
    #[serde(default = "default_fade_out")]
    pub fade_out_ms: u32,
    #[serde(default = "default_true")]
    pub loop_to_fit: bool,
    #[serde(default)]
    pub muted: bool,
}

fn default_music_gain() -> f64 {
    -14.0
}
fn default_music_ducking() -> f64 {
    -12.0
}
fn default_fade_in() -> u32 {
    1000
}
fn default_fade_out() -> u32 {
    1500
}

impl MusicTrack {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.asset_path.trim().is_empty() {
            return Err(ModelError::Invalid("music assetPath required"));
        }
        if !self.base_gain_db.is_finite()
            || !(MIN_TRACK_GAIN_DB..=MAX_TRACK_GAIN_DB).contains(&self.base_gain_db)
        {
            return Err(ModelError::Invalid("music baseGainDb out of range"));
        }
        if !self.ducking_db.is_finite()
            || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&self.ducking_db)
        {
            return Err(ModelError::Invalid("music duckingDb out of range"));
        }
        if self.fade_in_ms > 15_000 || self.fade_out_ms > 15_000 {
            return Err(ModelError::Invalid("music fade duration must be <= 15s"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuckingKeyframe {
    pub time_ms: i64,
    pub gain_db: f64,
    pub speech_active: bool,
}

/// Generate a smooth deterministic speech-ducking gain envelope from a `SilenceMap`.
pub fn compute_speech_ducking_envelope(
    silence: &crate::audio::silence::SilenceMap,
    track: &MusicTrack,
    step_ms: i64,
) -> Vec<DuckingKeyframe> {
    use crate::time::FLICKS_PER_SECOND as FPS;
    if track.muted || silence.duration.0 <= 0 {
        return Vec::new();
    }
    let dur_ms = silence.duration.0 * 1000 / FPS;
    let step = step_ms.clamp(50, 1000);
    let mut frames = Vec::new();
    let mut t = 0i64;
    while t <= dur_ms {
        let flicks = t * (FPS / 1000);
        let in_silence = silence
            .ranges
            .iter()
            .any(|r| flicks >= r.start().0 && flicks < r.end().0);
        let speech_active = !in_silence;
        let mut gain_db = if speech_active {
            track.base_gain_db + track.ducking_db
        } else {
            track.base_gain_db
        };
        if track.fade_in_ms > 0 && t < i64::from(track.fade_in_ms) {
            let ratio = (t as f64 / f64::from(track.fade_in_ms)).clamp(0.05, 1.0);
            gain_db += 20.0 * ratio.log10();
        }
        if track.fade_out_ms > 0 && dur_ms - t < i64::from(track.fade_out_ms) {
            let ratio =
                ((dur_ms - t).max(0) as f64 / f64::from(track.fade_out_ms)).clamp(0.05, 1.0);
            gain_db += 20.0 * ratio.log10();
        }
        frames.push(DuckingKeyframe {
            time_ms: t,
            gain_db: gain_db.max(MIN_TRACK_GAIN_DB),
            speech_active,
        });
        t += step;
    }
    frames
}

/// Which edge of a clip animation an anchored A2 SFX tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioAnchorEdge {
    Start,
    End,
}

fn default_anchor_edge() -> AudioAnchorEdge {
    AudioAnchorEdge::Start
}

/// Source-clock scope identifying a clip animation for `AudioClipAnchor::Animation`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioAnchorAnimationScope {
    pub source: String,
    pub start: i64,
    pub end: i64,
}

/// Which acoustic boundary of a spoken word `AudioClipAnchor::SpokenWord` snaps to (`CRE-06`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WordSnapEdge {
    #[default]
    StartOnset,
    PeakVowel,
    End,
}

/// Target visual track item kind for `AudioClipAnchor::VisualElement` (`CRE-06`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualAnchorKind {
    TimedText,
    #[default]
    #[serde(alias = "graphic_clip")]
    ClipAnimation,
    MediaOverlay,
    CaptionCue,
}

/// Non-destructive audio FX preset for Music (`A1`) and SFX (`A2`) clips (`CRE-04`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEffectPreset {
    #[default]
    None,
    LowPassMuffle,
    PhoneBandpass,
    ThrowEcho,
    SubBoost,
}

impl AudioEffectPreset {
    pub fn build_ffmpeg_filter(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::LowPassMuffle => Some("lowpass=f=480:poles=2"),
            Self::PhoneBandpass => Some(
                "highpass=f=380:poles=2,lowpass=f=3200:poles=2,acompressor=threshold=-18dB:ratio=4:makeup=2dB",
            ),
            Self::ThrowEcho => Some("aecho=0.8:0.82:180|360:0.32|0.18"),
            Self::SubBoost => Some("equalizer=f=65:t=q:w=1.1:g=5.5"),
        }
    }
}

/// Behavior when a linked visual element, word, or cut is deleted/excluded (`CRE-06`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrphanPolicy {
    /// Suppress rendering while orphaned; automatically re-appears on `Undo`!
    #[default]
    AutoHide,
    /// Fall back to the clip's last persisted `start_flicks` / `end_flicks` on the edited timeline.
    DetachToAbsolute,
}

fn default_unit_rate() -> f64 {
    1.0
}

/// Declarative timing anchor that keeps an A1/A2 audio/SFX clip locked to a seam, spoken moment,
/// visual graphic event, or musical beat even when upstream cuts, speed ramps, or transitions change (`CRE-06`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioClipAnchor {
    /// Lock to the resolved `xfadeOffsetMs` of 0-based playable `seamIndex` plus `offsetMs`.
    #[serde(rename_all = "camelCase")]
    Seam {
        seam_index: u32,
        #[serde(default)]
        offset_ms: i64,
    },
    /// Lock to a source-clock moment (`sourceId`, `sourceMs`) plus `offsetMs` on the rendered clock.
    #[serde(rename_all = "camelCase")]
    SourceTime {
        source_id: String,
        source_ms: f64,
        #[serde(default)]
        offset_ms: i64,
    },
    /// Lock to a motion graphic's `start` or `end` edge plus `offsetMs` on the rendered clock.
    #[serde(rename_all = "camelCase")]
    Animation {
        animation_scope: AudioAnchorAnimationScope,
        #[serde(default = "default_anchor_edge")]
        edge: AudioAnchorEdge,
        #[serde(default)]
        offset_ms: i64,
    },
    /// Lock to a spoken transcript word by UUID (`start_onset`, `peak_vowel`, or `end`).
    #[serde(rename_all = "camelCase")]
    SpokenWord {
        word_id: String,
        #[serde(default)]
        snap_edge: WordSnapEdge,
        #[serde(default)]
        offset_ms: i64,
    },
    /// Lock to a `TimedText`, `ClipAnimation` (`GraphicClip`), `MediaOverlay`, or `CaptionCue`
    /// entrance/progress (`0.0..=1.0`) or named internal event key (e.g. `"bar_land"`).
    #[serde(rename_all = "camelCase")]
    VisualElement {
        element_id: String,
        #[serde(default)]
        element_kind: VisualAnchorKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_key: Option<String>,
        #[serde(default)]
        progress_01: f64,
        #[serde(default)]
        offset_ms: i64,
    },
    /// Lock to a 0-based beat (or downbeat) index on a timeline music clip (`musicClipId` or primary music bed).
    #[serde(rename_all = "camelCase")]
    MusicBeat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        music_clip_id: Option<String>,
        beat_index: u32,
        #[serde(default)]
        downbeats_only: bool,
        #[serde(default)]
        offset_ms: i64,
    },
}

impl AudioClipAnchor {
    pub fn validate(&self) -> Result<(), ModelError> {
        match self {
            Self::Seam { .. } => Ok(()),
            Self::SourceTime {
                source_id,
                source_ms,
                ..
            } => {
                if source_id.trim().is_empty() {
                    return Err(ModelError::Invalid("audio anchor sourceId required"));
                }
                if !source_ms.is_finite() || *source_ms < 0.0 {
                    return Err(ModelError::Invalid("audio anchor sourceMs must be >= 0"));
                }
                Ok(())
            }
            Self::Animation {
                animation_scope, ..
            } => {
                if animation_scope.source.trim().is_empty() {
                    return Err(ModelError::Invalid(
                        "audio anchor animationScope.source required",
                    ));
                }
                if animation_scope.start < 0 || animation_scope.end <= animation_scope.start {
                    return Err(ModelError::Invalid(
                        "audio anchor animationScope range must satisfy 0 <= start < end",
                    ));
                }
                Ok(())
            }
            Self::SpokenWord { word_id, .. } => {
                if word_id.trim().is_empty() || word_id.len() > 128 {
                    return Err(ModelError::Invalid("audio anchor wordId required"));
                }
                Ok(())
            }
            Self::VisualElement {
                element_id,
                event_key,
                progress_01,
                ..
            } => {
                if element_id.trim().is_empty() || element_id.len() > 128 {
                    return Err(ModelError::Invalid("audio anchor elementId required"));
                }
                if let Some(ev) = event_key
                    && (ev.trim().is_empty() || ev.len() > 64 || ev.chars().any(char::is_control))
                {
                    return Err(ModelError::Invalid("audio anchor eventKey is invalid"));
                }
                if !progress_01.is_finite() || !(0.0..=1.0).contains(progress_01) {
                    return Err(ModelError::Invalid(
                        "audio anchor progress01 must be in 0.0..=1.0",
                    ));
                }
                Ok(())
            }
            Self::MusicBeat {
                music_clip_id,
                beat_index,
                ..
            } => {
                if let Some(mcid) = music_clip_id
                    && (mcid.trim().is_empty() || mcid.len() > 128)
                {
                    return Err(ModelError::Invalid("audio anchor musicClipId is invalid"));
                }
                if *beat_index > 16_384 {
                    return Err(ModelError::Invalid("audio anchor beatIndex out of range"));
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEndMode {
    #[default]
    Fade,
    MusicalSting,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_unit_rate(v: &f64) -> bool {
    (*v - 1.0).abs() < 1e-6
}

fn is_default_fx(v: &AudioEffectPreset) -> bool {
    *v == AudioEffectPreset::None
}

fn is_default_orphan(v: &OrphanPolicy) -> bool {
    *v == OrphanPolicy::AutoHide
}

/// Multi-clip A1/A2 timeline audio item (background music or sound effect, D53 + `CRE-04`/`CRE-06`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackClip {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
    pub asset_path: String,
    pub title: String,
    #[serde(default = "default_audio_clip_kind")]
    pub kind: crate::audio::library::AudioClipKind,
    /// Timeline start in edited/sequence flicks (fallback / unanchored start).
    pub start_flicks: i64,
    /// Timeline end in edited/sequence flicks (`end_flicks > start_flicks`).
    pub end_flicks: i64,
    #[serde(default)]
    pub source_offset_flicks: i64,
    #[serde(default = "default_music_gain")]
    pub gain_db: f64,
    #[serde(default = "default_music_ducking")]
    pub ducking_db: f64,
    #[serde(default = "default_fade_in")]
    pub fade_in_ms: u32,
    #[serde(default = "default_fade_out")]
    pub fade_out_ms: u32,
    #[serde(default = "default_true")]
    pub loop_to_fit: bool,
    #[serde(default)]
    pub muted: bool,
    /// Optional declarative anchor locking this clip to a seam, source moment, word, graphic event, or beat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<AudioClipAnchor>,
    /// Optional human-readable semantic label (e.g. "Launch Zoom Whoosh").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Ending behavior for music beds (`fade` default or `musical_sting` beat-aligned cadence resolution).
    #[serde(default)]
    pub end_mode: AudioEndMode,
    /// Perceptual impact offset inside the SFX asset (`sync.at` in flicks, `>= 0`, `CRE-06`).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub sync_point_flicks: i64,
    /// Fine manual user offset from the resolved anchor (`-60s..=+60s` in flicks, `CRE-06`).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub user_nudge_flicks: i64,
    /// Playback speed / rate-stretch (`0.5..=2.0`, default `1.0` -> FFmpeg `atempo`, `CRE-04`/`CRE-06`).
    #[serde(default = "default_unit_rate", skip_serializing_if = "is_unit_rate")]
    pub rate: f64,
    /// Per-SFX dialogue masking attenuation (`-30.0..=0.0` dB) applied when overlapping V1 speech (`CRE-04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub under_voiceover_db: Option<f64>,
    /// Crossfade overlap (`0..=10_000` ms) with the preceding music clip or loop wrap via FFmpeg `acrossfade` (`CRE-04`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub crossfade_prev_ms: u32,
    /// Non-destructive audio filter preset (`none`, `low_pass_muffle`, `phone_bandpass`, `throw_echo`, `sub_boost`, `CRE-04`).
    #[serde(default, skip_serializing_if = "is_default_fx")]
    pub effect_preset: AudioEffectPreset,
    /// Orphan behavior when a linked visual element, word, or cut is deleted (`auto_hide` default or `detach_to_absolute`, `CRE-06`).
    #[serde(default, skip_serializing_if = "is_default_orphan")]
    pub orphan_policy: OrphanPolicy,
    /// Optional pure-Rust deterministic `PlinkFX`-compatible procedural SFX synthesis recipe (`CRE-14`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub procedural_recipe: Option<crate::audio::proc_sfx::ProceduralSfxRecipe>,
}

impl Default for AudioTrackClip {
    fn default() -> Self {
        Self {
            id: String::new(),
            library_id: None,
            asset_path: String::new(),
            title: String::new(),
            kind: default_audio_clip_kind(),
            start_flicks: 0,
            end_flicks: crate::time::FLICKS_PER_SECOND,
            source_offset_flicks: 0,
            gain_db: default_music_gain(),
            ducking_db: default_music_ducking(),
            fade_in_ms: default_fade_in(),
            fade_out_ms: default_fade_out(),
            loop_to_fit: true,
            muted: false,
            anchor: None,
            label: None,
            end_mode: AudioEndMode::Fade,
            sync_point_flicks: 0,
            user_nudge_flicks: 0,
            rate: 1.0,
            under_voiceover_db: None,
            crossfade_prev_ms: 0,
            effect_preset: AudioEffectPreset::None,
            orphan_policy: OrphanPolicy::AutoHide,
            procedural_recipe: None,
        }
    }
}

fn default_audio_clip_kind() -> crate::audio::library::AudioClipKind {
    crate::audio::library::AudioClipKind::Music
}

impl AudioTrackClip {
    pub fn validate(&self) -> Result<(), ModelError> {
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(ModelError::Invalid("audio clip id is invalid"));
        }
        if self.asset_path.trim().is_empty()
            && self
                .library_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.procedural_recipe.is_none()
        {
            return Err(ModelError::Invalid(
                "audio clip assetPath, libraryId, or proceduralRecipe required",
            ));
        }
        if let Some(ref recipe) = self.procedural_recipe {
            recipe.validate()?;
        }
        if self.title.trim().is_empty() || self.title.len() > 120 {
            return Err(ModelError::Invalid("audio clip title is invalid"));
        }
        if self.start_flicks < 0 || self.end_flicks <= self.start_flicks {
            return Err(ModelError::Invalid(
                "audio clip range must satisfy 0 <= start < end",
            ));
        }
        if self.source_offset_flicks < 0 {
            return Err(ModelError::Invalid(
                "audio clip sourceOffsetFlicks must be >= 0",
            ));
        }
        if !self.gain_db.is_finite()
            || !(MIN_TRACK_GAIN_DB..=MAX_TRACK_GAIN_DB).contains(&self.gain_db)
        {
            return Err(ModelError::Invalid(
                "audio clip gainDb out of range (-60..=18)",
            ));
        }
        if !self.ducking_db.is_finite()
            || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&self.ducking_db)
        {
            return Err(ModelError::Invalid(
                "audio clip duckingDb out of range (-30..=0)",
            ));
        }
        if self.fade_in_ms > 15_000 || self.fade_out_ms > 15_000 {
            return Err(ModelError::Invalid(
                "audio clip fade duration must be <= 15s",
            ));
        }
        if self.sync_point_flicks < 0
            || self.sync_point_flicks > 60 * crate::time::FLICKS_PER_SECOND
        {
            return Err(ModelError::Invalid(
                "audio clip syncPointFlicks out of range (0..=60s)",
            ));
        }
        let max_nudge = 60 * crate::time::FLICKS_PER_SECOND;
        if !(-max_nudge..=max_nudge).contains(&self.user_nudge_flicks) {
            return Err(ModelError::Invalid(
                "audio clip userNudgeFlicks out of range (-60s..=60s)",
            ));
        }
        if !self.rate.is_finite() || !(0.5..=2.0).contains(&self.rate) {
            return Err(ModelError::Invalid(
                "audio clip rate out of range (0.5..=2.0)",
            ));
        }
        if let Some(vo_db) = self.under_voiceover_db
            && (!vo_db.is_finite() || !(MIN_DUCKING_DB..=MAX_DUCKING_DB).contains(&vo_db))
        {
            return Err(ModelError::Invalid(
                "audio clip underVoiceoverDb out of range (-30..=0)",
            ));
        }
        if self.crossfade_prev_ms > 10_000 {
            return Err(ModelError::Invalid(
                "audio clip crossfadePrevMs must be <= 10s",
            ));
        }
        if let Some(ref anchor) = self.anchor {
            anchor.validate()?;
        }
        Ok(())
    }

    /// Resolves effective per-SFX voiceover attenuation (`-30..=0` dB), falling back to the bundled
    /// `sfx-kit` catalog's `under_voiceover_db` when `under_voiceover_db` is unset (`None`).
    pub fn effective_under_voiceover_db(&self) -> f64 {
        if let Some(explicit) = self.under_voiceover_db {
            return explicit.clamp(MIN_DUCKING_DB, MAX_DUCKING_DB);
        }
        if self.kind == crate::audio::library::AudioClipKind::Sfx {
            if let Some(ref lid) = self.library_id
                && let Some(bundled) = crate::audio::library::find_bundled_sfx(lid)
            {
                return bundled
                    .under_voiceover_db
                    .clamp(MIN_DUCKING_DB, MAX_DUCKING_DB);
            }
            if self.procedural_recipe.is_some()
                || self
                    .library_id
                    .as_deref()
                    .is_some_and(|lid| lid.starts_with("proc."))
            {
                return crate::audio::proc_sfx::DEFAULT_PROC_SFX_UNDER_VO_DB
                    .clamp(MIN_DUCKING_DB, MAX_DUCKING_DB);
            }
        }
        0.0
    }
}

/// Persisted `AudioTrackClip` paired with its computed post-`xfade` rendered timeline bounds,
/// pre-zero `trim_in` advancement (`effective_source_offset_flicks`), and orphan status (`CRE-06`).
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedAudioClip {
    pub clip: AudioTrackClip,
    pub resolved_start_flicks: i64,
    pub resolved_end_flicks: i64,
    pub resolved_start_ms: f64,
    pub resolved_end_ms: f64,
    /// Exact target event/anchor timestamp on the rendered clock (where the SFX `sync.at` peak lands!).
    pub anchor_hit_ms: Option<f64>,
    /// Source-local trim-in flicks (`clip.source_offset_flicks` + any pre-zero clamp deficit * `rate`).
    pub effective_source_offset_flicks: i64,
    pub anchor_resolved: bool,
    /// `true` when `anchor` failed to resolve (target deleted/cut) and `orphan_policy == AutoHide`.
    pub suppressed_orphan: bool,
}

fn resolve_beat_from_grid(
    grid: &crate::audio::beats::MusicBeatAnalysis,
    music_clip: &AudioTrackClip,
    music_start_flicks: i64,
    beat_index: u32,
    downbeats_only: bool,
    offset_ms: i64,
) -> Option<i64> {
    use crate::time::FLICKS_PER_SECOND;
    let ms_to_flicks = |ms: f64| (ms * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
    let src_off_sec = (music_clip.source_offset_flicks.max(0) as f64) / (FLICKS_PER_SECOND as f64);
    let rate = music_clip.rate.clamp(0.5, 2.0);
    let base_grid: &[f64] = if downbeats_only && !grid.downbeats_sec.is_empty() {
        &grid.downbeats_sec
    } else {
        &grid.beats_sec
    };
    if base_grid.is_empty() {
        return None;
    }
    let file_dur_sec = grid.duration_sec.max(0.5);
    let n = base_grid.len();
    let target_src_sec = if (beat_index as usize) < n {
        base_grid[beat_index as usize]
    } else if music_clip.loop_to_fit {
        let cycle = (beat_index as usize) / n;
        let rem = (beat_index as usize) % n;
        (cycle as f64) * file_dur_sec + base_grid[rem]
    } else {
        base_grid[n - 1]
    };
    let rel_sec = ((target_src_sec - src_off_sec) / rate).max(0.0);
    Some(
        (music_start_flicks
            + (rel_sec * (FLICKS_PER_SECOND as f64)).round() as i64
            + ms_to_flicks(offset_ms as f64))
        .max(0),
    )
}

fn resolve_music_beat_flicks(
    music_clip: &AudioTrackClip,
    music_start_flicks: i64,
    beat_index: u32,
    downbeats_only: bool,
    offset_ms: i64,
) -> Option<i64> {
    use crate::time::FLICKS_PER_SECOND;
    let ms_to_flicks = |ms: f64| (ms * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
    let src_off_sec = (music_clip.source_offset_flicks.max(0) as f64) / (FLICKS_PER_SECOND as f64);
    let rate = music_clip.rate.clamp(0.5, 2.0);

    // 1. Check bundled CC0 music stem pre-baked `beat_grid`.
    if let Some(ref lid) = music_clip.library_id
        && let Some(bundled) = crate::audio::library::find_bundled_music(lid)
    {
        if let Some(ref grid) = bundled.beat_grid
            && let Some(hit) = resolve_beat_from_grid(
                grid,
                music_clip,
                music_start_flicks,
                beat_index,
                downbeats_only,
                offset_ms,
            )
        {
            return Some(hit);
        }
        if bundled.bpm > 10.0 {
            let step_sec = if downbeats_only {
                240.0 / bundled.bpm
            } else {
                60.0 / bundled.bpm
            };
            let target_src_sec = f64::from(beat_index) * step_sec;
            let rel_sec = ((target_src_sec - src_off_sec) / rate).max(0.0);
            return Some(
                (music_start_flicks
                    + (rel_sec * (FLICKS_PER_SECOND as f64)).round() as i64
                    + ms_to_flicks(offset_ms as f64))
                .max(0),
            );
        }
    }

    // 2. Check legacy synthetic Studio music tracks (`lofi_drift`, `upbeat_creator`, etc.).
    if let Some(ref lid) = music_clip.library_id
        && let Some(synth) = crate::audio::library::builtin_audio_library()
            .into_iter()
            .find(|t| t.id == *lid)
        && let Some(bpm_u16) = synth.bpm
    {
        let bpm = f64::from(bpm_u16).max(30.0);
        let step_sec = if downbeats_only {
            240.0 / bpm
        } else {
            60.0 / bpm
        };
        let target_src_sec = f64::from(beat_index) * step_sec;
        let rel_sec = ((target_src_sec - src_off_sec) / rate).max(0.0);
        return Some(
            (music_start_flicks
                + (rel_sec * (FLICKS_PER_SECOND as f64)).round() as i64
                + ms_to_flicks(offset_ms as f64))
            .max(0),
        );
    }

    // 3. Fallback for user-imported local audio files (`library_id: None`, `asset_path` on disk):
    //    use `blake3`-cached `rustfft` beat/downbeat analysis (`CRE-05`/`CRE-06`).
    let asset_p = std::path::Path::new(music_clip.asset_path.trim());
    if !music_clip.asset_path.trim().is_empty()
        && asset_p.is_file()
        && let Ok((grid, _)) = crate::audio::beats::analyze_audio_file_cached(
            asset_p,
            crate::tools::default_cache_root().as_deref(),
            None,
        )
    {
        if let Some(hit) = resolve_beat_from_grid(
            &grid,
            music_clip,
            music_start_flicks,
            beat_index,
            downbeats_only,
            offset_ms,
        ) {
            return Some(hit);
        }
        if grid.bpm > 10.0 {
            let step_sec = if downbeats_only {
                240.0 / grid.bpm
            } else {
                60.0 / grid.bpm
            };
            let target_src_sec = f64::from(beat_index) * step_sec;
            let rel_sec = ((target_src_sec - src_off_sec) / rate).max(0.0);
            return Some(
                (music_start_flicks
                    + (rel_sec * (FLICKS_PER_SECOND as f64)).round() as i64
                    + ms_to_flicks(offset_ms as f64))
                .max(0),
            );
        }
    }

    None
}

/// Shared Rust resolver for A1/A2 audio clips without word access (delegates to [`resolve_audio_clips_with_words`]).
pub fn resolve_audio_clips(
    project: &crate::model::project::Project,
    cuts: &crate::cutlist::CutList,
) -> Vec<ResolvedAudioClip> {
    resolve_audio_clips_with_words(project, cuts, &[])
}

/// Full flick-accurate `AudioTrackClip` resolver supporting `Seam`, `SourceTime`, `Animation`,
/// `SpokenWord`, `VisualElement` (including named internal `events_ms`), `MusicBeat`,
/// rate-aware `sync_point_flicks`, pre-zero `trim_in` clamping, and `OrphanPolicy` (`CRE-06`).
pub fn resolve_audio_clips_with_words(
    project: &crate::model::project::Project,
    cuts: &crate::cutlist::CutList,
    words: &[crate::model::word::Word],
) -> Vec<ResolvedAudioClip> {
    use crate::cutlist::kept::RenderedTimelineClock;
    use crate::model::SourceId;
    use crate::time::{FLICKS_PER_SECOND, Time};

    let clock = RenderedTimelineClock::build(project, cuts).ok();
    let flicks_to_ms = |f: i64| (f as f64) * 1000.0 / (FLICKS_PER_SECOND as f64);
    let ms_to_flicks = |ms: f64| (ms * (FLICKS_PER_SECOND as f64) / 1000.0).round() as i64;
    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let intro_slate_count = project
        .slate_clips
        .iter()
        .filter(|s| s.position == crate::model::slate::SlatePosition::Start)
        .count();
    let body_origin_flicks = clock
        .as_ref()
        .and_then(|c| c.segments.get(intro_slate_count))
        .map(|s| ms_to_flicks(s.rendered_start_ms))
        .unwrap_or(0);

    let resolve_non_beat_target = |anchor: &Option<AudioClipAnchor>| -> Option<i64> {
        match (anchor, &clock) {
            (
                Some(AudioClipAnchor::Seam {
                    seam_index,
                    offset_ms,
                }),
                Some(clk),
            ) => clk
                .seams
                .get(*seam_index as usize)
                .map(|seam| ms_to_flicks(seam.xfade_offset_ms + *offset_ms as f64)),
            (
                Some(AudioClipAnchor::SourceTime {
                    source_id,
                    source_ms,
                    offset_ms,
                }),
                Some(clk),
            ) => uuid::Uuid::parse_str(source_id.trim())
                .ok()
                .and_then(|u| SourceId::try_from(u).ok())
                .and_then(|sid| {
                    let t = Time(ms_to_flicks(*source_ms).max(0));
                    clk.source_to_rendered(sid, t)
                        .map(|r_ms| ms_to_flicks(r_ms + *offset_ms as f64))
                }),
            (
                Some(AudioClipAnchor::Animation {
                    animation_scope,
                    edge,
                    offset_ms,
                }),
                Some(clk),
            ) => uuid::Uuid::parse_str(animation_scope.source.trim())
                .ok()
                .and_then(|u| SourceId::try_from(u).ok())
                .map(|sid| {
                    let target_flicks = match edge {
                        AudioAnchorEdge::Start => animation_scope.start,
                        AudioAnchorEdge::End => animation_scope.end,
                    };
                    let rendered_ms = clk
                        .source_to_rendered(sid, Time(target_flicks))
                        .unwrap_or_else(|| {
                            clk.source_to_rendered_nearest(sid, Time(target_flicks))
                        });
                    ms_to_flicks(rendered_ms + *offset_ms as f64)
                }),
            (
                Some(AudioClipAnchor::SpokenWord {
                    word_id,
                    snap_edge,
                    offset_ms,
                }),
                Some(clk),
            ) => words
                .iter()
                .find(|w| w.word_id() == word_id.trim())
                .and_then(|w| {
                    let w_start = w.range.start().0;
                    let w_end = w.range.end().0;
                    let target_src = match snap_edge {
                        WordSnapEdge::StartOnset => w_start,
                        WordSnapEdge::PeakVowel => {
                            let vowel_shift =
                                (((w_end - w_start).max(0) as f64) * 0.35).round() as i64;
                            w_start + vowel_shift.min(ms_to_flicks(80.0))
                        }
                        WordSnapEdge::End => w_end,
                    };
                    clk.source_to_rendered(w.source_id, Time(target_src))
                        .map(|r_ms| ms_to_flicks(r_ms + *offset_ms as f64))
                }),
            (
                Some(AudioClipAnchor::VisualElement {
                    element_id,
                    element_kind,
                    event_key,
                    progress_01,
                    offset_ms,
                }),
                Some(clk),
            ) => {
                let eid = element_id.trim();
                let lite_tt_uuid = if uuid::Uuid::parse_str(eid).is_ok() {
                    None
                } else {
                    let h = blake3::hash(format!("ugli_lite_timed_text:{eid}").as_bytes());
                    let mut b = [0u8; 16];
                    b.copy_from_slice(&h.as_bytes()[..16]);
                    b[6] = (b[6] & 0x0F) | 0x40;
                    b[8] = (b[8] & 0x3F) | 0x80;
                    Some(uuid::Uuid::from_bytes(b).to_string())
                };
                let p01 = progress_01.clamp(0.0, 1.0);
                let try_timed_text = || {
                    project
                        .timed_texts
                        .iter()
                        .find(|tt| tt.id == eid || lite_tt_uuid.as_deref() == Some(tt.id.as_str()))
                        .and_then(|tt| {
                            let (s_flk, e_flk) = tt
                                .resolved_edited_windows_flicks(project, cuts, words)
                                .first()
                                .copied()?;
                            let abs_s = body_origin_flicks + s_flk;
                            let abs_e = body_origin_flicks + e_flk;
                            let hit =
                                abs_s + (((abs_e - abs_s).max(0) as f64) * p01).round() as i64;
                            Some(hit + ms_to_flicks(*offset_ms as f64))
                        })
                };
                let try_clip_anim = || {
                    project
                        .animations
                        .iter()
                        .find(|a| a.stable_id() == eid)
                        .and_then(|anim| {
                            let start_ms =
                                clk.source_to_rendered(anim.scope.source, Time(anim.scope.start))?;
                            let end_ms = clk
                                .source_to_rendered(anim.scope.source, Time(anim.scope.end))
                                .unwrap_or_else(|| {
                                    clk.source_to_rendered_nearest(
                                        anim.scope.source,
                                        Time(anim.scope.end),
                                    )
                                });
                            let local_ms = if let Some(ev_name) = event_key.as_deref()
                                && let Some(&ev_ms) = anim.events_ms.get(ev_name.trim())
                            {
                                let raw_span_ms =
                                    flicks_to_ms((anim.scope.end - anim.scope.start).max(1));
                                let rendered_span_ms = (end_ms - start_ms).max(1.0);
                                f64::from(ev_ms) * (rendered_span_ms / raw_span_ms.max(1.0))
                            } else {
                                p01 * (end_ms - start_ms).max(0.0)
                            };
                            Some(ms_to_flicks(start_ms + local_ms + *offset_ms as f64))
                        })
                };
                let try_media_overlay = || {
                    project
                        .media_overlays
                        .iter()
                        .find(|ov| ov.id == eid || ov.graphic_asset_id.as_deref() == Some(eid))
                        .and_then(|ov| {
                            if ov.uses_post_xfade_sequence_clock() {
                                let win = ov.resolve_edited_window_ms(project, cuts, words);
                                if win.status
                                    != crate::model::overlay::ResolvedOverlayStatus::Active
                                {
                                    return None;
                                }
                                let start_ms = win.start_ms as f64;
                                let end_ms = win.end_ms as f64;
                                let hit_ms = start_ms
                                    + p01 * (end_ms - start_ms).max(0.0)
                                    + *offset_ms as f64;
                                return Some(ms_to_flicks(hit_ms));
                            }
                            let sid = uuid::Uuid::parse_str(ov.source_id.trim())
                                .ok()
                                .and_then(|u| SourceId::try_from(u).ok())?;
                            let start_ms = clk.source_to_rendered(sid, Time(ov.start_flicks))?;
                            let end_ms = clk
                                .source_to_rendered(sid, Time(ov.end_flicks))
                                .unwrap_or_else(|| {
                                    clk.source_to_rendered_nearest(sid, Time(ov.end_flicks))
                                });
                            let hit_ms =
                                start_ms + p01 * (end_ms - start_ms).max(0.0) + *offset_ms as f64;
                            Some(ms_to_flicks(hit_ms))
                        })
                };
                let try_caption_cue = || {
                    let cue_wid = eid.strip_prefix("c-").unwrap_or(eid);
                    words.iter().find(|w| w.word_id() == cue_wid).and_then(|w| {
                        let s_ms = clk.source_to_rendered(w.source_id, w.range.start())?;
                        let e_ms = clk
                            .source_to_rendered(w.source_id, w.range.end())
                            .unwrap_or(s_ms);
                        Some(ms_to_flicks(
                            s_ms + p01 * (e_ms - s_ms).max(0.0) + *offset_ms as f64,
                        ))
                    })
                };
                match element_kind {
                    VisualAnchorKind::TimedText => try_timed_text()
                        .or_else(try_media_overlay)
                        .or_else(try_clip_anim)
                        .or_else(try_caption_cue),
                    VisualAnchorKind::ClipAnimation => try_clip_anim()
                        .or_else(try_media_overlay)
                        .or_else(try_timed_text)
                        .or_else(try_caption_cue),
                    VisualAnchorKind::MediaOverlay => try_media_overlay()
                        .or_else(try_timed_text)
                        .or_else(try_clip_anim)
                        .or_else(try_caption_cue),
                    VisualAnchorKind::CaptionCue => try_caption_cue()
                        .or_else(try_timed_text)
                        .or_else(try_media_overlay),
                }
            }
            _ => None,
        }
    };

    let resolve_music_clip_start_flicks = |mc: &AudioTrackClip| -> i64 {
        let m_rate = mc.rate.clamp(0.5, 2.0);
        let m_lead = if mc.sync_point_flicks > 0 {
            ((mc.sync_point_flicks as f64) / m_rate).round() as i64
        } else {
            0
        };
        if let Some(hit) = resolve_non_beat_target(&mc.anchor) {
            (hit - m_lead + mc.user_nudge_flicks).max(0)
        } else {
            mc.start_flicks.max(0)
        }
    };

    project
        .audio_clips
        .iter()
        .map(|clip| {
            let base_dur_flicks = (clip.end_flicks - clip.start_flicks).max(1);
            let rate = clip.rate.clamp(0.5, 2.0);
            let dur_flicks = if clip.kind == crate::audio::library::AudioClipKind::Sfx
                && (rate - 1.0).abs() > 1e-6
            {
                ((base_dur_flicks as f64) / rate).round().max(1.0) as i64
            } else {
                base_dur_flicks
            };

            let anchor_target_flicks: Option<i64> = match &clip.anchor {
                Some(AudioClipAnchor::MusicBeat {
                    music_clip_id,
                    beat_index,
                    downbeats_only,
                    offset_ms,
                }) => {
                    let synth_bed_clip = project
                        .music_track
                        .as_ref()
                        .filter(|mt| !mt.muted && !mt.asset_path.trim().is_empty())
                        .map(|mt| AudioTrackClip {
                            id: "__music_track__".into(),
                            library_id: mt.library_id.clone(),
                            asset_path: mt.asset_path.clone(),
                            title: "Background Music".into(),
                            kind: crate::audio::library::AudioClipKind::Music,
                            start_flicks: 0,
                            end_flicks: FLICKS_PER_SECOND * 180,
                            source_offset_flicks: 0,
                            gain_db: mt.base_gain_db,
                            ducking_db: mt.ducking_db,
                            fade_in_ms: mt.fade_in_ms,
                            fade_out_ms: mt.fade_out_ms,
                            loop_to_fit: mt.loop_to_fit,
                            muted: false,
                            anchor: None,
                            label: None,
                            end_mode: AudioEndMode::Fade,
                            sync_point_flicks: 0,
                            user_nudge_flicks: 0,
                            rate: 1.0,
                            under_voiceover_db: None,
                            crossfade_prev_ms: 0,
                            effect_preset: AudioEffectPreset::None,
                            orphan_policy: OrphanPolicy::AutoHide,
                            procedural_recipe: None,
                        });
                    let target_music = if let Some(mcid) = music_clip_id.as_deref() {
                        project
                            .audio_clips
                            .iter()
                            .find(|c| {
                                c.id == mcid.trim()
                                    && c.kind == crate::audio::library::AudioClipKind::Music
                            })
                            .or_else(|| {
                                (mcid.trim() == "__music_track__" || mcid.trim() == "music_track")
                                    .then_some(synth_bed_clip.as_ref())
                                    .flatten()
                            })
                    } else {
                        project
                            .audio_clips
                            .iter()
                            .find(|c| {
                                !c.muted && c.kind == crate::audio::library::AudioClipKind::Music
                            })
                            .or(synth_bed_clip.as_ref())
                    };
                    target_music.and_then(|mc| {
                        let mc_start = resolve_music_clip_start_flicks(mc);
                        resolve_music_beat_flicks(
                            mc,
                            mc_start,
                            *beat_index,
                            *downbeats_only,
                            *offset_ms,
                        )
                    })
                }
                _ => resolve_non_beat_target(&clip.anchor),
            };

            let sync_lead_flicks = if clip.sync_point_flicks > 0 {
                ((clip.sync_point_flicks as f64) / rate).round() as i64
            } else {
                0
            };

            let (
                resolved_start_flicks,
                resolved_end_flicks,
                effective_source_offset_flicks,
                anchor_hit_ms,
                anchor_resolved,
                suppressed_orphan,
            ) = if let Some(hit_flicks) = anchor_target_flicks {
                let raw_start = hit_flicks - sync_lead_flicks + clip.user_nudge_flicks;
                let hit_ms = round2(flicks_to_ms((hit_flicks + clip.user_nudge_flicks).max(0)));
                if raw_start < 0 {
                    // Pre-zero clamp (`CRE-06` Rule 8): advance source trim-in by `(-raw_start) * rate`
                    // so the perceptual `sync.at` peak STILL lands frame-accurately at `hit_ms`!
                    let deficit_timeline_flicks = -raw_start;
                    let deficit_source_flicks =
                        ((deficit_timeline_flicks as f64) * rate).round() as i64;
                    let eff_src_off = clip
                        .source_offset_flicks
                        .max(0)
                        .saturating_add(deficit_source_flicks);
                    let rem_dur = (dur_flicks - deficit_timeline_flicks).max(1);
                    (0, rem_dur, eff_src_off, Some(hit_ms), true, false)
                } else {
                    (
                        raw_start,
                        raw_start + dur_flicks,
                        clip.source_offset_flicks.max(0),
                        Some(hit_ms),
                        true,
                        false,
                    )
                }
            } else if clip.anchor.is_some() {
                let hide = clip.orphan_policy == OrphanPolicy::AutoHide;
                (
                    clip.start_flicks,
                    clip.start_flicks + dur_flicks,
                    clip.source_offset_flicks.max(0),
                    None,
                    false,
                    hide,
                )
            } else {
                (
                    clip.start_flicks,
                    clip.start_flicks + dur_flicks,
                    clip.source_offset_flicks.max(0),
                    None,
                    true,
                    false,
                )
            };

            let r_start_ms = round2(flicks_to_ms(resolved_start_flicks));
            let r_end_ms = round2(flicks_to_ms(resolved_end_flicks));

            ResolvedAudioClip {
                clip: clip.clone(),
                resolved_start_flicks,
                resolved_end_flicks,
                resolved_start_ms: r_start_ms,
                resolved_end_ms: r_end_ms,
                anchor_hit_ms,
                effective_source_offset_flicks,
                anchor_resolved,
                suppressed_orphan,
            }
        })
        .collect()
}

/// Return `AudioTrackClip` copies with their `start_flicks`/`end_flicks`/`source_offset_flicks`
/// resolved to live anchor positions (filtering out `AutoHide` orphans) for Studio playback & Timeline display.
pub fn resolved_audio_clips_for_playback(
    project: &crate::model::project::Project,
    cuts: &crate::cutlist::CutList,
) -> Vec<AudioTrackClip> {
    resolved_audio_clips_for_playback_with_words(project, cuts, &[])
}

/// Word-aware `AudioTrackClip` playback resolver preserving `SpokenWord`, `CaptionCue`,
/// and word-anchored `TimedText` SFX while filtering out `AutoHide` orphans (`CRE-06`).
pub fn resolved_audio_clips_for_playback_with_words(
    project: &crate::model::project::Project,
    cuts: &crate::cutlist::CutList,
    words: &[crate::model::word::Word],
) -> Vec<AudioTrackClip> {
    let mut clips: Vec<AudioTrackClip> = resolve_audio_clips_with_words(project, cuts, words)
        .into_iter()
        .filter(|r| !r.suppressed_orphan)
        .map(|r| {
            let mut c = r.clip;
            c.start_flicks = r.resolved_start_flicks;
            c.end_flicks = r.resolved_end_flicks;
            c.source_offset_flicks = r.effective_source_offset_flicks;
            c
        })
        .collect();
    clips.sort_by_key(|c| c.start_flicks);
    clips
}
