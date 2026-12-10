//! Telemetry-Free `HyperFramesCliAdapter` (`@hyperframes/cli@0.10.18`, `GFX-04`).
//!
//! Invokes pinned HyperFrames inside an isolated, `env_clear()`'d process group with
//! `HYPERFRAMES_NO_TELEMETRY=1`, `DO_NOT_TRACK=1`, `--strict-variables`, `--refuse-outside-files`,
//! localized offline `.woff2` / `.ttf` `@font-face` CSS, straight-alpha ProRes 4444 (`.mov`) and
//! VP9 Alpha (`.webm`), post-render `verify_rendered_graphic_output` pixel alpha check, and
//! `10% / 50% / 85%` QA still extraction.

use super::{
    adapter::{
        EngineStatus, GraphicValidationInput, GraphicsError, GraphicsRendererAdapter,
        IsolatedRenderRequest, MotionTemplateSummary, RenderProgressTick, RenderQualityTier,
        RenderedArtifact, RenderedContainerFormat, ValidationReport, extract_qa_stills_10_50_85,
        ffmpeg_supports_libvpx_vp9, verify_rendered_graphic_output,
    },
    sandbox::{
        EphemeralGraphicsJail, build_sandboxed_command, decode_html_entities_lower,
        ensure_custom_code_sandbox_ready, scan_untrusted_composition_dir,
        scan_untrusted_composition_sources, strip_benign_xml_namespaces_lower,
    },
};
use crate::{
    media::locate::{MediaTools, platform_exe_name},
    model::graphic::{
        AlphaChannelMode, GraphicDiagnostic, GraphicDiagnosticSeverity, GraphicSourceFormat,
        GraphicsEngineId, validate_graphic_source_rel_path,
    },
    settings::paths::OsPaths,
    typography::generate_hyperframes_fonts_css,
};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub const HYPERFRAMES_PINNED_VERSION: &str = "0.10.18";
pub const CHROME_HEADLESS_SHELL_PINNED_VERSION: &str = "158.0.8127.88";

#[derive(Clone, Debug)]
pub struct ResolvedHyperFramesRuntime {
    pub runtime_dir: PathBuf,
    pub node_bin: PathBuf,
    pub cli_script: PathBuf,
    pub headless_shell_bin: Option<PathBuf>,
    pub version: String,
}

pub struct HyperFramesCliAdapter {
    tools: MediaTools,
    explicit_runtime_dir: Option<PathBuf>,
}

impl HyperFramesCliAdapter {
    pub fn new(tools: MediaTools, explicit_runtime_dir: Option<PathBuf>) -> Self {
        Self {
            tools,
            explicit_runtime_dir,
        }
    }

    pub fn default_managed_runtime_dir() -> PathBuf {
        if let Some(env_dir) = std::env::var_os("UGLI_GRAPHICS_RUNTIME_DIR")
            && !env_dir.is_empty()
        {
            return PathBuf::from(env_dir);
        }
        OsPaths::resolve()
            .map(|p| p.app_data_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("GraphicsRuntime")
            .join("v1")
    }

    pub fn resolve_runtime(&self) -> Result<ResolvedHyperFramesRuntime, EngineStatus> {
        Self::resolve_runtime_at(self.explicit_runtime_dir.as_deref())
    }

    pub fn resolve_runtime_at(
        explicit_runtime_dir: Option<&Path>,
    ) -> Result<ResolvedHyperFramesRuntime, EngineStatus> {
        let rt_dir = explicit_runtime_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_managed_runtime_dir);
        if !rt_dir.is_dir() {
            if explicit_runtime_dir.is_none()
                && let Some(runtime) = Self::path_runtime()
            {
                return Ok(runtime);
            }

            return Err(EngineStatus::MissingRuntimePack {
                setup_hint: "Install the runtime with ugli-mcp --setup --graphics or install Node, Chromium and HyperFrames on PATH."
                    .into(),
            });
        }

        let node_name = platform_exe_name("node");
        let node_candidates = [rt_dir.join("bin").join(&node_name), rt_dir.join(&node_name)];
        let Some(node_bin) = node_candidates.into_iter().find(|p| p.is_file()) else {
            return Err(EngineStatus::Misconfigured {
                detail: format!(
                    "Graphics Runtime Pack at `{}` is missing `{node_name}`.",
                    rt_dir.display()
                ),
            });
        };

        let cli_candidates = [
            rt_dir.join("node_modules/hyperframes/bin/hyperframes.mjs"),
            rt_dir.join("node_modules/@hyperframes/cli/dist/index.js"),
            rt_dir.join("node_modules/@hyperframes/cli/bin/hyperframes.js"),
            rt_dir.join("cli/hyperframes.js"),
        ];
        let Some(cli_script) = cli_candidates.into_iter().find(|p| p.is_file()) else {
            return Err(EngineStatus::Misconfigured {
                detail: format!(
                    "Graphics Runtime Pack at `{}` is missing `@hyperframes/cli` entrypoint.",
                    rt_dir.display()
                ),
            });
        };

        let shell_name = platform_exe_name("chrome-headless-shell");
        let shell_candidates = [
            rt_dir.join("chrome-headless-shell").join(&shell_name),
            rt_dir.join("bin").join(&shell_name),
        ];
        let headless_shell_bin = shell_candidates.into_iter().find(|p| p.is_file());

        let version = fs::read_to_string(rt_dir.join("node_modules/hyperframes/package.json"))
            .or_else(|_| {
                fs::read_to_string(rt_dir.join("node_modules/@hyperframes/cli/package.json"))
            })
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["version"].as_str().map(str::to_owned))
            .unwrap_or_else(|| HYPERFRAMES_PINNED_VERSION.to_owned());

