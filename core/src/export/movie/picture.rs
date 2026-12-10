//! Emit bounded FFmpeg operations from validated source-local picture edits.
use super::MovieRenderPlan;
use crate::{
    api::dto::KeptRecord,
    export::ExportError,
    model::{color::ColorGradeScope, zoom::ZoomEasing},
    time::FLICKS_PER_SECOND,
};
use std::path::Path;

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieLut {
    pub source_path: String,
    pub staging_name: String,
}

fn seconds(t: i64) -> f64 {
    t as f64 / FLICKS_PER_SECOND as f64
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MoviePixels {
    pub width: u32,
    pub height: u32,
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn overlay_paths(&self) -> Vec<String> {
        self.overlays.iter().map(|o| o.asset_path.clone()).collect()
    }

    pub fn movie_luts(&self) -> Vec<MovieLut> {
        self.grades
            .iter()
            .enumerate()
            .filter(|(_, g)| g.lut_intensity > 0.)
            .filter_map(|(i, g)| {
                Some(MovieLut {
                    source_path: g.lut_path.clone()?,
                    staging_name: format!("grade{i}.cube"),
                })
            })
            .collect()
    }

    pub fn grade_filters(&self, source: &str, segment: u32, camera_scope: bool) -> String {
        let Some((i, g)) = self
            .grades
            .iter()
            .enumerate()
            .find(|(_, g)| g.source_id == source)
        else {
            return String::new();
        };
        if g.scope == ColorGradeScope::CameraOnly && !camera_scope {
            return String::new();
        }
        let mut chain = Vec::new();
        if g.exposure != 0. {
            chain.push(format!("exposure=exposure={}", g.exposure));
        }
        if g.contrast != 1. {
            // Bit-depth-independent (`minval`/`maxval`): `exposure` outputs `gbrpf32le` which
            // FFmpeg converts to `yuv444p10le` (`0..1023`), so hardcoded 8-bit `16..235` crushes
            // luma into dark posterized orange (`LITE-31`).
            chain.push(format!(
                "lutyuv=y='clip((val-(minval+maxval)/2)*{}+(minval+maxval)/2,minval,maxval)'",
                g.contrast
            ));
        }
        if g.saturation != 1. {
            chain.push(format!("hue=s={}", g.saturation));
        }
        if g.temperature_k != 6500. {
            chain.push(format!("colortemperature=temperature={}", g.temperature_k));
        }
        if g.tint != 0. {
            chain.push(format!("colorbalance=gm={}", g.tint / 200.));
        }
        if g.lut_path.is_some() && g.lut_intensity > 0. {
            let lut = format!("lut3d=file=grade{i}.cube");
            if g.lut_intensity == 1. {
                chain.push(lut);
            } else {
                chain.push(format!("split[lutbase{segment}][lutin{segment}];[lutin{segment}]{lut}[lutout{segment}];[lutbase{segment}][lutout{segment}]blend=all_expr='A+(B-A)*{}'",g.lut_intensity));
            }
        }
        chain.join(",")
    }

    /// Only intersecting sections enter the expression. The first matching section wins,
    /// matching the model evaluator. Evaluate on the source clock even after a cut.
    pub fn zoom_filters(
        &self,
        span: KeptRecord,
        width: u32,
        height: u32,
        rate: &str,
    ) -> Result<String, ExportError> {
        let fps = parse_rate(rate).ok_or(ExportError::InvalidMetadata)?;
        let mut scale = "1".to_owned();
        let mut cx = "0.5".to_owned();
        let mut cy = cx.clone();
        let source_start = seconds(span.start_flicks);
        let t = format!("({source_start}+in/{fps})");
        let mut active = false;
        for z in self.zooms.iter().rev().filter(|z| {
            z.source_id == span.source_id
                && z.start_flicks < span.end_flicks
                && z.end_flicks > span.start_flicks
        }) {
            active = true;
            let a = seconds(z.start_flicks);
            let b = seconds(z.end_flicks);
            let ramp = |ms: u32| (f64::from(ms) / 1000.).min((b - a) * 0.30);
            let mut p = "1".to_string();
            if z.ease_in_ms > 0 {
                p = format!("min({p},({t}-{a})/{})", ramp(z.ease_in_ms));
            }
            if z.ease_out_ms > 0 {
                p = format!("min({p},({b}-{t})/{})", ramp(z.ease_out_ms));
            }
            let smooth = match z.easing {
                ZoomEasing::Linear => "ld(0)",
                ZoomEasing::EaseInOutCubic => {
                    "if(lt(ld(0),0.5),4*pow(ld(0),3),1-pow(2-2*ld(0),3)/2)"
                }
                ZoomEasing::SmoothSpring => "pow(ld(0),3)*(ld(0)*(ld(0)*6-15)+10)",
            };
            let when = format!("gte({t},{a})*lt({t},{b})");
            let has_drift = z.start_scale.is_some()
                || z.end_scale.is_some()
                || z.start_focus_x.is_some()
                || z.start_focus_y.is_some()
                || z.end_focus_x.is_some()
                || z.end_focus_y.is_some();
            if has_drift {
                let s0 = z.start_scale.unwrap_or(1.0);
                let s1 = z.end_scale.unwrap_or(z.scale);
                let fx0 = z.start_focus_x.unwrap_or(z.focus_x);
                let fx1 = z.end_focus_x.unwrap_or(z.focus_x);
                let fy0 = z.start_focus_y.unwrap_or(z.focus_y);
                let fy1 = z.end_focus_y.unwrap_or(z.focus_y);
                let dur = (b - a).max(0.001);
                let frac = format!("clip(({t}-{a})/{dur},0,1)");
                scale = format!(
                    "if({when},st(0,{frac});{s0}+({})*({smooth}),{scale})",
                    s1 - s0
                );
                cx = format!(
                    "if({when},st(0,{frac});{fx0}+({})*({smooth}),{cx})",
                    fx1 - fx0
                );
                cy = format!(
                    "if({when},st(0,{frac});{fy0}+({})*({smooth}),{cy})",
                    fy1 - fy0
                );
            } else {
                scale = format!("if({when},st(0,{p});1+{}*({smooth}),{scale})", z.scale - 1.);
                let denom = (z.scale - 1.).max(0.0001);
                let center = |focus: f64, other: String| {
                    format!("if({when},0.5+{}*(zoom-1)/{},{other})", focus - 0.5, denom)
                };
                cx = center(z.focus_x, cx);
                cy = center(z.focus_y, cy);
            }
        }
        if !active {
            return Ok(String::new());
        }
        Ok(format!(
            "zoompan=z='{scale}':x='clip(iw*({cx})-iw/(2*zoom),0,iw-iw/zoom)':y='clip(ih*({cy})-ih/(2*zoom),0,ih-ih/zoom)':d=1:s={width}x{height}:fps={rate},setsar=1"
        ))
    }

    /// Additional media is introduced through ordinary file inputs; filenames never enter the graph.
    pub fn overlay_graph(
        &self,
        span: KeptRecord,
        segment: u32,
        canvas: MoviePixels,
        rate: &str,
        first_input: u32,
        base: &str,
    ) -> Result<String, ExportError> {
        self.overlay_graph_filtered(
            span,
            segment,
            canvas,
            rate,
            first_input,
            base,
            None,
            &format!("mediaout{segment}"),
        )
    }
}

impl super::MovieRenderPlan {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn overlay_graph_filtered(
        &self,
        span: KeptRecord,
        segment: u32,
        canvas: MoviePixels,
        rate: &str,
        first_input: u32,
        base: &str,
        behind_subject_filter: Option<bool>,
        out_label: &str,
    ) -> Result<String, ExportError> {
        let MoviePixels { width, height } = canvas;
        parse_rate(rate).ok_or(ExportError::InvalidMetadata)?;
        if !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(ExportError::InvalidEdit);
        }
        let tag_prefix = match behind_subject_filter {
            Some(true) => "bcard",
            Some(false) => "fcard",
            None => "card",
        };
        let mut parts = vec![];
        let mut under = base.to_owned();
        // Composite V2 (track_index == 0) before V3 (track_index == 1) and honor explicit `z_index` (`GFX-03`).
        let mut ordered: Vec<(usize, &crate::model::overlay::MediaOverlay)> = self
            .overlays
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                !o.uses_post_xfade_sequence_clock()
                    && !o.asset_path.trim().is_empty()
                    && behind_subject_filter.is_none_or(|want| o.behind_subject == want)
                    && (o.instance_id.is_none() || o.instance_id == span.instance_id)
                    && o.source_id == span.source_id
                    && o.start_flicks < span.end_flicks
                    && o.end_flicks > span.start_flicks
            })
            .collect();
        ordered.sort_by_key(|(i, o)| (o.track_index, o.z_index, *i));
        for (i, o) in ordered {
            let base_w = o.width * f64::from(width);
            let base_h = o.height * f64::from(height);
            let cx = o.x * f64::from(width) + 0.5 * base_w;
            let cy = o.y * f64::from(height) + 0.5 * base_h;
            let eff_scale = if o.scale.is_finite() {
                o.scale.clamp(0.05, 4.0)
            } else {
                1.0
            };
            let w = (base_w * eff_scale).round().max(1.);
            let h = (base_h * eff_scale).round().max(1.);
            let x = (cx - 0.5 * w).round();
            let y = (cy - 0.5 * h).round();
            let delay = seconds((o.start_flicks - span.start_flicks).max(0));
            let clip_offset = seconds((span.start_flicks - o.start_flicks).max(0));
            let trim_in_sec = (o.source_in_ms as f64) / 1000.0;
            let offset = seconds(o.source_offset_flicks) + trim_in_sec + clip_offset;
            let asset_cap_sec = o
                .graphic_asset_id
                .as_deref()
                .and_then(|gid| self.graphic_assets.iter().find(|g| g.id == gid))
                .map(|g| (g.duration_ms.saturating_sub(o.source_in_ms) as f64 / 1000.0).max(0.02));
            let raw_duration = asset_cap_sec
                .map(|cap| seconds(o.end_flicks - o.start_flicks).min(cap))
                .unwrap_or_else(|| seconds(o.end_flicks - o.start_flicks));
            let duration = match o.source_out_ms {
                Some(out_ms) if out_ms > o.source_in_ms => (((out_ms - o.source_in_ms) as f64)
                    / 1000.0)
                    .min(raw_duration)
                    .max(0.02),
                _ => raw_duration,
            };
            let stop = (delay + duration).min(seconds(
                o.end_flicks.min(span.end_flicks) - span.start_flicks,
            ));
            if stop <= delay {
                continue;
            }
            let id = format!("{tag_prefix}{segment}_{i}");
            let scale_stage = if let Some(kb) = o.ken_burns {
                let s0 = kb.start_scale.clamp(0.8, 2.5);
                let s1 = kb.end_scale.clamp(0.8, 2.5);
                let max_s = s0.max(s1).max(1.0);
                let big_w = ((w * max_s).round() as i64).max(w as i64);
                let big_h = ((h * max_s).round() as i64).max(h as i64);
                let dur_safe = duration.max(0.05);
                let pan_x_px = kb.pan_x * w * 0.25;
                let pan_y_px = kb.pan_y * h * 0.25;
                format!(
                    "scale={big_w}:{big_h},crop=w={w}:h={h}:x='clip((iw-ow)/2+({pan_x_px:.2})*min(t/{dur_safe:.3},1),0,iw-ow)':y='clip((ih-oh)/2+({pan_y_px:.2})*min(t/{dur_safe:.3},1),0,ih-oh)'"
                )
            } else {
                format!("scale={w}:{h}")
            };
            let chrome_stage = match o.frame_style {
                crate::model::overlay::OverlayFrameStyle::MacosWindow => {
                    let bar_h = (h * 0.065).round().clamp(20.0, 44.0) as i64;
                    let dot_r = (bar_h / 3).max(4);
                    let dot_y = (bar_h - dot_r) / 2;
                    format!(
                        ",pad=iw:ih+{bar_h}:0:{bar_h}:color=0x141416,drawbox=x=14:y={dot_y}:w={dot_r}:h={dot_r}:color=0xFF5F56:t=fill,drawbox=x={}:y={dot_y}:w={dot_r}:h={dot_r}:color=0xFFBD2E:t=fill,drawbox=x={}:y={dot_y}:w={dot_r}:h={dot_r}:color=0x27C93F:t=fill,scale={w}:{h}",
                        14 + dot_r + 8,
                        14 + (dot_r + 8) * 2
                    )
                }
                crate::model::overlay::OverlayFrameStyle::PhoneMockup => {
                    let bezel = (w.min(h) * 0.032).round().clamp(8.0, 24.0) as i64;
                    format!(
                        ",pad=iw+{}:ih+{}:{bezel}:{bezel}:color=0x141416,scale={w}:{h}",
                        bezel * 2,
                        bezel * 2
                    )
                }
                _ => String::new(),
            };
            let has_rotation = o.rotation_deg.is_finite() && o.rotation_deg.abs() > 1e-3;
            let rotate_stage = if has_rotation {
                let rad = o.rotation_deg.to_radians();
                format!(
                    ",rotate={rad:.6}:ow='rotw({rad:.6})':oh='roth({rad:.6})':c=0x00000000:bilinear=1"
                )
            } else {
                String::new()
            };
            let mut chain = format!(
                "[{}:v:0]setpts=PTS-STARTPTS,fps={rate},tpad=stop_mode=clone:stop_duration={},trim=start={offset}:duration={},setpts=PTS-STARTPTS,{scale_stage}{chrome_stage},setsar=1,format=rgba",
                first_input as usize + i,
                seconds(o.source_offset_flicks) + trim_in_sec + duration,
                stop - delay
            );
            let r = o.corner_radius * w.min(h);
            if r <= 0. && clip_offset <= 1e-6 {
                if o.opacity < 0.9999 {
                    chain.push_str(&format!(
                        ",colorchannelmixer=aa={:.5}",
                        o.opacity.clamp(0.0, 1.0)
                    ));
                }
                if o.fade_ms > 0 {
                    let f = (f64::from(o.fade_ms) / 1000.).min(duration * 0.5).max(0.01);
                    let out_st = (duration - f).max(0.0);
                    chain.push_str(&format!(
                        ",fade=t=in:st=0:d={f:.4}:alpha=1,fade=t=out:st={out_st:.4}:d={f:.4}:alpha=1"
                    ));
                }
                chain.push_str(&format!("{rotate_stage},setpts=PTS+{delay}/TB"));
            } else {
                let mask = if r > 0. {
                    format!(
                        "lte(hypot(max(abs(X+0.5-W/2)-W/2+{r},0),max(abs(Y+0.5-H/2)-H/2+{r},0)),{r})"
                    )
                } else {
                    "1".into()
                };
                let fade = if o.fade_ms > 0 {
                    let f = f64::from(o.fade_ms) / 1000.;
                    format!("clip(min((T+{clip_offset})/{f},({duration}-T-{clip_offset})/{f}),0,1)")
                } else {
                    "1".into()
                };
                chain.push_str(&format!(
                    ",geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='alpha(X,Y)*{}*{mask}*{fade}'{rotate_stage},setpts=PTS+{delay}/TB",
                    o.opacity
                ));
            }
            if o.shadow_opacity > 0. {
                let padding = (w.min(h) * 0.04).ceil().max(4.);
                let (sh_x, sh_y) = if has_rotation {
                    (
                        format!("'({cx:.2})-overlay_w/2'"),
                        format!("'({cy:.2})-overlay_h/2+{:.2}'", padding * 0.5),
                    )
                } else {
                    (format!("{}", x - padding), format!("{}", y - padding / 2.))
                };
                chain.push_str(&format!(",split[{id}][{id}sh];[{id}sh]pad=iw+{}:ih+{}:{padding}:{padding}:color=black@0,colorchannelmixer=rr=0:gg=0:bb=0:aa={},gblur=sigma={}:planes=8[{id}shadow];[{under}][{id}shadow]overlay=x={sh_x}:y={sh_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0[{id}bg]",padding*2.,padding*2.,o.shadow_opacity,padding/2.));
                under = format!("{id}bg");
            } else {
                chain.push_str(&format!("[{id}]"));
            }
            parts.push(chain);
            let (ovl_x, ovl_y) = if has_rotation {
                (
                    format!("'({cx:.2})-overlay_w/2'"),
                    format!("'({cy:.2})-overlay_h/2'"),
                )
            } else {
                (format!("{x}"), format!("{y}"))
            };
            parts.push(format!("[{under}][{id}]overlay=x={ovl_x}:y={ovl_y}:format=auto:alpha=straight:eof_action=pass:repeatlast=0:enable='gte(t,{delay})*lt(t,{stop})'[{id}out]"));
            under = format!("{id}out");
        }
        if !parts.is_empty() {
            parts.push(format!("[{under}]null[{out_label}]"));
        }
        Ok(parts.join(";"))
    }
}

