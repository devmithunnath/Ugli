//! Cross-platform `YuNet` ONNX (`~230 KB`, MIT/Apache-2.0) face & 5-landmark detector,
//! deadzone-smoothed dynamic `9:16` speaker pan reframing, and blink-free cover-frame scorer (`LITE-06`).
//!
//! Replaces macOS-only `ugli-reel-direct` (`Vision.framework`) with an embedded, deterministic,
//! zero-telemetry ONNX Runtime model working identically across macOS, Windows, and Linux.

use crate::{
    model::{ModelError, source::Source},
    onnx_runtime::new_ort_session_from_bytes,
    time::FLICKS_PER_SECOND,
};
use ort::{
    session::{Session, SessionInputValue},
    value::Tensor,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    process::Command,
    sync::{Mutex, OnceLock},
};

/// Embedded `face_detection_yunet_2023mar.onnx` (`232,589` bytes, MIT AND Apache-2.0).
pub const YUNET_ONNX_BYTES: &[u8] = include_bytes!("../../assets/models/face_detection_yunet.onnx");
pub const YUNET_EXPECTED_SIZE_BYTES: usize = 232_589;
pub const YUNET_EXPECTED_SHA256: &str =
    "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4";

pub const YUNET_INPUT_SIZE: usize = 640;
pub const DEFAULT_SCORE_THRESHOLD: f32 = 0.55;
pub const DEFAULT_NMS_IOU_THRESHOLD: f32 = 0.30;

pub const DEFAULT_REFRAME_DEADZONE: f64 = 0.045;
pub const DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC: f64 = 0.45;
pub const MAX_REFRAME_TRACKS: usize = 128;
pub const MAX_REFRAME_KEYFRAMES: usize = 512;

fn default_true() -> bool {
    true
}

fn default_deadzone() -> f64 {
    DEFAULT_REFRAME_DEADZONE
}

fn default_max_velocity() -> f64 {
    DEFAULT_REFRAME_MAX_VELOCITY_PER_SEC
}

/// Normalized `[0..1]` bounding box on the oriented source frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaceBBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl FaceBBox {
    pub fn center_x(&self) -> f64 {
        (self.x + 0.5 * self.width).clamp(0.0, 1.0)
    }

    pub fn center_y(&self) -> f64 {
        (self.y + 0.5 * self.height).clamp(0.0, 1.0)
    }

    pub fn area(&self) -> f64 {
        (self.width.max(0.0) * self.height.max(0.0)).clamp(0.0, 1.0)
    }

    pub fn iou(&self, other: &Self) -> f64 {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = (self.x + self.width).min(other.x + other.width);
        let y2 = (self.y + self.height).min(other.y + other.height);
        let inter_w = (x2 - x1).max(0.0);
        let inter_h = (y2 - y1).max(0.0);
        let inter = inter_w * inter_h;
        if inter <= 0.0 {
            return 0.0;
        }
        let union = self.area() + other.area() - inter;
        if union <= 1e-9 { 0.0 } else { inter / union }
    }
}

/// Detected face with 5 normalized `[0..1]` facial landmarks:
/// `[right_eye, left_eye, nose_tip, right_mouth, left_mouth]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedFace {
    pub bbox: FaceBBox,
    pub confidence: f64,
    pub landmarks: [(f64, f64); 5],
    pub eye_line_y: f64,
}

impl DetectedFace {
    pub fn right_eye(&self) -> (f64, f64) {
        self.landmarks[0]
    }

    pub fn left_eye(&self) -> (f64, f64) {
        self.landmarks[1]
    }

    pub fn nose_tip(&self) -> (f64, f64) {
        self.landmarks[2]
    }
}

/// Single smoothed virtual-camera focus keyframe on a source clip's local clock (`time_ms`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerPanKeyframe {
    pub time_ms: u64,
    pub focus_x: f64,
    pub focus_y: f64,
}

/// How `auto_reframe_clips` composes a landscape or portrait clip onto the target canvas (`LITE-36`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReframeBackdropMode {
    /// Standard edge-to-edge full-height Fill crop (best for wide and medium shots).
    #[default]
    FullBleedCrop,
    /// Smart cinema portrait framing: keeps comfortable top/left/right headroom and shoulders
    /// around close-up speakers over a softly blurred, subtly darkened full-bleed ambient copy
    /// of the same clip (zero black bars).
    AmbientBlur,
    /// Preserves the full source frame without cropping (`Fit`).
    Fit,
}

/// Validated per-source dynamic `9:16` speaker-tracking track persisted on `Project.reframe_tracks`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceReframeTrack {
    pub source_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_deadzone")]
    pub deadzone: f64,
    #[serde(default = "default_max_velocity")]
    pub max_velocity_per_sec: f64,
    pub keyframes: Vec<SpeakerPanKeyframe>,
    #[serde(default)]
    pub backdrop_mode: ReframeBackdropMode,
    /// Foreground window height as a fraction of canvas height (`0.35..=0.92`) when
    /// `backdrop_mode == ReframeBackdropMode::AmbientBlur`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framing_height_ratio: Option<f64>,
}

