//! Cross-platform `approvedRoots` filesystem sandboxing, symlink/junction/ADS/device/credential
//! defense, non-destructive deliverable policy, and `<untrusted_project_data>` prompt-injection
//! fencing (`LITE-13a`).

use super::ToolError;
use crate::settings::paths::{OsPaths, canonicalize_portable, normalize_display_path};
use serde_json::{Value, json};
use std::{
    env, fmt,
    fs::{self, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

/// Structured filesystem sandbox or deliverable-policy violation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecurityError {
    EmptyPath,
    ControlCharacter,
    RelativePath(String),
    PathTraversal(String),
    WindowsReservedDevice(String),
    AlternateDataStream(String),
    TrailingDotOrSpace(String),
    SymlinkRejected(String),
    SensitivePathBlocked(String),
    OutsideApprovedRoots {
        path: String,
        approved_roots: Vec<String>,
    },
    InvalidProjectExtension(String),
    ConfirmExportRequired,
    OverwriteForbidden(String),
    SourceCollision(String),
    CreativeAssetRejected(String),
    StaleJobRevision {
        job_id: String,
        element_id: String,
        expected_hash: String,
        current_hash: String,
    },
    Io(String),
}

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => write!(f, "Path must not be empty."),
            Self::ControlCharacter => write!(f, "Path contains forbidden control characters."),
            Self::RelativePath(p) => write!(f, "Path must be absolute: `{p}`."),
            Self::PathTraversal(p) => {
                write!(f, "Path traversal (`..`) is forbidden: `{p}`.")
            }
            Self::WindowsReservedDevice(dev) => {
                write!(f, "Reserved Windows device name `{dev}` is forbidden.")
            }
            Self::AlternateDataStream(p) => {
                write!(f, "NTFS alternate data streams (`:`) are forbidden: `{p}`.")
            }
            Self::TrailingDotOrSpace(seg) => {
                write!(
                    f,
                    "Path segment `{seg}` must not end with a trailing dot or space."
                )
            }
            Self::SymlinkRejected(p) => {
                write!(f, "Symlink or reparse target is forbidden here: `{p}`.")
            }
            Self::SensitivePathBlocked(p) => {
                write!(
                    f,
                    "Access to sensitive system or credential directory is blocked: `{p}`."
                )
            }
            Self::OutsideApprovedRoots {
                path,
                approved_roots,
            } => {
                write!(
                    f,
                    "Path `{path}` is outside approved Ugli folders ({}). Choose a folder via Ugli setup or native file picker first.",
                    approved_roots.join(", ")
                )
            }
            Self::InvalidProjectExtension(p) => {
                write!(
                    f,
                    "Project package path must end in `.ugli` or `.roughcut`: `{p}`."
                )
            }
            Self::ConfirmExportRequired => {
                write!(
                    f,
                    "Deliverable export requires explicit `confirmExport: true`."
                )
            }
            Self::OverwriteForbidden(p) => {
                write!(
                    f,
                    "Refusing to overwrite existing file `{p}` (non-destructive export policy)."
                )
            }
            Self::SourceCollision(p) => {
                write!(
                    f,
                    "Export destination `{p}` collides with an original source media file."
                )
            }
            Self::CreativeAssetRejected(msg) => {
                write!(f, "Creative asset failed security validation: {msg}")
            }
            Self::StaleJobRevision {
                job_id,
                element_id,
                expected_hash,
                current_hash,
            } => {
                write!(
                    f,
                    "Discarded stale background render job `{job_id}` for `{element_id}` (target hash `{expected_hash}` != current `{current_hash}`)."
                )
            }
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for SecurityError {}

impl From<SecurityError> for ToolError {
    fn from(err: SecurityError) -> Self {
        match err {
            SecurityError::EmptyPath
            | SecurityError::ControlCharacter
            | SecurityError::RelativePath(_)
            | SecurityError::InvalidProjectExtension(_)
            | SecurityError::CreativeAssetRejected(_) => ToolError::invalid(err.to_string()),
            SecurityError::OverwriteForbidden(_)
            | SecurityError::SourceCollision(_)
            | SecurityError::ConfirmExportRequired
            | SecurityError::StaleJobRevision { .. } => ToolError::conflict(err.to_string()),
            _ => ToolError::forbidden(err.to_string()),
        }
    }
}

fn looks_like_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn is_cross_os_absolute(raw: &str) -> bool {
    Path::new(raw).is_absolute()
        || looks_like_windows_drive_prefix(raw)
        || raw.starts_with(r"\\")
        || raw.starts_with('/')
}

fn is_windows_reserved_device_stem(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && (matches!(
                rest,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
            ) || matches!(rest, "\u{00B9}" | "\u{00B2}" | "\u{00B3}"))
        {
            return true;
        }
    }
    false
}

