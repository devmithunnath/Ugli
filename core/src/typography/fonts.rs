//! Offline 16-family `SIL OFL-1.1` creator font bundle + 5 script/emoji fallback families
//! (`Noto Sans`, `Noto Sans Arabic`, `Noto Sans Devanagari`, `Noto Sans Malayalam`, `Twemoji Mozilla`)
//! and 4-surface deterministic font loader (`CRE-07`, `POC 6`).

use crate::settings::paths::OsPaths;
use cosmic_text::{
    Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent,
    Weight, Wrap, fontdb::Database,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use tiny_skia::{Pixmap, PremultipliedColorU8};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledFontFace {
    pub file_name: String,
    pub file_path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub weight: String,
    pub italic: bool,
    pub variable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledFontFamily {
    pub id: String,
    pub family: String,
    pub slug: String,
    /// `"creator"` (`16` families) or `"fallback"` (`5` script/emoji families).
    pub role: String,
    pub category: String,
    pub scripts: Vec<String>,
    pub recommended_pairings: Vec<String>,
    pub variable: bool,
    pub license: String,
    pub license_file: PathBuf,
    pub license_sha256: String,
    pub faces: Vec<BundledFontFace>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapedTextMetrics {
    pub font_id: String,
    pub family: String,
    pub width_px: f32,
    pub height_px: f32,
    pub line_count: usize,
    pub glyph_count: usize,
    pub missing_glyph_count: usize,
    pub has_rtl_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_warning: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TextRasterRequest<'a> {
    pub text: &'a str,
    pub font_id_or_family: &'a str,
    pub font_size_px: f32,
    pub line_height_mult: f32,
    pub weight: u16,
    pub italic: bool,
    pub color_rgba: [u8; 4],
    pub max_width_px: Option<f32>,
    pub padding_px: u32,
    pub align: Option<Align>,
}

#[derive(Clone, Debug)]
pub struct RasterizedTextBuffer {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha (unpremultiplied) RGBA8 pixel buffer (`width * height * 4` bytes).
    pub straight_rgba: Vec<u8>,
    pub metrics: ShapedTextMetrics,
}

impl RasterizedTextBuffer {
    /// Encodes this straight-alpha RGBA8 buffer as a lossless PNG byte vector.
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let img = image::RgbaImage::from_raw(self.width, self.height, self.straight_rgba.clone())
            .ok_or_else(|| "Invalid RGBA dimensions for PNG encode.".to_string())?;
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .map_err(|e| format!("PNG encode failed: {e}"))?;
        Ok(cursor.into_inner())
    }
}

fn is_safe_rel_font_path(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains("..")
        && !rel.starts_with('/')
        && !rel.starts_with('\\')
        && !rel.contains(':')
        && !rel.chars().any(char::is_control)
}

fn load_bundled_fonts_from_dir(fonts_dir: &Path) -> Vec<BundledFontFamily> {
    let manifest_path = fonts_dir.join("fonts_manifest.json");
    let Ok(bytes) = fs::read(&manifest_path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(families) = root["families"].as_array() else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(families.len());
    for fam in families {
        let Some(id) = fam["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(family_name) = fam["family"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let lic_rel = fam["license_file"].as_str().unwrap_or("");
        if !is_safe_rel_font_path(lic_rel) {
            continue;
        }
        let Some(raw_faces) = fam["faces"].as_array() else {
            continue;
        };
        let mut faces = Vec::with_capacity(raw_faces.len());
        for f in raw_faces {
            let Some(file_rel) = f["file"].as_str().filter(|s| is_safe_rel_font_path(s)) else {
                continue;
            };
            faces.push(BundledFontFace {
                file_name: file_rel.to_owned(),
                file_path: fonts_dir.join(file_rel),
                sha256: f["sha256"].as_str().unwrap_or("").to_owned(),
                size_bytes: f["size_bytes"].as_u64().unwrap_or(0),
                weight: f["weight"].as_str().unwrap_or("400").to_owned(),
                italic: f["italic"].as_bool().unwrap_or(false),
                variable: f["variable"].as_bool().unwrap_or(false),
            });
        }
        if faces.is_empty() {
            continue;
        }

        let scripts = fam["scripts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let recommended_pairings = fam["recommended_pairings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        out.push(BundledFontFamily {
            id: id.to_owned(),
            family: family_name.to_owned(),
            slug: fam["slug"].as_str().unwrap_or("").to_owned(),
            role: fam["role"].as_str().unwrap_or("creator").to_owned(),
            category: fam["category"].as_str().unwrap_or("Sans").to_owned(),
            scripts,
            recommended_pairings,
            variable: fam["variable"].as_bool().unwrap_or(false),
            license: fam["license"].as_str().unwrap_or("OFL-1.1").to_owned(),
            license_file: fonts_dir.join(lic_rel),
            license_sha256: fam["license_sha256"].as_str().unwrap_or("").to_owned(),
            faces,
        });
    }
    out
}

/// Returns all 21 bundled offline font families (`16` `SIL OFL-1.1` creator families + `5` fallback families).
pub fn bundled_font_families() -> &'static [BundledFontFamily] {
    static FONTS_CACHE: OnceLock<Vec<BundledFontFamily>> = OnceLock::new();
    FONTS_CACHE.get_or_init(|| {
        let Some(paths) = OsPaths::resolve() else {
            return Vec::new();
        };
        load_bundled_fonts_from_dir(&paths.creative_resources_dir.join("fonts"))
    })
}

/// Returns the 16 curated `SIL OFL-1.1` creator font families (`role == "creator"`).
pub fn bundled_creator_font_families() -> Vec<&'static BundledFontFamily> {
    bundled_font_families()
        .iter()
        .filter(|f| f.role == "creator")
        .collect()
}

/// Static fallback catalog table of the 16 creator families: `(id, typographic_family, libass_gdi_family)`.
///
/// Note: `libass`'s FreeType `fontsdir` scanner indexes OpenType `nameID 1` (GDI family name) rather
/// than `nameID 16` (Typographic family), which differs on 5 Google Fonts variable TTFs.
const CREATOR_FONT_TABLE: &[(&str, &str, &str)] = &[
    ("font.inter", "Inter", "Inter"),
    ("font.montserrat", "Montserrat", "Montserrat Thin"),
    ("font.poppins", "Poppins", "Poppins"),
    ("font.anton", "Anton", "Anton"),
    ("font.bebas_neue", "Bebas Neue", "Bebas Neue"),
    (
        "font.barlow_condensed",
        "Barlow Condensed",
        "Barlow Condensed",
    ),
    ("font.oswald", "Oswald", "Oswald"),
    ("font.archivo", "Archivo", "Archivo SemiBold"),
    ("font.space_grotesk", "Space Grotesk", "Space Grotesk Light"),
    ("font.sora", "Sora", "Sora"),
    ("font.dm_sans", "DM Sans", "DM Sans 9pt"),
    ("font.manrope", "Manrope", "Manrope ExtraLight"),
    (
        "font.playfair_display",
        "Playfair Display",
        "Playfair Display",
    ),
    ("font.fraunces", "Fraunces", "Fraunces"),
    ("font.merriweather", "Merriweather", "Merriweather"),
    ("font.jetbrains_mono", "JetBrains Mono", "JetBrains Mono"),
];

const FALLBACK_FONT_TABLE: &[(&str, &str, &str)] = &[
    ("font.noto_sans", "Noto Sans", "Noto Sans"),
    (
        "font.noto_sans_arabic",
        "Noto Sans Arabic",
        "Noto Sans Arabic",
    ),
    (
        "font.noto_sans_devanagari",
        "Noto Sans Devanagari",
        "Noto Sans Devanagari",
    ),
    (
        "font.noto_sans_malayalam",
        "Noto Sans Malayalam",
        "Noto Sans Malayalam",
    ),
    ("font.twemoji_mozilla", "Twemoji Mozilla", "Twemoji Mozilla"),
];

/// Maximum permitted custom user font file size (`25 MiB`, Threat #1 defense).
pub const MAX_CUSTOM_FONT_BYTES: u64 = 25 * 1024 * 1024;

/// Maximum permitted faces inside a single `.ttc` TrueType Collection (`16`, collection-bomb defense).
pub const MAX_TTC_COLLECTION_FACES: u32 = 16;

/// Zero-allocation static canonical `font.*` ID lookup for hot per-grapheme caption paths.
pub fn canonical_static_font_id(id_or_family: &str) -> Option<&'static str> {
    let needle = id_or_family.trim();
    if needle.is_empty() {
        return None;
    }
    for &(id, fam, gdi) in CREATOR_FONT_TABLE.iter().chain(FALLBACK_FONT_TABLE.iter()) {
        let slug = id.strip_prefix("font.").unwrap_or(id);
        if id.eq_ignore_ascii_case(needle)
            || fam.eq_ignore_ascii_case(needle)
            || gdi.eq_ignore_ascii_case(needle)
            || slug.eq_ignore_ascii_case(needle)
            || (needle.len() == slug.len()
                && needle
                    .bytes()
                    .zip(slug.bytes())
                    .all(|(a, b)| (a == b'-' && b == b'_') || a.eq_ignore_ascii_case(&b)))
        {
            return Some(id);
        }
    }
    None
}

/// Resolves a bundled font family by canonical ID (`"font.space_grotesk"`), slug (`"space-grotesk"`),
/// or human family name (`"Space Grotesk"`, case-insensitive).
pub fn find_bundled_font(id_or_family: &str) -> Option<&'static BundledFontFamily> {
    let needle = id_or_family.trim();
    if needle.is_empty() {
        return None;
    }
    bundled_font_families().iter().find(|f| {
        f.id.eq_ignore_ascii_case(needle)
            || f.family.eq_ignore_ascii_case(needle)
            || (!f.slug.is_empty() && f.slug.eq_ignore_ascii_case(needle))
    })
}

/// Maps any valid font ID or family name to its canonical `font.*` ID (e.g. `"Montserrat"` -> `"font.montserrat"`).
pub fn canonical_font_id(id_or_family: &str) -> Option<String> {
    let needle = id_or_family.trim();
    if let Some(found) = find_bundled_font(needle) {
        return Some(found.id.clone());
    }
    for &(id, fam, gdi) in CREATOR_FONT_TABLE.iter().chain(FALLBACK_FONT_TABLE.iter()) {
        if id.eq_ignore_ascii_case(needle)
            || fam.eq_ignore_ascii_case(needle)
            || gdi.eq_ignore_ascii_case(needle)
        {
            return Some(id.to_owned());
        }
    }
    None
}

/// Maps any valid font ID or family name to its exact OpenType Typographic family name (e.g. `"font.space_grotesk"` -> `"Space Grotesk"`).
pub fn canonical_font_family_name(id_or_family: &str) -> Option<String> {
    let needle = id_or_family.trim();
    if let Some(found) = find_bundled_font(needle) {
        return Some(found.family.clone());
    }
    for &(id, fam, gdi) in CREATOR_FONT_TABLE.iter().chain(FALLBACK_FONT_TABLE.iter()) {
        if id.eq_ignore_ascii_case(needle)
            || fam.eq_ignore_ascii_case(needle)
            || gdi.eq_ignore_ascii_case(needle)
        {
            return Some(fam.to_owned());
        }
    }
    None
}

/// Returns `true` if `id_or_family` is one of the 16 bundled `SIL OFL-1.1` creator fonts (or `Noto` script fonts).
pub fn is_allowed_caption_font(id_or_family: &str) -> bool {
    let needle = id_or_family.trim();
    if needle.is_empty() {
        return false;
    }
    if let Some(found) = find_bundled_font(needle) {
        return found.role == "creator" || found.id.starts_with("font.noto_sans");
    }
    CREATOR_FONT_TABLE
        .iter()
        .chain(FALLBACK_FONT_TABLE[..4].iter())
        .any(|&(id, fam, _)| id.eq_ignore_ascii_case(needle) || fam.eq_ignore_ascii_case(needle))
}

fn libass_gdi_family_name(id_or_family: &str) -> Option<String> {
    let cid = canonical_font_id(id_or_family)?;
    for &(id, _, gdi) in CREATOR_FONT_TABLE.iter().chain(FALLBACK_FONT_TABLE.iter()) {
        if id == cid {
            return Some(gdi.to_owned());
        }
    }
    canonical_font_family_name(id_or_family)
}

/// Resolves the best ASS `Fontname` (`nameID 1` GDI family) for `libass` given an optional requested font ID/family and language tag.
///
/// When `language` targets Arabic/RTL (`ar`/`fa`/`ur`), Devanagari (`hi`/`mr`), or Malayalam (`ml`)
/// and the requested creator font does not cover that script, automatically selects the bundled `Noto Sans *`
/// script family so `libass` renders zero missing-glyph boxes.
pub fn ass_font_face_for_caption(requested_font: Option<&str>, language: &str) -> Option<String> {
    let raw = requested_font?.trim();
    if raw.is_empty() {
        return None;
    }
    let lang_code = language.split('-').next().unwrap_or("en");
    let required_script = match lang_code {
        "ar" | "fa" | "ur" => Some(("Arabic", "Noto Sans Arabic")),
        "hi" | "mr" => Some(("Devanagari", "Noto Sans Devanagari")),
        "ml" => Some(("Malayalam", "Noto Sans Malayalam")),
        _ => None,
    };

    if let Some((script_name, noto_fallback)) = required_script {
        if let Some(bundled) = find_bundled_font(raw)
            && bundled
                .scripts
                .iter()
                .any(|s| s.eq_ignore_ascii_case(script_name))
        {
            return libass_gdi_family_name(&bundled.id);
        }
        return Some(noto_fallback.to_owned());
    }

    libass_gdi_family_name(raw)
}

/// Pure-Rust memory-safe pre-validator for custom `.ttf` / `.otf` / `.ttc` font payloads.
///
/// Rejects empty/tiny files (`< 64 B`), oversized files (`> 25 MiB`), non-`sfnt` formats,
/// `.ttc` collection bombs (`> 16` faces), invalid/truncated `sfnt` table directories, and
/// fonts missing core OpenType tables (`head`, `hhea`, `maxp`, `cmap`).
/// Returns the validated face count (`1..=16`).
pub fn validate_custom_font_bytes(bytes: &[u8]) -> Result<u32, String> {
    if bytes.len() < 64 {
        return Err(format!(
            "Custom font is too small ({} bytes; minimum 64 bytes).",
            bytes.len()
        ));
    }
    if bytes.len() as u64 > MAX_CUSTOM_FONT_BYTES {
        return Err(format!(
            "Custom font exceeds 25 MiB limit ({} bytes > {} bytes).",
            bytes.len(),
            MAX_CUSTOM_FONT_BYTES
        ));
    }

    if &bytes[0..4] == b"ttcf" {
        let major = u16::from_be_bytes([bytes[4], bytes[5]]);
        let minor = u16::from_be_bytes([bytes[6], bytes[7]]);
        if !matches!((major, minor), (1, 0) | (2, 0)) {
            return Err(format!(
                "Unsupported TrueType Collection header version {major}.{minor}."
            ));
        }
        let num_fonts = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if !(1..=MAX_TTC_COLLECTION_FACES).contains(&num_fonts) {
            return Err(format!(
                "Rejected TTC font collection with {num_fonts} faces (allowed 1..={MAX_TTC_COLLECTION_FACES})."
            ));
        }
        let offsets_end = 12usize
            .checked_add((num_fonts as usize) * 4)
            .ok_or_else(|| "TTC offset table overflow.".to_owned())?;
        if offsets_end > bytes.len() {
            return Err("Truncated TTC face offset directory.".into());
        }
        for idx in 0..(num_fonts as usize) {
            let pos = 12 + idx * 4;
            let face_offset =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            validate_sfnt_table_directory(bytes, face_offset)?;
        }
        Ok(num_fonts)
    } else {
        validate_sfnt_table_directory(bytes, 0)?;
        Ok(1)
    }
}

fn validate_sfnt_table_directory(bytes: &[u8], offset: usize) -> Result<(), String> {
    let header_end = offset
        .checked_add(12)
        .ok_or_else(|| "sfnt offset overflow.".to_owned())?;
    if header_end > bytes.len() {
        return Err("Truncated sfnt header.".into());
    }
    let magic = &bytes[offset..offset + 4];
    if magic != [0x00, 0x01, 0x00, 0x00] && magic != b"OTTO" && magic != b"true" {
        return Err("Invalid font magic signature (expected OpenType/TrueType sfnt).".into());
    }
    let num_tables = u16::from_be_bytes([bytes[offset + 4], bytes[offset + 5]]) as usize;
    if !(4..=128).contains(&num_tables) {
        return Err(format!(
            "Invalid sfnt table count ({num_tables}; expected 4..=128)."
        ));
    }
    let dir_end = header_end
        .checked_add(num_tables * 16)
        .ok_or_else(|| "sfnt table directory overflow.".to_owned())?;
    if dir_end > bytes.len() {
        return Err("Truncated sfnt table directory.".into());
    }

    let mut has_head = false;
    let mut has_hhea = false;
    let mut has_maxp = false;
    let mut has_cmap = false;

    for i in 0..num_tables {
        let rec = header_end + i * 16;
        let tag = &bytes[rec..rec + 4];
        if !tag.iter().all(|b| (0x20..=0x7E).contains(b)) {
            return Err("Corrupt non-ASCII sfnt table tag.".into());
        }
        let tbl_offset = u32::from_be_bytes([
            bytes[rec + 8],
            bytes[rec + 9],
            bytes[rec + 10],
            bytes[rec + 11],
        ]) as usize;
        let tbl_len = u32::from_be_bytes([
            bytes[rec + 12],
            bytes[rec + 13],
            bytes[rec + 14],
            bytes[rec + 15],
        ]) as usize;
        let tbl_end = tbl_offset
            .checked_add(tbl_len)
            .ok_or_else(|| "sfnt table range overflow.".to_owned())?;
        if tbl_len == 0 || tbl_offset < dir_end || tbl_end > bytes.len() {
            return Err(format!(
                "Out-of-bounds sfnt table '{}' (offset={}, len={}, file_len={}).",
                std::str::from_utf8(tag).unwrap_or("????"),
                tbl_offset,
                tbl_len,
                bytes.len()
            ));
        }
        match tag {
            b"head" => has_head = true,
            b"hhea" => has_hhea = true,
            b"maxp" => has_maxp = true,
            b"cmap" => has_cmap = true,
            _ => {}
        }
    }

    if !(has_head && has_hhea && has_maxp && has_cmap) {
        return Err(
            "Font is missing required OpenType tables (head, hhea, maxp, and cmap are mandatory)."
                .into(),
        );
    }
    Ok(())
}

/// Validates and reads a custom font file into owned memory (`64 B..=25 MiB`, regular file, valid `sfnt`/TTC),
/// avoiding `memmap2` file locks on Windows NTFS.
pub fn validate_custom_font_file(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| {
        format!(
            "Custom font '{}' could not be accessed: {e}",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "Custom font '{}' is not a regular file.",
            path.display()
        ));
    }
    let len = meta.len();
    if len < 64 {
        return Err(format!(
            "Custom font '{}' is too small ({len} bytes; minimum 64 bytes).",
            path.display()
        ));
    }
    if len > MAX_CUSTOM_FONT_BYTES {
        return Err(format!(
            "Custom font '{}' exceeds 25 MiB limit ({len} bytes > {MAX_CUSTOM_FONT_BYTES} bytes).",
            path.display()
        ));
    }
    let bytes = fs::read(path)
        .map_err(|e| format!("Failed reading custom font '{}': {e}", path.display()))?;
    validate_custom_font_bytes(&bytes)?;
    Ok(bytes)
}

