//! Pure-Rust cross-platform `MotionScene` v2 rasterizer & sparse `.ffconcat` track exporter (`LITE-08`).
//!
//! Ports `ClipAnimation.swift` (`MotionRenderer` + `ClipAnimation.framed`) and `MotionExport.swift`
//! (`MotionExport.track` + `MotionExport.freezeTrack`) onto `tiny-skia` + `cosmic-text` + `resvg` + `image`,
//! rendering all 9 `Primitive`s, gradients, borders, drop shadows, 6 `MotionRevealMode`s, spring/bezier
//! keyframes, `freezeHoldPose`, and deduplicated straight-alpha `.ffconcat` sequences identically across
//! macOS, Windows, and Linux.

use super::{
    lottie_svg::{
        LucideRasterOptions, find_lucide_icon, render_lucide_icon_rgba, render_svg_file_rgba,
    },
    slate::{
        MAX_SLATE_RASTER_DIM, blend_pm_pixel_over, demultiply_pixmap_rgba, parse_hex_rgb,
        rounded_rect_skia_path, write_rgba_pam, write_rgba_png,
    },
};
use crate::{
    api::dto::KeptRecord,
    export::movie::geometry::{MovieSize, even_movie_pixels, place_movie_source},
    model::{
        SourceId,
        animation::{
            ClipAnimation, Keyframe, Layer, MotionFontFamily, MotionRevealMode,
            MotionTextAlignment, Primitive, ReferenceFrame,
        },
        source::{FramingMode, Source, SourceFraming},
    },
    time::FLICKS_PER_SECOND,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight,
};
use image::GenericImageView;
use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint,
    PathBuilder, Pixmap, PixmapPaint, Point as SkiaPoint, PremultipliedColorU8, Rect, SpreadMode,
    Stroke, Transform,
};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

pub const MAX_MOTION_ASSET_BYTES: u64 = 25 * 1024 * 1024;

/// Rasterized **straight-alpha** (`demultiply()`) RGBA8 `MotionScene` overlay frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedMotionFrame {
    pub width: u32,
    pub height: u32,
    pub straight_rgba: Vec<u8>,
    pub visible_layer_count: usize,
}

/// Image container format for sparse deduplicated `.ffconcat` frame sequences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionFrameFormat {
    /// Uncompressed binary `RGB_ALPHA` `.pam` — fastest I/O and decodable on 100% of FFmpeg builds
    /// even when `--enable-zlib` is absent.
    #[default]
    Pam,
    /// Lossless 8-bit RGBA `.png`.
    Png,
}

impl MotionFrameFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Pam => "pam",
            Self::Png => "png",
        }
    }

    pub fn write_frame(
        self,
        dest: &Path,
        width: u32,
        height: u32,
        straight_rgba: &[u8],
    ) -> Result<(), String> {
        match self {
            Self::Pam => write_rgba_pam(dest, width, height, straight_rgba),
            Self::Png => write_rgba_png(dest, width, height, straight_rgba),
        }
    }
}

/// Receipt returned when writing a sparse deduplicated `.ffconcat` motion overlay track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedMotionTrack {
    /// Relative `.ffconcat` filename written inside `stage_dir` (e.g. `"animation-0.ffconcat"`).
    pub ffconcat_name: String,
    /// Absolute path to the `.ffconcat` script.
    pub ffconcat_path: PathBuf,
    /// Total logical frames spanned by the clip or freeze hold.
    pub total_frames: usize,
    /// Number of unique non-blank frame images actually rasterized (held poses are deduplicated).
    pub rendered_unique_frames: usize,
}

/// Evaluates `layer` keyframe pose at `seconds` relative to `ClipAnimation.scope.start`
/// (`ClipAnimation.swift::MotionLayer.pose(at:)`).
pub fn evaluate_layer_pose(layer: &Layer, seconds: f64) -> Option<Keyframe> {
    if !(layer.start <= seconds && seconds < layer.end) {
        return None;
    }
    let first = *layer.keys.first()?;
    let last = *layer.keys.last()?;
    let span = (layer.end - layer.start).max(1e-9);
    let t = (seconds - layer.start) / span;
    if t <= first.at {
        return Some(first);
    }
    if let Some(index) = layer.keys.iter().position(|k| k.at >= t) {
        if index == 0 {
            return Some(layer.keys[0]);
        }
        return Some(layer.keys[index - 1].interpolate(&layer.keys[index], t));
    }
    Some(last)
}

/// Evaluates `layer` keyframe pose across an appended `end` freeze-frame hold:
/// continues animating through remaining keyframes and holds the final visible keyframe
/// (`opacity >= 0.05`) instead of vanishing at nominal `layer.end`
/// (`ClipAnimation.swift::MotionLayer.freezeHoldPose(at:)`).
pub fn evaluate_layer_freeze_hold_pose(layer: &Layer, seconds: f64) -> Option<Keyframe> {
    if seconds < layer.start {
        return None;
    }
    let first = *layer.keys.first()?;
    let visible_end = layer
        .keys
        .iter()
        .rfind(|k| k.opacity >= 0.05)
        .or_else(|| layer.keys.last())
        .copied()?;
    let span = (layer.end - layer.start).max(1e-6);
    let hold_local = layer.start + span * visible_end.at;
    let eval_sec = seconds.min(hold_local);
    let t = (eval_sec - layer.start) / span;
    if t <= first.at {
        return Some(first);
    }
    if let Some(index) = layer.keys.iter().position(|k| k.at >= t) {
        if index == 0 {
            return Some(layer.keys[0]);
        }
        return Some(layer.keys[index - 1].interpolate(&layer.keys[index], t));
    }
    Some(visible_end)
}

#[derive(Clone, Copy, Debug)]
struct Affine2D {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Affine2D {
    fn concat(self, next: Self) -> Self {
        Self {
            a: self.a * next.a + self.b * next.c,
            b: self.a * next.b + self.b * next.d,
            c: self.c * next.a + self.d * next.c,
            d: self.c * next.b + self.d * next.d,
            tx: self.tx * next.a + self.ty * next.c + next.tx,
            ty: self.tx * next.b + self.ty * next.d + next.ty,
        }
    }

    fn invert(self) -> Option<Self> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let a = self.d * inv;
        let b = -self.b * inv;
        let c = -self.c * inv;
        let d = self.a * inv;
        Some(Self {
            a,
            b,
            c,
            d,
            tx: -(self.tx * a + self.ty * c),
            ty: -(self.tx * b + self.ty * d),
        })
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }
}

