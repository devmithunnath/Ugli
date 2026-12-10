//! Signed Offline Graphics Runtime Pack & Core Creative Pack Bootstrapper,
//! Health Doctor & Uninstaller (`LITE-19` & `GFX-12`).
//!
//! Security & Integrity Model (`docs/ugli-lite/14-implementation-tickets.md` `LITE-19`,
//! `docs/ugli-lite/19-graphics-poc-benchmarks-and-tickets.md` `GFX-12`):
//! 1. **Ed25519 + SHA-256 Cryptographic Verification (`ring::signature::ED25519`):**
//!    - Every runtime pack manifest signs the canonical message
//!      `ugli-pack-v1\n<pack_id>\n<version>\n<target_triple>\n<archive_sha256>` with a 32-byte
//!      Ed25519 keypair and verifies the archive's SHA-256 before unpacking a single byte.
//!    - Every extracted file is verified against its per-file SHA-256 in `manifest.files`.
//! 2. **Zero Tar-Slip / Symlink / Device Node Extraction:**
//!    - Pure-Rust `.tar.gz` (`flate2::read::GzDecoder`) & `.tar.zst` (via local `zstd -dc` when present)
//!      reader rejects absolute paths, `..` parent traversal, symlinks, hardlinks, FIFOs, and block/char
//!      devices, enforcing a bounded `512 MiB` uncompressed byte ceiling.
//! 3. **Atomic Staging & Exclusive `.install.lock`:**
//!    - Unpacks into `.staging-<uuid>` under an exclusive `fs2::FileExt` lock, writes
//!      `PACK_VERIFIED.json`, and atomically swaps into `<app_data_dir>/GraphicsRuntime/v1` or
//!      `<app_data_dir>/packs/creative`.
//! 4. **Safe Non-Destructive Uninstaller:**
//!    - Removes managed runtime/cache folders (`GraphicsRuntime`, optional `cache_dir` / `packs`)
//!      while strictly refusing to touch `projects_dir` or `exports_dir`.

use super::{
    adapter::{EngineStatus, ffmpeg_supports_libvpx_vp9},
    hyperframes::{
        CHROME_HEADLESS_SHELL_PINNED_VERSION, HYPERFRAMES_PINNED_VERSION, HyperFramesCliAdapter,
    },
    sandbox::{SandboxCapability, cached_sandbox_capability},
};
use crate::{
    audio::voice_isolation::{is_dfn3_dir_complete, resolve_dfn3_model_dir},
    catalog::CreativeCatalog,
    media::locate::MediaTools,
    settings::{
        agents::{HostOsKind, McpClientTarget, is_lite_mcp_client_registered_at},
        paths::{OsPaths, canonicalize_portable, normalize_display_path},
    },
    tools::security::SandboxPolicy,
};
use flate2::read::GzDecoder;
use fs2::FileExt;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

pub const GRAPHICS_RUNTIME_PACK_ID: &str = "ugli-graphics-runtime-v1";
pub const CORE_CREATIVE_PACK_ID: &str = "ugli-core-creative-v1";
pub const PINNED_NODE_RUNTIME_VERSION: &str = "22.19.0";
pub const MAX_RUNTIME_ARCHIVE_BYTES: u64 = 320 * 1024 * 1024;
pub const MAX_RUNTIME_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_RUNTIME_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// GitHub Releases distribution endpoint for signed Ugli Core
/// `GraphicsRuntime/v1` packs.
pub const DEFAULT_GRAPHICS_RUNTIME_PACK_BASE_URL: &str =
    "https://github.com/devmithunnath/Ugli/releases/download/graphics-runtime-v1";

/// Default compiled Ugli Core Release v1 Ed25519 verifying public key (32 bytes = 64 hex chars).
pub const UGLI_RELEASE_ED25519_PUBKEY_HEX: &str =
    "ec95bef04dab32d683f6c36d8028ffebbb1aaa9e78d58100b0436e2b4c88df3b";