impl SourceReframeTrack {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        let Some(src) = sources
            .iter()
            .find(|s| s.id.as_uuid().to_string() == self.source_id)
        else {
            return Err(ModelError::Invalid("unknown reframe track source_id"));
        };
        if !self.deadzone.is_finite() || !(0.0..=0.40).contains(&self.deadzone) {
            return Err(ModelError::Invalid(
                "reframe deadzone out of bounds (0..=0.40)",
            ));
        }
        if !self.max_velocity_per_sec.is_finite()
            || !(0.05..=3.0).contains(&self.max_velocity_per_sec)
        {
            return Err(ModelError::Invalid(
                "reframe max_velocity_per_sec out of bounds (0.05..=3.0)",
            ));
        }
        if self.keyframes.is_empty() || self.keyframes.len() > MAX_REFRAME_KEYFRAMES {
            return Err(ModelError::Invalid(
                "reframe track keyframes count out of bounds (1..=512)",
            ));
        }
        let max_ms = ((src.duration.0.max(0) as f64 * 1000.0 / FLICKS_PER_SECOND as f64).ceil()
            as u64)
            .saturating_add(1_000);
        let mut prev_ms: Option<u64> = None;
        for kf in &self.keyframes {
            if !kf.focus_x.is_finite()
                || !(0.0..=1.0).contains(&kf.focus_x)
                || !kf.focus_y.is_finite()
                || !(0.0..=1.0).contains(&kf.focus_y)
            {
                return Err(ModelError::Invalid(
                    "reframe keyframe focus out of bounds (0..=1)",
                ));
            }
            if kf.time_ms > max_ms {
                return Err(ModelError::Invalid(
                    "reframe keyframe time_ms exceeds source duration",
                ));
            }
            if let Some(prev) = prev_ms
                && kf.time_ms <= prev
            {
                return Err(ModelError::Invalid(
                    "reframe keyframes must be strictly monotonic in time_ms",
                ));
            }
            prev_ms = Some(kf.time_ms);
        }
        if let Some(ratio) = self.framing_height_ratio
            && (!ratio.is_finite() || !(0.32..=1.0).contains(&ratio))
        {
            return Err(ModelError::Invalid(
                "reframe framing_height_ratio out of bounds (0.32..=1.0)",
            ));
        }
        Ok(())
    }

    /// Evaluates piecewise-linear `(focus_x, focus_y)` at `time_ms` on the source clock.
    pub fn focus_at_ms(&self, time_ms: f64) -> (f64, f64) {
        if self.keyframes.is_empty() {
            return (0.5, 0.38);
        }
        if self.keyframes.len() == 1 || time_ms <= self.keyframes[0].time_ms as f64 {
            let first = &self.keyframes[0];
            return (first.focus_x, first.focus_y);
        }
        let last = &self.keyframes[self.keyframes.len() - 1];
        if time_ms >= last.time_ms as f64 {
            return (last.focus_x, last.focus_y);
        }
        for pair in self.keyframes.windows(2) {
            let a = &pair[0];
            let b = &pair[1];
            let t0 = a.time_ms as f64;
            let t1 = b.time_ms as f64;
            if time_ms >= t0 && time_ms <= t1 {
                let dt = (t1 - t0).max(1e-6);
                let u = ((time_ms - t0) / dt).clamp(0.0, 1.0);
                return (
                    (a.focus_x + (b.focus_x - a.focus_x) * u).clamp(0.0, 1.0),
                    (a.focus_y + (b.focus_y - a.focus_y) * u).clamp(0.0, 1.0),
                );
            }
        }
        (last.focus_x, last.focus_y)
    }

    /// Returns `true` if the virtual camera exhibits meaningful pan motion across the clip.
    pub fn is_dynamic(&self) -> bool {
        if !self.enabled || self.keyframes.len() < 2 {
            return false;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for kf in &self.keyframes {
            min_x = min_x.min(kf.focus_x);
            max_x = max_x.max(kf.focus_x);
            min_y = min_y.min(kf.focus_y);
            max_y = max_y.max(kf.focus_y);
        }
        (max_x - min_x) > 0.005 || (max_y - min_y) > 0.005
    }
}

/// Cover-frame perceptual score combining Laplacian sharpness, balanced exposure,
/// YuNet face confidence, and landmark-patch open-eyes (blink-free) scoring.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverFrameScore {
    pub time_ms: f64,
    pub sharpness: f64,
    pub exposure: f64,
    pub face_confidence: f64,
    pub eyes_open_score: f64,
    pub score: f64,
    pub reasons: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
struct StrideHeadIndices {
    stride: usize,
    cls_idx: usize,
    obj_idx: usize,
    bbox_idx: usize,
    kps_idx: usize,
}

struct LoadedYuNet {
    session: Session,
    heads: [StrideHeadIndices; 3],
}

static YUNET_SESSION: OnceLock<Result<Mutex<LoadedYuNet>, String>> = OnceLock::new();

/// Verifies the embedded `face_detection_yunet.onnx` byte size and SHA-256 digest.
pub fn verify_embedded_yunet_sha256() -> Result<String, String> {
    if YUNET_ONNX_BYTES.len() != YUNET_EXPECTED_SIZE_BYTES {
        return Err(format!(
            "Embedded YuNet size mismatch: expected {} bytes, got {}",
            YUNET_EXPECTED_SIZE_BYTES,
            YUNET_ONNX_BYTES.len()
        ));
    }
    let digest = format!("{:x}", Sha256::digest(YUNET_ONNX_BYTES));
    if !digest.eq_ignore_ascii_case(YUNET_EXPECTED_SHA256) {
        return Err(format!(
            "Embedded YuNet SHA-256 mismatch: expected {}, got {}",
            YUNET_EXPECTED_SHA256, digest
        ));
    }
    Ok(digest)
}

fn resolve_yunet_heads(session: &Session) -> Result<[StrideHeadIndices; 3], String> {
    let find_out = |name: &str| -> Result<usize, String> {
        session
            .outputs()
            .iter()
            .position(|o| o.name() == name)
            .ok_or_else(|| format!("YuNet ONNX missing expected output `{name}`"))
    };
    let build = |stride: usize| -> Result<StrideHeadIndices, String> {
        Ok(StrideHeadIndices {
            stride,
            cls_idx: find_out(&format!("cls_{stride}"))?,
            obj_idx: find_out(&format!("obj_{stride}"))?,
            bbox_idx: find_out(&format!("bbox_{stride}"))?,
            kps_idx: find_out(&format!("kps_{stride}"))?,
        })
    };
    Ok([build(8)?, build(16)?, build(32)?])
}

fn shared_yunet(extra_ort_dirs: &[&Path]) -> Result<&'static Mutex<LoadedYuNet>, String> {
    let res = YUNET_SESSION.get_or_init(|| {
        verify_embedded_yunet_sha256()?;
        let session = new_ort_session_from_bytes(YUNET_ONNX_BYTES, extra_ort_dirs, 2)?;
        let heads = resolve_yunet_heads(&session)?;
        Ok(Mutex::new(LoadedYuNet { session, heads }))
    });
    match res {
        Ok(mutex) => Ok(mutex),
        Err(e) => Err(e.clone()),
    }
}

