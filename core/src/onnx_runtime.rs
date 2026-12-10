//! Cross-platform dynamic ONNX Runtime (`ort`) loader and hardware Execution Provider manager.
//!
//! Uses `ort`'s `load-dynamic` mode (`api-17`, compatible with ONNX Runtime `1.17.x` through `1.31.x+`)
//! so `libugli_core.a` imposes zero static C++ link requirements on macOS `Ugli.app` while enabling
//! CoreML (macOS), DirectML/CUDA (Windows), CUDA (Linux), and SIMD CPU inference across:
//! - `LITE-04` (`Parakeet-TDT-0.6B-v3` INT8 speech engine),
//! - `LITE-06` (`YuNet` 230 KB `9:16` face auto-reframing & cover scorer),
//! - `CRE-03` (`DeepFilterNet3` 48 kHz studio voice isolation), and
//! - `GFX-09` / `CRE-13` (cross-OS `behind_subject` person segmentation & `Depth Hero` captions).

use ort::{environment::Environment, ep, session::Session};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

static SHARED_ORT_ENV: OnceLock<Result<(Environment, PathBuf), String>> = OnceLock::new();

/// Returns `true` when `file_name` matches a loadable ONNX Runtime shared library for the current OS.
pub fn platform_ort_dylib_matches(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("pybind11") || lower.contains("providers_") {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        lower.starts_with("libonnxruntime") && lower.ends_with(".dylib")
    }
    #[cfg(target_os = "windows")]
    {
        lower == "onnxruntime.dll" || (lower.starts_with("onnxruntime") && lower.ends_with(".dll"))
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        lower.starts_with("libonnxruntime.so")
    }
}

fn parse_ort_version_rank(path: &Path) -> (u32, u32, u32) {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let nums: Vec<u32> = name
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect();
    match nums.as_slice() {
        [maj, min, patch, ..] => (*maj, *min, *patch),
        [maj, min] => (*maj, *min, 0),
        [maj] => (*maj, 0, 0),
        [] => (0, 0, 0),
    }
}

fn scan_dir_for_ort_dylib(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let mut matches: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(platform_ort_dylib_matches)
        })
        .collect();
    matches.sort_by_key(|p| parse_ort_version_rank(p));
    matches.pop()
}

/// Locates a compatible ONNX Runtime shared library (`>= 1.17`) across explicit env overrides,
/// bundled app/runtime directories, OS library folders, and local Python/uv caches.
pub fn locate_onnxruntime_dylib(extra_dirs: &[&Path]) -> Option<PathBuf> {
    for var in ["UGLI_ORT_DYLIB_PATH", "ORT_DYLIB_PATH"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
                if let Some(found) = scan_dir_for_ort_dylib(&p) {
                    return Some(found);
                }
            }
        }
    }

    let mut search_dirs: Vec<PathBuf> = extra_dirs.iter().map(|d| d.to_path_buf()).collect();
    if let Ok(res) = std::env::var("UGLI_RESOURCES_DIR") {
        let base = PathBuf::from(res);
        search_dirs.push(base.join("lib"));
        search_dirs.push(base.join("onnxruntime"));
        search_dirs.push(base);
    }
    if let Some(os_paths) = crate::settings::paths::OsPaths::resolve() {
        search_dirs.push(os_paths.app_data_dir.join("runtime/onnxruntime"));
        search_dirs.push(os_paths.cache_dir.join("runtime/onnxruntime"));
        search_dirs.push(os_paths.speech_models_dir.join("onnxruntime"));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        search_dirs.push(parent.to_path_buf());
        search_dirs.push(parent.join("lib"));
        for anc in exe.ancestors().take(6) {
            search_dirs.push(anc.join("Resources/lib"));
        }
    }
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let root = PathBuf::from(manifest);
        search_dirs.push(root.join("../resources/lib"));
        search_dirs.push(root.join("../resources/onnxruntime"));
    }

    #[cfg(target_os = "macos")]
    {
        search_dirs.push(PathBuf::from("/opt/homebrew/lib"));
        search_dirs.push(PathBuf::from("/usr/local/lib"));
    }
    #[cfg(target_os = "linux")]
    {
        search_dirs.push(PathBuf::from("/usr/local/lib"));
        search_dirs.push(PathBuf::from("/usr/lib"));
        search_dirs.push(PathBuf::from("/usr/lib/x86_64-linux-gnu"));
        search_dirs.push(PathBuf::from("/usr/lib/aarch64-linux-gnu"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(pf) = std::env::var("ProgramFiles") {
            search_dirs.push(PathBuf::from(pf).join("onnxruntime\\lib"));
        }
    }

    for dir in &search_dirs {
        if let Some(found) = scan_dir_for_ort_dylib(dir) {
            return Some(found);
        }
    }

    // Developer workstation fallback: check local Python virtualenv (Windows `Lib\site-packages` + Unix `lib/python*`)
    // and `uv` wheel archive cache (`%LOCALAPPDATA%\uv\cache\archive-v0` on Windows + `~/.cache/uv/archive-v0` on Unix).
    if let Ok(venv) = std::env::var("VIRTUAL_ENV") {
        let venv_root = PathBuf::from(venv);
        for direct in [
            venv_root.join("Lib/site-packages/onnxruntime/capi"),
            venv_root.join("lib/site-packages/onnxruntime/capi"),
        ] {
            if let Some(found) = scan_dir_for_ort_dylib(&direct) {
                return Some(found);
            }
        }
        let lib_dir = venv_root.join("lib");
        if let Ok(entries) = fs::read_dir(&lib_dir) {
            for entry in entries.flatten() {
                let capi = entry.path().join("site-packages/onnxruntime/capi");
                if let Some(found) = scan_dir_for_ort_dylib(&capi) {
                    return Some(found);
                }
            }
        }
    }

    let mut uv_archives = Vec::new();
    if let Some(cache_base) = dirs::cache_dir() {
        uv_archives.push(cache_base.join("uv/cache/archive-v0"));
        uv_archives.push(cache_base.join("uv/archive-v0"));
    }
    if let Some(home) = dirs::home_dir() {
        uv_archives.push(home.join(".cache/uv/archive-v0"));
    }
    let mut best_uv: Option<PathBuf> = None;
    for uv_archive in uv_archives {
        if let Ok(entries) = fs::read_dir(&uv_archive) {
            for entry in entries.flatten() {
                let capi = entry.path().join("onnxruntime/capi");
                if let Some(cand) = scan_dir_for_ort_dylib(&capi) {
                    let replace = best_uv
                        .as_ref()
                        .is_none_or(|b| parse_ort_version_rank(&cand) > parse_ort_version_rank(b));
                    if replace {
                        best_uv = Some(cand);
                    }
                }
            }
        }
    }
    if best_uv.is_some() {
        return best_uv;
    }

    None
}

fn default_execution_providers() -> Vec<ep::ExecutionProviderDispatch> {
    #[allow(unused_mut)]
    let mut providers: Vec<ep::ExecutionProviderDispatch> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        // Note: ONNX Runtime's CoreML EP miscompiles dynamic INT32 `Gather` / 1-step RNN-T/TDT
        // `decoder_joint` loops; keep SIMD CPU as the deterministic default on macOS unless explicitly opted in.
        if std::env::var("UGLI_ORT_COREML").ok().as_deref() == Some("1") {
            providers.push(ep::CoreML::default().build());
        }
    }
    #[cfg(target_os = "windows")]
    {
        providers.push(ep::DirectML::default().build());
        providers.push(ep::CUDA::default().build());
    }
    #[cfg(target_os = "linux")]
    {
        providers.push(ep::CUDA::default().build());
    }
    providers.push(ep::CPU::default().build());
    providers
}

