//! Cross-platform OS directories (`dirs`), portable path normalization (`dunce`),
//! active Lite project session tracking, and approved media directories.

use crate::settings::agents::ActiveProjectHint;
use std::{
    env,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// Resolved standard OS directories for Ugli Core & Studio across macOS, Windows, and Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsPaths {
    pub home_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub exports_dir: PathBuf,
    pub app_data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub speech_models_dir: PathBuf,
    pub creative_resources_dir: PathBuf,
}

impl OsPaths {
    /// Resolves standard directories on the current OS, honoring explicit `UGLI_*` env overrides.
    pub fn resolve() -> Option<Self> {
        let home_dir = dirs::home_dir().or_else(env::home_dir)?;
        let video_base = dirs::video_dir().unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                home_dir.join("Movies")
            } else {
                home_dir.join("Videos")
            }
        });
        let data_base = dirs::data_dir().unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                home_dir.join("Library/Application Support")
            } else {
                home_dir.join(".local/share")
            }
        });
        let config_base = dirs::config_dir().unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                home_dir.join("Library/Application Support")
            } else {
                home_dir.join(".config")
            }
        });
        let cache_base = dirs::cache_dir().unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                home_dir.join("Library/Caches")
            } else {
                home_dir.join(".cache")
            }
        });

        let projects_dir = non_empty_env_path("UGLI_PROJECTS_DIR")
            .unwrap_or_else(|| video_base.join("Ugli Projects"));
        let exports_dir = non_empty_env_path("UGLI_EXPORTS_DIR")
            .unwrap_or_else(|| video_base.join("Ugli Exports"));
        let app_data_dir =
            non_empty_env_path("UGLI_APP_DATA_DIR").unwrap_or_else(|| data_base.join("Ugli Core"));
        let config_dir = non_empty_env_path("UGLI_CONFIG_DIR").unwrap_or_else(|| {
            if cfg!(target_os = "linux") {
                config_base.join("ugli-core")
            } else {
                config_base.join("Ugli Core")
            }
        });
        let cache_dir = non_empty_env_path("UGLI_CACHE_DIR").unwrap_or_else(|| {
            if cfg!(target_os = "linux") {
                cache_base.join("ugli-core")
            } else {
                cache_base.join("Ugli Core")
            }
        });
        let speech_models_dir = non_empty_env_path("UGLI_SPEECH_MODELS_DIR")
            .unwrap_or_else(|| app_data_dir.join("SpeechModels"));
        let creative_resources_dir = resolve_creative_resources_dir(&app_data_dir);

        Some(Self {
            home_dir,
            projects_dir,
            exports_dir,
            app_data_dir,
            config_dir,
            cache_dir,
            speech_models_dir,
            creative_resources_dir,
        })
    }

    /// Ensures `projects_dir`, `exports_dir`, `app_data_dir`, and `cache_dir` exist on disk.
    pub fn ensure_user_dirs(&self) -> io::Result<()> {
        for dir in [
            &self.projects_dir,
            &self.exports_dir,
            &self.app_data_dir,
            &self.cache_dir,
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Default `approvedRoots` allowed for media read/write before user adds extra folders.
    pub fn default_approved_roots(&self) -> Vec<PathBuf> {
        vec![self.projects_dir.clone(), self.exports_dir.clone()]
    }

    /// Claude Desktop configuration file path on macOS, Windows, and Linux.
    pub fn claude_desktop_config_path(&self) -> PathBuf {
        if let Some(custom) = non_empty_env_path("UGLI_CLAUDE_DESKTOP_CONFIG") {
            return custom;
        }
        if cfg!(target_os = "macos") {
            self.home_dir
                .join("Library/Application Support/Claude/claude_desktop_config.json")
        } else if cfg!(target_os = "windows") {
            dirs::config_dir()
                .unwrap_or_else(|| self.home_dir.join("AppData/Roaming"))
                .join("Claude")
                .join("claude_desktop_config.json")
        } else {
            dirs::config_dir()
                .unwrap_or_else(|| self.home_dir.join(".config"))
                .join("Claude")
                .join("claude_desktop_config.json")
        }
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    let val = env::var_os(key)?;
    let p = PathBuf::from(val);
    (!p.as_os_str().is_empty()).then_some(p)
}

fn resolve_creative_resources_dir(app_data_dir: &Path) -> PathBuf {
    if let Some(explicit) = non_empty_env_path("UGLI_CREATIVE_DIR") {
        return canonicalize_portable(&explicit).unwrap_or(explicit);
    }
    if let Some(res_root) = non_empty_env_path("UGLI_RESOURCES_DIR") {
        let cand = res_root.join("creative");
        if cand.is_dir() {
            return canonicalize_portable(&cand).unwrap_or(cand);
        }
    }
    if let Ok(exe) = env::current_exe() {
        for anc in exe.ancestors().take(6) {
            for rel in ["resources/creative", "Resources/creative"] {
                let cand = anc.join(rel);
                if cand.is_dir() {
                    return canonicalize_portable(&cand).unwrap_or(cand);
                }
            }
        }
    }
    if let Ok(manifest) = env::var("CARGO_MANIFEST_DIR")
        && let Some(repo_root) = Path::new(&manifest).parent()
    {
        let repo_cand = repo_root.join("resources").join("creative");
        if repo_cand.is_dir() {
            return canonicalize_portable(&repo_cand).unwrap_or(repo_cand);
        }
    }
    app_data_dir.join("packs").join("creative")
}

/// Canonicalizes a path without producing Windows `\\?\` verbatim prefixes where avoidable.
pub fn canonicalize_portable(path: &Path) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// Normalizes a raw path string into a portable forward-slash `display_path` across Windows & POSIX.
///
/// - Strips Windows verbatim `\\?\UNC\server\share\dir` -> `//server/share/dir`
/// - Strips Windows verbatim `\\?\C:\Users\Alice\clip.mp4` -> `C:/Users/Alice/clip.mp4`
/// - Preserves POSIX paths unchanged (`/Users/alice/clip.mp4`).
pub fn normalize_display_path_str(raw: &str) -> String {
    if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        return format!("//{}", unc.replace('\\', "/"));
    }
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return stripped.replace('\\', "/");
    }
    if raw.starts_with(r"\\") {
        return format!("//{}", raw.trim_start_matches('\\').replace('\\', "/"));
    }
    // Convert Windows drive paths (`C:\...`) while leaving POSIX filenames containing `\` intact.
    let bytes = raw.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return raw.replace('\\', "/");
    }
    raw.to_string()
}