fn reference_to_canvas_transform(source: &Source, r: ReferenceFrame) -> Affine2D {
    let mode = if r.fill {
        FramingMode::Fill
    } else {
        FramingMode::Fit
    };
    let framing = SourceFraming {
        mode,
        offset_x: r.x,
        offset_y: r.y,
        rotation_override: r.rotation,
    };
    let disp_w = if source.display_width > 0 {
        source.display_width
    } else {
        source.width
    };
    let disp_h = if source.display_height > 0 {
        source.display_height
    } else {
        source.height
    };
    let src_size = MovieSize {
        width: f64::from(disp_w.max(1)),
        height: f64::from(disp_h.max(1)),
    };
    let canvas_size = MovieSize {
        width: f64::from(r.width.max(2)),
        height: f64::from(r.height.max(2)),
    };
    let p = place_movie_source(src_size, canvas_size, framing);

    // Map canonical unrotated source [0..src_w, 0..src_h] -> oriented [0..ow, 0..oh] -> placed canvas pixels.
    let sw = src_size.width;
    let sh = src_size.height;
    let rot_t = match p.rotation_override {
        90 => Affine2D {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            tx: sh,
            ty: 0.0,
        },
        180 => Affine2D {
            a: -1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            tx: sw,
            ty: sh,
        },
        270 => Affine2D {
            a: 0.0,
            b: -1.0,
            c: 1.0,
            d: 0.0,
            tx: 0.0,
            ty: sw,
        },
        _ => Affine2D {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        },
    };

    let sx = f64::from(p.scaled_width) / p.oriented_width.max(1.0);
    let sy = f64::from(p.scaled_height) / p.oriented_height.max(1.0);
    let (ox, oy) = match mode {
        FramingMode::Fill => (-f64::from(p.crop_x), -f64::from(p.crop_y)),
        FramingMode::Fit => (f64::from(p.pad_x), f64::from(p.pad_y)),
    };
    let place_t = Affine2D {
        a: sx,
        b: 0.0,
        c: 0.0,
        d: sy,
        tx: ox,
        ty: oy,
    };
    rot_t.concat(place_t)
}

/// Remaps authored footage-relative `ClipAnimation` layer geometry when output canvas size or
/// `SourceFraming` differs from `animation.reference` (`ClipAnimation.swift::framed(for:size:)`).
/// Purely canvas-relative scenes (`reference == None`) return unchanged.
pub fn framed_animation_for_source(
    animation: &ClipAnimation,
    source: &Source,
    canvas_width: u32,
    canvas_height: u32,
) -> ClipAnimation {
    let Some(before_ref) = animation.reference else {
        return animation.clone();
    };
    let current_ref = ReferenceFrame {
        width: even_movie_pixels(f64::from(canvas_width)),
        height: even_movie_pixels(f64::from(canvas_height)),
        fill: source.framing.mode == FramingMode::Fill,
        x: source.framing.offset_x,
        y: source.framing.offset_y,
        rotation: source.framing.rotation_override % 360,
    };
    if before_ref == current_ref {
        return animation.clone();
    }
    let Some(inv_before) = reference_to_canvas_transform(source, before_ref).invert() else {
        return animation.clone();
    };
    let cur_t = reference_to_canvas_transform(source, current_ref);
    let transform = inv_before.concat(cur_t);

    let bw = f64::from(before_ref.width.max(1));
    let bh = f64::from(before_ref.height.max(1));
    let aw = f64::from(current_ref.width.max(1));
    let ah = f64::from(current_ref.height.max(1));
    let scale_x = transform.a.hypot(transform.b);
    let scale_y = transform.c.hypot(transform.d);
    let turn_deg = transform.b.atan2(transform.a).to_degrees();

    let mut out = animation.clone();
    out.reference = Some(current_ref);
    for layer in &mut out.scene.layers {
        layer.width = (layer.width * bw * scale_x / aw).clamp(0.001, 2.0);
        layer.height = (layer.height * bh * scale_y / ah).clamp(0.001, 2.0);
        for pose in &mut layer.keys {
            let (nx, ny) = transform.apply(pose.x * bw, pose.y * bh);
            pose.x = nx / aw;
            pose.y = ny / ah;
            pose.rotation += turn_deg;
        }
    }
    out
}

#[derive(Default)]
struct DecodedImageCache {
    entries: HashMap<String, (u32, u32, Vec<u8>)>,
}

impl DecodedImageCache {
    fn decode_base64_png(&mut self, encoded: &str) -> Option<(u32, u32, &[u8])> {
        let key = format!("b64::{encoded}");
        if !self.entries.contains_key(&key) {
            let raw = STANDARD.decode(encoded.trim()).ok()?;
            let dyn_img = image::load_from_memory(&raw).ok()?;
            let (w, h) = dyn_img.dimensions();
            if w == 0 || h == 0 || w > 2048 || h > 2048 {
                return None;
            }
            let rgba = dyn_img.to_rgba8().into_raw();
            self.entries.insert(key.clone(), (w, h, rgba));
        }
        let (w, h, bytes) = self.entries.get(&key)?;
        Some((*w, *h, bytes.as_slice()))
    }

    fn decode_asset_path(
        &mut self,
        path_str: &str,
        target_w: u32,
        target_h: u32,
    ) -> Option<(u32, u32, &[u8])> {
        let trimmed = path_str.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = Path::new(trimmed);
        let is_svg = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let key = if is_svg {
            format!("svg::{trimmed}::{target_w}x{target_h}")
        } else {
            format!("img::{trimmed}")
        };
        if !self.entries.contains_key(&key) {
            let safe_path = crate::tools::security::SandboxPolicy::from_env_or_os(false)
                .validate_read_path(trimmed)
                .ok()?;
            let meta = fs::metadata(&safe_path).ok()?;
            if !meta.is_file() || meta.len() > MAX_MOTION_ASSET_BYTES {
                return None;
            }
            if is_svg {
                let frame =
                    render_svg_file_rgba(&safe_path, Some(target_w.max(2)), Some(target_h.max(2)))
                        .ok()?;
                self.entries.insert(
                    key.clone(),
                    (frame.width, frame.height, frame.straight_rgba),
                );
            } else {
                let reader = image::ImageReader::open(&safe_path)
                    .ok()?
                    .with_guessed_format()
                    .ok()?;
                let (w, h) = reader.into_dimensions().ok()?;
                if w == 0 || h == 0 || w > MAX_SLATE_RASTER_DIM || h > MAX_SLATE_RASTER_DIM {
                    return None;
                }
                let dyn_img = image::open(&safe_path).ok()?;
                self.entries
                    .insert(key.clone(), (w, h, dyn_img.to_rgba8().into_raw()));
            }
        }
        let (w, h, bytes) = self.entries.get(&key)?;
        Some((*w, *h, bytes.as_slice()))
    }
}

fn straight_rgba_to_pm_pixmap(width: u32, height: u32, straight_rgba: &[u8]) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width, height)?;
    for (dst, &[r, g, b, a]) in pixmap
        .pixels_mut()
        .iter_mut()
        .zip(straight_rgba.as_chunks::<4>().0.iter())
    {
        if a > 0 {
            let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
            if let Some(pm) = PremultipliedColorU8::from_rgba(pr, pg, pb, a) {
                *dst = pm;
            }
        }
    }
    Some(pixmap)
}

fn ellipse_skia_path(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rx = 0.5 * w;
    let ry = 0.5 * h;
    let cx = x + rx;
    let cy = y + ry;
    let kx = 0.552_284_8 * rx;
    let ky = 0.552_284_8 * ry;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.close();
    pb.finish()
}

