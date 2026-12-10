//! Cross-platform ONNX speaker/person segmentation (`GFX-09` `behind_subject` & `CRE-13` `cap.depth_hero`).
//!
//! Provides cross-OS (`macOS`, `Windows`, `Linux`) foreground speaker alpha matting via:
//! 1. **Dynamic `ort` ONNX Runtime Person Segmentation (`MattingBackend::OnnxSegmentation`):**
//!    Supports Apache-2.0 `MediaPipe Selfie Segmentation` (`NHWC` `[1, H, W, 3]`) and `MODNet` /
//!    `PP-HumanSeg` (`NCHW` `[1, 3, H, W]`) float32 `[0..1]` ONNX models loaded from explicit path,
//!    `UGLI_MATTING_MODEL_PATH`, or `<app_data_dir>/models/matting/selfie_segmentation.onnx`.
//! 2. **Zero-Download Offline `YuNet`-Guided Portrait Silhouette Matte (`MattingBackend::YuNetGuidedPortraitMatte`):**
//!    Uses Ugli's embedded `232.6 KB` `YuNet` ONNX face + 5-landmark detector (`core/src/media/face_onnx.rs`)
//!    combined with local color-coherence spatial refinement and soft edge feathering so `behind_subject: true`
//!    and `cap.depth_hero` work out-of-the-box offline on day 1 across macOS, Windows, and Linux.

