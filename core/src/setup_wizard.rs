//! Local command-line setup and dependency diagnostics.
use crate::{
    graphics::installer::{
        CoreCreativeBootstrapReport, InstalledPackReceipt, RuntimeDoctorReport,
        UninstallRuntimeReport, bootstrap_core_creative_pack, check_lite_runtime_health,
        install_graphics_runtime_from_local, install_graphics_runtime_from_remote,
        remote_pack_auto_download_enabled, seed_creative_catalog_cache,
        uninstall_managed_runtime_packs,
    },
    settings::{
        agents::{
            HostOsKind, McpClientTarget, register_lite_mcp_client_at, unregister_lite_mcp_client_at,
        },
        paths::{OsPaths, normalize_display_path},
    },
    tools::security::persist_approved_root,
    transcribe::headless::{
        GgmlArtifactSpec, install_or_verify_ggml_model, runnable_speech_model_status_at,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupCliSummary {
    pub action: String,
    pub ensured_user_dirs: bool,
    pub approved_roots_added: Vec<String>,
    pub registered_clients: Vec<String>,
    pub unregistered_clients: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creative_bootstrap: Option<CoreCreativeBootstrapReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graphics_runtime_receipt: Option<InstalledPackReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstall_report: Option<UninstallRuntimeReport>,
    pub doctor: RuntimeDoctorReport,
}

fn parse_client_targets_csv(raw: &str) -> Result<Vec<McpClientTarget>, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(McpClientTarget::ALL.to_vec());
    }
    let mut out = Vec::new();
    for tok in trimmed.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let target = McpClientTarget::from_slug(t).ok_or_else(|| {
            format!(
                "Unknown MCP client `{t}` (expected one of: claude_desktop, claude_code, codex, antigravity, cursor, opencode, all, none)."
            )
        })?;
        if !out.contains(&target) {
            out.push(target);
        }
    }
    Ok(out)
}

pub fn run_doctor_cli(args: &[String]) -> io::Result<()> {
    let want_json = args.iter().any(|a| a == "--json");
    let report = check_lite_runtime_health(None, None, None)
        .map_err(|e| io::Error::other(format!("Doctor check failed: {e}")))?;
    if want_json {
        let txt = serde_json::to_string_pretty(&report).map_err(io::Error::other)?;
        println!("{txt}");
    } else {
        println!("Ugli v{} Runtime Health", report.version);
        println!(
            "  OS / Target      : {} ({})",
            report.host_os,
            report.target_triple.as_deref().unwrap_or("unknown")
        );
        println!("  Projects Dir     : {}", report.projects_dir);
        println!("  Exports Dir      : {}", report.exports_dir);
        println!(
            "  FFmpeg Ready     : {} ({})",
            report.ffmpeg_ready,
            report.ffmpeg_version.as_deref().unwrap_or("missing")
        );
        println!("  VP9 Alpha Ready  : {}", report.ffmpeg_vp9_alpha);
        println!(
            "  Creative Catalog : {} assets indexed (notices: {})",
            report.creative_catalog_count, report.creative_notices_present
        );
        println!(
            "  Voice AI (DFN3)  : {}",
            if report.dfn3_voice_ai_installed {
                "Installed (48 kHz ONNX)"
            } else {
                "Fallback 48 kHz ERB DSP ready (run setup to fetch ONNX)"
            }
        );
        println!("  Speech Model     : {}", report.speech_model_status);
        println!("  Graphics Runtime : {}", report.graphics_runtime_status);
        println!(
            "  6-Layer Sandbox  : {} (custom code allowed: {})",
            report.sandbox_backend, report.sandbox_custom_code_allowed
        );
        for host in &report.mcp_hosts {
            println!(
                "  MCP Host [{:<14}] : {} ({})",
                host.display_name,
                if host.registered {
                    "Registered"
                } else {
                    "Not registered"
                },
                host.config_path
            );
        }
    }
    Ok(())
}

