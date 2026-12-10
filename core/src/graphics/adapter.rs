//! Minimal Rust Graphics Renderer Adapter Trait & Tier 0 Native Vector/Motion Adapter (`GFX-04`).
//!
//! Enforces strict state separation (§4): `GraphicsRendererAdapter` accepts an immutable
//! `IsolatedRenderRequest` staged in an isolated directory and produces a validated
//! `RenderedArtifact` + `10% / 50% / 85%` QA stills. External renderers never read or mutate `.ugli` state.

use crate::{
    captions::depth_hero::{LottieAlphaContainer, ensure_cached_lottie_alpha_clip},
    media::locate::MediaTools,
    model::{
        SourceId,
        animation::{ClipAnimation, ClipScope, Scene},
        graphic::{
            AlphaChannelMode, GraphicDiagnostic, GraphicDiagnosticSeverity,
            GraphicParameterManifest, GraphicSourceFormat, GraphicsEngineId,
        },
    },
    render::{
        lottie_svg::{inspect_lottie_capability, render_svg_rgba},
        motion::render_motion_frame_rgba,
    },
    time::FLICKS_PER_SECOND,
    typography::build_isolated_font_system,
};
use cosmic_text::SwashCache;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EngineStatus {
    Installed {
        version: String,
        #[serde(rename = "runtimeDir")]
        runtime_dir: PathBuf,
    },
    MissingRuntimePack {
        #[serde(rename = "setupHint")]
        setup_hint: String,
    },
    Misconfigured {
        detail: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderQualityTier {
    #[default]
    Draft,
    Final,
}

impl RenderQualityTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Final => "final",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderedContainerFormat {
    WebmVp9Alpha,
    MovProRes4444,
    MovQtrle,
    Mp4Opaque,
    PngSequence,
}

impl RenderedContainerFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WebmVp9Alpha => "webm_vp9_alpha",
            Self::MovProRes4444 => "mov_prores4444",
            Self::MovQtrle => "mov_qtrle",
            Self::Mp4Opaque => "mp4_opaque",
            Self::PngSequence => "png_sequence",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::WebmVp9Alpha => "webm",
            Self::MovProRes4444 | Self::MovQtrle => "mov",
            Self::Mp4Opaque => "mp4",
            Self::PngSequence => "png",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionTemplateSummary {
    pub id: String,
    pub name: String,
    pub engine: GraphicsEngineId,
    pub category: String,
    pub description: String,
    pub default_duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub manifest: GraphicParameterManifest,
    pub tags: Vec<String>,
    pub license: String,
}

#[derive(Clone, Debug)]
pub struct GraphicValidationInput {
    pub engine: GraphicsEngineId,
    pub source_format: GraphicSourceFormat,
    pub source_files: BTreeMap<String, String>,
    pub entry_file: String,
    pub manifest: GraphicParameterManifest,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationReport {
    pub valid: bool,
    pub errors: Vec<GraphicDiagnostic>,
    pub warnings: Vec<GraphicDiagnostic>,
}

#[derive(Clone, Debug)]
pub struct IsolatedRenderRequest {
    pub graphic_id: String,
    pub source_revision: u64,
    pub engine: GraphicsEngineId,
    pub source_format: GraphicSourceFormat,
    pub staged_src_dir: PathBuf,
    pub entry_file: String,
    pub manifest: GraphicParameterManifest,
    pub approved_assets: BTreeMap<String, PathBuf>,
    pub font_families: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration_ms: u64,
    pub alpha_mode: AlphaChannelMode,
    pub quality: RenderQualityTier,
    pub output_dir: PathBuf,
    pub workers: u8,
    pub low_memory_mode: bool,
    pub timeout: Duration,
}

impl IsolatedRenderRequest {
    pub fn duration_flicks(&self) -> i64 {
        ((self.duration_ms as f64 / 1000.0) * FLICKS_PER_SECOND as f64).round() as i64
    }

    pub fn fps_f64(&self) -> f64 {
        if self.fps_den == 0 {
            30.0
        } else {
            (f64::from(self.fps_num) / f64::from(self.fps_den)).clamp(1.0, 240.0)
        }
    }

    pub fn frame_count(&self) -> u32 {
        (((self.duration_ms as f64 / 1000.0) * self.fps_f64()).round() as u32).max(1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderProgressTick {
    pub phase: String,
    pub progress_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedArtifact {
    pub output_path: PathBuf,
    pub format: RenderedContainerFormat,
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub frame_count: u32,
    pub duration_flicks: i64,
    pub has_straight_alpha: bool,
    pub representative_frames: Vec<PathBuf>,
    pub diagnostics: Vec<GraphicDiagnostic>,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum GraphicsError {
    #[error("engine_not_installed: {0}")]
    EngineNotInstalled(String),
    #[error("lint_failed: {message}")]
    LintFailed {
        message: String,
        diagnostics: Vec<GraphicDiagnostic>,
    },
    #[error("sandbox_violation: {0}")]
    SandboxViolation(String),
    #[error("render_timeout: {0}")]
    RenderTimeout(String),
    #[error("alpha_dropped: {0}")]
    AlphaDropped(String),
    #[error("cancelled")]
    Cancelled,
    #[error("stale_revision_discarded: job rev {job_revision} < current rev {current_revision}")]
    StaleRevisionDiscarded {
        job_revision: u64,
        current_revision: u64,
    },
    #[error("io_error: {0}")]
    Io(String),
    #[error("internal_error: {0}")]
    Internal(String),
}

impl GraphicsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EngineNotInstalled(_) => "engine_not_installed",
            Self::LintFailed { .. } => "lint_failed",
            Self::SandboxViolation(_) => "sandbox_violation",
            Self::RenderTimeout(_) => "render_timeout",
            Self::AlphaDropped(_) => "alpha_dropped",
            Self::Cancelled => "cancelled",
            Self::StaleRevisionDiscarded { .. } => "stale_revision_discarded",
            Self::Io(_) => "io_error",
            Self::Internal(_) => "internal_error",
        }
    }
}

pub trait GraphicsRendererAdapter: Send + Sync {
    fn engine_id(&self) -> GraphicsEngineId;
    fn engine_version(&self) -> String;
    fn detect_availability(&self) -> EngineStatus;
    fn list_templates(&self) -> Vec<MotionTemplateSummary>;
    fn validate(&self, spec: &GraphicValidationInput) -> Result<ValidationReport, GraphicsError>;
    fn render(
        &self,
        req: &IsolatedRenderRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(RenderProgressTick),
    ) -> Result<RenderedArtifact, GraphicsError>;
}

/// Tier 0 / Tier 0.5 pure-Rust zero-browser adapter (`MotionScene` v2, `LottieJson`, `Svg`).
/// Always installed out-of-the-box with zero Node.js or Chromium dependency.
pub struct UgliNativeGraphicsAdapter {
    tools: MediaTools,
}

impl UgliNativeGraphicsAdapter {
    pub fn new(tools: MediaTools) -> Self {
        Self { tools }
    }
}

impl GraphicsRendererAdapter for UgliNativeGraphicsAdapter {
    fn engine_id(&self) -> GraphicsEngineId {
        GraphicsEngineId::UgliNative
    }

    fn engine_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }

    fn detect_availability(&self) -> EngineStatus {
        EngineStatus::Installed {
            version: self.engine_version(),
            runtime_dir: self
                .tools
                .ffmpeg
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
        }
    }

    fn list_templates(&self) -> Vec<MotionTemplateSummary> {
        super::templates::builtin_native_motion_templates()
    }

    fn validate(&self, spec: &GraphicValidationInput) -> Result<ValidationReport, GraphicsError> {
        let mut errors = Vec::new();
        if let Err(e) = spec.manifest.validate(&[]) {
            errors.push(GraphicDiagnostic {
                severity: GraphicDiagnosticSeverity::Error,
                code: "invalid_manifest".into(),
                message: e.to_string(),
                line: None,
                timestamp_s: None,
            });
        }
        let Some(entry_src) = spec.source_files.get(&spec.entry_file) else {
            errors.push(GraphicDiagnostic {
                severity: GraphicDiagnosticSeverity::Error,
                code: "missing_entry_file".into(),
                message: format!(
                    "Entry file `{}` missing from source_files.",
                    spec.entry_file
                ),
                line: None,
                timestamp_s: None,
            });
            return Ok(ValidationReport {
                valid: false,
                errors,
                warnings: Vec::new(),
            });
        };

        match spec.source_format {
            GraphicSourceFormat::Svg => {
                if let Err(e) = crate::catalog::validators::validate_svg_import_str(entry_src) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "invalid_svg".into(),
                        message: e.to_string(),
                        line: None,
                        timestamp_s: None,
                    });
                }
            }
            GraphicSourceFormat::LottieJson => {
                if let Err(e) = inspect_lottie_capability(entry_src) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "invalid_lottie".into(),
                        message: e,
                        line: None,
                        timestamp_s: None,
                    });
                }
            }
            GraphicSourceFormat::MotionSceneJson => {
                let parsed = serde_json::from_str::<Scene>(entry_src)
                    .map(|_| ())
                    .or_else(|_| serde_json::from_str::<ClipAnimation>(entry_src).map(|_| ()));
                if let Err(e) = parsed {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "invalid_motion_scene".into(),
                        message: format!("Malformed MotionScene JSON: {e}"),
                        line: None,
                        timestamp_s: None,
                    });
                }
            }
            other => {
                errors.push(GraphicDiagnostic {
                    severity: GraphicDiagnosticSeverity::Error,
                    code: "unsupported_native_format".into(),
                    message: format!(
                        "UgliNativeGraphicsAdapter does not execute `{other:?}` directly."
                    ),
                    line: None,
                    timestamp_s: None,
                });
            }
        }

        Ok(ValidationReport {
            valid: errors.is_empty(),
            errors,
            warnings: Vec::new(),
        })
    }

    fn render(
        &self,
        req: &IsolatedRenderRequest,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(RenderProgressTick),
    ) -> Result<RenderedArtifact, GraphicsError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(GraphicsError::Cancelled);
        }
        fs::create_dir_all(&req.output_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
        let entry_path = req.staged_src_dir.join(&req.entry_file);
        let entry_src = fs::read_to_string(&entry_path).map_err(|e| {
            GraphicsError::Io(format!(
                "Failed reading staged entry `{}`: {e}",
                entry_path.display()
            ))
        })?;
        on_progress(RenderProgressTick {
            phase: "rasterizing_native".into(),
            progress_pct: 15,
            detail: None,
        });

        let use_webm = req.quality == RenderQualityTier::Draft
            && ffmpeg_supports_libvpx_vp9(&self.tools.ffmpeg);
        let fmt = if use_webm {
            RenderedContainerFormat::WebmVp9Alpha
        } else {
            RenderedContainerFormat::MovProRes4444
        };
        let out_path = req.output_dir.join(format!("artifact.{}", fmt.extension()));
        let fps = req.fps_f64();
        let total_frames = req.frame_count();

        match req.source_format {
            GraphicSourceFormat::LottieJson => {
                let container = if use_webm {
                    LottieAlphaContainer::WebmVp9
                } else {
                    LottieAlphaContainer::MovProRes4444
                };
                let cached = ensure_cached_lottie_alpha_clip(
                    &entry_src,
                    container,
                    Some(req.width),
                    Some(req.height),
                    Some(fps.round() as u32),
                    &req.output_dir,
                    &self.tools.ffmpeg,
                )
                .map_err(GraphicsError::Internal)?;
                fs::copy(&cached.clip_path, &out_path)
                    .map_err(|e| GraphicsError::Io(e.to_string()))?;
                let actual_fmt = if cached
                    .clip_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("webm"))
                {
                    RenderedContainerFormat::WebmVp9Alpha
                } else {
                    RenderedContainerFormat::MovProRes4444
                };
                let actual_out = req
                    .output_dir
                    .join(format!("artifact.{}", actual_fmt.extension()));
                if actual_out != out_path {
                    let _ = fs::rename(&out_path, &actual_out);
                }
                let stills = extract_qa_stills_10_50_85(
                    &self.tools.ffmpeg,
                    &actual_out,
                    actual_fmt,
                    req.duration_ms,
                    cached.width,
                    cached.height,
                    &req.output_dir,
                )?;
                on_progress(RenderProgressTick {
                    phase: "completed".into(),
                    progress_pct: 100,
                    detail: None,
                });
                return Ok(RenderedArtifact {
                    output_path: actual_out,
                    format: actual_fmt,
                    width: cached.width,
                    height: cached.height,
                    fps_num: req.fps_num,
                    fps_den: req.fps_den,
                    frame_count: total_frames,
                    duration_flicks: req.duration_flicks(),
                    has_straight_alpha: true,
                    representative_frames: stills,
                    diagnostics: Vec::new(),
                });
            }
            GraphicSourceFormat::Svg => {
                let frame = render_svg_rgba(&entry_src, Some(req.width), Some(req.height))
                    .map_err(GraphicsError::Internal)?;
                encode_rgba_frames_to_alpha_video(
                    &self.tools.ffmpeg,
                    req.width,
                    req.height,
                    req.fps_num,
                    req.fps_den,
                    total_frames,
                    fmt,
                    &out_path,
                    cancel,
                    |_| Ok(frame.straight_rgba.clone()),
                )?;
            }
            GraphicSourceFormat::MotionSceneJson => {
                // If backed by a built-in Tier 0 `native.*` template (`manifest.json` has `templateId`),
                // rebuild `Scene` directly from `req.manifest` so parameter patches (`accentColor`, `title`, etc.)
                // always take effect even before `scene.json` is rewritten on disk.
                let rebuilt_native_scene = req
                    .staged_src_dir
                    .parent()
                    .map(|p| p.join("manifest.json"))
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        let local = req.staged_src_dir.join("manifest.json");
                        local.is_file().then_some(local)
                    })
                    .and_then(|mpath| fs::read_to_string(mpath).ok())
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| {
                        v.get("templateId")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .filter(|tid| tid.starts_with("native."))
                    .and_then(|tid| {
                        super::templates::build_native_template_scene_json(
                            &tid,
                            &req.manifest,
                            req.duration_ms,
                        )
                        .ok()
                    });
                let effective_entry_src = rebuilt_native_scene.as_deref().unwrap_or(&entry_src);
                let mut scene: Scene = serde_json::from_str(effective_entry_src)
                    .or_else(|_| {
                        serde_json::from_str::<ClipAnimation>(effective_entry_src).map(|a| a.scene)
                    })
                    .map_err(|e| GraphicsError::LintFailed {
                        message: format!("Invalid MotionScene JSON: {e}"),
                        diagnostics: Vec::new(),
                    })?;
                apply_manifest_overrides_to_motion_scene(&mut scene, &req.manifest);
                let synthetic_src = SourceId::new();
                let anim = ClipAnimation {
                    id: Some(req.graphic_id.clone()),
                    label: None,
                    scope: ClipScope {
                        source: synthetic_src,
                        start: 0,
                        end: req.duration_flicks().max(FLICKS_PER_SECOND / 10),
                    },
                    scene,
                    reference: None,
                    image: None,
                    behind_subject: false,
                    events_ms: BTreeMap::new(),
                };
                let mut font_sys =
                    build_isolated_font_system(None, &[]).map_err(GraphicsError::Internal)?;
                let mut swash = SwashCache::new();
                encode_rgba_frames_to_alpha_video(
                    &self.tools.ffmpeg,
                    req.width,
                    req.height,
                    req.fps_num,
                    req.fps_den,
                    total_frames,
                    fmt,
                    &out_path,
                    cancel,
                    |frame_idx| {
                        let t_flicks =
                            (((frame_idx as f64) / fps) * FLICKS_PER_SECOND as f64).round() as i64;
                        let rendered = render_motion_frame_rgba(
                            &mut font_sys,
                            &mut swash,
                            req.width,
                            req.height,
                            std::slice::from_ref(&anim),
                            synthetic_src,
                            t_flicks,
                            false,
                        )?;
                        Ok(rendered.straight_rgba)
                    },
                )?;
            }
            other => {
                return Err(GraphicsError::Internal(format!(
                    "Unsupported native source format `{other:?}`"
                )));
            }
        }

        verify_rendered_graphic_output(
            &self.tools,
            &out_path,
            fmt,
            req.width,
            req.height,
            req.alpha_mode,
        )?;
        let stills = extract_qa_stills_10_50_85(
            &self.tools.ffmpeg,
            &out_path,
            fmt,
            req.duration_ms,
            req.width,
            req.height,
            &req.output_dir,
        )?;
        on_progress(RenderProgressTick {
            phase: "completed".into(),
            progress_pct: 100,
            detail: None,
        });
        Ok(RenderedArtifact {
            output_path: out_path,
            format: fmt,
            width: req.width,
            height: req.height,
            fps_num: req.fps_num,
            fps_den: req.fps_den,
            frame_count: total_frames,
            duration_flicks: req.duration_flicks(),
            has_straight_alpha: req.alpha_mode == AlphaChannelMode::StraightAlpha,
            representative_frames: stills,
            diagnostics: Vec::new(),
        })
    }
}