        Ok(ResolvedHyperFramesRuntime {
            runtime_dir: rt_dir,
            node_bin,
            cli_script,
            headless_shell_bin,
            version,
        })
    }

    fn path_runtime() -> Option<ResolvedHyperFramesRuntime> {
        let path = std::env::var_os("PATH")?;
        let find = |names: &[&str]| {
            std::env::split_paths(&path)
                .filter(|p| p.is_absolute())
                .find_map(|dir| {
                    names
                        .iter()
                        .map(|name| dir.join(name))
                        .find(|p| p.is_file())
                })
                .and_then(|p| p.canonicalize().ok())
        };
        let node_bin = find(&[&platform_exe_name("node")])?;
        let headless_shell_bin = find(&[
            &platform_exe_name("chrome-headless-shell"),
            &platform_exe_name("chromium"),
            &platform_exe_name("chrome"),
            "google-chrome",
        ])?;
        let launcher = find(&["hyperframes", "hyperframes.cmd"])?;
        // npm symlinks point at the JS entrypoint on Unix. On Windows resolve
        // the package beside the command shim instead of passing a .cmd to Node.
        let cli_script = if cfg!(windows) {
            let modules = launcher.parent()?.join("node_modules");
            [
                modules.join("hyperframes/bin/hyperframes.mjs"),
                modules.join("@hyperframes/cli/dist/index.js"),
            ]
            .into_iter()
            .find(|p| p.is_file())?
        } else {
            launcher
        };
        let (runtime_dir, package) = cli_script.ancestors().skip(1).find_map(|dir| {
            let package: Value =
                serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
            matches!(
                package["name"].as_str(),
                Some("hyperframes" | "@hyperframes/cli")
            )
            .then(|| (dir.to_owned(), package))
        })?;
        Some(ResolvedHyperFramesRuntime {
            runtime_dir,
            node_bin,
            cli_script,
            headless_shell_bin: Some(headless_shell_bin),
            version: package["version"].as_str()?.to_owned(),
        })
    }

    /// Configures a stripped `env_clear()` `Command` enforcing `HYPERFRAMES_NO_TELEMETRY=1`,
    /// `DO_NOT_TRACK=1`, offline loopback-only Chromium host rules, and zero inherited secrets.
    pub fn build_isolated_command(
        &self,
        rt: &ResolvedHyperFramesRuntime,
        ephemeral_home: &Path,
    ) -> Command {
        let mut cmd = Command::new(&rt.node_bin);
        cmd.env_clear();

        let mut path_dirs = Vec::new();
        let rt_bin = rt.runtime_dir.join("bin");
        if rt_bin.is_dir() {
            path_dirs.push(rt_bin);
        }
        if let Some(node_parent) = rt.node_bin.parent() {
            path_dirs.push(node_parent.to_path_buf());
        }
        if let Some(ff_parent) = self.tools.ffmpeg.parent() {
            path_dirs.push(ff_parent.to_path_buf());
        }
        if let Ok(joined_path) = std::env::join_paths(path_dirs) {
            cmd.env("PATH", joined_path);
        }

        let extract_cache = ephemeral_home.join("extract_cache");
        let _ = fs::create_dir_all(&extract_cache);

        cmd.env("HOME", ephemeral_home)
            .env("USERPROFILE", ephemeral_home)
            .env("TMPDIR", ephemeral_home)
            .env("TEMP", ephemeral_home)
            .env("TMP", ephemeral_home)
            .env("HYPERFRAMES_NO_TELEMETRY", "1")
            .env("DO_NOT_TRACK", "1")
            .env("NO_COLOR", "1")
            .env("HYPERFRAMES_FFMPEG_PATH", &self.tools.ffmpeg)
            .env("HYPERFRAMES_FFPROBE_PATH", &self.tools.ffprobe)
            .env("HYPERFRAMES_EXTRACT_CACHE_DIR", &extract_cache)
            .env(
                "HYPERFRAMES_CHROMIUM_ARGS",
                "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1 --disable-background-networking",
            );

        if let Some(ref shell) = rt.headless_shell_bin {
            cmd.env("PRODUCER_HEADLESS_SHELL_PATH", shell);
        }

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        cmd.arg(&rt.cli_script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Builds a Layer 3–5 OS-sandboxed (`sandbox-exec` on macOS, `bwrap --unshare-all` on Linux),
    /// `env_clear()`'d command confined to `jail` (`0o700`) and `rt.runtime_dir` (read-only).
    pub fn build_sandboxed_hyperframes_command(
        &self,
        rt: &ResolvedHyperFramesRuntime,
        jail: &EphemeralGraphicsJail,
        cli_subargs: &[String],
    ) -> Command {
        let mut path_dirs = Vec::new();
        let rt_bin = rt.runtime_dir.join("bin");
        if rt_bin.is_dir() {
            path_dirs.push(rt_bin);
        }
        if let Some(node_parent) = rt.node_bin.parent() {
            path_dirs.push(node_parent.to_path_buf());
        }
        if let Some(ff_parent) = self.tools.ffmpeg.parent() {
            path_dirs.push(ff_parent.to_path_buf());
        }
        for sys_bin in ["/usr/bin", "/bin"] {
            let p = PathBuf::from(sys_bin);
            if p.is_dir() {
                path_dirs.push(p);
            }
        }
        let joined_path_str = std::env::join_paths(path_dirs)
            .ok()
            .map(|os| os.to_string_lossy().into_owned())
            .unwrap_or_default();

        let extract_cache = jail.home_dir().join("extract_cache");
        let _ = fs::create_dir_all(&extract_cache);

        let mut ro_roots = vec![
            rt.runtime_dir.clone(),
            rt.node_bin.clone(),
            self.tools.ffmpeg.clone(),
            self.tools.ffprobe.clone(),
        ];
        if let Some(ref shell) = rt.headless_shell_bin {
            ro_roots.push(shell.clone());
        }

        let mut full_args = Vec::with_capacity(1 + cli_subargs.len());
        full_args.push(rt.cli_script.to_string_lossy().into_owned());
        full_args.extend_from_slice(cli_subargs);

        let mut allowed_path_env: Vec<(&str, &Path)> = vec![
            ("HYPERFRAMES_FFMPEG_PATH", &self.tools.ffmpeg),
            ("HYPERFRAMES_FFPROBE_PATH", &self.tools.ffprobe),
            ("HYPERFRAMES_EXTRACT_CACHE_DIR", &extract_cache),
        ];
        if let Some(ref shell) = rt.headless_shell_bin {
            allowed_path_env.push(("PRODUCER_HEADLESS_SHELL_PATH", shell));
        }
        let allowed_str_env: Vec<(&str, &str)> = if joined_path_str.is_empty() {
            Vec::new()
        } else {
            vec![("PATH", joined_path_str.as_str())]
        };

        build_sandboxed_command(
            &rt.node_bin,
            &full_args,
            jail,
            &ro_roots,
            &allowed_path_env,
            &allowed_str_env,
        )
    }
}

impl GraphicsRendererAdapter for HyperFramesCliAdapter {
    fn engine_id(&self) -> GraphicsEngineId {
        GraphicsEngineId::Hyperframes
    }

    fn engine_version(&self) -> String {
        match self.resolve_runtime() {
            Ok(rt) => rt.version,
            Err(_) => HYPERFRAMES_PINNED_VERSION.to_owned(),
        }
    }

    fn detect_availability(&self) -> EngineStatus {
        match self.resolve_runtime() {
            Ok(rt) => match self.verify_sandboxed_runtime_readable(&rt) {
                Ok(()) => EngineStatus::Installed {
                    version: rt.version,
                    runtime_dir: rt.runtime_dir,
                },
                Err(detail) => EngineStatus::Misconfigured { detail },
            },
            Err(status) => status,
        }
    }

    fn list_templates(&self) -> Vec<MotionTemplateSummary> {
        super::templates::builtin_hyperframes_motion_templates()
    }

    fn validate(&self, spec: &GraphicValidationInput) -> Result<ValidationReport, GraphicsError> {
        let mut report = scan_untrusted_composition_sources(spec);
        if !report.valid {
            return Ok(report);
        }

        // If the managed runtime pack is installed locally, enforce Layer 6 OS sandbox readiness
        // for Workflow B custom code (while allowing byte-verified Workflow A built-in templates
        // on `DegradedTemplateOnly` hosts per Doc 18 §1.3) before spawning `hyperframes check --json`!
        if let Ok(rt) = self.resolve_runtime() {
            if !super::templates::is_content_verified_builtin_hyperframes_files(&spec.source_files)
            {
                ensure_custom_code_sandbox_ready()?;
            }
            let jail = EphemeralGraphicsJail::create_from_memory_files(
                None,
                &spec.source_files,
                &std::collections::BTreeMap::new(),
                None,
            )?;
            let _ = prepare_staged_hyperframes_entry_html(
                jail.staged_src_dir(),
                &spec.entry_file,
                spec.width,
                spec.height,
                spec.fps_num,
                spec.fps_den,
                (spec.duration_ms as f64 / 1000.0).clamp(0.1, 60.0),
            );
            let mut check_args = vec![
                "check".to_owned(),
                jail.staged_src_dir().to_string_lossy().into_owned(),
            ];
            if !is_real_hyperframes_v10_runtime(&rt) {
                check_args.push("--entry".to_owned());
                check_args.push(spec.entry_file.clone());
            }
            check_args.push("--json".to_owned());
            let mut cmd = self.build_sandboxed_hyperframes_command(&rt, &jail, &check_args);
            let isolated = crate::lifecycle::isolate_process_group(&mut cmd);

            if let Ok(mut child) = cmd.spawn() {
                let _tracked =
                    crate::lifecycle::track_child(child.id(), "hyperframes_check", isolated);
                let wait_res = wait_child_with_timeout(&mut child, Duration::from_secs(15), None);
                match wait_res {
                    Ok((status, stdout, stderr)) => {
                        parse_hyperframes_check_json(
                            &stdout,
                            &stderr,
                            status.success(),
                            &mut report,
                        );
                    }
                    Err(e) => {
                        report.errors.push(GraphicDiagnostic {
                            severity: GraphicDiagnosticSeverity::Error,
                            code: "check_timeout".into(),
                            message: e.to_string(),
                            line: None,
                            timestamp_s: None,
                        });
                    }
                }
            }
        }

        report.valid = report.errors.is_empty();
        Ok(report)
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

        // Layer 1: Always run static untrusted composition source verification on `req.staged_src_dir`
        // BEFORE staging fonts/assets or spawning subprocesses (prevents malicious `.ugli` files opened from disk from bypassing Layer 1!).
        let static_rep = scan_untrusted_composition_dir(
            &req.staged_src_dir,
            &req.entry_file,
            &req.manifest,
            req.width,
            req.height,
            req.fps_num,
            req.fps_den,
            req.duration_ms,
        )?;
        if !static_rep.valid {
            let summary = static_rep
                .errors
                .first()
                .map(|d| format!("{}: {}", d.code, d.message))
                .unwrap_or_else(|| "Composition failed Layer 1 static security scan.".into());
            return Err(GraphicsError::SandboxViolation(summary));
        }

        // Layer 6: Enforce fail-closed OS kernel sandbox self-test for Workflow B custom code
        // (while allowing byte-verified Workflow A built-in templates on `DegradedTemplateOnly` hosts per Doc 18 §1.3)!
        if !super::templates::is_content_verified_builtin_hyperframes_dir(&req.staged_src_dir) {
            ensure_custom_code_sandbox_ready()?;
        }

        let rt = self.resolve_runtime().map_err(|status| match status {
            EngineStatus::MissingRuntimePack { setup_hint } => {
                GraphicsError::EngineNotInstalled(setup_hint)
            }
            EngineStatus::Misconfigured { detail } => GraphicsError::EngineNotInstalled(detail),
            EngineStatus::Installed { .. } => {
                GraphicsError::Internal("unreachable runtime state".into())
            }
        })?;

        fs::create_dir_all(&req.output_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;

        // Layer 2: `0o700` ephemeral staging jail (validates `approved_assets`, rejects symlinks &
        // sensitive paths, stages offline `fonts/*`, never mutates `req.staged_src_dir`, auto-purges on Drop!)
        let jail = EphemeralGraphicsJail::create_from_source_dir(
            Some(&req.output_dir),
            &req.staged_src_dir,
            &req.approved_assets,
            None,
        )?;

        let dur_sec = (req.duration_ms as f64 / 1000.0).clamp(0.1, 60.0);
        prepare_staged_hyperframes_entry_html(
            jail.staged_src_dir(),
            &req.entry_file,
            req.width,
            req.height,
            req.fps_num,
            req.fps_den,
            dur_sec,
        )?;

        let vars_path = jail.out_dir().join("vars.json");
        let vars_bytes = serde_json::to_vec_pretty(&req.manifest.to_runtime_variables_map())
            .map_err(|e| GraphicsError::Internal(e.to_string()))?;
        fs::write(&vars_path, vars_bytes).map_err(|e| GraphicsError::Io(e.to_string()))?;

        let (container_fmt, hf_format_arg) = if req.alpha_mode == AlphaChannelMode::Opaque {
            (RenderedContainerFormat::Mp4Opaque, "mp4")
        } else if req.quality == RenderQualityTier::Draft
            && ffmpeg_supports_libvpx_vp9(&self.tools.ffmpeg)
        {
            (RenderedContainerFormat::WebmVp9Alpha, "webm")
        } else {
            (RenderedContainerFormat::MovProRes4444, "mov")
        };
        let jail_artifact_path = jail
            .out_dir()
            .join(format!("artifact.{}", container_fmt.extension()));
        let out_path = req
            .output_dir
            .join(format!("artifact.{}", container_fmt.extension()));
        let fps_arg = format_hyperframes_fps_arg(req.fps_num, req.fps_den);
        let quality_arg = match req.quality {
            RenderQualityTier::Draft => "draft",
            RenderQualityTier::Final => "delivery",
        };
        let workers = if req.low_memory_mode {
            1
        } else {
            req.workers.clamp(1, 2)
        };

        let mut render_args = vec![
            "render".to_owned(),
            jail.staged_src_dir().to_string_lossy().into_owned(),
        ];
        if !is_real_hyperframes_v10_runtime(&rt) && req.entry_file != "index.html" {
            render_args.push("--entry".to_owned());
            render_args.push(req.entry_file.clone());
        }
        render_args.extend([
            "--output".to_owned(),
            jail_artifact_path.to_string_lossy().into_owned(),
            "--format".to_owned(),
            hf_format_arg.to_owned(),
            "--quality".to_owned(),
            quality_arg.to_owned(),
            "--fps".to_owned(),
            fps_arg,
            "--end".to_owned(),
            format!("{dur_sec:.4}"),
            "--variables-file".to_owned(),
            vars_path.to_string_lossy().into_owned(),
            "--strict-variables".to_owned(),
            "--refuse-outside-files".to_owned(),
            "--no-wait".to_owned(),
            "--workers".to_owned(),
            workers.to_string(),
            "--browser-timeout".to_owned(),
            "15".to_owned(),
            "--player-ready-timeout".to_owned(),
            "15000".to_owned(),
        ]);
        if req.low_memory_mode {
            render_args.push("--low-memory-mode".to_owned());
        }

        let mut cmd = self.build_sandboxed_hyperframes_command(&rt, &jail, &render_args);

        on_progress(RenderProgressTick {
            phase: "spawning_hyperframes".into(),
            progress_pct: 5,
            detail: Some(format!(
                "Rendering {}x{} ({})",
                req.width,
                req.height,
                container_fmt.as_str()
            )),
        });

        let isolated = crate::lifecycle::isolate_process_group(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| GraphicsError::Io(format!("Failed spawning HyperFrames CLI: {e}")))?;
        let _tracked = crate::lifecycle::track_child(child.id(), "hyperframes_render", isolated);

        let latest_pct = Arc::new(Mutex::new(5u8));
        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stderr_buf = Arc::new(Mutex::new(String::new()));

        let out_handle = child.stdout.take().map(|out| {
            let pct_ref = Arc::clone(&latest_pct);
            let buf_ref = Arc::clone(&stdout_buf);
            std::thread::spawn(move || {
                let reader = BufReader::new(out);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(pct) = parse_progress_percentage(&line)
                        && let Ok(mut g) = pct_ref.lock()
                    {
                        *g = (*g).max(pct.min(95));
                    }
                    if let Ok(mut b) = buf_ref.lock()
                        && b.len() < 64 * 1024
                    {
                        b.push_str(&line);
                        b.push('\n');
                    }
                }
            })
        });
        let err_handle = child.stderr.take().map(|err| {
            let pct_ref = Arc::clone(&latest_pct);
            let buf_ref = Arc::clone(&stderr_buf);
            std::thread::spawn(move || {
                let reader = BufReader::new(err);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(pct) = parse_progress_percentage(&line)
                        && let Ok(mut g) = pct_ref.lock()
                    {
                        *g = (*g).max(pct.min(95));
                    }
                    if let Ok(mut b) = buf_ref.lock()
                        && b.len() < 64 * 1024
                    {
                        b.push_str(&line);
                        b.push('\n');
                    }
                }
            })
        });

        let started = Instant::now();
        let mut last_reported = 5u8;
        let status = loop {
            if cancel.load(Ordering::Relaxed) {
                terminate_process_group(&mut child);
                let _ = out_handle.map(|h| h.join());
                let _ = err_handle.map(|h| h.join());
                return Err(GraphicsError::Cancelled);
            }
            if started.elapsed() > req.timeout {
                terminate_process_group(&mut child);
                let _ = out_handle.map(|h| h.join());
                let _ = err_handle.map(|h| h.join());
                return Err(GraphicsError::RenderTimeout(format!(
                    "HyperFrames render exceeded {:.1}s watchdog timeout.",
                    req.timeout.as_secs_f64()
                )));
            }
            if let Ok(g) = latest_pct.lock()
                && *g > last_reported
            {
                last_reported = *g;
                on_progress(RenderProgressTick {
                    phase: "rendering_frames".into(),
                    progress_pct: last_reported,
                    detail: None,
                });
            }
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    terminate_process_group(&mut child);
                    return Err(GraphicsError::Io(e.to_string()));
                }
            }
        };

        let _ = out_handle.map(|h| h.join());
        let _ = err_handle.map(|h| h.join());

        let stderr_text = stderr_buf.lock().map(|s| s.clone()).unwrap_or_default();
        let stdout_text = stdout_buf.lock().map(|s| s.clone()).unwrap_or_default();

        if !status.success() {
            let combined = if stderr_text.trim().is_empty() {
                stdout_text.trim().to_owned()
            } else {
                stderr_text.trim().to_owned()
            };
            if combined.contains("outside")
                || combined.contains("EACCES")
                || combined.contains("EPERM")
                || combined.contains("Operation not permitted")
                || combined.contains("sandbox")
            {
                return Err(GraphicsError::SandboxViolation(combined));
            }
            return Err(GraphicsError::LintFailed {
                message: format!("HyperFrames CLI exited with {status}: {combined}"),
                diagnostics: vec![GraphicDiagnostic {
                    severity: GraphicDiagnosticSeverity::Error,
                    code: "hyperframes_render_failed".into(),
                    message: combined,
                    line: None,
                    timestamp_s: None,
                }],
            });
        }

        // Layer 6: Verify output dimensions/alpha inside the jail BEFORE promoting out of the jail!
        verify_rendered_graphic_output(
            &self.tools,
            &jail_artifact_path,
            container_fmt,
            req.width,
            req.height,
            req.alpha_mode,
        )?;
        if fs::rename(&jail_artifact_path, &out_path).is_err() {
            fs::copy(&jail_artifact_path, &out_path)
                .map_err(|e| GraphicsError::Io(e.to_string()))?;
        }
        drop(jail);
        let stills = extract_qa_stills_10_50_85(
            &self.tools.ffmpeg,
            &out_path,
            container_fmt,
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
            format: container_fmt,
            width: req.width,
            height: req.height,
            fps_num: req.fps_num,
            fps_den: req.fps_den,
            frame_count: req.frame_count(),
            duration_flicks: req.duration_flicks(),
            has_straight_alpha: req.alpha_mode == AlphaChannelMode::StraightAlpha,
            representative_frames: stills,
            diagnostics: Vec::new(),
        })
    }
}

