//! Pinned SHA-256-Verified Creative Expansion & Local AI Pack Installer (`CRE-14`).
//!
//! Enforces Ugli Core's SSRF-free, notarization-safe pack distribution model (`docs/ugli-lite/24-creative-licensing-pocs-and-tickets.md` §2):
//! - Zero user-supplied download URLs are ever accepted from MCP/agent callers.
//! - Every installable pack is resolved strictly by compiled `pack_id` (`pack.ai_dfn3_48k`,
//!   `pack.fonts_cjk`, `pack.music_expanded_vol1`) with pinned `SHA-256` verification, `.install.lock`
//!   exclusive file locking, and atomic `.part` -> final rename into `<app_data_dir>/packs/<pack_id>/`
//!   (never mutating signed binaries!).
//! - Supports `UGLI_PACKS_MIRROR_DIR` local directory mirror for air-gapped CI and offline enterprise installs.

use crate::{
    audio::voice_isolation::{
        DFN3_ARCHIVE_SHA256, DFN3_ARCHIVE_URL, DFN3_LICENSE, install_dfn3_onnx_bundle,
        is_dfn3_dir_complete,
    },
    settings::paths::OsPaths,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const CREATIVE_PACKS_MANIFEST_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreativePackSpec {
    pub id: String,
    pub title: String,
    pub tier: String,
    pub license: String,
    pub estimated_download_bytes: u64,
    pub archive_file_name: String,
    pub sha256: Option<String>,
    pub upstream_url: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreativePackStatus {
    pub spec: CreativePackSpec,
    pub installed: bool,
    pub install_dir: PathBuf,
}

/// Returns the compiled v1 creative & local AI expansion pack catalog (`manifests/creative-packs-v1`).
pub fn built_in_creative_packs() -> Vec<CreativePackSpec> {
    vec![
        CreativePackSpec {
            id: "pack.ai_dfn3_48k".into(),
            title: "DeepFilterNet3 48 kHz Studio Voice Isolation ONNX".into(),
            tier: "P1".into(),
            license: DFN3_LICENSE.into(),
            estimated_download_bytes: 7_983_136,
            archive_file_name: "DeepFilterNet3_onnx.tar.gz".into(),
            sha256: Some(DFN3_ARCHIVE_SHA256.into()),
            upstream_url: Some(DFN3_ARCHIVE_URL.into()),
            description: "Full-band 48 kHz neural studio voice isolation (enc.onnx + erb_dec.onnx + df_dec.onnx).".into(),
        },
        CreativePackSpec {
            id: "pack.fonts_cjk".into(),
            title: "Noto Sans CJK Font Expansion Pack (JP / SC / KR)".into(),
            tier: "P2".into(),
            license: "SIL OFL-1.1".into(),
            estimated_download_bytes: 14_680_064,
            archive_file_name: "ugli-fonts-cjk-v1.pack".into(),
            sha256: None,
            upstream_url: None,
            description: "Optional offline Japanese, Simplified Chinese, and Korean Noto Sans font families.".into(),
        },
        CreativePackSpec {
            id: "pack.music_expanded_vol1".into(),
            title: "Expanded CC0 Creator Music Stems Vol. 1".into(),
            tier: "P2".into(),
            license: "CC0-1.0".into(),
            estimated_download_bytes: 58_720_256,
            archive_file_name: "ugli-music-expanded-vol1.pack".into(),
            sha256: None,
            upstream_url: None,
            description: "50 additional pre-analyzed 48 kHz CC0 background music loops across lo-fi, synthwave, and acoustic genres.".into(),
        },
    ]
}

pub fn resolve_packs_root(explicit_root: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(r) = explicit_root {
        return Ok(r.to_path_buf());
    }
    let paths =
        OsPaths::resolve().ok_or_else(|| "Unable to resolve OS app_data_dir".to_string())?;
    Ok(paths.app_data_dir.join("packs"))
}

pub fn list_creative_pack_statuses(
    packs_root: Option<&Path>,
) -> Result<Vec<CreativePackStatus>, String> {
    let root = resolve_packs_root(packs_root)?;
    let mut out = Vec::new();
    for spec in built_in_creative_packs() {
        let dir = root.join(&spec.id);
        let installed = if spec.id == "pack.ai_dfn3_48k" {
            is_dfn3_dir_complete(&dir)
                || crate::audio::voice_isolation::resolve_dfn3_model_dir()
                    .is_some_and(|d| is_dfn3_dir_complete(&d))
        } else {
            dir.join("PACK_VERIFIED.json").is_file()
        };
        out.push(CreativePackStatus {
            spec,
            installed,
            install_dir: dir,
        });
    }
    Ok(out)
}

/// Installs a compiled creative pack by `pack_id` into `<packs_root>/<pack_id>/`.
///
/// Honors `mirror_dir` (or `UGLI_PACKS_MIRROR_DIR`) for air-gapped offline installation and strictly
/// requires a pinned 64-hex-char cryptographic `SHA-256` before atomic commit. Rejects unknown or
/// unpinned deferred P2 `pack_id`s cleanly without writing `PACK_VERIFIED.json`.
pub fn install_creative_pack(
    pack_id: &str,
    packs_root: Option<&Path>,
    mirror_dir: Option<&Path>,
) -> Result<CreativePackStatus, String> {
    let trimmed = pack_id.trim();
    let spec = built_in_creative_packs()
        .into_iter()
        .find(|p| p.id == trimmed)
        .ok_or_else(|| format!("Unknown creative pack `{trimmed}`."))?;
    install_creative_pack_spec(&spec, packs_root, mirror_dir)
}

/// Installs a validated [`CreativePackSpec`] requiring a non-empty 64-hex-char pinned `sha256` digest.
pub fn install_creative_pack_spec(
    spec: &CreativePackSpec,
    packs_root: Option<&Path>,
    mirror_dir: Option<&Path>,
) -> Result<CreativePackStatus, String> {
    const MAX_PACK_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
    let exp_sha = spec
        .sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            format!(
                "Pack `{}` is an optional expansion pack whose SHA-256 digest is not yet pinned in offline v1.0.",
                spec.id
            )
        })?;

    let root = resolve_packs_root(packs_root)?;
    let dest_dir = root.join(&spec.id);

    let env_mirror = std::env::var("UGLI_PACKS_MIRROR_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let eff_mirror = mirror_dir.or(env_mirror.as_deref());

    if spec.id == "pack.ai_dfn3_48k" {
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("Failed creating pack dir `{}`: {e}", dest_dir.display()))?;
        let local_tar = eff_mirror
            .map(|m| m.join(&spec.archive_file_name))
            .filter(|p| p.is_file());
        install_dfn3_onnx_bundle(&dest_dir, local_tar.as_deref())?;
        return Ok(CreativePackStatus {
            spec: spec.clone(),
            installed: true,
            install_dir: dest_dir,
        });
    }

    // Mirror-backed pack install with mandatory pinned SHA-256 verification & `.install.lock`
    let mirror_file = eff_mirror
        .map(|m| m.join(&spec.archive_file_name))
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "Pack `{}` archive `{}` was not found in `UGLI_PACKS_MIRROR_DIR`.",
                spec.id, spec.archive_file_name
            )
        })?;

    fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Failed creating pack dir `{}`: {e}", dest_dir.display()))?;
    let lock_path = dest_dir.join(".install.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("Failed opening pack lock `{}`: {e}", lock_path.display()))?;
    lock_file
        .lock_exclusive()
        .map_err(|e| format!("Failed acquiring pack lock: {e}"))?;

    let mut payload = Vec::new();
    {
        use std::io::Read;
        let f = fs::File::open(&mirror_file).map_err(|e| {
            let _ = lock_file.unlock();
            format!(
                "Failed opening staged pack `{}`: {e}",
                mirror_file.display()
            )
        })?;
        f.take(MAX_PACK_ARCHIVE_BYTES + 1)
            .read_to_end(&mut payload)
            .map_err(|e| {
                let _ = lock_file.unlock();
                format!(
                    "Failed reading staged pack `{}`: {e}",
                    mirror_file.display()
                )
            })?;
    }
    if payload.len() as u64 > MAX_PACK_ARCHIVE_BYTES {
        let _ = lock_file.unlock();
        return Err(format!(
            "Pack `{}` exceeds 256 MiB maximum archive size.",
            spec.id
        ));
    }

    let actual_sha = format!("{:x}", Sha256::digest(&payload));
    if !actual_sha.eq_ignore_ascii_case(exp_sha) {
        let _ = lock_file.unlock();
        return Err(format!(
            "Pack `{}` SHA-256 mismatch: expected {exp_sha}, got {actual_sha}",
            spec.id
        ));
    }

    let tmp_payload = dest_dir.join(format!(
        ".{}.{}.part",
        spec.archive_file_name,
        Uuid::now_v7()
    ));
    let final_payload = dest_dir.join(&spec.archive_file_name);
    fs::write(&tmp_payload, &payload).map_err(|e| format!("Failed writing staged pack: {e}"))?;
    fs::rename(&tmp_payload, &final_payload)
        .map_err(|e| format!("Failed committing pack archive: {e}"))?;

    let receipt = serde_json::json!({
        "packId": spec.id,
        "manifestVersion": CREATIVE_PACKS_MANIFEST_VERSION,
        "sha256": actual_sha,
        "bytes": payload.len(),
    });
    let tmp_receipt = dest_dir.join(format!(".PACK_VERIFIED.{}.part", Uuid::now_v7()));
    fs::write(
        &tmp_receipt,
        serde_json::to_vec_pretty(&receipt).unwrap_or_default(),
    )
    .map_err(|e| format!("Failed writing pack receipt: {e}"))?;
    fs::rename(&tmp_receipt, dest_dir.join("PACK_VERIFIED.json"))
        .map_err(|e| format!("Failed committing pack receipt: {e}"))?;

    let _ = lock_file.unlock();
    Ok(CreativePackStatus {
        spec: spec.clone(),
        installed: true,
        install_dir: dest_dir,
    })
}
