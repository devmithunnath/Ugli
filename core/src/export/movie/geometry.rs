//! Render geometry and encoder sizing shared by native playback, previews and movie delivery.
use crate::model::{
    project::ProjectCanvas,
    source::{FramingMode, SourceFraming},
};

#[derive(Clone, Copy)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieSize {
    pub width: f64,
    pub height: f64,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn even_movie_pixels(value: f64) -> u32 {
    ((value.round() as u32) / 2 * 2).max(2)
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_canvas_size(
    canvas: ProjectCanvas,
    first: Option<MovieSize>,
    included: Option<MovieSize>,
    small_vertical: bool,
) -> MovieSize {
    let landscape = MovieSize {
        width: 1920.,
        height: 1080.,
    };
    let portrait = if small_vertical {
        MovieSize {
            width: 720.,
            height: 1280.,
        }
    } else {
        MovieSize {
            width: 1080.,
            height: 1920.,
        }
    };
    match canvas {
        ProjectCanvas::Legacy => included.or(first).map_or(landscape, |s| MovieSize {
            width: even_movie_pixels(s.width).into(),
            height: even_movie_pixels(s.height).into(),
        }),
        ProjectCanvas::Vertical9x16 => portrait,
        ProjectCanvas::MatchFirstVideo if first.is_some_and(|s| s.height > s.width) => portrait,
        _ => landscape,
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MoviePlacement {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub oriented_width: f64,
    pub oriented_height: f64,
    pub scaled_width: u32,
    pub scaled_height: u32,
    pub pad_x: u32,
    pub pad_y: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub rotation_override: u16,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn place_movie_source(
    source: MovieSize,
    canvas: MovieSize,
    framing: SourceFraming,
) -> MoviePlacement {
    let w = even_movie_pixels(canvas.width);
    let h = even_movie_pixels(canvas.height);
    let rotation = framing.rotation_override % 360;
    let (ow, oh) = if rotation % 180 == 90 {
        (source.height.max(1.), source.width.max(1.))
    } else {
        (source.width.max(1.), source.height.max(1.))
    };
    let sx = f64::from(w) / ow;
    let sy = f64::from(h) / oh;
    let fit = framing.mode == FramingMode::Fit;
    let ratio = if fit { sx.min(sy) } else { sx.max(sy) };
    let scaled = |edge, max: u32| {
        if fit {
            even_movie_pixels(edge).min(max)
        } else {
            even_movie_pixels(edge).max(max)
        }
    };
    let sw = scaled(ow * ratio, w);
    let sh = scaled(oh * ratio, h);
    let crop = |extra: u32, offset: f64| {
        let bias = if offset.is_finite() {
            offset.clamp(-1., 1.)
        } else {
            0.
        };
        (f64::from(extra) * 0.5 * (1. + bias)).round() as u32
    };
    MoviePlacement {
        canvas_width: w,
        canvas_height: h,
        oriented_width: ow,
        oriented_height: oh,
        scaled_width: sw,
        scaled_height: sh,
        pad_x: w.saturating_sub(sw) / 2,
        pad_y: h.saturating_sub(sh) / 2,
        crop_x: crop(sw.saturating_sub(w), framing.offset_x),
        crop_y: crop(sh.saturating_sub(h), framing.offset_y),
        rotation_override: rotation,
    }
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieRate {
    pub numerator: u32,
    pub denominator: u32,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_output_rate(vertical: bool, numerator: u32, denominator: u32) -> MovieRate {
    let den = denominator.max(1);
    let rate = f64::from(numerator) / f64::from(den);
    if !vertical && (24.0..=60.).contains(&rate) {
        MovieRate {
            numerator,
            denominator: den,
        }
    } else {
        MovieRate {
            numerator: if !vertical && rate > 60. { 60 } else { 30 },
            denominator: 1,
        }
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_rounded_duration(duration: i64, fps: f64) -> f64 {
    if !fps.is_finite() || fps <= 0. {
        return 0.;
    }
    ((duration as f64 / crate::time::FLICKS_PER_SECOND as f64 * fps)
        .round()
        .max(1.))
        / fps
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_over_short_limit(duration: i64, vertical: bool, fps: f64) -> bool {
    vertical
        && fps.is_finite()
        && fps > 0.
        && (duration as f64 / crate::time::FLICKS_PER_SECOND as f64 * fps).round()
            > (180. * fps).round()
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieSlice {
    pub source: MovieSize,
    pub canvas: MovieSize,
    pub framing: SourceFraming,
    pub hdr: bool,
    pub span: crate::api::dto::KeptRecord,
    pub track_end: f64,
    pub input: u32,
    pub segment: u32,
    pub rate: MovieRate,
}
/// Normalize source frames before applying ordered picture layers.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_video_slice(slice: MovieSlice) -> String {
    movie_video_slice_with_reframe(slice, None)
}

fn piecewise_crop_axis_expr(points: &[(f64, f64)], extra: u32) -> String {
    if extra == 0 || points.is_empty() {
        return "0".into();
    }
    let min_v = points.iter().map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
    let max_v = points
        .iter()
        .map(|(_, v)| *v)
        .fold(f64::NEG_INFINITY, f64::max);
    if (max_v - min_v) <= 1.5 || points.len() == 1 {
        return format!(
            "{}",
            points[0].1.round().clamp(0.0, f64::from(extra)) as u32
        );
    }
    let last_val = points[points.len() - 1].1.clamp(0.0, f64::from(extra));
    let mut expr = format!("{last_val:.2}");
    for pair in points.windows(2).rev() {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        let dt = (t1 - t0).max(1e-4);
        let slope = (c1 - c0) / dt;
        let seg_expr = if slope.abs() < 1e-4 {
            format!("{c0:.2}")
        } else if slope >= 0.0 {
            format!("{c0:.2}+{slope:.4}*(t-{t0:.4})")
        } else {
            format!("{c0:.2}{slope:.4}*(t-{t0:.4})")
        };
        expr = format!("if(lt(t,{t1:.4}),{seg_expr},{expr})");
    }
    format!("clip({expr},0,{extra})")
}

/// Computed foreground geometry for `ReframeBackdropMode::AmbientBlur` cinema framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AmbientBlurGeometry {
    pub fg_scaled_width: u32,
    pub fg_scaled_height: u32,
    pub fg_crop_width: u32,
    pub fg_crop_height: u32,
    pub fg_overlay_x: u32,
    pub fg_overlay_y: u32,
}

pub(crate) fn compute_ambient_blur_geometry(
    src_w: u32,
    src_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    height_ratio: f64,
) -> AmbientBlurGeometry {
    let even = |v: f64, lo: u32, hi: u32| -> u32 {
        let clamped = (v.round() as u32).clamp(lo, hi);
        let e = clamped & !1;
        e.max(lo.max(2))
    };
    let sw = f64::from(src_w.max(2));
    let sh = f64::from(src_h.max(2));
    let ratio = if height_ratio.is_finite() {
        height_ratio.clamp(0.35, 0.90)
    } else {
        0.62
    };
    let mut fg_h = even(f64::from(canvas_h) * ratio, 2, canvas_h);
    let mut fg_scaled_w = ((f64::from(fg_h) * (sw / sh)).round() as u32).max(2) & !1;
    if fg_scaled_w < 2 {
        fg_scaled_w = 2;
    }
    if fg_scaled_w < canvas_w {
        fg_scaled_w = canvas_w & !1;
        fg_h = even(f64::from(fg_scaled_w) * (sh / sw), 2, canvas_h);
    }
    let fg_crop_w = fg_scaled_w.min(canvas_w) & !1;
    let fg_crop_h = fg_h.min(canvas_h) & !1;
    let fg_overlay_x = (canvas_w.saturating_sub(fg_crop_w) / 2) & !1;
    // Upper-balanced cinema placement (42% of free vertical margin above, 58% below)
    // preserves natural top headroom while leaving a clean ambient-blur lower third for captions.
    let free_y = canvas_h.saturating_sub(fg_crop_h);
    let fg_overlay_y = (((f64::from(free_y) * 0.42).round() as u32).min(free_y)) & !1;
    AmbientBlurGeometry {
        fg_scaled_width: fg_scaled_w.max(fg_crop_w.max(2)),
        fg_scaled_height: fg_crop_h.max(2),
        fg_crop_width: fg_crop_w.max(2),
        fg_crop_height: fg_crop_h.max(2),
        fg_overlay_x,
        fg_overlay_y,
    }
}

/// Build an unlabeled single-frame `-vf` filtergraph for `ReframeBackdropMode::AmbientBlur`
/// (used by freeze frames, Depth Hero matting, and cover-frame exports).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_ambient_blur_single_frame_vf(
    rotation_override: u16,
    eff_w: u32,
    eff_h: u32,
    canvas_w: u32,
    canvas_h: u32,
    height_ratio: f64,
    focus_x: f64,
    include_bt709_setparams: bool,
) -> String {
    let geom = compute_ambient_blur_geometry(eff_w, eff_h, canvas_w, canvas_h, height_ratio);
    let extra_x = geom.fg_scaled_width.saturating_sub(geom.fg_crop_width);
    let crop_x = (focus_x.clamp(0.0, 1.0) * f64::from(geom.fg_scaled_width)
        - 0.5 * f64::from(geom.fg_crop_width))
    .clamp(0.0, f64::from(extra_x))
    .round() as u32;
    let mut pre = Vec::new();
    match rotation_override {
        90 => pre.push("transpose=1".to_owned()),
        180 => pre.push("hflip,vflip".to_owned()),
        270 => pre.push("transpose=2".to_owned()),
        _ => {}
    }
    let pre_str = if pre.is_empty() {
        String::new()
    } else {
        format!("{},", pre.join(","))
    };
    let tail = if include_bt709_setparams {
        ",setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
    } else {
        ""
    };
    format!(
        "{pre_str}split=2[abg][afg];[abg]scale={canvas_w}:{canvas_h}:force_original_aspect_ratio=increase:flags=bilinear,crop={canvas_w}:{canvas_h},gblur=sigma=28,hue=b=-1.2:s=0.88,setsar=1[abgf];[afg]scale={}:{}:flags=lanczos,setsar=1,crop={}:{}:{crop_x}:0[afgf];[abgf][afgf]overlay=x={}:y={}:shortest=1{tail}",
        geom.fg_scaled_width,
        geom.fg_scaled_height,
        geom.fg_crop_width,
        geom.fg_crop_height,
        geom.fg_overlay_x,
        geom.fg_overlay_y,
    )
}

/// Internal slice builder supporting `YuNet` ONNX dynamic `9:16` speaker-pan `crop` expressions (`LITE-06`)
/// and smart ambient-blur close-up reframing (`LITE-36`).
pub(crate) fn movie_video_slice_with_reframe(
    slice: MovieSlice,
    reframe: Option<&crate::media::face_onnx::SourceReframeTrack>,
) -> String {
    let MovieSlice {
        source,
        canvas,
        framing,
        hdr,
        span,
        track_end,
        input,
        segment,
        rate,
    } = slice;
    let mode = framing.mode;
    let p = place_movie_source(source, canvas, framing);
    let sec = |t: i64| t as f64 / crate::time::FLICKS_PER_SECOND as f64;
    let start = sec(span.start_flicks);
    let end = sec(span.end_flicks);
    let rate_value = rate.numerator.max(1) as f64 / rate.denominator.max(1) as f64;
    let duration = (end - start).max(1. / rate_value);
    let mut filters = Vec::new();
    if end > track_end - 0.5 {
        filters.push(format!(
            "tpad=stop_mode=clone:stop_duration={:.6}",
            (end - track_end + 1.).max(1.)
        ));
    }
    filters.push(format!("trim=start={start:.6}:end={end:.6},setpts=PTS-STARTPTS,fps=fps={}/{}:round=near,tpad=stop_mode=clone:stop_duration=0.5,trim=duration={duration:.6},setpts=PTS-STARTPTS",rate.numerator,rate.denominator));
    match p.rotation_override {
        90 => filters.push("transpose=1".into()),
        180 => filters.push("hflip,vflip".into()),
        270 => filters.push("transpose=2".into()),
        _ => {}
    }
    if hdr {
        filters.push("format=gbrpf32le,tonemap=hable:desat=0".into());
    }
    let matrix = if hdr {
        ":out_color_matrix=bt709:out_range=tv"
    } else {
        ""
    };
    if mode == FramingMode::Fill
        && let Some(track) = reframe.filter(|t| {
            t.enabled
                && !t.keyframes.is_empty()
                && t.backdrop_mode == crate::media::face_onnx::ReframeBackdropMode::AmbientBlur
        })
    {
        let (eff_w, eff_h) = if matches!(p.rotation_override, 90 | 270) {
            (
                (source.height.round() as u32).max(2),
                (source.width.round() as u32).max(2),
            )
        } else {
            (
                (source.width.round() as u32).max(2),
                (source.height.round() as u32).max(2),
            )
        };
        let geom = compute_ambient_blur_geometry(
            eff_w,
            eff_h,
            p.canvas_width,
            p.canvas_height,
            track.framing_height_ratio.unwrap_or(0.62),
        );
        let start_ms = start * 1000.0;
        let end_ms = end * 1000.0;
        let extra_x = geom.fg_scaled_width.saturating_sub(geom.fg_crop_width);
        let mut interior: Vec<f64> = track
            .keyframes
            .iter()
            .map(|kf| kf.time_ms as f64)
            .filter(|&tms| tms > start_ms + 5.0 && tms < end_ms - 5.0)
            .collect();
        if interior.len() > 28 {
            let step = interior.len().div_ceil(28);
            interior = interior.into_iter().step_by(step).collect();
        }
        let mut sample_ms = Vec::with_capacity(interior.len() + 2);
        sample_ms.push(start_ms);
        sample_ms.extend(interior);
        if end_ms > start_ms + 1.0 {
            sample_ms.push(end_ms);
        }
        let mut pts_x = Vec::with_capacity(sample_ms.len());
        for tms in sample_ms {
            let (fx, _) = track.focus_at_ms(tms);
            let cx = (fx * f64::from(geom.fg_scaled_width) - 0.5 * f64::from(geom.fg_crop_width))
                .clamp(0.0, f64::from(extra_x));
            let local_t = ((tms - start_ms) / 1000.0).clamp(0.0, duration);
            pts_x.push((local_t, cx));
        }
        let x_expr = piecewise_crop_axis_expr(&pts_x, extra_x);
        let fg_crop = if x_expr.bytes().all(|b| b.is_ascii_digit()) {
            format!(
                "crop={}:{}:{x_expr}:0",
                geom.fg_crop_width, geom.fg_crop_height
            )
        } else {
            format!(
                "crop=w={}:h={}:x='{x_expr}':y=0",
                geom.fg_crop_width, geom.fg_crop_height
            )
        };
        let pre = filters.join(",");
        let bg_lbl = format!("v{segment}_abg");
        let fg_lbl = format!("v{segment}_afg");
        let bgf_lbl = format!("v{segment}_abgf");
        let fgf_lbl = format!("v{segment}_afgf");
        return format!(
            "[{input}:v]{pre},split=2[{bg_lbl}][{fg_lbl}];\
             [{bg_lbl}]scale={}:{}:force_original_aspect_ratio=increase:flags=bilinear{matrix},crop={}:{},gblur=sigma=28,hue=b=-1.2:s=0.88,setsar=1[{bgf_lbl}];\
             [{fg_lbl}]scale={}:{}:flags=lanczos{matrix},setsar=1,{fg_crop}[{fgf_lbl}];\
             [{bgf_lbl}][{fgf_lbl}]overlay=x={}:y={}:shortest=1,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,format=yuv420p[v{segment}]",
            p.canvas_width,
            p.canvas_height,
            p.canvas_width,
            p.canvas_height,
            geom.fg_scaled_width,
            geom.fg_scaled_height,
            geom.fg_overlay_x,
            geom.fg_overlay_y,
        );
    }
    filters.push(format!(
        "scale={}:{}:flags=lanczos{matrix},setsar=1",
        p.scaled_width, p.scaled_height
    ));
    filters.push(match mode {
        FramingMode::Fill => {
            if let Some(track) = reframe.filter(|t| t.enabled && !t.keyframes.is_empty()) {
                let start_ms = start * 1000.0;
                let end_ms = end * 1000.0;
                let extra_x = p.scaled_width.saturating_sub(p.canvas_width);
                let extra_y = p.scaled_height.saturating_sub(p.canvas_height);
                let to_crop = |fx: f64, fy: f64| -> (f64, f64) {
                    let cx = (fx * f64::from(p.scaled_width) - 0.5 * f64::from(p.canvas_width))
                        .clamp(0.0, f64::from(extra_x));
                    let cy = (fy * f64::from(p.scaled_height) - 0.5 * f64::from(p.canvas_height))
                        .clamp(0.0, f64::from(extra_y));
                    (cx, cy)
                };
                let mut interior: Vec<f64> = track
                    .keyframes
                    .iter()
                    .map(|kf| kf.time_ms as f64)
                    .filter(|&tms| tms > start_ms + 5.0 && tms < end_ms - 5.0)
                    .collect();
                if interior.len() > 28 {
                    let step = interior.len().div_ceil(28);
                    interior = interior.into_iter().step_by(step).collect();
                }
                let mut sample_ms = Vec::with_capacity(interior.len() + 2);
                sample_ms.push(start_ms);
                sample_ms.extend(interior);
                if end_ms > start_ms + 1.0 {
                    sample_ms.push(end_ms);
                }
                let mut pts_x = Vec::with_capacity(sample_ms.len());
                let mut pts_y = Vec::with_capacity(sample_ms.len());
                for tms in sample_ms {
                    let (fx, fy) = track.focus_at_ms(tms);
                    let (cx, cy) = to_crop(fx, fy);
                    let local_t = ((tms - start_ms) / 1000.0).clamp(0.0, duration);
                    pts_x.push((local_t, cx));
                    pts_y.push((local_t, cy));
                }
                let x_expr = piecewise_crop_axis_expr(&pts_x, extra_x);
                let y_expr = piecewise_crop_axis_expr(&pts_y, extra_y);
                if x_expr.bytes().all(|b| b.is_ascii_digit())
                    && y_expr.bytes().all(|b| b.is_ascii_digit())
                {
                    format!(
                        "crop={}:{}:{x_expr}:{y_expr}",
                        p.canvas_width, p.canvas_height
                    )
                } else {
                    format!(
                        "crop=w={}:h={}:x='{x_expr}':y='{y_expr}'",
                        p.canvas_width, p.canvas_height
                    )
                }
            } else {
                format!(
                    "crop={}:{}:{}:{}",
                    p.canvas_width, p.canvas_height, p.crop_x, p.crop_y
                )
            }
        }
        FramingMode::Fit => format!(
            "pad={}:{}:{}:{}:color=0x15171C",
            p.canvas_width, p.canvas_height, p.pad_x, p.pad_y
        ),
    });
    filters.push(
        "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv,format=yuv420p"
            .into(),
    );
    format!("[{input}:v]{}[v{segment}]", filters.join(","))
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieEncoder {
    pub bitrate: u32,
    pub gop: u32,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_encoder(
    width: u32,
    height: u32,
    vertical: bool,
    small: bool,
    fps: f64,
) -> MovieEncoder {
    let bitrate = if vertical {
        if small { 6_000_000 } else { 10_000_000 }
    } else {
        width
            .saturating_mul(height)
            .saturating_mul(5)
            .clamp(4_000_000, 20_000_000)
    };
    MovieEncoder {
        bitrate,
        gop: ((fps * 2.).round() as u32).max(30),
    }
}
/// Play a bounded opening while a long effect-bearing delivery is still encoding.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn movie_preview_lead(duration: f64, position: f64) -> Option<f64> {
    (duration.is_finite() && duration >= 30. && (0.0..4.).contains(&position)).then_some(6.)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_dimensions_follow_inclusion_and_portrait_fit_preserves_the_entire_picture() {
        let portrait = MovieSize {
            width: 721.,
            height: 1281.,
        };
        let wide = MovieSize {
            width: 1280.,
            height: 720.,
        };
        let legacy = movie_canvas_size(ProjectCanvas::Legacy, Some(wide), Some(portrait), false);
        assert_eq!((legacy.width, legacy.height), (720., 1280.));
        let fit = place_movie_source(wide, legacy, SourceFraming::default());
        assert_eq!(
            (fit.crop_x, fit.crop_y, fit.scaled_width, fit.pad_y),
            (0, 0, 720, 438)
        );
        let fps = 30000. / 1001.;
        assert!(!movie_over_short_limit(
            180 * crate::time::FLICKS_PER_SECOND,
            true,
            fps
        ));
    }
}