/// Returns `true` unless the environment explicitly disables automatic remote runtime pack downloads
/// (for example in air-gapped CI via `UGLI_DISABLE_REMOTE_PACK_DOWNLOAD=1`).
pub fn remote_pack_auto_download_enabled() -> bool {
    !std::env::var("UGLI_DISABLE_REMOTE_PACK_DOWNLOAD")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Supported 5 OS/CPU distribution targets for Ugli Core (`LITE-19`, `LITE-20`, `GFX-12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeTargetTriple {
    #[serde(rename = "darwin-arm64")]
    DarwinArm64,
    #[serde(rename = "darwin-x64")]
    DarwinX64,
    #[serde(rename = "win32-x64")]
    Win32X64,
    #[serde(rename = "linux-x64")]
    LinuxX64,
    #[serde(rename = "linux-arm64")]
    LinuxArm64,
}

impl RuntimeTargetTriple {
    pub const ALL: [Self; 5] = [
        Self::DarwinArm64,
        Self::DarwinX64,
        Self::Win32X64,
        Self::LinuxX64,
        Self::LinuxArm64,
    ];

    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Some(Self::DarwinArm64),
            ("macos", "x86_64") => Some(Self::DarwinX64),
            ("windows", "x86_64") => Some(Self::Win32X64),
            ("linux", "x86_64") => Some(Self::LinuxX64),
            ("linux", "aarch64") => Some(Self::LinuxArm64),
            _ => None,
        }
    }

    pub fn as_slug(self) -> &'static str {
        match self {
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
            Self::Win32X64 => "win32-x64",
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
        }
    }

    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "darwin-arm64" | "mac-arm64" | "aarch64-apple-darwin" => Some(Self::DarwinArm64),
            "darwin-x64" | "mac-x64" | "x86_64-apple-darwin" => Some(Self::DarwinX64),
            "win32-x64" | "win-x64" | "x86_64-pc-windows-msvc" => Some(Self::Win32X64),
            "linux-x64" | "x86_64-unknown-linux-gnu" => Some(Self::LinuxX64),
            "linux-arm64" | "aarch64-unknown-linux-gnu" => Some(Self::LinuxArm64),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedRuntimeVersions {
    pub node: String,
    pub hyperframes_cli: String,
    pub chrome_headless_shell: String,
}

impl Default for PinnedRuntimeVersions {
    fn default() -> Self {
        Self {
            node: PINNED_NODE_RUNTIME_VERSION.into(),
            hyperframes_cli: HYPERFRAMES_PINNED_VERSION.into(),
            chrome_headless_shell: CHROME_HEADLESS_SHELL_PINNED_VERSION.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackFileDigest {
    pub rel_path: String,
    pub sha256: String,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePackManifest {
    pub schema_version: u32,
    pub pack_id: String,
    pub version: String,
    pub target_triple: String,
    pub archive_file_name: String,
    pub archive_sha256: String,
    pub ed25519_signature_hex: String,
    #[serde(default)]
    pub pinned_versions: PinnedRuntimeVersions,
    pub files: Vec<PackFileDigest>,
}

impl RuntimePackManifest {
    /// Canonical domain-separated signing payload covered by `ed25519_signature_hex`.
    pub fn canonical_signing_message(&self) -> Vec<u8> {
        let mut lines = Vec::with_capacity(6 + self.files.len());
        lines.push("ugli-pack-v1".to_string());
        lines.push(self.pack_id.trim().to_string());
        lines.push(self.version.trim().to_string());
        lines.push(self.target_triple.trim().to_ascii_lowercase());
        lines.push(self.archive_sha256.trim().to_ascii_lowercase());
        let mut sorted_files = self.files.clone();
        sorted_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        for f in sorted_files {
            lines.push(format!(
                "{}:{}:{}",
                f.rel_path.trim(),
                f.sha256.trim().to_ascii_lowercase(),
                if f.executable { "x" } else { "r" }
            ));
        }
        lines.join("\n").into_bytes()
    }

    /// Signs this manifest in-place using a deterministic 32-byte Ed25519 seed and returns the 32-byte verifying public key.
    pub fn sign_with_ed25519_seed(&mut self, seed_32: &[u8; 32]) -> Result<[u8; 32], String> {
        let kp = Ed25519KeyPair::from_seed_unchecked(seed_32)
            .map_err(|e| format!("Invalid Ed25519 seed: {e}"))?;
        let msg = self.canonical_signing_message();
        let sig = kp.sign(&msg);
        self.ed25519_signature_hex = encode_hex(sig.as_ref());
        let mut pubkey = [0u8; 32];
        pubkey.copy_from_slice(kp.public_key().as_ref());
        Ok(pubkey)
    }

    /// Verifies `ed25519_signature_hex` against `trusted_pubkey` (or `UGLI_RELEASE_ED25519_PUBKEY_HEX`).
    pub fn verify_signature(
        &self,
        trusted_pubkey_override: Option<&[u8; 32]>,
    ) -> Result<(), String> {
        let default_pk = decode_hex_fixed::<32>(UGLI_RELEASE_ED25519_PUBKEY_HEX)
            .map_err(|e| format!("Invalid compiled release Ed25519 public key: {e}"))?;
        let pk_bytes = trusted_pubkey_override.unwrap_or(&default_pk);
        let sig_bytes = decode_hex_fixed::<64>(self.ed25519_signature_hex.trim())
            .map_err(|e| format!("Invalid Ed25519 signature hex: {e}"))?;
        let msg = self.canonical_signing_message();
        UnparsedPublicKey::new(&ED25519, pk_bytes)
            .verify(&msg, &sig_bytes)
            .map_err(|_| {
                format!(
                    "Runtime pack `{}` failed Ed25519 cryptographic signature verification.",
                    self.pack_id
                )
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPackReceipt {
    pub pack_id: String,
    pub version: String,
    pub target_triple: String,
    pub archive_sha256: String,
    pub install_dir: PathBuf,
    pub verified_file_count: usize,
    pub installed_at: String,
}

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn decode_hex_fixed<const N: usize>(hex_str: &str) -> Result<[u8; N], String> {
    let trimmed = hex_str.trim();
    if trimmed.len() != N * 2 {
        return Err(format!(
            "Expected {} hex chars, got {}",
            N * 2,
            trimmed.len()
        ));
    }
    let mut out = [0u8; N];
    for (i, chunk) in trimmed.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(chunk).map_err(|_| "Non-ASCII hex byte".to_string())?;
        out[i] = u8::from_str_radix(s, 16).map_err(|_| format!("Invalid hex byte `{s}`"))?;
    }
    Ok(out)
}

fn validate_safe_pack_rel_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return Err(format!(
            "Archive entry `{raw}` contains forbidden path characters."
        ));
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!("Archive entry `{raw}` must be relative."));
    }
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    return Err(format!("Invalid path segment in `{raw}`."));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "Path traversal (`..` or root prefix) rejected in archive entry `{raw}`."
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("Empty normalized archive path `{raw}`."));
    }
    Ok(clean)
}

fn decompress_pack_tar_bytes(archive_path: &Path, archive_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let name_lower = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name_lower.ends_with(".tar.zst") || name_lower.ends_with(".tzst") {
        let mut child = Command::new("zstd")
            .args(["-dc", "--no-progress"])
            .arg(archive_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "Cannot decompress `{}`: `zstd` CLI unavailable ({e}); provide `.tar.gz` archive instead.",
                    archive_path.display()
                )
            })?;
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            stdout
                .take(MAX_RUNTIME_UNCOMPRESSED_BYTES + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("Failed reading `zstd -dc` stream: {e}"))?;
        }
        let status = child
            .wait()
            .map_err(|e| format!("Failed waiting on `zstd`: {e}"))?;
        if !status.success() {
            return Err("`zstd -dc` returned a non-zero exit code.".into());
        }
        if out.len() as u64 > MAX_RUNTIME_UNCOMPRESSED_BYTES {
            return Err("Uncompressed `.tar.zst` payload exceeds 512 MiB cap.".into());
        }
        Ok(out)
    } else if name_lower.ends_with(".tar") {
        if archive_bytes.len() as u64 > MAX_RUNTIME_UNCOMPRESSED_BYTES {
            return Err("Uncompressed `.tar` payload exceeds 512 MiB cap.".into());
        }
        Ok(archive_bytes.to_vec())
    } else {
        let decoder = GzDecoder::new(archive_bytes);
        let mut out = Vec::new();
        decoder
            .take(MAX_RUNTIME_UNCOMPRESSED_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("Gzip decompression failed: {e}"))?;
        if out.len() as u64 > MAX_RUNTIME_UNCOMPRESSED_BYTES {
            return Err("Uncompressed `.tar.gz` payload exceeds 512 MiB cap.".into());
        }
        Ok(out)
    }
}

/// Safe pure-Rust USTAR/POSIX tar extractor rejecting symlinks, hardlinks, device nodes,
/// duplicate entries, and tar-slip, returning the normalized set of extracted regular files.
fn extract_safe_ustar_to_dir(
    tar_bytes: &[u8],
    staging_dir: &Path,
) -> Result<BTreeSet<PathBuf>, String> {
    let mut pos = 0usize;
    let mut pending_pax_path: Option<String> = None;
    let mut pending_gnu_longlink: Option<String> = None;
    let mut extracted_files: BTreeSet<PathBuf> = BTreeSet::new();

    while pos + 512 <= tar_bytes.len() {
        let hdr = &tar_bytes[pos..pos + 512];
        pos += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_part = std::str::from_utf8(&hdr[0..100])
            .map_err(|_| "Non-UTF8 tar header filename".to_string())?
            .trim_end_matches('\0')
            .trim();
        let prefix_part = std::str::from_utf8(&hdr[345..500])
            .unwrap_or("")
            .trim_end_matches('\0')
            .trim();
        let size_octal = std::str::from_utf8(&hdr[124..136])
            .map_err(|_| "Non-ASCII tar size field".to_string())?
            .trim_matches(|c: char| c == '\0' || c == ' ');
        let entry_size = if size_octal.is_empty() {
            0usize
        } else {
            usize::from_str_radix(size_octal, 8)
                .map_err(|_| format!("Invalid octal tar entry size `{size_octal}`"))?
        };
        if pos.saturating_add(entry_size) > tar_bytes.len() {
            return Err("Truncated tar archive entry.".into());
        }
        let payload = &tar_bytes[pos..pos + entry_size];
        let padded = entry_size.div_ceil(512) * 512;
        pos = pos.saturating_add(padded);

        let typeflag = hdr[156];
        match typeflag {
            // PAX extended header (`x`) / global (`g`)
            b'x' => {
                if let Ok(txt) = std::str::from_utf8(payload) {
                    for line in txt.lines() {
                        if let Some((_len, rest)) = line.split_once(' ')
                            && let Some(p) = rest.strip_prefix("path=")
                        {
                            pending_pax_path = Some(p.to_string());
                        }
                    }
                }
                continue;
            }
            b'g' => continue,
            // GNU LongLink (`L`)
            b'L' => {
                let s = std::str::from_utf8(payload)
                    .map_err(|_| "Non-UTF8 GNU LongLink".to_string())?
                    .trim_end_matches('\0')
                    .to_string();
                pending_gnu_longlink = Some(s);
                continue;
            }
            // Directory (`5`)
            b'5' => {
                let raw_path = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longlink.take())
                    .unwrap_or_else(|| join_ustar_prefix_name(prefix_part, name_part));
                let trimmed = raw_path.trim().trim_matches('/');
                if !trimmed.is_empty() && trimmed != "." {
                    let clean_rel = validate_safe_pack_rel_path(trimmed)?;
                    fs::create_dir_all(staging_dir.join(clean_rel))
                        .map_err(|e| format!("Failed creating tar subdirectory: {e}"))?;
                }
            }
            // Regular file (`0` or NUL)
            b'0' | 0 => {
                let raw_path = pending_pax_path
                    .take()
                    .or_else(|| pending_gnu_longlink.take())
                    .unwrap_or_else(|| join_ustar_prefix_name(prefix_part, name_part));
                let clean_rel = validate_safe_pack_rel_path(&raw_path)?;
                if !extracted_files.insert(clean_rel.clone()) {
                    return Err(format!(
                        "Duplicate tar file entry `{}` rejected.",
                        clean_rel.to_string_lossy()
                    ));
                }
                let out_path = staging_dir.join(&clean_rel);
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed creating parent dir: {e}"))?;
                }
                let mut f = File::create(&out_path).map_err(|e| {
                    format!("Failed writing `{}`: {e}", clean_rel.to_string_lossy())
                })?;
                f.write_all(payload).map_err(|e| {
                    format!("Failed flushing `{}`: {e}", clean_rel.to_string_lossy())
                })?;
            }
            // Reject symlinks (`2`), hardlinks (`1`), character/block devices (`3`/`4`), FIFOs (`6`)
            other => {
                return Err(format!(
                    "Forbidden tar entry typeflag `{}` (`0x{other:02x}`) for `{name_part}` (symlinks, hardlinks, and device nodes are prohibited).",
                    other as char
                ));
            }
        }
    }
    Ok(extracted_files)
}

fn join_ustar_prefix_name(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", prefix.trim_end_matches('/'), name)
    }
}

/// Installs an Ed25519 + SHA-256 verified runtime/creative pack archive (`manifest` + `archive_path`)
/// atomically into `dest_dir`.
pub fn install_signed_runtime_pack(
    manifest: &RuntimePackManifest,
    archive_path: &Path,
    dest_dir: &Path,
    trusted_pubkey_override: Option<&[u8; 32]>,
) -> Result<InstalledPackReceipt, String> {
    if manifest.schema_version != 1 {
        return Err(format!(
            "Unsupported runtime pack manifest schemaVersion `{}`.",
            manifest.schema_version
        ));
    }
    let exp_sha = manifest.archive_sha256.trim();
    if exp_sha.len() != 64 || !exp_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Manifest `archiveSha256` must be 64 hexadecimal characters.".into());
    }
    if manifest.files.is_empty() {
        return Err("Manifest `files` list must not be empty.".into());
    }

    // 1. Verify Ed25519 signature over canonical manifest + per-file SHA-256 table BEFORE reading archive
    manifest.verify_signature(trusted_pubkey_override)?;

    let parent_dir = dest_dir
        .parent()
        .ok_or_else(|| format!("Invalid install destination `{}`.", dest_dir.display()))?;
    fs::create_dir_all(parent_dir).map_err(|e| {
        format!(
            "Failed creating parent directory `{}`: {e}",
            parent_dir.display()
        )
    })?;

    let lock_path = parent_dir.join(format!(
        ".{}.install.lock",
        dest_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("pack")
    ));
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("Failed opening install lock `{}`: {e}", lock_path.display()))?;
    lock_file
        .lock_exclusive()
        .map_err(|e| format!("Failed acquiring install lock: {e}"))?;

    let result = (|| -> Result<InstalledPackReceipt, String> {
        // 2. Read bounded archive bytes & verify SHA-256
        let mut archive_bytes = Vec::new();
        File::open(archive_path)
            .map_err(|e| format!("Failed opening archive `{}`: {e}", archive_path.display()))?
            .take(MAX_RUNTIME_ARCHIVE_BYTES + 1)
            .read_to_end(&mut archive_bytes)
            .map_err(|e| format!("Failed reading archive `{}`: {e}", archive_path.display()))?;
        if archive_bytes.len() as u64 > MAX_RUNTIME_ARCHIVE_BYTES {
            return Err(format!(
                "Archive `{}` exceeds {} MiB maximum size.",
                archive_path.display(),
                MAX_RUNTIME_ARCHIVE_BYTES / (1024 * 1024)
            ));
        }

        let actual_sha = format!("{:x}", Sha256::digest(&archive_bytes));
        if !actual_sha.eq_ignore_ascii_case(exp_sha) {
            return Err(format!(
                "Archive SHA-256 mismatch for `{}`: expected {exp_sha}, got {actual_sha}",
                manifest.pack_id
            ));
        }

        // 3. Decompress & extract into isolated `.staging-<uuid>` sibling directory
        let tar_bytes = decompress_pack_tar_bytes(archive_path, &archive_bytes)?;
        let staging_dir =
            parent_dir.join(format!(".staging-{}-{}", manifest.pack_id, Uuid::now_v7()));
        fs::create_dir_all(&staging_dir)
            .map_err(|e| format!("Failed creating staging dir: {e}"))?;

        let verify_res = (|| -> Result<InstalledPackReceipt, String> {
            let extracted_files = extract_safe_ustar_to_dir(&tar_bytes, &staging_dir)?;

            // 4. Enforce exact 1:1 file-set bijection & verify every declared file's SHA-256
            let mut manifest_files: BTreeSet<PathBuf> = BTreeSet::new();
            for entry in &manifest.files {
                let clean_rel = validate_safe_pack_rel_path(&entry.rel_path)?;
                if !manifest_files.insert(clean_rel.clone()) {
                    return Err(format!(
                        "Duplicate manifest file entry `{}` rejected.",
                        entry.rel_path
                    ));
                }
                let extracted_path = staging_dir.join(&clean_rel);
                let bytes = fs::read(&extracted_path).map_err(|_| {
                    format!(
                        "Manifest file `{}` missing from extracted archive.",
                        entry.rel_path
                    )
                })?;
                let file_sha = format!("{:x}", Sha256::digest(&bytes));
                if !file_sha.eq_ignore_ascii_case(entry.sha256.trim()) {
                    return Err(format!(
                        "SHA-256 mismatch for extracted file `{}`: expected {}, got {file_sha}",
                        entry.rel_path, entry.sha256
                    ));
                }
                #[cfg(unix)]
                if entry.executable {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&extracted_path, fs::Permissions::from_mode(0o755))
                        .map_err(|e| format!("Failed setting +x on `{}`: {e}", entry.rel_path))?;
                }
            }
            if let Some(undeclared) = extracted_files.difference(&manifest_files).next() {
                return Err(format!(
                    "Archive contains undeclared file `{}` not listed in signed manifest.",
                    undeclared.to_string_lossy()
                ));
            }

            let receipt = InstalledPackReceipt {
                pack_id: manifest.pack_id.clone(),
                version: manifest.version.clone(),
                target_triple: manifest.target_triple.clone(),
                archive_sha256: actual_sha,
                install_dir: dest_dir.to_path_buf(),
                verified_file_count: manifest.files.len(),
                installed_at: chrono::Utc::now().to_rfc3339(),
            };
            let receipt_bytes = serde_json::to_vec_pretty(&receipt)
                .map_err(|e| format!("Failed serializing PACK_VERIFIED.json: {e}"))?;
            fs::write(staging_dir.join("PACK_VERIFIED.json"), receipt_bytes)
                .map_err(|e| format!("Failed writing PACK_VERIFIED.json: {e}"))?;

            // 5. Atomic swap into `dest_dir` (preserving rollback backup on failure)
            let old_backup =
                parent_dir.join(format!(".old-{}-{}", manifest.pack_id, Uuid::now_v7()));
            if dest_dir.exists() {
                fs::rename(dest_dir, &old_backup)
                    .map_err(|e| format!("Failed rotating previous runtime dir: {e}"))?;
            }
            if let Err(e) = fs::rename(&staging_dir, dest_dir) {
                if old_backup.exists() {
                    let _ = fs::rename(&old_backup, dest_dir);
                }
                return Err(format!("Failed committing staged runtime dir: {e}"));
            }
            if old_backup.exists() {
                let _ = fs::remove_dir_all(&old_backup);
            }
            Ok(receipt)
        })();

        if verify_res.is_err() && staging_dir.exists() {
            let _ = fs::remove_dir_all(&staging_dir);
        }
        verify_res
    })();

    let _ = lock_file.unlock();
    result
}

/// Installs a Graphics Runtime Pack from a local mirror directory (`manifest.json` + archive file)
/// or an explicit `manifest.json` path into `dest_runtime_dir` (defaults to `HyperFramesCliAdapter::default_managed_runtime_dir()`).
pub fn install_graphics_runtime_from_local(
    source_dir_or_manifest: &Path,
    dest_runtime_dir: Option<&Path>,
    trusted_pubkey_override: Option<&[u8; 32]>,
) -> Result<InstalledPackReceipt, String> {
    let manifest_path = if source_dir_or_manifest.is_dir() {
        source_dir_or_manifest.join("manifest.json")
    } else {
        source_dir_or_manifest.to_path_buf()
    };
    let manifest_bytes = fs::read(&manifest_path).map_err(|e| {
        format!(
            "Could not read Graphics Runtime manifest `{}`: {e}",
            manifest_path.display()
        )
    })?;
    let manifest: RuntimePackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("Invalid Graphics Runtime manifest JSON: {e}"))?;
    if let Some(current_target) = RuntimeTargetTriple::current()
        && manifest.target_triple != "any"
        && RuntimeTargetTriple::from_slug(&manifest.target_triple) != Some(current_target)
    {
        return Err(format!(
            "Graphics Runtime Pack target `{}` does not match host platform `{}`.",
            manifest.target_triple,
            current_target.as_slug()
        ));
    }
    let archive_dir = manifest_path
        .parent()
        .ok_or_else(|| "Manifest path has no parent directory.".to_string())?;
    let safe_archive_rel = validate_safe_pack_rel_path(&manifest.archive_file_name)?;
    let archive_path = archive_dir.join(safe_archive_rel);
    let default_dest = HyperFramesCliAdapter::default_managed_runtime_dir();
    let target_dir = dest_runtime_dir.unwrap_or(&default_dest);
    install_signed_runtime_pack(
        &manifest,
        &archive_path,
        target_dir,
        trusted_pubkey_override,
    )
}

fn validate_remote_pack_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("Invalid Graphics Runtime base URL `{trimmed}`: {e}"))?;
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    match parsed.scheme() {
        "https" => Ok(trimmed.to_owned()),
        "http" if is_loopback => Ok(trimmed.to_owned()),
        other => Err(format!(
            "Refusing non-HTTPS Graphics Runtime base URL scheme `{other}` for host `{host}`."
        )),
    }
}

/// Downloads, cryptographically verifies (Ed25519 + SHA-256), and atomically installs the
/// host-matching `GraphicsRuntime/v1` pack from GitHub Releases (or `UGLI_GRAPHICS_RUNTIME_URL`).
///
/// Security & reliability guarantees (`LITE-21a`):
/// 1. Enforces HTTPS (allowing `http://127.0.0.1` only for loopback tests).
///
/// Live progress snapshot reported while downloading, verifying, and extracting the signed
/// Motion Graphics Runtime (`GraphicsRuntime/v1`) pack (`LITE-28`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicsInstallProgress {
    /// One of `"idle" | "fetching_manifest" | "downloading" | "verifying" | "extracting" | "ready" | "error"`.
    pub state: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub percent: u8,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl GraphicsInstallProgress {
    pub fn idle() -> Self {
        Self {
            state: "idle".into(),
            bytes_downloaded: 0,
            total_bytes: 0,
            percent: 0,
            message: String::new(),
            error: None,
        }
    }

    pub fn is_in_flight(&self) -> bool {
        matches!(
            self.state.as_str(),
            "fetching_manifest" | "downloading" | "verifying" | "extracting"
        )
    }
}

fn format_mb_label(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// 2. Verifies the Ed25519 signature over `manifest.json` **before** downloading a single archive byte.
/// 3. Streams the archive into `<cache_dir>/packs/<archive>.part` with HTTP `Range` resume support,
///    enforcing `MAX_RUNTIME_ARCHIVE_BYTES`, then delegates to `install_signed_runtime_pack` for
///    full archive + per-file SHA-256 verification and atomic swap into `GraphicsRuntime/v1`.
pub fn install_graphics_runtime_from_remote(
    base_url_override: Option<&str>,
    dest_runtime_dir: Option<&Path>,
    trusted_pubkey_override: Option<&[u8; 32]>,
) -> Result<InstalledPackReceipt, String> {
    install_graphics_runtime_from_remote_in(
        base_url_override,
        dest_runtime_dir,
        None,
        trusted_pubkey_override,
    )
}

/// Same as [`install_graphics_runtime_from_remote`] with an explicit cache directory override
/// (used by isolated integration tests to verify `Range` resume & `.part` cleanup).
pub fn install_graphics_runtime_from_remote_in(
    base_url_override: Option<&str>,
    dest_runtime_dir: Option<&Path>,
    cache_packs_dir_override: Option<&Path>,
    trusted_pubkey_override: Option<&[u8; 32]>,
) -> Result<InstalledPackReceipt, String> {
    install_graphics_runtime_from_remote_with_progress(
        base_url_override,
        dest_runtime_dir,
        cache_packs_dir_override,
        trusted_pubkey_override,
        &|_| {},
    )
}

/// Same as [`install_graphics_runtime_from_remote_in`], invoking `on_progress` with real-time
/// stage, byte count, and percentage snapshots so the Setup Wizard UI can render a live progress
/// bar (`LITE-28`).
pub fn install_graphics_runtime_from_remote_with_progress(
    base_url_override: Option<&str>,
    dest_runtime_dir: Option<&Path>,
    cache_packs_dir_override: Option<&Path>,
    trusted_pubkey_override: Option<&[u8; 32]>,
    on_progress: &dyn Fn(GraphicsInstallProgress),
) -> Result<InstalledPackReceipt, String> {
    let emit = |state: &str,
                bytes: u64,
                total: u64,
                percent: u8,
                message: String,
                error: Option<String>| {
        on_progress(GraphicsInstallProgress {
            state: state.into(),
            bytes_downloaded: bytes,
            total_bytes: total,
            percent,
            message,
            error,
        });
    };
    emit(
        "fetching_manifest",
        0,
        0,
        2,
        "Fetching signed runtime manifest…".into(),
        None,
    );
    let result = install_graphics_runtime_from_remote_inner(
        base_url_override,
        dest_runtime_dir,
        cache_packs_dir_override,
        trusted_pubkey_override,
        on_progress,
    );
    match &result {
        Ok(_) => emit(
            "ready",
            0,
            0,
            100,
            "Motion Graphics Runtime installed & verified!".into(),
            None,
        ),
        Err(err) => emit(
            "error",
            0,
            0,
            0,
            format!("Download failed: {err}"),
            Some(err.clone()),
        ),
    }
    result
}

fn install_graphics_runtime_from_remote_inner(
    base_url_override: Option<&str>,
    dest_runtime_dir: Option<&Path>,
    cache_packs_dir_override: Option<&Path>,
    trusted_pubkey_override: Option<&[u8; 32]>,
    on_progress: &dyn Fn(GraphicsInstallProgress),
) -> Result<InstalledPackReceipt, String> {
    let current_target = RuntimeTargetTriple::current().ok_or_else(|| {
        format!(
            "Unsupported host platform `{}/{}` for prebuilt Graphics Runtime Pack.",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let env_override = std::env::var("UGLI_GRAPHICS_RUNTIME_URL")
        .or_else(|_| std::env::var("UGLI_GRAPHICS_PACK_BASE_URL"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let raw_base = base_url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(env_override.as_deref())
        .unwrap_or(DEFAULT_GRAPHICS_RUNTIME_PACK_BASE_URL);
    let base_url = validate_remote_pack_base_url(raw_base)?;
    let target_slug = current_target.as_slug();

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_secs(600))
        .user_agent(concat!("ugli-mcp/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("Could not initialize HTTPS client for runtime download: {e}"))?;

    // 1. Fetch & verify Ed25519-signed `manifest.json` BEFORE downloading any archive bytes
    let release_assets =
        base_url.starts_with("https://github.com/") && base_url.contains("/releases/download/");
    let manifest_url = if release_assets {
        format!("{base_url}/manifest-{target_slug}.json")
    } else {
        format!("{base_url}/{target_slug}/manifest.json")
    };
    let mut manifest_resp = client
        .get(&manifest_url)
        .send()
        .map_err(|e| format!("Failed fetching Graphics Runtime manifest `{manifest_url}`: {e}"))?;
    if !manifest_resp.status().is_success() {
        return Err(format!(
            "Graphics Runtime manifest `{manifest_url}` returned HTTP {}.",
            manifest_resp.status().as_u16()
        ));
    }
    let mut manifest_bytes = Vec::new();
    let mut limited_manifest = manifest_resp.by_ref().take(MAX_RUNTIME_MANIFEST_BYTES + 1);
    limited_manifest
        .read_to_end(&mut manifest_bytes)
        .map_err(|e| format!("Failed reading Graphics Runtime manifest body: {e}"))?;
    if manifest_bytes.len() as u64 > MAX_RUNTIME_MANIFEST_BYTES {
        return Err("Graphics Runtime manifest exceeds 16 MiB safety cap.".into());
    }
    let manifest: RuntimePackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("Invalid Graphics Runtime manifest JSON: {e}"))?;
    if manifest.target_triple != "any"
        && RuntimeTargetTriple::from_slug(&manifest.target_triple) != Some(current_target)
    {
        return Err(format!(
            "Remote Graphics Runtime Pack target `{}` does not match host platform `{target_slug}`.",
            manifest.target_triple
        ));
    }
    manifest.verify_signature(trusted_pubkey_override)?;

    let safe_archive_rel = validate_safe_pack_rel_path(&manifest.archive_file_name)?;
    let archive_name = safe_archive_rel
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Manifest archiveFileName must be a plain filename.".to_owned())?;
    let sha16: String = manifest
        .archive_sha256
        .trim()
        .to_ascii_lowercase()
        .chars()
        .take(16)
        .collect();
    let archive_url = if release_assets {
        format!("{base_url}/{archive_name}")
    } else {
        format!("{base_url}/{target_slug}/{archive_name}?sha={sha16}")
    };

    let cache_packs_dir = match cache_packs_dir_override {
        Some(dir) => dir.to_path_buf(),
        None => OsPaths::resolve()
            .map(|p| p.cache_dir.join("packs"))
            .unwrap_or_else(|| std::env::temp_dir().join("ugli-packs-cache")),
    };
    fs::create_dir_all(&cache_packs_dir).map_err(|e| {
        format!(
            "Failed creating pack download cache `{}`: {e}",
            cache_packs_dir.display()
        )
    })?;

    // Serialize concurrent on-demand downloads across parallel chats/processes so two
    // simultaneous HyperFrames renders never race on the `.part` file or download twice.
    let download_lock_path = cache_packs_dir.join(format!("{archive_name}.{sha16}.lock"));
    let download_lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&download_lock_path)
        .map_err(|e| format!("Failed opening pack download lock: {e}"))?;
    download_lock_file
        .lock_exclusive()
        .map_err(|e| format!("Failed acquiring pack download lock: {e}"))?;

    let default_dest = HyperFramesCliAdapter::default_managed_runtime_dir();
    let target_dir = dest_runtime_dir.unwrap_or(&default_dest);
    if let Ok(existing_bytes) = fs::read(target_dir.join("PACK_VERIFIED.json"))
        && let Ok(existing_receipt) =
            serde_json::from_slice::<InstalledPackReceipt>(&existing_bytes)
        && existing_receipt
            .archive_sha256
            .eq_ignore_ascii_case(manifest.archive_sha256.trim())
    {
        let _ = download_lock_file.unlock();
        return Ok(existing_receipt);
    }

    let part_path = cache_packs_dir.join(format!("{archive_name}.{sha16}.part"));

    // 2. Resumable streamed download with HTTP `Range` support (skip GET if cached `.part` already matches SHA-256)
    let mut existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if existing_len > MAX_RUNTIME_ARCHIVE_BYTES {
        let _ = fs::remove_file(&part_path);
        existing_len = 0;
    }

    let already_verified_part = existing_len > 0
        && crate::transcribe::parakeet::sha256_file_hex(&part_path)
            .ok()
            .is_some_and(|(got, _)| got.eq_ignore_ascii_case(manifest.archive_sha256.trim()));

    if !already_verified_part {
        let mut req = client.get(&archive_url);
        if existing_len > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={existing_len}-"));
        }
        let mut resp = req.send().map_err(|e| {
            format!("Failed downloading Graphics Runtime archive `{archive_url}`: {e}")
        })?;

        // If `.part` was oversized or server rejected Range (416), clean up and restart from byte 0
        if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let _ = fs::remove_file(&part_path);
            existing_len = 0;
            resp = client
                .get(&archive_url)
                .send()
                .map_err(|e| format!("Failed retrying Graphics Runtime download: {e}"))?;
        }

        let status = resp.status();
        let append_mode = status == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0;
        if !(status == reqwest::StatusCode::OK || append_mode) {
            let _ = download_lock_file.unlock();
            return Err(format!(
                "Graphics Runtime archive `{archive_url}` returned HTTP {}.",
                status.as_u16()
            ));
        }

        let mut out_file = if append_mode {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&part_path)
        } else {
            existing_len = 0;
            File::create(&part_path)
        }
        .map_err(|e| {
            format!(
                "Failed opening pack cache file `{}`: {e}",
                part_path.display()
            )
        })?;

        let expected_total_bytes = resp
            .content_length()
            .map(|rem| existing_len.saturating_add(rem))
            .unwrap_or(0);
        let initial_pct = existing_len
            .saturating_mul(88)
            .checked_div(expected_total_bytes)
            .map_or(5, |n| n.clamp(3, 88) as u8);
        on_progress(GraphicsInstallProgress {
            state: "downloading".into(),
            bytes_downloaded: existing_len,
            total_bytes: expected_total_bytes,
            percent: initial_pct,
            message: if expected_total_bytes > 0 {
                format!(
                    "Downloading Motion Graphics Runtime… {} / {} ({initial_pct}%)",
                    format_mb_label(existing_len),
                    format_mb_label(expected_total_bytes)
                )
            } else {
                "Downloading Motion Graphics Runtime…".into()
            },
            error: None,
        });

        let mut total_bytes = existing_len;
        let mut last_reported_bytes = existing_len;
        let mut last_reported_at = std::time::Instant::now();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| format!("Interrupted reading Graphics Runtime archive: {e}"))?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > MAX_RUNTIME_ARCHIVE_BYTES {
                drop(out_file);
                let _ = fs::remove_file(&part_path);
                let _ = download_lock_file.unlock();
                return Err(format!(
                    "Downloaded Graphics Runtime archive exceeded {} MiB safety cap.",
                    MAX_RUNTIME_ARCHIVE_BYTES / (1024 * 1024)
                ));
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| format!("Failed writing pack cache file: {e}"))?;
            if total_bytes.saturating_sub(last_reported_bytes) >= 256 * 1024
                || last_reported_at.elapsed() >= std::time::Duration::from_millis(120)
            {
                last_reported_bytes = total_bytes;
                last_reported_at = std::time::Instant::now();
                let pct = total_bytes
                    .saturating_mul(88)
                    .checked_div(expected_total_bytes)
                    .map_or(45, |n| n.clamp(3, 88) as u8);
                on_progress(GraphicsInstallProgress {
                    state: "downloading".into(),
                    bytes_downloaded: total_bytes,
                    total_bytes: expected_total_bytes,
                    percent: pct,
                    message: if expected_total_bytes > 0 {
                        format!(
                            "Downloading Motion Graphics Runtime… {} / {} ({pct}%)",
                            format_mb_label(total_bytes),
                            format_mb_label(expected_total_bytes)
                        )
                    } else {
                        format!(
                            "Downloading Motion Graphics Runtime… {}",
                            format_mb_label(total_bytes)
                        )
                    },
                    error: None,
                });
            }
        }
        out_file
            .sync_all()
            .map_err(|e| format!("Failed syncing pack cache file: {e}"))?;
        let final_total = expected_total_bytes.max(total_bytes);
        on_progress(GraphicsInstallProgress {
            state: "verifying".into(),
            bytes_downloaded: total_bytes,
            total_bytes: final_total,
            percent: 92,
            message: "Verifying Ed25519 signature, SHA-256 & extracting runtime…".into(),
            error: None,
        });
    } else {
        on_progress(GraphicsInstallProgress {
            state: "extracting".into(),
            bytes_downloaded: existing_len,
            total_bytes: existing_len,
            percent: 94,
            message: "Using verified cached archive — extracting runtime…".into(),
            error: None,
        });
    }

    // 3. Verify full archive SHA-256 + per-file SHA-256 + extract atomically into GraphicsRuntime/v1.
    // Remove `.part` unconditionally on both success and verification failure so corrupt partial
    // files can never wedge subsequent retries.
    let install_result =
        install_signed_runtime_pack(&manifest, &part_path, target_dir, trusted_pubkey_override);
    let _ = fs::remove_file(&part_path);
    let _ = download_lock_file.unlock();
    install_result
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreCreativeBootstrapReport {
    pub creative_dir: PathBuf,
    pub catalog_db_path: PathBuf,
    pub total_seeded_assets: usize,
    pub notices_verified: bool,
    pub fts5_integrity_ok: bool,
}

/// Verifies (and optionally copies from `source_creative_dir`) the Core Creative Pack and builds/verifies
/// the persistent SQLite `FTS5` `creative_catalog.db` in `dest_creative_dir` (`LITE-19`).
pub fn bootstrap_core_creative_pack(
    source_creative_dir: Option<&Path>,
    dest_creative_dir: &Path,
) -> Result<CoreCreativeBootstrapReport, String> {
    fs::create_dir_all(dest_creative_dir).map_err(|e| {
        format!(
            "Failed creating creative directory `{}`: {e}",
            dest_creative_dir.display()
        )
    })?;

    if let Some(src) = source_creative_dir
        && canonicalize_portable(src).ok() != canonicalize_portable(dest_creative_dir).ok()
    {
        if !src.is_dir() {
            return Err(format!(
                "Source creative directory `{}` does not exist.",
                src.display()
            ));
        }
        copy_verified_tree_non_symlink(src, dest_creative_dir)?;
    }

    let notices_path = dest_creative_dir.join("THIRD_PARTY_CREATIVE_NOTICES.json");
    let notices_verified = if notices_path.is_file() {
        fs::read(&notices_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some()
    } else {
        false
    };

    let catalog_db_path = dest_creative_dir.join("creative_catalog.db");
    let (catalog, summary) =
        CreativeCatalog::open_file_seeded(&catalog_db_path, Some(dest_creative_dir))
            .map_err(|e| format!("Failed seeding SQLite FTS5 creative_catalog.db: {e}"))?;
    catalog
        .verify_fts_integrity()
        .map_err(|e| format!("SQLite FTS5 integrity check failed: {e}"))?;

    Ok(CoreCreativeBootstrapReport {
        creative_dir: dest_creative_dir.to_path_buf(),
        catalog_db_path,
        total_seeded_assets: summary.total_inserted,
        notices_verified,
        fts5_integrity_ok: true,
    })
}

/// Builds and FTS5-integrity-verifies a persistent `creative_catalog.db` inside `catalog_cache_dir`
/// seeded directly from an existing read-only `creative_resources_dir` (zero 50 MB media duplication).
pub fn seed_creative_catalog_cache(
    creative_resources_dir: &Path,
    catalog_cache_dir: &Path,
) -> Result<CoreCreativeBootstrapReport, String> {
    fs::create_dir_all(catalog_cache_dir).map_err(|e| {
        format!(
            "Failed creating catalog cache directory `{}`: {e}",
            catalog_cache_dir.display()
        )
    })?;
    let notices_path = creative_resources_dir.join("THIRD_PARTY_CREATIVE_NOTICES.json");
    let notices_verified = notices_path.is_file()
        && fs::read(&notices_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some();
    let catalog_db_path = catalog_cache_dir.join("creative_catalog.db");
    let seed_opt = creative_resources_dir
        .is_dir()
        .then_some(creative_resources_dir);
    let (catalog, summary) = CreativeCatalog::open_file_seeded(&catalog_db_path, seed_opt)
        .map_err(|e| format!("Failed seeding SQLite FTS5 creative_catalog.db: {e}"))?;
    catalog
        .verify_fts_integrity()
        .map_err(|e| format!("SQLite FTS5 integrity check failed: {e}"))?;
    Ok(CoreCreativeBootstrapReport {
        creative_dir: creative_resources_dir.to_path_buf(),
        catalog_db_path,
        total_seeded_assets: summary.total_inserted,
        notices_verified,
        fts5_integrity_ok: true,
    })
}

fn copy_verified_tree_non_symlink(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Failed creating `{}`: {e}", dst.display()))?;
    for entry in
        fs::read_dir(src).map_err(|e| format!("Failed reading `{}`: {e}", src.display()))?
    {
        let entry = entry.map_err(|e| format!("Dir entry error: {e}"))?;
        let ft = entry
            .file_type()
            .map_err(|e| format!("File type error: {e}"))?;
        if ft.is_symlink() {
            return Err(format!(
                "Refusing to copy symlink `{}` in creative bundle.",
                entry.path().display()
            ));
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_verified_tree_non_symlink(&entry.path(), &target)?;
        } else if ft.is_file() {
            fs::copy(entry.path(), &target).map_err(|e| {
                format!(
                    "Failed copying `{}` -> `{}`: {e}",
                    entry.path().display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallRuntimeReport {
    pub removed_graphics_runtime: bool,
    pub removed_packs_dir: bool,
    pub removed_cache_dir: bool,
    pub preserved_projects_dir: String,
    pub preserved_exports_dir: String,
}

/// Cleanly removes managed Ugli runtime/cache directories (`GFX-12` & `LITE-19`) while strictly
/// refusing to touch user projects (`projects_dir`) or exported videos (`exports_dir`).
pub fn uninstall_managed_runtime_packs(
    os_paths: &OsPaths,
    explicit_graphics_runtime_dir: Option<&Path>,
    remove_caches_and_packs: bool,
) -> Result<UninstallRuntimeReport, String> {
    let projects_canon = canonicalize_portable(&os_paths.projects_dir)
        .unwrap_or_else(|_| os_paths.projects_dir.clone());
    let exports_canon = canonicalize_portable(&os_paths.exports_dir)
        .unwrap_or_else(|_| os_paths.exports_dir.clone());

    let guard_not_user_dir = |candidate: &Path| -> Result<(), String> {
        let cand_canon =
            canonicalize_portable(candidate).unwrap_or_else(|_| candidate.to_path_buf());
        if cand_canon == projects_canon
            || cand_canon.starts_with(&projects_canon)
            || projects_canon.starts_with(&cand_canon)
            || cand_canon == exports_canon
            || cand_canon.starts_with(&exports_canon)
            || exports_canon.starts_with(&cand_canon)
        {
            return Err(format!(
                "Safety abort: refusing to delete `{}` because it overlaps user projects or exports.",
                candidate.display()
            ));
        }
        Ok(())
    };

    let gfx_dir = explicit_graphics_runtime_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| os_paths.app_data_dir.join("GraphicsRuntime"));
    let mut removed_graphics_runtime = false;
    if gfx_dir.exists() {
        guard_not_user_dir(&gfx_dir)?;
        fs::remove_dir_all(&gfx_dir).map_err(|e| {
            format!(
                "Failed removing GraphicsRuntime `{}`: {e}",
                gfx_dir.display()
            )
        })?;
        removed_graphics_runtime = true;
    }

    let mut removed_packs_dir = false;
    let mut removed_cache_dir = false;
    if remove_caches_and_packs {
        let packs_dir = os_paths.app_data_dir.join("packs");
        if packs_dir.exists() {
            guard_not_user_dir(&packs_dir)?;
            fs::remove_dir_all(&packs_dir)
                .map_err(|e| format!("Failed removing packs dir `{}`: {e}", packs_dir.display()))?;
            removed_packs_dir = true;
        }
        if os_paths.cache_dir.exists() {
            guard_not_user_dir(&os_paths.cache_dir)?;
            fs::remove_dir_all(&os_paths.cache_dir).map_err(|e| {
                format!(
                    "Failed removing cache dir `{}`: {e}",
                    os_paths.cache_dir.display()
                )
            })?;
            removed_cache_dir = true;
        }
    }

    Ok(UninstallRuntimeReport {
        removed_graphics_runtime,
        removed_packs_dir,
        removed_cache_dir,
        preserved_projects_dir: normalize_display_path(&os_paths.projects_dir),
        preserved_exports_dir: normalize_display_path(&os_paths.exports_dir),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpHostHealthRow {
    pub id: String,
    pub display_name: String,
    pub config_path: String,
    pub registered: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDoctorReport {
    pub version: String,
    pub host_os: String,
    pub target_triple: Option<String>,
    pub projects_dir: String,
    pub exports_dir: String,
    pub app_data_dir: String,
    pub config_dir: String,
    pub cache_dir: String,
    pub approved_roots: Vec<String>,
    pub ffmpeg_ready: bool,
    pub ffmpeg_version: Option<String>,
    pub ffprobe_version: Option<String>,
    pub ffmpeg_vp9_alpha: bool,
    pub creative_dir: String,
    pub creative_catalog_count: usize,
    pub creative_notices_present: bool,
    pub dfn3_voice_ai_installed: bool,
    #[serde(default)]
    pub speech_model_ready: bool,
    #[serde(default)]
    pub speech_model_status: String,
    pub graphics_runtime_ready: bool,
    pub graphics_runtime_status: String,
    pub sandbox_backend: String,
    pub sandbox_custom_code_allowed: bool,
    pub mcp_hosts: Vec<McpHostHealthRow>,
}

/// Runs a non-mutating health audit across FFmpeg, Creative Catalog, Voice/Speech ONNX,
/// HyperFrames Graphics Runtime, 6-layer OS sandbox, `approvedRoots`, and MCP host registrations.
pub fn check_lite_runtime_health(
    os_paths_override: Option<&OsPaths>,
    resources_dir_override: Option<&Path>,
    graphics_runtime_override: Option<&Path>,
) -> Result<RuntimeDoctorReport, String> {
    let resolved = OsPaths::resolve();
    let paths = os_paths_override
        .or(resolved.as_ref())
        .ok_or_else(|| "Could not resolve OS paths.".to_string())?;
    let sandbox_policy = SandboxPolicy::from_env_or_os(true);
    let approved_roots: Vec<String> = if os_paths_override.is_some() {
        let mut r = paths.default_approved_roots();
        r.extend(crate::tools::security::load_persisted_approved_roots(
            &paths.config_dir,
        ));
        r.into_iter().map(|p| normalize_display_path(&p)).collect()
    } else {
        sandbox_policy
            .approved_roots
            .iter()
            .map(|p| normalize_display_path(p))
            .collect()
    };

    let dev_bin = std::env::var_os("UGLI_MEDIA_BIN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let res_dir = resources_dir_override.map(Path::to_path_buf).or_else(|| {
        let s = crate::agent_server::discover_mcp_resources_dir();
        (!s.trim().is_empty()).then(|| PathBuf::from(s))
    });
    let media_tools = match (&res_dir, &dev_bin) {
        (Some(r), d) => MediaTools::locate(r, d.as_deref()).ok(),
        (None, Some(d)) => MediaTools::locate(d, Some(d.as_path())).ok(),
        (None, None) => None,
    };

    let (ffmpeg_ready, ffmpeg_version, ffprobe_version, ffmpeg_vp9_alpha) =
        if let Some(ref mt) = media_tools {
            let vers = mt.versions().ok();
            let vp9 = ffmpeg_supports_libvpx_vp9(&mt.ffmpeg);
            (
                vers.is_some(),
                vers.as_ref().map(|v| v.ffmpeg.clone()),
                vers.as_ref().map(|v| v.ffprobe.clone()),
                vp9,
            )
        } else {
            (false, None, None, false)
        };

    let creative_opt = paths
        .creative_resources_dir
        .is_dir()
        .then_some(paths.creative_resources_dir.as_path());
    let creative_catalog_count = CreativeCatalog::open_in_memory_seeded(creative_opt)
        .map(|(_, s)| s.total_inserted)
        .unwrap_or(0);
    let creative_notices_present = paths
        .creative_resources_dir
        .join("THIRD_PARTY_CREATIVE_NOTICES.json")
        .is_file();

    let dfn3_voice_ai_installed =
        is_dfn3_dir_complete(&paths.app_data_dir.join("packs").join("pack.ai_dfn3_48k"))
            || is_dfn3_dir_complete(&paths.speech_models_dir.join("deepfilternet3"))
            || resolve_dfn3_model_dir().is_some_and(|d| is_dfn3_dir_complete(&d));

    let (speech_model_ready, speech_model_status) =
        crate::transcribe::headless::runnable_speech_model_status_at(
            &paths.speech_models_dir,
            os_paths_override.is_none(),
        );

    let resolved_rt_dir = graphics_runtime_override
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("UGLI_GRAPHICS_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| paths.app_data_dir.join("GraphicsRuntime").join("v1"));
    let (graphics_runtime_ready, graphics_runtime_status) =
        match HyperFramesCliAdapter::resolve_runtime_at(Some(&resolved_rt_dir)) {
            Ok(rt) => (
                true,
                format!(
                    "Ready (@hyperframes/cli v{} at {})",
                    rt.version,
                    normalize_display_path(&rt.runtime_dir)
                ),
            ),
            Err(EngineStatus::MissingRuntimePack { .. }) => (
                false,
                "Not installed (Tier 0 native MotionScene/Lottie/SVG active; install Graphics Runtime Pack for Tier 1 HyperFrames)".into(),
            ),
            Err(other) => (false, format!("{other:?}")),
        };

    let sandbox_report = cached_sandbox_capability();
    let (sandbox_backend, sandbox_custom_code_allowed) = match &sandbox_report.capability {
        SandboxCapability::Enforced { backend } => (backend.as_str().to_string(), true),
        SandboxCapability::DegradedTemplateOnly { reason } => {
            (format!("degraded ({reason})"), false)
        }
    };
    let host_os = HostOsKind::current();
    let mcp_hosts = McpClientTarget::ALL
        .into_iter()
        .map(|target| {
            let cfg = target.config_path_for_os(&paths.home_dir, host_os);
            let reg =
                is_lite_mcp_client_registered_at(target, &paths.home_dir, host_os).unwrap_or(false);
            McpHostHealthRow {
                id: target.as_slug().to_string(),
                display_name: target.display_name().to_string(),
                config_path: normalize_display_path(&cfg),
                registered: reg,
            }
        })
        .collect();

    Ok(RuntimeDoctorReport {
        version: crate::release_version().into(),
        host_os: host_os.as_slug().into(),
        target_triple: RuntimeTargetTriple::current().map(|t| t.as_slug().into()),
        projects_dir: normalize_display_path(&paths.projects_dir),
        exports_dir: normalize_display_path(&paths.exports_dir),
        app_data_dir: normalize_display_path(&paths.app_data_dir),
        config_dir: normalize_display_path(&paths.config_dir),
        cache_dir: normalize_display_path(&paths.cache_dir),
        approved_roots,
        ffmpeg_ready,
        ffmpeg_version,
        ffprobe_version,
        ffmpeg_vp9_alpha,
        creative_dir: normalize_display_path(&paths.creative_resources_dir),
        creative_catalog_count,
        creative_notices_present,
        dfn3_voice_ai_installed,
        speech_model_ready,
        speech_model_status,
        graphics_runtime_ready,
        graphics_runtime_status,
        sandbox_backend,
        sandbox_custom_code_allowed,
        mcp_hosts,
    })
}
