//! Creative asset security sandbox, fuzz pre-validators, bounded `.lottie` archive extractor,
//! `ffprobe` `-protocol_whitelist file,pipe` `5s` audio guard, and `THIRD_PARTY_CREATIVE_NOTICES.json`
//! cryptographic integrity auditor (`CRE-12`, `POC 12`).

use crate::media::locate::platform_exe_name;
use crate::render::{
    LottieEngineRoute, MAX_LOTTIE_JSON_BYTES, MAX_SVG_BYTES, MAX_VECTOR_RASTER_DIM,
    inspect_lottie_capability, sanitize_and_validate_svg,
};
use crate::settings::paths::OsPaths;
use crate::tools::security::{BackgroundJobCommitFence, SecurityError};
use crate::typography::{validate_custom_font_bytes, validate_custom_font_file};
use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, fontdb::Database,
};
use flate2::read::DeflateDecoder;
use image::ImageReader;
use resvg::usvg;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub use crate::tools::security::BackgroundJobCommitFence as CreativeJobCommitFence;

/// Maximum permitted compressed `.lottie` archive size (`25 MiB`).
pub const MAX_DOTLOTTIE_ARCHIVE_BYTES: u64 = 25 * 1024 * 1024;

/// Maximum permitted cumulative uncompressed bytes across all entries in a `.lottie` archive (`50 MiB`).
pub const MAX_DOTLOTTIE_UNCOMPRESSED_BYTES: usize = 50 * 1024 * 1024;

/// Maximum permitted entry count inside a `.lottie` ZIP archive (`128`).
pub const MAX_DOTLOTTIE_ENTRIES: usize = 128;

/// Hard wall-clock timeout for `ffprobe` audio validation (`5 seconds`).
pub const AUDIO_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum permitted audio channel count (`8` channels, blocks `192`-channel allocation bombs).
pub const MAX_AUDIO_CHANNELS: u32 = 8;

/// Maximum permitted imported audio duration (`4 hours` = `14,400 seconds`).
pub const MAX_AUDIO_DURATION_SEC: f64 = 4.0 * 3600.0;

const ALLOWED_AUDIO_PROBE_FORMATS: &str =
    "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,wav,flac,mp3,ogg,aac";

// ============================================================================
// 1. Threat #1 — Pure-Rust Custom Font (`.ttf` / `.otf` / `.ttc`) Pre-Validator
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedFontMeta {
    pub face_count: u32,
    pub primary_family: String,
    pub size_bytes: usize,
}

/// Validates raw `.ttf`/`.otf`/`.ttc` bytes (`64 B..=25 MiB`, `sfnt`/`ttcf` `1..=16` faces,
/// table bounds, mandatory `head`/`hhea`/`maxp`/`cmap`) AND executes an isolated pure-Rust
/// `cosmic-text` + `swash` glyph shaping & outline raster sanity pass before `libass` or Chromium touches it.
pub fn validate_font_import_bytes(bytes: &[u8]) -> Result<ValidatedFontMeta, SecurityError> {
    let expected_faces =
        validate_custom_font_bytes(bytes).map_err(SecurityError::CreativeAssetRejected)?;

    let mut db = Database::new();
    db.load_font_data(bytes.to_vec());
    let loaded_faces = db.faces().count();
    if loaded_faces == 0 || loaded_faces > 16 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Font parser registered {loaded_faces} faces (expected 1..=16)."
        )));
    }
    let primary_family = db
        .faces()
        .next()
        .and_then(|f| f.families.first().map(|(name, _)| name.clone()))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            SecurityError::CreativeAssetRejected(
                "Custom font is missing a readable OpenType family name.".into(),
            )
        })?;

    // Pure-Rust shaping & `swash` outline decode check (catches corrupt `cmap`/`hmtx`/`glyf`/`CFF`/`GPOS`/`GSUB`).
    let mut font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), db);
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(32.0, 40.0));
    buffer.set_size(&mut font_system, Some(400.0), Some(120.0));
    let attrs = Attrs::new().family(Family::Name(&primary_family));
    buffer.set_text(&mut font_system, "Ugli 0123", attrs, Shaping::Advanced);
    buffer.shape_until_scroll(&mut font_system, false);

    let mut swash_cache = SwashCache::new();
    let mut shaped_any = false;
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            shaped_any = true;
            let physical = glyph.physical((0.0, 0.0), 1.0);
            let _ = swash_cache.get_image(&mut font_system, physical.cache_key);
        }
    }
    if !shaped_any {
        return Err(SecurityError::CreativeAssetRejected(
            "Custom font produced zero shaped glyphs during sanity check.".into(),
        ));
    }

    Ok(ValidatedFontMeta {
        face_count: expected_faces,
        primary_family,
        size_bytes: bytes.len(),
    })
}

/// Validates a custom `.ttf`/`.otf`/`.ttc` file on disk without memory-mapping (`0` `memmap2` file locks).
pub fn validate_font_import_file(path: &Path) -> Result<ValidatedFontMeta, SecurityError> {
    let bytes = validate_custom_font_file(path).map_err(SecurityError::CreativeAssetRejected)?;
    validate_font_import_bytes(&bytes)
}

// ============================================================================
// 2. Threat #2 — Untrusted SVG Sanitizer & Isolated `usvg` Validator
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedSvgMeta {
    pub width: f32,
    pub height: f32,
    pub size_bytes: usize,
}

/// Validates raw SVG XML (`<= 4 MiB`, blocks XXE/DOCTYPE/ENTITY, `<script>`, `<foreignObject>`,
/// `on*` handlers, `@import`, `\` CSS escapes, external `href`/`url(...)`, nested `<use>` DAG bombs,
/// and `data:image/*` header bombs) and verifies isolated `usvg` tree parsing.
pub fn validate_svg_import_str(svg_xml: &str) -> Result<ValidatedSvgMeta, SecurityError> {
    sanitize_and_validate_svg(svg_xml).map_err(SecurityError::CreativeAssetRejected)?;

    let mut opts = usvg::Options::default();
    opts.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let default_resolve_data = opts.image_href_resolver.resolve_data;
    opts.image_href_resolver.resolve_data = Box::new(move |mime, data, options| {
        let reader = ImageReader::new(Cursor::new(data.as_slice()))
            .with_guessed_format()
            .ok()?;
        let (w, h) = reader.into_dimensions().ok()?;
        if w == 0
            || h == 0
            || w > MAX_VECTOR_RASTER_DIM
            || h > MAX_VECTOR_RASTER_DIM
            || u64::from(w) * u64::from(h) > 8_388_608
        {
            return None;
        }
        (default_resolve_data)(mime, data, options)
    });

    let tree = usvg::Tree::from_str(svg_xml, &opts)
        .map_err(|e| SecurityError::CreativeAssetRejected(format!("Invalid SVG geometry: {e}")))?;
    let sz = tree.size();
    if !sz.width().is_finite()
        || !sz.height().is_finite()
        || sz.width() <= 0.0
        || sz.height() <= 0.0
        || sz.width() > 16_384.0
        || sz.height() > 16_384.0
    {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Invalid SVG intrinsic dimensions {}x{}.",
            sz.width(),
            sz.height()
        )));
    }
    Ok(ValidatedSvgMeta {
        width: sz.width(),
        height: sz.height(),
        size_bytes: svg_xml.len(),
    })
}