/// Pure-Rust static AST/pattern validator for HyperFrames HTML/CSS/JS compositions (`Layer 1` + `@hyperframes/lint` preflight).
pub fn static_validate_hyperframes_composition(spec: &GraphicValidationInput) -> ValidationReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if spec.source_format != GraphicSourceFormat::HyperframesHtml {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "expected_hyperframes_html".into(),
            message: "HyperFrames compositions must use sourceFormat `hyperframes_html`.".into(),
            line: None,
            timestamp_s: None,
        });
    }
    if let Err(e) = spec.manifest.validate(&[]) {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "invalid_manifest".into(),
            message: e.to_string(),
            line: None,
            timestamp_s: None,
        });
    }
    for rel in spec.source_files.keys() {
        if let Err(msg) = validate_graphic_source_rel_path(rel) {
            errors.push(GraphicDiagnostic {
                severity: GraphicDiagnosticSeverity::Error,
                code: "unsafe_source_path".into(),
                message: msg,
                line: None,
                timestamp_s: None,
            });
        }
    }

    let Some(entry_html) = spec.source_files.get(&spec.entry_file) else {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "missing_entry_html".into(),
            message: format!(
                "Entry HTML `{}` not found in composition files.",
                spec.entry_file
            ),
            line: None,
            timestamp_s: None,
        });
        return ValidationReport {
            valid: false,
            errors,
            warnings,
        };
    };

    let mut saw_timeline_hook = false;
    for (rel_path, content) in &spec.source_files {
        if content.contains("__timelines")
            || content.contains("hf-seek")
            || content.contains("gsap.timeline")
            || content.contains("anime.createTimeline")
        {
            saw_timeline_hook = true;
        }
        for (idx, line) in content.lines().enumerate() {
            let line_no = (idx + 1) as u32;
            let lower = strip_benign_xml_namespaces_lower(&decode_html_entities_lower(line));

            for proto in ["http://", "https://", "ws://", "wss://", "ftp://"] {
                if lower.contains(proto) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "external_network_url".into(),
                        message: format!(
                            "External network URL (`{proto}...`) in `{rel_path}` is blocked by zero-network sandbox; use bundled fonts/libs and `approvedAssetIds`."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }
            for proto_rel in [
                "src=\"//",
                "src='//",
                "href=\"//",
                "href='//",
                "url(//",
                "url(\"//",
                "url('//",
                "fetch(\"//",
                "fetch('//",
                "import(\"//",
                "import('//",
            ] {
                if lower.contains(proto_rel) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "external_network_url".into(),
                        message: format!(
                            "Protocol-relative external URL (`{proto_rel}...`) in `{rel_path}` is blocked by zero-network sandbox."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }
            if lower.contains("file://") {
                errors.push(GraphicDiagnostic {
                    severity: GraphicDiagnosticSeverity::Error,
                    code: "unsafe_file_url".into(),
                    message: format!(
                        "Direct `file://` URL in `{rel_path}` is forbidden; reference relative `assets/<name>` via `approvedAssetIds`."
                    ),
                    line: Some(line_no),
                    timestamp_s: None,
                });
            }
            for banned_api in [
                "child_process",
                "require(\"fs\")",
                "require('fs')",
                "node:fs",
                "node:child_process",
                "rtcpeerconnection",
                "webkitrtcpeerconnection",
            ] {
                if lower.contains(banned_api) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "sandbox_blocked_api".into(),
                        message: format!(
                            "Disallowed host/network API `{banned_api}` detected in `{rel_path}`."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }
            for nondet in ["date.now(", "setinterval(", "settimeout("] {
                if lower.contains(nondet) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "non_deterministic_clock".into(),
                        message: format!(
                            "Wall-clock timer `{nondet}` in `{rel_path}` breaks frame-accurate deterministic rendering; drive animations from `window.__timelines` or `hf-seek`."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }
        }
    }

    if !entry_html.to_ascii_lowercase().contains("data-width=")
        || !entry_html.to_ascii_lowercase().contains("data-height=")
    {
        warnings.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Warning,
            code: "missing_canvas_data_attrs".into(),
            message: "Entry HTML should declare explicit `data-width` and `data-height` on `<body>` or `<html>`.".into(),
            line: None,
            timestamp_s: None,
        });
    }
    if !saw_timeline_hook {
        warnings.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Warning,
            code: "missing_timeline_hook".into(),
            message: "Composition does not register `window.__timelines` or an `hf-seek` listener; animation may appear static.".into(),
            line: None,
            timestamp_s: None,
        });
    }

    ValidationReport {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

fn parse_hyperframes_check_json(
    stdout: &str,
    stderr: &str,
    exit_ok: bool,
    report: &mut ValidationReport,
) {
    if let Ok(val) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(errs) = val["errors"].as_array() {
            for item in errs {
                report.errors.push(GraphicDiagnostic {
                    severity: GraphicDiagnosticSeverity::Error,
                    code: item["code"]
                        .as_str()
                        .or_else(|| item["rule"].as_str())
                        .unwrap_or("hyperframes_lint")
                        .to_owned(),
                    message: item["message"]
                        .as_str()
                        .unwrap_or("HyperFrames lint error")
                        .to_owned(),
                    line: item["line"].as_u64().map(|n| n as u32),
                    timestamp_s: item["timestamp"].as_f64(),
                });
            }
        }
        if let Some(warns) = val["warnings"].as_array() {
            for item in warns {
                report.warnings.push(GraphicDiagnostic {
                    severity: GraphicDiagnosticSeverity::Warning,
                    code: item["code"]
                        .as_str()
                        .or_else(|| item["rule"].as_str())
                        .unwrap_or("hyperframes_warn")
                        .to_owned(),
                    message: item["message"]
                        .as_str()
                        .unwrap_or("HyperFrames lint warning")
                        .to_owned(),
                    line: item["line"].as_u64().map(|n| n as u32),
                    timestamp_s: item["timestamp"].as_f64(),
                });
            }
        }
    } else if !exit_ok {
        let msg = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        report.errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "hyperframes_check_failed".into(),
            message: msg.to_owned(),
            line: None,
            timestamp_s: None,
        });
    }
}