/// Surface 1: Builds a 100% isolated, cross-OS-deterministic `cosmic_text::FontSystem` loaded strictly
/// from Ugli's bundled `resources/creative/fonts/` pack (and optional validated custom brand font files),
/// with **zero** unpinned host OS system fonts.
pub fn build_isolated_font_system(
    fonts_dir_override: Option<&Path>,
    extra_font_files: &[PathBuf],
) -> Result<FontSystem, String> {
    let mut db = Database::new();
    let mut loaded_files = 0usize;

    if let Some(override_dir) = fonts_dir_override {
        for fam in load_bundled_fonts_from_dir(override_dir) {
            for face in &fam.faces {
                if let Ok(bytes) = fs::read(&face.file_path) {
                    let before = db.faces().count();
                    db.load_font_data(bytes);
                    if db.faces().count() > before {
                        loaded_files += 1;
                    }
                }
            }
        }
    } else {
        for fam in bundled_font_families() {
            for face in &fam.faces {
                if let Ok(bytes) = fs::read(&face.file_path) {
                    let before = db.faces().count();
                    db.load_font_data(bytes);
                    if db.faces().count() > before {
                        loaded_files += 1;
                    }
                }
            }
        }
    }

    for extra in extra_font_files {
        let bytes = validate_custom_font_file(extra)?;
        let before = db.faces().count();
        db.load_font_data(bytes);
        let added = db.faces().count().saturating_sub(before);
        if !(1..=MAX_TTC_COLLECTION_FACES as usize).contains(&added) {
            return Err(format!(
                "Custom font '{}' registered {added} faces (expected 1..={MAX_TTC_COLLECTION_FACES}).",
                extra.display()
            ));
        }
        loaded_files += 1;
    }

    if loaded_files == 0 {
        return Err("No bundled or custom font files could be loaded into FontSystem.".into());
    }

    db.set_sans_serif_family("Noto Sans");
    db.set_serif_family("Merriweather");
    db.set_monospace_family("JetBrains Mono");

    Ok(FontSystem::new_with_locale_and_db("en-US".to_owned(), db))
}