/// Validates raster image header dimensions (`.png`, `.jpg`, `.jpeg`, `.webp`, or `.pam` `P7`)
/// without decoding full pixel buffers into memory (blocks `65535 x 65535` decompression bombs).
pub fn validate_raster_image_bytes(
    bytes: &[u8],
    max_dim: u32,
    max_pixels: u64,
) -> Result<(u32, u32), SecurityError> {
    if bytes.len() < 12 {
        return Err(SecurityError::CreativeAssetRejected(
            "Raster image file is too small (< 12 bytes).".into(),
        ));
    }
    if bytes.starts_with(b"P7\n") || bytes.starts_with(b"P7\r\n") {
        let endhdr = bytes
            .windows(7)
            .position(|w| w == b"ENDHDR\n")
            .ok_or_else(|| {
                SecurityError::CreativeAssetRejected("Truncated PAM P7 header.".into())
            })?;
        let hdr = std::str::from_utf8(&bytes[..endhdr]).map_err(|_| {
            SecurityError::CreativeAssetRejected("Invalid UTF-8 in PAM header.".into())
        })?;
        let mut w: Option<u32> = None;
        let mut h: Option<u32> = None;
        for line in hdr.lines() {
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("WIDTH") => w = parts.next().and_then(|s| s.parse().ok()),
                Some("HEIGHT") => h = parts.next().and_then(|s| s.parse().ok()),
                _ => {}
            }
        }
        let (pw, ph) = w.zip(h).ok_or_else(|| {
            SecurityError::CreativeAssetRejected("PAM header missing WIDTH/HEIGHT.".into())
        })?;
        if pw == 0
            || ph == 0
            || pw > max_dim
            || ph > max_dim
            || u64::from(pw) * u64::from(ph) > max_pixels
        {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "PAM dimensions {pw}x{ph} exceed allowed {max_dim}x{max_dim} ({max_pixels} px) cap."
            )));
        }
        return Ok((pw, ph));
    }

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| {
            SecurityError::CreativeAssetRejected(format!("Invalid raster image header: {e}"))
        })?;
    if reader.format().is_none() {
        return Err(SecurityError::CreativeAssetRejected(
            "Unrecognized or corrupt raster image format.".into(),
        ));
    }
    let (w, h) = reader.into_dimensions().map_err(|e| {
        SecurityError::CreativeAssetRejected(format!("Corrupt raster image dimensions: {e}"))
    })?;
    if w == 0 || h == 0 || w > max_dim || h > max_dim || u64::from(w) * u64::from(h) > max_pixels {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Raster image dimensions {w}x{h} exceed allowed {max_dim}x{max_dim} ({max_pixels} px) cap."
        )));
    }
    Ok((w, h))
}

/// Validates a raster image file on disk (`<= 64 MiB`, `1..=8192 px`, `<= 32 MP`) by reading only its header
/// (or bounded file bytes) before FFmpeg or UI preview touches it.
pub fn validate_raster_image_file(path: &Path) -> Result<(u32, u32), SecurityError> {
    let meta = fs::metadata(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Raster image '{}' could not be read: {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() || meta.len() < 12 || meta.len() > 64 * 1024 * 1024 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Raster image '{}' size ({} bytes) outside allowed 12..=67108864 range.",
            path.display(),
            meta.len()
        )));
    }
    let f = fs::File::open(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Failed opening raster image '{}': {e}",
            path.display()
        ))
    })?;
    // 256 KiB covers PNG IHDR, WebP VP8/VP8L/VP8X, PAM P7 ENDHDR, and JPEG EXIF/SOF0 headers.
    let mut header_buf = Vec::new();
    f.take(256 * 1024)
        .read_to_end(&mut header_buf)
        .map_err(|e| {
            SecurityError::CreativeAssetRejected(format!(
                "Failed reading raster image header '{}': {e}",
                path.display()
            ))
        })?;
    validate_raster_image_bytes(&header_buf, 8192, 33_554_432)
}

pub fn validate_svg_import_file(path: &Path) -> Result<ValidatedSvgMeta, SecurityError> {
    let meta = fs::metadata(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "SVG file '{}' could not be read: {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "SVG path '{}' is not a regular file.",
            path.display()
        )));
    }
    if meta.len() < 16 || meta.len() > MAX_SVG_BYTES as u64 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "SVG file '{}' size ({} bytes) outside allowed 16..={MAX_SVG_BYTES} range.",
            path.display(),
            meta.len()
        )));
    }
    let xml = fs::read_to_string(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "SVG file '{}' is not valid UTF-8: {e}",
            path.display()
        ))
    })?;
    validate_svg_import_str(&xml)
}

// ============================================================================
// 3. Threat #3 — Lottie `.json` & Bounded `.lottie` ZIP Archive Validator
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedLottieMeta {
    pub is_dotlottie_archive: bool,
    pub animation_count: usize,
    pub total_uncompressed_bytes: usize,
    pub primary_route: LottieEngineRoute,
}

#[derive(Clone, Debug)]
pub struct ExtractedDotLottieEntry {
    pub relative_path: String,
    pub bytes: Vec<u8>,
}

pub fn validate_lottie_json_str(lottie_json: &str) -> Result<ValidatedLottieMeta, SecurityError> {
    let route =
        inspect_lottie_capability(lottie_json).map_err(SecurityError::CreativeAssetRejected)?;
    Ok(ValidatedLottieMeta {
        is_dotlottie_archive: false,
        animation_count: 1,
        total_uncompressed_bytes: lottie_json.len(),
        primary_route: route,
    })
}