fn fill_path_solid_or_gradient(
    pixmap: &mut Pixmap,
    path: &tiny_skia::Path,
    bounds: (f32, f32, f32, f32),
    start_rgb: [u8; 3],
    end_hex: Option<&str>,
    fill_alpha: u8,
) {
    let (box_x, box_y, box_w, box_h) = bounds;
    let start_col = Color::from_rgba8(start_rgb[0], start_rgb[1], start_rgb[2], fill_alpha);
    if let Some(end_str) = end_hex.filter(|s| !s.trim().is_empty()) {
        let end_rgb = parse_hex_rgb(end_str, start_rgb);
        let end_col = Color::from_rgba8(end_rgb[0], end_rgb[1], end_rgb[2], fill_alpha);
        if let Some(shader) = LinearGradient::new(
            SkiaPoint::from_xy(box_x, box_y),
            SkiaPoint::from_xy(box_x + box_w, box_y + box_h),
            vec![
                GradientStop::new(0.0, start_col),
                GradientStop::new(1.0, end_col),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: true,
                ..Default::default()
            };
            pixmap.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
            return;
        }
    }
    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color(start_col);
    pixmap.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Applies a soft multi-tap drop shadow copy of `content` behind `content` onto `composite`.
fn composite_with_optional_drop_shadow(
    content: &Pixmap,
    shadow_opacity: f32,
    shadow_blur_px: f32,
    shadow_offset_y_px: f32,
) -> Pixmap {
    let sh_op = shadow_opacity.clamp(0.0, 1.0);
    if sh_op <= 0.001 {
        return content.clone();
    }
    let Some(mut out) = Pixmap::new(content.width(), content.height()) else {
        return content.clone();
    };
    let r = (shadow_blur_px * 0.35).round().clamp(1.0, 24.0) as i32;
    let oy = shadow_offset_y_px.round() as i32;
    let taps: &[(i32, i32, f32)] = &[
        (0, oy, 0.30),
        (-r, oy, 0.14),
        (r, oy, 0.14),
        (0, oy - r, 0.14),
        (0, oy + r, 0.14),
        (-r / 2, oy + r / 2, 0.07),
        (r / 2, oy + r / 2, 0.07),
    ];

    let w_i = content.width() as i32;
    let h_i = content.height() as i32;
    let src_px = content.pixels();
    let dst_px = out.pixels_mut();

    for &(dx, dy, weight) in taps {
        let alpha_scale = (sh_op * weight).clamp(0.0, 1.0);
        if alpha_scale <= 0.001 {
            continue;
        }
        for sy in 0..h_i {
            let ty = sy + dy;
            if ty < 0 || ty >= h_i {
                continue;
            }
            for sx in 0..w_i {
                let tx = sx + dx;
                if tx < 0 || tx >= w_i {
                    continue;
                }
                let sa = src_px[(sy * w_i + sx) as usize].alpha();
                if sa > 0 {
                    let eff_a = ((f32::from(sa) * alpha_scale).round() as u16).min(255) as u8;
                    blend_pm_pixel_over(dst_px, (ty * w_i + tx) as usize, 0, 0, 0, eff_a);
                }
            }
        }
    }

    let paint = PixmapPaint {
        opacity: 1.0,
        quality: FilterQuality::Nearest,
        ..Default::default()
    };
    out.draw_pixmap(0, 0, content.as_ref(), &paint, Transform::identity(), None);
    out
}

/// Draws the 5 built-in `MotionScene` v2 vector icons (`ClipAnimation.swift::drawBuiltinIcon`),
/// falling back to any matching bundled `Lucide` icon slug when available.
fn draw_builtin_or_lucide_icon(
    pixmap: &mut Pixmap,
    icon_name: &str,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    rgb: [u8; 3],
) {
    let s = box_w.min(box_h).max(2.0);
    let rx = box_x + (box_w - s) * 0.5;
    let ry = box_y + (box_h - s) * 0.5;
    let cx = rx + s * 0.5;
    let cy = ry + s * 0.5;

    let mut paint = Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);

    match icon_name.trim() {
        "arrow_right" => {
            let mut pb = PathBuilder::new();
            pb.move_to(rx + s * 0.18, cy);
            pb.line_to(rx + s * 0.80, cy);
            pb.move_to(rx + s * 0.56, ry + s * 0.24);
            pb.line_to(rx + s * 0.82, cy);
            pb.line_to(rx + s * 0.56, ry + s * 0.76);
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: (s * 0.14).max(2.5),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        "check" => {
            let mut pb = PathBuilder::new();
            pb.move_to(rx + s * 0.18, cy + s * 0.04);
            pb.line_to(rx + s * 0.42, ry + s * 0.78);
            pb.line_to(rx + s * 0.84, ry + s * 0.24);
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: (s * 0.15).max(2.5),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        "sparkle" => {
            let outer = s * 0.46;
            let inner = s * 0.14;
            let mut pb = PathBuilder::new();
            pb.move_to(cx, cy - outer);
            pb.quad_to(cx + inner, cy - inner, cx + outer, cy);
            pb.quad_to(cx + inner, cy + inner, cx, cy + outer);
            pb.quad_to(cx - inner, cy + inner, cx - outer, cy);
            pb.quad_to(cx - inner, cy - inner, cx, cy - outer);
            pb.close();
            if let Some(path) = pb.finish() {
                pixmap.fill_path(
                    &path,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
        "command_key" => {
            let stroke = Stroke {
                width: (s * 0.10).max(2.0),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            if let Some(mid_rect) =
                rounded_rect_skia_path(cx - s * 0.14, cy - s * 0.14, s * 0.28, s * 0.28, 0.0)
            {
                pixmap.stroke_path(&mid_rect, &paint, &stroke, Transform::identity(), None);
            }
            let loop_d = s * 0.18;
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let lx = cx + dx * s * 0.23 - loop_d * 0.5;
                let ly = cy + dy * s * 0.23 - loop_d * 0.5;
                if let Some(ell) = ellipse_skia_path(lx, ly, loop_d, loop_d) {
                    pixmap.stroke_path(&ell, &paint, &stroke, Transform::identity(), None);
                }
            }
        }
        other => {
            if other != "ugli_mark" && find_lucide_icon(other).is_some() {
                let size_px = (s.round() as u32).clamp(8, 1024);
                let opts = LucideRasterOptions {
                    size_px,
                    stroke_rgba: [rgb[0], rgb[1], rgb[2], 255],
                    stroke_width: 2.2,
                    ..LucideRasterOptions::default()
                };
                if let Ok(icon_frame) = render_lucide_icon_rgba(other, &opts)
                    && let Some(icon_pm) = straight_rgba_to_pm_pixmap(
                        icon_frame.width,
                        icon_frame.height,
                        &icon_frame.straight_rgba,
                    )
                {
                    let scale = s / (icon_frame.width.max(1) as f32);
                    let t = Transform::from_scale(scale, scale).post_translate(rx, ry);
                    let p = PixmapPaint {
                        opacity: 1.0,
                        quality: FilterQuality::Bilinear,
                        ..Default::default()
                    };
                    pixmap.draw_pixmap(0, 0, icon_pm.as_ref(), &p, t, None);
                    return;
                }
            }
            // Default `"ugli_mark"` rounded badge + white U-mark
            let inset = s * 0.08;
            if let Some(badge) = rounded_rect_skia_path(
                rx + inset,
                ry + inset,
                s - 2.0 * inset,
                s - 2.0 * inset,
                s * 0.24,
            ) {
                pixmap.fill_path(
                    &badge,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
            let mut white = Paint {
                anti_alias: true,
                ..Default::default()
            };
            white.set_color_rgba8(255, 255, 255, 242);
            let rad = s * 0.20;
            let arc_cy = cy + s * 0.08;
            let k = 0.552_284_8 * rad;
            let mut pb = PathBuilder::new();
            pb.move_to(rx + s * 0.30, ry + s * 0.28);
            pb.line_to(rx + s * 0.30, arc_cy);
            pb.cubic_to(
                rx + s * 0.30,
                arc_cy + k,
                cx - k,
                arc_cy + rad,
                cx,
                arc_cy + rad,
            );
            pb.cubic_to(
                cx + k,
                arc_cy + rad,
                rx + s * 0.70,
                arc_cy + k,
                rx + s * 0.70,
                arc_cy,
            );
            pb.line_to(rx + s * 0.70, ry + s * 0.28);
            if let Some(u_path) = pb.finish() {
                let stroke = Stroke {
                    width: (s * 0.12).max(2.5),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&u_path, &white, &stroke, Transform::identity(), None);
            }
        }
    }
}

/// Shapes and draws a `MotionScene` single-line `Primitive::Text` layer fitted inside `(box_x, box_y, lw, lh)`.
#[allow(clippy::too_many_arguments)]
fn draw_motion_text_layer(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    layer: &Layer,
    unit: f32,
    raw_reveal: f64,
    reveal_ease: f64,
    box_x: f32,
    box_y: f32,
    lw: f32,
    lh: f32,
) {
    let base_text = if layer.uppercase {
        layer.text.to_uppercase()
    } else {
        layer.text.clone()
    };
    let clean_base: String = base_text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if clean_base.is_empty() {
        return;
    }

    let display_text: String = match layer.reveal {
        MotionRevealMode::Typewriter if raw_reveal < 1.0 => {
            let graphemes: Vec<&str> = clean_base.graphemes(true).collect();
            let count = ((graphemes.len() as f64 * reveal_ease).ceil() as usize)
                .clamp(1, graphemes.len().max(1));
            graphemes[..count].concat()
        }
        MotionRevealMode::WordPop if raw_reveal < 1.0 => {
            let words: Vec<&str> = clean_base.split_whitespace().collect();
            let count =
                ((words.len() as f64 * reveal_ease).ceil() as usize).clamp(1, words.len().max(1));
            words[..count].join(" ")
        }
        _ => clean_base,
    };
    if display_text.is_empty() {
        return;
    }

    let family_name = match layer.font_family {
        MotionFontFamily::Serif => "Playfair Display",
        MotionFontFamily::Mono => "JetBrains Mono",
        MotionFontFamily::Sans => {
            if layer.font_weight >= 800 {
                "Montserrat"
            } else {
                "Inter"
            }
        }
    };
    let base_px = (80.0 * unit).clamp(24.0, 160.0);
    let line_h = (base_px * 1.24).ceil();
    let mut buffer = Buffer::new(font_system, Metrics::new(base_px, line_h));
    buffer.set_size(font_system, None, None);
    let attrs = Attrs::new()
        .family(Family::Name(family_name))
        .weight(Weight(layer.font_weight.clamp(100, 900)));
    buffer.set_text(font_system, &display_text, attrs, Shaping::Advanced);
    buffer.shape_until_scroll(font_system, false);

    let kern_px = layer.letter_spacing * unit;
    let mut raw_adv = 0.0f32;
    for run in buffer.layout_runs() {
        let is_rtl = run.rtl || run.glyphs.iter().any(|g| g.level.is_rtl());
        let extra = if !is_rtl && run.glyphs.len() > 1 {
            kern_px * ((run.glyphs.len() - 1) as f32)
        } else {
            0.0
        };
        raw_adv = raw_adv.max((run.line_w + extra).max(1.0));
    }
    if raw_adv <= 0.5 {
        return;
    }

    let stroke_r = if layer.stroke_color.is_some() && layer.stroke_width > 0.05 {
        (layer.stroke_width * unit * 0.5).ceil().clamp(1.0, 12.0) as i32
    } else {
        0
    };
    let pad = (base_px * 0.35 + (stroke_r as f32) + 4.0).ceil();
    let sub_w = ((raw_adv + 2.0 * pad).ceil() as u32).clamp(2, MAX_SLATE_RASTER_DIM);
    let sub_h = ((line_h + 2.0 * pad).ceil() as u32).clamp(2, MAX_SLATE_RASTER_DIM);
    let Some(mut text_pm) = Pixmap::new(sub_w, sub_h) else {
        return;
    };

    let origin_x = pad.round() as i32;
    let origin_y = pad.round() as i32;
    let fg_rgb = parse_hex_rgb(&layer.color, [255, 255, 255]);

    if let Some(ref s_hex) = layer.stroke_color
        && stroke_r > 0
    {
        let s_rgb = parse_hex_rgb(s_hex, [0, 0, 0]);
        rasterize_buffer_runs(
            &mut text_pm,
            font_system,
            swash_cache,
            &buffer,
            origin_x,
            origin_y,
            kern_px,
            s_rgb,
            stroke_r,
            true,
        );
    }
    rasterize_buffer_runs(
        &mut text_pm,
        font_system,
        swash_cache,
        &buffer,
        origin_x,
        origin_y,
        kern_px,
        fg_rgb,
        0,
        false,
    );

    let fit = (lw / raw_adv.max(1.0)).min(lh / line_h.max(1.0)).max(0.01);
    let scaled_adv = raw_adv * fit;
    let target_cx = match layer.alignment {
        MotionTextAlignment::Left => box_x + 0.5 * scaled_adv,
        MotionTextAlignment::Right => box_x + lw - 0.5 * scaled_adv,
        MotionTextAlignment::Center => box_x + 0.5 * lw,
    };
    let target_cy = box_y + 0.5 * lh;
    let src_cx = pad + 0.5 * raw_adv;
    let src_cy = pad + 0.5 * line_h;

    let transform = Transform::from_translate(-src_cx, -src_cy)
        .post_scale(fit, fit)
        .post_translate(target_cx, target_cy);
    let paint = PixmapPaint {
        opacity: 1.0,
        quality: FilterQuality::Bilinear,
        ..Default::default()
    };
    pixmap.draw_pixmap(0, 0, text_pm.as_ref(), &paint, transform, None);
}

#[allow(clippy::too_many_arguments)]
fn rasterize_buffer_runs(
    pixmap: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    buffer: &Buffer,
    origin_x: i32,
    origin_y: i32,
    kern_px: f32,
    rgb: [u8; 3],
    stroke_radius: i32,
    monochrome_only: bool,
) {
    let w_i = pixmap.width() as i32;
    let h_i = pixmap.height() as i32;
    let offsets: Vec<(i32, i32)> = if stroke_radius <= 0 {
        vec![(0, 0)]
    } else {
        let r2 = stroke_radius * stroke_radius;
        let mut v = Vec::new();
        for dy in -stroke_radius..=stroke_radius {
            for dx in -stroke_radius..=stroke_radius {
                if dx * dx + dy * dy <= r2 {
                    v.push((dx, dy));
                }
            }
        }
        v
    };

    for run in buffer.layout_runs() {
        let is_rtl = run.rtl || run.glyphs.iter().any(|g| g.level.is_rtl());
        let eff_kern = if is_rtl || run.glyphs.len() <= 1 {
            0.0
        } else {
            kern_px
        };
        let baseline_y = run.line_y.round() as i32;
        for (g_idx, glyph) in run.glyphs.iter().enumerate() {
            let phys = glyph.physical((eff_kern * (g_idx as f32), 0.0), 1.0);
            let Some(img) = swash_cache.get_image(font_system, phys.cache_key) else {
                continue;
            };
            let gw = img.placement.width as i32;
            let gh = img.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            let bx = origin_x + phys.x + img.placement.left;
            let by = origin_y + baseline_y + phys.y - img.placement.top;

            for &(odx, ody) in &offsets {
                let gx0 = bx + odx;
                let gy0 = by + ody;
                match img.content {
                    SwashContent::Mask => {
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let cov = img.data[(row * gw + col) as usize];
                                if cov > 0 {
                                    blend_pm_pixel_over(
                                        pixmap.pixels_mut(),
                                        (py * w_i + px) as usize,
                                        rgb[0],
                                        rgb[1],
                                        rgb[2],
                                        cov,
                                    );
                                }
                            }
                        }
                    }
                    SwashContent::Color => {
                        let chunks = img.data.as_chunks::<4>().0;
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let [cr, cg, cb, ca] = chunks[(row * gw + col) as usize];
                                if ca > 0 {
                                    let (tr, tg, tb) = if monochrome_only {
                                        (rgb[0], rgb[1], rgb[2])
                                    } else {
                                        (cr, cg, cb)
                                    };
                                    blend_pm_pixel_over(
                                        pixmap.pixels_mut(),
                                        (py * w_i + px) as usize,
                                        tr,
                                        tg,
                                        tb,
                                        ca,
                                    );
                                }
                            }
                        }
                    }
                    SwashContent::SubpixelMask => {
                        let chunks = img.data.as_chunks::<4>().0;
                        for row in 0..gh {
                            let py = gy0 + row;
                            if py < 0 || py >= h_i {
                                continue;
                            }
                            for col in 0..gw {
                                let px = gx0 + col;
                                if px < 0 || px >= w_i {
                                    continue;
                                }
                                let [rm, gm, bm, _] = chunks[(row * gw + col) as usize];
                                let cov =
                                    ((u16::from(rm) + u16::from(gm) + u16::from(bm)) / 3) as u8;
                                if cov > 0 {
                                    blend_pm_pixel_over(
                                        pixmap.pixels_mut(),
                                        (py * w_i + px) as usize,
                                        rgb[0],
                                        rgb[1],
                                        rgb[2],
                                        cov,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_motion_frame_with_cache(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    image_cache: &mut DecodedImageCache,
    canvas_width: u32,
    canvas_height: u32,
    animations: &[ClipAnimation],
    source_id: SourceId,
    flicks: i64,
    hold_at_end: bool,
) -> Result<RasterizedMotionFrame, String> {
    if canvas_width == 0
        || canvas_height == 0
        || canvas_width > MAX_SLATE_RASTER_DIM
        || canvas_height > MAX_SLATE_RASTER_DIM
    {
        return Err(format!(
            "Motion canvas {canvas_width}x{canvas_height} must be within 1..={MAX_SLATE_RASTER_DIM}."
        ));
    }

    let mut frame_pm = Pixmap::new(canvas_width, canvas_height).ok_or_else(|| {
        format!("Failed to allocate {canvas_width}x{canvas_height} motion Pixmap.")
    })?;

    let w_f = canvas_width as f32;
    let h_f = canvas_height as f32;
    let unit = w_f / 1000.0;
    let mut visible_layer_count = 0usize;

    for module in animations {
        if module.scope.source != source_id
            || flicks < module.scope.start
            || (!hold_at_end && flicks >= module.scope.end)
        {
            continue;
        }
        let seconds = (flicks - module.scope.start) as f64 / FLICKS_PER_SECOND as f64;

        for layer in &module.scene.layers {
            let pose = if hold_at_end {
                evaluate_layer_freeze_hold_pose(layer, seconds)
            } else {
                evaluate_layer_pose(layer, seconds)
            };
            let Some(pose) = pose else {
                continue;
            };
            if pose.opacity <= 1e-4 || pose.scale <= 1e-4 {
                continue;
            }

            let local_progress =
                ((seconds - layer.start) / (layer.end - layer.start).max(0.001)).clamp(0.0, 1.0);
            let raw_reveal = (local_progress / 0.24).min(1.0);
            let reveal_ease = 1.0 - (1.0 - raw_reveal).powi(3);

            let pop_scale = if layer.reveal == MotionRevealMode::WordPop && raw_reveal < 1.0 {
                0.94 + 0.06 * reveal_ease
            } else {
                1.0
            };
            let eff_alpha = if layer.reveal == MotionRevealMode::Fade {
                (pose.opacity * reveal_ease).clamp(0.0, 1.0)
            } else {
                pose.opacity.clamp(0.0, 1.0)
            };
            if eff_alpha <= 1e-4 {
                continue;
            }

            let lw = ((w_f as f64) * layer.width).max(2.0) as f32;
            let lh = ((h_f as f64) * layer.height).max(2.0) as f32;

            let sh_blur_px = layer.shadow_blur.max(2.0) * unit;
            let sh_pad = if layer.shadow_opacity > 0.001 {
                sh_blur_px + 6.0 * unit
            } else {
                0.0
            };
            let border_pad = (layer.border_width * unit) + (layer.stroke_width * unit);
            let slide_pad = if layer.reveal == MotionRevealMode::SlideUpMask {
                lh * 0.70 + 12.0 * unit
            } else {
                0.0
            };
            let margin = (sh_pad + border_pad + slide_pad + 8.0).ceil();

            let sub_w = ((lw + 2.0 * margin).ceil() as u32).clamp(4, MAX_SLATE_RASTER_DIM);
            let sub_h = ((lh + 2.0 * margin).ceil() as u32).clamp(4, MAX_SLATE_RASTER_DIM);
            let Some(mut layer_pm) = Pixmap::new(sub_w, sub_h) else {
                continue;
            };

            let box_x = margin;
            let box_y = margin
                + if layer.reveal == MotionRevealMode::SlideUpMask {
                    ((1.0 - reveal_ease) as f32) * lh * 0.65
                } else {
                    0.0
                };

            let fill_alpha = if layer.backdrop_blur > 0.0 {
                199u8
            } else {
                255u8
            };
            let primary_rgb = parse_hex_rgb(&layer.color, [255, 255, 255]);

            match layer.kind {
                Primitive::Rectangle | Primitive::Pill => {
                    let default_r = if layer.kind == Primitive::Pill {
                        0.5 * lw.min(lh)
                    } else {
                        0.0
                    };
                    let radius = if layer.corner_radius > 0.0 {
                        (layer.corner_radius * unit).min(0.5 * lw.min(lh))
                    } else {
                        default_r
                    };
                    if let Some(path) = rounded_rect_skia_path(box_x, box_y, lw, lh, radius) {
                        fill_path_solid_or_gradient(
                            &mut layer_pm,
                            &path,
                            (box_x, box_y, lw, lh),
                            primary_rgb,
                            layer.gradient_end_color.as_deref(),
                            fill_alpha,
                        );
                        layer_pm = composite_with_optional_drop_shadow(
                            &layer_pm,
                            layer.shadow_opacity,
                            sh_blur_px,
                            4.0 * unit,
                        );
                        if let Some(ref b_hex) = layer.border_color
                            && !b_hex.trim().is_empty()
                            && layer.border_width > 0.0
                        {
                            let b_rgb = parse_hex_rgb(b_hex, [255, 255, 255]);
                            let mut b_paint = Paint {
                                anti_alias: true,
                                ..Default::default()
                            };
                            b_paint.set_color_rgba8(b_rgb[0], b_rgb[1], b_rgb[2], 255);
                            let stroke = Stroke {
                                width: (layer.border_width * unit).max(1.0),
                                ..Default::default()
                            };
                            layer_pm.stroke_path(
                                &path,
                                &b_paint,
                                &stroke,
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                }
                Primitive::Ellipse => {
                    if let Some(path) = ellipse_skia_path(box_x, box_y, lw, lh) {
                        fill_path_solid_or_gradient(
                            &mut layer_pm,
                            &path,
                            (box_x, box_y, lw, lh),
                            primary_rgb,
                            layer.gradient_end_color.as_deref(),
                            fill_alpha,
                        );
                        layer_pm = composite_with_optional_drop_shadow(
                            &layer_pm,
                            layer.shadow_opacity,
                            sh_blur_px,
                            4.0 * unit,
                        );
                        if let Some(ref b_hex) = layer.border_color
                            && !b_hex.trim().is_empty()
                            && layer.border_width > 0.0
                        {
                            let b_rgb = parse_hex_rgb(b_hex, [255, 255, 255]);
                            let mut b_paint = Paint {
                                anti_alias: true,
                                ..Default::default()
                            };
                            b_paint.set_color_rgba8(b_rgb[0], b_rgb[1], b_rgb[2], 255);
                            let stroke = Stroke {
                                width: (layer.border_width * unit).max(1.0),
                                ..Default::default()
                            };
                            layer_pm.stroke_path(
                                &path,
                                &b_paint,
                                &stroke,
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                }
                Primitive::Polygon | Primitive::Line => {
                    if layer.points.len() >= 2 {
                        let mut pb = PathBuilder::new();
                        for (idx, pt) in layer.points.iter().enumerate() {
                            let px = box_x + (pt.x as f32) * lw;
                            let py = box_y + (pt.y as f32) * lh;
                            if idx == 0 {
                                pb.move_to(px, py);
                            } else {
                                pb.line_to(px, py);
                            }
                        }
                        if layer.kind == Primitive::Polygon {
                            pb.close();
                        }
                        if let Some(path) = pb.finish() {
                            if layer.kind == Primitive::Polygon {
                                fill_path_solid_or_gradient(
                                    &mut layer_pm,
                                    &path,
                                    (box_x, box_y, lw, lh),
                                    primary_rgb,
                                    layer.gradient_end_color.as_deref(),
                                    fill_alpha,
                                );
                            } else {
                                let mut paint = Paint {
                                    anti_alias: true,
                                    ..Default::default()
                                };
                                paint.set_color_rgba8(
                                    primary_rgb[0],
                                    primary_rgb[1],
                                    primary_rgb[2],
                                    fill_alpha,
                                );
                                let stroke_w = if layer.border_width > 0.0 {
                                    layer.border_width * unit
                                } else {
                                    (lw.min(lh) * 0.07).max(2.0 * unit)
                                };
                                let stroke = Stroke {
                                    width: stroke_w.max(1.0),
                                    line_cap: LineCap::Round,
                                    line_join: LineJoin::Round,
                                    ..Default::default()
                                };
                                layer_pm.stroke_path(
                                    &path,
                                    &paint,
                                    &stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                            layer_pm = composite_with_optional_drop_shadow(
                                &layer_pm,
                                layer.shadow_opacity,
                                sh_blur_px,
                                4.0 * unit,
                            );
                        }
                    }
                }
                Primitive::Text => {
                    draw_motion_text_layer(
                        &mut layer_pm,
                        font_system,
                        swash_cache,
                        layer,
                        unit,
                        raw_reveal,
                        reveal_ease,
                        box_x,
                        box_y,
                        lw,
                        lh,
                    );
                    layer_pm = composite_with_optional_drop_shadow(
                        &layer_pm,
                        layer.shadow_opacity,
                        sh_blur_px,
                        4.0 * unit,
                    );
                }
                Primitive::Icon => {
                    let icon_id = layer
                        .icon_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| layer.text.trim());
                    draw_builtin_or_lucide_icon(
                        &mut layer_pm,
                        icon_id,
                        box_x,
                        box_y,
                        lw,
                        lh,
                        primary_rgb,
                    );
                    layer_pm = composite_with_optional_drop_shadow(
                        &layer_pm,
                        layer.shadow_opacity,
                        sh_blur_px,
                        4.0 * unit,
                    );
                }
                Primitive::Image => {
                    if let Some(ref b64) = module.image
                        && let Some((iw, ih, rgba)) = image_cache.decode_base64_png(b64)
                        && let Some(img_pm) = straight_rgba_to_pm_pixmap(iw, ih, rgba)
                    {
                        let factor = (lw / (iw as f32)).min(lh / (ih as f32));
                        let dw = (iw as f32) * factor;
                        let dh = (ih as f32) * factor;
                        let t = Transform::from_scale(factor, factor)
                            .post_translate(box_x + 0.5 * (lw - dw), box_y + 0.5 * (lh - dh));
                        let p = PixmapPaint {
                            opacity: 1.0,
                            quality: FilterQuality::Bilinear,
                            ..Default::default()
                        };
                        layer_pm.draw_pixmap(0, 0, img_pm.as_ref(), &p, t, None);
                        layer_pm = composite_with_optional_drop_shadow(
                            &layer_pm,
                            layer.shadow_opacity,
                            sh_blur_px,
                            4.0 * unit,
                        );
                    }
                }
                Primitive::Asset => {
                    if let Some(ref asset_path) = layer.asset_path
                        && let Some((iw, ih, rgba)) = image_cache.decode_asset_path(
                            asset_path,
                            lw.ceil() as u32,
                            lh.ceil() as u32,
                        )
                        && let Some(img_pm) = straight_rgba_to_pm_pixmap(iw, ih, rgba)
                    {
                        let factor = (lw / (iw as f32)).min(lh / (ih as f32));
                        let dw = (iw as f32) * factor;
                        let dh = (ih as f32) * factor;
                        let t = Transform::from_scale(factor, factor)
                            .post_translate(box_x + 0.5 * (lw - dw), box_y + 0.5 * (lh - dh));
                        let p = PixmapPaint {
                            opacity: 1.0,
                            quality: FilterQuality::Bilinear,
                            ..Default::default()
                        };
                        layer_pm.draw_pixmap(0, 0, img_pm.as_ref(), &p, t, None);
                        layer_pm = composite_with_optional_drop_shadow(
                            &layer_pm,
                            layer.shadow_opacity,
                            sh_blur_px,
                            4.0 * unit,
                        );
                    }
                }
            }

            // Apply local-space reveal clip masks (`WipeRight` & `SlideUpMask`) before world transform.
            if matches!(
                layer.reveal,
                MotionRevealMode::WipeRight | MotionRevealMode::SlideUpMask
            ) && let Some(mut mask) = Mask::new(sub_w, sub_h)
            {
                let clip_rect = if layer.reveal == MotionRevealMode::WipeRight {
                    Rect::from_xywh(
                        margin,
                        (margin - 24.0 * unit).max(0.0),
                        (lw * (reveal_ease as f32)).max(1.0),
                        (lh + 48.0 * unit).min(sub_h as f32),
                    )
                } else {
                    Rect::from_xywh(
                        (margin - 16.0 * unit).max(0.0),
                        (margin - 8.0 * unit).max(0.0),
                        (lw + 32.0 * unit).min(sub_w as f32),
                        (lh + 16.0 * unit).min(sub_h as f32),
                    )
                };
                if let Some(r) = clip_rect {
                    let mut pb = PathBuilder::new();
                    pb.push_rect(r);
                    if let Some(clip_path) = pb.finish() {
                        mask.fill_path(&clip_path, FillRule::Winding, true, Transform::identity());
                        layer_pm.apply_mask(&mask);
                    }
                }
            }

            let logical_cx = margin + 0.5 * lw;
            let logical_cy = margin + 0.5 * lh;
            let dst_cx = (f64::from(canvas_width) * pose.x) as f32;
            let dst_cy = (f64::from(canvas_height) * pose.y) as f32;
            let eff_scale = (pose.scale * pop_scale) as f32;

            let world_t = Transform::from_translate(-logical_cx, -logical_cy)
                .post_scale(eff_scale, eff_scale)
                .post_rotate(pose.rotation as f32)
                .post_translate(dst_cx, dst_cy);
            let paint = PixmapPaint {
                opacity: eff_alpha as f32,
                quality: FilterQuality::Bilinear,
                ..Default::default()
            };
            frame_pm.draw_pixmap(0, 0, layer_pm.as_ref(), &paint, world_t, None);
            visible_layer_count += 1;
        }
    }

    Ok(RasterizedMotionFrame {
        width: canvas_width,
        height: canvas_height,
        straight_rgba: demultiply_pixmap_rgba(&frame_pm),
        visible_layer_count,
    })
}

/// Renders one `MotionScene` overlay frame (`canvas_width × canvas_height`) at source timestamp
/// `flicks` for `source_id`, returning a **straight-alpha** (`demultiply()`) RGBA8 buffer.
#[allow(clippy::too_many_arguments)]
pub fn render_motion_frame_rgba(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    canvas_width: u32,
    canvas_height: u32,
    animations: &[ClipAnimation],
    source_id: SourceId,
    flicks: i64,
    hold_at_end: bool,
) -> Result<RasterizedMotionFrame, String> {
    let mut image_cache = DecodedImageCache::default();
    render_motion_frame_with_cache(
        font_system,
        swash_cache,
        &mut image_cache,
        canvas_width,
        canvas_height,
        animations,
        source_id,
        flicks,
        hold_at_end,
    )
}

fn coalesced_active_ranges(active_flags: &[bool]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &active) in active_flags.iter().enumerate() {
        match (start, active) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                ranges.push(s..i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        ranges.push(s..active_flags.len());
    }
    ranges
}

fn normalized_pose_and_reveal_key(
    layer: &Layer,
    pose: Option<Keyframe>,
    seconds: f64,
) -> Option<[i64; 6]> {
    let p = pose?;
    if p.opacity <= 1e-4 || p.scale <= 1e-4 {
        return None;
    }
    let reveal_q = if layer.reveal == MotionRevealMode::None {
        1_000_000i64
    } else {
        let local_progress =
            ((seconds - layer.start) / (layer.end - layer.start).max(0.001)).clamp(0.0, 1.0);
        let raw_reveal = (local_progress / 0.24).min(1.0);
        (raw_reveal * 1_000_000.0).round() as i64
    };
    // Quantize pose & reveal progress to 1e-6 so held poses deduplicate while reveal modes
    // always render through their settled `raw_reveal == 1.0` frame!
    Some([
        (p.x * 1_000_000.0).round() as i64,
        (p.y * 1_000_000.0).round() as i64,
        (p.scale * 1_000_000.0).round() as i64,
        (p.rotation * 10_000.0).round() as i64,
        (p.opacity * 1_000_000.0).round() as i64,
        reveal_q,
    ])
}

fn atomic_write_text(dest: &Path, text: &str) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "Failed creating stage directory `{}`: {e}",
            parent.display()
        )
    })?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        dest.file_name().and_then(|s| s.to_str()).unwrap_or("track"),
        Uuid::now_v7()
    ));
    fs::write(&tmp, text.as_bytes()).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed writing `{}`: {e}", dest.display())
    })?;
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing `{}`: {e}", dest.display())
    })
}

/// Writes a sparse deduplicated straight-alpha image sequence + `.ffconcat` script for `kept`
/// (`MotionExport.swift::track`). Returns `Ok(None)` when no animations overlap `kept`.
#[allow(clippy::too_many_arguments)]
pub fn export_motion_track_ffconcat(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    kept: &KeptRecord,
    animations: &[ClipAnimation],
    sources: &[Source],
    canvas_width: u32,
    canvas_height: u32,
    fps: f64,
    rate_str: &str,
    stage_dir: &Path,
    segment_index: usize,
    format: MotionFrameFormat,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<ExportedMotionTrack>, String> {
    if !fps.is_finite() || fps <= 0.0 || kept.end_flicks <= kept.start_flicks {
        return Err("Invalid kept clip bounds or fps for motion track export.".into());
    }
    let source_uuid = Uuid::parse_str(kept.source_id.trim())
        .map_err(|_| format!("Invalid kept sourceId `{}`.", kept.source_id))?;
    let source_id = SourceId::try_from(source_uuid)
        .map_err(|_| format!("Invalid kept sourceId `{}`.", kept.source_id))?;
    let source_opt = sources.iter().find(|s| s.id == source_id);

    let clips: Vec<ClipAnimation> = animations
        .iter()
        .filter(|m| {
            m.scope.source == source_id
                && m.scope.start < kept.end_flicks
                && m.scope.end > kept.start_flicks
        })
        .map(|m| match source_opt {
            Some(src) => framed_animation_for_source(m, src, canvas_width, canvas_height),
            None => m.clone(),
        })
        .collect();
    if clips.is_empty() {
        return Ok(None);
    }

    let ticks = FLICKS_PER_SECOND as f64;
    let count = (((kept.end_flicks - kept.start_flicks) as f64 * fps / ticks - 1e-8).ceil()
        as isize)
        .max(1) as usize;
    let mut active_frames = vec![false; count];
    for module in &clips {
        let offset = (module.scope.start - kept.start_flicks) as f64 / ticks;
        for layer in &module.scene.layers {
            let a = ((offset + layer.start) * fps - 1e-8).ceil().max(0.0) as usize;
            let b = (((offset + layer.end) * fps - 1e-8).ceil().max(0.0) as usize).min(count);
            for slot in active_frames.iter_mut().take(b).skip(a) {
                *slot = true;
            }
        }
    }
    let ranges = coalesced_active_ranges(&active_frames);
    if ranges.is_empty() {
        return Ok(None);
    }

    fs::create_dir_all(stage_dir).map_err(|e| {
        format!(
            "Failed creating stage directory `{}`: {e}",
            stage_dir.display()
        )
    })?;

    let ext = format.extension();
    let stem = format!("animation-{segment_index}");
    let blank_name = format!("animation-clear.{ext}");
    let blank_path = stage_dir.join(&blank_name);
    let ensure_blank = || -> Result<String, String> {
        if !blank_path.is_file() {
            let clear_rgba = vec![0u8; (canvas_width as usize) * (canvas_height as usize) * 4];
            format.write_frame(&blank_path, canvas_width, canvas_height, &clear_rgba)?;
        }
        Ok(blank_name.clone())
    };

    let mut image_cache = DecodedImageCache::default();
    let mut pictures: Vec<(usize, String)> = Vec::new();
    let mut rendered_unique_frames = 0usize;

    if !active_frames[0] {
        pictures.push((0, ensure_blank()?));
    }

    for range in ranges {
        let mut last_signature: Option<Vec<Option<[i64; 6]>>> = None;
        for i in range.clone() {
            if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
                return Err("cancelled".into());
            }
            let source_flicks = kept.start_flicks + ((i as f64 * ticks / fps).round() as i64);
            let signature: Vec<Option<[i64; 6]>> = clips
                .iter()
                .flat_map(|m| {
                    let sec = (source_flicks - m.scope.start) as f64 / ticks;
                    let active_scope =
                        m.scope.start <= source_flicks && source_flicks < m.scope.end;
                    m.scene
                        .layers
                        .iter()
                        .map(|layer| {
                            if !active_scope {
                                return None;
                            }
                            let pose = evaluate_layer_pose(layer, sec);
                            normalized_pose_and_reveal_key(layer, pose, sec)
                        })
                        .collect::<Vec<_>>()
                })
                .collect();

            if i == range.start || last_signature.as_ref() != Some(&signature) {
                let frame_name = format!("{stem}-{i}.{ext}");
                let rendered = render_motion_frame_with_cache(
                    font_system,
                    swash_cache,
                    &mut image_cache,
                    canvas_width,
                    canvas_height,
                    &clips,
                    source_id,
                    source_flicks,
                    false,
                )?;
                format.write_frame(
                    &stage_dir.join(&frame_name),
                    canvas_width,
                    canvas_height,
                    &rendered.straight_rgba,
                )?;
                pictures.push((i, frame_name));
                rendered_unique_frames += 1;
                last_signature = Some(signature);
            }
        }
        pictures.push((range.end, ensure_blank()?));
    }

    let script = build_ffconcat_script(&pictures, count, fps, rate_str);
    let ffconcat_name = format!("{stem}.ffconcat");
    let ffconcat_path = stage_dir.join(&ffconcat_name);
    atomic_write_text(&ffconcat_path, &script)?;

    Ok(Some(ExportedMotionTrack {
        ffconcat_name,
        ffconcat_path,
        total_frames: count,
        rendered_unique_frames,
    }))
}

/// Writes a sparse deduplicated straight-alpha image sequence + `.ffconcat` script for an
/// appended `end` freeze-frame hold (`MotionExport.swift::freezeTrack`).
#[allow(clippy::too_many_arguments)]
pub fn export_freeze_motion_track_ffconcat(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    source_id: SourceId,
    at_flicks: i64,
    duration_sec: f64,
    animations: &[ClipAnimation],
    sources: &[Source],
    canvas_width: u32,
    canvas_height: u32,
    fps: f64,
    rate_str: &str,
    stage_dir: &Path,
    freeze_index: usize,
    format: MotionFrameFormat,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<ExportedMotionTrack>, String> {
    if !fps.is_finite() || fps <= 0.0 || !duration_sec.is_finite() || duration_sec <= 0.0 {
        return Err("Invalid freeze-frame duration or fps for motion track export.".into());
    }
    let ticks = FLICKS_PER_SECOND as f64;
    let clamped_dur = duration_sec.max(0.05);
    let hold_dur_flicks = (clamped_dur * ticks).round() as i64;
    let hold_end_flicks = at_flicks + hold_dur_flicks;
    let source_opt = sources.iter().find(|s| s.id == source_id);

    let clips: Vec<ClipAnimation> = animations
        .iter()
        .filter(|m| {
            m.scope.source == source_id
                && m.scope.start < hold_end_flicks
                && m.scope.end >= at_flicks
        })
        .map(|m| match source_opt {
            Some(src) => framed_animation_for_source(m, src, canvas_width, canvas_height),
            None => m.clone(),
        })
        .collect();
    if clips.is_empty() {
        return Ok(None);
    }

    let count = ((clamped_dur * fps - 1e-8).ceil() as isize).max(1) as usize;
    let ext = format.extension();
    let stem = format!("animation-freeze-{freeze_index}");
    let blank_name = format!("animation-clear.{ext}");
    let blank_path = stage_dir.join(&blank_name);

    fs::create_dir_all(stage_dir).map_err(|e| {
        format!(
            "Failed creating stage directory `{}`: {e}",
            stage_dir.display()
        )
    })?;

    let mut image_cache = DecodedImageCache::default();
    let mut pictures: Vec<(usize, String)> = Vec::new();
    let mut last_signature: Option<Vec<Option<[i64; 6]>>> = None;
    let mut has_visible = false;
    let mut rendered_unique_frames = 0usize;

    for i in 0..count {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Err("cancelled".into());
        }
        let virtual_flicks = at_flicks + ((i as f64 * ticks / fps).round() as i64);
        let signature: Vec<Option<[i64; 6]>> = clips
            .iter()
            .flat_map(|m| {
                if m.scope.start > virtual_flicks {
                    return vec![None; m.scene.layers.len()];
                }
                let local_sec = (virtual_flicks - m.scope.start) as f64 / ticks;
                m.scene
                    .layers
                    .iter()
                    .map(|layer| {
                        let pose = evaluate_layer_freeze_hold_pose(layer, local_sec);
                        normalized_pose_and_reveal_key(layer, pose, local_sec)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let any_visible = signature.iter().any(Option::is_some);
        if any_visible {
            has_visible = true;
        }
        if last_signature.as_ref() != Some(&signature) {
            let name = if any_visible {
                let frame_name = format!("{stem}-{i}.{ext}");
                let rendered = render_motion_frame_with_cache(
                    font_system,
                    swash_cache,
                    &mut image_cache,
                    canvas_width,
                    canvas_height,
                    &clips,
                    source_id,
                    virtual_flicks,
                    true,
                )?;
                format.write_frame(
                    &stage_dir.join(&frame_name),
                    canvas_width,
                    canvas_height,
                    &rendered.straight_rgba,
                )?;
                rendered_unique_frames += 1;
                frame_name
            } else {
                if !blank_path.is_file() {
                    let clear_rgba =
                        vec![0u8; (canvas_width as usize) * (canvas_height as usize) * 4];
                    format.write_frame(&blank_path, canvas_width, canvas_height, &clear_rgba)?;
                }
                blank_name.clone()
            };
            pictures.push((i, name));
            last_signature = Some(signature);
        }
    }

    if !has_visible || pictures.is_empty() {
        return Ok(None);
    }

    let script = build_ffconcat_script(&pictures, count, fps, rate_str);
    let ffconcat_name = format!("{stem}.ffconcat");
    let ffconcat_path = stage_dir.join(&ffconcat_name);
    atomic_write_text(&ffconcat_path, &script)?;

    Ok(Some(ExportedMotionTrack {
        ffconcat_name,
        ffconcat_path,
        total_frames: count,
        rendered_unique_frames,
    }))
}

fn build_ffconcat_script(
    pictures: &[(usize, String)],
    total_frames: usize,
    fps: f64,
    rate_str: &str,
) -> String {
    let mut script = String::from("ffconcat version 1.0\n");
    for (idx, (frame, name)) in pictures.iter().enumerate() {
        let _ = writeln!(script, "file '{name}'\noption framerate {rate_str}");
        if idx + 1 < pictures.len() {
            let next_frame = pictures[idx + 1].0;
            if next_frame > *frame {
                let seconds = ((next_frame - *frame) as f64) / fps;
                let _ = writeln!(script, "duration {seconds:.9}");
            }
        } else if *frame < total_frames {
            let seconds = (((total_frames - *frame) as f64) / fps).max(1.0 / fps);
            let _ = writeln!(
                script,
                "duration {seconds:.9}\nfile '{name}'\noption framerate {rate_str}"
            );
        }
    }
    script
}