/// Shapes and measures text using `FontSystem`, checking every shaped glyph for `.notdef` (`glyph_id == 0`).
pub fn shape_and_measure_text(
    font_system: &mut FontSystem,
    req: &TextRasterRequest<'_>,
) -> ShapedTextMetrics {
    let family_name =
        canonical_font_family_name(req.font_id_or_family).unwrap_or_else(|| "Inter".to_owned());
    let font_id =
        canonical_font_id(req.font_id_or_family).unwrap_or_else(|| "font.inter".to_owned());
    let size = req.font_size_px.clamp(6.0, 600.0);
    let line_h = (size * req.line_height_mult.clamp(0.8, 3.0)).max(size);

    let mut buffer = Buffer::new(font_system, Metrics::new(size, line_h));
    buffer.set_wrap(
        font_system,
        if req.max_width_px.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        },
    );
    buffer.set_size(font_system, req.max_width_px, None);

    let attrs = Attrs::new()
        .family(Family::Name(&family_name))
        .weight(Weight(req.weight.clamp(100, 900)))
        .style(if req.italic {
            Style::Italic
        } else {
            Style::Normal
        });

    buffer.set_text(font_system, req.text, attrs, Shaping::Advanced);
    if let Some(align) = req.align {
        for line in &mut buffer.lines {
            line.set_align(Some(align));
        }
    }
    buffer.shape_until_scroll(font_system, false);

    measure_shaped_buffer(&buffer, font_id, family_name, line_h)
}

