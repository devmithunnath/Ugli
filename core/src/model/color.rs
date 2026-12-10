//! Camera-scoped color grading & Adobe/Resolve `.cube` 3D LUT parser (PRO-05).
use super::{ModelError, source::Source};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum ColorGradeScope {
    /// Default: grade only the creator's webcam/camera feed, keeping UI screen pixels exact.
    #[default]
    CameraOnly,
    AllTracks,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ColorGrade {
    pub source_id: String,
    #[serde(default)]
    pub scope: ColorGradeScope,
    /// Exposure adjustment in EV (`-2.0..=2.0`).
    #[serde(default)]
    pub exposure: f64,
    /// Contrast multiplier (`0.5..=2.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub contrast: f64,
    /// Saturation multiplier (`0.0..=2.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub saturation: f64,
    /// White balance temperature in Kelvin (`2500.0..=10000.0`, neutral `6500.0`).
    #[serde(default = "default_temp")]
    pub temperature_k: f64,
    /// Green/magenta tint (`-100.0..=100.0`, default `0.0`).
    #[serde(default)]
    pub tint: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lut_path: Option<String>,
    #[serde(default = "default_one")]
    pub lut_intensity: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default = "default_one")]
    pub intensity: f64,
    /// Optional DSLR portrait background blur strength (`0.0..=1.0`, default `0.0`).
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub portrait_background_blur: f64,
    /// Optional subtle background dimming when overlays/titles are active (`0.0..=1.0`, default `0.0`).
    #[serde(default)]
    #[cfg_attr(feature = "ffi", uniffi(default = 0.0))]
    pub dim_behind_overlay: f64,
}

fn default_one() -> f64 {
    1.0
}
fn default_temp() -> f64 {
    6500.0
}

impl ColorGrade {
    pub fn validate(&self, sources: &[Source]) -> Result<(), ModelError> {
        if !sources
            .iter()
            .any(|s| s.id.as_uuid().to_string() == self.source_id)
        {
            return Err(ModelError::Invalid("unknown color grade source"));
        }
        if !(-2.0..=2.0).contains(&self.exposure)
            || !(0.5..=2.0).contains(&self.contrast)
            || !(0.0..=2.0).contains(&self.saturation)
            || !(2500.0..=10_000.0).contains(&self.temperature_k)
            || !(-100.0..=100.0).contains(&self.tint)
            || !(0.0..=1.0).contains(&self.lut_intensity)
            || !self.intensity.is_finite()
            || !(0.0..=1.0).contains(&self.intensity)
            || !self.portrait_background_blur.is_finite()
            || !(0.0..=1.0).contains(&self.portrait_background_blur)
            || !self.dim_behind_overlay.is_finite()
            || !(0.0..=1.0).contains(&self.dim_behind_overlay)
        {
            return Err(ModelError::Invalid("color grade parameter out of range"));
        }
        Ok(())
    }