/// Letterboxes an arbitrary `(width × height)` `RGB24` buffer into a `640×640` planar `BGR`
/// `f32` (`[1, 3, 640, 640]`, `0.0..=255.0`) input tensor using bilinear interpolation.
fn letterbox_rgb24_to_yunet_bgr(rgb: &[u8], width: u32, height: u32) -> (Vec<f32>, usize, usize) {
    let src_w = width.max(1) as usize;
    let src_h = height.max(1) as usize;
    let scale =
        (YUNET_INPUT_SIZE as f32 / src_w as f32).min(YUNET_INPUT_SIZE as f32 / src_h as f32);
    let new_w = ((src_w as f32 * scale).round() as usize).clamp(1, YUNET_INPUT_SIZE);
    let new_h = ((src_h as f32 * scale).round() as usize).clamp(1, YUNET_INPUT_SIZE);

    let plane = YUNET_INPUT_SIZE * YUNET_INPUT_SIZE;
    let mut bgr = vec![0.0_f32; 3 * plane];

    let inv_scale_x = src_w as f32 / new_w as f32;
    let inv_scale_y = src_h as f32 / new_h as f32;

    for dy in 0..new_h {
        let sy = ((dy as f32 + 0.5) * inv_scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let wy = sy - y0 as f32;
        for dx in 0..new_w {
            let sx = ((dx as f32 + 0.5) * inv_scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let wx = sx - x0 as f32;

            let i00 = (y0 * src_w + x0) * 3;
            let i01 = (y0 * src_w + x1) * 3;
            let i10 = (y1 * src_w + x0) * 3;
            let i11 = (y1 * src_w + x1) * 3;

            let interp_c = |c: usize| -> f32 {
                let top = (rgb[i00 + c] as f32) * (1.0 - wx) + (rgb[i01 + c] as f32) * wx;
                let bot = (rgb[i10 + c] as f32) * (1.0 - wx) + (rgb[i11 + c] as f32) * wx;
                top * (1.0 - wy) + bot * wy
            };

            let r = interp_c(0);
            let g = interp_c(1);
            let b = interp_c(2);

            let dst_idx = dy * YUNET_INPUT_SIZE + dx;
            bgr[dst_idx] = b;
            bgr[plane + dst_idx] = g;
            bgr[2 * plane + dst_idx] = r;
        }
    }

    (bgr, new_w, new_h)
}

/// Runs cross-platform `YuNet` ONNX face + 5-landmark detection on an `RGB24` frame.
pub fn detect_faces_rgb24(
    rgb: &[u8],
    width: u32,
    height: u32,
    score_threshold: f32,
    extra_ort_dirs: &[&Path],
) -> Result<Vec<DetectedFace>, String> {
    let expected_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    if width < 4 || height < 4 || rgb.len() < expected_bytes {
        return Err(format!(
            "Invalid RGB24 frame ({width}x{height}, {} bytes)",
            rgb.len()
        ));
    }
    let thresh = score_threshold.clamp(0.10, 0.99);
    let (bgr, new_w, new_h) = letterbox_rgb24_to_yunet_bgr(&rgb[..expected_bytes], width, height);

    let mutex = shared_yunet(extra_ort_dirs)?;
    let mut guard = mutex
        .lock()
        .map_err(|_| "YuNet ONNX session mutex poisoned".to_owned())?;
    let heads = guard.heads;

    let input_tensor = Tensor::from_array(([1_usize, 3, YUNET_INPUT_SIZE, YUNET_INPUT_SIZE], bgr))
        .map_err(|e| format!("Failed creating YuNet input tensor: {e}"))?;
    let outputs = guard
        .session
        .run([SessionInputValue::from(input_tensor)])
        .map_err(|e| format!("YuNet ONNX inference failed: {e}"))?;

    let mut raw_faces: Vec<DetectedFace> = Vec::new();
    let inv_w = 1.0 / (new_w as f32);
    let inv_h = 1.0 / (new_h as f32);

    for head in heads {
        let s = head.stride;
        let grid = YUNET_INPUT_SIZE / s;
        let expected_anchors = grid * grid;

        let (_, cls_data) = outputs[head.cls_idx]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("YuNet cls_{s} extract error: {e}"))?;
        let (_, obj_data) = outputs[head.obj_idx]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("YuNet obj_{s} extract error: {e}"))?;
        let (_, bbox_data) = outputs[head.bbox_idx]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("YuNet bbox_{s} extract error: {e}"))?;
        let (_, kps_data) = outputs[head.kps_idx]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("YuNet kps_{s} extract error: {e}"))?;

        if cls_data.len() < expected_anchors
            || obj_data.len() < expected_anchors
            || bbox_data.len() < expected_anchors * 4
            || kps_data.len() < expected_anchors * 10
        {
            continue;
        }

        for row in 0..grid {
            for col in 0..grid {
                let idx = row * grid + col;
                let cls = cls_data[idx];
                let obj = obj_data[idx];
                if !cls.is_finite() || !obj.is_finite() {
                    continue;
                }
                let score = (cls.clamp(0.0, 1.0) * obj.clamp(0.0, 1.0)).sqrt();
                if score < thresh {
                    continue;
                }

                let b_base = idx * 4;
                let dx = bbox_data[b_base];
                let dy = bbox_data[b_base + 1];
                let dw = bbox_data[b_base + 2].clamp(-10.0, 10.0);
                let dh = bbox_data[b_base + 3].clamp(-10.0, 10.0);
                if !dx.is_finite() || !dy.is_finite() || !dw.is_finite() || !dh.is_finite() {
                    continue;
                }

                let sf = s as f32;
                let cx = (col as f32 + dx) * sf;
                let cy = (row as f32 + dy) * sf;
                let bw = dw.exp() * sf;
                let bh = dh.exp() * sf;

                let x1 = ((cx - 0.5 * bw) * inv_w).clamp(0.0, 1.0);
                let y1 = ((cy - 0.5 * bh) * inv_h).clamp(0.0, 1.0);
                let x2 = ((cx + 0.5 * bw) * inv_w).clamp(0.0, 1.0);
                let y2 = ((cy + 0.5 * bh) * inv_h).clamp(0.0, 1.0);
                let norm_w = (x2 - x1).max(0.0);
                let norm_h = (y2 - y1).max(0.0);
                if norm_w < 0.015 || norm_h < 0.015 {
                    continue;
                }

                let k_base = idx * 10;
                let mut landmarks = [(0.5_f64, 0.5_f64); 5];
                for (k, slot) in landmarks.iter_mut().enumerate() {
                    let kx = kps_data[k_base + 2 * k];
                    let ky = kps_data[k_base + 2 * k + 1];
                    let lx = if kx.is_finite() {
                        (((col as f32 + kx) * sf) * inv_w).clamp(0.0, 1.0) as f64
                    } else {
                        ((x1 + x2) * 0.5) as f64
                    };
                    let ly = if ky.is_finite() {
                        (((row as f32 + ky) * sf) * inv_h).clamp(0.0, 1.0) as f64
                    } else {
                        (y1 + 0.38 * norm_h) as f64
                    };
                    *slot = (lx, ly);
                }

                let eye_line_y = (0.5 * (landmarks[0].1 + landmarks[1].1)).clamp(0.0, 1.0);
                raw_faces.push(DetectedFace {
                    bbox: FaceBBox {
                        x: x1 as f64,
                        y: y1 as f64,
                        width: norm_w as f64,
                        height: norm_h as f64,
                    },
                    confidence: score as f64,
                    landmarks,
                    eye_line_y,
                });
            }
        }
    }

    raw_faces.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    let mut kept: Vec<DetectedFace> = Vec::new();
    for cand in raw_faces {
        if kept
            .iter()
            .all(|existing| existing.bbox.iou(&cand.bbox) <= f64::from(DEFAULT_NMS_IOU_THRESHOLD))
        {
            kept.push(cand);
            if kept.len() >= 16 {
                break;
            }
        }
    }
    Ok(kept)
}