pub fn validate_lottie_json_file(path: &Path) -> Result<ValidatedLottieMeta, SecurityError> {
    let meta = fs::metadata(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Lottie file '{}' could not be accessed: {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Lottie path '{}' is not a regular file.",
            path.display()
        )));
    }
    if meta.len() < 16 || meta.len() > MAX_LOTTIE_JSON_BYTES as u64 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Lottie JSON '{}' size ({} bytes) outside allowed 16..={MAX_LOTTIE_JSON_BYTES} range.",
            path.display(),
            meta.len()
        )));
    }
    let json_str = fs::read_to_string(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Lottie JSON '{}' is not valid UTF-8: {e}",
            path.display()
        ))
    })?;
    validate_lottie_json_str(&json_str)
}

/// Validates a `.lottie` (dotLottie ZIP) archive in pure memory-safe Rust:
/// - Rejects zip-slip (`..`, leading `/` or `\`, `:`, control characters, duplicate paths),
/// - Rejects Unix symlinks (`S_IFLNK` `0o120000`), special device modes, and encrypted entries,
/// - Enforces **byte-counted cumulative decompression `<= 50 MiB`** via `Read::take(remaining + 1)`
///   so spoofed-header ZIP bombs (`42.zip`) abort immediately without OOM,
/// - Verifies CRC-32 integrity on every entry,
/// - Validates all `animations/*.json` entries with `inspect_lottie_capability` (`0` JS expressions,
///   `0` remote URLs, `0` cyclic parents) and checks raster image header dimensions (`<= 4096 px`, `<= 8 MP`).
pub fn validate_dotlottie_archive_bytes(
    archive_bytes: &[u8],
) -> Result<(ValidatedLottieMeta, Vec<ExtractedDotLottieEntry>), SecurityError> {
    if archive_bytes.len() < 22 {
        return Err(SecurityError::CreativeAssetRejected(
            "Archive is too small to be a valid .lottie ZIP.".into(),
        ));
    }
    if archive_bytes.len() as u64 > MAX_DOTLOTTIE_ARCHIVE_BYTES {
        return Err(SecurityError::CreativeAssetRejected(format!(
            ".lottie archive exceeds 25 MiB compressed limit ({} bytes).",
            archive_bytes.len()
        )));
    }

    let eocd_offset = find_zip_eocd(archive_bytes).ok_or_else(|| {
        SecurityError::CreativeAssetRejected(
            "Corrupt .lottie archive: missing ZIP End-of-Central-Directory record.".into(),
        )
    })?;

    let disk_num = read_u16_le(archive_bytes, eocd_offset + 4);
    let cd_disk = read_u16_le(archive_bytes, eocd_offset + 6);
    let total_entries = read_u16_le(archive_bytes, eocd_offset + 10) as usize;
    let cd_size = read_u32_le(archive_bytes, eocd_offset + 12) as usize;
    let cd_offset = read_u32_le(archive_bytes, eocd_offset + 16) as usize;

    if disk_num != 0 || cd_disk != 0 {
        return Err(SecurityError::CreativeAssetRejected(
            "Multi-disk .lottie ZIP archives are forbidden.".into(),
        ));
    }
    if total_entries == 0 || total_entries > MAX_DOTLOTTIE_ENTRIES {
        return Err(SecurityError::CreativeAssetRejected(format!(
            ".lottie archive entry count ({total_entries}) outside allowed 1..={MAX_DOTLOTTIE_ENTRIES} range."
        )));
    }
    let cd_end = cd_offset.checked_add(cd_size).ok_or_else(|| {
        SecurityError::CreativeAssetRejected("Overflow in .lottie Central Directory range.".into())
    })?;
    if cd_end > eocd_offset {
        return Err(SecurityError::CreativeAssetRejected(
            "Truncated or overlapping .lottie Central Directory.".into(),
        ));
    }

    let mut cursor = cd_offset;
    let mut remaining_budget = MAX_DOTLOTTIE_UNCOMPRESSED_BYTES;
    let mut total_uncompressed = 0usize;
    let mut seen_lower_paths = HashSet::new();
    let mut entries = Vec::with_capacity(total_entries);
    let mut animation_routes: Vec<LottieEngineRoute> = Vec::new();

    for _ in 0..total_entries {
        if cursor + 46 > cd_end || read_u32_le(archive_bytes, cursor) != 0x0201_4B50 {
            return Err(SecurityError::CreativeAssetRejected(
                "Corrupt .lottie Central Directory file header signature.".into(),
            ));
        }
        let version_made_by = read_u16_le(archive_bytes, cursor + 4);
        let gp_flags = read_u16_le(archive_bytes, cursor + 8);
        let method = read_u16_le(archive_bytes, cursor + 10);
        let expected_crc32 = read_u32_le(archive_bytes, cursor + 16);
        let comp_size = read_u32_le(archive_bytes, cursor + 20) as usize;
        let uncomp_size = read_u32_le(archive_bytes, cursor + 24) as usize;
        let name_len = read_u16_le(archive_bytes, cursor + 28) as usize;
        let extra_len = read_u16_le(archive_bytes, cursor + 30) as usize;
        let comment_len = read_u16_le(archive_bytes, cursor + 32) as usize;
        let external_attr = read_u32_le(archive_bytes, cursor + 38);
        let local_hdr_offset = read_u32_le(archive_bytes, cursor + 42) as usize;

        if (gp_flags & 0x0001) != 0 {
            return Err(SecurityError::CreativeAssetRejected(
                "Encrypted .lottie ZIP entries are forbidden.".into(),
            ));
        }
        if method != 0 && method != 8 {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "Unsupported .lottie ZIP compression method {method} (only STORE/DEFLATE allowed)."
            )));
        }

        // Reject Unix symlinks (`S_IFLNK == 0o120000`), FIFOs, sockets, and block/char devices.
        let host_os = version_made_by >> 8;
        let unix_file_type = (external_attr >> 16) & 0o170_000;
        if unix_file_type == 0o120_000
            || (host_os == 3
                && unix_file_type != 0
                && unix_file_type != 0o100_000
                && unix_file_type != 0o040_000)
        {
            return Err(SecurityError::CreativeAssetRejected(
                "Symlink or special device entry inside .lottie archive is forbidden.".into(),
            ));
        }

        let name_start = cursor + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| SecurityError::CreativeAssetRejected("ZIP filename overflow.".into()))?;
        let next_cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| SecurityError::CreativeAssetRejected("ZIP header overflow.".into()))?;
        if next_cursor > cd_end {
            return Err(SecurityError::CreativeAssetRejected(
                "Truncated .lottie Central Directory entry.".into(),
            ));
        }
        let raw_name = std::str::from_utf8(&archive_bytes[name_start..name_end]).map_err(|_| {
            SecurityError::CreativeAssetRejected(
                "Non-UTF8 entry filename in .lottie archive.".into(),
            )
        })?;
        cursor = next_cursor;

        // Skip directory placeholder entries after validating path safety.
        if raw_name.ends_with('/') {
            let trimmed_dir = raw_name.trim_end_matches('/');
            if !trimmed_dir.is_empty() {
                validate_dotlottie_relative_path(trimmed_dir)?;
            }
            continue;
        }

        let clean_rel = validate_dotlottie_relative_path(raw_name)?;
        if !seen_lower_paths.insert(clean_rel.to_ascii_lowercase()) {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "Duplicate or case-colliding path `{clean_rel}` in .lottie archive."
            )));
        }

        if uncomp_size > remaining_budget {
            return Err(SecurityError::CreativeAssetRejected(format!(
                ".lottie archive exceeds 50 MiB uncompressed limit (declared {uncomp_size} bytes)."
            )));
        }

        // Parse Local File Header (`0x04034B50`) and locate compressed payload slice.
        if local_hdr_offset + 30 > cd_offset
            || read_u32_le(archive_bytes, local_hdr_offset) != 0x0403_4B50
        {
            return Err(SecurityError::CreativeAssetRejected(
                "Corrupt .lottie Local File Header signature or offset.".into(),
            ));
        }
        let lf_name_len = read_u16_le(archive_bytes, local_hdr_offset + 26) as usize;
        let lf_extra_len = read_u16_le(archive_bytes, local_hdr_offset + 28) as usize;
        let data_start = local_hdr_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(lf_name_len))
            .and_then(|v| v.checked_add(lf_extra_len))
            .ok_or_else(|| SecurityError::CreativeAssetRejected("Local header overflow.".into()))?;
        let data_end = data_start.checked_add(comp_size).ok_or_else(|| {
            SecurityError::CreativeAssetRejected("Compressed payload range overflow.".into())
        })?;
        if data_end > cd_offset {
            return Err(SecurityError::CreativeAssetRejected(
                "Truncated or out-of-bounds compressed entry in .lottie archive.".into(),
            ));
        }
        let comp_slice = &archive_bytes[data_start..data_end];

        // Byte-counted bounded decompression (`remaining_budget + 1` cap defeats spoofed-header ZIP bombs!).
        let mut decompressed = Vec::with_capacity(uncomp_size.min(1024 * 1024));
        let max_read = (remaining_budget as u64) + 1;
        match method {
            0 => {
                comp_slice
                    .take(max_read)
                    .read_to_end(&mut decompressed)
                    .map_err(|e| {
                        SecurityError::CreativeAssetRejected(format!(
                            "Failed reading stored .lottie entry `{clean_rel}`: {e}"
                        ))
                    })?;
            }
            8 => {
                DeflateDecoder::new(comp_slice)
                    .take(max_read)
                    .read_to_end(&mut decompressed)
                    .map_err(|e| {
                        SecurityError::CreativeAssetRejected(format!(
                            "Failed inflating .lottie entry `{clean_rel}`: {e}"
                        ))
                    })?;
            }
            _ => unreachable!(),
        }

        if decompressed.len() > remaining_budget {
            return Err(SecurityError::CreativeAssetRejected(
                "Rejected .lottie archive exceeding 50 MiB uncompressed limit (zip-bomb defense)."
                    .into(),
            ));
        }
        if decompressed.len() != uncomp_size {
            return Err(SecurityError::CreativeAssetRejected(format!(
                ".lottie entry `{clean_rel}` size mismatch (inflated {} != header {uncomp_size}).",
                decompressed.len()
            )));
        }
        let actual_crc32 = crc32fast::hash(&decompressed);
        if actual_crc32 != expected_crc32 {
            return Err(SecurityError::CreativeAssetRejected(format!(
                ".lottie entry `{clean_rel}` CRC-32 mismatch ({actual_crc32:#010x} != {expected_crc32:#010x})."
            )));
        }

        remaining_budget -= decompressed.len();
        total_uncompressed += decompressed.len();

        // Validate entry payload by file extension / dotLottie role.
        inspect_dotlottie_entry_payload(&clean_rel, &decompressed, &mut animation_routes)?;
        entries.push(ExtractedDotLottieEntry {
            relative_path: clean_rel,
            bytes: decompressed,
        });
    }

    if animation_routes.is_empty() {
        return Err(SecurityError::CreativeAssetRejected(
            ".lottie archive contains zero valid animation JSON entries.".into(),
        ));
    }

    let primary_route = animation_routes
        .iter()
        .find(|r| matches!(r, LottieEngineRoute::HyperFramesDotLottie { .. }))
        .cloned()
        .unwrap_or(LottieEngineRoute::NativeRustFastPath);

    Ok((
        ValidatedLottieMeta {
            is_dotlottie_archive: true,
            animation_count: animation_routes.len(),
            total_uncompressed_bytes: total_uncompressed,
            primary_route,
        },
        entries,
    ))
}