const SENSITIVE_REL_PATTERNS: &[&str] = &[
    "/.ssh/",
    "/.aws/",
    "/.gnupg/",
    "/.kube/",
    "/.docker/",
    "/.gemini/",
    "/.claude/",
    "/.codex/",
    "/.config/gcloud/",
    "/.config/gh/",
    "/library/keychains/",
    "/library/cookies/",
    "/appdata/roaming/microsoft/credentials/",
    "/appdata/roaming/microsoft/protect/",
    "/appdata/local/microsoft/credentials/",
    "/.local/share/keyrings/",
    "/windows/system32/config/",
    "/etc/shadow",
    "/private/etc/shadow",
    "/etc/master.passwd",
    "/private/etc/master.passwd",
    "/proc/self/environ",
    "/ugli/license.json",
    "/ugli/license.revoked.json",
    // MCP worker heartbeats and hot-reload resume files (carry the loopback bearer token).
    "/mcp-workers/",
];

const SENSITIVE_BASENAMES: &[&str] = &[
    ".npmrc",
    ".netrc",
    ".git-credentials",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
];

fn check_sensitive_path_str(raw: &str) -> Result<(), SecurityError> {
    let norm = format!(
        "/{}/",
        raw.replace('\\', "/")
            .trim_matches('/')
            .to_ascii_lowercase()
    );
    for pat in SENSITIVE_REL_PATTERNS {
        if pat.ends_with('/') {
            if norm.contains(pat) {
                return Err(SecurityError::SensitivePathBlocked(raw.to_string()));
            }
        } else {
            let exact = format!("{pat}/");
            if norm.contains(&exact)
                || norm.ends_with(&format!("/{}/", pat.trim_start_matches('/')))
            {
                return Err(SecurityError::SensitivePathBlocked(raw.to_string()));
            }
        }
    }
    let last_seg = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_ascii_lowercase();
    if SENSITIVE_BASENAMES.contains(&last_seg.as_str())
        || last_seg.ends_with("-license.json")
        || last_seg.ends_with("-license.revoked.json")
    {
        return Err(SecurityError::SensitivePathBlocked(raw.to_string()));
    }
    Ok(())
}

/// Layer A: Unconditional cross-OS local path hygiene (enforced across all MCP & tool profiles).
///
/// Rejects empty strings, control/NUL bytes, relative paths, `..` traversal, Windows reserved
/// devices (`CON`, `NUL`, `AUX`, `COM1`, `LPT1`), NTFS Alternate Data Streams (`file.mp4:zone`),
/// trailing dots/spaces, and direct or symlinked paths into sensitive credential directories.
pub fn validate_safe_local_path(raw: &str) -> Result<PathBuf, SecurityError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SecurityError::EmptyPath);
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(SecurityError::ControlCharacter);
    }
    if !is_cross_os_absolute(raw) {
        return Err(SecurityError::RelativePath(raw.to_string()));
    }

    // Strip optional Windows verbatim `\\?\` prefix solely for syntax inspection
    let inspect = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(raw);

    // Check ADS `:` anywhere after an optional `C:` drive prefix
    let after_drive = if looks_like_windows_drive_prefix(inspect) {
        &inspect[2..]
    } else {
        inspect
    };
    if after_drive.contains(':') {
        return Err(SecurityError::AlternateDataStream(raw.to_string()));
    }

    // Inspect both `/` and `\` segments identically across macOS, Windows, and Linux
    for (idx, seg) in inspect.split(['/', '\\']).enumerate() {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if idx == 0 && seg.len() == 2 && seg.as_bytes()[1] == b':' {
            continue;
        }
        if seg == ".." {
            return Err(SecurityError::PathTraversal(raw.to_string()));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(SecurityError::TrailingDotOrSpace(seg.to_string()));
        }
        let stem = seg.split('.').next().unwrap_or(seg);
        if is_windows_reserved_device_stem(stem) {
            return Err(SecurityError::WindowsReservedDevice(seg.to_string()));
        }
    }

    let path = PathBuf::from(raw);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SecurityError::PathTraversal(raw.to_string()));
    }

    check_sensitive_path_str(raw)?;

    // Also resolve existing path (or nearest existing ancestor) via `dunce::canonicalize`
    // so symlinks or Windows NTFS junctions pointing into `~/.ssh`, `~/.aws`, etc. are blocked!
    if let Some(canon) = canonicalize_existing_or_ancestor(&path)? {
        check_sensitive_path_str(&canon.to_string_lossy())?;
    }

    Ok(path)
}