use crate::{
    media::face_onnx::{
        DEFAULT_SCORE_THRESHOLD, FaceBBox, detect_faces_rgb24, select_primary_speaker_face,
    },
    onnx_runtime::new_ort_session_from_file,
    render::lottie_svg::RasterizedVectorFrame,
    settings::paths::OsPaths,
};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MattingBackend {
    OnnxSegmentation,
    YuNetGuidedPortraitMatte,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersonMatteResult {
    pub width: u32,
    pub height: u32,
    /// Per-pixel foreground speaker opacity (`0..=255`, length `width * height`).
    pub alpha_mask: Vec<u8>,
    /// Fraction of pixels (`0.0..=1.0`) with foreground alpha `>= 128`.
    pub foreground_coverage_ratio: f64,
    /// Bounding box (`[0..1]` normalized) of the segmented foreground subject, if present.
    pub subject_bbox: Option<FaceBBox>,
    /// Detected face bounding box (`[0..1]` normalized), when a talking head was detected.
    pub face_bbox: Option<FaceBBox>,
    pub backend: MattingBackend,
}

/// Resolves an installed local ONNX person-matting model file if available.
pub fn resolve_matting_onnx_path(explicit_model: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit_model
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    if let Ok(env_p) = std::env::var("UGLI_MATTING_MODEL_PATH") {
        let p = PathBuf::from(env_p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(res_dir) = std::env::var("UGLI_RESOURCES_DIR") {
        let base = PathBuf::from(res_dir.trim());
        for cand in [
            base.join("models/matting/selfie_segmentation.onnx"),
            base.join("models/matting/modnet_portrait.onnx"),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(6) {
            for rel in [
                "Resources/models/matting/selfie_segmentation.onnx",
                "models/matting/selfie_segmentation.onnx",
            ] {
                let cand = anc.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    if let Some(paths) = OsPaths::resolve() {
        for cand in [
            paths
                .app_data_dir
                .join("models/matting/selfie_segmentation.onnx"),
            paths
                .app_data_dir
                .join("models/matting/modnet_portrait.onnx"),
            paths
                .app_data_dir
                .join("packs/pack.ai_matting/selfie_segmentation.onnx"),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Segments the foreground person/speaker from an `RGB24` frame (`width * height * 3` bytes).
pub fn segment_person_alpha_rgb24(
    rgb: &[u8],
    width: u32,
    height: u32,
    explicit_model: Option<&Path>,
    explicit_face_hint: Option<FaceBBox>,
    extra_ort_dirs: &[&Path],
) -> Result<PersonMatteResult, String> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    if width < 8 || height < 8 || rgb.len() < expected {
        return Err(format!(
            "Invalid RGB24 frame for matting ({width}x{height}, {} bytes)",
            rgb.len()
        ));
    }
    let rgb_slice = &rgb[..expected];

    // 1. Try dedicated ONNX person segmentation model (`selfie_segmentation.onnx` / `modnet.onnx`) when available
    if let Some(model_path) = resolve_matting_onnx_path(explicit_model)
        && let Ok(res) =
            run_onnx_person_segmentation(rgb_slice, width, height, &model_path, extra_ort_dirs)
    {
        return Ok(res);
    }

    // 2. Offline `YuNet`-guided portrait head-and-shoulders soft matte
    let detected_face = if let Some(hint) = explicit_face_hint {
        Some(hint)
    } else {
        detect_faces_rgb24(
            rgb_slice,
            width,
            height,
            DEFAULT_SCORE_THRESHOLD,
            extra_ort_dirs,
        )
        .ok()
        .and_then(|faces| select_primary_speaker_face(&faces).map(|f| f.bbox))
    };

    Ok(build_portrait_silhouette_matte(
        rgb_slice,
        width,
        height,
        detected_face,
    ))
}

fn run_onnx_person_segmentation(
    rgb: &[u8],
    width: u32,
    height: u32,
    model_path: &Path,
    extra_ort_dirs: &[&Path],
) -> Result<PersonMatteResult, String> {
    let mut session = new_ort_session_from_file(model_path, extra_ort_dirs, 2)?;
    let input_info = session
        .inputs()
        .first()
        .ok_or_else(|| "Matting ONNX model has zero inputs".to_owned())?;
    let input_name = input_info.name().to_owned();

    // Inspect tensor dimensions to support both `[1, 3, H, W]` (`NCHW`) and `[1, H, W, 3]` (`NHWC`)
    let mut is_nhwc = false;
    let mut in_h = 256usize;
    let mut in_w = 256usize;
    if let Some(shape) = input_info.dtype().tensor_shape() {
        let dims: Vec<i64> = shape.iter().copied().collect();
        if dims.len() == 4 {
            if dims[3] == 3 {
                is_nhwc = true;
                if dims[1] > 8 {
                    in_h = dims[1] as usize;
                }
                if dims[2] > 8 {
                    in_w = dims[2] as usize;
                }
            } else if dims[1] == 3 {
                is_nhwc = false;
                if dims[2] > 8 {
                    in_h = dims[2] as usize;
                }
                if dims[3] > 8 {
                    in_w = dims[3] as usize;
                }
            }
        }
    }

    let resized = resize_rgb24_bilinear(rgb, width, height, in_w as u32, in_h as u32);
    let input_tensor = if is_nhwc {
        let mut data = vec![0.0f32; in_h * in_w * 3];
        for (i, &b) in resized.iter().enumerate() {
            data[i] = f32::from(b) / 255.0;
        }
        Tensor::from_array(([1usize, in_h, in_w, 3], data))
            .map_err(|e| format!("Failed building NHWC matting tensor: {e}"))?
    } else {
        let plane = in_h * in_w;
        let mut data = vec![0.0f32; 3 * plane];
        for p in 0..plane {
            data[p] = f32::from(resized[p * 3]) / 255.0;
            data[plane + p] = f32::from(resized[p * 3 + 1]) / 255.0;
            data[2 * plane + p] = f32::from(resized[p * 3 + 2]) / 255.0;
        }
        Tensor::from_array(([1usize, 3, in_h, in_w], data))
            .map_err(|e| format!("Failed building NCHW matting tensor: {e}"))?
    };

    let outputs = session
        .run(ort::inputs![input_name.as_str() => input_tensor])
        .map_err(|e| format!("Matting ONNX inference failed: {e}"))?;
    let (_, first_out) = outputs
        .iter()
        .next()
        .ok_or_else(|| "Matting ONNX returned zero output tensors".to_owned())?;
    let (out_shape, out_slice) = first_out
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("Matting ONNX output is not f32 tensor: {e}"))?;

    let dims: Vec<usize> = out_shape.iter().map(|&d| d.max(1) as usize).collect();
    let (mask_h, mask_w, stride_c, fg_channel) = if dims.len() == 4 && dims[3] <= 2 {
        // `[1, H, W, C]` (`C == 1` foreground prob, or `C == 2` `[bg, fg]`)
        let c = dims[3];
        (dims[1], dims[2], c, c - 1)
    } else if dims.len() == 4 {
        // `[1, C, H, W]`
        let c = dims[1];
        (dims[2], dims[3], 1, if c >= 2 { 1 } else { 0 })
    } else if dims.len() == 3 {
        (dims[1], dims[2], 1, 0)
    } else {
        (in_h, in_w, 1, 0)
    };

    let plane = mask_h * mask_w;
    if out_slice.len() < plane {
        return Err("Matting ONNX output smaller than spatial plane".into());
    }
    let needs_sigmoid = out_slice
        .iter()
        .take(plane * stride_c)
        .any(|&v| v < -0.05 || v > 1.05);

    let mut small_mask = vec![0.0f32; plane];
    for idx in 0..plane {
        let raw = if stride_c > 1 {
            out_slice[idx * stride_c + fg_channel]
        } else {
            out_slice[fg_channel * plane + idx]
        };
        let v = if !raw.is_finite() {
            0.0
        } else if needs_sigmoid {
            1.0 / (1.0 + (-raw).exp())
        } else {
            raw.clamp(0.0, 1.0)
        };
        small_mask[idx] = v;
    }

    let upsampled = upsample_mask_bilinear_and_feather(&small_mask, mask_w, mask_h, width, height);
    let (cov, bbox) = summarize_alpha_mask(&upsampled, width, height);
    let face_bbox = detect_faces_rgb24(rgb, width, height, DEFAULT_SCORE_THRESHOLD, extra_ort_dirs)
        .ok()
        .and_then(|faces| select_primary_speaker_face(&faces).map(|f| f.bbox));

    Ok(PersonMatteResult {
        width,
        height,
        alpha_mask: upsampled,
        foreground_coverage_ratio: cov,
        subject_bbox: bbox,
        face_bbox,
        backend: MattingBackend::OnnxSegmentation,
    })
}

/// Builds an anatomically proportioned, color-refined soft-feathered head + neck + shoulders/torso
/// alpha mask from a detected `YuNet` speaker face bounding box.
pub fn build_portrait_silhouette_matte(
    rgb: &[u8],
    width: u32,
    height: u32,
    face_opt: Option<FaceBBox>,
) -> PersonMatteResult {
    let total = (width as usize) * (height as usize);
    let Some(face) = face_opt else {
        return PersonMatteResult {
            width,
            height,
            alpha_mask: vec![0u8; total],
            foreground_coverage_ratio: 0.0,
            subject_bbox: None,
            face_bbox: None,
            backend: MattingBackend::YuNetGuidedPortraitMatte,
        };
    };

    let fw = face.width.clamp(0.06, 0.75);
    let fh = face.height.clamp(0.06, 0.75);
    let cx = face.center_x();
    let cy = face.center_y();

    // Sample average corner background RGB so background-colored pixels near silhouette edges are suppressed cleanly
    let bg_rgb = sample_corner_background_rgb(rgb, width, height);

    // Head/hair ellipse (slightly wider & taller above crown than face detection box)
    let head_cx = cx;
    let head_cy = (cy - 0.06 * fh).clamp(0.0, 1.0);
    let head_rx = (0.64 * fw).max(0.04);
    let head_ry = (0.72 * fh).max(0.05);

    // Neck bridge
    let neck_cy = (cy + 0.62 * fh).clamp(0.0, 1.05);
    let neck_rx = (0.34 * fw).max(0.025);
    let neck_ry = (0.35 * fh).max(0.03);

    // Shoulders & torso capsule extending to bottom of frame
    let torso_cx = cx;
    let shoulder_top_y = (cy + 0.78 * fh).clamp(0.0, 1.05);
    let torso_rx = (1.58 * fw).clamp(0.14, 0.56);
    let shoulder_arch_ry = (0.62 * fh).max(0.05);

    let mut raw_alpha = vec![0.0f32; total];
    let w_f = f64::from(width);
    let h_f = f64::from(height);

    for py in 0..height {
        let ny = (f64::from(py) + 0.5) / h_f;
        for px in 0..width {
            let nx = (f64::from(px) + 0.5) / w_f;

            // Signed normalized distance (`<= 1.0` inside, `1.0..1.14` feathered rim)
            let d_head =
                (((nx - head_cx) / head_rx).powi(2) + ((ny - head_cy) / head_ry).powi(2)).sqrt();
            let d_neck =
                (((nx - cx) / neck_rx).powi(2) + ((ny - neck_cy) / neck_ry).powi(2)).sqrt();
            let d_torso = if ny >= shoulder_top_y + shoulder_arch_ry * 0.45 {
                ((nx - torso_cx).abs() / torso_rx).powf(1.35)
            } else {
                let dy = (ny - (shoulder_top_y + shoulder_arch_ry * 0.45)) / shoulder_arch_ry;
                (((nx - torso_cx) / torso_rx).powi(2) + dy.powi(2)).sqrt()
            };

            let d_min = d_head.min(d_neck).min(d_torso);
            let mut a = if d_min <= 0.90 {
                1.0f32
            } else if d_min >= 1.14 {
                0.0f32
            } else {
                let u = ((1.14 - d_min) / 0.24).clamp(0.0, 1.0) as f32;
                u * u * (3.0 - 2.0 * u)
            };

            // Color-coherence refinement in outer boundary zone (`0.76..1.14`): attenuate pixels that closely match corner background
            if a > 0.0 && d_min > 0.76 {
                let p_idx = ((py as usize) * (width as usize) + (px as usize)) * 3;
                let dr = f32::from(rgb[p_idx]) - bg_rgb[0];
                let dg = f32::from(rgb[p_idx + 1]) - bg_rgb[1];
                let db = f32::from(rgb[p_idx + 2]) - bg_rgb[2];
                let color_dist = (dr * dr + dg * dg + db * db).sqrt();
                if color_dist < 22.0 {
                    let keep = ((color_dist / 22.0).clamp(0.15, 1.0)).powi(2);
                    a *= keep;
                }
            }

            raw_alpha[(py as usize) * (width as usize) + (px as usize)] = a;
        }
    }

    let feathered = box_blur_alpha_u8(&raw_alpha, width as usize, height as usize);
    let (cov, bbox) = summarize_alpha_mask(&feathered, width, height);

    PersonMatteResult {
        width,
        height,
        alpha_mask: feathered,
        foreground_coverage_ratio: cov,
        subject_bbox: bbox,
        face_bbox: Some(face),
        backend: MattingBackend::YuNetGuidedPortraitMatte,
    }
}

fn sample_corner_background_rgb(rgb: &[u8], width: u32, height: u32) -> [f32; 3] {
    let w = width as usize;
    let h = height as usize;
    let patch_w = (w / 10).clamp(2, 24);
    let patch_h = (h / 12).clamp(2, 24);
    let mut sum = [0.0f64; 3];
    let mut count = 0usize;
    for &(x0, y0) in &[(0usize, 0usize), (w.saturating_sub(patch_w), 0usize)] {
        for y in y0..(y0 + patch_h).min(h) {
            for x in x0..(x0 + patch_w).min(w) {
                let idx = (y * w + x) * 3;
                sum[0] += f64::from(rgb[idx]);
                sum[1] += f64::from(rgb[idx + 1]);
                sum[2] += f64::from(rgb[idx + 2]);
                count += 1;
            }
        }
    }
    if count == 0 {
        return [16.0, 16.0, 18.0];
    }
    [
        (sum[0] / count as f64) as f32,
        (sum[1] / count as f64) as f32,
        (sum[2] / count as f64) as f32,
    ]
}

fn resize_rgb24_bilinear(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        for dx in 0..dw {
            let fx =
                ((dx as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f32;
            let out_i = (dy * dw + dx) * 3;
            for c in 0..3 {
                let p00 = f32::from(src[(y0 * sw + x0) * 3 + c]);
                let p10 = f32::from(src[(y0 * sw + x1) * 3 + c]);
                let p01 = f32::from(src[(y1 * sw + x0) * 3 + c]);
                let p11 = f32::from(src[(y1 * sw + x1) * 3 + c]);
                let top = p00 + (p10 - p00) * wx;
                let bot = p01 + (p11 - p01) * wx;
                dst[out_i + c] = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

fn upsample_mask_bilinear_and_feather(
    small: &[f32],
    sw: usize,
    sh: usize,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut up = vec![0.0f32; dw * dh];
    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        for dx in 0..dw {
            let fx =
                ((dx as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f32;
            let p00 = small[y0 * sw + x0];
            let p10 = small[y0 * sw + x1];
            let p01 = small[y1 * sw + x0];
            let p11 = small[y1 * sw + x1];
            let top = p00 + (p10 - p00) * wx;
            let bot = p01 + (p11 - p01) * wx;
            up[dy * dw + dx] = (top + (bot - top) * wy).clamp(0.0, 1.0);
        }
    }
    box_blur_alpha_u8(&up, dw, dh)
}

fn box_blur_alpha_u8(mask: &[f32], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(h - 1);
        for x in 0..w {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            let mut sum = 0.0f32;
            let mut cnt = 0.0f32;
            for yy in y0..=y1 {
                for xx in x0..=x1 {
                    sum += mask[yy * w + xx];
                    cnt += 1.0;
                }
            }
            out[y * w + x] = ((sum / cnt) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn summarize_alpha_mask(alpha: &[u8], width: u32, height: u32) -> (f64, Option<FaceBBox>) {
    let w = width as usize;
    let h = height as usize;
    let total = (w * h).max(1);
    let mut fg_count = 0usize;
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;

    for y in 0..h {
        for x in 0..w {
            if alpha[y * w + x] >= 128 {
                fg_count += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let cov = fg_count as f64 / total as f64;
    let bbox = (fg_count > 0).then(|| FaceBBox {
        x: min_x as f64 / w as f64,
        y: min_y as f64 / h as f64,
        width: ((max_x - min_x + 1) as f64 / w as f64).clamp(0.0, 1.0),
        height: ((max_y - min_y + 1) as f64 / h as f64).clamp(0.0, 1.0),
    });
    (cov, bbox)
}

/// Converts an `RGB24` camera frame + foreground `alpha_mask` into a straight-alpha `RGBA8` speaker cutout.
pub fn build_foreground_cutout_rgba(
    rgb: &[u8],
    width: u32,
    height: u32,
    alpha_mask: &[u8],
) -> RasterizedVectorFrame {
    let pixels = (width as usize) * (height as usize);
    let mut rgba = Vec::with_capacity(pixels * 4);
    for i in 0..pixels {
        let r = rgb.get(i * 3).copied().unwrap_or(0);
        let g = rgb.get(i * 3 + 1).copied().unwrap_or(0);
        let b = rgb.get(i * 3 + 2).copied().unwrap_or(0);
        let a = alpha_mask.get(i).copied().unwrap_or(0);
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    RasterizedVectorFrame {
        width,
        height,
        straight_rgba: rgba,
    }
}

/// Composites a straight-alpha graphic/caption layer (`mid_straight_rgba`) *behind* the segmented
/// foreground speaker (`alpha_mask`) over `bg_rgb24`, returning the final `RGB24` frame (`GFX-09` & `CRE-13`).
pub fn composite_behind_subject_rgb24(
    bg_rgb24: &[u8],
    mid_straight_rgba: &[u8],
    speaker_alpha_mask: &[u8],
    width: u32,
    height: u32,
) -> Vec<u8> {
    let pixels = (width as usize) * (height as usize);
    let mut out = vec![0u8; pixels * 3];
    for i in 0..pixels {
        let br = f32::from(bg_rgb24[i * 3]);
        let bg = f32::from(bg_rgb24[i * 3 + 1]);
        let bb = f32::from(bg_rgb24[i * 3 + 2]);

        let mr = f32::from(mid_straight_rgba[i * 4]);
        let mg = f32::from(mid_straight_rgba[i * 4 + 1]);
        let mb = f32::from(mid_straight_rgba[i * 4 + 2]);
        let ma = f32::from(mid_straight_rgba[i * 4 + 3]) / 255.0;

        // 1. Graphic/hero-word over background
        let r1 = mr * ma + br * (1.0 - ma);
        let g1 = mg * ma + bg * (1.0 - ma);
        let b1 = mb * ma + bb * (1.0 - ma);

        // 2. Speaker foreground cutout (`bg_rgb24` weighted by `speaker_alpha_mask`) over `(r1, g1, b1)`
        let sa = f32::from(speaker_alpha_mask[i]) / 255.0;
        out[i * 3] = (br * sa + r1 * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
        out[i * 3 + 1] = (bg * sa + g1 * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
        out[i * 3 + 2] = (bb * sa + b1 * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// Decodes a single `RGB24` frame at `time_sec` from `source_path` scaled/cropped to `(width, height)`
/// using bundled LGPL `ffmpeg` (`-protocol_whitelist file,pipe`).
pub fn extract_rgb24_frame_at_sec(
    source_path: &Path,
    time_sec: f64,
    width: u32,
    height: u32,
    ffmpeg_bin: &Path,
) -> Result<Vec<u8>, String> {
    extract_rgb24_frame_at_sec_with_filter(source_path, time_sec, width, height, None, ffmpeg_bin)
}

/// Decodes a single `RGB24` frame at `time_sec` from `source_path` through an optional custom V1
/// framing/reframing/rotation filter chain (`build_freeze_scale_pad_chain`) so speaker mattes align
/// 1:1 with dynamically reframed, rotated, or `Fit`-padded timeline clips.
pub fn extract_rgb24_frame_at_sec_with_filter(
    source_path: &Path,
    time_sec: f64,
    width: u32,
    height: u32,
    custom_vf: Option<&str>,
    ffmpeg_bin: &Path,
) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    let t = if time_sec.is_finite() {
        time_sec.max(0.0)
    } else {
        0.0
    };
    let default_vf;
    let vf = match custom_vf.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => custom,
        None => {
            default_vf = format!(
                "scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}"
            );
            &default_vf
        }
    };
    let mut child = Command::new(ffmpeg_bin)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-ss",
            &format!("{t:.4}"),
            "-i",
        ])
        .arg(source_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            vf,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed spawning ffmpeg for matting frame decode: {e}"))?;

    let mut buf = Vec::with_capacity(expected);
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take((expected as u64) + 16)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed reading matting RGB24 frame: {e}"))?;
    }
    let st = child
        .wait()
        .map_err(|e| format!("Failed waiting for matting frame decode: {e}"))?;
    if !st.success() || buf.len() < expected {
        return Err(format!(
            "ffmpeg failed extracting RGB24 frame from `{}` at {t:.3}s (got {} / {expected} bytes)",
            source_path.display(),
            buf.len()
        ));
    }
    buf.truncate(expected);
    Ok(buf)
}

/// Stages a straight-alpha `.pam` foreground speaker cutout for `[start_sec, end_sec)` in `stage_dir`
/// so `export/runner.rs` can composite the live speaker *above* `behind_subject` overlays and `cap.depth_hero` words.
#[allow(clippy::too_many_arguments)]
pub fn stage_speaker_foreground_cutout_pam(
    source_path: &Path,
    mid_time_sec: f64,
    width: u32,
    height: u32,
    ffmpeg_bin: &Path,
    stage_dir: &Path,
    tag: &str,
    explicit_model: Option<&Path>,
    explicit_face_hint: Option<FaceBBox>,
) -> Result<(PathBuf, PersonMatteResult), String> {
    let rgb = extract_rgb24_frame_at_sec(source_path, mid_time_sec, width, height, ffmpeg_bin)?;
    let matte =
        segment_person_alpha_rgb24(&rgb, width, height, explicit_model, explicit_face_hint, &[])?;
    let cutout = build_foreground_cutout_rgba(&rgb, width, height, &matte.alpha_mask);
    let pam_path = stage_dir.join(format!("speaker-fg-{tag}.pam"));
    cutout.write_pam(&pam_path)?;
    Ok((pam_path, matte))
}

/// Encodes a valid minimal ONNX IR v7 (Opset 13) person-segmentation graph:
/// Input `input: float32[1, 3, 64, 64]` -> `Slice` channel 0 `[1, 1, 64, 64]` / `Identity` -> `Sigmoid` -> `mask: float32[1, 1, 64, 64]`
/// (Using `ReduceMean` opset 11 `axes=[1], keepdims=1` -> `Sigmoid`) for deterministic offline `ort` session verification.
pub fn encode_minimal_portrait_matting_onnx() -> Vec<u8> {
    fn push_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(((v as u8) & 0x7F) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn push_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
        push_varint(out, (u64::from(field) << 3) | u64::from(wire));
    }
    fn push_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
        push_tag(out, field, 2);
        push_varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }
    fn push_str(out: &mut Vec<u8>, field: u32, s: &str) {
        push_bytes(out, field, s.as_bytes());
    }
    fn push_u64(out: &mut Vec<u8>, field: u32, v: u64) {
        push_tag(out, field, 0);
        push_varint(out, v);
    }
    fn encode_value_info(name: &str, dims: &[u64]) -> Vec<u8> {
        let mut shape = Vec::new();
        for &d in dims {
            let mut dim_msg = Vec::new();
            push_u64(&mut dim_msg, 1, d);
            push_bytes(&mut shape, 1, &dim_msg);
        }
        let mut tensor_type = Vec::new();
        push_u64(&mut tensor_type, 1, 1); // FLOAT
        push_bytes(&mut tensor_type, 2, &shape);
        let mut type_proto = Vec::new();
        push_bytes(&mut type_proto, 1, &tensor_type);
        let mut vi = Vec::new();
        push_str(&mut vi, 1, name);
        push_bytes(&mut vi, 2, &type_proto);
        vi
    }

    // Node 1: `ReduceMean` (`axes=[1]`, `keepdims=1`, opset 11) `[1, 3, 64, 64]` -> `[1, 1, 64, 64]`
    let mut attr_axes = Vec::new();
    push_str(&mut attr_axes, 1, "axes");
    push_u64(&mut attr_axes, 7, 1); // ints = [1]
    push_u64(&mut attr_axes, 20, 7); // AttributeType::INTS = 7

    let mut attr_keep = Vec::new();
    push_str(&mut attr_keep, 1, "keepdims");
    push_u64(&mut attr_keep, 3, 1); // i = 1
    push_u64(&mut attr_keep, 20, 2); // AttributeType::INT = 2

    let mut node_rm = Vec::new();
    push_str(&mut node_rm, 1, "input");
    push_str(&mut node_rm, 2, "luma_mean");
    push_str(&mut node_rm, 3, "rm_0");
    push_str(&mut node_rm, 4, "ReduceMean");
    push_bytes(&mut node_rm, 5, &attr_axes);
    push_bytes(&mut node_rm, 5, &attr_keep);

    // Node 2: `Sigmoid` (`luma_mean` -> `mask`)
    let mut node_sig = Vec::new();
    push_str(&mut node_sig, 1, "luma_mean");
    push_str(&mut node_sig, 2, "mask");
    push_str(&mut node_sig, 3, "sig_0");
    push_str(&mut node_sig, 4, "Sigmoid");

    let mut graph = Vec::new();
    push_bytes(&mut graph, 1, &node_rm);
    push_bytes(&mut graph, 1, &node_sig);
    push_str(&mut graph, 2, "ugli_portrait_matte_test");
    push_bytes(&mut graph, 11, &encode_value_info("input", &[1, 3, 64, 64]));
    push_bytes(&mut graph, 12, &encode_value_info("mask", &[1, 1, 64, 64]));

    let mut opset = Vec::new();
    push_str(&mut opset, 1, "");
    push_u64(&mut opset, 2, 11);

    let mut model = Vec::new();
    push_u64(&mut model, 1, 7); // ir_version = 7
    push_str(&mut model, 2, "ugli-core");
    push_bytes(&mut model, 7, &graph);
    push_bytes(&mut model, 8, &opset);
    model
}