/// Selects the primary foreground speaker face from a frame's detections,
/// balancing confidence with square-root bounding-box prominence.
pub fn select_primary_speaker_face(faces: &[DetectedFace]) -> Option<&DetectedFace> {
    faces.iter().max_by(|a, b| {
        let sa = a.confidence * (a.bbox.area().sqrt() + 0.12);
        let sb = b.confidence * (b.bbox.area().sqrt() + 0.12);
        sa.total_cmp(&sb)
    })
}

/// Converts a normalized focus coordinate (`0.0..=1.0`, `0.5 = center`) into `SourceFraming`'s
/// `Fill`-mode crop bias `offset` (`-1.0..=1.0`) so `focus` lands dead-center in the output canvas
/// without ever introducing black bars.
pub fn focus_to_fill_offset(focus: f64, scaled_edge: u32, canvas_edge: u32) -> f64 {
    let extra = scaled_edge.saturating_sub(canvas_edge);
    if extra == 0 || !focus.is_finite() {
        return 0.0;
    }
    let f = focus.clamp(0.0, 1.0);
    let ideal_crop =
        (f * f64::from(scaled_edge) - 0.5 * f64::from(canvas_edge)).clamp(0.0, f64::from(extra));
    ((2.0 * ideal_crop / f64::from(extra)) - 1.0).clamp(-1.0, 1.0)
}

fn median3(a: f64, b: f64, c: f64) -> f64 {
    let mut v = [a, b, c];
    v.sort_by(f64::total_cmp);
    v[1]
}