    /// Build a deterministic LGPL FFmpeg video filter chain matching CoreImage grading.
    /// Uses exclusively LGPL filters (`exposure`, `lutyuv`, `hue`, `colorbalance`) — never GPL `eq`.
    pub fn ffmpeg_video_filter(&self) -> Option<String> {
        let mut filters: Vec<String> = Vec::new();
        let ev = self.exposure.clamp(-2.0, 2.0);
        if ev.abs() > 0.005 {
            filters.push(format!("exposure=exposure={ev:.3}"));
        }
        let contrast = self.contrast.clamp(0.5, 2.0);
        if (contrast - 1.0).abs() > 0.005 {
            // Bit-depth-independent (`minval`/`maxval`): `exposure` negotiates 10-bit `yuv444p10le`
            // (`0..1023`), where hardcoded 8-bit `16..235` would crush luma to 23% (`LITE-31`).
            filters.push(format!(
                "lutyuv=y='clip((val-(minval+maxval)/2)*{contrast:.3}+(minval+maxval)/2,minval,maxval)'"
            ));
        }
        let saturation = self.saturation.clamp(0.0, 2.0);
        if (saturation - 1.0).abs() > 0.005 {
            filters.push(format!("hue=s={saturation:.3}"));
        }
        // Map Kelvin shift relative to 6500K neutral + green/magenta tint into subtle RGB balance.
        let temp_norm = ((self.temperature_k - 6500.0) / 3500.0).clamp(-1.0, 1.0);
        let tint_norm = (self.tint / 100.0).clamp(-1.0, 1.0);
        if temp_norm.abs() > 0.015 || tint_norm.abs() > 0.015 {
            let rm = (temp_norm * 0.14 + tint_norm * 0.04).clamp(-0.35, 0.35);
            let gm = (-tint_norm * 0.08).clamp(-0.35, 0.35);
            let bm = (-temp_norm * 0.16 + tint_norm * 0.04).clamp(-0.35, 0.35);
            filters.push(format!("colorbalance=rm={rm:.3}:gm={gm:.3}:bm={bm:.3}"));
        }
        if self.dim_behind_overlay > 0.01 {
            let dim_ev = -(self.dim_behind_overlay.clamp(0.0, 1.0) * 0.65);
            filters.push(format!("exposure=exposure={dim_ev:.3}"));
        }
        if filters.is_empty() {
            None
        } else {
            Some(filters.join(","))
        }
    }
}

/// Simple curated visual filter preset owned by Rust core (D53).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct FilterPreset {
    pub id: String,
    pub name: String,
    pub category: String,
    pub preview_primary_hex: String,
    pub preview_secondary_hex: String,
    pub exposure: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub temperature_k: f64,
    pub tint: f64,
}

impl FilterPreset {
    /// Resolve this preset into a validated `ColorGrade` scaled by `intensity` (`0.0..=1.0`).
    pub fn to_color_grade(&self, source_id: String, intensity: f64) -> ColorGrade {
        let t = if intensity.is_finite() {
            intensity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        ColorGrade {
            source_id,
            scope: ColorGradeScope::AllTracks,
            exposure: self.exposure * t,
            contrast: 1.0 + (self.contrast - 1.0) * t,
            saturation: 1.0 + (self.saturation - 1.0) * t,
            temperature_k: 6500.0 + (self.temperature_k - 6500.0) * t,
            tint: self.tint * t,
            lut_path: None,
            lut_intensity: 1.0,
            preset_id: Some(self.id.clone()),
            intensity: t,
            portrait_background_blur: 0.0,
            dim_behind_overlay: 0.0,
        }
    }
}

/// Built-in cross-platform visual filter catalog shared by UI, Agent, and MCP.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn builtin_filter_presets() -> Vec<FilterPreset> {
    vec![
        FilterPreset {
            id: "clean_studio".into(),
            name: "Clean Studio".into(),
            category: "Studio".into(),
            preview_primary_hex: "#2B3242".into(),
            preview_secondary_hex: "#E5ECF6".into(),
            exposure: 0.12,
            contrast: 1.08,
            saturation: 1.05,
            temperature_k: 6500.0,
            tint: 0.0,
        },
        FilterPreset {
            id: "warm_film".into(),
            name: "Warm Film".into(),
            category: "Film".into(),
            preview_primary_hex: "#5A3318".into(),
            preview_secondary_hex: "#F6C28B".into(),
            exposure: 0.08,
            contrast: 1.12,
            saturation: 1.10,
            temperature_k: 7450.0,
            tint: 4.0,
        },
        FilterPreset {
            id: "crisp_daylight".into(),
            name: "Crisp Daylight".into(),
            category: "Studio".into(),
            preview_primary_hex: "#1F3B57".into(),
            preview_secondary_hex: "#A8D5F7".into(),
            exposure: 0.22,
            contrast: 1.06,
            saturation: 1.08,
            temperature_k: 5800.0,
            tint: -2.0,
        },
        FilterPreset {
            id: "cinema_teal".into(),
            name: "Cinema Teal".into(),
            category: "Film".into(),
            preview_primary_hex: "#0F3D46".into(),
            preview_secondary_hex: "#E8925A".into(),
            exposure: -0.05,
            contrast: 1.18,
            saturation: 1.06,
            temperature_k: 5600.0,
            tint: -6.0,
        },
        FilterPreset {
            id: "vibrant_pop".into(),
            name: "Vibrant Pop".into(),
            category: "Vibrant".into(),
            preview_primary_hex: "#FF5500".into(),
            preview_secondary_hex: "#FBE8C2".into(),
            exposure: 0.16,
            contrast: 1.14,
            saturation: 1.32,
            temperature_k: 6850.0,
            tint: 2.0,
        },
        FilterPreset {
            id: "soft_matte".into(),
            name: "Soft Matte".into(),
            category: "Film".into(),
            preview_primary_hex: "#3E3B39".into(),
            preview_secondary_hex: "#CFC4B4".into(),
            exposure: 0.10,
            contrast: 0.90,
            saturation: 0.78,
            temperature_k: 6900.0,
            tint: 3.0,
        },
        FilterPreset {
            id: "moody_noir".into(),
            name: "Moody Noir".into(),
            category: "Film".into(),
            preview_primary_hex: "#10141C".into(),
            preview_secondary_hex: "#4B5D78".into(),
            exposure: -0.22,
            contrast: 1.28,
            saturation: 0.65,
            temperature_k: 5400.0,
            tint: -4.0,
        },
        FilterPreset {
            id: "bw_contrast".into(),
            name: "B&W Contrast".into(),
            category: "Mono".into(),
            preview_primary_hex: "#141416".into(),
            preview_secondary_hex: "#D4D4D8".into(),
            exposure: 0.04,
            contrast: 1.26,
            saturation: 0.0,
            temperature_k: 6500.0,
            tint: 0.0,
        },
    ]
}