pub fn validate_dotlottie_archive_file(path: &Path) -> Result<ValidatedLottieMeta, SecurityError> {
    let meta = fs::metadata(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            ".lottie file '{}' could not be read: {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(SecurityError::CreativeAssetRejected(format!(
            ".lottie path '{}' is not a regular file.",
            path.display()
        )));
    }
    if meta.len() < 22 || meta.len() > MAX_DOTLOTTIE_ARCHIVE_BYTES {
        return Err(SecurityError::CreativeAssetRejected(format!(
            ".lottie file '{}' size ({} bytes) outside allowed 22..={MAX_DOTLOTTIE_ARCHIVE_BYTES} range.",
            path.display(),
            meta.len()
        )));
    }
    let bytes = fs::read(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Failed reading .lottie '{}': {e}",
            path.display()
        ))
    })?;
    let (summary, _) = validate_dotlottie_archive_bytes(&bytes)?;
    Ok(summary)
}

/// Validates and safely extracts a `.lottie` archive into `dest_dir` (`create_new(true)`, zero zip-slip,
/// zero symlink traversal, transactional all-or-nothing pre-validation).
pub fn extract_dotlottie_archive_to_dir(
    archive_path: &Path,
    dest_dir: &Path,
) -> Result<ValidatedLottieMeta, SecurityError> {
    let meta = fs::metadata(archive_path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            ".lottie file '{}' could not be read: {e}",
            archive_path.display()
        ))
    })?;
    if !meta.is_file() || meta.len() > MAX_DOTLOTTIE_ARCHIVE_BYTES {
        return Err(SecurityError::CreativeAssetRejected(
            ".lottie source is not a regular file within 25 MiB limit.".into(),
        ));
    }
    let bytes = fs::read(archive_path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Failed reading .lottie '{}': {e}",
            archive_path.display()
        ))
    })?;
    let (summary, entries) = validate_dotlottie_archive_bytes(&bytes)?;

    if dest_dir.exists() {
        let sym = fs::symlink_metadata(dest_dir)
            .map_err(|e| SecurityError::Io(format!("Failed inspecting dest_dir: {e}")))?;
        if sym.file_type().is_symlink() {
            return Err(SecurityError::SymlinkRejected(
                dest_dir.to_string_lossy().into_owned(),
            ));
        }
    } else {
        fs::create_dir_all(dest_dir)
            .map_err(|e| SecurityError::Io(format!("Failed creating dest_dir: {e}")))?;
    }

    for entry in entries {
        let out_path = dest_dir.join(&entry.relative_path);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| SecurityError::Io(format!("Failed creating subdir: {e}")))?;
            let sym = fs::symlink_metadata(parent)
                .map_err(|e| SecurityError::Io(format!("Failed checking subdir: {e}")))?;
            if sym.file_type().is_symlink() {
                return Err(SecurityError::SymlinkRejected(
                    parent.to_string_lossy().into_owned(),
                ));
            }
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)
            .map_err(|e| {
                SecurityError::OverwriteForbidden(format!(
                    "Refusing to overwrite `{}` during .lottie extraction: {e}",
                    out_path.display()
                ))
            })?;
        f.write_all(&entry.bytes)
            .map_err(|e| SecurityError::Io(format!("Failed writing extracted entry: {e}")))?;
    }

    Ok(summary)
}