/// Resolves `path` (if it exists) or its nearest existing ancestor joined with the non-existent tail.
/// Rejects dangling symlinks so a dangling symlink inside `approvedRoots` can never escape outside.
fn canonicalize_existing_or_ancestor(path: &Path) -> Result<Option<PathBuf>, SecurityError> {
    let mut cursor: &Path = path;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(meta) = fs::symlink_metadata(cursor)
            && meta.file_type().is_symlink()
            && !cursor.exists()
        {
            if let Ok(target) = fs::read_link(cursor) {
                check_sensitive_path_str(&target.to_string_lossy())?;
            }
            return Err(SecurityError::SymlinkRejected(
                cursor.to_string_lossy().into_owned(),
            ));
        }
        if cursor.exists() {
            let base = canonicalize_portable(cursor).map_err(|e| {
                SecurityError::Io(format!(
                    "Failed to canonicalize `{}`: {e}",
                    cursor.display()
                ))
            })?;
            let mut full = base;
            for seg in tail.into_iter().rev() {
                full.push(seg);
            }
            return Ok(Some(full));
        }
        let Some(name) = cursor.file_name() else {
            return Ok(None);
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return Ok(None);
        };
        cursor = parent;
    }
}

fn path_is_within_root(candidate: &Path, root: &Path) -> bool {
    if candidate.starts_with(root) {
        return true;
    }
    if cfg!(windows) {
        let cand_norm = normalize_display_path(candidate).to_ascii_lowercase();
        let mut root_norm = normalize_display_path(root).to_ascii_lowercase();
        if !root_norm.ends_with('/') {
            root_norm.push('/');
        }
        cand_norm == root_norm.trim_end_matches('/') || cand_norm.starts_with(&root_norm)
    } else {
        false
    }
}

/// Layer B: OS-aware `approvedRoots` folder sandbox policy.
#[derive(Clone, Debug)]
pub struct SandboxPolicy {
    pub approved_roots: Vec<PathBuf>,
    pub read_only_roots: Vec<PathBuf>,
    pub enforce_roots: bool,
}

impl SandboxPolicy {
    /// Creates a strict folder-sandbox policy confining reads and writes to `approved_roots`.
    pub fn strict(approved_roots: Vec<PathBuf>) -> Self {
        Self {
            approved_roots,
            read_only_roots: Vec::new(),
            enforce_roots: true,
        }
    }