fn parse_progress_percentage(line: &str) -> Option<u8> {
    if let Ok(val) = serde_json::from_str::<Value>(line.trim())
        && let Some(p) = val["progress"]
            .as_f64()
            .or_else(|| val["progressPct"].as_f64())
            .or_else(|| val["percent"].as_f64())
    {
        let normalized = if p <= 1.0 && line.contains("\"progress\"") {
            (p * 100.0).round()
        } else {
            p.round()
        };
        return Some(normalized.clamp(0.0, 100.0) as u8);
    }
    if let Some(pct_pos) = line.find('%') {
        let prefix = line[..pct_pos].trim_end();
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(v) = digits.parse::<f64>()
            && (0.0..=100.0).contains(&v)
        {
            return Some(v.round() as u8);
        }
    }
    None
}

fn wait_child_with_timeout(
    child: &mut Child,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<(std::process::ExitStatus, String, String), GraphicsError> {
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_t = out_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut p, &mut s);
            s
        })
    });
    let err_t = err_pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut p, &mut s);
            s
        })
    });
    let started = Instant::now();
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            terminate_process_group(child);
            return Err(GraphicsError::Cancelled);
        }
        if started.elapsed() > timeout {
            terminate_process_group(child);
            return Err(GraphicsError::RenderTimeout(format!(
                "Subprocess timed out after {:.1}s",
                timeout.as_secs_f64()
            )));
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                let stdout = out_t.and_then(|t| t.join().ok()).unwrap_or_default();
                let stderr = err_t.and_then(|t| t.join().ok()).unwrap_or_default();
                return Ok((st, stdout, stderr));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                terminate_process_group(child);
                return Err(GraphicsError::Io(e.to_string()));
            }
        }
    }
}