fn measure_shaped_buffer(
    buffer: &Buffer,
    font_id: String,
    family: String,
    line_h: f32,
) -> ShapedTextMetrics {
    let mut max_w = 0.0f32;
    let mut max_y = 0.0f32;
    let mut line_count = 0usize;
    let mut glyph_count = 0usize;
    let mut missing_glyph_count = 0usize;
    let mut has_rtl_run = false;

    let mut covered_by_line: std::collections::BTreeMap<usize, (&str, Vec<bool>)> =
        std::collections::BTreeMap::new();

    for run in buffer.layout_runs() {
        line_count += 1;
        max_w = max_w.max(run.line_w);
        max_y = max_y.max(run.line_top + run.line_height.max(line_h));
        if run.rtl {
            has_rtl_run = true;
        }
        let entry = covered_by_line
            .entry(run.line_i)
            .or_insert_with(|| (run.text, vec![false; run.text.len()]));
        let line_len = entry.0.len();
        for g in run.glyphs {
            glyph_count += 1;
            if g.level.is_rtl() {
                has_rtl_run = true;
            }
            let start = g.start.min(line_len);
            let end = g.end.min(line_len);
            for flag in &mut entry.1[start..end] {
                *flag = true;
            }
            if g.glyph_id == 0 {
                missing_glyph_count += 1;
            }
        }
    }

    for (_, (line_text, covered)) in covered_by_line {
        for (byte_idx, ch) in line_text.char_indices() {
            if !covered[byte_idx]
                && !ch.is_whitespace()
                && !ch.is_control()
                && !matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}')
            {
                missing_glyph_count += 1;
            }
        }
    }

    let fallback_warning = (missing_glyph_count > 0).then(|| {
        format!(
            "Detected {missing_glyph_count} missing `.notdef` glyph(s) while shaping with `{family}`; install CJK/extended font pack if needed."
        )
    });

    ShapedTextMetrics {
        font_id,
        family,
        width_px: max_w.ceil().max(1.0),
        height_px: max_y.ceil().max(line_h.ceil().max(1.0)),
        line_count,
        glyph_count,
        missing_glyph_count,
        has_rtl_run,
        fallback_warning,
    }
}