    /// Resolves the active sandbox policy from `UGLI_APPROVED_ROOTS`, persisted `<config_dir>/approved_roots.json`,
    /// and `OsPaths::default_approved_roots()`.
    ///
    /// When `strict_by_default` is `true` (e.g. `--product lite`) or `UGLI_APPROVED_ROOTS` is set,
    /// `enforce_roots` is active; otherwise Layer A (`validate_safe_local_path`) still guards every path.
    pub fn from_env_or_os(strict_by_default: bool) -> Self {
        let mut roots = Vec::new();
        let mut read_only_roots = Vec::new();
        let mut has_env_roots = false;
        if let Some(raw) = env::var_os("UGLI_APPROVED_ROOTS")
            && !raw.is_empty()
        {
            for p in env::split_paths(&raw) {
                if !p.as_os_str().is_empty() {
                    roots.push(p);
                    has_env_roots = true;
                }
            }
        }
        if let Some(os_paths) = OsPaths::resolve() {
            if !has_env_roots {
                roots.extend(os_paths.default_approved_roots());
                roots.extend(load_persisted_approved_roots(&os_paths.config_dir));
            }
            read_only_roots.push(os_paths.creative_resources_dir);
            read_only_roots.push(os_paths.app_data_dir.join("packs"));
            for cache_base in [Some(os_paths.cache_dir), crate::tools::default_cache_root()]
                .into_iter()
                .flatten()
            {
                for sub in [
                    "ugli-audio-library",
                    "procedural_sfx",
                    "voice_isolation",
                    "lottie_alpha",
                    "graphics_blake3_v1",
                    "catalog_icons",
                    "sticker_png_fallback",
                ] {
                    let dir = cache_base.join(sub);
                    if !read_only_roots.contains(&dir) {
                        read_only_roots.push(dir);
                    }
                }
            }
        }
        Self {
            approved_roots: roots,
            read_only_roots,
            enforce_roots: strict_by_default || has_env_roots,
        }
    }

    fn canonical_roots(&self) -> Vec<PathBuf> {
        self.approved_roots
            .iter()
            .filter_map(|r| {
                canonicalize_portable(r)
                    .ok()
                    .or_else(|| canonicalize_existing_or_ancestor(r).ok().flatten())
            })
            .collect()
    }

    fn canonical_read_only_roots(&self) -> Vec<PathBuf> {
        self.read_only_roots
            .iter()
            .filter_map(|r| {
                canonicalize_portable(r)
                    .ok()
                    .or_else(|| canonicalize_existing_or_ancestor(r).ok().flatten())
            })
            .collect()
    }

    fn check_within_roots(&self, resolved: &Path) -> Result<(), SecurityError> {
        if !self.enforce_roots {
            return Ok(());
        }
        let canon_roots = self.canonical_roots();
        if canon_roots.iter().any(|r| path_is_within_root(resolved, r)) {
            return Ok(());
        }
        Err(SecurityError::OutsideApprovedRoots {
            path: normalize_display_path(resolved),
            approved_roots: self
                .approved_roots
                .iter()
                .map(|r| normalize_display_path(r))
                .collect(),
        })
    }

    fn check_within_read_roots(&self, resolved: &Path) -> Result<(), SecurityError> {
        if !self.enforce_roots {
            return Ok(());
        }
        let canon_roots = self.canonical_roots();
        if canon_roots.iter().any(|r| path_is_within_root(resolved, r)) {
            return Ok(());
        }
        if self
            .canonical_read_only_roots()
            .iter()
            .any(|r| path_is_within_root(resolved, r))
        {
            return Ok(());
        }
        Err(SecurityError::OutsideApprovedRoots {
            path: normalize_display_path(resolved),
            approved_roots: self
                .approved_roots
                .iter()
                .map(|r| normalize_display_path(r))
                .collect(),
        })
    }

    /// Validates an existing local media or subtitle file for read-only access.
    pub fn validate_read_path(&self, raw: &str) -> Result<PathBuf, SecurityError> {
        let checked = validate_safe_local_path(raw)?;
        if !checked.is_absolute() {
            return Err(SecurityError::Io(
                "Relink this media to an absolute path on the current host.".into(),
            ));
        }
        let resolved = canonicalize_portable(&checked)
            .map_err(|e| SecurityError::Io(format!("Media file unavailable `{raw}`: {e}")))?;
        check_sensitive_path_str(&resolved.to_string_lossy())?;
        self.check_within_read_roots(&resolved)?;
        Ok(resolved)
    }

    /// Validates an existing or soon-to-be-created directory (e.g. `list_projects`).
    pub fn validate_directory_path(&self, raw: &str) -> Result<PathBuf, SecurityError> {
        let checked = validate_safe_local_path(raw)?;
        let resolved = canonicalize_existing_or_ancestor(&checked)?
            .ok_or_else(|| SecurityError::RelativePath(raw.to_string()))?;
        check_sensitive_path_str(&resolved.to_string_lossy())?;
        self.check_within_roots(&resolved)?;
        Ok(resolved)
    }

