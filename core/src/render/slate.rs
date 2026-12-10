//! Pure-Rust cross-platform `SlateClip` rasterizer (`LITE-08`).
//!
//! Ports `MovieExport.writeBrandedSlatePNG` (`app/Core/Services/Player/MovieExport.swift`) onto
//! `tiny-skia` + `cosmic-text` + `image`, producing identical branded intro/outro slates across
//! macOS, Windows, and Linux with zero CoreGraphics/CoreText runtime dependency.

use crate::model::slate::SlateClip;
use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight,
};
use image::{ImageFormat, RgbaImage};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tiny_skia::{
    Color, FilterQuality, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, PixmapPaint,
    Point, PremultipliedColorU8, Rect, SpreadMode, Transform,
};
use uuid::Uuid;

pub const MAX_SLATE_RASTER_DIM: u32 = 4096;

/// Straight-alpha RGBA8 rasterized `SlateClip` frame at output canvas resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterizedSlateFrame {
    pub width: u32,
    pub height: u32,
    pub straight_rgba: Vec<u8>,
}

/// Parses `#RRGGBB` (or `RRGGBB`) into `[r, g, b]`, falling back to `fallback`.
pub(crate) fn parse_hex_rgb(hex: &str, fallback: [u8; 3]) -> [u8; 3] {
    let clean = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if clean.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        )
    {
        [r, g, b]
    } else {
        fallback
    }
}

pub(crate) fn demultiply_pixmap_rgba(pixmap: &Pixmap) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixmap.pixels().len() * 4);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    out
}