pub fn find_filter_preset(id: &str) -> Option<FilterPreset> {
    builtin_filter_presets().into_iter().find(|p| p.id == id)
}

/// Parsed 3D `.cube` Lookup Table ready for CoreImage `CIColorCubeWithColorSpace`.
#[derive(Clone, Debug, PartialEq)]
pub struct CubeLut {
    pub title: Option<String>,
    pub size: usize,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    /// Packed RGBA float32 entries (`size^3 * 4`), ordered with R fastest (standard `.cube` & CoreImage order).
    pub rgba_data: Vec<f32>,
}

impl CubeLut {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut title = None;
        let mut size: Option<usize> = None;
        let mut domain_min = [0.0_f32, 0.0, 0.0];
        let mut domain_max = [1.0_f32, 1.0, 1.0];
        let mut rgba_data: Vec<f32> = Vec::new();

        for (line_idx, raw_line) in raw.lines().enumerate() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("TITLE") {
                title = Some(rest.trim().trim_matches('"').to_string());
                continue;
            }
            if let Some(rest) = line.strip_prefix("LUT_3D_SIZE") {
                let n: usize = rest
                    .trim()
                    .parse()
                    .map_err(|_| format!("Invalid LUT_3D_SIZE on line {}", line_idx + 1))?;
                if !(2..=65).contains(&n) {
                    return Err(format!("LUT_3D_SIZE {n} out of supported range (2..=65)"));
                }
                size = Some(n);
                rgba_data.reserve(n * n * n * 4);
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MIN") {
                let vals = parse_triplet(rest, line_idx + 1)?;
                domain_min = vals;
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MAX") {
                let vals = parse_triplet(rest, line_idx + 1)?;
                domain_max = vals;
                continue;
            }
            if line.starts_with("LUT_1D_SIZE") {
                return Err("1D .cube LUTs are not supported; provide a 3D .cube LUT".into());
            }
            let [r, g, b] = parse_triplet(line, line_idx + 1)?;
            rgba_data.extend_from_slice(&[r, g, b, 1.0]);
        }

        let size = size.ok_or_else(|| "Missing LUT_3D_SIZE header".to_string())?;
        let expected = size * size * size * 4;
        if rgba_data.len() != expected {
            return Err(format!(
                "Expected {} RGB entries for {size}^3 LUT, found {}",
                size * size * size,
                rgba_data.len() / 4
            ));
        }

        if (0..3).any(|i| domain_max[i] <= domain_min[i]) {
            return Err("LUT domain must increase in every channel".into());
        }
        Ok(Self {
            title,
            size,
            domain_min,
            domain_max,
            rgba_data,
        })
    }
}