/// Formats `path` into a portable forward-slash `display_path`.
pub fn normalize_display_path(path: &Path) -> String {
    normalize_display_path_str(&path.to_string_lossy())
}

static LITE_ACTIVE_PROJECT_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Process-local active Lite project cached in RAM so concurrent `ugli-mcp` processes editing
/// different videos in parallel never hijack each other via the shared `lite_active_project.json`
/// cold-start file (`LITE-20f`).
static LITE_PROCESS_ACTIVE_PROJECT: Mutex<Option<ActiveProjectHint>> = Mutex::new(None);

/// Test hook to isolate `lite_active_project.json` from the user's real OS profile.
pub fn set_lite_active_project_file_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = LITE_ACTIVE_PROJECT_OVERRIDE.lock() {
        *guard = path;
    }
    if let Ok(mut proc_guard) = LITE_PROCESS_ACTIVE_PROJECT.lock() {
        *proc_guard = None;
    }
}

/// Returns `true` when an explicit Lite active-project file override is active (test/env isolation).
pub fn has_lite_active_project_override() -> bool {
    if let Ok(guard) = LITE_ACTIVE_PROJECT_OVERRIDE.lock()
        && guard.is_some()
    {
        return true;
    }
    non_empty_env_path("UGLI_LITE_ACTIVE_PROJECT_FILE").is_some()
}