/// Stages localized `ugli-fonts.css` and read-only bundled `SIL OFL-1.1` / `Twemoji` font binaries
/// into `<staged_src>/fonts/*` so offline headless Chromium renders (`--refuse-outside-files`)
/// resolve every `@font-face` URL with zero `404`s and zero external requests (`POC 8`).
pub(crate) fn stage_offline_fonts_into_composition(staged_src: &Path) -> Result<(), String> {
    let fonts_dir = staged_src.join("fonts");
    fs::create_dir_all(&fonts_dir).map_err(|e| format!("Failed creating staged fonts dir: {e}"))?;
    fs::write(
        staged_src.join("ugli-fonts.css"),
        generate_hyperframes_fonts_css("fonts"),
    )
    .map_err(|e| format!("Failed writing ugli-fonts.css: {e}"))?;

    for fam in crate::typography::bundled_font_families() {
        for face in &fam.faces {
            if let Some((src_font, _mime)) =
                crate::typography::resolve_bundled_font_asset(&face.file_name)
            {
                let dst_font = fonts_dir.join(&face.file_name);
                if dst_font.exists() {
                    continue;
                }
                // On Unix, `<jail>/src` is kernel-enforced read-only and `Drop` never `chmod`s file inodes,
                // so hardlinking saves ~12 MB of font copies per render; on Windows, copy to avoid shared NTFS attributes.
                let linked = if cfg!(unix) {
                    fs::hard_link(&src_font, &dst_font).is_ok()
                } else {
                    false
                };
                if !linked {
                    fs::copy(&src_font, &dst_font).map_err(|e| {
                        format!("Failed staging bundled font `{}`: {e}", face.file_name)
                    })?;
                    if let Ok(m) = fs::metadata(&dst_font) {
                        let mut perms = m.permissions();
                        perms.set_readonly(true);
                        let _ = fs::set_permissions(&dst_font, perms);
                    }
                }
            }
        }
    }
    Ok(())
}