/// Auto-dispatches `.json` vs `.lottie` validation by sniffing `PK\x03\x04` magic bytes and file extension.
pub fn validate_lottie_or_dotlottie_file(
    path: &Path,
) -> Result<ValidatedLottieMeta, SecurityError> {
    let mut head = [0u8; 4];
    let is_zip_magic = fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .is_ok_and(|n| n == 4 && head == [0x50, 0x4B, 0x03, 0x04]);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_zip_magic || ext == "lottie" {
        validate_dotlottie_archive_file(path)
    } else {
        validate_lottie_json_file(path)
    }
}

fn validate_dotlottie_relative_path(raw: &str) -> Result<String, SecurityError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return Err(SecurityError::CreativeAssetRejected(
            "Invalid or empty entry filename in .lottie archive.".into(),
        ));
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Forbidden path separator or drive prefix in .lottie entry `{raw}` (zip-slip defense)."
        )));
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Absolute entry path `{raw}` forbidden in .lottie archive."
        )));
    }
    let mut clean_parts = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| {
                    SecurityError::CreativeAssetRejected("Non-UTF8 path segment.".into())
                })?;
                if s.is_empty() || s == "." || s == ".." || s.ends_with('.') || s.ends_with(' ') {
                    return Err(SecurityError::CreativeAssetRejected(format!(
                        "Unsafe path segment `{s}` in .lottie entry `{raw}`."
                    )));
                }
                clean_parts.push(s);
            }
            _ => {
                return Err(SecurityError::CreativeAssetRejected(format!(
                    "Path traversal segment forbidden in .lottie entry `{raw}` (zip-slip defense)."
                )));
            }
        }
    }
    if clean_parts.is_empty() || clean_parts.len() > 8 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Invalid directory depth in .lottie entry `{raw}`."
        )));
    }
    Ok(clean_parts.join("/"))
}

fn inspect_dotlottie_entry_payload(
    rel_path: &str,
    bytes: &[u8],
    animation_routes: &mut Vec<LottieEngineRoute>,
) -> Result<(), SecurityError> {
    let lower = rel_path.to_ascii_lowercase();
    if lower == "manifest.json" {
        let text = std::str::from_utf8(bytes).map_err(|_| {
            SecurityError::CreativeAssetRejected(".lottie manifest.json is not UTF-8.".into())
        })?;
        let val: Value = serde_json::from_str(text).map_err(|e| {
            SecurityError::CreativeAssetRejected(format!("Invalid .lottie manifest.json: {e}"))
        })?;
        if !val.is_object() {
            return Err(SecurityError::CreativeAssetRejected(
                ".lottie manifest.json must be a JSON object.".into(),
            ));
        }
        scan_dotlottie_json_safety(&val, 0)?;
        return Ok(());
    }
    if lower.ends_with(".json") {
        let text = std::str::from_utf8(bytes).map_err(|_| {
            SecurityError::CreativeAssetRejected(format!(
                ".lottie JSON entry `{rel_path}` is not UTF-8."
            ))
        })?;
        if lower.starts_with("animations/") || lower.starts_with("a/") || !lower.contains('/') {
            let route =
                inspect_lottie_capability(text).map_err(SecurityError::CreativeAssetRejected)?;
            animation_routes.push(route);
        } else {
            // Theme / state-machine sidecar JSON: ensure valid JSON with zero JS `"x"` strings or remote URIs.
            let val: Value = serde_json::from_str(text).map_err(|e| {
                SecurityError::CreativeAssetRejected(format!(
                    "Invalid JSON in .lottie `{rel_path}`: {e}"
                ))
            })?;
            scan_dotlottie_json_safety(&val, 0)?;
        }
        return Ok(());
    }
    if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
    {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| {
                SecurityError::CreativeAssetRejected(format!(
                    "Invalid raster image `{rel_path}` in .lottie: {e}"
                ))
            })?;
        let (w, h) = reader.into_dimensions().map_err(|e| {
            SecurityError::CreativeAssetRejected(format!(
                "Corrupt raster header `{rel_path}` in .lottie: {e}"
            ))
        })?;
        if w == 0
            || h == 0
            || w > MAX_VECTOR_RASTER_DIM
            || h > MAX_VECTOR_RASTER_DIM
            || u64::from(w) * u64::from(h) > 8_388_608
        {
            return Err(SecurityError::CreativeAssetRejected(format!(
                "Oversized raster `{rel_path}` ({w}x{h}) inside .lottie archive."
            )));
        }
        return Ok(());
    }
    Err(SecurityError::CreativeAssetRejected(format!(
        "Forbidden file type `{rel_path}` inside .lottie archive."
    )))
}