/// Returns `<app_data_dir>/lite_active_project.json` (or explicit override).
pub fn lite_active_project_file() -> Option<PathBuf> {
    if let Ok(guard) = LITE_ACTIVE_PROJECT_OVERRIDE.lock()
        && let Some(explicit) = guard.as_ref()
    {
        return Some(explicit.clone());
    }
    if let Some(explicit) = non_empty_env_path("UGLI_LITE_ACTIVE_PROJECT_FILE") {
        return Some(explicit);
    }
    Some(
        OsPaths::resolve()?
            .app_data_dir
            .join("lite_active_project.json"),
    )
}

/// Atomically persists or clears the active Ugli Core session project path.
/// Also caches the active project in process-local RAM (`LITE_PROCESS_ACTIVE_PROJECT`) so
/// concurrent `ugli-mcp` processes editing different videos never hijack each other via the
/// shared `lite_active_project.json` cold-start file (`LITE-20f`).
pub fn set_lite_active_project(path: Option<&Path>, title: Option<&str>) -> io::Result<()> {
    let file = lite_active_project_file()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing app data directory"))?;
    let Some(project_path) = path else {
        if let Ok(mut proc_guard) = LITE_PROCESS_ACTIVE_PROJECT.lock() {
            *proc_guard = None;
        }
        match fs::remove_file(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => return other,
        }
    };
    let clean_path =
        canonicalize_portable(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    let fallback_title = clean_path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("Ugli Core Project")
        .to_string();
    let hint = ActiveProjectHint {
        path: clean_path.to_string_lossy().into_owned(),
        title: title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(fallback_title),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    if let Ok(mut proc_guard) = LITE_PROCESS_ACTIVE_PROJECT.lock() {
        *proc_guard = Some(hint.clone());
    }
    let parent = file.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "invalid active project path")
    })?;
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(&hint).map_err(io::Error::other)?;
    write_private_atomic(
        parent,
        file.file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("lite_active_project.json"),
        &bytes,
    )
}

/// Returns only this process's RAM-cached active Lite project (no disk fallback), used to carry
/// session state across an in-place MCP hot reload (`LITE-43`).
pub fn lite_process_active_project() -> Option<ActiveProjectHint> {
    LITE_PROCESS_ACTIVE_PROJECT
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

/// Restores this process's RAM-cached active Lite project after an in-place MCP hot reload
/// without rewriting the shared `lite_active_project.json` cold-start file (`LITE-43`).
pub fn restore_lite_process_active_project(hint: ActiveProjectHint) {
    if let Ok(mut guard) = LITE_PROCESS_ACTIVE_PROJECT.lock() {
        *guard = Some(hint);
    }
}

/// Reads this process's active Lite project first (isolated in RAM from concurrent `ugli-mcp`
/// processes), falling back to the on-disk `lite_active_project.json` cold-start hint (`LITE-20f`).
pub fn read_lite_session_active_project() -> Option<ActiveProjectHint> {
    if let Ok(proc_guard) = LITE_PROCESS_ACTIVE_PROJECT.lock()
        && let Some(hint) = proc_guard.as_ref()
    {
        let p = Path::new(&hint.path);
        if p.is_absolute()
            && p.exists()
            && p.extension()
                .is_some_and(|e| e == "ugli" || e == "roughcut")
        {
            return Some(hint.clone());
        }
    }
    read_lite_active_project()
}

/// Reads the active Ugli Core project hint if the `.ugli` / `.roughcut` directory still exists.
pub fn read_lite_active_project() -> Option<ActiveProjectHint> {
    let file = lite_active_project_file()?;
    let bytes = fs::read(file).ok()?;
    let hint: ActiveProjectHint = serde_json::from_slice(&bytes).ok()?;
    let p = Path::new(&hint.path);
    if p.is_absolute()
        && p.exists()
        && p.extension()
            .is_some_and(|e| e == "ugli" || e == "roughcut")
    {
        Some(hint)
    } else {
        None
    }
}

fn write_private_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!(".{name}.{}.tmp", Uuid::now_v7()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    let res = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dir.join(name))?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}