    /// Validates an explicit `assetPath` reference (existing media file or ancestor-resolved fixture path),
    /// enforcing Layer A path hygiene, symlink target resolution, sensitive-dir blocking, and `approvedRoots`.
    pub fn validate_asset_reference_path(&self, raw: &str) -> Result<PathBuf, SecurityError> {
        let checked = validate_safe_local_path(raw)?;
        if let Some(resolved) = canonicalize_existing_or_ancestor(&checked)? {
            check_sensitive_path_str(&resolved.to_string_lossy())?;
            self.check_within_read_roots(&resolved)?;
            return Ok(resolved);
        }
        Ok(checked)
    }

    /// Validates a `.ugli` / `.roughcut` project package path (rejecting symlinks and outside-root escapes).
    pub fn validate_project_package_path(&self, raw: &str) -> Result<PathBuf, SecurityError> {
        let checked = validate_safe_local_path(raw)?;
        let valid_ext = checked
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ugli") || e.eq_ignore_ascii_case("roughcut"));
        if !valid_ext {
            return Err(SecurityError::InvalidProjectExtension(raw.to_string()));
        }
        if let Ok(meta) = fs::symlink_metadata(&checked)
            && meta.file_type().is_symlink()
        {
            return Err(SecurityError::SymlinkRejected(raw.to_string()));
        }
        let resolved = canonicalize_existing_or_ancestor(&checked)?
            .ok_or_else(|| SecurityError::RelativePath(raw.to_string()))?;
        check_sensitive_path_str(&resolved.to_string_lossy())?;
        self.check_within_roots(&resolved)?;
        Ok(resolved)
    }

    /// Enforces Ugli's non-destructive deliverable export contract (`confirmExport: true`,
    /// never overwrites an existing file or symlink, never collides with source footage,
    /// and stays inside `approvedRoots` when enforced).
    pub fn validate_deliverable_export_path(
        &self,
        raw: &str,
        confirm_export: bool,
        source_paths: &[PathBuf],
    ) -> Result<PathBuf, SecurityError> {
        if !confirm_export {
            return Err(SecurityError::ConfirmExportRequired);
        }
        let checked = validate_safe_local_path(raw)?;
        if fs::symlink_metadata(&checked).is_ok() {
            return Err(SecurityError::OverwriteForbidden(raw.to_string()));
        }
        let resolved = canonicalize_existing_or_ancestor(&checked)?
            .ok_or_else(|| SecurityError::RelativePath(raw.to_string()))?;
        check_sensitive_path_str(&resolved.to_string_lossy())?;
        self.check_within_roots(&resolved)?;

        for src in source_paths {
            let canon_src = canonicalize_existing_or_ancestor(src)
                .ok()
                .flatten()
                .unwrap_or_else(|| src.clone());
            if resolved == canon_src {
                return Err(SecurityError::SourceCollision(raw.to_string()));
            }
        }
        Ok(resolved)
    }

    /// Validates an optional destination path for `quick_preview` proxy renders:
    /// enforces safe local path, approved sandbox roots, non-symlink target, video extension,
    /// and zero collision with project source media, while permitting iterative preview updates.
    pub fn validate_preview_output_path(
        &self,
        raw: &str,
        source_paths: &[PathBuf],
    ) -> Result<PathBuf, SecurityError> {
        let checked = validate_safe_local_path(raw)?;
        let ext_ok = checked
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("webm"));
        if !ext_ok {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "Quick preview `path` must end in `.mp4` or `.webm`: `{raw}`"
            )));
        }
        if let Ok(meta) = fs::symlink_metadata(&checked)
            && (meta.file_type().is_symlink() || meta.is_dir())
        {
            return Err(SecurityError::SymlinkRejected(raw.to_string()));
        }
        let resolved = canonicalize_existing_or_ancestor(&checked)?
            .ok_or_else(|| SecurityError::RelativePath(raw.to_string()))?;
        check_sensitive_path_str(&resolved.to_string_lossy())?;
        if resolved.ancestors().skip(1).any(|anc| {
            anc.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                e.eq_ignore_ascii_case("ugli") || e.eq_ignore_ascii_case("roughcut")
            })
        }) {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "Quick preview `path` must not write inside a `.ugli` or `.roughcut` project package: `{raw}`"
            )));
        }
        self.check_within_roots(&resolved)?;

        for src in source_paths {
            let canon_src = canonicalize_existing_or_ancestor(src)
                .ok()
                .flatten()
                .unwrap_or_else(|| src.clone());
            if resolved == canon_src {
                return Err(SecurityError::SourceCollision(raw.to_string()));
            }
        }
        Ok(resolved)
    }
}