fn parse_triplet(s: &str, line_no: usize) -> Result<[f32; 3], String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(format!("Expected 3 floats on line {line_no}"));
    }
    let parse = |p: &str| -> Result<f32, String> {
        let v: f32 = p
            .parse()
            .map_err(|_| format!("Invalid float `{p}` on line {line_no}"))?;
        if !v.is_finite() {
            return Err(format!("Non-finite float on line {line_no}"));
        }
        Ok(v)
    };
    Ok([parse(parts[0])?, parse(parts[1])?, parse(parts[2])?])
}

/// Bit-depth-normalized 10-frame LGPL `signalstats` auto-balance report (`GFX-09`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoGradeReport {
    pub source_id: String,
    pub sampled_frames: usize,
    pub bit_depth: u8,
    pub mean_y_norm: f64,
    pub low_y_norm: f64,
    pub high_y_norm: f64,
    pub mean_sat_norm: f64,
    pub mean_u_norm: f64,
    pub mean_v_norm: f64,
    pub computed_grade: ColorGrade,
}

/// Raw per-frame `signalstats` metadata tuple `(y_avg, y_low, y_high, sat_avg, u_avg, v_avg)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalStatsSample {
    pub y_avg: f64,
    pub y_low: f64,
    pub y_high: f64,
    pub sat_avg: f64,
    pub u_avg: f64,
    pub v_avg: f64,
}

