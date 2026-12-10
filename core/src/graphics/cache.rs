//! Content-Addressed 10-Input `blake3` Graphics Render Cache (`GFX-05`, §9.2, `POC 6`).
//!
//! Hashes file *contents* + sorted relative paths + canonicalized manifest variables + asset/font
//! content digests + canvas/FPS/duration/quality/colorspace — **never** filesystem `mtime` or `ino` —
//! guaranteeing `0 ms` instant cache hits across timeline duplicates, moves, scales, rotations,
//! trims, and Undo/Redo parameter reversals.

use super::adapter::{RenderQualityTier, RenderedArtifact, RenderedContainerFormat};
use crate::{
    model::graphic::{AlphaChannelMode, GraphicParameterManifest, GraphicsEngineId},
    typography::find_bundled_font,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Default `5 GiB` disk budget for content-addressed rendered motion graphics (`GFX-05`, §9.2).
pub const DEFAULT_MAX_GRAPHICS_CACHE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

static MONOTONIC_LRU_TICK: AtomicU64 = AtomicU64::new(0);

fn next_lru_access_tick() -> u64 {
    let now_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64;
    loop {
        let prev = MONOTONIC_LRU_TICK.load(Ordering::Relaxed);
        let next = now_us.max(prev.saturating_add(1));
        if MONOTONIC_LRU_TICK
            .compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return next;
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphicCacheKeyInputs<'a> {
    pub engine_id: GraphicsEngineId,
    pub engine_version: &'a str,
    /// Sorted map of relative path (`"index.html"`, `"styles.css"`) -> raw file bytes.
    pub source_tree: &'a BTreeMap<String, Vec<u8>>,
    pub manifest: &'a GraphicParameterManifest,
    /// Map of `approvedAssetId` / relative ref -> actual local asset path on disk.
    pub approved_assets: &'a BTreeMap<String, PathBuf>,
    pub font_families: &'a [String],
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration_flicks: i64,
    pub quality: RenderQualityTier,
    pub container: RenderedContainerFormat,
    pub alpha_mode: AlphaChannelMode,
}

/// Computes the authoritative 64-hex `blake3` digest across all 10 render-affecting inputs (§9.2).
pub fn compute_graphic_blake3_cache_key(inputs: &GraphicCacheKeyInputs<'_>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ugli-gfx-cache-v1\0");

    // 1. Engine ID + version
    hasher.update(b"1:engine:");
    hasher.update(inputs.engine_id.as_str().as_bytes());
    hasher.update(b"@");
    hasher.update(inputs.engine_version.as_bytes());
    hasher.update(b"\0");

    // 2. Normalized source tree (sorted by rel_path, content bytes only — zero mtime/ino!)
    hasher.update(b"2:sources:");
    for (rel_path, content) in inputs.source_tree {
        hasher.update(rel_path.as_bytes());
        hasher.update(b":");
        hasher.update(&(content.len() as u64).to_le_bytes());
        hasher.update(content);
        hasher.update(b"\0");
    }

    // 3. Canonicalized sorted parameter values JSON
    hasher.update(b"3:params:");
    let vars_map = inputs.manifest.to_runtime_variables_map();
    let canonical_params = serde_json::to_vec(&vars_map).unwrap_or_else(|_| b"{}".to_vec());
    hasher.update(&canonical_params);
    hasher.update(b"\0");

    // 4. Content hashes of referenced local project assets (`approved_assets`)
    hasher.update(b"4:assets:");
    for (asset_ref, path) in inputs.approved_assets {
        hasher.update(asset_ref.as_bytes());
        hasher.update(b"=");
        if let Ok(bytes) = fs::read(path) {
            let h = blake3::hash(&bytes);
            hasher.update(h.as_bytes());
        } else {
            hasher.update(b"missing");
        }
        hasher.update(b"\0");
    }

    // 5. Content hashes of referenced localized `SIL OFL-1.1` font files
    hasher.update(b"5:fonts:");
    let mut font_names: BTreeSet<String> = inputs
        .font_families
        .iter()
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    for spec in &inputs.manifest.parameters {
        if spec.param_type == crate::model::graphic::GraphicParameterType::Font
            && let Some(s) = spec.value.as_str()
            && !s.trim().is_empty()
        {
            font_names.insert(s.trim().to_owned());
        }
    }
    for font_query in font_names {
        hasher.update(font_query.as_bytes());
        hasher.update(b"=");
        if let Some(fam) = find_bundled_font(&font_query) {
            hasher.update(fam.id.as_bytes());
            for face in &fam.faces {
                hasher.update(face.sha256.as_bytes());
            }
        } else {
            hasher.update(b"unbundled");
        }
        hasher.update(b"\0");
    }

    // 6. Target canvas dimensions (`width × height`)
    hasher.update(b"6:dim:");
    hasher.update(&inputs.width.to_le_bytes());
    hasher.update(&inputs.height.to_le_bytes());
    hasher.update(b"\0");

    // 7. Target rational frame rate (`fps_num / fps_den`)
    hasher.update(b"7:fps:");
    hasher.update(&inputs.fps_num.to_le_bytes());
    hasher.update(&inputs.fps_den.to_le_bytes());
    hasher.update(b"\0");

    // 8. Composition `duration_flicks`
    hasher.update(b"8:dur_flicks:");
    hasher.update(&inputs.duration_flicks.to_le_bytes());
    hasher.update(b"\0");

    // 9. Quality tier & container format (`"draft:webm_vp9_alpha"` vs `"final:mov_prores4444"`)
    hasher.update(b"9:tier_fmt:");
    hasher.update(inputs.quality.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(inputs.container.as_str().as_bytes());
    hasher.update(b"\0");

    // 10. Color space + alpha mode (`"bt709:straight_alpha"` vs `"bt709:opaque"`)
    hasher.update(b"10:color_alpha:bt709:");
    let alpha_tag = match inputs.alpha_mode {
        AlphaChannelMode::StraightAlpha => "straight_alpha",
        AlphaChannelMode::Opaque => "opaque",
    };
    hasher.update(alpha_tag.as_bytes());
    hasher.update(b"\0");

    hasher.finalize().to_hex().to_string()
}

/// Reads all regular files recursively under `src_dir` into a sorted relative-path -> bytes map
/// (ignoring `mtime`/`ino` and rejecting symlinks).
pub fn collect_normalized_source_tree(src_dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut tree = BTreeMap::new();
    if !src_dir.exists() {
        return Ok(tree);
    }
    collect_dir_recursive(src_dir, src_dir, &mut tree)?;
    Ok(tree)
}

fn collect_dir_recursive(
    root: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let entries = fs::read_dir(cur)
        .map_err(|e| format!("Failed reading graphic source dir `{}`: {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Symlink `{}` forbidden inside graphic source tree.",
                p.display()
            ));
        }
        if meta.is_dir() {
            collect_dir_recursive(root, &p, out)?;
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&p).map_err(|e| e.to_string())?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheEntryMetadata {
    cache_key: String,
    format: RenderedContainerFormat,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    frame_count: u32,
    duration_flicks: i64,
    has_straight_alpha: bool,
    artifact_file: String,
    still_files: Vec<String>,
}

/// Content-addressed `blake3` disk cache managing draft (`540×960`) and final (`1080×1920`) tiers
/// with `5 GiB` bounded LRU eviction and active-session pin-set protection.
#[derive(Clone, Debug)]
pub struct GraphicRenderCache {
    root_dir: PathBuf,
    max_bytes: u64,
}

impl GraphicRenderCache {
    pub fn new(cache_root: &Path) -> Self {
        Self::with_max_bytes(cache_root, DEFAULT_MAX_GRAPHICS_CACHE_BYTES)
    }

    pub fn with_max_bytes(cache_root: &Path, max_bytes: u64) -> Self {
        Self {
            root_dir: cache_root.join("graphics_blake3_v1"),
            max_bytes,
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    fn entry_dir(&self, cache_key: &str) -> PathBuf {
        let prefix = cache_key.get(..2).unwrap_or("00");
        self.root_dir.join(prefix).join(cache_key)
    }

    fn touch_entry_access(dir: &Path) {
        let tick = next_lru_access_tick();
        let _ = fs::write(dir.join(".access_tick"), tick.to_string());
    }

    fn read_entry_access_tick(dir: &Path) -> u64 {
        fs::read_to_string(dir.join(".access_tick"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    }

    /// Probes the content-addressed cache; returns `Some(RenderedArtifact)` in `< 1 ms` when warm!
    pub fn lookup(&self, cache_key: &str) -> Option<RenderedArtifact> {
        let dir = self.entry_dir(cache_key);
        let meta_bytes = fs::read(dir.join("entry.json")).ok()?;
        let meta: CacheEntryMetadata = serde_json::from_slice(&meta_bytes).ok()?;
        if meta.cache_key != cache_key {
            return None;
        }
        let artifact_path = dir.join(&meta.artifact_file);
        let file_meta = fs::symlink_metadata(&artifact_path).ok()?;
        if file_meta.file_type().is_symlink() || !file_meta.is_file() || file_meta.len() < 32 {
            return None;
        }
        Self::touch_entry_access(&dir);
        let mut stills = Vec::with_capacity(meta.still_files.len());
        for s in &meta.still_files {
            let sp = dir.join(s);
            if sp.is_file() {
                stills.push(sp);
            }
        }
        Some(RenderedArtifact {
            output_path: artifact_path,
            format: meta.format,
            width: meta.width,
            height: meta.height,
            fps_num: meta.fps_num,
            fps_den: meta.fps_den,
            frame_count: meta.frame_count,
            duration_flicks: meta.duration_flicks,
            has_straight_alpha: meta.has_straight_alpha,
            representative_frames: stills,
            diagnostics: Vec::new(),
        })
    }

    /// Atomically publishes a newly verified `RenderedArtifact` + its `10%/50%/85%` QA stills into the `blake3` cache.
    pub fn store(
        &self,
        cache_key: &str,
        artifact: &RenderedArtifact,
    ) -> Result<RenderedArtifact, String> {
        self.store_with_pins(cache_key, artifact, &BTreeSet::new())
    }

    /// Atomically publishes `artifact` into the cache and enforces `self.max_bytes` LRU eviction
    /// while protecting `cache_key` and all `pinned_keys`.
    pub fn store_with_pins(
        &self,
        cache_key: &str,
        artifact: &RenderedArtifact,
        pinned_keys: &BTreeSet<String>,
    ) -> Result<RenderedArtifact, String> {
        let final_dir = self.entry_dir(cache_key);
        if let Some(existing) = self.lookup(cache_key) {
            return Ok(existing);
        }
        let parent = final_dir
            .parent()
            .ok_or_else(|| "Invalid cache entry parent".to_owned())?;
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating cache dir: {e}"))?;

        let staging_dir = parent.join(format!(
            ".tmp_{}_{}",
            &cache_key[..12.min(cache_key.len())],
            Uuid::now_v7()
        ));
        fs::create_dir_all(staging_dir.join("stills"))
            .map_err(|e| format!("Failed creating cache staging dir: {e}"))?;

        let artifact_file = format!("render.{}", artifact.format.extension());
        fs::copy(&artifact.output_path, staging_dir.join(&artifact_file))
            .map_err(|e| format!("Failed copying rendered graphic into cache: {e}"))?;

        let mut still_files = Vec::new();
        for (idx, still_src) in artifact.representative_frames.iter().enumerate() {
            if still_src.is_file() {
                let name = still_src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("still_{idx}.png"));
                let rel = format!("stills/{name}");
                fs::copy(still_src, staging_dir.join(&rel))
                    .map_err(|e| format!("Failed copying QA still into cache: {e}"))?;
                still_files.push(rel);
            }
        }

        let meta = CacheEntryMetadata {
            cache_key: cache_key.to_owned(),
            format: artifact.format,
            width: artifact.width,
            height: artifact.height,
            fps_num: artifact.fps_num,
            fps_den: artifact.fps_den,
            frame_count: artifact.frame_count,
            duration_flicks: artifact.duration_flicks,
            has_straight_alpha: artifact.has_straight_alpha,
            artifact_file: artifact_file.clone(),
            still_files: still_files.clone(),
        };
        let meta_json = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
        fs::write(staging_dir.join("entry.json"), meta_json)
            .map_err(|e| format!("Failed writing cache entry.json: {e}"))?;
        Self::touch_entry_access(&staging_dir);

        if final_dir.exists() {
            let _ = fs::remove_dir_all(&staging_dir);
            if let Some(existing) = self.lookup(cache_key) {
                return Ok(existing);
            }
            let _ = fs::remove_dir_all(&final_dir);
        }
        fs::rename(&staging_dir, &final_dir).map_err(|e| {
            let _ = fs::remove_dir_all(&staging_dir);
            format!("Failed committing cache directory: {e}")
        })?;

        let mut effective_pins = pinned_keys.clone();
        effective_pins.insert(cache_key.to_owned());
        let _ = self.evict_lru(self.max_bytes, &effective_pins);

        self.lookup(cache_key)
            .ok_or_else(|| "Committed cache entry could not be read back.".into())
    }

    /// Computes total disk bytes occupied by committed entries in `self.root_dir` (excluding `.work` & `.tmp_*`).
    pub fn total_bytes(&self) -> u64 {
        self.scan_committed_entries()
            .into_iter()
            .map(|e| e.size_bytes)
            .sum()
    }

    /// Bounded LRU garbage collector (`GFX-05`, §9.2): evicts least-recently-accessed cache entries
    /// until total bytes `<= max_bytes`, never evicting `.work`, `.tmp_*`, or any key in `pinned_keys`.
    pub fn evict_lru(
        &self,
        max_bytes: u64,
        pinned_keys: &BTreeSet<String>,
    ) -> Result<usize, String> {
        let mut entries = self.scan_committed_entries();
        let mut current_bytes: u64 = entries.iter().map(|e| e.size_bytes).sum();
        if current_bytes <= max_bytes {
            return Ok(0);
        }
        entries.sort_by(|a, b| {
            a.access_tick
                .cmp(&b.access_tick)
                .then_with(|| a.cache_key.cmp(&b.cache_key))
        });

        let mut evicted = 0usize;
        for entry in entries {
            if current_bytes <= max_bytes {
                break;
            }
            if pinned_keys.contains(&entry.cache_key) {
                continue;
            }
            if fs::remove_dir_all(&entry.dir_path).is_ok() {
                current_bytes = current_bytes.saturating_sub(entry.size_bytes);
                evicted += 1;
            }
        }
        Ok(evicted)
    }

    fn scan_committed_entries(&self) -> Vec<ScannedCacheEntry> {
        let mut out = Vec::new();
        let Ok(prefix_dirs) = fs::read_dir(&self.root_dir) else {
            return out;
        };
        for prefix_entry in prefix_dirs.flatten() {
            let prefix_name = prefix_entry.file_name();
            let Some(p_str) = prefix_name.to_str() else {
                continue;
            };
            if p_str.starts_with('.') {
                continue;
            }
            let prefix_path = prefix_entry.path();
            let Ok(p_meta) = fs::symlink_metadata(&prefix_path) else {
                continue;
            };
            if p_meta.file_type().is_symlink() || !p_meta.is_dir() {
                continue;
            }
            let Ok(key_dirs) = fs::read_dir(&prefix_path) else {
                continue;
            };
            for key_entry in key_dirs.flatten() {
                let key_name = key_entry.file_name();
                let Some(k_str) = key_name.to_str() else {
                    continue;
                };
                if k_str.starts_with('.') {
                    continue;
                }
                let entry_dir = key_entry.path();
                let Ok(e_meta) = fs::symlink_metadata(&entry_dir) else {
                    continue;
                };
                if e_meta.file_type().is_symlink() || !e_meta.is_dir() {
                    continue;
                }
                if !entry_dir.join("entry.json").is_file() {
                    continue;
                }
                let size_bytes = recursive_dir_bytes(&entry_dir);
                let access_tick = Self::read_entry_access_tick(&entry_dir);
                out.push(ScannedCacheEntry {
                    cache_key: k_str.to_owned(),
                    dir_path: entry_dir,
                    size_bytes,
                    access_tick,
                });
            }
        }
        out
    }

    /// Materializes a cached render into `.ugli/graphics/<graphic_id>/renders/{draft|final}_<key16>.<ext>`
    /// and returns `(package_rel_path, stills_rel_paths)`.
    pub fn materialize_into_package(
        &self,
        package_root: &Path,
        graphic_id: &str,
        quality: RenderQualityTier,
        cache_key: &str,
        cached: &RenderedArtifact,
    ) -> Result<(String, Vec<String>), String> {
        let short_key = &cache_key[..16.min(cache_key.len())];
        let renders_rel = format!("graphics/{graphic_id}/renders");
        let renders_dir = package_root.join(&renders_rel);
        fs::create_dir_all(&renders_dir).map_err(|e| e.to_string())?;

        let tier_prefix = quality.as_str();
        let file_name = format!("{tier_prefix}_{short_key}.{}", cached.format.extension());
        let dest_rel = format!("{renders_rel}/{file_name}");
        let dest_abs = package_root.join(&dest_rel);
        if !dest_abs.is_file() {
            fs::copy(&cached.output_path, &dest_abs).map_err(|e| e.to_string())?;
        }

        let stills_sub_rel = format!("{renders_rel}/stills_{short_key}");
        let stills_sub_abs = package_root.join(&stills_sub_rel);
        fs::create_dir_all(&stills_sub_abs).map_err(|e| e.to_string())?;
        let mut stills_rels = Vec::new();
        for still in &cached.representative_frames {
            if let Some(fname) = still.file_name().and_then(|s| s.to_str()) {
                let s_rel = format!("{stills_sub_rel}/{fname}");
                let s_abs = package_root.join(&s_rel);
                if !s_abs.is_file() {
                    let _ = fs::copy(still, &s_abs);
                }
                stills_rels.push(s_rel);
            }
        }
        Ok((dest_rel, stills_rels))
    }
}

struct ScannedCacheEntry {
    cache_key: String,
    dir_path: PathBuf,
    size_bytes: u64,
    access_tick: u64,
}

fn recursive_dir_bytes(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut sum = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        if let Ok(m) = fs::symlink_metadata(&p) {
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_dir() {
                sum = sum.saturating_add(recursive_dir_bytes(&p));
            } else if m.is_file() {
                sum = sum.saturating_add(m.len());
            }
        }
    }
    sum
}