pub(crate) fn rounded_rect_skia_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rad = radius.clamp(0.0, 0.5 * w.min(h));
    let mut pb = PathBuilder::new();
    if rad <= 0.25 {
        pb.push_rect(Rect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    let k = 0.552_284_8 * rad;
    let x1 = x + w;
    let y1 = y + h;
    pb.move_to(x + rad, y);
    pb.line_to(x1 - rad, y);
    pb.cubic_to(x1 - rad + k, y, x1, y + rad - k, x1, y + rad);
    pb.line_to(x1, y1 - rad);
    pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    pb.line_to(x + rad, y1);
    pb.cubic_to(x + rad - k, y1, x, y1 - rad + k, x, y1 - rad);
    pb.line_to(x, y + rad);
    pb.cubic_to(x, y + rad - k, x + rad - k, y, x + rad, y);
    pb.close();
    pb.finish()
}

pub(crate) fn blend_pm_pixel_over(
    pixels: &mut [PremultipliedColorU8],
    idx: usize,
    sr: u8,
    sg: u8,
    sb: u8,
    sa: u8,
) {
    if sa == 0 || idx >= pixels.len() {
        return;
    }
    let psr = ((u16::from(sr) * u16::from(sa) + 127) / 255) as u8;
    let psg = ((u16::from(sg) * u16::from(sa) + 127) / 255) as u8;
    let psb = ((u16::from(sb) * u16::from(sa) + 127) / 255) as u8;
    if sa == 255 {
        if let Some(pm) = PremultipliedColorU8::from_rgba(psr, psg, psb, 255) {
            pixels[idx] = pm;
        }
        return;
    }
    let dst = pixels[idx];
    let inv_a = 255u16 - u16::from(sa);
    let out_r = (u16::from(psr) + (u16::from(dst.red()) * inv_a + 127) / 255).min(255) as u8;
    let out_g = (u16::from(psg) + (u16::from(dst.green()) * inv_a + 127) / 255).min(255) as u8;
    let out_b = (u16::from(psb) + (u16::from(dst.blue()) * inv_a + 127) / 255).min(255) as u8;
    let out_a = (u16::from(sa) + (u16::from(dst.alpha()) * inv_a + 127) / 255).min(255) as u8;
    if let Some(pm) =
        PremultipliedColorU8::from_rgba(out_r.min(out_a), out_g.min(out_a), out_b.min(out_a), out_a)
    {
        pixels[idx] = pm;
    }
}

/// Renders a single-line centered headline/subtitle onto `dst` at `(center_x, center_y)`,
/// uniformly scaling down when natural advance exceeds `max_text_width`.
#[allow(clippy::too_many_arguments)]
fn draw_centered_fitted_line(
    dst: &mut Pixmap,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    text: &str,
    family_name: &str,
    weight: Weight,
    base_font_px: f32,
    rgb: [u8; 3],
    center_x: f32,
    center_y: f32,
    max_text_width: f32,
) {
    let clean: String = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return;
    }
    let font_px = base_font_px.max(10.0);
    let line_h = (font_px * 1.30).ceil();
    let mut buffer = Buffer::new(font_system, Metrics::new(font_px, line_h));
    buffer.set_size(font_system, None, None);
    let attrs = Attrs::new()
        .family(Family::Name(family_name))
        .weight(weight);
    buffer.set_text(font_system, &clean, attrs, Shaping::Advanced);
    buffer.shape_until_scroll(font_system, false);

    let mut line_adv = 0.0f32;
    for run in buffer.layout_runs() {
        line_adv = line_adv.max(run.line_w);
    }
    if line_adv <= 0.5 {
        return;
    }

    let pad = (font_px * 0.35).ceil();
    let sub_w = ((line_adv + 2.0 * pad).ceil() as u32).clamp(2, MAX_SLATE_RASTER_DIM);
    let sub_h = ((line_h + 2.0 * pad).ceil() as u32).clamp(2, MAX_SLATE_RASTER_DIM);
    let Some(mut line_pixmap) = Pixmap::new(sub_w, sub_h) else {
        return;
    };

    let origin_x = pad.round() as i32;
    let origin_y = pad.round() as i32;
    let sw_i = sub_w as i32;
    let sh_i = sub_h as i32;

    for run in buffer.layout_runs() {
        let baseline_y = run.line_y;
        for glyph in run.glyphs.iter() {
            let phys = glyph.physical((0.0, 0.0), 1.0);
            let Some(img) = swash_cache.get_image(font_system, phys.cache_key) else {
                continue;
            };
            let gw = img.placement.width as i32;
            let gh = img.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            let gx0 = origin_x + phys.x + img.placement.left;
            let gy0 = origin_y + (baseline_y.round() as i32) + phys.y - img.placement.top;
            match img.content {
                SwashContent::Mask => {
                    for row in 0..gh {
                        let py = gy0 + row;
                        if py < 0 || py >= sh_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= sw_i {
                                continue;
                            }
                            let cov = img.data[(row * gw + col) as usize];
                            if cov > 0 {
                                blend_pm_pixel_over(
                                    line_pixmap.pixels_mut(),
                                    (py * sw_i + px) as usize,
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
                        if py < 0 || py >= sh_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= sw_i {
                                continue;
                            }
                            let [cr, cg, cb, ca] = chunks[(row * gw + col) as usize];
                            if ca > 0 {
                                blend_pm_pixel_over(
                                    line_pixmap.pixels_mut(),
                                    (py * sw_i + px) as usize,
                                    cr,
                                    cg,
                                    cb,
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
                        if py < 0 || py >= sh_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= sw_i {
                                continue;
                            }
                            let [r_m, g_m, b_m, _] = chunks[(row * gw + col) as usize];
                            let cov =
                                ((u16::from(r_m) + u16::from(g_m) + u16::from(b_m)) / 3) as u8;
                            if cov > 0 {
                                blend_pm_pixel_over(
                                    line_pixmap.pixels_mut(),
                                    (py * sw_i + px) as usize,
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

    let fit_scale = (max_text_width / line_adv.max(1.0)).min(1.0);
    let text_cx = pad + 0.5 * line_adv;
    let text_cy = pad + 0.5 * line_h;
    let transform = Transform::from_translate(-text_cx, -text_cy)
        .post_scale(fit_scale, fit_scale)
        .post_translate(center_x, center_y);
    let paint = PixmapPaint {
        opacity: 1.0,
        quality: FilterQuality::Bilinear,
        ..Default::default()
    };
    dst.draw_pixmap(0, 0, line_pixmap.as_ref(), &paint, transform, None);
}

/// Rasterizes a `SlateClip` at exact `(width × height)` resolution in pure Rust.
pub fn render_slate_rgba(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    slate: &SlateClip,
    width: u32,
    height: u32,
) -> Result<RasterizedSlateFrame, String> {
    slate.validate().map_err(|e| e.to_string())?;
    if width < 2 || height < 2 || width > MAX_SLATE_RASTER_DIM || height > MAX_SLATE_RASTER_DIM {
        return Err(format!(
            "Slate dimensions {width}x{height} must be within 2..={MAX_SLATE_RASTER_DIM}."
        ));
    }

    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| format!("Failed to allocate {width}x{height} slate Pixmap."))?;
    let w_f = width as f32;
    let h_f = height as f32;

    // 1. Solid or diagonal gradient background (`(0, 0) -> (w, h)` in top-down space,
    //    matching CoreGraphics `(0, h) -> (w, 0)` in bottom-up space).
    let [bg_r, bg_g, bg_b] = parse_hex_rgb(&slate.background_hex, [0x14, 0x14, 0x16]);
    let bg_color = Color::from_rgba8(bg_r, bg_g, bg_b, 255);
    let full_rect = Rect::from_xywh(0.0, 0.0, w_f, h_f)
        .ok_or_else(|| "Invalid slate canvas rect.".to_owned())?;

    if let Some(ref end_hex) = slate.gradient_end_hex
        && !end_hex.trim().is_empty()
    {
        let [er, eg, eb] = parse_hex_rgb(end_hex, [bg_r, bg_g, bg_b]);
        let end_color = Color::from_rgba8(er, eg, eb, 255);
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w_f, h_f),
            vec![
                GradientStop::new(0.0, bg_color),
                GradientStop::new(1.0, end_color),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: true,
                ..Default::default()
            };
            pixmap.fill_rect(full_rect, &paint, Transform::identity(), None);
        } else {
            pixmap.fill(bg_color);
        }
    } else {
        pixmap.fill(bg_color);
    }

    // 2. Centered brand accent bar (`slate.accent_hex`, default Ugli Pulp `#FF5500`)
    let portrait = height > width;
    let max_text_w = w_f * if portrait { 0.80 } else { 0.76 };
    let short_edge = w_f.min(h_f);
    let accent_w = w_f * if portrait { 0.22 } else { 0.14 };
    let accent_h = (short_edge * 0.009).max(4.0);
    let accent_x = (w_f - accent_w) * 0.5;
    let accent_y = h_f * 0.44 - accent_h;
    if let Some(pill_path) =
        rounded_rect_skia_path(accent_x, accent_y, accent_w, accent_h, accent_h * 0.5)
    {
        let [ar, ag, ab] = parse_hex_rgb(&slate.accent_hex, [0xFF, 0x55, 0x00]);
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(ar, ag, ab, 255);
        pixmap.fill_path(
            &pill_path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // 3. Title (`#FBE8C2` warm Pith, Bold, `center_y = 0.52 * h`) & Subtitle (`#D8D6D2`, Medium, `center_y = 0.60 * h`)
    if let Some(ref title) = slate.title
        && !title.trim().is_empty()
    {
        draw_centered_fitted_line(
            &mut pixmap,
            font_system,
            swash_cache,
            title,
            "Inter",
            Weight::BOLD,
            short_edge * 0.085,
            [0xFB, 0xE8, 0xC2],
            w_f * 0.5,
            h_f * 0.52,
            max_text_w,
        );
    }
    if let Some(ref subtitle) = slate.subtitle
        && !subtitle.trim().is_empty()
    {
        draw_centered_fitted_line(
            &mut pixmap,
            font_system,
            swash_cache,
            subtitle,
            "Inter",
            Weight::MEDIUM,
            short_edge * 0.044,
            [0xD8, 0xD6, 0xD2],
            w_f * 0.5,
            h_f * 0.60,
            max_text_w,
        );
    }

    Ok(RasterizedSlateFrame {
        width,
        height,
        straight_rgba: demultiply_pixmap_rgba(&pixmap),
    })
}

fn atomic_temp_sibling(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stem = dest.file_name().and_then(|n| n.to_str()).unwrap_or("frame");
    parent.join(format!(".{stem}.{}.tmp", Uuid::now_v7()))
}

/// Atomically writes a straight-alpha RGBA8 buffer as a lossless `RGB_ALPHA` `.pam` image.
/// Works on 100% of FFmpeg builds (zero `zlib` requirement) with zero compression overhead.
pub fn write_rgba_pam(
    dest: &Path,
    width: u32,
    height: u32,
    straight_rgba: &[u8],
) -> Result<(), String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "PAM buffer size overflow.".to_owned())?;
    if straight_rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 ({expected}).",
            straight_rgba.len()
        ));
    }
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating directory `{}`: {e}", parent.display()))?;
    }
    let tmp = atomic_temp_sibling(dest);
    let header = format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    );
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(header.as_bytes())?;
        f.write_all(straight_rgba)?;
        f.flush()
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed writing PAM `{}`: {e}", dest.display()));
    }
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing PAM `{}`: {e}", dest.display())
    })
}

