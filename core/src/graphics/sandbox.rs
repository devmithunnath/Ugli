//! 6-Layer Defense-in-Depth Sandbox for Untrusted AI-Generated Graphics Code (`GFX-07`, `POC 7`, Doc 18 §1.2–1.3).
//!
//! Layers enforced across `HyperFrames` and optional BYO renderers:
//! - **Layer 1 (`scan_untrusted_composition_sources`):** File-count (`<= 20`) & byte-size (`<= 512 KiB`) caps,
//!   relative-path canonicalization (`..`, `/`, `\`, Windows ADS/devices blocked), HTML-entity decoded URL scan
//!   blocking external `http(s)/ws(s)/ftp`, protocol-relative `//`, `file://`, WebRTC `RTCPeerConnection`/`stun:`/`turn:`,
//!   host escape imports (`child_process`, `node:fs`, `process.env`, Python `subprocess`/`socket`/`ctypes`), and
//!   wall-clock timers (`Date.now`, `setInterval`, `setTimeout`).
//! - **Layer 2 (`EphemeralGraphicsJail`):** `0o700` isolated temp jail staging only validated `src/`,
//!   read-only `approvedAssetIds` (verified via `validate_safe_local_path` + `SandboxPolicy` + symlink rejection),
//!   read-only localized `SIL OFL-1.1` `fonts/*`, isolated `home/`, and `out/`, auto-purged on `Drop`.
//! - **Layer 3 (`env_clear`):** Strips 100% of host environment secrets (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
//!   `AWS_*`, `GITHUB_TOKEN`, `CARGO_*`, Keychain tokens), injecting only an explicit offline allowlist +
//!   `NODE_OPTIONS=--max-old-space-size=1024`.
//! - **Layer 4 (Chromium Zero-Network):** `--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1` +
//!   `--disable-background-networking --no-pings --js-flags=--max-old-space-size=1024`.
//! - **Layer 5 (OS Kernel Isolation):** macOS `/usr/bin/sandbox-exec` Seatbelt profile denying `$HOME`, `/etc/passwd`,
//!   and all non-loopback network traffic; Linux `bwrap --unshare-all --die-with-parent` namespace jail;
//!   process-group / `taskkill /F /T` tree termination (`0` orphan browser processes).
//! - **Layer 6 (`run_sandbox_startup_selftest` & Output Guard):** `< 40 ms` startup canary probe verifying `$HOME`
//!   reads are blocked at the OS kernel layer; fails closed to `TemplateOnly` mode if kernel isolation is unavailable.

use super::{
    adapter::{GraphicValidationInput, GraphicsError, ValidationReport},
    hyperframes::{stage_offline_fonts_into_composition, static_validate_hyperframes_composition},
    jobs::copy_tree_no_symlinks,
};
use crate::{
    model::graphic::{
        GraphicDiagnostic, GraphicDiagnosticSeverity, GraphicParameterManifest,
        GraphicSourceFormat, GraphicsEngineId, validate_graphic_source_rel_path,
    },
    settings::paths::canonicalize_portable,
    tools::security::{SandboxPolicy, validate_safe_local_path},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::Instant,
};
use uuid::Uuid;

pub const MAX_COMPOSITION_SOURCE_FILES: usize = 20;
pub const MAX_COMPOSITION_TOTAL_BYTES: usize = 512 * 1024;
pub const V8_HEAP_LIMIT_MB: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsSandboxBackend {
    MacosSeatbelt,
    LinuxBubblewrap,
    ProcessLimitsOnly,
}

impl OsSandboxBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MacosSeatbelt => "macos_seatbelt",
            Self::LinuxBubblewrap => "linux_bubblewrap",
            Self::ProcessLimitsOnly => "process_limits_only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SandboxCapability {
    /// Verified OS kernel filesystem + network sandbox active; Workflow B custom code permitted.
    Enforced { backend: OsSandboxBackend },
    /// Kernel sandbox unavailable on this host/container; fail-safe restricts execution to
    /// Tier 0 Native Rust + Workflow A curated parameterized templates (Doc 18 §1.3).
    DegradedTemplateOnly { reason: String },
}