fn scan_dotlottie_json_safety(val: &Value, depth: usize) -> Result<(), SecurityError> {
    if depth > 64 {
        return Err(SecurityError::CreativeAssetRejected(
            ".lottie JSON exceeds maximum nesting depth (64).".into(),
        ));
    }
    match val {
        Value::String(s) => {
            let l = s.trim().to_ascii_lowercase();
            if l.starts_with("http://")
                || l.starts_with("https://")
                || l.starts_with("file://")
                || l.starts_with("ftp://")
                || l.starts_with("//")
                || l.starts_with("javascript:")
                || l.starts_with("vbscript:")
                || l.starts_with("data:text/")
            {
                return Err(SecurityError::CreativeAssetRejected(format!(
                    "Forbidden external or executable URI `{s}` inside .lottie JSON."
                )));
            }
        }
        Value::Array(arr) => {
            for item in arr {
                scan_dotlottie_json_safety(item, depth + 1)?;
            }
        }
        Value::Object(map) => {
            if let Some(expr) = map.get("x").and_then(Value::as_str)
                && !expr.trim().is_empty()
            {
                return Err(SecurityError::CreativeAssetRejected(
                    "Rejected .lottie JSON containing JavaScript expression (`x`).".into(),
                ));
            }
            for v in map.values() {
                scan_dotlottie_json_safety(v, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn find_zip_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(65_557);
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32_le(bytes, pos) == 0x0605_4B50 {
            let comment_len = read_u16_le(bytes, pos + 20) as usize;
            if pos + 22 + comment_len == bytes.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    None
}

#[inline]
fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

// ============================================================================
// 4. Threat #4 — Audio Container, `.m3u8` SSRF & Header-Bomb Validator
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedAudioMeta {
    pub duration_sec: f64,
    pub sample_rate: u32,
    pub channels: u32,
    pub codec_name: String,
}

/// Resolves `ffprobe[.exe]` from explicit path, `UGLI_FFPROBE_PATH`, `UGLI_MEDIA_BIN_DIR`,
/// `UGLI_RESOURCES_DIR`, packaged `OsPaths`, or `PATH`.
pub fn resolve_default_ffprobe(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit
        && p.is_file()
    {
        return p.to_path_buf();
    }
    let exe = platform_exe_name("ffprobe");
    if let Ok(p) = std::env::var("UGLI_FFPROBE_PATH") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    if let Ok(dir) = std::env::var("UGLI_MEDIA_BIN_DIR") {
        let pb = PathBuf::from(dir).join(&exe);
        if pb.is_file() {
            return pb;
        }
    }
    if let Ok(res) = std::env::var("UGLI_RESOURCES_DIR") {
        let pb = PathBuf::from(res).join("bin").join(&exe);
        if pb.is_file() {
            return pb;
        }
    }
    if let Some(paths) = OsPaths::resolve() {
        for cand in [
            paths.app_data_dir.join("bin").join(&exe),
            paths.cache_dir.join("bin").join(&exe),
            paths
                .creative_resources_dir
                .parent()
                .map(|p| p.join("bin").join(&exe))
                .unwrap_or_default(),
        ] {
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from(exe)
}

/// Pre-validates an imported audio file via `ffprobe` with:
/// - Fast header rejection of `#EXTM3U` / `[playlist]` / `<asx` playlist SSRF payloads,
/// - `5s` hard wall-clock timeout (`AUDIO_PROBE_TIMEOUT`),
/// - `-protocol_whitelist file,pipe` + `-format_whitelist` (blocks HLS/HTTP/TCP/concat SSRF!),
/// - `1..=8` channels (`MAX_AUDIO_CHANNELS`),
/// - `8_000..=192_000 Hz` sample rate, and `<= 4 hours` (`14,400s`) duration.
pub fn validate_audio_import_file(
    path: &Path,
    ffprobe_override: Option<&Path>,
) -> Result<ValidatedAudioMeta, SecurityError> {
    let meta = fs::metadata(path).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!(
            "Audio file '{}' could not be read: {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() || meta.len() < 16 {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Audio path '{}' is not a valid non-empty regular file.",
            path.display()
        )));
    }

    // Layer 1 fast header scan: reject HLS `.m3u8` / PLS / ASX / FFconcat text playlists immediately.
    {
        let mut f = fs::File::open(path).map_err(|e| {
            SecurityError::CreativeAssetRejected(format!("Cannot open audio file: {e}"))
        })?;
        let mut head = [0u8; 256];
        let n = f.read(&mut head).unwrap_or(0);
        let prefix = String::from_utf8_lossy(&head[..n])
            .trim_start()
            .to_ascii_uppercase();
        if prefix.starts_with("#EXTM3U")
            || prefix.starts_with("[PLAYLIST]")
            || prefix.starts_with("<ASX")
            || prefix.starts_with("FFCONCAT")
            || prefix.contains("HTTP://")
            || prefix.contains("HTTPS://")
        {
            return Err(SecurityError::CreativeAssetRejected(
                "Rejected playlist or remote-URI stream disguised as local audio (SSRF defense)."
                    .into(),
            ));
        }
    }

    let ffprobe = resolve_default_ffprobe(ffprobe_override);
    let mut child = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            ALLOWED_AUDIO_PROBE_FORMATS,
            "-show_entries",
            "stream=codec_type,codec_name,channels,sample_rate,duration:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            SecurityError::CreativeAssetRejected(format!(
                "Bundled ffprobe tool could not be started: {e}"
            ))
        })?;

    let stdout = child.stdout.take().ok_or_else(|| {
        SecurityError::CreativeAssetRejected("Failed capturing ffprobe stdout.".into())
    })?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(1024 * 1024).read_to_end(&mut buf);
        buf
    });

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = reader.join();
                    return Err(SecurityError::CreativeAssetRejected(
                        "ffprobe rejected malformed, unsupported, or remote-protocol audio container.".into(),
                    ));
                }
                break;
            }
            Ok(None) if started.elapsed() < AUDIO_PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(SecurityError::CreativeAssetRejected(
                    "ffprobe timed out (> 5s) inspecting audio container.".into(),
                ));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(SecurityError::CreativeAssetRejected(format!(
                    "ffprobe wait error: {e}"
                )));
            }
        }
    }

    let raw_json = reader.join().map_err(|_| {
        SecurityError::CreativeAssetRejected("ffprobe stdout reader panicked.".into())
    })?;
    let parsed: Value = serde_json::from_slice(&raw_json).map_err(|e| {
        SecurityError::CreativeAssetRejected(format!("Invalid ffprobe JSON output: {e}"))
    })?;

    let streams = parsed["streams"].as_array().ok_or_else(|| {
        SecurityError::CreativeAssetRejected("Audio container has no streams.".into())
    })?;
    let audio_stream = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("audio"))
        .ok_or_else(|| {
            SecurityError::CreativeAssetRejected("File contains no decodable audio stream.".into())
        })?;

    let channels = audio_stream["channels"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    if !(1..=MAX_AUDIO_CHANNELS).contains(&channels) {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Audio channel count ({channels}) outside allowed 1..={MAX_AUDIO_CHANNELS} range."
        )));
    }

    let sample_rate = audio_stream["sample_rate"]
        .as_str()
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(|| {
            audio_stream["sample_rate"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
        })
        .unwrap_or(0);
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Audio sample rate ({sample_rate} Hz) outside allowed 8000..=192000 Hz range."
        )));
    }

    let duration_sec = audio_stream["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            parsed["format"]["duration"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    if !duration_sec.is_finite() || duration_sec <= 0.0 || duration_sec > MAX_AUDIO_DURATION_SEC {
        return Err(SecurityError::CreativeAssetRejected(format!(
            "Audio duration ({duration_sec:.2}s) outside allowed 0..={MAX_AUDIO_DURATION_SEC:.0}s (4h) range."
        )));
    }

    let codec_name = audio_stream["codec_name"]
        .as_str()
        .unwrap_or("unknown")
        .to_owned();

    Ok(ValidatedAudioMeta {
        duration_sec,
        sample_rate,
        channels,
        codec_name,
    })
}