/// Pure-Rust bit-depth-normalized auto-grade solver targeting Ugli's 100% LGPL filterchain
/// (`exposure`, `lutyuv`, `hue`, `colorbalance` — zero GPL `eq`!).
pub fn compute_auto_grade_from_signalstats(
    source_id: String,
    samples: &[SignalStatsSample],
    bit_depth: u8,
    strength: f64,
) -> Result<AutoGradeReport, String> {
    if samples.is_empty() {
        return Err("No signalstats frames available for auto-grade.".into());
    }
    let bd = bit_depth.clamp(8, 12);
    let max_code = f64::from((1u32 << bd) - 1);
    let neutral_chroma = f64::from(1u32 << (bd - 1));
    let sat_max = f64::from(1u32 << (bd - 1)) * 1.414;
    let t = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let n = samples.len() as f64;
    let mean_y_norm =
        (samples.iter().map(|s| s.y_avg / max_code).sum::<f64>() / n).clamp(0.01, 0.99);
    let low_y_norm = (samples.iter().map(|s| s.y_low / max_code).sum::<f64>() / n).clamp(0.0, 0.98);
    let high_y_norm = (samples.iter().map(|s| s.y_high / max_code).sum::<f64>() / n)
        .clamp(low_y_norm + 0.02, 1.0);
    let mean_sat_norm =
        (samples.iter().map(|s| s.sat_avg / sat_max).sum::<f64>() / n).clamp(0.0, 1.0);
    let mean_u_norm = (samples
        .iter()
        .map(|s| (s.u_avg - neutral_chroma) / max_code)
        .sum::<f64>()
        / n)
        .clamp(-0.5, 0.5);
    let mean_v_norm = (samples
        .iter()
        .map(|s| (s.v_avg - neutral_chroma) / max_code)
        .sum::<f64>()
        / n)
        .clamp(-0.5, 0.5);

    // 1. Exposure EV toward balanced creator luma target (`0.47` in TV-range Rec.709)
    let target_y = 0.47;
    let raw_ev = ((target_y / mean_y_norm).log2() * 0.62).clamp(-1.35, 1.35);
    let exposure = (raw_ev * t).clamp(-2.0, 2.0);

    // 2. Dynamic-range contrast stretch toward `~0.76` P10..P90 span via LGPL `lutyuv`
    let span = (high_y_norm - low_y_norm).clamp(0.12, 0.98);
    let raw_contrast = (0.76 / span).powf(0.45).clamp(0.85, 1.42);
    let contrast = (1.0 + (raw_contrast - 1.0) * t).clamp(0.5, 2.0);

    // 3. Gentle saturation lift for flat log/webcam footage, or tame clipped oversaturation via LGPL `hue`
    let raw_sat = if mean_sat_norm < 0.08 {
        1.14
    } else if mean_sat_norm > 0.34 {
        0.92
    } else {
        (0.16 / mean_sat_norm.max(0.08))
            .powf(0.18)
            .clamp(0.95, 1.18)
    };
    let saturation = (1.0 + (raw_sat - 1.0) * t).clamp(0.0, 2.0);

    // 4. Neutral gray-world white balance compensation (`U` blue-yellow, `V` red-cyan) -> Kelvin & tint
    // Excess blue (`mean_u_norm > 0`) warms Kelvin (`> 6500K`); excess red/warm (`mean_v_norm > 0, u < 0`) cools Kelvin.
    let wb_shift_k = ((mean_u_norm * 4200.0) - (mean_v_norm * 2600.0)).clamp(-1800.0, 1800.0);
    let temperature_k = (6500.0 + wb_shift_k * t).clamp(2500.0, 10_000.0);
    let raw_tint = (-(mean_u_norm + mean_v_norm) * 55.0).clamp(-30.0, 30.0);
    let tint = (raw_tint * t).clamp(-100.0, 100.0);

    let computed_grade = ColorGrade {
        source_id: source_id.clone(),
        scope: ColorGradeScope::CameraOnly,
        exposure: (exposure * 1000.0).round() / 1000.0,
        contrast: (contrast * 1000.0).round() / 1000.0,
        saturation: (saturation * 1000.0).round() / 1000.0,
        temperature_k: temperature_k.round(),
        tint: (tint * 10.0).round() / 10.0,
        lut_path: None,
        lut_intensity: 1.0,
        preset_id: Some("auto_signalstats".into()),
        intensity: t,
        portrait_background_blur: 0.0,
        dim_behind_overlay: 0.0,
    };

    Ok(AutoGradeReport {
        source_id,
        sampled_frames: samples.len(),
        bit_depth: bd,
        mean_y_norm,
        low_y_norm,
        high_y_norm,
        mean_sat_norm,
        mean_u_norm,
        mean_v_norm,
        computed_grade,
    })
}