/// Computes deadzone-stabilized, velocity-bounded speaker pan keyframes from raw
/// `(time_ms, Option<(focus_x, focus_y)>)` frame observations.
///
/// - Brief face dropouts hold the last known speaker focus (no sudden snap to `0.5`).
/// - Median-3 prefilter rejects single-sample outliers.
/// - Deadzone hysteresis (`deadzone`, default `4.5%` of frame width) locks the virtual tripod
///   during natural speaking micro-movements while smoothly panning at `<= max_velocity_per_sec`
///   when the speaker genuinely shifts across a `16:9` frame.
pub fn smooth_speaker_pan_keyframes(
    samples: &[(u64, Option<(f64, f64)>)],
    default_focus_y: f64,
    deadzone: f64,
    max_velocity_per_sec: f64,
) -> Vec<SpeakerPanKeyframe> {
    if samples.is_empty() {
        return vec![SpeakerPanKeyframe {
            time_ms: 0,
            focus_x: 0.5,
            focus_y: default_focus_y.clamp(0.0, 1.0),
        }];
    }

    let dz_x = deadzone.clamp(0.0, 0.40);
    let dz_y = (dz_x * 1.25).clamp(0.0, 0.40);
    let vel_x = max_velocity_per_sec.clamp(0.05, 3.0);
    let vel_y = (vel_x * 0.65).clamp(0.05, 3.0);

    // Seed initial focus from the first detected face (so the opening frame starts already centered on the speaker!).
    let initial = samples
        .iter()
        .find_map(|(_, obs)| *obs)
        .unwrap_or((0.5, default_focus_y.clamp(0.0, 1.0)));

    let mut filled: Vec<(u64, f64, f64)> = Vec::with_capacity(samples.len());
    let mut last_fx = initial.0.clamp(0.0, 1.0);
    let mut last_fy = initial.1.clamp(0.0, 1.0);
    for &(t_ms, obs) in samples {
        if let Some((fx, fy)) = obs
            && fx.is_finite()
            && fy.is_finite()
        {
            last_fx = fx.clamp(0.0, 1.0);
            last_fy = fy.clamp(0.0, 1.0);
        }
        if let Some(prev) = filled.last_mut()
            && prev.0 == t_ms
        {
            prev.1 = last_fx;
            prev.2 = last_fy;
        } else if filled.last().is_none_or(|p| t_ms > p.0) {
            filled.push((t_ms, last_fx, last_fy));
        }
    }

    // Median-3 outlier filter when >= 3 observations exist.
    let mut despiked = filled.clone();
    if filled.len() >= 3 {
        for i in 1..(filled.len() - 1) {
            despiked[i].1 = median3(filled[i - 1].1, filled[i].1, filled[i + 1].1);
            despiked[i].2 = median3(filled[i - 1].2, filled[i].2, filled[i + 1].2);
        }
    }

    let mut cam_x = despiked[0].1;
    let mut cam_y = despiked[0].2;
    let mut prev_ms = despiked[0].0;

    let mut raw_kfs: Vec<SpeakerPanKeyframe> = Vec::with_capacity(despiked.len());
    raw_kfs.push(SpeakerPanKeyframe {
        time_ms: prev_ms,
        focus_x: (cam_x * 10_000.0).round() / 10_000.0,
        focus_y: (cam_y * 10_000.0).round() / 10_000.0,
    });

    for &(t_ms, target_x, target_y) in despiked.iter().skip(1) {
        let dt_sec = ((t_ms.saturating_sub(prev_ms)) as f64 / 1000.0).max(0.01);
        let dx = target_x - cam_x;
        if dx.abs() > dz_x {
            let desired_step = dx - dx.signum() * (dz_x * 0.35);
            let max_step = vel_x * dt_sec;
            cam_x = (cam_x + desired_step.clamp(-max_step, max_step)).clamp(0.0, 1.0);
        }
        let dy = target_y - cam_y;
        if dy.abs() > dz_y {
            let desired_step = dy - dy.signum() * (dz_y * 0.35);
            let max_step = vel_y * dt_sec;
            cam_y = (cam_y + desired_step.clamp(-max_step, max_step)).clamp(0.0, 1.0);
        }
        prev_ms = t_ms;
        raw_kfs.push(SpeakerPanKeyframe {
            time_ms: t_ms,
            focus_x: (cam_x * 10_000.0).round() / 10_000.0,
            focus_y: (cam_y * 10_000.0).round() / 10_000.0,
        });
    }

    // Compact collinear/stationary interior keyframes while keeping exact corner points.
    if raw_kfs.len() <= 2 {
        return raw_kfs;
    }
    let mut compact: Vec<SpeakerPanKeyframe> = Vec::with_capacity(raw_kfs.len());
    compact.push(raw_kfs[0].clone());
    for i in 1..(raw_kfs.len() - 1) {
        let prev = compact.last().expect("non-empty");
        let curr = &raw_kfs[i];
        let next = &raw_kfs[i + 1];
        let total_dt = (next.time_ms - prev.time_ms) as f64;
        if total_dt > 0.0 {
            let u = (curr.time_ms - prev.time_ms) as f64 / total_dt;
            let interp_x = prev.focus_x + (next.focus_x - prev.focus_x) * u;
            let interp_y = prev.focus_y + (next.focus_y - prev.focus_y) * u;
            if (curr.focus_x - interp_x).abs() <= 0.0015
                && (curr.focus_y - interp_y).abs() <= 0.0015
            {
                continue;
            }
        }
        compact.push(curr.clone());
    }
    compact.push(raw_kfs[raw_kfs.len() - 1].clone());
    if compact.len() > MAX_REFRAME_KEYFRAMES {
        compact.truncate(MAX_REFRAME_KEYFRAMES);
    }
    compact
}

/// Parses one or more concatenated binary `P6` PPM frames from an FFmpeg `image2pipe` stream.
pub fn parse_ppm_frames(stream: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos + 7 < stream.len() {
        if &stream[pos..pos + 2] != b"P6" {
            break;
        }
        pos += 2;
        let mut nums = [0usize; 3];
        let mut count = 0usize;
        while pos < stream.len() && count < 3 {
            while pos < stream.len() && stream[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < stream.len() && stream[pos] == b'#' {
                while pos < stream.len() && stream[pos] != b'\n' {
                    pos += 1;
                }
                continue;
            }
            let start = pos;
            while pos < stream.len() && stream[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == start {
                break;
            }
            let Ok(s) = std::str::from_utf8(&stream[start..pos]) else {
                break;
            };
            let Ok(val) = s.parse::<usize>() else {
                break;
            };
            nums[count] = val;
            count += 1;
        }
        if count < 3 || pos >= stream.len() || nums[2] != 255 {
            break;
        }
        // Single ASCII whitespace byte after maxval (`255\n`)
        if stream[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let w = nums[0];
        let h = nums[1];
        let byte_len = w.saturating_mul(h).saturating_mul(3);
        if w < 4 || h < 4 || pos + byte_len > stream.len() {
            break;
        }
        frames.push((w as u32, h as u32, stream[pos..pos + byte_len].to_vec()));
        pos += byte_len;
    }
    frames
}

fn rotation_override_vf_prefix(rotation_override: u16) -> &'static str {
    match rotation_override % 360 {
        90 => "transpose=1,",
        180 => "hflip,vflip,",
        270 => "transpose=2,",
        _ => "",
    }
}

/// Decodes a single frame at `time_ms` from `media_path` as `RGB24` (`max_edge` <= 640) via FFmpeg,
/// applying `rotation_override` (`90`/`180`/`270`) in the same order as `movie_video_slice`.
pub fn sample_video_frame_rgb24(
    ffmpeg: &Path,
    media_path: &Path,
    time_ms: f64,
    max_edge: u32,
    rotation_override: u16,
) -> Option<(u32, u32, Vec<u8>)> {
    if !media_path.is_file() {
        return None;
    }
    let edge = max_edge.clamp(64, 1280);
    if media_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "ppm"
            )
        })
        && let Ok(mut img) = image::open(media_path)
    {
        img = match rotation_override % 360 {
            90 => img.rotate90(),
            180 => img.rotate180(),
            270 => img.rotate270(),
            _ => img,
        };
        if img.width() > edge || img.height() > edge {
            img = img.resize(edge, edge, image::imageops::FilterType::Triangle);
        }
        let rgb = img.to_rgb8();
        return Some((rgb.width(), rgb.height(), rgb.into_raw()));
    }
    let rot = rotation_override_vf_prefix(rotation_override);
    let scale_vf =
        format!("{rot}scale='if(gte(iw,ih),min({edge},iw),-2)':'if(gte(iw,ih),-2,min({edge},ih))'");
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-protocol_whitelist", "file,pipe"]);
    if time_ms > 0.5 {
        cmd.args(["-ss", &format!("{:.3}", time_ms / 1000.0)]);
    }
    let out = cmd
        .arg("-i")
        .arg(media_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &scale_vf,
            "-f",
            "image2pipe",
            "-vcodec",
            "ppm",
            "-",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_ppm_frames(&out.stdout).into_iter().next()
}