/// Atomically writes a straight-alpha RGBA8 buffer as a lossless 8-bit RGBA `.png` image.
pub fn write_rgba_png(
    dest: &Path,
    width: u32,
    height: u32,
    straight_rgba: &[u8],
) -> Result<(), String> {
    let img = RgbaImage::from_raw(width, height, straight_rgba.to_vec()).ok_or_else(|| {
        format!(
            "RGBA buffer length {} does not match {width}x{height}x4.",
            straight_rgba.len()
        )
    })?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating directory `{}`: {e}", parent.display()))?;
    }
    let tmp = atomic_temp_sibling(dest);
    if let Err(e) = img.save_with_format(&tmp, ImageFormat::Png) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed writing PNG `{}`: {e}", dest.display()));
    }
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing PNG `{}`: {e}", dest.display())
    })
}

/// Renders and writes a branded `SlateClip` directly to a `.png` file.
pub fn write_branded_slate_png(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    slate: &SlateClip,
    width: u32,
    height: u32,
    dest: &Path,
) -> Result<RasterizedSlateFrame, String> {
    let frame = render_slate_rgba(font_system, swash_cache, slate, width, height)?;
    write_rgba_png(dest, frame.width, frame.height, &frame.straight_rgba)?;
    Ok(frame)
}

/// Renders and writes a branded `SlateClip` directly to a `.pam` file.
pub fn write_branded_slate_pam(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    slate: &SlateClip,
    width: u32,
    height: u32,
    dest: &Path,
) -> Result<RasterizedSlateFrame, String> {
    let frame = render_slate_rgba(font_system, swash_cache, slate, width, height)?;
    write_rgba_pam(dest, frame.width, frame.height, &frame.straight_rgba)?;
    Ok(frame)
}