impl HyperFramesCliAdapter {
    fn verify_sandboxed_runtime_readable(
        &self,
        rt: &ResolvedHyperFramesRuntime,
    ) -> Result<(), String> {
        use std::collections::HashSet;
        use std::sync::OnceLock;
        // Cache only positive (`Ok(())`) sandbox probes so a runtime installed or repaired
        // in-place during the lifetime of `ugli-mcp` immediately becomes ready on the next check!
        static VERIFIED_OK_CACHE: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
        let cache = VERIFIED_OK_CACHE.get_or_init(|| Mutex::new(HashSet::new()));
        let cache_key = rt.cli_script.clone();
        if let Ok(guard) = cache.lock()
            && guard.contains(&cache_key)
        {
            return Ok(());
        }
        let mut dummy_files = std::collections::BTreeMap::new();
        dummy_files.insert("index.html".to_owned(), "<body>ok</body>".to_owned());
        let res = match EphemeralGraphicsJail::create_from_memory_files(
            None,
            &dummy_files,
            &std::collections::BTreeMap::new(),
            None,
        ) {
            Ok(jail) => {
                let mut ro_roots = vec![
                    rt.runtime_dir.clone(),
                    self.tools.ffmpeg.clone(),
                    self.tools.ffprobe.clone(),
                ];
                if let Some(ref shell) = rt.headless_shell_bin {
                    ro_roots.push(shell.clone());
                }
                let probe_args = vec![
                    "-e".to_owned(),
                    "const fs=require('fs');fs.readFileSync(process.argv[1]);process.stdout.write('HF_SBX_OK');".to_owned(),
                    rt.cli_script.to_string_lossy().into_owned(),
                ];
                let mut cmd =
                    build_sandboxed_command(&rt.node_bin, &probe_args, &jail, &ro_roots, &[], &[]);
                match cmd.output() {
                    Ok(out)
                        if out.status.success()
                            && String::from_utf8_lossy(&out.stdout).contains("HF_SBX_OK") =>
                    {
                        Ok(())
                    }
                    Ok(out) => Err(format!(
                        "Sandboxed HyperFrames runtime check failed ({}): {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    )),
                    Err(e) => Err(format!("Failed spawning sandboxed Node runtime probe: {e}")),
                }
            }
            Err(e) => Err(format!("Failed creating runtime check jail: {e}")),
        };
        if res.is_ok()
            && let Ok(mut guard) = cache.lock()
        {
            guard.insert(cache_key);
        }
        res
    }
}

fn is_real_hyperframes_v10_runtime(rt: &ResolvedHyperFramesRuntime) -> bool {
    rt.runtime_dir
        .join("node_modules/hyperframes/package.json")
        .is_file()
        || rt
            .cli_script
            .to_string_lossy()
            .contains("node_modules/hyperframes/")
}

fn format_hyperframes_fps_arg(fps_num: u32, fps_den: u32) -> String {
    let num = fps_num.max(1);
    let den = fps_den.max(1);
    if num.is_multiple_of(den) {
        (num / den).clamp(1, 240).to_string()
    } else {
        format!("{num}/{den}")
    }
}

/// Normalizes `<staged_src>/<entry_file>` inside the ephemeral jail (never mutating the project's
/// canonical `src/` files!) so HyperFrames `v0.10.18` always finds `<div data-composition-id="main"
/// data-width="..." data-height="..." data-fps="..." data-duration="...">`, scales `1080×1920`
/// layouts cleanly when `Draft` requests `540×960`, and bridges legacy `window.__timelines = [...]`
/// arrays to `window.__timelines.main`.
fn prepare_staged_hyperframes_entry_html(
    staged_src: &Path,
    entry_file: &str,
    target_w: u32,
    target_h: u32,
    fps_num: u32,
    fps_den: u32,
    dur_sec: f64,
) -> Result<(), GraphicsError> {
    let entry_path = staged_src.join(entry_file);
    let Ok(raw_html) = fs::read_to_string(&entry_path) else {
        return Ok(());
    };
    let authored_w = extract_first_int_data_attr(&raw_html, "data-width").unwrap_or(target_w);
    let authored_h = extract_first_int_data_attr(&raw_html, "data-height").unwrap_or(target_h);
    let fps_int = (fps_num.max(1) / fps_den.max(1)).clamp(1, 240);
    let dur_str = format!("{dur_sec:.4}");

    let mut html = replace_or_keep_data_attr(&raw_html, "data-width", &target_w.to_string());
    html = replace_or_keep_data_attr(&html, "data-height", &target_h.to_string());
    html = replace_or_keep_data_attr(&html, "data-duration", &dur_str);

    // Ensure a `<div ... data-composition-id=...>` root element exists with `data-duration`.
    if !html.to_ascii_lowercase().contains("data-composition-id=") {
        if let Some(body_open_end) = find_opening_tag_close(&html, "<body") {
            let wrapper_open = format!(
                "<div id=\"__ugli_hf_root\" data-composition-id=\"main\" data-width=\"{target_w}\" data-height=\"{target_h}\" data-fps=\"{fps_int}\" data-duration=\"{dur_str}\" style=\"position:relative;width:{authored_w}px;height:{authored_h}px;background:transparent;overflow:hidden;\">"
            );
            html.insert_str(body_open_end + 1, &wrapper_open);
            if let Some(body_close) = html.to_ascii_lowercase().rfind("</body>") {
                html.insert_str(body_close, "</div>");
            } else {
                html.push_str("</div>");
            }
        }
    } else if let Some(comp_pos) = html.to_ascii_lowercase().find("data-composition-id=") {
        // Ensure the tag carrying `data-composition-id` also carries `data-duration`.
        let tag_start = html[..comp_pos].rfind('<').unwrap_or(0);
        if let Some(rel_end) = html[comp_pos..].find('>') {
            let tag_end = comp_pos + rel_end;
            let tag_slice = &html[tag_start..tag_end];
            if !tag_slice.to_ascii_lowercase().contains("data-duration=") {
                html.insert_str(tag_end, &format!(" data-duration=\"{dur_str}\""));
            }
        }
    }

    // Inject viewport scale CSS (when Draft downscales e.g. `1080×1920 -> 540×960`) and an
    // automatic `window.__timelines` array -> `{ main: tl }` bridge for custom Workflow B HTML!
    let scale_x = f64::from(target_w) / f64::from(authored_w.max(1));
    let scale_y = f64::from(target_h) / f64::from(authored_h.max(1));
    let needs_scale = (scale_x - 1.0).abs() > 1e-3 || (scale_y - 1.0).abs() > 1e-3;
    let scale_style = if needs_scale {
        format!(
            "<style id=\"__ugli_hf_scale\">html,body{{width:{target_w}px!important;height:{target_h}px!important;overflow:hidden!important}}#stage,#__ugli_hf_root,[data-composition-id]{{width:{authored_w}px!important;height:{authored_h}px!important;transform:scale({scale_x:.6},{scale_y:.6})!important;transform-origin:0 0!important}}</style>"
        )
    } else {
        String::new()
    };
    let bridge_script = "<script id=\"__ugli_hf_bridge\">(function(){var t=window.__timelines;if(Array.isArray(t)&&t[0]){if(t.main){window.__timelines={main:t.main};return;}var b=t[0],c=0,w={duration:function(){return typeof b.duration==='function'?b.duration():Number(b.duration)||1;},totalDuration:function(){return w.duration();},time:function(v){if(v!==undefined){c=Number(v)||0;if(typeof b.seek==='function')b.seek(c);return w;}return c;},totalTime:function(v){return w.time(v);},seek:function(s){c=Number(s)||0;if(typeof b.seek==='function')b.seek(c);return w;},play:function(){return w;},pause:function(){if(typeof b.pause==='function')b.pause();return w;},paused:function(){return true;}};window.__timelines={main:w};}})();</script>";
    let injection = format!("{scale_style}{bridge_script}");
    if let Some(body_close) = html.to_ascii_lowercase().rfind("</body>") {
        html.insert_str(body_close, &injection);
    } else {
        html.push_str(&injection);
    }

    fs::write(&entry_path, html.as_bytes()).map_err(|e| GraphicsError::Io(e.to_string()))?;
    if entry_file != "index.html" {
        let index_path = staged_src.join("index.html");
        if !index_path.exists() {
            fs::write(&index_path, html.as_bytes())
                .map_err(|e| GraphicsError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn extract_first_int_data_attr(html: &str, attr_name: &str) -> Option<u32> {
    let needle = format!("{attr_name}=");
    let lower = html.to_ascii_lowercase();
    let idx = lower.find(&needle)?;
    let rest = html[idx + needle.len()..].trim_start();
    let q = rest.chars().next()?;
    if q != '"' && q != '\'' {
        return None;
    }
    let val = &rest[1..];
    let end = val.find(q)?;
    val[..end].trim().parse::<u32>().ok().filter(|&v| v > 0)
}

fn replace_or_keep_data_attr(html: &str, attr_name: &str, new_val: &str) -> String {
    let needle = format!("{attr_name}=");
    let mut out = String::with_capacity(html.len() + 32);
    let mut cursor = 0usize;
    let lower = html.to_ascii_lowercase();
    while let Some(rel) = lower[cursor..].find(&needle) {
        let start = cursor + rel;
        out.push_str(&html[cursor..start]);
        let val_start = start + needle.len();
        let bytes = html.as_bytes();
        if let Some(&q) = bytes.get(val_start)
            && (q == b'"' || q == b'\'')
            && let Some(end_rel) = html[val_start + 1..].find(q as char)
        {
            let ch = q as char;
            out.push_str(&format!("{attr_name}={ch}{new_val}{ch}"));
            cursor = val_start + 1 + end_rel + 1;
            continue;
        }
        out.push_str(&needle);
        cursor = val_start;
    }
    out.push_str(&html[cursor..]);
    out
}

fn find_opening_tag_close(html: &str, tag_prefix_lower: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find(tag_prefix_lower)?;
    let mut in_quote: Option<u8> = None;
    let bytes = html.as_bytes();
    for (offset, &b) in bytes[start..].iter().enumerate() {
        match in_quote {
            Some(q) if b == q => in_quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => in_quote = Some(b),
            None if b == b'>' => return Some(start + offset),
            None => {}
        }
    }
    None
}

/// Terminates the entire child process group (`node` + `chrome-headless-shell`) across macOS,
/// Linux, and Windows so zero orphan browser processes remain after cancellation or timeout!
pub fn terminate_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        if let Ok(raw) = i32::try_from(child.id())
            && raw > 1
            && raw != nix::unistd::getpgrp().as_raw()
        {
            let pgid = Pid::from_raw(raw);
            let _ = killpg(pgid, Signal::SIGTERM);
            std::thread::sleep(Duration::from_millis(40));
            let _ = killpg(pgid, Signal::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}