pub fn run_setup_cli(args: &[String]) -> io::Result<()> {
    let want_json = args.iter().any(|a| a == "--json");
    let non_interactive = args
        .iter()
        .any(|a| a == "--non-interactive" || a == "--headless" || a == "--yes" || a == "-y");
    let uninstall_runtime = args.iter().any(|a| a == "--uninstall-runtime");
    let purge_caches = args.iter().any(|a| a == "--purge-caches");
    let install_creative_pos = args.iter().position(|a| a == "--install-creative-pack");
    let os_paths = OsPaths::resolve()
        .ok_or_else(|| io::Error::other("Could not resolve OS user directories."))?;
    let host_os = HostOsKind::current();
    let binary_path = args
        .iter()
        .position(|a| a == "--binary-path")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty() && p.is_file())
        })
        .or_else(|| std::env::current_exe().ok())
        .ok_or_else(|| io::Error::other("Could not resolve `ugli-mcp` executable path."))?;

    let mut summary = SetupCliSummary {
        action: if uninstall_runtime {
            "uninstall_runtime".into()
        } else {
            "setup".into()
        },
        ..SetupCliSummary::default()
    };

    if uninstall_runtime {
        if let Some(pos) = args.iter().position(|a| a == "--unregister-clients") {
            let raw = args.get(pos + 1).map(String::as_str).unwrap_or("all");
            let targets = parse_client_targets_csv(raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            for t in targets {
                if unregister_lite_mcp_client_at(t, &os_paths.home_dir, host_os)
                    .map_err(|e| io::Error::other(e.to_string()))?
                {
                    summary.unregistered_clients.push(t.as_slug().into());
                }
            }
        }
        let report = uninstall_managed_runtime_packs(&os_paths, None, purge_caches)
            .map_err(io::Error::other)?;
        summary.uninstall_report = Some(report);
    } else {
        os_paths.ensure_user_dirs()?;
        summary.ensured_user_dirs = true;

        // Collect all `--approve-root <dir>` flags
        let mut idx = 0usize;
        while idx < args.len() {
            if args[idx] == "--approve-root"
                && let Some(dir_arg) = args.get(idx + 1)
            {
                let _ = persist_approved_root(&os_paths.config_dir, Path::new(dir_arg))
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
                summary
                    .approved_roots_added
                    .push(normalize_display_path(Path::new(dir_arg)));
                idx += 2;
                continue;
            }
            idx += 1;
        }

        // Core Creative Pack SQLite FTS5 bootstrap (`--install-creative-pack [<source_dir>]` copies
        // into `<app_data_dir>/packs/creative`; default `--setup` seeds & FTS5-verifies
        // `<app_data_dir>/catalog_cache/creative_catalog.db` without duplicating 50 MB of media).
        if let Some(pos) = install_creative_pos {
            let explicit_src = args
                .get(pos + 1)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from);
            let src_path = explicit_src.as_deref().or_else(|| {
                os_paths
                    .creative_resources_dir
                    .is_dir()
                    .then_some(os_paths.creative_resources_dir.as_path())
            });
            let dest_creative = os_paths.app_data_dir.join("packs").join("creative");
            let rep =
                bootstrap_core_creative_pack(src_path, &dest_creative).map_err(io::Error::other)?;
            summary.creative_bootstrap = Some(rep);
        } else if os_paths.creative_resources_dir.is_dir() {
            let cache_dir = os_paths.app_data_dir.join("catalog_cache");
            let rep = seed_creative_catalog_cache(&os_paths.creative_resources_dir, &cache_dir)
                .map_err(io::Error::other)?;
            summary.creative_bootstrap = Some(rep);
        }

        // Signed Graphics Runtime Pack install: explicit local archive (`--install-graphics-pack`),
        // or automatic resumable HTTPS download from GitHub Releases (`--graphics` or interactive/non-JSON setup).
        let skip_graphics_pack = args.iter().any(|a| a == "--skip-graphics-pack");
        let explicit_graphics_flag = args.iter().any(|a| a == "--graphics");
        let has_remote_override = std::env::var("UGLI_GRAPHICS_RUNTIME_URL")
            .or_else(|_| std::env::var("UGLI_GRAPHICS_PACK_BASE_URL"))
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        if let Some(pos) = args.iter().position(|a| a == "--install-graphics-pack") {
            let src = args.get(pos + 1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Pass directory or manifest path after `--install-graphics-pack`.",
                )
            })?;
            let receipt = install_graphics_runtime_from_local(Path::new(src), None, None)
                .map_err(io::Error::other)?;
            summary.graphics_runtime_receipt = Some(receipt);
        } else if !skip_graphics_pack
            && remote_pack_auto_download_enabled()
            && (explicit_graphics_flag || has_remote_override || (non_interactive && !want_json))
        {
            let already_ready = check_lite_runtime_health(Some(&os_paths), None, None)
                .ok()
                .is_some_and(|d| d.graphics_runtime_ready);
            if !already_ready {
                if !want_json {
                    eprintln!(
                        "Downloading signed Ugli Motion Graphics Runtime (HyperFrames + Chromium)..."
                    );
                }
                match install_graphics_runtime_from_remote(None, None, None) {
                    Ok(receipt) => {
                        summary.graphics_runtime_receipt = Some(receipt);
                    }
                    Err(err) if !explicit_graphics_flag && !has_remote_override => {
                        eprintln!(
                            "Warning: deferred Graphics Runtime download ({err}). It will auto-download when you first render a HyperFrames graphic."
                        );
                    }
                    Err(err) => return Err(io::Error::other(err)),
                }
            }
        }

        // Offline Speech Model (Whisper Large-v3-Turbo q5_0) headless setup parity (`--speech` / `--skip-speech-model`).
        let skip_speech_model = args.iter().any(|a| a == "--skip-speech-model");
        let explicit_speech_flag = args.iter().any(|a| a == "--speech");
        let speech_mirror = std::env::var("UGLI_SPEECH_MIRROR_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        if !skip_speech_model
            && remote_pack_auto_download_enabled()
            && (explicit_speech_flag || (non_interactive && !want_json))
        {
            let (speech_ready, _) =
                runnable_speech_model_status_at(&os_paths.speech_models_dir, true);
            if !speech_ready {
                if !want_json {
                    eprintln!(
                        "Downloading required Offline Speech Model (Whisper Large-v3-Turbo, ~547 MB)..."
                    );
                }
                let mut spec = GgmlArtifactSpec::whisper_turbo_q5_0();
                if let Some(ref m) = speech_mirror {
                    if !m.starts_with("https://") && !m.starts_with("file://") {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "`UGLI_SPEECH_MIRROR_URL` must use `https://` or `file://`.",
                        ));
                    }
                    spec = spec.with_base_url(m);
                }
                let cancel = AtomicBool::new(false);
                match install_or_verify_ggml_model(
                    &os_paths.speech_models_dir,
                    &spec,
                    true,
                    true,
                    &cancel,
                    |_, _| {},
                ) {
                    Ok(_) => {}
                    Err(err) if !explicit_speech_flag => {
                        eprintln!(
                            "Warning: deferred Offline Speech Model download ({err}). Open Ugli Setup to finish installing it."
                        );
                    }
                    Err(err) => return Err(io::Error::other(err.to_string())),
                }
            }
        }

        // Client registration (`--clients <csv|all|none>`, defaulting in `--non-interactive` to all 5 primary hosts, or `"none"` when `--json` status-only action ran without `--non-interactive`)
        let clients_arg = args
            .iter()
            .position(|a| a == "--clients")
            .and_then(|i| args.get(i + 1).map(String::as_str))
            .unwrap_or(if non_interactive {
                "claude_desktop,claude_code,codex,antigravity,cursor"
            } else {
                "none"
            });
        let targets = parse_client_targets_csv(clients_arg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let extra_env = build_optional_mcp_env();
        for target in targets {
            register_lite_mcp_client_at(
                target,
                &os_paths.home_dir,
                host_os,
                &binary_path,
                (!extra_env.is_empty()).then_some(&extra_env),
            )
            .map_err(|e| io::Error::other(format!("{}: {e}", target.display_name())))?;
            summary.registered_clients.push(target.as_slug().into());
        }
    }

    summary.doctor =
        check_lite_runtime_health(Some(&os_paths), None, None).map_err(io::Error::other)?;

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).map_err(io::Error::other)?
        );
    } else if uninstall_runtime {
        println!("Ugli managed runtime uninstalled cleanly.");
        if let Some(ref r) = summary.uninstall_report {
            println!("  Preserved projects : {}", r.preserved_projects_dir);
            println!("  Preserved exports  : {}", r.preserved_exports_dir);
        }
    } else {
        println!("Ugli v{} setup complete!", summary.doctor.version);
        println!("  Projects folder    : {}", summary.doctor.projects_dir);
        println!("  Exports folder     : {}", summary.doctor.exports_dir);
        if !summary.registered_clients.is_empty() {
            println!(
                "  Registered hosts   : {}",
                summary.registered_clients.join(", ")
            );
        }
        println!(
            "  Creative catalog   : {} offline assets ready",
            summary.doctor.creative_catalog_count
        );
        println!(
            "  Next step          : Open Claude Desktop, Antigravity, Codex, or Cursor and ask Ugli to edit a video!"
        );
    }
    Ok(())
}

fn build_optional_mcp_env() -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    for key in [
        "UGLI_RESOURCES_DIR",
        "UGLI_MEDIA_BIN_DIR",
        "UGLI_CREATIVE_DIR",
    ] {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            env_map.insert(key.to_string(), val);
        }
    }
    env_map
}