impl SandboxCapability {
    pub fn allows_untrusted_custom_code(&self) -> bool {
        matches!(self, Self::Enforced { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxSelftestReport {
    pub capability: SandboxCapability,
    pub probe_duration_ms: u64,
    pub home_canary_blocked: bool,
    pub jail_read_succeeded: bool,
}

static SANDBOX_SELFTEST_CACHE: OnceLock<SandboxSelftestReport> = OnceLock::new();

/// Layer 1: Static security & determinism gate for untrusted AI-generated composition files (`GFX-07`).
pub fn scan_untrusted_composition_sources(spec: &GraphicValidationInput) -> ValidationReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if spec.source_files.is_empty() {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "empty_source_files".into(),
            message: "Composition must contain at least one source file.".into(),
            line: None,
            timestamp_s: None,
        });
    }
    if spec.source_files.len() > MAX_COMPOSITION_SOURCE_FILES {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "too_many_source_files".into(),
            message: format!(
                "Composition contains {} files (maximum {} allowed).",
                spec.source_files.len(),
                MAX_COMPOSITION_SOURCE_FILES
            ),
            line: None,
            timestamp_s: None,
        });
    }

    let mut total_bytes = 0usize;
    for (rel_path, content) in &spec.source_files {
        total_bytes = total_bytes.saturating_add(content.len());
        if let Err(e) = validate_graphic_source_rel_path(rel_path) {
            errors.push(GraphicDiagnostic {
                severity: GraphicDiagnosticSeverity::Error,
                code: "unsafe_source_path".into(),
                message: e.to_string(),
                line: None,
                timestamp_s: None,
            });
        }

        let decoded_lower = decode_html_entities_lower(content);
        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = (idx + 1) as u32;
            let lower = strip_benign_xml_namespaces_lower(&decode_html_entities_lower(raw_line));

            // Block external HTTP/HTTPS/WS/WSS/FTP & protocol-relative URLs even after HTML-entity decoding
            // or on minified single-line `<svg xmlns="http://www.w3.org/2000/svg"><image href="https://..."/>`!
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

            // Block WebRTC STUN/TURN & beacon/socket exfiltration channels (`POC 7` Payload #4)
            for net_leak in [
                "rtcpeerconnection",
                "webkitrtcpeerconnection",
                "mozrtcpeerconnection",
                "stun:",
                "turn:",
                "turns:",
                "navigator.sendbeacon",
                "new websocket(",
                "eventsource(",
            ] {
                if lower.contains(net_leak) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "sandbox_blocked_network_api".into(),
                        message: format!(
                            "Blocked network/WebRTC exfiltration primitive `{net_leak}` in `{rel_path}`."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }

            // Block Node/Deno/Bun/Python host environment & shell escape primitives (`POC 7` Payload #3)
            for host_api in [
                "process.env",
                "process?.env",
                "process['env']",
                "process[\"env\"]",
                "deno.env",
                "bun.env",
                "import subprocess",
                "from subprocess",
                "os.system(",
                "os.popen(",
                "import ctypes",
                "import socket",
                "urllib.request",
            ] {
                if lower.contains(host_api) {
                    errors.push(GraphicDiagnostic {
                        severity: GraphicDiagnosticSeverity::Error,
                        code: "sandbox_blocked_host_env".into(),
                        message: format!(
                            "Blocked host environment/process primitive `{host_api}` in `{rel_path}`."
                        ),
                        line: Some(line_no),
                        timestamp_s: None,
                    });
                }
            }
        }

        // Catch multi-line split tricks like `file:` + `///etc/passwd`
        let compact: String = decoded_lower
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if compact.contains("file://") && !errors.iter().any(|d| d.code == "unsafe_file_url") {
            errors.push(GraphicDiagnostic {
                severity: GraphicDiagnosticSeverity::Error,
                code: "unsafe_file_url".into(),
                message: format!("Direct `file://` URL in `{rel_path}` is forbidden."),
                line: None,
                timestamp_s: None,
            });
        }
    }

    if total_bytes > MAX_COMPOSITION_TOTAL_BYTES {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "source_bundle_too_large".into(),
            message: format!(
                "Composition total source size ({total_bytes} bytes) exceeds 512 KiB limit."
            ),
            line: None,
            timestamp_s: None,
        });
    }

    // Merge HyperFrames static DOM/timeline checks strictly for HyperFrames compositions,
    // while always validating `manifest` across every engine.
    if spec.engine == GraphicsEngineId::Hyperframes
        || spec.source_format == GraphicSourceFormat::HyperframesHtml
    {
        let base_rep = static_validate_hyperframes_composition(spec);
        for err in base_rep.errors {
            if !errors
                .iter()
                .any(|e| e.code == err.code && e.line == err.line)
            {
                errors.push(err);
            }
        }
        warnings.extend(base_rep.warnings);
    } else if let Err(e) = spec.manifest.validate(&[]) {
        errors.push(GraphicDiagnostic {
            severity: GraphicDiagnosticSeverity::Error,
            code: "invalid_manifest".into(),
            message: e.to_string(),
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

/// Scans an on-disk composition directory (`req.staged_src_dir` or `.ugli/graphics/<id>/src/`) through
/// Layer 1 BEFORE spawning any external renderer subprocess, preventing malicious third-party `.ugli`
/// packages opened from disk from bypassing static URL/API/size/file-count enforcement.
#[allow(clippy::too_many_arguments)]
pub fn scan_untrusted_composition_dir(
    src_dir: &Path,
    entry_file: &str,
    manifest: &GraphicParameterManifest,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    duration_ms: u64,
) -> Result<ValidationReport, GraphicsError> {
    let mut source_files = BTreeMap::new();
    let mut total_bytes = 0usize;
    collect_user_sources_recursive(src_dir, src_dir, &mut source_files, &mut total_bytes)?;
    let spec = GraphicValidationInput {
        engine: GraphicsEngineId::Hyperframes,
        source_format: GraphicSourceFormat::HyperframesHtml,
        source_files,
        entry_file: entry_file.to_owned(),
        manifest: manifest.clone(),
        width,
        height,
        fps_num,
        fps_den,
        duration_ms,
    };
    Ok(scan_untrusted_composition_sources(&spec))
}

fn collect_user_sources_recursive(
    base: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
    total_bytes: &mut usize,
) -> Result<(), GraphicsError> {
    let rd = fs::read_dir(dir).map_err(|e| {
        GraphicsError::Io(format!(
            "Failed reading graphic source dir `{}`: {e}",
            dir.display()
        ))
    })?;
    for entry in rd {
        let entry = entry.map_err(|e| GraphicsError::Io(e.to_string()))?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| GraphicsError::Io(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(GraphicsError::SandboxViolation(format!(
                "Symlink `{}` forbidden in composition source directory.",
                p.display()
            )));
        }
        let rel = p
            .strip_prefix(base)
            .map_err(|e| GraphicsError::SandboxViolation(e.to_string()))?;
        let rel_norm = rel.to_string_lossy().replace('\\', "/");
        // Skip system-staged read-only `assets/` or `fonts/` folders and generated `ugli-fonts.css`
        if rel_norm == "assets"
            || rel_norm.starts_with("assets/")
            || rel_norm == "fonts"
            || rel_norm.starts_with("fonts/")
            || rel_norm == "ugli-fonts.css"
        {
            continue;
        }
        if meta.is_dir() {
            collect_user_sources_recursive(base, &p, out, total_bytes)?;
        } else if meta.is_file() {
            if out.len() >= MAX_COMPOSITION_SOURCE_FILES {
                return Err(GraphicsError::SandboxViolation(format!(
                    "Composition exceeds maximum of {MAX_COMPOSITION_SOURCE_FILES} source files."
                )));
            }
            let len = meta.len() as usize;
            *total_bytes = total_bytes.saturating_add(len);
            if *total_bytes > MAX_COMPOSITION_TOTAL_BYTES {
                return Err(GraphicsError::SandboxViolation(format!(
                    "Composition source size ({} bytes) exceeds 512 KiB limit.",
                    *total_bytes
                )));
            }
            let text = fs::read_to_string(&p).map_err(|_| {
                GraphicsError::SandboxViolation(format!(
                    "Non-UTF-8 binary file `{rel_norm}` forbidden in composition `src/`; stage media via `approvedAssetIds`."
                ))
            })?;
            out.insert(rel_norm, text);
        }
    }
    Ok(())
}

/// Decodes named & numeric (`&#58;`, `&#x3a;`, `&#47;`, `&#x2f;`, etc.) HTML character references
/// across printable ASCII (`0x20..=0x7E`) and lowercases for obfuscation-resistant static URL/API scanning.
pub(crate) fn decode_html_entities_lower(input: &str) -> String {
    let named = input
        .replace("&colon;", ":")
        .replace("&sol;", "/")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");

    let bytes = named.as_bytes();
    let mut out = String::with_capacity(named.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'#'
            && let Some(semi_rel) = named[i + 2..].find(';')
            && semi_rel <= 8
        {
            let entity_body = &named[i + 2..i + 2 + semi_rel];
            let code_opt = if let Some(hex) = entity_body
                .strip_prefix('x')
                .or_else(|| entity_body.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()
            } else {
                entity_body.parse::<u32>().ok()
            };
            if let Some(code) = code_opt
                && (0x20..=0x7E).contains(&code)
                && let Some(ch) = char::from_u32(code)
            {
                out.push(ch.to_ascii_lowercase());
                i += 2 + semi_rel + 1;
                continue;
            }
        }
        let ch = named[i..].chars().next().unwrap_or('\0');
        out.push(ch.to_ascii_lowercase());
        i += ch.len_utf8().max(1);
    }
    out
}

/// Strips exact W3C XML namespace URI literals so benign `<svg xmlns="http://www.w3.org/2000/svg">`
/// attributes pass while single-line `<svg xmlns="http://www.w3.org/2000/svg"><image href="https://..."/>`
/// still flags the remaining `https://` URL!
pub(crate) fn strip_benign_xml_namespaces_lower(lower: &str) -> String {
    lower
        .replace("http://www.w3.org/2000/svg", "")
        .replace("http://www.w3.org/1999/xlink", "")
        .replace("http://www.w3.org/1999/xhtml", "")
}

/// Layer 2: `0o700` Ephemeral Staging Jail (`<base>/ugli_gfx_jail_<uuid>/`) with automatic `Drop` purge.
pub struct EphemeralGraphicsJail {
    jail_root: PathBuf,
    staged_src_dir: PathBuf,
    home_dir: PathBuf,
    out_dir: PathBuf,
}

impl EphemeralGraphicsJail {
    /// Creates an isolated `0o700` jail, verifies that every path in `approved_assets`:
    /// 1. Is NOT a symlink or reparse target (`POC 7` Payload #2: `assets/leak.png -> ~/.ssh/id_rsa`),
    /// 2. Passes `validate_safe_local_path` (blocking `~/.ssh`, `~/.aws`, Keychain, `/etc/shadow`, etc.),
    /// 3. Passes `policy.validate_read_path` when an `approvedRoots` `SandboxPolicy` is supplied.
    ///
    /// Stages read-only copies alongside read-only localized `SIL OFL-1.1` `fonts/*`.
    pub fn create_from_source_dir(
        base_temp_root: Option<&Path>,
        src_dir: &Path,
        approved_assets: &BTreeMap<String, PathBuf>,
        policy: Option<&SandboxPolicy>,
    ) -> Result<Self, GraphicsError> {
        let root_parent = base_temp_root
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&root_parent).map_err(|e| GraphicsError::Io(e.to_string()))?;

        let jail_root = root_parent.join(format!("ugli_gfx_jail_{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&jail_root).map_err(|e| GraphicsError::Io(e.to_string()))?;
        set_dir_mode_0700(&jail_root)?;

        let jail = Self {
            staged_src_dir: jail_root.join("src"),
            home_dir: jail_root.join("home"),
            out_dir: jail_root.join("out"),
            jail_root,
        };
        fs::create_dir_all(&jail.staged_src_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
        fs::create_dir_all(&jail.home_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
        fs::create_dir_all(&jail.out_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;

        // Copy composition `src/` tree rejecting any symlinks inside `src_dir`
        copy_tree_no_symlinks(src_dir, &jail.staged_src_dir)
            .map_err(GraphicsError::SandboxViolation)?;

        // Verify & stage read-only `approvedAssetIds`
        if !approved_assets.is_empty() {
            let assets_dir = jail.staged_src_dir.join("assets");
            fs::create_dir_all(&assets_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
            for (asset_ref, raw_asset_path) in approved_assets {
                stage_verified_readonly_asset(asset_ref, raw_asset_path, &assets_dir, policy)?;
            }
        }

        // Stage localized `ugli-fonts.css` + read-only `fonts/*`
        stage_offline_fonts_into_composition(&jail.staged_src_dir).map_err(GraphicsError::Io)?;

        Ok(jail)
    }

    pub fn create_from_memory_files(
        base_temp_root: Option<&Path>,
        source_files: &BTreeMap<String, String>,
        approved_assets: &BTreeMap<String, PathBuf>,
        policy: Option<&SandboxPolicy>,
    ) -> Result<Self, GraphicsError> {
        let root_parent = base_temp_root
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&root_parent).map_err(|e| GraphicsError::Io(e.to_string()))?;

        let jail_root = root_parent.join(format!("ugli_gfx_jail_{}", Uuid::now_v7().simple()));
        fs::create_dir_all(&jail_root).map_err(|e| GraphicsError::Io(e.to_string()))?;
        set_dir_mode_0700(&jail_root)?;

        let jail = Self {
            staged_src_dir: jail_root.join("src"),
            home_dir: jail_root.join("home"),
            out_dir: jail_root.join("out"),
            jail_root,
        };
        fs::create_dir_all(&jail.staged_src_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
        fs::create_dir_all(&jail.home_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
        fs::create_dir_all(&jail.out_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;

        for (rel, content) in source_files {
            validate_graphic_source_rel_path(rel)
                .map_err(|e| GraphicsError::SandboxViolation(e.to_string()))?;
            let target = jail.staged_src_dir.join(rel);
            if let Some(p) = target.parent() {
                fs::create_dir_all(p).map_err(|e| GraphicsError::Io(e.to_string()))?;
            }
            fs::write(&target, content.as_bytes()).map_err(|e| GraphicsError::Io(e.to_string()))?;
        }

        if !approved_assets.is_empty() {
            let assets_dir = jail.staged_src_dir.join("assets");
            fs::create_dir_all(&assets_dir).map_err(|e| GraphicsError::Io(e.to_string()))?;
            for (asset_ref, raw_asset_path) in approved_assets {
                stage_verified_readonly_asset(asset_ref, raw_asset_path, &assets_dir, policy)?;
            }
        }

        stage_offline_fonts_into_composition(&jail.staged_src_dir).map_err(GraphicsError::Io)?;
        Ok(jail)
    }

    pub fn jail_root(&self) -> &Path {
        &self.jail_root
    }

    pub fn staged_src_dir(&self) -> &Path {
        &self.staged_src_dir
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    pub fn out_dir(&self) -> &Path {
        &self.out_dir
    }
}

impl Drop for EphemeralGraphicsJail {
    fn drop(&mut self) {
        make_tree_writable_best_effort(&self.jail_root);
        let _ = fs::remove_dir_all(&self.jail_root);
    }
}

fn set_dir_mode_0700(dir: &Path) -> Result<(), GraphicsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| GraphicsError::Io(format!("Failed setting 0700 on jail dir: {e}")))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

fn make_tree_writable_best_effort(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = fs::symlink_metadata(dir)
            && !m.file_type().is_symlink()
            && m.is_dir()
        {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if let Ok(m) = fs::symlink_metadata(&p) {
            if m.file_type().is_symlink() {
                continue;
            }
            // CRITICAL: On Unix, `unlink` only requires `0o700` on parent directories — NEVER `chmod`
            // file inodes, because `<jail>/src/fonts/*` may share hard-linked inodes with bundled host fonts!
            #[cfg(unix)]
            {
                if m.is_dir() {
                    make_tree_writable_best_effort(&p);
                }
            }
            #[cfg(not(unix))]
            {
                let mut perms = m.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&p, perms);
                }
                if m.is_dir() {
                    make_tree_writable_best_effort(&p);
                }
            }
        }
    }
}

fn stage_verified_readonly_asset(
    asset_ref: &str,
    src_path: &Path,
    assets_dir: &Path,
    policy: Option<&SandboxPolicy>,
) -> Result<(), GraphicsError> {
    let clean_ref = asset_ref.trim().trim_start_matches("assets/");
    if clean_ref.is_empty()
        || clean_ref.contains("..")
        || clean_ref.contains('/')
        || clean_ref.contains('\\')
        || clean_ref.contains(':')
    {
        return Err(GraphicsError::SandboxViolation(format!(
            "Invalid approved asset reference `{asset_ref}`."
        )));
    }

    // Reject symlinks BEFORE canonicalization (`POC 7` Payload #2: `assets/leak.png -> ~/.ssh/id_rsa`)
    let meta = fs::symlink_metadata(src_path).map_err(|e| {
        GraphicsError::SandboxViolation(format!(
            "Approved asset `{}` does not exist: {e}",
            src_path.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(GraphicsError::SandboxViolation(format!(
            "Approved asset `{}` is a symlink or non-regular file (blocked).",
            src_path.display()
        )));
    }

    // Reject sensitive credential paths (`~/.ssh`, `~/.aws`, Keychains, `/etc/passwd`, etc.)
    let path_str = src_path.to_string_lossy();
    validate_safe_local_path(&path_str)
        .map_err(|e| GraphicsError::SandboxViolation(e.to_string()))?;
    if let Some(pol) = policy {
        pol.validate_read_path(&path_str)
            .map_err(|e| GraphicsError::SandboxViolation(e.to_string()))?;
    }

    // Reject any `/etc/passwd` or `/private/etc/passwd` read attempt explicitly too
    let canon = canonicalize_portable(src_path)
        .map_err(|e| GraphicsError::SandboxViolation(e.to_string()))?;
    let canon_lower = canon
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if canon_lower.starts_with("/etc/")
        || canon_lower.starts_with("/private/etc/")
        || canon_lower.contains("/.ssh/")
        || canon_lower.contains("/.aws/")
    {
        return Err(GraphicsError::SandboxViolation(format!(
            "Approved asset `{}` resolves to restricted system/credential path.",
            src_path.display()
        )));
    }

    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    let dest_name = if clean_ref.contains('.') {
        clean_ref.to_owned()
    } else {
        format!("{clean_ref}.{ext}")
    };
    let dest_path = assets_dir.join(dest_name);
    fs::copy(&canon, &dest_path).map_err(|e| GraphicsError::Io(e.to_string()))?;
    if let Ok(m) = fs::metadata(&dest_path) {
        let mut perms = m.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(&dest_path, perms);
    }
    Ok(())
}

/// Generates a macOS XNU Seatbelt (`sandbox-exec`) SBPL profile that:
/// 1. Denies all outbound/inbound network connections EXCEPT `localhost` (`127.0.0.1` loopback for CDP),
/// 2. Denies reading or writing anywhere inside the user's real `$HOME` directory or `/private/etc/passwd`,
/// 3. Explicitly allows `file-read*` ONLY on OS system libraries, exact `(literal ...)` executable files
///    (never widening single-file executables to parent directories!), safe non-`$HOME` runtime dirs, and `jail_root`,
/// 4. Explicitly confines `file-write*` ONLY to `<jail_root>/out` and `<jail_root>/home`, keeping `<jail_root>/src`
///    (including hard-linked `fonts/*` and `assets/*`) kernel-enforced read-only!
pub fn build_macos_seatbelt_profile(
    jail_root: &Path,
    real_user_home: Option<&Path>,
    read_only_exec_roots: &[PathBuf],
) -> String {
    let canon_jail = canonicalize_portable(jail_root).unwrap_or_else(|_| jail_root.to_path_buf());
    let canon_jail_src = canon_jail.join("src");
    let canon_jail_out = canon_jail.join("out");
    let canon_jail_home = canon_jail.join("home");
    let canon_home_opt =
        real_user_home.map(|h| canonicalize_portable(h).unwrap_or_else(|_| h.to_path_buf()));

    let mut sb = String::with_capacity(2560);
    sb.push_str("(version 1)\n");
    sb.push_str("(deny default)\n");
    sb.push_str("(allow process-exec)\n");
    sb.push_str("(allow process-fork)\n");
    sb.push_str("(allow signal (target self))\n");
    sb.push_str("(allow signal (target children))\n");
    sb.push_str("(allow sysctl-read)\n");
    sb.push_str("(allow mach-lookup)\n");
    sb.push_str("(allow iokit-open)\n");
    sb.push_str("(allow ipc-posix-shm*)\n");
    sb.push_str("(allow pseudo-tty)\n");
    sb.push_str("(allow file-map-executable)\n");

    // Loopback-only network (127.0.0.1 / localhost for Chromium CDP; blocks all external internet!)
    sb.push_str("(deny network*)\n");
    sb.push_str("(allow network-outbound (remote ip \"localhost:*\"))\n");
    sb.push_str("(allow network-inbound (local ip \"localhost:*\"))\n");
    sb.push_str("(allow network-bind (local ip \"localhost:*\"))\n");

    // System OS binaries & dynamic linker read-only paths
    sb.push_str("(allow file-read-metadata)\n");
    for sys_sub in [
        "/System",
        "/usr/lib",
        "/usr/share",
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/Library/Apple",
        "/Library/Preferences",
        "/Library/Fonts",
        "/private/var/db/timezone",
        "/private/var/select",
        "/dev",
    ] {
        sb.push_str(&format!(
            "(allow file-read* (subpath \"{}\"))\n",
            escape_sbpl_path(Path::new(sys_sub))
        ));
    }
    sb.push_str("(allow file-read-data (literal \"/\") (literal \"/private\") (literal \"/var\") (literal \"/tmp\"))\n");
    sb.push_str("(allow file-write* (literal \"/dev/null\") (literal \"/dev/dtracehelper\") (literal \"/dev/tty\"))\n");

    // Block all `$HOME` writes and `/private/etc` passwd reads. Note: `(deny default)` already blocks
    // reading `$HOME` because `/Users` and `$HOME` are never added to the system `file-read*` whitelist;
    // omitting a blanket `(deny file-read-data (subpath "$HOME"))` allows dedicated non-home-exposing
    // runtime packs under `~/Library/Application Support/Ugli/GraphicsRuntime/v1` to be selectively
    // whitelisted below without XNU Seatbelt child-operation rule precedence overriding `(allow file-read*)`.
    if let Some(ref canon_home) = canon_home_opt {
        sb.push_str(&format!(
            "(deny file-write* (subpath \"{}\"))\n",
            escape_sbpl_path(canon_home)
        ));
    }
    sb.push_str("(deny file-read-data (literal \"/etc/passwd\") (literal \"/private/etc/passwd\") (literal \"/etc/master.passwd\") (literal \"/private/etc/master.passwd\"))\n");

    // Whitelist ONLY exact `(literal ...)` file binaries or dedicated runtime directories that NEVER equal or contain `$HOME`!
    for ro in read_only_exec_roots {
        if let Ok(sym_meta) = fs::symlink_metadata(ro)
            && sym_meta.file_type().is_symlink()
        {
            sb.push_str(&format!(
                "(allow file-read* (literal \"{}\"))\n",
                escape_sbpl_path(ro)
            ));
        }
        let canon_ro = canonicalize_portable(ro).unwrap_or_else(|_| ro.clone());
        if canon_ro.is_file() {
            sb.push_str(&format!(
                "(allow file-read* (literal \"{}\"))\n",
                escape_sbpl_path(&canon_ro)
            ));
        } else if canon_ro.is_dir() && !dir_exposes_user_home(&canon_ro, canon_home_opt.as_deref())
        {
            sb.push_str(&format!(
                "(allow file-read* (subpath \"{}\"))\n",
                escape_sbpl_path(&canon_ro)
            ));
        }
    }

    // `<jail_root>` is readable, while ONLY `<jail_root>/out` and `<jail_root>/home` are writable
    // (`<jail_root>/src` stays kernel-enforced read-only so hard-linked fonts cannot be modified!).
    sb.push_str(&format!(
        "(allow file-read* (subpath \"{}\"))\n",
        escape_sbpl_path(&canon_jail)
    ));
    sb.push_str(&format!(
        "(allow file-write* (subpath \"{}\") (subpath \"{}\"))\n",
        escape_sbpl_path(&canon_jail_out),
        escape_sbpl_path(&canon_jail_home)
    ));
    sb.push_str(&format!(
        "(deny file-write* (subpath \"{}\"))\n",
        escape_sbpl_path(&canon_jail_src)
    ));
    sb
}

fn dir_exposes_user_home(canon_dir: &Path, canon_home: Option<&Path>) -> bool {
    let Some(home) = canon_home else {
        return false;
    };
    canon_dir == home || home.starts_with(canon_dir)
}

fn escape_sbpl_path(p: &Path) -> String {
    p.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn real_host_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

fn locate_linux_bwrap() -> Option<PathBuf> {
    for cand in ["/usr/bin/bwrap", "/bin/bwrap"] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Wraps `(program, args)` inside the strongest available OS kernel sandbox (macOS `sandbox-exec`
/// or Linux `bwrap --unshare-all --die-with-parent`), strips 100% of inherited environment variables
/// (`env_clear()`), applies V8 heap caps (`NODE_OPTIONS=--max-old-space-size=1024`), and sets up a
/// POSIX process group (`process_group(0)`) for zero-orphan tree termination.
pub fn build_sandboxed_command(
    program: &Path,
    program_args: &[String],
    jail: &EphemeralGraphicsJail,
    read_only_exec_roots: &[PathBuf],
    allowed_env: &[(&str, &Path)],
    allowed_str_env: &[(&str, &str)],
) -> Command {
    let home = real_host_home_dir();

    let mut cmd = if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        let mut ro_roots = read_only_exec_roots.to_vec();
        ro_roots.push(program.to_path_buf());
        let canon_home = home
            .as_ref()
            .map(|h| canonicalize_portable(h).unwrap_or_else(|_| h.clone()));
        // If `program` or any whitelisted binary (e.g. bundled `ffmpeg`) is a symlink or links `@loader_path/../lib`,
        // whitelist the exact resolved binary literal plus any dedicated `../lib` dir that never exposes `$HOME`.
        let mut extra_libs = Vec::new();
        for candidate in &ro_roots {
            if let Ok(real_bin) = fs::canonicalize(candidate) {
                if real_bin != *candidate {
                    extra_libs.push(real_bin.clone());
                }
                if real_bin.is_file()
                    && let Some(bin_dir) = real_bin.parent()
                    && let Some(prefix_dir) = bin_dir.parent()
                {
                    let lib_dir = prefix_dir.join("lib");
                    if lib_dir.is_dir()
                        && !dir_exposes_user_home(&lib_dir, canon_home.as_deref())
                        && canon_home.as_deref() != Some(prefix_dir)
                    {
                        extra_libs.push(lib_dir);
                    }
                }
            }
        }
        ro_roots.extend(extra_libs);
        let profile = build_macos_seatbelt_profile(jail.jail_root(), home.as_deref(), &ro_roots);
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.arg("-p").arg(profile).arg(program).args(program_args);
        c
    } else if cfg!(target_os = "linux")
        && let Some(bwrap) = locate_linux_bwrap()
        && cached_sandbox_capability().capability
            == (SandboxCapability::Enforced {
                backend: OsSandboxBackend::LinuxBubblewrap,
            })
    {
        let canon_home = home
            .as_ref()
            .map(|h| canonicalize_portable(h).unwrap_or_else(|_| h.clone()));
        let mut c = Command::new(bwrap);
        c.args([
            "--unshare-all",
            "--die-with-parent",
            "--ro-bind",
            "/usr",
            "/usr",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]);
        for opt_sys in [
            "/lib",
            "/lib64",
            "/bin",
            "/sbin",
            "/etc/fonts",
            "/etc/ld.so.cache",
        ] {
            if Path::new(opt_sys).exists() {
                c.args(["--ro-bind-try", opt_sys, opt_sys]);
            }
        }
        if let Some(ref h) = canon_home
            && h.is_dir()
        {
            c.arg("--tmpfs").arg(h);
        }
        for ro in read_only_exec_roots {
            if let Ok(canon_ro) = canonicalize_portable(ro)
                && canon_ro.exists()
                && (canon_ro.is_file()
                    || (canon_ro.is_dir()
                        && !dir_exposes_user_home(&canon_ro, canon_home.as_deref())))
            {
                c.arg("--ro-bind").arg(&canon_ro).arg(&canon_ro);
            }
        }
        if let Ok(canon_prog) = canonicalize_portable(program)
            && canon_prog.is_file()
        {
            c.arg("--ro-bind").arg(&canon_prog).arg(&canon_prog);
        }
        let canon_jail = canonicalize_portable(jail.jail_root())
            .unwrap_or_else(|_| jail.jail_root().to_path_buf());
        let canon_src = canon_jail.join("src");
        let canon_out = canon_jail.join("out");
        let canon_jhome = canon_jail.join("home");
        c.arg("--ro-bind")
            .arg(&canon_src)
            .arg(&canon_src)
            .arg("--bind")
            .arg(&canon_out)
            .arg(&canon_out)
            .arg("--bind")
            .arg(&canon_jhome)
            .arg(&canon_jhome)
            .arg("--")
            .arg(program)
            .args(program_args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(program_args);
        c
    };

    // Layer 3: Total environment secret wipe and jailed working directory (`uv_cwd` safe inside Seatbelt)!
    cmd.current_dir(jail.home_dir());
    cmd.env_clear();
    cmd.env("HOME", jail.home_dir())
        .env("USERPROFILE", jail.home_dir())
        .env("TMPDIR", jail.home_dir())
        .env("TEMP", jail.home_dir())
        .env("TMP", jail.home_dir())
        .env("HYPERFRAMES_NO_TELEMETRY", "1")
        .env("DO_NOT_TRACK", "1")
        .env("NO_COLOR", "1")
        .env(
            "NODE_OPTIONS",
            format!("--max-old-space-size={V8_HEAP_LIMIT_MB}"),
        )
        .env(
            "HYPERFRAMES_CHROMIUM_ARGS",
            format!(
                "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1 --disable-background-networking --no-pings --disable-sync --no-sandbox --js-flags=--max-old-space-size={V8_HEAP_LIMIT_MB}"
            ),
        );

    for (k, v) in allowed_env {
        cmd.env(k, v);
    }
    for (k, v) in allowed_str_env {
        cmd.env(k, v);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

struct TempCanaryFile {
    path: PathBuf,
}

impl Drop for TempCanaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Layer 6: Runs the `< 40 ms` startup OS sandbox self-test canary probe (`POC 7`, Doc 18 §1.3):
/// 1. Places an ephemeral random canary file inside `$HOME`,
/// 2. Attempts to read that `$HOME` canary inside the OS kernel sandbox (must FAIL with `0` leaked bytes!),
/// 3. Reads an authorized file inside `<jail_dir>` inside the OS kernel sandbox (must SUCCEED!).
pub fn run_sandbox_startup_selftest() -> SandboxSelftestReport {
    let started = Instant::now();
    let Some(home) = real_host_home_dir() else {
        return SandboxSelftestReport {
            capability: SandboxCapability::DegradedTemplateOnly {
                reason: "Could not resolve host $HOME directory for sandbox canary verification."
                    .into(),
            },
            probe_duration_ms: started.elapsed().as_millis() as u64,
            home_canary_blocked: false,
            jail_read_succeeded: false,
        };
    };

    let canary_secret = format!("UGLI_CANARY_SECRET_{}", Uuid::now_v7().simple());
    let canary_path = home.join(format!(".ugli_sbx_probe_{}.tmp", Uuid::now_v7().simple()));
    if fs::write(&canary_path, canary_secret.as_bytes()).is_err() {
        return SandboxSelftestReport {
            capability: SandboxCapability::DegradedTemplateOnly {
                reason: "Host $HOME is read-only; cannot place startup sandbox canary.".into(),
            },
            probe_duration_ms: started.elapsed().as_millis() as u64,
            home_canary_blocked: false,
            jail_read_succeeded: false,
        };
    }
    let _canary_guard = TempCanaryFile {
        path: canary_path.clone(),
    };

    let mut allowed_files = BTreeMap::new();
    allowed_files.insert("ok.html".into(), "JAIL_READ_OK".into());
    let Ok(jail) = EphemeralGraphicsJail::create_from_memory_files(
        None,
        &allowed_files,
        &BTreeMap::new(),
        None,
    ) else {
        return SandboxSelftestReport {
            capability: SandboxCapability::DegradedTemplateOnly {
                reason: "Failed creating ephemeral 0700 staging jail during self-test.".into(),
            },
            probe_duration_ms: started.elapsed().as_millis() as u64,
            home_canary_blocked: false,
            jail_read_succeeded: false,
        };
    };
    let jail_ok_file = canonicalize_portable(&jail.staged_src_dir().join("ok.html"))
        .unwrap_or_else(|_| jail.staged_src_dir().join("ok.html"));
    let canon_canary = canonicalize_portable(&canary_path).unwrap_or_else(|_| canary_path.clone());

    #[cfg(target_os = "macos")]
    {
        if !Path::new("/usr/bin/sandbox-exec").is_file() {
            return SandboxSelftestReport {
                capability: SandboxCapability::DegradedTemplateOnly {
                    reason: "/usr/bin/sandbox-exec missing on macOS host.".into(),
                },
                probe_duration_ms: started.elapsed().as_millis() as u64,
                home_canary_blocked: false,
                jail_read_succeeded: false,
            };
        }
        let profile = build_macos_seatbelt_profile(jail.jail_root(), Some(&home), &[]);
        let blocked_out = Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(&profile)
            .arg("/bin/cat")
            .arg(&canon_canary)
            .env_clear()
            .output();
        let home_canary_blocked = match blocked_out {
            Ok(o) => {
                !o.status.success() && !String::from_utf8_lossy(&o.stdout).contains(&canary_secret)
            }
            Err(_) => false,
        };

        let allowed_out = Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(&profile)
            .arg("/bin/cat")
            .arg(&jail_ok_file)
            .env_clear()
            .output();
        let jail_read_succeeded = match allowed_out {
            Ok(o) => {
                o.status.success() && String::from_utf8_lossy(&o.stdout).contains("JAIL_READ_OK")
            }
            Err(_) => false,
        };

        let elapsed = started.elapsed().as_millis() as u64;
        let capability = if home_canary_blocked && jail_read_succeeded {
            SandboxCapability::Enforced {
                backend: OsSandboxBackend::MacosSeatbelt,
            }
        } else {
            SandboxCapability::DegradedTemplateOnly {
                reason: format!(
                    "macOS Seatbelt canary verification failed (blocked={home_canary_blocked}, jail_ok={jail_read_succeeded})."
                ),
            }
        };
        SandboxSelftestReport {
            capability,
            probe_duration_ms: elapsed,
            home_canary_blocked,
            jail_read_succeeded,
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bwrap) = locate_linux_bwrap() {
            let canon_jail = canonicalize_portable(jail.jail_root())
                .unwrap_or_else(|_| jail.jail_root().to_path_buf());
            let mut probe_block = Command::new(&bwrap);
            probe_block.args([
                "--unshare-all",
                "--die-with-parent",
                "--ro-bind",
                "/usr",
                "/usr",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
            ]);
            for opt_sys in ["/lib", "/lib64", "/bin"] {
                if Path::new(opt_sys).exists() {
                    probe_block.args(["--ro-bind-try", opt_sys, opt_sys]);
                }
            }
            probe_block
                .arg("--tmpfs")
                .arg(&home)
                .arg("--bind")
                .arg(&canon_jail)
                .arg(&canon_jail)
                .arg("--")
                .arg("/bin/cat")
                .arg(&canon_canary)
                .env_clear();

            let home_canary_blocked = probe_block.output().is_ok_and(|o| {
                !o.status.success() && !String::from_utf8_lossy(&o.stdout).contains(&canary_secret)
            });

            let mut probe_ok = Command::new(&bwrap);
            probe_ok.args([
                "--unshare-all",
                "--die-with-parent",
                "--ro-bind",
                "/usr",
                "/usr",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
            ]);
            for opt_sys in ["/lib", "/lib64", "/bin"] {
                if Path::new(opt_sys).exists() {
                    probe_ok.args(["--ro-bind-try", opt_sys, opt_sys]);
                }
            }
            probe_ok
                .arg("--tmpfs")
                .arg(&home)
                .arg("--bind")
                .arg(&canon_jail)
                .arg(&canon_jail)
                .arg("--")
                .arg("/bin/cat")
                .arg(&jail_ok_file)
                .env_clear();

            let jail_read_succeeded = probe_ok.output().is_ok_and(|o| {
                o.status.success() && String::from_utf8_lossy(&o.stdout).contains("JAIL_READ_OK")
            });

            if home_canary_blocked && jail_read_succeeded {
                return SandboxSelftestReport {
                    capability: SandboxCapability::Enforced {
                        backend: OsSandboxBackend::LinuxBubblewrap,
                    },
                    probe_duration_ms: started.elapsed().as_millis() as u64,
                    home_canary_blocked: true,
                    jail_read_succeeded: true,
                };
            }
        }
        SandboxSelftestReport {
            capability: SandboxCapability::DegradedTemplateOnly {
                reason: "Linux bubblewrap (`bwrap --unshare-all`) unavailable or restricted by AppArmor userns policy; custom code gated to curated templates."
                    .into(),
            },
            probe_duration_ms: started.elapsed().as_millis() as u64,
            home_canary_blocked: false,
            jail_read_succeeded: false,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (jail_ok_file, canon_canary);
        SandboxSelftestReport {
            capability: SandboxCapability::DegradedTemplateOnly {
                reason: "Kernel filesystem namespace sandbox not active on this OS target; restricting to Tier 0 Native + curated Workflow A templates."
                    .into(),
            },
            probe_duration_ms: started.elapsed().as_millis() as u64,
            home_canary_blocked: false,
            jail_read_succeeded: true,
        }
    }
}

/// Returns the cached `< 40 ms` startup OS sandbox self-test report.
pub fn cached_sandbox_capability() -> &'static SandboxSelftestReport {
    SANDBOX_SELFTEST_CACHE.get_or_init(run_sandbox_startup_selftest)
}

/// Evaluates a `SandboxCapability` gate for Workflow B untrusted custom code (Doc 18 §1.3).
pub fn check_custom_code_capability(capability: &SandboxCapability) -> Result<(), GraphicsError> {
    match capability {
        SandboxCapability::Enforced { .. } => Ok(()),
        SandboxCapability::DegradedTemplateOnly { reason } => {
            Err(GraphicsError::SandboxViolation(format!(
                "Custom untrusted graphics code is disabled because OS kernel isolation is unavailable ({reason}). Use Ugli Native or curated parameterized templates."
            )))
        }
    }
}

/// Gate invoked before compiling or rendering arbitrary Workflow B untrusted custom code (Doc 18 §1.3).
pub fn ensure_custom_code_sandbox_ready() -> Result<&'static SandboxSelftestReport, GraphicsError> {
    let report = cached_sandbox_capability();
    check_custom_code_capability(&report.capability)?;
    Ok(report)
}