/// Samples up to 10 evenly spaced frames across `source_path` using bundled LGPL `ffmpeg`
/// (`-protocol_whitelist file,pipe`, `signalstats,metadata=mode=print`) and computes a bit-depth-normalized
/// [`AutoGradeReport`] with **zero** GPL `eq` dependency (`GFX-09`).
pub fn analyze_source_signalstats_auto_grade(
    source_path: &std::path::Path,
    source_id: &str,
    duration_sec: f64,
    bit_depth_hint: Option<u8>,
    strength: f64,
    ffmpeg_bin: &std::path::Path,
) -> Result<AutoGradeReport, String> {
    use std::process::{Command, Stdio};

    let dur = if duration_sec.is_finite() && duration_sec > 0.1 {
        duration_sec.min(14_400.0)
    } else {
        4.0
    };
    let sample_fps = (10.0 / dur).clamp(0.1, 15.0);
    let vf = format!(
        "fps={sample_fps:.4},scale=320:-2:flags=bilinear,signalstats,metadata=mode=print:file=-"
    );

    let out = Command::new(ffmpeg_bin)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(source_path)
        .args(["-frames:v", "10", "-vf", &vf, "-an", "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Failed spawning ffmpeg signalstats: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "ffmpeg signalstats failed for `{}`: {}",
            source_path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut samples: Vec<SignalStatsSample> = Vec::new();
    let mut cur = SignalStatsSample {
        y_avg: -1.0,
        y_low: 16.0,
        y_high: 235.0,
        sat_avg: 24.0,
        u_avg: 128.0,
        v_avg: 128.0,
    };
    let mut max_seen_val = 255.0f64;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("frame:") && cur.y_avg >= 0.0 {
            samples.push(cur);
            cur.y_avg = -1.0;
        } else if let Some((k, v)) = line.split_once('=')
            && let Ok(val) = v.trim().parse::<f64>()
            && val.is_finite()
        {
            let key = k.trim();
            if key.ends_with("signalstats.YAVG") {
                cur.y_avg = val;
                max_seen_val = max_seen_val.max(val);
            } else if key.ends_with("signalstats.YLOW") {
                cur.y_low = val;
            } else if key.ends_with("signalstats.YHIGH") {
                cur.y_high = val;
                max_seen_val = max_seen_val.max(val);
            } else if key.ends_with("signalstats.SATAVG") {
                cur.sat_avg = val;
            } else if key.ends_with("signalstats.UAVG") {
                cur.u_avg = val;
                max_seen_val = max_seen_val.max(val);
            } else if key.ends_with("signalstats.VAVG") {
                cur.v_avg = val;
                max_seen_val = max_seen_val.max(val);
            }
        }
    }
    if cur.y_avg >= 0.0 {
        samples.push(cur);
    }

    let inferred_bd = bit_depth_hint.unwrap_or(if max_seen_val > 256.0 { 10 } else { 8 });
    compute_auto_grade_from_signalstats(source_id.to_owned(), &samples, inferred_bd, strength)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, process::Command};

    #[test]
    fn vibrant_pop_filter_is_bit_depth_independent_and_preserves_luma() {
        let preset = find_filter_preset("vibrant_pop").expect("vibrant_pop preset");
        let grade = preset.to_color_grade("src-1".into(), 0.85);
        let chain = grade.ffmpeg_video_filter().expect("filter chain");
        assert!(
            chain.contains("minval") && chain.contains("maxval"),
            "lutyuv must use bit-depth-independent minval/maxval, got: {chain}"
        );
        assert!(
            !chain.contains(",16,235)"),
            "hardcoded 8-bit 16..235 crushes 10-bit yuv444p10le after exposure: {chain}"
        );

        let ffmpeg = crate::media::locate::MediaTools::locate(Path::new(""), None)
            .expect("FFmpeg on PATH")
            .ffmpeg;
        if !ffmpeg.is_file() {
            return;
        }
        let vf = format!("{chain},format=rgb24");
        let out = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=0x808080:s=32x32:d=0.1",
                "-vf",
                &vf,
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .expect("run ffmpeg");
        assert!(
            out.status.success(),
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let px_count = out.stdout.len() / 3;
        assert_eq!(px_count, 32 * 32);
        let avg_luma: f64 = out
            .stdout
            .as_chunks::<3>()
            .0
            .iter()
            .map(|rgb| {
                0.299 * f64::from(rgb[0]) + 0.587 * f64::from(rgb[1]) + 0.114 * f64::from(rgb[2])
            })
            .sum::<f64>()
            / px_count as f64;
        assert!(
            avg_luma > 115.0 && avg_luma < 175.0,
            "vibrant_pop (+0.136 EV) on mid-gray 128 must not crush luma (got {avg_luma:.1})"
        );
    }
}