fn apply_manifest_overrides_to_motion_scene(
    scene: &mut Scene,
    manifest: &GraphicParameterManifest,
) {
    let vars = manifest.to_runtime_variables_map();
    if vars.is_empty() {
        return;
    }
    if let Ok(mut raw) = serde_json::to_string(scene) {
        for (k, v) in &vars {
            let token = format!("{{{{{k}}}}}");
            let rep = match v {
                serde_json::Value::String(s) => serde_json::to_string(s)
                    .ok()
                    .and_then(|quoted| {
                        quoted
                            .strip_prefix('"')
                            .and_then(|q| q.strip_suffix('"'))
                            .map(str::to_owned)
                    })
                    .unwrap_or_default(),
                other => other.to_string(),
            };
            if raw.contains(&token) {
                raw = raw.replace(&token, &rep);
            }
        }
        if let Ok(updated) = serde_json::from_str::<Scene>(&raw) {
            *scene = updated;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_rgba_frames_to_alpha_video<F>(
    ffmpeg_bin: &Path,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    frame_count: u32,
    fmt: RenderedContainerFormat,
    dest_path: &Path,
    cancel: &AtomicBool,
    mut render_frame: F,
) -> Result<(), GraphicsError>
where
    F: FnMut(u32) -> Result<Vec<u8>, String>,
{
    let fps_str = format!("{}/{}", fps_num.max(1), fps_den.max(1));
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &format!("{width}x{height}"),
        "-r",
        &fps_str,
        "-i",
        "pipe:0",
    ]);
    match fmt {
        RenderedContainerFormat::WebmVp9Alpha => {
            cmd.args([
                "-c:v",
                "libvpx-vp9",
                "-pix_fmt",
                "yuva420p",
                "-b:v",
                "0",
                "-crf",
                "24",
                "-row-mt",
                "1",
                "-auto-alt-ref",
                "0",
                "-metadata:s:v:0",
                "alpha_mode=1",
                "-an",
            ]);
        }
        RenderedContainerFormat::MovProRes4444 => {
            cmd.args([
                "-c:v",
                "prores_ks",
                "-profile:v",
                "4444",
                "-pix_fmt",
                "yuva444p10le",
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-an",
            ]);
        }
        RenderedContainerFormat::MovQtrle => {
            cmd.args(["-c:v", "qtrle", "-pix_fmt", "argb", "-an"]);
        }
        RenderedContainerFormat::Mp4Opaque => {
            cmd.args(["-pix_fmt", "yuv420p", "-an"]);
        }
        RenderedContainerFormat::PngSequence => {
            return Err(GraphicsError::Internal(
                "PngSequence uses directory frame output".into(),
            ));
        }
    }
    cmd.arg(dest_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| GraphicsError::Io(format!("Failed spawning ffmpeg alpha encoder: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        for idx in 0..frame_count.max(1) {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GraphicsError::Cancelled);
            }
            let rgba = render_frame(idx).map_err(GraphicsError::Internal)?;
            stdin
                .write_all(&rgba)
                .map_err(|e| GraphicsError::Io(format!("Failed piping RGBA frame {idx}: {e}")))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| GraphicsError::Io(e.to_string()))?;
    if !out.status.success() {
        return Err(GraphicsError::Internal(format!(
            "ffmpeg alpha encode failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

pub fn ffmpeg_supports_libvpx_vp9(ffmpeg_bin: &Path) -> bool {
    Command::new(ffmpeg_bin)
        .args(["-nostdin", "-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("libvpx-vp9"))
}

/// Layer 6 output verification: rejects symlinks, enforces `500 MiB` size ceiling, verifies
/// dimensions via `ffprobe`, and performs an empirical RGBA pixel check confirming transparent
/// pixels exist when `alpha_mode == AlphaChannelMode::StraightAlpha`!
pub fn verify_rendered_graphic_output(
    tools: &MediaTools,
    artifact_path: &Path,
    format: RenderedContainerFormat,
    expected_w: u32,
    expected_h: u32,
    alpha_mode: AlphaChannelMode,
) -> Result<(), GraphicsError> {
    let meta = fs::symlink_metadata(artifact_path).map_err(|e| {
        GraphicsError::Io(format!(
            "Rendered graphic output `{}` missing: {e}",
            artifact_path.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(GraphicsError::SandboxViolation(
            "Rendered graphic output is a symlink or non-regular file.".into(),
        ));
    }
    if meta.len() == 0 || meta.len() > 500 * 1024 * 1024 {
        return Err(GraphicsError::SandboxViolation(format!(
            "Rendered graphic output size ({} bytes) outside 1B..=500MiB bounds.",
            meta.len()
        )));
    }
    let probed = tools
        .probe_asset(artifact_path)
        .map_err(|e| GraphicsError::Internal(format!("ffprobe rejected rendered graphic: {e}")))?;
    if probed.width != Some(expected_w) || probed.height != Some(expected_h) {
        return Err(GraphicsError::Internal(format!(
            "Rendered graphic dimensions {:?}x{:?} do not match expected {expected_w}x{expected_h}.",
            probed.width, probed.height
        )));
    }
    if alpha_mode == AlphaChannelMode::StraightAlpha {
        verify_alpha_channel_pixels(&tools.ffmpeg, artifact_path, format, expected_w, expected_h)?;
    }
    Ok(())
}

fn verify_alpha_channel_pixels(
    ffmpeg_bin: &Path,
    artifact_path: &Path,
    format: RenderedContainerFormat,
    width: u32,
    height: u32,
) -> Result<(), GraphicsError> {
    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file,pipe",
    ]);
    if format == RenderedContainerFormat::WebmVp9Alpha {
        cmd.args(["-c:v", "libvpx-vp9"]);
    }
    cmd.arg("-i").arg(artifact_path).args([
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    let out = cmd
        .output()
        .map_err(|e| GraphicsError::Io(format!("Alpha check ffmpeg decode failed: {e}")))?;
    let expected = (width as usize) * (height as usize) * 4;
    if !out.status.success() || out.stdout.len() < expected {
        return Err(GraphicsError::AlphaDropped(format!(
            "Could not decode straight-alpha RGBA plane from `{}`.",
            artifact_path.display()
        )));
    }
    let has_transparent_px = out.stdout[..expected]
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] < 250);
    if !has_transparent_px {
        return Err(GraphicsError::AlphaDropped(
            "Rendered transparent overlay has 100% opaque alpha=255 across every pixel (alpha channel dropped)."
                .into(),
        ));
    }
    Ok(())
}

/// Extracts 3 representative straight-RGBA PNG QA stills at `10%`, `50%`, and `85%` of `duration_ms`
/// (`t10.png`, `t50.png`, `t85.png`) at exact `(width, height)` for agent visual self-verification & UI thumbnails (`GFX-04`).
pub fn extract_qa_stills_10_50_85(
    ffmpeg_bin: &Path,
    artifact_path: &Path,
    format: RenderedContainerFormat,
    duration_ms: u64,
    width: u32,
    height: u32,
    out_dir: &Path,
) -> Result<Vec<PathBuf>, GraphicsError> {
    let stills_dir = out_dir.join("stills");
    fs::create_dir_all(&stills_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
    let dur_sec = (duration_ms as f64 / 1000.0).max(0.1);
    let expected_bytes = (width as usize) * (height as usize) * 4;
    if expected_bytes == 0 {
        return Ok(Vec::new());
    }
    let mut paths = Vec::with_capacity(3);
    for (pct_tag, frac) in [("t10.png", 0.10), ("t50.png", 0.50), ("t85.png", 0.85)] {
        let seek_sec = (dur_sec * frac).clamp(0.0, (dur_sec - 0.10).max(0.0));
        let dest = stills_dir.join(pct_tag);
        let mut cmd = Command::new(ffmpeg_bin);
        cmd.args([
            "-nostdin",
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
        ]);
        if format == RenderedContainerFormat::WebmVp9Alpha {
            cmd.args(["-c:v", "libvpx-vp9"]);
        }
        cmd.args(["-ss", &format!("{seek_sec:.4}"), "-i"])
            .arg(artifact_path)
            .args([
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ]);
        let out = cmd
            .output()
            .map_err(|e| GraphicsError::Io(format!("QA still decode failed: {e}")))?;
        if out.status.success() && out.stdout.len() >= expected_bytes {
            // Write PNG via pure-Rust `image` crate using exact rendered dimensions `(width, height)`!
            if let Some(rgba_img) =
                image::RgbaImage::from_raw(width, height, out.stdout[..expected_bytes].to_vec())
            {
                rgba_img
                    .save(&dest)
                    .map_err(|e| GraphicsError::Io(format!("Failed saving QA PNG: {e}")))?;
                paths.push(dest);
            }
        }
    }
    Ok(paths)
}