/// Batch-samples uniform frames across `media_path` in a single FFmpeg invocation,
/// applying `rotation_override` (`90`/`180`/`270`) before scaling.
pub fn sample_video_uniform_rgb24(
    ffmpeg: &Path,
    media_path: &Path,
    interval_ms: u64,
    max_frames: usize,
    max_edge: u32,
    rotation_override: u16,
) -> Vec<(u64, u32, u32, Vec<u8>)> {
    if !media_path.is_file() {
        return Vec::new();
    }
    let step_ms = interval_ms.clamp(250, 10_000);
    let cap = max_frames.clamp(1, MAX_REFRAME_KEYFRAMES);
    let edge = max_edge.clamp(64, 1280);
    let rot = rotation_override_vf_prefix(rotation_override);
    let vf = format!(
        "fps=fps=1000/{step_ms}:round=near,{rot}scale='if(gte(iw,ih),min({edge},iw),-2)':'if(gte(iw,ih),-2,min({edge},ih))'"
    );
    let Ok(out) = Command::new(ffmpeg)
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-i"])
        .arg(media_path)
        .args([
            "-frames:v",
            &cap.to_string(),
            "-vf",
            &vf,
            "-f",
            "image2pipe",
            "-vcodec",
            "ppm",
            "-",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() && out.stdout.is_empty() {
        return Vec::new();
    }
    parse_ppm_frames(&out.stdout)
        .into_iter()
        .enumerate()
        .map(|(idx, (w, h, rgb))| ((idx as u64) * step_ms, w, h, rgb))
        .collect()
}

/// Summary of running `YuNet` across a video clip's sampled frames.
#[derive(Clone, Debug)]
pub struct VideoFaceAnalysis {
    pub sampled_frames: usize,
    pub detected_frames: usize,
    pub median_face_box: Option<FaceBBox>,
    pub median_eye_line_y: Option<f64>,
    pub subject_box: FaceBBox,
    pub recommended_focus_x: f64,
    pub recommended_focus_y: f64,
    pub pan_keyframes: Vec<SpeakerPanKeyframe>,
}

fn median_f64(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some(0.5 * (values[mid - 1] + values[mid]))
    }
}

/// Runs cross-platform `YuNet` ONNX across uniformly sampled video frames to produce
/// median framing boxes, eye-line height, and deadzone-smoothed dynamic pan keyframes.
#[allow(clippy::too_many_arguments)]
pub fn analyze_video_faces(
    ffmpeg: &Path,
    media_path: &Path,
    is_portrait: bool,
    rotation_override: u16,
    interval_ms: u64,
    deadzone: f64,
    max_velocity_per_sec: f64,
    extra_ort_dirs: &[&Path],
) -> Result<VideoFaceAnalysis, String> {
    // Verify YuNet loads before spawning FFmpeg so missing ORT fails fast and cleanly.
    let _ = shared_yunet(extra_ort_dirs)?;

    let frames =
        sample_video_uniform_rgb24(ffmpeg, media_path, interval_ms, 240, 640, rotation_override);
    if frames.is_empty() {
        return Err(format!(
            "FFmpeg decoded 0 frames from `{}`",
            media_path.display()
        ));
    }

    let default_fy = if is_portrait { 0.38 } else { 0.42 };
    let mut raw_focus_samples: Vec<(u64, Option<(f64, f64)>)> = Vec::with_capacity(frames.len());
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut ws = Vec::new();
    let mut hs = Vec::new();
    let mut eye_ys = Vec::new();
    let mut focus_xs = Vec::new();
    let mut focus_ys = Vec::new();

    for (t_ms, w, h, rgb) in &frames {
        let faces = detect_faces_rgb24(rgb, *w, *h, DEFAULT_SCORE_THRESHOLD, extra_ort_dirs)?;
        if let Some(primary) = select_primary_speaker_face(&faces) {
            let fx = primary.bbox.center_x();
            let fy = primary.eye_line_y.clamp(0.0, 1.0);
            xs.push(primary.bbox.x);
            ys.push(primary.bbox.y);
            ws.push(primary.bbox.width);
            hs.push(primary.bbox.height);
            eye_ys.push(primary.eye_line_y);
            focus_xs.push(fx);
            focus_ys.push(fy);
            raw_focus_samples.push((*t_ms, Some((fx, fy))));
        } else {
            raw_focus_samples.push((*t_ms, None));
        }
    }

    let pan_keyframes = smooth_speaker_pan_keyframes(
        &raw_focus_samples,
        default_fy,
        deadzone,
        max_velocity_per_sec,
    );

    if let (Some(mx), Some(my), Some(mw), Some(mh), Some(meye), Some(mfx), Some(mfy)) = (
        median_f64(&mut xs),
        median_f64(&mut ys),
        median_f64(&mut ws),
        median_f64(&mut hs),
        median_f64(&mut eye_ys),
        median_f64(&mut focus_xs),
        median_f64(&mut focus_ys),
    ) {
        let face_box = FaceBBox {
            x: mx.clamp(0.0, 1.0),
            y: my.clamp(0.0, 1.0),
            width: mw.clamp(0.02, 1.0 - mx.clamp(0.0, 0.98)),
            height: mh.clamp(0.02, 1.0 - my.clamp(0.0, 0.98)),
        };
        // Torso + head subject envelope anchored on the detected face box.
        let sub_w = (face_box.width * 2.4).clamp(0.24, 0.86);
        let sub_x = (face_box.center_x() - 0.5 * sub_w).clamp(0.0, 1.0 - sub_w);
        let sub_y = (face_box.y - 0.15 * face_box.height).clamp(0.0, 0.85);
        let sub_h = (1.0 - sub_y).clamp(0.25, 1.0 - sub_y);
        let subject_box = FaceBBox {
            x: sub_x,
            y: sub_y,
            width: sub_w,
            height: sub_h,
        };
        Ok(VideoFaceAnalysis {
            sampled_frames: frames.len(),
            detected_frames: focus_xs.len(),
            median_face_box: Some(face_box),
            median_eye_line_y: Some(meye.clamp(0.0, 1.0)),
            subject_box,
            recommended_focus_x: mfx.clamp(0.0, 1.0),
            recommended_focus_y: mfy.clamp(0.0, 1.0),
            pan_keyframes,
        })
    } else {
        let subject_box = FaceBBox {
            x: if is_portrait { 0.22 } else { 0.30 },
            y: if is_portrait { 0.22 } else { 0.18 },
            width: if is_portrait { 0.56 } else { 0.40 },
            height: if is_portrait { 0.68 } else { 0.74 },
        };
        Ok(VideoFaceAnalysis {
            sampled_frames: frames.len(),
            detected_frames: 0,
            median_face_box: None,
            median_eye_line_y: None,
            subject_box,
            recommended_focus_x: 0.5,
            recommended_focus_y: default_fy,
            pan_keyframes,
        })
    }
}

fn score_single_eye_openness(
    luma: &[f64],
    w: usize,
    h: usize,
    eye_center_norm: (f64, f64),
    inter_eye_px: f64,
) -> f64 {
    let cx = (eye_center_norm.0 * w as f64).round() as isize;
    let cy = (eye_center_norm.1 * h as f64).round() as isize;
    // Tight palpebral-fissure box (`0.18w × 0.115h` of inter-ocular distance) so eyebrows
    // above the orbital rim never enter the eye-aperture measurement.
    let half_w = ((inter_eye_px * 0.19).round() as isize).clamp(4, (w as isize / 4).max(4));
    let half_h = ((inter_eye_px * 0.11).round() as isize).clamp(3, (h as isize / 5).max(3));

    let x0 = (cx - half_w).clamp(0, w as isize - 1) as usize;
    let x1 = (cx + half_w).clamp(0, w as isize - 1) as usize;
    let y0 = (cy - half_h).clamp(0, h as isize - 1) as usize;
    let y1 = (cy + half_h).clamp(0, h as isize - 1) as usize;
    if x1 <= x0 + 3 || y1 <= y0 + 2 {
        return 0.5;
    }

    let box_h = (y1 - y0 + 1) as f64;
    let hw_f = (half_w as f64).max(1.0);
    let hh_f = (half_h as f64).max(1.0);

    // Compare central iris/pupil disk (`|dx| <= 0.45*half_w`, `|dy| <= 0.75*half_h`) against
    // flanking left/right sclera corners (`0.52*half_w <= |dx| <= 0.95*half_w`, `|dy| <= 0.55*half_h`).
    // In an open eye across any skin tone, bright sclera flanks a darker round iris disk;
    // in a closed/blinking eye, eyelid skin + horizontal lash line span center and sides equally.
    let mut iris_vals = Vec::new();
    let mut sclera_vals = Vec::new();
    let mut lid_skin_vals = Vec::new();

    for py in y0..=y1 {
        let dy_norm = ((py as isize - cy) as f64).abs() / hh_f;
        for px in x0..=x1 {
            let dx_norm = ((px as isize - cx) as f64).abs() / hw_f;
            let v = luma[py * w + px];
            if py == y0 || py == y1 {
                lid_skin_vals.push(v);
            }
            if dx_norm <= 0.46 && dy_norm <= 0.78 {
                iris_vals.push(v);
            } else if (0.52..=0.96).contains(&dx_norm) && dy_norm <= 0.58 {
                sclera_vals.push(v);
            }
        }
    }

    if iris_vals.is_empty() || sclera_vals.is_empty() {
        return 0.5;
    }
    iris_vals.sort_by(f64::total_cmp);
    sclera_vals.sort_by(f64::total_cmp);
    lid_skin_vals.sort_by(f64::total_cmp);

    // Lower-quartile of central iris (pupil/iris core) vs upper-quartile of flanking sclera.
    let iris_dark = iris_vals[(iris_vals.len() * 30 / 100).min(iris_vals.len() - 1)];
    let sclera_bright = sclera_vals[(sclera_vals.len() * 75 / 100).min(sclera_vals.len() - 1)];
    let skin_median = lid_skin_vals
        .get(lid_skin_vals.len() / 2)
        .copied()
        .unwrap_or(sclera_bright);

    let sclera_minus_iris = (sclera_bright - iris_dark).max(0.0);
    let horiz_contrast_factor = ((sclera_minus_iris - 14.0) / 48.0).clamp(0.0, 1.0);

    // Measure vertical height of the dark iris core across central columns (`|dx| <= 0.38*half_w`):
    // an open iris spans >= 40% of the palpebral height, whereas a closed lash crease is thin.
    let dark_thresh = (0.5 * (sclera_bright.max(skin_median) + iris_dark)).min(skin_median - 10.0);
    let mut col_fills = Vec::new();
    for px in x0..=x1 {
        let dx_norm = ((px as isize - cx) as f64).abs() / hw_f;
        if dx_norm <= 0.38 {
            let dark_rows = (y0..=y1)
                .filter(|&py| luma[py * w + px] <= dark_thresh)
                .count();
            col_fills.push(dark_rows as f64 / box_h);
        }
    }
    let mean_vert_fill = if col_fills.is_empty() {
        0.0
    } else {
        col_fills.iter().sum::<f64>() / col_fills.len() as f64
    };
    let vert_open_factor = ((mean_vert_fill - 0.18) / 0.32).clamp(0.0, 1.0);

    (0.08
        + 0.92
            * (0.60 * horiz_contrast_factor + 0.40 * vert_open_factor)
            * horiz_contrast_factor.sqrt())
    .clamp(0.05, 1.0)
}

/// Scores an `RGB24` frame for thumbnail/cover suitability using Laplacian sharpness,
/// balanced exposure, `YuNet` face confidence, and open-eyes (blink-free) landmark analysis.
pub fn score_cover_frame_rgb24(
    rgb: &[u8],
    width: u32,
    height: u32,
    time_ms: f64,
    extra_ort_dirs: &[&Path],
) -> CoverFrameScore {
    let w = width as usize;
    let h = height as usize;
    let expected = w.saturating_mul(h).saturating_mul(3);
    if w < 8 || h < 8 || rgb.len() < expected {
        return CoverFrameScore {
            time_ms,
            sharpness: 0.5,
            exposure: 0.5,
            face_confidence: 0.0,
            eyes_open_score: 0.5,
            score: 0.5,
            reasons: Vec::new(),
        };
    }

    let mut luma = Vec::with_capacity(w * h);
    let mut luma_sum = 0.0;
    for px in rgb[..expected].as_chunks::<3>().0 {
        let y = 0.299 * f64::from(px[0]) + 0.587 * f64::from(px[1]) + 0.114 * f64::from(px[2]);
        luma_sum += y / 255.0;
        luma.push(y);
    }
    let mean_luma = luma_sum / (w * h) as f64;
    let exposure = (1.0 - (mean_luma - 0.52).abs() * 2.1).clamp(0.0, 1.0);

    let faces = detect_faces_rgb24(rgb, width, height, 0.45, extra_ort_dirs).unwrap_or_default();
    let primary_face = select_primary_speaker_face(&faces);

    // Compute Laplacian sharpness across full frame (or weighted toward face ROI if a speaker is present).
    let laplacian_region = |x0: usize, y0: usize, x1: usize, y1: usize| -> f64 {
        let rx0 = x0.clamp(1, w - 2);
        let ry0 = y0.clamp(1, h - 2);
        let rx1 = x1.clamp(rx0, w - 2);
        let ry1 = y1.clamp(ry0, h - 2);
        let cnt = ((rx1 - rx0 + 1) * (ry1 - ry0 + 1)) as f64;
        if cnt < 4.0 {
            return 0.5;
        }
        let mut sum = 0.0;
        let mut sq = 0.0;
        for y in ry0..=ry1 {
            for x in rx0..=rx1 {
                let lap = 4.0 * luma[y * w + x]
                    - luma[(y - 1) * w + x]
                    - luma[(y + 1) * w + x]
                    - luma[y * w + (x - 1)]
                    - luma[y * w + (x + 1)];
                sum += lap;
                sq += lap * lap;
            }
        }
        let mean = sum / cnt;
        let var = (sq / cnt - mean * mean).max(0.0);
        (var / 650.0).clamp(0.0, 1.0)
    };

    let full_sharpness = laplacian_region(1, 1, w - 2, h - 2);
    let mut reasons = Vec::new();

    let (sharpness, face_confidence, eyes_open_score, score) = if let Some(face) = primary_face {
        let fx0 = (face.bbox.x * w as f64).floor() as usize;
        let fy0 = (face.bbox.y * h as f64).floor() as usize;
        let fx1 = ((face.bbox.x + face.bbox.width) * w as f64).ceil() as usize;
        let fy1 = ((face.bbox.y + face.bbox.height) * h as f64).ceil() as usize;
        let face_sharpness = laplacian_region(fx0, fy0, fx1, fy1);
        let combined_sharp = (0.65 * face_sharpness + 0.35 * full_sharpness).clamp(0.0, 1.0);

        let re = face.right_eye();
        let le = face.left_eye();
        let inter_eye_px = (((le.0 - re.0) * w as f64).hypot((le.1 - re.1) * h as f64)).max(8.0);
        let r_open = score_single_eye_openness(&luma, w, h, re, inter_eye_px);
        let l_open = score_single_eye_openness(&luma, w, h, le, inter_eye_px);
        let eyes_open = (0.5 * (r_open + l_open)).clamp(0.0, 1.0);

        if combined_sharp >= 0.40 {
            reasons.push("sharp_focus".into());
        }
        if exposure >= 0.60 {
            reasons.push("balanced_exposure".into());
        }
        if face.confidence >= 0.55 {
            reasons.push("clear_speaker_face".into());
        }
        if eyes_open >= 0.55 {
            reasons.push("eyes_open".into());
        } else if eyes_open < 0.35 {
            reasons.push("blink_detected".into());
        }

        let mut raw_score =
            0.28 * combined_sharp + 0.16 * exposure + 0.24 * face.confidence + 0.32 * eyes_open;
        if eyes_open < 0.35 {
            raw_score *= 0.68;
        }
        (
            combined_sharp,
            face.confidence,
            eyes_open,
            raw_score.clamp(0.0, 1.0),
        )
    } else {
        if full_sharpness >= 0.45 {
            reasons.push("sharp_focus".into());
        }
        if exposure >= 0.65 {
            reasons.push("balanced_exposure".into());
        }
        let raw_score = (0.65 * full_sharpness + 0.35 * exposure).clamp(0.0, 1.0);
        (full_sharpness, 0.0, 0.5, raw_score)
    };

    CoverFrameScore {
        time_ms,
        sharpness,
        exposure,
        face_confidence,
        eyes_open_score,
        score,
        reasons,
    }
}

/// Batch-scores candidate timestamps (ms) on `media_path` for `find_best_cover_frame`.
pub fn score_video_cover_frames(
    ffmpeg: &Path,
    media_path: &Path,
    timestamps_ms: &[f64],
    rotation_override: u16,
    extra_ort_dirs: &[&Path],
) -> Vec<CoverFrameScore> {
    let mut results = Vec::with_capacity(timestamps_ms.len());
    for &t_ms in timestamps_ms {
        if let Some((w, h, rgb)) =
            sample_video_frame_rgb24(ffmpeg, media_path, t_ms, 512, rotation_override)
        {
            results.push(score_cover_frame_rgb24(&rgb, w, h, t_ms, extra_ort_dirs));
        }
    }
    results
}