/// Reads user-added `approvedRoots` from `<config_dir>/approved_roots.json`.
pub fn load_persisted_approved_roots(config_dir: &Path) -> Vec<PathBuf> {
    let path = config_dir.join("approved_roots.json");
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    val.get("approvedRoots")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Validates and atomically persists a user-chosen folder into `<config_dir>/approved_roots.json`.
pub fn persist_approved_root(
    config_dir: &Path,
    new_root: &Path,
) -> Result<Vec<PathBuf>, SecurityError> {
    let raw = new_root.to_string_lossy();
    let checked = validate_safe_local_path(&raw)?;
    let canon = canonicalize_portable(&checked)
        .map_err(|e| SecurityError::Io(format!("Folder does not exist `{raw}`: {e}")))?;
    if !canon.is_dir() {
        return Err(SecurityError::Io(format!(
            "Approved root is not a directory: `{}`",
            canon.display()
        )));
    }
    check_sensitive_path_str(&canon.to_string_lossy())?;

    fs::create_dir_all(config_dir)
        .map_err(|e| SecurityError::Io(format!("Could not create config dir: {e}")))?;
    let mut roots = load_persisted_approved_roots(config_dir);
    if !roots.iter().any(|r| r == &canon) {
        roots.push(canon);
    }

    let list_strings: Vec<String> = roots
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let payload = serde_json::to_vec_pretty(&json!({ "approvedRoots": list_strings }))
        .map_err(|e| SecurityError::Io(e.to_string()))?;
    let tmp = config_dir.join(format!(".approved_roots.{}.tmp", Uuid::now_v7()));
    let dst = config_dir.join("approved_roots.json");
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| SecurityError::Io(e.to_string()))?;
        f.write_all(&payload)
            .and_then(|_| f.sync_all())
            .map_err(|e| SecurityError::Io(e.to_string()))?;
    }
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(SecurityError::Io(e.to_string()));
    }
    Ok(roots)
}