fn parse_rate(rate: &str) -> Option<f64> {
    let (numerator, denominator) = rate.split_once('/').unwrap_or((rate, "1"));
    let num = numerator.parse::<u32>().ok()?;
    let den = denominator.parse::<u32>().ok()?;
    (num > 0 && den > 0).then_some(f64::from(num) / f64::from(den))
}

#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn check_movie_lut(path: String) -> Result<(), ExportError> {
    read_movie_lut(Path::new(&path)).map(|_| ())
}

fn read_movie_lut(path: &Path) -> Result<crate::model::color::CubeLut, ExportError> {
    if path
        .metadata()
        .map_err(|_| ExportError::MediaUnavailable)?
        .len()
        > 32 * 1024 * 1024
    {
        return Err(ExportError::InvalidMetadata);
    }
    let text = std::fs::read_to_string(path).map_err(|_| ExportError::MediaUnavailable)?;
    crate::model::color::CubeLut::parse(&text).map_err(|_| ExportError::InvalidMetadata)
}

#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct ScreenEffects {
    pub viewport: crate::model::zoom::ZoomViewport,
    pub pointer: Option<crate::model::zoom::CursorPose>,
    pub draw_pointer: bool,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl MovieRenderPlan {
    pub fn camera_layer_grade(&self, source: &str) -> Option<crate::model::color::ColorGrade> {
        self.grades
            .iter()
            .find(|g| {
                g.source_id == source && g.scope == crate::model::color::ColorGradeScope::CameraOnly
            })
            .cloned()
    }
    pub fn needs_imported_pointer_pass(&self, source: &str) -> bool {
        self.telemetry
            .get(source)
            .is_some_and(|t| !t.events.is_empty())
            && (self.cursor.enabled
                || self
                    .zooms
                    .iter()
                    .any(|z| z.source_id == source && z.follow_cursor))
    }
    pub fn screen_layer_active(&self, source: &str) -> bool {
        self.zooms.iter().any(|z| z.source_id == source)
            || (self.cursor.enabled && self.telemetry.contains_key(source))
    }
    pub fn screen_effect_frames(&self, source: &str, ticks: Vec<i64>) -> Vec<ScreenEffects> {
        ticks
            .into_iter()
            .take(64)
            .map(|tick| self.screen_effects(source, tick))
            .collect()
    }
    pub fn screen_effects(&self, source: &str, tick: i64) -> ScreenEffects {
        use crate::model::zoom::{evaluate_cursor_at, evaluate_zoom_with_pointer};
        let track = self.telemetry.get(source);
        let pointer = track.and_then(|t| evaluate_cursor_at(&t.events, tick, &self.cursor));
        let follow = track.and_then(|t| {
            let i = t.events.partition_point(|e| e.time_flicks <= tick);
            i.checked_sub(1)
                .map(|j| (f64::from(t.events[j].x), f64::from(t.events[j].y)))
        });
        ScreenEffects {
            viewport: evaluate_zoom_with_pointer(&self.zooms, source, tick, follow),
            pointer,
            draw_pointer: track.is_some_and(|t| t.cursor_hidden_in_video),
        }
    }
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct MovieColorCube {
    pub size: u32,
    pub rgba: Vec<u8>,
    pub domain_min: Vec<f32>,
    pub domain_max: Vec<f32>,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn load_movie_color_cube(path: &str) -> Result<MovieColorCube, crate::export::ExportError> {
    let lut = read_movie_lut(Path::new(path))?;
    Ok(MovieColorCube {
        size: lut.size as u32,
        rgba: lut
            .rgba_data
            .into_iter()
            .flat_map(f32::to_ne_bytes)
            .collect(),
        domain_min: lut.domain_min.to_vec(),
        domain_max: lut.domain_max.to_vec(),
    })
}