/// Shapes and rasterizes text (including RTL Arabic ligatures, Indic conjuncts, and `COLR` color emoji)
/// into a **straight-alpha** (`demultiply()`) RGBA8 pixel buffer via `cosmic-text` + `tiny-skia`.
pub fn rasterize_text_rgba(
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    req: &TextRasterRequest<'_>,
) -> Result<RasterizedTextBuffer, String> {
    let family_name =
        canonical_font_family_name(req.font_id_or_family).unwrap_or_else(|| "Inter".to_owned());
    let font_id =
        canonical_font_id(req.font_id_or_family).unwrap_or_else(|| "font.inter".to_owned());
    let size = req.font_size_px.clamp(6.0, 600.0);
    let line_h = (size * req.line_height_mult.clamp(0.8, 3.0)).max(size);

    let mut buffer = Buffer::new(font_system, Metrics::new(size, line_h));
    buffer.set_wrap(
        font_system,
        if req.max_width_px.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        },
    );
    buffer.set_size(font_system, req.max_width_px, None);

    let attrs = Attrs::new()
        .family(Family::Name(&family_name))
        .weight(Weight(req.weight.clamp(100, 900)))
        .style(if req.italic {
            Style::Italic
        } else {
            Style::Normal
        });

    buffer.set_text(font_system, req.text, attrs, Shaping::Advanced);
    if let Some(align) = req.align {
        for line in &mut buffer.lines {
            line.set_align(Some(align));
        }
    }
    buffer.shape_until_scroll(font_system, false);

    let metrics = measure_shaped_buffer(&buffer, font_id, family_name, line_h);
    let pad = req.padding_px.min(256);
    let canvas_w = ((req
        .max_width_px
        .unwrap_or(metrics.width_px)
        .max(metrics.width_px)
        .ceil() as u32)
        .saturating_add(pad * 2))
    .clamp(2, 4096);
    let canvas_h = ((metrics.height_px.ceil() as u32).saturating_add(pad * 2)).clamp(2, 4096);

    let mut pixmap = Pixmap::new(canvas_w, canvas_h)
        .ok_or_else(|| format!("Failed to allocate {canvas_w}x{canvas_h} Pixmap."))?;

    let [fg_r, fg_g, fg_b, fg_a] = req.color_rgba;
    let pad_i = pad as i32;
    let w_i = canvas_w as i32;
    let h_i = canvas_h as i32;

    for run in buffer.layout_runs() {
        let baseline_y = run.line_y;
        for glyph in run.glyphs {
            let phys = glyph.physical((0.0, 0.0), 1.0);
            let Some(img) = swash_cache.get_image(font_system, phys.cache_key) else {
                continue;
            };
            let gw = img.placement.width as i32;
            let gh = img.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            let gx0 = pad_i + phys.x + img.placement.left;
            let gy0 = pad_i + (baseline_y.round() as i32) + phys.y - img.placement.top;

            match img.content {
                SwashContent::Mask => {
                    for row in 0..gh {
                        let py = gy0 + row;
                        if py < 0 || py >= h_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= w_i {
                                continue;
                            }
                            let cov = img.data[(row * gw + col) as usize];
                            if cov == 0 {
                                continue;
                            }
                            let a = ((u16::from(cov) * u16::from(fg_a) + 127) / 255) as u8;
                            blend_premultiplied_over(
                                pixmap.pixels_mut(),
                                (py * w_i + px) as usize,
                                fg_r,
                                fg_g,
                                fg_b,
                                a,
                            );
                        }
                    }
                }
                SwashContent::Color => {
                    let rgba_chunks = img.data.as_chunks::<4>().0;
                    for row in 0..gh {
                        let py = gy0 + row;
                        if py < 0 || py >= h_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= w_i {
                                continue;
                            }
                            let idx = (row * gw + col) as usize;
                            if let Some(&[cr, cg, cb, ca]) = rgba_chunks.get(idx) {
                                if ca == 0 {
                                    continue;
                                }
                                let a = ((u16::from(ca) * u16::from(fg_a) + 127) / 255) as u8;
                                blend_premultiplied_over(
                                    pixmap.pixels_mut(),
                                    (py * w_i + px) as usize,
                                    cr,
                                    cg,
                                    cb,
                                    a,
                                );
                            }
                        }
                    }
                }
                SwashContent::SubpixelMask => {
                    let sub_chunks = img.data.as_chunks::<4>().0;
                    for row in 0..gh {
                        let py = gy0 + row;
                        if py < 0 || py >= h_i {
                            continue;
                        }
                        for col in 0..gw {
                            let px = gx0 + col;
                            if px < 0 || px >= w_i {
                                continue;
                            }
                            let idx = (row * gw + col) as usize;
                            if let Some(&[sr, sg, sb, _]) = sub_chunks.get(idx) {
                                let cov =
                                    ((u16::from(sr) + u16::from(sg) + u16::from(sb)) / 3) as u8;
                                if cov == 0 {
                                    continue;
                                }
                                let a = ((u16::from(cov) * u16::from(fg_a) + 127) / 255) as u8;
                                blend_premultiplied_over(
                                    pixmap.pixels_mut(),
                                    (py * w_i + px) as usize,
                                    fg_r,
                                    fg_g,
                                    fg_b,
                                    a,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // Demultiply premultiplied `tiny-skia` pixels into straight-alpha RGBA8 (`0` dark edge fringing!).
    let pixels = pixmap.pixels();
    let mut straight_rgba = Vec::with_capacity(pixels.len() * 4);
    for px in pixels {
        let c = px.demultiply();
        straight_rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }

    Ok(RasterizedTextBuffer {
        width: canvas_w,
        height: canvas_h,
        straight_rgba,
        metrics,
    })
}

#[inline]
fn blend_premultiplied_over(
    dst_pixels: &mut [PremultipliedColorU8],
    idx: usize,
    src_r: u8,
    src_g: u8,
    src_b: u8,
    src_a: u8,
) {
    if src_a == 0 {
        return;
    }
    let pr = ((u16::from(src_r) * u16::from(src_a) + 127) / 255) as u8;
    let pg = ((u16::from(src_g) * u16::from(src_a) + 127) / 255) as u8;
    let pb = ((u16::from(src_b) * u16::from(src_a) + 127) / 255) as u8;

    let dst = dst_pixels[idx];
    if dst.alpha() == 0 || src_a == 255 {
        if let Some(pm) = PremultipliedColorU8::from_rgba(pr, pg, pb, src_a) {
            dst_pixels[idx] = pm;
        }
        return;
    }

    let inv_sa = 255u16 - u16::from(src_a);
    let out_a = (u16::from(src_a) + (u16::from(dst.alpha()) * inv_sa + 127) / 255).min(255) as u8;
    let out_r =
        (u16::from(pr) + (u16::from(dst.red()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    let out_g =
        (u16::from(pg) + (u16::from(dst.green()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    let out_b =
        (u16::from(pb) + (u16::from(dst.blue()) * inv_sa + 127) / 255).min(u16::from(out_a)) as u8;
    if let Some(pm) = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a) {
        dst_pixels[idx] = pm;
    }
}

/// Surface 2: Returns the canonical bundled `<creative_resources_dir>/fonts` directory for FFmpeg `libass` `fontsdir=...`.
pub fn libass_fonts_dir() -> Option<PathBuf> {
    let paths = OsPaths::resolve()?;
    let dir = paths.creative_resources_dir.join("fonts");
    dir.is_dir().then_some(dir)
}

/// Escapes a filesystem path for safe embedding inside an FFmpeg `-vf ass=filename='...':fontsdir='...'` filter option
/// across Windows (`C:\...`) and POSIX.
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let forward = path.to_string_lossy().replace('\\', "/");
    let mut escaped = String::with_capacity(forward.len() + 8);
    for ch in forward.chars() {
        match ch {
            ':' | '\'' | ',' | ';' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Surface 3 & 4: Generates deterministic offline `@font-face` CSS rules (`ugli-fonts.css`) for HyperFrames
/// headless Chromium (`base_url_prefix = "localfile://fonts"`) or the React 19 embedded editor
/// (`base_url_prefix = "/api/assets/fonts"`), with **zero** external Google Fonts HTTP URLs.
pub fn generate_hyperframes_fonts_css(base_url_prefix: &str) -> String {
    let prefix = base_url_prefix.trim_end_matches('/');
    let mut css = String::from(
        "/* Generated offline by ugli-core typography (SIL OFL-1.1 + CC-BY-4.0 Twemoji; 0 external requests) */\n",
    );
    for fam in bundled_font_families() {
        for face in &fam.faces {
            let weight_css = if let Some((lo, hi)) = face.weight.split_once("..") {
                format!("{lo} {hi}")
            } else {
                face.weight.clone()
            };
            let style_css = if face.italic { "italic" } else { "normal" };
            let format_hint = if face.file_name.ends_with(".woff2") {
                "woff2"
            } else if face.file_name.ends_with(".otf") {
                "opentype"
            } else {
                "truetype"
            };
            let _ = writeln!(
                css,
                "@font-face {{\n  font-family: '{}';\n  src: url('{}/{}') format('{}');\n  font-weight: {};\n  font-style: {};\n  font-display: block;\n}}",
                fam.family.replace('\'', "\\'"),
                prefix,
                face.file_name,
                format_hint,
                weight_css,
                style_css,
            );
        }
    }
    css
}

/// Surface 4: Safely resolves a single-segment bundled font filename (`Inter-Variable.ttf`) for
/// loopback HTTP serving (`GET /api/assets/fonts/:file`), rejecting traversal or arbitrary paths.
pub fn resolve_bundled_font_asset(file_name: &str) -> Option<(PathBuf, &'static str)> {
    let trimmed = file_name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    for fam in bundled_font_families() {
        for face in &fam.faces {
            if face.file_name == trimmed && face.file_path.is_file() {
                let mime = if trimmed.ends_with(".woff2") {
                    "font/woff2"
                } else if trimmed.ends_with(".otf") {
                    "font/otf"
                } else {
                    "font/ttf"
                };
                return Some((face.file_path.clone(), mime));
            }
        }
    }
    None
}