/// Initializes (once per process) and returns the shared telemetry-disabled ONNX Runtime [`Environment`]
/// and resolved library path.
pub fn shared_ort_environment(
    extra_dirs: &[&Path],
) -> Result<(&'static Environment, &'static Path), String> {
    let res = SHARED_ORT_ENV.get_or_init(|| {
        let dylib = locate_onnxruntime_dylib(extra_dirs).ok_or_else(|| {
            "ONNX Runtime shared library (`libonnxruntime` / `onnxruntime.dll` >= 1.17) not found. Run `ugli-mcp --setup` or set `UGLI_ORT_DYLIB_PATH`.".to_owned()
        })?;
        let builder = ort::init_from(&dylib)
            .map_err(|e| format!("Failed loading ONNX Runtime from `{}`: {e}", dylib.display()))?;
        let env = builder
            .with_name("ugli-core")
            .with_telemetry(false)
            .with_execution_providers(default_execution_providers())
            .build()
            .map_err(|e| format!("Failed creating ONNX Runtime environment: {e}"))?;
        Ok((env, dylib))
    });
    match res {
        Ok((env, path)) => Ok((env, path.as_path())),
        Err(msg) => Err(msg.clone()),
    }
}

/// Opens an ONNX [`Session`] from an on-disk `.onnx` model file with bounded intra-op CPU threads.
pub fn new_ort_session_from_file(
    model_path: &Path,
    extra_dirs: &[&Path],
    intra_threads: usize,
) -> Result<Session, String> {
    let (env, _) = shared_ort_environment(extra_dirs)?;
    Session::builder(env)
        .map_err(|e| format!("Failed creating ORT session builder: {e}"))?
        .with_intra_threads(intra_threads.clamp(1, 8))
        .map_err(|e| format!("Failed configuring ORT intra threads: {e}"))?
        .commit_from_file(model_path)
        .map_err(|e| format!("Failed loading ONNX model `{}`: {e}", model_path.display()))
}

/// Opens an ONNX [`Session`] from embedded in-memory `.onnx` model bytes.
pub fn new_ort_session_from_bytes(
    model_bytes: &[u8],
    extra_dirs: &[&Path],
    intra_threads: usize,
) -> Result<Session, String> {
    let (env, _) = shared_ort_environment(extra_dirs)?;
    Session::builder(env)
        .map_err(|e| format!("Failed creating ORT session builder: {e}"))?
        .with_intra_threads(intra_threads.clamp(1, 8))
        .map_err(|e| format!("Failed configuring ORT intra threads: {e}"))?
        .commit_from_memory(model_bytes)
        .map_err(|e| format!("Failed loading in-memory ONNX model: {e}"))
}