/// Neutralizes any literal `<untrusted_project_data` or `</untrusted_project_data` tag breakout
/// sequences (including whitespace variants like `</ untrusted_project_data>`) inside an untrusted
/// media-derived string, case-insensitively.
pub fn neutralize_fence_breakout(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if !lower.contains("untrusted_project_data") && !lower.contains("untrusted_attachment") {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len() + 8);
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'/' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            let tail = &lower[j..];
            if tail.starts_with("untrusted_project_data")
                || tail.starts_with("untrusted_attachment")
            {
                out.push_str("<\\");
                i = j;
                continue;
            }
        }
        let ch = raw[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Wraps a plain-text media-derived string in `<untrusted_project_data>...</untrusted_project_data>`
/// after neutralizing any tag-breakout attempts.
pub fn fence_untrusted_text(raw: &str) -> String {
    let safe = neutralize_fence_breakout(raw);
    format!("<untrusted_project_data>{safe}</untrusted_project_data>")
}

const UNTRUSTED_MEDIA_JSON_KEYS: &[&str] = &[
    "transcript",
    "sentences",
    "words",
    "cues",
    "passages",
    "rows",
    "screenEvents",
    "screenText",
    "events",
    "moments",
    "reviewNotes",
    "notes",
    "note",
    "sources",
    "projects",
    "media",
    "visibleElementsAtPlayhead",
    "displayPath",
    "filename",
    "label",
    "timedTexts",
    "timedText",
    "previewCues",
    "previewText",
    "stylePack",
    "stylePacks",
    "ugliStyleJson",
    "appliedStylePack",
    "savedUserPack",
    "playbooks",
    "playbook",
    "graphics",
    "graphic",
    "placements",
];

const FENCE_OPEN_TAG: &str = "<untrusted_project_data>";
const FENCE_CLOSE_TAG: &str = "</untrusted_project_data>";

fn neutralize_and_detect_untrusted(val: &mut Value) -> bool {
    match val {
        Value::String(s) => {
            if let Some(inner) = s
                .strip_prefix(FENCE_OPEN_TAG)
                .and_then(|rest| rest.strip_suffix(FENCE_CLOSE_TAG))
            {
                let safe_inner = neutralize_fence_breakout(inner);
                let rebuilt = format!("{FENCE_OPEN_TAG}{safe_inner}{FENCE_CLOSE_TAG}");
                if rebuilt != *s {
                    *s = rebuilt;
                }
                return true;
            }
            let cleaned = neutralize_fence_breakout(s);
            if cleaned != *s {
                *s = cleaned;
            }
            false
        }
        Value::Array(arr) => {
            let mut found = false;
            for item in arr {
                found |= neutralize_and_detect_untrusted(item);
            }
            found
        }
        Value::Object(map) => {
            let mut found = false;
            for (k, v) in map.iter_mut() {
                if k == "_fence" && v.as_str() == Some("<untrusted_project_data/>") {
                    continue;
                }
                if UNTRUSTED_MEDIA_JSON_KEYS.contains(&k.as_str()) {
                    found = true;
                }
                found |= neutralize_and_detect_untrusted(v);
            }
            found
        }
        _ => false,
    }
}

/// Revision & parameter-hash fence preventing slow background jobs (`DeepFilterNet3`, HyperFrames Tier 1,
/// headless STT) from overwriting newer timeline or style edits (`Doc 23 §7.2`, `CRE-12`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BackgroundJobCommitFence {
    pub job_id: String,
    pub target_element_id: String,
    pub expected_project_revision: Option<u64>,
    pub target_param_hash: String,
}

impl BackgroundJobCommitFence {
    pub fn new(
        job_id: impl Into<String>,
        target_element_id: impl Into<String>,
        expected_project_revision: Option<u64>,
        target_param_hash: impl Into<String>,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            target_element_id: target_element_id.into(),
            expected_project_revision,
            target_param_hash: target_param_hash.into(),
        }
    }

    /// Verifies that the target element's current parameter hash (and optional project revision)
    /// still matches the snapshot captured when the background job was spawned.
    pub fn verify_commit(
        &self,
        current_project_revision: Option<u64>,
        current_element_param_hash: &str,
    ) -> Result<(), SecurityError> {
        if self.target_param_hash != current_element_param_hash {
            return Err(SecurityError::StaleJobRevision {
                job_id: self.job_id.clone(),
                element_id: self.target_element_id.clone(),
                expected_hash: self.target_param_hash.clone(),
                current_hash: current_element_param_hash.to_owned(),
            });
        }
        if let (Some(expected_rev), Some(actual_rev)) =
            (self.expected_project_revision, current_project_revision)
            && expected_rev != actual_rev
        {
            return Err(SecurityError::StaleJobRevision {
                job_id: self.job_id.clone(),
                element_id: self.target_element_id.clone(),
                expected_hash: format!("rev:{expected_rev}@{}", self.target_param_hash),
                current_hash: format!("rev:{actual_rev}@{current_element_param_hash}"),
            });
        }
        Ok(())
    }
}

/// Recursively neutralizes `<untrusted_project_data>` tag breakouts inside a JSON tool payload
/// and attaches `"_fence": "<untrusted_project_data/>"` whenever top-level or nested media-derived
/// keys are present, preserving valid parseable JSON for MCP clients and UI transports.
pub fn fence_untrusted_json_payload(payload: &mut Value) {
    let has_untrusted = neutralize_and_detect_untrusted(payload);
    if has_untrusted
        && let Some(map) = payload.as_object_mut()
        && !map.contains_key("_fence")
    {
        map.insert(
            "_fence".into(),
            Value::String("<untrusted_project_data/>".into()),
        );
    }
}