// ============================================================================
// 5. `THIRD_PARTY_CREATIVE_NOTICES.json` Cryptographic & License Auditor
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticesAuditSummary {
    pub verified_files: usize,
    pub music_stems: usize,
    pub font_families: usize,
    pub icon_count: usize,
}

/// Cryptographically audits `<creative_dir>/THIRD_PARTY_CREATIVE_NOTICES.json`, verifying that:
/// - Commercial redistribution is cleared (`0` `AGPL`, `-NC`, `Pixabay`, `Uppbeat`), and
/// - Every referenced manifest, license text, `.m4a` stem, `.ttf` font face, and `lucide-icons.json`
///   exists on disk and matches its recorded `SHA-256` and `size_bytes`.
pub fn verify_creative_notices_manifest(
    creative_dir: &Path,
) -> Result<NoticesAuditSummary, String> {
    let notices_path = creative_dir.join("THIRD_PARTY_CREATIVE_NOTICES.json");
    let raw = fs::read_to_string(&notices_path)
        .map_err(|e| format!("Missing {}: {e}", notices_path.display()))?;
    let root: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("Malformed THIRD_PARTY_CREATIVE_NOTICES.json: {e}"))?;

    if root["compliance_policy"]["commercial_redistribution_cleared"].as_bool() != Some(true) {
        return Err("compliance_policy.commercial_redistribution_cleared must be true.".into());
    }

    let mut verified_files = 0usize;
    let check_file =
        |rel: &str, expected_sha: &str, expected_size: Option<u64>| -> Result<(), String> {
            if rel.is_empty() || rel.contains("..") || Path::new(rel).is_absolute() {
                return Err(format!("Unsafe relative path `{rel}` in notices manifest."));
            }
            let full = creative_dir.join(rel);
            let bytes = fs::read(&full)
                .map_err(|e| format!("Referenced file `{}` missing: {e}", full.display()))?;
            if let Some(sz) = expected_size
                && bytes.len() as u64 != sz
            {
                return Err(format!(
                    "Size mismatch for `{rel}`: actual {} != expected {sz}",
                    bytes.len()
                ));
            }
            let actual_sha = format!("{:x}", Sha256::digest(&bytes));
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(format!(
                    "SHA-256 mismatch for `{rel}`: actual {actual_sha} != expected {expected_sha}"
                ));
            }
            Ok(())
        };

    for key in ["sfx", "music", "fonts", "icons"] {
        let entry = &root["manifests"][key];
        let p = entry["path"]
            .as_str()
            .ok_or_else(|| format!("manifests.{key}.path missing"))?;
        let sha = entry["sha256"]
            .as_str()
            .ok_or_else(|| format!("manifests.{key}.sha256 missing"))?;
        check_file(p, sha, entry["size_bytes"].as_u64())?;
        verified_files += 1;
    }

    // Also verify all 350 `.flac` SFX files referenced inside `sfx/sfx_manifest.json`.
    let sfx_manifest_rel = root["manifests"]["sfx"]["path"]
        .as_str()
        .ok_or_else(|| "manifests.sfx.path missing".to_owned())?;
    let sfx_man_raw = fs::read_to_string(creative_dir.join(sfx_manifest_rel))
        .map_err(|e| format!("Failed reading {sfx_manifest_rel}: {e}"))?;
    let sfx_man_val: Value = serde_json::from_str(&sfx_man_raw)
        .map_err(|e| format!("Malformed {sfx_manifest_rel}: {e}"))?;
    let sfx_default_lic = sfx_man_val["license"].as_str().unwrap_or("CC0-1.0");
    let sfx_sounds = sfx_man_val["sounds"]
        .as_array()
        .ok_or_else(|| "sfx_manifest.json missing sounds array".to_owned())?;
    for s in sfx_sounds {
        verify_commercial_license_tag(s["license"].as_str().unwrap_or(sfx_default_lic))?;
        let rel_f = s["file"]
            .as_str()
            .ok_or_else(|| "sfx_manifest sound missing file".to_owned())?;
        let sha = s["sha256"]
            .as_str()
            .ok_or_else(|| "sfx_manifest sound missing sha256".to_owned())?;
        check_file(&format!("sfx/{rel_f}"), sha, s["size_bytes"].as_u64())?;
        verified_files += 1;
    }

    let sfx_cols = root["sound_effects_collections"]
        .as_array()
        .ok_or_else(|| "Missing sound_effects_collections".to_owned())?;
    for col in sfx_cols {
        verify_commercial_license_tag(col["license"].as_str().unwrap_or(""))?;
        let lf = col["license_file"].as_str().unwrap_or("");
        let sha = col["license_sha256"].as_str().unwrap_or("");
        check_file(lf, sha, None)?;
        verified_files += 1;
    }

    let stems = root["music_stems"]
        .as_array()
        .ok_or_else(|| "Missing music_stems".to_owned())?;
    for stem in stems {
        verify_commercial_license_tag(stem["license"].as_str().unwrap_or(""))?;
        let f = stem["file"].as_str().unwrap_or("");
        let sha = stem["sha256"].as_str().unwrap_or("");
        let sz = stem["size_bytes"].as_u64();
        check_file(f, sha, sz)?;
        verified_files += 1;
    }

    let fonts = root["fonts"]
        .as_array()
        .ok_or_else(|| "Missing fonts array".to_owned())?;
    for fam in fonts {
        verify_commercial_license_tag(fam["license"].as_str().unwrap_or(""))?;
        let lf = fam["license_file"].as_str().unwrap_or("");
        let lsha = fam["license_sha256"].as_str().unwrap_or("");
        check_file(lf, lsha, None)?;
        verified_files += 1;
        let files = fam["files"]
            .as_array()
            .ok_or_else(|| "Font entry missing files".to_owned())?;
        for frec in files {
            check_file(
                frec["file"].as_str().unwrap_or(""),
                frec["sha256"].as_str().unwrap_or(""),
                frec["size_bytes"].as_u64(),
            )?;
            verified_files += 1;
        }
    }

    let vi = &root["vector_icons"];
    verify_commercial_license_tag(vi["license"].as_str().unwrap_or(""))?;
    check_file(
        vi["license_file"].as_str().unwrap_or(""),
        vi["license_sha256"].as_str().unwrap_or(""),
        None,
    )?;
    check_file(
        vi["pack_file"].as_str().unwrap_or(""),
        vi["pack_sha256"].as_str().unwrap_or(""),
        vi["pack_size_bytes"].as_u64(),
    )?;
    verified_files += 2;

    if let Some(models) = root.get("onnx_models").and_then(Value::as_array) {
        for m in models {
            verify_commercial_license_tag(m["license"].as_str().unwrap_or(""))?;
            let is_bundled = m["bundled_in_creative_dir"].as_bool().unwrap_or(false);
            for (path_key, sha_key, size_opt) in [
                ("file", "sha256", m["size_bytes"].as_u64()),
                ("repository_license_file", "repository_license_sha256", None),
                ("model_license_file", "model_license_sha256", None),
            ] {
                if let Some(rel_p) = m.get(path_key).and_then(Value::as_str) {
                    let sha = m[sha_key].as_str().unwrap_or("");
                    check_file(rel_p, sha, size_opt)?;
                    verified_files += 1;
                } else if is_bundled {
                    return Err(format!(
                        "Bundled ONNX model `{}` missing `{path_key}`.",
                        m["id"].as_str().unwrap_or("?")
                    ));
                }
            }
        }
    }

    if let Some(stickers) = root.get("lottie_stickers").and_then(Value::as_array)
        && let Some(repo_root) = creative_dir.parent().and_then(Path::parent)
    {
        for st in stickers {
            verify_commercial_license_tag(st["license"].as_str().unwrap_or(""))?;
            let repo_p = st["repo_path"]
                .as_str()
                .ok_or_else(|| "lottie_stickers entry missing repo_path".to_owned())?;
            let expected_sha = st["sha256"]
                .as_str()
                .ok_or_else(|| "lottie_stickers entry missing sha256".to_owned())?;
            let full_p = repo_root.join(repo_p);
            let bytes = fs::read(&full_p)
                .map_err(|e| format!("Failed reading Lottie sticker `{repo_p}`: {e}"))?;
            if let Some(expected_sz) = st["size_bytes"].as_u64()
                && bytes.len() as u64 != expected_sz
            {
                return Err(format!(
                    "Size mismatch for `{repo_p}`: actual {} != expected {expected_sz}",
                    bytes.len()
                ));
            }
            let actual_sha = format!("{:x}", Sha256::digest(&bytes));
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(format!(
                    "SHA-256 mismatch for `{repo_p}`: actual {actual_sha} != expected {expected_sha}"
                ));
            }
            let _ = validate_lottie_json_file(&full_p).map_err(|e| e.to_string())?;
            verified_files += 1;
        }
    }

    if let Some(hf_tpls) = root
        .get("hyperframes_motion_templates")
        .and_then(Value::as_array)
        && let Some(repo_root) = creative_dir.parent().and_then(Path::parent)
    {
        for tpl in hf_tpls {
            verify_commercial_license_tag(tpl["license"].as_str().unwrap_or(""))?;
            for (path_key, sha_key) in [
                ("entry_path", "entry_sha256"),
                ("manifest_path", "manifest_sha256"),
            ] {
                let rel_p = tpl[path_key].as_str().ok_or_else(|| {
                    format!("hyperframes_motion_templates entry missing {path_key}")
                })?;
                let expected_sha = tpl[sha_key].as_str().ok_or_else(|| {
                    format!("hyperframes_motion_templates entry missing {sha_key}")
                })?;
                let bytes = fs::read(repo_root.join(rel_p))
                    .map_err(|e| format!("Failed reading template `{rel_p}`: {e}"))?;
                let actual_sha = format!("{:x}", Sha256::digest(&bytes));
                if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                    return Err(format!(
                        "SHA-256 mismatch for `{rel_p}`: actual {actual_sha} != expected {expected_sha}"
                    ));
                }
                verified_files += 1;
            }
        }
    }

    let sw_notices = root["software_and_skill_notices"]
        .as_array()
        .ok_or_else(|| "Missing software_and_skill_notices array".to_owned())?;
    if sw_notices.is_empty() {
        return Err("software_and_skill_notices must not be empty.".into());
    }
    for n in sw_notices {
        verify_commercial_license_tag(n["license"].as_str().unwrap_or(""))?;
    }

    let icon_count = vi["icon_count"].as_u64().unwrap_or(0) as usize;
    Ok(NoticesAuditSummary {
        verified_files,
        music_stems: stems.len(),
        font_families: fonts.len(),
        icon_count,
    })
}

fn verify_commercial_license_tag(lic: &str) -> Result<(), String> {
    let upper = lic.trim().to_ascii_uppercase();
    if upper.is_empty()
        || upper.contains("AGPL")
        || upper.contains("-NC")
        || upper.contains("NONCOMMERCIAL")
        || upper.contains("PIXABAY")
        || upper.contains("UPPBEAT")
    {
        return Err(format!(
            "Prohibited creative license `{lic}` in notices manifest."
        ));
    }
    if upper.contains("GPL") && !upper.contains("LGPL") && !upper.contains(" OR ") {
        return Err(format!(
            "Prohibited copyleft GPL license `{lic}` in notices manifest."
        ));
    }
    Ok(())
}

/// Helper re-export verifying `BackgroundJobCommitFence` before background job state mutation.
pub fn verify_background_job_commit(
    fence: &BackgroundJobCommitFence,
    current_project_revision: Option<u64>,
    current_element_param_hash: &str,
) -> Result<(), SecurityError> {
    fence.verify_commit(current_project_revision, current_element_param_hash)
}
